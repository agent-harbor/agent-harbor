// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which agent, and which model, a session Agent Harbor starts on its own
//! runs: the user's configured default agent from `default-agents`.
//!
//! Two callers share the rule, so it lives here rather than in either of them:
//!
//! - `ah session new` (`specs/CLI/session.md` § `ah session new`), through
//!   [`choose_session_agent`] and [`configured_session_model`];
//! - the server's Manager session, whose `manager.agent` and `manager.model`
//!   default to that same entry, "as `ah session new` resolves it"
//!   (`specs/Configuration.md` → `[manager]` Section,
//!   `specs/Manager-Agent.md` § The evaluation scheduler), through
//!   [`choose_manager_agent`].
//!
//! Everything here is pure: the configuration is the merged document, and what
//! is installed is a predicate ([`agent_cli_is_installed`] on a real host).

use ah_domain_types::AgentSoftware;

/// Why no agent could be chosen, with everything needed to choose one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoSessionAgent {
    /// `default-agents` is unset or empty and `--agent` was not given.
    NotConfigured {
        /// The agents this host does have, so the message is actionable.
        available: Vec<String>,
    },
    /// `default-agents` names agents, and none of them is installed here.
    NoneAvailable {
        /// What the configuration asked for, in its own order.
        configured: Vec<String>,
        /// What is actually here.
        available: Vec<String>,
    },
    /// A spelling that is not an agent.
    Unknown {
        /// The value, from `--agent` or from `default-agents`.
        value: String,
    },
    /// A pinned version, which a local launch cannot honour.
    VersionPinned {
        /// The whole `TYPE@VERSION` as given.
        value: String,
        /// The version part.
        version: String,
    },
}

impl std::fmt::Display for NoSessionAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let list = |names: &[String]| {
            if names.is_empty() {
                "none".to_string()
            } else {
                names.join(", ")
            }
        };
        match self {
            Self::NotConfigured { available } => write!(
                f,
                "`ah session new` takes its agent from the `default-agents` configuration, and \
                 nothing configures one. Pass `--agent <TYPE>`, or set `default-agents` (see \
                 specs/Configuration.md). Agents installed here: {}",
                list(available)
            ),
            Self::NoneAvailable {
                configured,
                available,
            } => write!(
                f,
                "`default-agents` names {}, and none of them is installed on this host. \
                 Install one, or pass `--agent <TYPE>`. Agents installed here: {}",
                list(configured),
                list(available)
            ),
            Self::Unknown { value } => write!(
                f,
                "'{value}' is not an agent Agent Harbor knows. Known agents: {}",
                AgentSoftware::all()
                    .iter()
                    .map(|agent| agent.cli_arg())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::VersionPinned { value, version } => write!(
                f,
                "'{value}' pins the agent version '{version}', and a local launch runs the \
                 agent binary that is installed — it cannot select a version. Drop the \
                 `@{version}`, or run the session on an executor that can \
                 (`ah task --agents {value}`)."
            ),
        }
    }
}

/// Which authority reads an agent's spelling, because the two surfaces this
/// resolution has are **not** the same document.
///
/// `--agent` is the command line, whose spelling is the alias registry's
/// (`AgentSoftware::from_str_flexible`) — the same reader every other agent
/// argument in the CLI uses, so moving it here would move it for all of them.
/// `default-agents[].software` is a *file*, and a file is written by `ah` as
/// often as by a person: `AgentSoftware::Cursor` serializes as `"Cursor"`,
/// whose *normalized* spelling the registry maps to `CursorCli` — a different
/// agent — and `AntiGravity`/`Antigravity` collide the same way, so reading a
/// configuration document with the registry first silently renames two agents
/// on every round trip. `specs/Configuration.md` §Keys (`default-agents`)
/// states the file's rule: the same alias set `--agent` accepts, "with one
/// difference that only a file needs: here the **exact variant name wins**".
///
/// Named rather than inlined so the distinction is a value the one parser takes
/// instead of two parsers that can come to disagree — which is the state this
/// replaced, where `AgentChoice`'s deserializer resolved the file's spelling
/// with `AgentSoftware::from_config_spelling` and this resolution, reading the
/// same key, did not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectorSpelling {
    /// `--agent <TYPE>`: the alias registry, as every launcher reads it.
    CommandLine,
    /// `default-agents[].software`: the exact variant name first, then the
    /// registry ([`AgentSoftware::from_config_spelling`]).
    Configuration,
}

impl SelectorSpelling {
    fn resolve(self, software: &str) -> Option<AgentSoftware> {
        match self {
            Self::CommandLine => AgentSoftware::from_str_flexible(software),
            Self::Configuration => AgentSoftware::from_config_spelling(software),
        }
    }
}

/// Parse one `TYPE[@VERSION]` selector, in the spelling its surface uses.
///
/// A version is *accepted* only where it means "whatever is installed"
/// (`latest`, or empty), and refused otherwise rather than ignored: silently
/// dropping `@0.4.1` would hand the caller an agent it did not ask for and no
/// way to notice.
fn parse_agent_selector(
    value: &str,
    spelling: SelectorSpelling,
) -> Result<AgentSoftware, NoSessionAgent> {
    let (software, version) = match value.split_once('@') {
        Some((software, version)) => (software, Some(version)),
        None => (value, None),
    };
    if let Some(version) = version {
        let version = version.trim();
        if !version.is_empty() && !version.eq_ignore_ascii_case("latest") {
            return Err(NoSessionAgent::VersionPinned {
                value: value.to_string(),
                version: version.to_string(),
            });
        }
    }
    spelling.resolve(software.trim()).ok_or_else(|| NoSessionAgent::Unknown {
        value: value.to_string(),
    })
}

/// The `default-agents` selectors, in the configuration's own order.
///
/// Read off the merged document by key rather than through a typed accessor,
/// the way `ah task`'s `default_agents_from_config` already reads it, and
/// tolerant of both shapes in the wild: the nested `{ agent = { software } }`
/// the deserializer expects, and the flat `{ software }` that
/// `specs/TUI-PRD.md`'s example writes.
fn default_agent_selectors(config: &serde_json::Value) -> Vec<String> {
    let Some(entries) = config.get("default-agents").and_then(|value| value.as_array()) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| entry_software(entry).map(str::to_string))
        .collect()
}

/// Choose the agent `ah session new` runs.
///
/// Pure in everything that decides: the explicit selector, the merged
/// configuration, and a predicate saying what is installed. The predicate is a
/// parameter because availability is the one input that cannot be written down
/// — it is `which`, a `--version` probe and three environment overrides — and a
/// resolution that could only be tested on a host with the right agents
/// installed is a resolution nobody tests.
///
/// Three rules, in order:
///
/// 1. `--agent` wins and is **not** availability-gated. It is the caller's own
///    statement about which agent, and refusing it here would duplicate (and
///    could disagree with) the launcher's own binary resolution, which honours
///    `AH_CLAUDE_BINARY` and the preferred bin directories.
/// 2. Otherwise the configuration chooses, and chooses *in order*: the first
///    `default-agents` entry that is installed. Availability is consulted here
///    precisely because the configuration lists several — "the first one" is
///    only a choice if something decides between them. The entry's spelling is
///    read as a **file's** spelling and not as the command line's — see
///    [`SelectorSpelling`], which is the one place that distinction lives.
/// 3. No configuration is **not** a hard-coded fallback. `ah task` defaults to
///    `codex` when nothing is configured; doing that here would be the
///    deliverable's own failure mode ("the agent-agnostic entry point
///    hard-codes a choice the configuration is supposed to own"), so this
///    refuses and names both remedies.
pub fn choose_session_agent(
    explicit: Option<&str>,
    config: &serde_json::Value,
    is_available: &dyn Fn(AgentSoftware) -> bool,
) -> std::result::Result<AgentSoftware, NoSessionAgent> {
    if let Some(explicit) = explicit {
        return parse_agent_selector(explicit, SelectorSpelling::CommandLine);
    }
    let selectors = default_agent_selectors(config);
    if selectors.is_empty() {
        return Err(NoSessionAgent::NotConfigured {
            available: installed_agent_names(is_available),
        });
    }
    let mut configured = Vec::new();
    for selector in &selectors {
        let agent = parse_agent_selector(selector, SelectorSpelling::Configuration)?;
        configured.push(agent.cli_arg().to_string());
        if is_available(agent) {
            return Ok(agent);
        }
    }
    Err(NoSessionAgent::NoneAvailable {
        configured,
        available: installed_agent_names(is_available),
    })
}

/// Every agent the predicate says is installed, for a diagnostic.
fn installed_agent_names(is_available: &dyn Fn(AgentSoftware) -> bool) -> Vec<String> {
    AgentSoftware::all()
        .iter()
        .filter(|agent| is_available(**agent))
        .map(|agent| agent.cli_arg().to_string())
        .collect()
}

/// Whether `agent`'s CLI is installed on this host.
///
/// [`crate::agent_binary::AgentBinary::from_agent_type`] and nothing else: it
/// is what the launcher itself resolves the binary with, including the
/// `AH_CLAUDE_BINARY`-style overrides and the `--version` probe, so "available"
/// here means the same thing it will mean a moment later when the agent is
/// actually started.
pub fn agent_cli_is_installed(agent: AgentSoftware) -> bool {
    crate::agent_binary::AgentBinary::from_agent_type(&agent).is_some()
}

/// The model the first `default-agents` entry for `agent` names, in either
/// supported configuration shape; `None` when that entry names none (or the
/// `default` sentinel), which leaves the model to the agent's own default. A
/// `--model` flag, where a command has one, has already taken precedence.
///
/// The entry is found the way [`choose_session_agent`] chose it, through the
/// same selector parser (so `claude@latest` and surrounding spaces match), and
/// its model is that entry's own: a later entry for the same agent does not
/// fill in a model the first one leaves out. An entry that is not an agent
/// matches nothing here; choosing the agent already reported it.
pub fn configured_session_model(
    agent: AgentSoftware,
    config: &serde_json::Value,
) -> Option<String> {
    let entries = config.get("default-agents")?.as_array()?;
    let entry = entries.iter().find(|entry| {
        entry_software(entry)
            .and_then(|software| {
                parse_agent_selector(software, SelectorSpelling::Configuration).ok()
            })
            .is_some_and(|configured| configured == agent)
    })?;
    entry
        .get("model")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|model| !model.is_empty() && *model != "default")
        .map(str::to_string)
}

/// An entry's agent spelling, in the nested `{ agent = { software } }` or the
/// flat `{ software }` shape.
fn entry_software(entry: &serde_json::Value) -> Option<&str> {
    entry
        .get("agent")
        .and_then(|agent| agent.get("software"))
        .or_else(|| entry.get("software"))
        .and_then(|software| software.as_str())
}

// ---------------------------------------------------------------------------
// The Manager session's agent and model (`manager.agent`, `manager.model`)
// ---------------------------------------------------------------------------

/// The agent and model the Manager session runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerAgentChoice {
    /// The agent software.
    pub agent: AgentSoftware,
    /// The model; `None` leaves it to the agent's own default.
    pub model: Option<String>,
}

/// Why there is no Manager agent.
///
/// Each variant is a fact for the caller to act on. What the server does about
/// [`NoManagerAgent::NotInstalled`] is not settled by the spec and is not
/// decided here (see the variant).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoManagerAgent {
    /// `manager.agent` is unset and no `default-agents` entry gives one: the
    /// spec's "no Manager, and nothing is scheduled; the server logs why".
    /// Carries the `default-agents` resolution's own reason.
    NoDefaultAgent(NoSessionAgent),
    /// `manager.agent` is not a spelling `--agent` accepts (an unknown agent,
    /// or a pinned version a local launch cannot honour).
    Invalid(NoSessionAgent),
    /// `manager.agent` names an agent whose CLI is not installed on this host.
    ///
    /// The spec does not say what follows (open question (c) of 2026-11-11,
    /// asked of the operator): log and schedule nothing, refuse to start, or
    /// fall back to the default agent. The caller must not pick one until it
    /// is answered.
    NotInstalled {
        /// The agent `manager.agent` names.
        agent: AgentSoftware,
    },
}

impl std::fmt::Display for NoManagerAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDefaultAgent(reason) => write!(
                f,
                "there is no Manager session: `manager.agent` is not set and no default agent \
                 resolves ({})",
                reason.default_agents_reason()
            ),
            Self::Invalid(reason) => write!(f, "`manager.agent` is not usable: {reason}"),
            Self::NotInstalled { agent } => write!(
                f,
                "`manager.agent` names {}, whose CLI is not installed on this host",
                agent.cli_arg()
            ),
        }
    }
}

impl std::error::Error for NoManagerAgent {}

impl NoSessionAgent {
    /// The reason in terms of `default-agents` alone, without the `ah session
    /// new` remedies [`Display`](std::fmt::Display) names.
    fn default_agents_reason(&self) -> String {
        let list = |names: &[String]| {
            if names.is_empty() {
                "none".to_string()
            } else {
                names.join(", ")
            }
        };
        match self {
            Self::NotConfigured { available } => format!(
                "`default-agents` names no agent; agents installed here: {}",
                list(available)
            ),
            Self::NoneAvailable {
                configured,
                available,
            } => format!(
                "`default-agents` names {}, and none of them is installed; agents installed \
                 here: {}",
                list(configured),
                list(available)
            ),
            Self::Unknown { value } => {
                format!("`default-agents` names '{value}', which is not an agent")
            }
            Self::VersionPinned { value, version } => format!(
                "`default-agents` names '{value}', pinning version '{version}', which a local \
                 launch cannot honour"
            ),
        }
    }
}

/// Choose the Manager session's agent and model (`specs/Configuration.md` →
/// `[manager]` Section).
///
/// `manager_agent` and `manager_model` are the two keys as the precedence
/// chain resolved them (flag, `--config` file, environment, repo-user, repo,
/// user, system); `config` is the merged document, read for `default-agents`.
///
/// - `manager.agent`, when set, is read as `--agent` spells it and must be
///   installed ([`NoManagerAgent::NotInstalled`] otherwise).
/// - Unset, it is the user's configured default agent: the first
///   `default-agents` entry whose CLI is installed, exactly as
///   [`choose_session_agent`] resolves it for `ah session new`.
/// - `manager.model`, when set, is the model. Unset, it is the model of that
///   same `default-agents` entry, and when the entry names none, the agent's own
///   default (`None`). When `manager.agent` is set no entry was chosen, so the
///   model is the agent's own default.
pub fn choose_manager_agent(
    manager_agent: Option<&str>,
    manager_model: Option<&str>,
    config: &serde_json::Value,
    is_available: &dyn Fn(AgentSoftware) -> bool,
) -> Result<ManagerAgentChoice, NoManagerAgent> {
    let model = manager_model.map(str::trim).filter(|model| !model.is_empty());
    let set_agent = manager_agent.map(str::trim).filter(|agent| !agent.is_empty());
    let (agent, entry_model) = match set_agent {
        Some(set_agent) => {
            let agent = parse_agent_selector(set_agent, SelectorSpelling::CommandLine)
                .map_err(NoManagerAgent::Invalid)?;
            // Unlike `--agent` on `ah session new`, which leaves a missing
            // binary to the launcher, the server starts the Manager on its
            // own, so it must know now. What follows is the caller's.
            if !is_available(agent) {
                return Err(NoManagerAgent::NotInstalled { agent });
            }
            // No `default-agents` entry was chosen, so none gives a model.
            (agent, None)
        }
        None => {
            let agent = choose_session_agent(None, config, is_available)
                .map_err(NoManagerAgent::NoDefaultAgent)?;
            (agent, configured_session_model(agent, config))
        }
    };
    Ok(ManagerAgentChoice {
        agent,
        model: model.map(str::to_string).or(entry_model),
    })
}

#[cfg(test)]
#[path = "agent_selection_tests.rs"]
mod tests;
