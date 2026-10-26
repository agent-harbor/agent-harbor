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
        let raw = match configured {
            Some(reference) => load_reference(reference, ah_lib)?,
            None => ah_lib.role_prompt(&self.role, tier).map_err(|error| {
                anyhow::anyhow!(
                    "failed to load the {tier} system prompt for --role {}: {error}",
                    self.role
                )
            })?,
        };
        let text = expand_includes(&raw, ah_lib).map_err(|error| {
            anyhow::anyhow!(
                "the {tier} system prompt for --role {} could not be assembled: {error}",
                self.role
            )
        })?;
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

/// The marker a role prompt uses to pull in a shared fragment:
/// `<!-- ah-lib:include roles/fragments/<name>.md -->`.
///
/// An HTML comment rather than a brace placeholder, for two reasons measured
/// rather than preferred. The twelve role prompts are Markdown documents that
/// the docs tooling renders and `markdownlint` checks, and a comment is
/// invisible to both; and `{{...}}` is already the spelling the *workflow*
/// templates use for variables substituted by
/// `packages/workflow-sdk`'s `renderTemplate`, so reusing it here would make
/// one spelling mean two mechanisms in two neighbouring asset trees.
const INCLUDE_OPEN: &str = "<!-- ah-lib:include ";
/// The marker's closing delimiter.
const INCLUDE_CLOSE: &str = " -->";

/// Expand every `ah-lib:include` marker in a role prompt, once.
///
/// ## Why this exists at all
///
/// Six roles times two tiers is twelve prompts, and what being a session makes
/// possible belongs in every one of them. There was no include mechanism for
/// role prompts, so the alternative was twelve hand-maintained copies — and
/// that alternative was *tried*: the campaign that wrote this text added it to
/// `roles/implementation/` by hand as a stopgap, and by the time the other five
/// roles were reached two of the three commands the stopgap named were already
/// wrong. `ah-lib/workflows/fragments/` is the existing precedent for shared
/// prompt text; this is the same idea at the one reader role prompts have.
///
/// ## One pass, deliberately
///
/// A fragment may not itself include. Expansion runs once over the role
/// prompt's own text, and a marker that survives — which can only be a marker
/// *inside a fragment* — is an error rather than a second round. Recursion
/// would need a cycle guard and a depth bound to be safe, and the thing it
/// would buy is a fragment tree nobody has asked for. The refusal says which
/// fragment carried the nested marker, so the mistake is one message rather
/// than a mystery.
///
/// ## A missing fragment refuses rather than degrades
///
/// The point of the fragment is that the agent is told something it would
/// otherwise never learn. A prompt delivered with the marker dropped, or with
/// the marker left in as literal text, is a prompt that looks configured and
/// is not — the exact failure `--role` itself exists to prevent
/// (`specs/Configuration.md` § "Fallback Behavior"). So an unresolvable
/// fragment fails the launch, the same way
/// `ah-lib/loops/program/workspace.ts`'s `readLoopDesignGuidance` throws
/// rather than authoring a program from a prompt with its design guidance cut
/// out.
///
/// # Errors
///
/// Returns an error when a marker is unterminated, names something other than
/// a path under `ah-lib`, cannot be loaded through the overlay chain, resolves
/// to empty text, or itself contains a marker.
pub fn expand_includes(text: &str, ah_lib: &AhLib) -> anyhow::Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(INCLUDE_OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + INCLUDE_OPEN.len()..];
        let end = after.find(INCLUDE_CLOSE).ok_or_else(|| {
            anyhow::anyhow!(
                "an `{}` marker is never closed with `{INCLUDE_CLOSE}`",
                INCLUDE_OPEN.trim()
            )
        })?;
        let reference = after[..end].trim();
        let fragment = load_fragment(reference, ah_lib)?;
        anyhow::ensure!(
            !fragment.contains(INCLUDE_OPEN),
            "the fragment '{reference}' itself carries an include marker, and expansion is one \
             pass: a fragment is shared prompt text, not a tree of them"
        );
        out.push_str(fragment.trim_end());
        rest = &after[end + INCLUDE_CLOSE.len()..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Load one fragment named by an include marker.
///
/// The reference is an `ah-lib`-relative path (`roles/fragments/<name>.md`),
/// routed through [`FileRef`] with the `ah-lib://` scheme supplied here. That
/// is not decoration: it is what applies the scheme's traversal guard, so a
/// marker cannot name `../../../etc/passwd`, and it is what keeps a marker from
/// reading an arbitrary absolute path off the launching machine. A role prompt
/// is an *overridable asset* — a project drops its own into an overlay — so the
/// text that drives this function is not necessarily text this repository
/// wrote.
fn load_fragment(reference: &str, ah_lib: &AhLib) -> anyhow::Result<String> {
    anyhow::ensure!(
        !reference.is_empty(),
        "an `{}` marker names no fragment",
        INCLUDE_OPEN.trim()
    );
    anyhow::ensure!(
        !reference.contains("://"),
        "an include marker names an ah-lib-relative path such as \
         `roles/fragments/session-capabilities.md`, and '{reference}' names a URI: the marker \
         resolves through the ah-lib overlay chain and nothing else, so a scheme here would be \
         a second resolution rule for one spelling"
    );
    let text = load_reference(&format!("ah-lib://{reference}"), ah_lib)
        .map_err(|error| anyhow::anyhow!("include '{reference}': {error}"))?;
    anyhow::ensure!(
        !text.trim().is_empty(),
        "the fragment '{reference}' is empty, so including it would silently drop the section \
         it is supposed to carry"
    );
    Ok(text)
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// Expansion is one pass over the role prompt's own text, it refuses
    /// everything it cannot resolve, and it refuses a marker that tries to
    /// leave the `ah-lib` tree.
    ///
    /// Six rows in one cell because they are one contract, and the three
    /// refusals are the half that matters: a role prompt is an *overridable*
    /// asset, so the text driving [`expand_includes`] is not necessarily text
    /// this repository wrote. The "degrades" rows are what make the whole
    /// mechanism worth more than twelve copies — a marker silently dropped, or
    /// left in as literal text, is a prompt that looks configured and is not,
    /// which is the failure `--role` itself exists to prevent.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_an_include_marker_is_expanded_once_and_refuses_what_it_cannot_resolve() {
        let ah_lib = AhLib::default();

        // 1. A marker is replaced by the fragment, in place, with the
        //    surrounding text kept.
        let expanded = expand_includes(
            "# Head\n\n<!-- ah-lib:include roles/fragments/session-capabilities-lite.md -->\n\n# Tail\n",
            &ah_lib,
        )
        .expect("the built-in lite fragment resolves");
        assert!(
            expanded.starts_with("# Head\n"),
            "text before the marker must survive: {expanded}"
        );
        assert!(
            expanded.trim_end().ends_with("# Tail"),
            "text after the marker must survive: {expanded}"
        );
        assert!(
            expanded.contains("ah agent command fork"),
            "the fragment's text must be what replaced the marker: {expanded}"
        );
        assert!(
            !expanded.contains(INCLUDE_OPEN),
            "no marker may survive expansion: {expanded}"
        );

        // 2. Two markers in one document are both expanded — a loop, not a
        //    single `find`.
        let twice = expand_includes(
            "<!-- ah-lib:include roles/fragments/session-capabilities-lite.md -->\nmiddle\n<!-- ah-lib:include roles/fragments/session-capabilities-lite.md -->\n",
            &ah_lib,
        )
        .expect("both markers resolve");
        assert_eq!(
            twice.matches("ah agent command fork").count(),
            2,
            "each marker is its own expansion: {twice}"
        );

        // 3. Text with no marker is returned unchanged, so the expansion is
        //    inert for a prompt that does not use it.
        let plain = "# Just a prompt\n\nNo markers here.\n";
        assert_eq!(
            expand_includes(plain, &ah_lib).expect("no marker is not an error"),
            plain
        );

        // 4. A fragment that does not exist REFUSES. Degrading here is the
        //    whole defect: the launch would deliver a prompt missing the
        //    section the marker exists to carry.
        let missing = expand_includes(
            "<!-- ah-lib:include roles/fragments/not-a-file.md -->",
            &ah_lib,
        )
        .expect_err("an unresolvable fragment must refuse");
        let missing = format!("{missing:#}");
        assert!(
            missing.contains("roles/fragments/not-a-file.md"),
            "the refusal must name the fragment it could not load: {missing}"
        );

        // 5. An unterminated marker refuses rather than swallowing the rest of
        //    the document into a path.
        let unterminated = expand_includes(
            "<!-- ah-lib:include roles/fragments/session-capabilities-lite.md\n\nmore prose\n",
            &ah_lib,
        )
        .expect_err("an unterminated marker must refuse");
        assert!(
            format!("{unterminated:#}").contains("never closed"),
            "the refusal must say the marker is unterminated: {unterminated:#}"
        );

        // 6. A marker cannot climb out of the ah-lib tree, nor name a URI of
        //    its own. Both are refused at parse time by the `ah-lib://`
        //    scheme's own guard rather than by a string check here, which is
        //    why the marker is routed through `FileRef` instead of being joined
        //    onto a path.
        let traversal = expand_includes("<!-- ah-lib:include ../../../etc/passwd -->", &ah_lib)
            .expect_err("a traversing marker must refuse");
        assert!(
            format!("{traversal:#}").contains("passwd"),
            "the refusal must name what was asked for: {traversal:#}"
        );
        let scheme = expand_includes("<!-- ah-lib:include file:///etc/passwd -->", &ah_lib)
            .expect_err("a marker naming a URI must refuse");
        assert!(
            format!("{scheme:#}").contains("names a URI"),
            "the refusal must say why a scheme is not accepted: {scheme:#}"
        );
    }

    /// A fragment that itself carries an include marker is refused, naming the
    /// fragment.
    ///
    /// Driven through an **overlay**, because the built-in fragments do not nest
    /// and cannot be made to from inside the test — and a role prompt is an
    /// overridable asset, so a project dropping its own fragment into an
    /// overlay is exactly how a nested marker would arrive in production. This
    /// is the one row of [`expand_includes`]'s contract that no assertion over
    /// the shipped files can reach: with the guard removed the marker survives
    /// into the delivered prompt as literal text, which is the "looks
    /// configured and is not" failure the whole mechanism exists to prevent.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_fragment_that_nests_an_include_is_refused() {
        let overlay = tempfile::tempdir().expect("tempdir");
        let fragments = overlay.path().join("roles/fragments");
        std::fs::create_dir_all(&fragments).expect("create the overlay's fragment directory");
        std::fs::write(
            fragments.join("nesting.md"),
            "## Nesting\n\n<!-- ah-lib:include roles/fragments/session-capabilities-lite.md -->\n",
        )
        .expect("write a nesting fragment");
        let ah_lib = AhLib::new(None, Some(overlay.path().to_path_buf()));
        // The premise: the overlay really is being read, or the refusal below
        // would be about a missing file instead of about nesting.
        assert!(
            ah_lib
                .load_category_asset("roles/fragments", "nesting.md")
                .expect("the overlay's fragment resolves")
                .contains("Nesting"),
            "the overlay must be the one answering"
        );
        let error = expand_includes(
            "<!-- ah-lib:include roles/fragments/nesting.md -->",
            &ah_lib,
        )
        .expect_err("a fragment that nests an include must be refused");
        let error = format!("{error:#}");
        assert!(
            error.contains("roles/fragments/nesting.md"),
            "the refusal must name the fragment that nested: {error}"
        );
        assert!(
            error.contains("one pass"),
            "the refusal must say why: {error}"
        );
    }

    /// Every working role prompt, at **both** tiers and **after expansion**,
    /// tells its reader that it can fork itself — and the lite tier stays the
    /// smaller of the two documents.
    ///
    /// Asserted over [`BUILT_IN_ROLES`] rather than over one file, because the
    /// failure this guards against is a *seventh* role added later without the
    /// marker: twelve hand-maintained copies is what the fragment replaced, and
    /// a thirteenth copy nobody wrote is the same drift from the other end.
    ///
    /// The second half is "the lite variant stays lite". It is stated as a
    /// relation rather than as a byte count because the relation is the reason
    /// the tier exists: `lite` is appended to a vendor's own system prompt and
    /// competes with it for attention, so a lite prompt that outgrew its full
    /// sibling would have stopped being the lite one whatever its absolute
    /// size. The absolute bound on the fragment is asserted in
    /// `ah-lib/tests/role-prompt-capabilities.test.ts`, at the layer that can
    /// read the fragment file itself.
    ///
    /// **Driven through [`RoleSelection::load`] rather than through
    /// [`expand_includes`] directly**, and that is the whole difference between
    /// this cell and a vacuous one. Measured: with `load`'s call to
    /// `expand_includes` replaced by the raw text, a version of this cell that
    /// called `expand_includes` itself stayed green — the rule was pinned and
    /// the *reader* was not, which is the shape five of M8's eight unpinned
    /// sites had. Both tiers go through `load` here, each by the mode that
    /// selects it, so the tier interpolation and the expansion are exercised by
    /// the function production calls.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_every_working_role_prompt_states_the_in_session_capabilities() {
        let ah_lib = AhLib::default();
        for role in BUILT_IN_ROLES {
            let mut sizes = Vec::new();
            for (tier, mode, expected) in [
                ("lite", SystemPromptMode::Lite, RolePromptDelivery::Append),
                ("full", SystemPromptMode::Full, RolePromptDelivery::Replace),
            ] {
                let raw = ah_lib
                    .role_prompt(role, tier)
                    .unwrap_or_else(|error| panic!("roles/{role}/{tier}-prompt.md: {error}"));
                let loaded = RoleSelection {
                    role: (*role).to_string(),
                    mode,
                    lite_prompt: None,
                    full_prompt: None,
                }
                .load(AgentSoftware::Claude, &ah_lib)
                .unwrap_or_else(|error| panic!("roles/{role}/{tier}-prompt.md: {error:#}"));
                // The premise: this really is the tier under test. Without it a
                // mode that resolved to the wrong channel would silently make
                // both iterations assert about one document.
                assert_eq!(
                    loaded.delivery, expected,
                    "roles/{role}: the {tier} tier must reach the agent on the {expected:?} \
                     channel"
                );
                let text = loaded.text;
                // The command, because the capability is the deliverable and a
                // heading alone would pass with the commands cut out.
                assert!(
                    text.contains("ah agent command fork"),
                    "roles/{role}/{tier}-prompt.md does not tell its reader how to fork itself"
                );
                assert!(
                    text.contains("ah agent command message"),
                    "roles/{role}/{tier}-prompt.md does not tell its reader it can ask a peer"
                );
                assert!(
                    text.contains("ah agent issue confirmed"),
                    "roles/{role}/{tier}-prompt.md does not tell its reader how to report a \
                     confirmed defect"
                );
                // And it arrived through the fragment rather than by being
                // pasted in: the raw file carries a marker and no capability
                // text of its own. This is the assertion that keeps the twelve
                // copies from coming back one role at a time.
                assert!(
                    raw.contains(INCLUDE_OPEN),
                    "roles/{role}/{tier}-prompt.md must carry the shared fragment's include \
                     marker, not a copy of its text"
                );
                assert!(
                    !raw.contains("ah agent command fork"),
                    "roles/{role}/{tier}-prompt.md carries a COPY of the capability text; the \
                     fragment is the one writer of it"
                );
                sizes.push(text.len());
            }
            assert!(
                sizes[0] < sizes[1],
                "roles/{role}: the lite prompt ({} bytes) must stay smaller than the full one \
                 ({} bytes) after expansion",
                sizes[0],
                sizes[1],
            );
        }
    }

    /// The system prompt **directs agents to the Notifications guide**, and
    /// the guide states the compaction trigger for `--with-request`
    /// (`specs/Agent-Notification-Channel.md` § "3. Messages addressed to this
    /// agent": "the agent-facing guide states the compaction trigger
    /// explicitly, and the system prompt directs agents to that guide").
    ///
    /// Without both halves the flag exists and is never reached at the moment
    /// it is needed: an agent whose context was compacted no longer holds the
    /// question an answer refers to, and nothing in front of it says that the
    /// retrieval command can return the question too.
    ///
    /// Asserted on every working role at both tiers, **after expansion through
    /// [`RoleSelection::load`]** — the function production calls to build the
    /// system prompt — and on the sub-session reporting fragment that a
    /// launched sub-session receives as its system prompt with no role. The
    /// guide is read through the same [`AhLib`] resolution, so the pointer is
    /// proven to resolve to a shipped asset, not merely to name a path.
    ///
    /// @tag ah-cli
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_every_system_prompt_directs_agents_to_the_notifications_guide() {
        const GUIDE: &str = "ah-lib/skills/agentic-development/Notifications.md";
        let ah_lib = AhLib::default();
        let mut prompts: Vec<(String, String)> = Vec::new();
        for role in BUILT_IN_ROLES {
            for (tier, mode) in [
                ("lite", SystemPromptMode::Lite),
                ("full", SystemPromptMode::Full),
            ] {
                let loaded = RoleSelection {
                    role: (*role).to_string(),
                    mode,
                    lite_prompt: None,
                    full_prompt: None,
                }
                .load(AgentSoftware::Claude, &ah_lib)
                .unwrap_or_else(|error| panic!("roles/{role}/{tier}-prompt.md: {error:#}"));
                prompts.push((format!("roles/{role}/{tier}-prompt.md"), loaded.text));
            }
        }
        prompts.push((
            "roles/fragments/sub-session-reporting.md".to_string(),
            ah_lib
                .load_category_asset("roles/fragments", "sub-session-reporting.md")
                .expect("the sub-session reporting fragment"),
        ));
        for (name, text) in &prompts {
            assert!(
                text.contains(GUIDE),
                "{name} does not direct its reader to the Notifications guide ({GUIDE})"
            );
            assert!(
                text.contains("--with-request") && text.contains("compacted"),
                "{name} does not state when to add --with-request"
            );
        }

        // The pointer resolves to a shipped asset, and the asset states the
        // trigger: the compaction, the flag, and the command it goes on.
        let (category, file) = GUIDE
            .strip_prefix("ah-lib/")
            .and_then(|path| path.rsplit_once('/'))
            .expect("a guide path inside ah-lib");
        let guide = ah_lib
            .load_category_asset(category, file)
            .expect("the Notifications guide ships with ah-lib");
        assert!(
            guide.contains("The compaction trigger"),
            "the guide must state the compaction trigger under its own heading"
        );
        assert!(
            guide.contains("ah feedback show <id> --task <task> --with-request"),
            "the guide must give the exact invocation"
        );
        assert!(
            guide.contains("compacted"),
            "the guide must name compaction as the trigger"
        );
        for stale in ["Neither is implemented", "is **not registered**"] {
            assert!(
                !guide.contains(stale),
                "the guide still says {stale:?} about a shipped mechanism"
            );
        }
    }
}
