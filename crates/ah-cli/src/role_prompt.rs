// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `--role <name>`: the role prompt registry, and how a selected role reaches
//! the agent.
//!
//! `specs/Configuration.md` § "`[prompts]` Section" specifies the registry —
//! six roles, two tiers each, under `ah-lib://roles/<role>/<tier>-prompt.md`,
//! overridable per role under `[prompts.roles.<role>]` — together with the
//! three delivery channels (`lite` appends to the agent's own system prompt,
//! `full` replaces it, `assembly` prepends to the first user turn) and the
//! `auto` rule that picks between them from the adapter's capabilities. The
//! assets have existed since that specification was written; **nothing read
//! them**. This module is the reader.
//!
//! Two halves, deliberately separated:
//!
//! * [`resolve_role`] is **pure**. It takes the merged configuration document
//!   and answers which role, which mode and which asset reference per tier —
//!   or refuses, naming every role it knows. Pure because the refusal is the
//!   deliverable ("an unknown role fails listing the known roles rather than
//!   silently running unconfigured") and a refusal worth testing is a refusal
//!   worth testing without a filesystem.
//! * [`RoleSelection::load`] does the IO: it picks the tier from the mode and
//!   the agent's capabilities, loads the text through the `ah-lib` overlay
//!   chain, and says which channel will carry it.
//!
//! ## Why a channel can be absent, and why that refuses rather than warns
//!
//! The spec's `assembly` fallback is universal *for a launch that has an
//! initial turn*. An empty start — M8's whole point — has none: the session is
//! live and has run no turn, so there is no user message to prepend to. An
//! agent whose adapter can carry neither an appended nor a replaced system
//! prompt therefore cannot be given a role at all in that shape, and
//! [`RolePromptDelivery::Assembly`] with no prompt is reported as a refusal by
//! [`RoleSelection::load`]'s caller rather than dropped. Dropping it would
//! produce exactly the failure `--role` exists to prevent: a session that looks
//! configured and is not.

use std::collections::BTreeSet;

use ah_domain_types::AgentSoftware;
use ah_file_ref::FileRef;
use ah_lib_loader::AhLib;

/// The roles the built-in registry carries, as `ah-lib/roles/` spells them.
///
/// This list is the **directories that exist**, not the wider set of role
/// *labels* the product uses elsewhere. `crates/ah-rest-server/src/budget.rs`
/// prices `synthesizer` and `manager`, and the SDK's `SubSessionRole` still
/// names `coordinator` (renamed to `auditor`, `specs/Coordinator-Agent.md`);
/// none of those has a prompt, and offering one would be a role that resolves
/// to nothing. A deployment that wants one adds `[prompts.roles.<name>]`, which
/// [`known_roles`] then reports as known.
pub const BUILT_IN_ROLES: &[&str] = &[
    "auditor",
    "implementation",
    "planning",
    "research",
    "reviewer",
    "supervisor",
];

/// How the role's instructions are meant to travel, per the specification's
/// "System Prompt Modes & Delivery Channels" table.
///
/// `Auto` is the default: a configuration that states no mode resolves it from
/// the adapter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SystemPromptMode {
    /// Pick from the adapter's capabilities: append, else replace, else
    /// assemble.
    #[default]
    Auto,
    /// Append to the agent's built-in system prompt.
    Lite,
    /// Replace the agent's system prompt.
    Full,
    /// Prepend to the initial user turn.
    Assembly,
}

impl SystemPromptMode {
    /// Parse a configured mode word.
    ///
    /// `fallback` is accepted as the spec's own alias for `assembly`. An
    /// unrecognised word is `None`, and the caller treats it as "this layer
    /// said nothing" — the same trade
    /// [`crate::common_agent_flags::DetachPolicy::parse`] makes, and for the
    /// same reason: refusing to run over a typo in a delivery mode is worse
    /// than resolving the mode from the adapter.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "lite" => Some(Self::Lite),
            "full" => Some(Self::Full),
            "assembly" | "fallback" => Some(Self::Assembly),
            _ => None,
        }
    }

    /// The tier whose asset this mode reads: `full` reads the full prompt,
    /// everything else reads the lite one.
    ///
    /// `assembly` reads `lite` because the assembled text rides in a *user*
    /// turn, where the full prompt's "you are the whole system prompt" framing
    /// would be false.
    #[must_use]
    pub fn tier(self, delivery: RolePromptDelivery) -> &'static str {
        match delivery {
            RolePromptDelivery::Replace => "full",
            RolePromptDelivery::Append | RolePromptDelivery::Assembly => "lite",
        }
    }
}

/// Which channel carries the role prompt for one launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RolePromptDelivery {
    /// The agent's append flag (`--append-system-prompt`).
    Append,
    /// The agent's replace flag (`--system-prompt`).
    Replace,
    /// Prepended to the initial user turn. Needs an initial turn to exist.
    Assembly,
}

impl RolePromptDelivery {
    /// Resolve the channel from the requested mode and what the agent can do.
    ///
    /// The spec's rule, verbatim: `auto` selects `lite` if the adapter supports
    /// appending, otherwise `full` if replacement is supported, otherwise
    /// `assembly`; an explicitly requested `lite`/`full` falls back to
    /// `assembly` when the capability is absent.
    #[must_use]
    pub fn resolve(mode: SystemPromptMode, agent: AgentSoftware) -> Self {
        let append = agent.supports_append_system_prompt();
        let replace = agent.supports_replace_system_prompt();
        match mode {
            SystemPromptMode::Auto => {
                if append {
                    Self::Append
                } else if replace {
                    Self::Replace
                } else {
                    Self::Assembly
                }
            }
            SystemPromptMode::Lite if append => Self::Append,
            SystemPromptMode::Full if replace => Self::Replace,
            _ => Self::Assembly,
        }
    }
}

/// `--role <name>` refused, with everything a caller needs to fix it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownRole {
    /// What the caller asked for.
    pub role: String,
    /// Every role this host knows, built-ins and configured ones together.
    pub known: Vec<String>,
}

impl std::fmt::Display for UnknownRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "unknown --role '{}'. Known roles: {}. Add your own under \
             [prompts.roles.<name>] in the configuration (see \
             specs/Configuration.md § \"[prompts] Section\")",
            self.role,
            self.known.join(", ")
        )
    }
}

impl std::error::Error for UnknownRole {}

/// Which role was selected, how it should travel, and where each tier's text
/// lives — all resolved, nothing read yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleSelection {
    /// The role name, as given and as the configuration spells it.
    pub role: String,
    /// The effective mode after `[prompts.roles.<role>]`, then `[prompts]`,
    /// then the built-in default.
    pub mode: SystemPromptMode,
    /// The `lite` tier's asset reference, `None` to use the built-in
    /// `roles/<role>/lite-prompt.md`.
    pub lite_prompt: Option<String>,
    /// The `full` tier's asset reference, `None` to use the built-in
    /// `roles/<role>/full-prompt.md`.
    pub full_prompt: Option<String>,
}

/// Every role name this host knows: the built-ins plus whatever
/// `[prompts.roles.*]` adds, sorted and de-duplicated.
///
/// Both halves, because either alone would mislead. Reporting only the
/// built-ins hides a deployment's own roles from the one message that is
/// supposed to list what works; reporting only the configured ones would answer
/// "Known roles: " on a host with no `[prompts]` section at all, where all six
/// built-ins do work.
#[must_use]
pub fn known_roles(config: &serde_json::Value) -> Vec<String> {
    let mut names: BTreeSet<String> =
        BUILT_IN_ROLES.iter().map(|role| (*role).to_string()).collect();
    if let Some(table) = role_table(config) {
        names.extend(table.keys().cloned());
    }
    names.into_iter().collect()
}

/// `prompts.roles` out of the merged document, when it is a table.
fn role_table(config: &serde_json::Value) -> Option<&serde_json::Map<String, serde_json::Value>> {
    config.get("prompts")?.get("roles")?.as_object()
}

/// One string key out of a JSON object.
fn string_at(value: Option<&serde_json::Value>, key: &str) -> Option<String> {
    value?.get(key)?.as_str().map(str::to_string)
}

/// Resolve `role` against the merged configuration document.
///
/// Pure: everything it needs is the document and the built-in list, so the
/// refusal and the three-layer precedence are testable without a filesystem or
/// a config file.
///
/// Precedence per key, following `specs/Configuration.md`'s own "Fallback
/// Behavior" list: `prompts.roles.<role>.<key>`, then `prompts.<key>`, then the
/// built-in. A role is **known** when it is a built-in or has a
/// `[prompts.roles.<role>]` table — a role named only in `prompts.lite-prompt`
/// is not a role, it is a global default.
pub fn resolve_role(
    role: &str,
    config: &serde_json::Value,
) -> Result<RoleSelection, Box<UnknownRole>> {
    let role = role.trim();
    let table = role_table(config);
    let entry = table.and_then(|table| table.get(role));
    let is_known = BUILT_IN_ROLES.contains(&role) || entry.is_some();
    if !is_known {
        return Err(Box::new(UnknownRole {
            role: role.to_string(),
            known: known_roles(config),
        }));
    }

    let prompts = config.get("prompts");
    let mode = string_at(entry, "system-prompt-mode")
        .and_then(|value| SystemPromptMode::parse(&value))
        .or_else(|| {
            string_at(prompts, "system-prompt-mode")
                .and_then(|value| SystemPromptMode::parse(&value))
        })
        .unwrap_or_default();

    Ok(RoleSelection {
        role: role.to_string(),
        mode,
        lite_prompt: string_at(entry, "lite-prompt").or_else(|| string_at(prompts, "lite-prompt")),
        full_prompt: string_at(entry, "full-prompt").or_else(|| string_at(prompts, "full-prompt")),
    })
}

/// A role prompt, loaded, with the channel that will carry it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedRolePrompt {
    /// The role, for diagnostics and for the session row.
    pub role: String,
    /// Which channel carries it.
    pub delivery: RolePromptDelivery,
    /// The prompt text.
    pub text: String,
}

impl RoleSelection {
    /// Load the text this selection names for `agent`, and say which channel
    /// carries it.
    pub fn load(&self, agent: AgentSoftware, ah_lib: &AhLib) -> anyhow::Result<LoadedRolePrompt> {
        let delivery = RolePromptDelivery::resolve(self.mode, agent);
        let tier = self.mode.tier(delivery);
        let configured = match tier {
            "full" => self.full_prompt.as_deref(),
            _ => self.lite_prompt.as_deref(),
        };
        let text = match configured {
            Some(reference) => load_reference(reference, ah_lib)?,
            None => ah_lib.role_prompt(&self.role, tier).map_err(|error| {
                anyhow::anyhow!(
                    "failed to load the {tier} system prompt for --role {}: {error}",
                    self.role
                )
            })?,
        };
        anyhow::ensure!(
            !text.trim().is_empty(),
            "the {tier} system prompt for --role {} is empty, so the role would configure \
             nothing",
            self.role
        );
        Ok(LoadedRolePrompt {
            role: self.role.clone(),
            delivery,
            text,
        })
    }
}

/// Load one configured prompt reference.
///
/// Routed through [`FileRef`] rather than string-matched, so an `ah-lib://`
/// value gets that scheme's traversal guard (`../` is refused at parse time)
/// and an unrecognised `ah-…://` scheme fails closed instead of being read as
/// a relative path.
fn load_reference(reference: &str, ah_lib: &AhLib) -> anyhow::Result<String> {
    match FileRef::parse(reference)
        .map_err(|error| anyhow::anyhow!("invalid role prompt reference '{reference}': {error}"))?
    {
        FileRef::Lib { path } => {
            let (category, filename) = path.rsplit_once('/').ok_or_else(|| {
                anyhow::anyhow!(
                    "ah-lib role prompt reference '{reference}' names no asset directory"
                )
            })?;
            ah_lib.load_category_asset(category, filename).map_err(|error| {
                anyhow::anyhow!("failed to load role prompt '{reference}': {error}")
            })
        }
        FileRef::Plain(path) => std::fs::read_to_string(&path)
            .map_err(|error| anyhow::anyhow!("failed to read role prompt '{path}': {error}")),
        FileRef::Db { .. } => anyhow::bail!(
            "role prompt reference '{reference}' names an ah-db:// virtual file, which a \
             launcher cannot resolve without an organization context; use a path or an \
             ah-lib:// asset"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The registry resolves through the three layers
    /// `specs/Configuration.md` declares, and an unknown role is refused
    /// **naming every role that would have worked**.
    ///
    /// The sibling of
    /// `test_role_selects_the_registered_system_prompt_and_an_unknown_role_fails_loudly`
    /// in `crates/ah-cli/src/agent_launchers.rs`, at the layer below it: that
    /// one drives the flag, this one pins the rule. Four things in one cell,
    /// because they are one contract: a built-in role resolves with no
    /// configuration at all; `[prompts.roles.<role>]` overrides the mode and
    /// the asset and makes a *new* role known; `[prompts]` supplies the default
    /// a role did not state; and an unknown role is an error whose message
    /// lists the known roles.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    fn test_the_role_registry_resolves_through_three_configuration_layers() {
        // A built-in role, with no `[prompts]` section anywhere: `auto`, and the
        // built-in asset for both tiers.
        let bare = json!({});
        let reviewer = resolve_role("reviewer", &bare).expect("reviewer is a built-in role");
        assert_eq!(reviewer.role, "reviewer");
        assert_eq!(reviewer.mode, SystemPromptMode::Auto);
        assert_eq!(reviewer.lite_prompt, None);
        assert_eq!(reviewer.full_prompt, None);

        // The configuration owns the mode and the assets, per role, and a role
        // the configuration adds is a role.
        let configured = json!({
            "prompts": {
                "system-prompt-mode": "assembly",
                "lite-prompt": "ah-lib://AH-lite-system-prompt.md",
                "roles": {
                    "reviewer": {
                        "system-prompt-mode": "full",
                        "full-prompt": "ah-lib://roles/reviewer/full-prompt.md",
                    },
                    "house-style": {
                        "lite-prompt": "/etc/ah/house-style.md",
                    },
                },
            },
        });
        let reviewer = resolve_role("reviewer", &configured).expect("reviewer");
        assert_eq!(reviewer.mode, SystemPromptMode::Full);
        assert_eq!(
            reviewer.full_prompt.as_deref(),
            Some("ah-lib://roles/reviewer/full-prompt.md")
        );
        // The role stated no `lite-prompt`, so the `[prompts]` default applies
        // rather than the built-in — the second layer really is consulted.
        assert_eq!(
            reviewer.lite_prompt.as_deref(),
            Some("ah-lib://AH-lite-system-prompt.md")
        );

        // A role with only an asset override inherits the global mode.
        let house = resolve_role("house-style", &configured).expect("a configured role is a role");
        assert_eq!(house.mode, SystemPromptMode::Assembly);
        assert_eq!(house.lite_prompt.as_deref(), Some("/etc/ah/house-style.md"));

        // A built-in role with no table of its own still picks up the global
        // mode, which is the layer a per-role test alone would not reach.
        let planning = resolve_role("planning", &configured).expect("planning");
        assert_eq!(planning.mode, SystemPromptMode::Assembly);

        // And the refusal. Premise first: the same spelling with a table *is*
        // accepted, so what follows is about the name and not about the shape
        // of this document.
        let error = *resolve_role("nonsense", &configured).expect_err("nonsense is not a role");
        assert_eq!(error.role, "nonsense");
        let message = error.to_string();
        for role in BUILT_IN_ROLES {
            assert!(
                message.contains(role),
                "the refusal lists the built-in role {role}: {message}"
            );
        }
        assert!(
            message.contains("house-style"),
            "the refusal lists a configured role too, or it tells a deployment its own \
             roles do not exist: {message}"
        );
        assert!(
            message.contains("nonsense"),
            "the refusal names what was asked for: {message}"
        );
        // Not silent, and not a success.
        assert!(
            resolve_role("Reviewer", &configured).is_err(),
            "role names are exact"
        );

        // An unrecognised mode word is "this layer said nothing", not a refusal
        // and not a silent `assembly`.
        assert_eq!(SystemPromptMode::parse("sideways"), None);
        let typo = json!({
            "prompts": { "roles": { "reviewer": { "system-prompt-mode": "sideways" } } },
        });
        assert_eq!(
            resolve_role("reviewer", &typo).expect("reviewer").mode,
            SystemPromptMode::Auto,
            "a typo'd mode falls through to the default rather than refusing the launch"
        );
    }

    /// The delivery channel is the specification's own `auto` rule over the
    /// adapter's capabilities, and the three modes are three predicates.
    ///
    /// Fails if `auto` ignores what the agent can do (which is how a role gets
    /// parsed, printed and never delivered), or if an explicitly requested
    /// `lite`/`full` is honoured against an adapter that cannot carry it.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    fn test_the_delivery_channel_follows_the_adapters_capability() {
        // Claude carries both, so `auto` prefers appending — the spec's order.
        assert!(AgentSoftware::Claude.supports_append_system_prompt());
        assert!(AgentSoftware::Claude.supports_replace_system_prompt());
        assert_eq!(
            RolePromptDelivery::resolve(SystemPromptMode::Auto, AgentSoftware::Claude),
            RolePromptDelivery::Append
        );
        assert_eq!(
            RolePromptDelivery::resolve(SystemPromptMode::Full, AgentSoftware::Claude),
            RolePromptDelivery::Replace
        );
        assert_eq!(
            RolePromptDelivery::resolve(SystemPromptMode::Assembly, AgentSoftware::Claude),
            RolePromptDelivery::Assembly,
            "an explicit `assembly` is honoured even where a channel exists"
        );

        // An agent with neither capability falls back to assembly from every
        // mode, including the two that name a channel it does not have.
        assert!(!AgentSoftware::Gemini.supports_append_system_prompt());
        assert!(!AgentSoftware::Gemini.supports_replace_system_prompt());
        for mode in [
            SystemPromptMode::Auto,
            SystemPromptMode::Lite,
            SystemPromptMode::Full,
            SystemPromptMode::Assembly,
        ] {
            assert_eq!(
                RolePromptDelivery::resolve(mode, AgentSoftware::Gemini),
                RolePromptDelivery::Assembly,
                "{mode:?} on an adapter with no system-prompt channel"
            );
        }

        // The tier follows the channel, not the mode's name: an `assembly`
        // delivery reads the lite prompt, because the text rides in a user turn.
        assert_eq!(
            SystemPromptMode::Full.tier(RolePromptDelivery::Assembly),
            "lite"
        );
        assert_eq!(
            SystemPromptMode::Full.tier(RolePromptDelivery::Replace),
            "full"
        );
        assert_eq!(
            SystemPromptMode::Auto.tier(RolePromptDelivery::Append),
            "lite"
        );
    }

    /// Every built-in role has both tiers on disk, loadable through the
    /// `ah-lib` chain.
    ///
    /// Fails if [`BUILT_IN_ROLES`] names a role whose assets were renamed or
    /// removed — a list that advertises a role the loader cannot load is worse
    /// than a short list, because the refusal message would recommend it.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    fn test_every_built_in_role_has_both_tiers_on_disk() {
        let ah_lib = AhLib::default();
        for role in BUILT_IN_ROLES {
            for tier in ["lite", "full"] {
                let text = ah_lib
                    .role_prompt(role, tier)
                    .unwrap_or_else(|error| panic!("roles/{role}/{tier}-prompt.md: {error}"));
                assert!(
                    text.trim().len() > 100,
                    "roles/{role}/{tier}-prompt.md is too short to be a system prompt"
                );
            }
        }
        // And the loader really is answering per role rather than returning one
        // shared document: two roles' prompts differ.
        assert_ne!(
            ah_lib.role_prompt("reviewer", "lite").expect("reviewer"),
            ah_lib.role_prompt("implementation", "lite").expect("implementation"),
        );
        // …and per TIER, which is the half a per-role assertion is blind to: a
        // loader that interpolated the role and hard-coded one tier would
        // answer plausibly for every call above. Mutating exactly that killed
        // nothing until this assertion existed.
        for role in BUILT_IN_ROLES {
            assert_ne!(
                ah_lib.role_prompt(role, "lite").expect("lite"),
                ah_lib.role_prompt(role, "full").expect("full"),
                "roles/{role}'s two tiers are two documents"
            );
        }
    }
}
