// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared Agent Configuration: the `[agent-config]` section
//! (`specs/Shared-Agent-Configuration/README.md`; milestone SAC-M1).
//!
//! Slash commands, instructions and rules, skills, MCP servers, subagents,
//! hooks, permissions and session settings, declared once in Agent Harbor's
//! configuration and translated into each launched agent's native form (the
//! translation is SAC-M2 onwards, in `ah-agents`).
//!
//! Three parts:
//!
//! - [`schema`]: the per-layer types, which the configuration schema is
//!   generated from (`specs/config.schema.expected.json`);
//! - [`validate`]: what the schema cannot say (names, the template language,
//!   rule syntax, neutral tool names), run by the loader on every layer;
//! - [`resolve`]: the section's merge over every layer, the consent gate for
//!   the security-critical values a repository or workspace layer introduces,
//!   and the `--explain` text;
//! - [`defaults`]: the check of the defaults that ship in ah-lib (the model
//!   tiers), merged into the built-in defaults layer by the loader.
//!
//! Every key of the section is **task-scoped**
//! (`specs/Configuration.md` § "Key scopes: daemon-wide and task-scoped
//! keys"): it is resolved per task from that task's own layers, so a daemon
//! started anywhere applies each task's own values. [`KEY_SCOPE`] states it
//! for the scope table CKS-M1 introduces.

pub mod agents;
pub mod defaults;
pub mod launcher_env;
pub mod launcher_owned;
pub mod resolve;
pub mod schema;
pub mod validate;

pub use resolve::{
    AgentConfigFault, AgentConfigResolution, ConsentLookup, ConsentQuery, DeprecatedUse, FormNote,
    IgnoredValue, LayerRef, NativeLeaf, NoConsent, RemovedItem, ResolvedAgentSandbox,
    ResolvedAgentSettings, ResolvedItem, ResolvedLsp, ResolvedToolEnvironment,
    SecurityCriticalValue, SecurityState, Sourced, resolve_agent_config,
};
pub use schema::*;

/// The section's top-level key.
pub const AGENT_CONFIG_SECTION: &str = "agent-config";

/// The scope of every `agent-config` key: `task`
/// (`specs/Configuration.md` § "The scopes (proposed)").
pub const KEY_SCOPE: &str = "task";

/// The reserved name of the implicit Extension the resolved section becomes at
/// launch (`specs/Shared-Agent-Configuration/README.md` § "One translator").
pub const IMPLICIT_EXTENSION_NAME: &str = "agent-config";

/// What every named item (`commands.<name>`, `rules.<name>`, `skills.<name>`,
/// `mcp-servers.<name>`, `subagents.<name>`) and every hook entry shares: an
/// `enabled` switch, and the distinction between a **toggle** (a table that
/// sets only `enabled`) and a **definition** (anything else).
///
/// A definition from a higher layer replaces a lower layer's definition of the
/// same name whole; a toggle changes only whether the inherited definition is
/// in effect (`specs/Shared-Agent-Configuration/README.md` § The model).
pub trait NamedEntry: Clone + PartialEq + Default + serde::Serialize {
    /// The `enabled` field as written.
    fn enabled_field(&self) -> Option<bool>;

    /// The entry with `enabled` cleared.
    fn without_enabled(&self) -> Self;

    /// Whether the table sets `enabled` and nothing else.
    fn is_toggle(&self) -> bool {
        self.enabled_field().is_some() && self.without_enabled() == Self::default()
    }

    /// Whether the definition is enabled (`enabled` defaults to `true`).
    fn is_enabled(&self) -> bool {
        self.enabled_field().unwrap_or(true)
    }
}

macro_rules! named_entry {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl NamedEntry for $ty {
                fn enabled_field(&self) -> Option<bool> {
                    self.enabled
                }

                fn without_enabled(&self) -> Self {
                    Self {
                        enabled: None,
                        ..self.clone()
                    }
                }
            }
        )+
    };
}

named_entry!(
    CommandEntry,
    RuleEntry,
    SkillEntry,
    McpServerEntry,
    SubagentEntry,
    OutputStyleEntry,
    LspServerEntry
);

impl NamedEntry for HookEntry {
    fn enabled_field(&self) -> Option<bool> {
        self.enabled
    }

    fn without_enabled(&self) -> Self {
        Self {
            enabled: None,
            ..self.clone()
        }
    }

    /// A hook toggle names the entry it changes by `id`, so `id` and
    /// `enabled` alone are still a toggle.
    fn is_toggle(&self) -> bool {
        self.enabled.is_some()
            && Self {
                id: None,
                enabled: None,
                ..self.clone()
            } == Self::default()
    }
}

/// Whether a hook command carries nothing to run.
pub fn hook_command_is_empty(command: &HookCommand) -> bool {
    match command {
        HookCommand::Shell(text) => text.trim().is_empty(),
        HookCommand::Argv(argv) => argv.first().is_none_or(|program| program.trim().is_empty()),
    }
}
