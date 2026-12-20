// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The agent names of Shared Agent Configuration
//! (`specs/Shared-Agent-Configuration/Agent-Specific.md` § Agent names).
//!
//! Shared Agent Configuration names an agent in its keys
//! (`agent-config.agents.<agent>.*`, `agent-config.model-tiers.<tier>.<agent>`)
//! and in the `agents = [...]` lists of its items. Those names follow the
//! *`-cli` rule*, which differs from the `ah <agent>` launcher spellings on
//! purpose:
//!
//! - the bare product name is the GUI application (`cursor`, `antigravity`);
//! - `<name>-cli` is the command-line agent (`cursor-cli`, `antigravity-cli`);
//! - `<name>-gui` and `<name>-app` are aliases of the GUI application;
//! - the vendor's own binary name is an alias of the agent it launches
//!   (`cursor-agent`, `agy`, `mcode`);
//! - a distribution of a GUI application under another name gets a distinct
//!   alias of its own (`grok-build-app`, the Homebrew cask that installs
//!   Cursor as "Grok Build"), never a name another agent already answers to
//!   (`grok-build` is xAI's command-line agent, `grok`).
//!
//! The launchers keep the vendor binary's name for the user's muscle memory
//! (`ah cursor` runs the Cursor CLI, `ah agy` the Antigravity CLI), so
//! [`AgentSoftware::cli_arg`] and [`AgentSoftware::from_str_flexible`] are
//! not the configuration names and must not be used to read one: a
//! configuration name is read with [`config_agent`] only.
//!
//! The table is here rather than in the configuration crate because the
//! configuration facet (`ah-scenario-format`) spells its keys with the same
//! names and does not depend on the configuration types.

use crate::AgentSoftware;

/// One agent as Shared Agent Configuration names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigAgentName {
    /// The canonical name: what the schema, the launch report and
    /// `ah config --explain` show.
    pub name: &'static str,
    /// The agent software this name configures.
    pub software: AgentSoftware,
    /// The other spellings accepted for it, read exactly as [`Self::name`].
    pub aliases: &'static [&'static str],
}

impl ConfigAgentName {
    /// Whether the agent is a GUI application (a bare product name under the
    /// `-cli` rule), which has no session-private settings file.
    pub const fn is_gui(&self) -> bool {
        matches!(
            self.software,
            AgentSoftware::Cursor | AgentSoftware::Antigravity
        )
    }

    /// Every spelling of the agent: its name, then its aliases.
    pub fn spellings(&self) -> impl Iterator<Item = &'static str> {
        std::iter::once(self.name).chain(self.aliases.iter().copied())
    }
}

/// Every agent Shared Agent Configuration configures, in the order of
/// `Agent-Specific.md` § The agent table. An agent whose configuration name
/// is its binary's name (`claude`, `codex`, `goose`, …) has no binary-name
/// alias; `claude-code` is the product name, kept from before the rule.
pub const CONFIG_AGENT_NAMES: &[ConfigAgentName] = &[
    entry("claude", AgentSoftware::Claude, &["claude-code"]),
    entry("codex", AgentSoftware::Codex, &[]),
    entry("gemini", AgentSoftware::Gemini, &[]),
    entry("qwen", AgentSoftware::Qwen, &[]),
    entry("copilot", AgentSoftware::Copilot, &[]),
    // The Cursor CLI's binary is `cursor-agent`
    // (specs/3rd-Party-Agents/Cursor-CLI.md).
    entry("cursor-cli", AgentSoftware::CursorCli, &["cursor-agent"]),
    entry("opencode", AgentSoftware::Opencode, &[]),
    entry("amp", AgentSoftware::Amp, &[]),
    entry("goose", AgentSoftware::Goose, &[]),
    entry("grok", AgentSoftware::Grok, &[]),
    // The Antigravity CLI's binary is `agy`
    // (specs/3rd-Party-Agents/AntiGravity.md).
    entry("antigravity-cli", AgentSoftware::AntiGravity, &["agy"]),
    entry("muse", AgentSoftware::Muse, &[]),
    entry("zcode", AgentSoftware::Zcode, &[]),
    // MiniMax Code's binary is `mcode`
    // (specs/3rd-Party-Agents/MiniMax-Code.md).
    entry("minimax-code", AgentSoftware::MinimaxCode, &["mcode"]),
    // The GUI applications: the bare product names. Their binaries are
    // `cursor` and `antigravity`, the names themselves. Cursor is also
    // distributed as "Grok Build" (Homebrew cask `grok-build-app`, Cursor's
    // bundle id): the cask's name is its alias (the operator's decision of
    // 2026-12-18, "Add a distinct alias"), while `grok-build`, the shim that
    // distribution installs, stays the launcher's name for xAI's `grok`.
    entry(
        "cursor",
        AgentSoftware::Cursor,
        &["cursor-gui", "cursor-app", "grok-build-app"],
    ),
    entry(
        "antigravity",
        AgentSoftware::Antigravity,
        &["antigravity-gui", "antigravity-app"],
    ),
];

const fn entry(
    name: &'static str,
    software: AgentSoftware,
    aliases: &'static [&'static str],
) -> ConfigAgentName {
    ConfigAgentName {
        name,
        software,
        aliases,
    }
}

/// The agent a configuration spelling names: its canonical name or one of
/// its aliases, matched exactly (configuration keys are case-sensitive, and
/// a looser match would let `Cursor` mean what `cursor` does not).
pub fn config_agent(spelling: &str) -> Option<&'static ConfigAgentName> {
    CONFIG_AGENT_NAMES
        .iter()
        .find(|agent| agent.name == spelling || agent.aliases.contains(&spelling))
}

/// The configuration entry of `software`, or `None` for agent software that
/// Shared Agent Configuration does not configure (ACP, the cloud agents).
pub fn config_agent_of(software: AgentSoftware) -> Option<&'static ConfigAgentName> {
    CONFIG_AGENT_NAMES.iter().find(|agent| agent.software == software)
}

/// The canonical configuration name of `software`; for agent software
/// without one, its launcher spelling, so a key built from it names no
/// configured agent.
pub fn config_agent_name(software: AgentSoftware) -> &'static str {
    config_agent_of(software).map_or_else(|| software.cli_arg(), |agent| agent.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every alias of the `-cli` rule, and each binary-name alias, reads as
    /// the agent the operator's rule assigns it (Agent-Specific.md § Agent
    /// names).
    #[test]
    fn every_spelling_names_its_agent() {
        let expected: &[(&str, &str, AgentSoftware)] = &[
            ("claude", "claude", AgentSoftware::Claude),
            ("claude-code", "claude", AgentSoftware::Claude),
            ("cursor", "cursor", AgentSoftware::Cursor),
            ("cursor-gui", "cursor", AgentSoftware::Cursor),
            ("cursor-app", "cursor", AgentSoftware::Cursor),
            ("grok-build-app", "cursor", AgentSoftware::Cursor),
            ("cursor-cli", "cursor-cli", AgentSoftware::CursorCli),
            ("cursor-agent", "cursor-cli", AgentSoftware::CursorCli),
            ("antigravity", "antigravity", AgentSoftware::Antigravity),
            ("antigravity-gui", "antigravity", AgentSoftware::Antigravity),
            ("antigravity-app", "antigravity", AgentSoftware::Antigravity),
            (
                "antigravity-cli",
                "antigravity-cli",
                AgentSoftware::AntiGravity,
            ),
            ("agy", "antigravity-cli", AgentSoftware::AntiGravity),
            ("minimax-code", "minimax-code", AgentSoftware::MinimaxCode),
            ("mcode", "minimax-code", AgentSoftware::MinimaxCode),
        ];
        for (spelling, name, software) in expected {
            let agent = config_agent(spelling).unwrap_or_else(|| panic!("`{spelling}` is unknown"));
            assert_eq!(agent.name, *name, "`{spelling}`");
            assert_eq!(agent.software, *software, "`{spelling}`");
        }
    }

    /// The bare product names are the GUI applications here, while the
    /// launcher's `--agent` parsing keeps reading them as the vendor
    /// binaries do: `ah cursor` is the Cursor CLI.
    #[test]
    fn bare_names_are_the_gui_while_the_launcher_spelling_is_unchanged() {
        assert!(config_agent("cursor").is_some_and(ConfigAgentName::is_gui));
        assert!(config_agent("antigravity").is_some_and(ConfigAgentName::is_gui));
        assert!(!config_agent("cursor-cli").is_some_and(ConfigAgentName::is_gui));
        assert!(!config_agent("agy").is_some_and(ConfigAgentName::is_gui));

        assert_eq!(
            AgentSoftware::from_str_flexible("cursor"),
            Some(AgentSoftware::CursorCli)
        );
        assert_eq!(AgentSoftware::Cursor.cli_arg(), "cursor-gui");
        assert_eq!(AgentSoftware::AntiGravity.cli_arg(), "agy");
        assert_eq!(
            AgentSoftware::from_str_flexible("agy"),
            Some(AgentSoftware::AntiGravity)
        );
    }

    /// `grok-build-app` is the Cursor GUI both here and to the launcher
    /// (`--agent grok-build-app`, as `--agent cursor-gui` and
    /// `--agent cursor-app`), while `grok-build` stays the launcher's
    /// spelling of xAI's Grok Build and no configuration name: neither
    /// names two agents.
    #[test]
    fn grok_build_app_is_cursor_and_grok_build_is_not() {
        assert!(config_agent("grok-build-app").is_some_and(ConfigAgentName::is_gui));
        assert_eq!(
            config_agent("grok-build-app").map(|agent| agent.name),
            Some("cursor")
        );
        assert_eq!(config_agent("grok-build"), None);
        assert_eq!(
            AgentSoftware::from_str_flexible("grok-build"),
            Some(AgentSoftware::Grok)
        );
        for spelling in [
            "cursor-gui",
            "cursor-app",
            "grok-build-app",
            "Grok_Build_App",
        ] {
            assert_eq!(
                AgentSoftware::from_str_flexible(spelling),
                Some(AgentSoftware::Cursor),
                "`{spelling}` is the Cursor GUI to the launcher"
            );
        }
    }

    /// Spellings are exact: no case folding, no launcher-only aliases.
    #[test]
    fn spellings_are_exact() {
        for spelling in [
            "Cursor",
            "CURSOR-CLI",
            "cursorcli",
            "anti-gravity",
            "claude_code",
            "",
        ] {
            assert_eq!(config_agent(spelling), None, "`{spelling}`");
        }
    }

    /// No spelling names two agents, each software has one entry, and the
    /// canonical name round-trips.
    #[test]
    fn the_table_is_unambiguous() {
        let mut seen = std::collections::BTreeSet::new();
        for agent in CONFIG_AGENT_NAMES {
            for spelling in agent.spellings() {
                assert!(seen.insert(spelling), "`{spelling}` names two agents");
            }
            assert_eq!(config_agent_of(agent.software), Some(agent));
            assert_eq!(config_agent_name(agent.software), agent.name);
        }
        assert_eq!(config_agent_of(AgentSoftware::Acp), None);
        assert_eq!(
            config_agent_name(AgentSoftware::Acp),
            AgentSoftware::Acp.cli_arg()
        );
    }
}
