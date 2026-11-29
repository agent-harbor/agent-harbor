// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one assembly function every launch path calls
//! (`specs/Enabled-Practices.md` § "Prompt assembly").
//!
//! 1. Resolve the role: its mode, and from the mode and the agent's
//!    capabilities the delivery channel and the tier. A launch without a role
//!    takes the mode `prompts.system-prompt-mode` names (else `auto`).
//! 2. Load the tier's base prompt (`prompts.base-<tier>-prompt`) and the role
//!    prompt (`prompts.roles.<role>.<tier>-prompt`, then
//!    `prompts.<tier>-prompt`, then the built-in), expanding include markers.
//!    A launch without a role has no role prompt: its system text is the base
//!    prompt and the `target = "base"` fragments that name no role
//!    (`specs/Agent-Notification-Channel.md` ANC-AREQ4: every launch receives
//!    the base prompt, `--role` or not).
//! 3. Add the `[[prompt_fragments]]` of the role's resolved Extension set for
//!    this role and tier, ordered within each target by `order`, then
//!    Extension name, then fragment id. The system text is the base prompt,
//!    the `target = "base"` fragments, the role prompt and the
//!    `target = "role"` fragments; `target = "task"` fragments go into the task
//!    turn.
//! 4. Keep task context out: [`AssemblyRequest`] has no field for a task, a
//!    milestone, a diff or progress, so the system text is a function of the
//!    configuration, the Extension set and the asset versions only, and two
//!    sessions with the same role, tier and configuration get a byte-identical
//!    system prefix whatever their tasks.
//!
//! Missing assets, failing programs and unresolved option values fail assembly
//! rather than silently dropping instructions.

use std::collections::BTreeMap;

use ah_domain_types::AgentSoftware;
use ah_extensions::{AH_LIB_INCLUDE_MARKER, PromptFragment, PromptFragmentTarget};
use ah_lib_loader::AhLib;
use ah_workflows::prompt_program::{PromptProgramRuntime, run_prompt_program};
use anyhow::Context as _;

use crate::base::{base_prompt_key, load_base_prompt};
use crate::extensions::AssemblyExtension;
use crate::includes::load_reference;
use crate::role::{RolePromptDelivery, SystemPromptMode, resolve_role};
use crate::snapshot::{
    ExtensionVersion, PROMPT_SNAPSHOT_FORMAT, PromptSnapshot, RoleSelection, SnapshotExtension,
    config_sections, sha256_hex,
};
use crate::virtual_files::is_virtual_file;

/// Everything assembly reads. Deliberately no task input.
pub struct AssemblyRequest<'a> {
    /// The session's role; `None` for a launch without one, which is
    /// assembled from the base prompt and the fragments that name no role.
    pub role: Option<&'a str>,
    /// The agent that runs, which decides the delivery channel and so the
    /// tier.
    pub agent: AgentSoftware,
    /// The session's merged configuration document.
    pub config: &'a serde_json::Value,
    /// The role's resolved Extension set.
    pub extensions: &'a [AssemblyExtension],
    /// The task's Extension set, recorded for sub-sessions.
    pub task_extensions: Vec<ExtensionVersion>,
    /// The per-task option selections, by Extension name, recorded for
    /// sub-sessions (the [`AssemblyExtension`]s already carry them as option
    /// overrides).
    pub per_task_options: &'a BTreeMap<String, BTreeMap<String, String>>,
    /// The task request's per-role selections, by role, recorded for
    /// sub-sessions (the role's own selection is already applied to
    /// [`extensions`](Self::extensions)).
    pub role_selections: &'a BTreeMap<String, RoleSelection>,
    /// The admin `ah-db://` virtual files the launch path read for the
    /// Extensions' fragments, by reference
    /// ([`crate::virtual_files::resolve_virtual_fragments`]); `None` for a
    /// launch path that cannot read them (a local launch configured to use a
    /// remote server, which holds them), where an `ah-db://` fragment refuses
    /// the launch.
    pub virtual_files: Option<&'a BTreeMap<String, String>>,
    /// The origin of a configuration key, as `--explain` would describe it;
    /// `None` when the key is unset.
    pub config_origin: &'a dyn Fn(&str) -> Option<String>,
    /// The ah-lib overlay chain the base and role prompts resolve through.
    pub ah_lib: &'a AhLib,
    /// The runtime prompt programs run under.
    pub runtime: &'a PromptProgramRuntime,
}

/// The JSON document a prompt program receives on stdin
/// (`specs/Extensions.md` § "`[[prompt_fragments]]`"). Ordered maps, so the
/// bytes are a function of the content.
#[derive(serde::Serialize)]
struct ProgramInput<'a> {
    options: &'a BTreeMap<String, String>,
    slots: &'a BTreeMap<String, String>,
    role: &'a str,
    tier: &'a str,
}

/// One fragment chosen for this role and tier, with its sort key.
struct Chosen<'a> {
    target: PromptFragmentTarget,
    order: i64,
    extension: &'a AssemblyExtension,
    fragment: &'a PromptFragment,
}

/// Assemble a session's prompt.
///
/// # Errors
///
/// An unknown role; a base or role prompt that is missing, empty or carries an
/// unresolvable include; a fragment file that is missing, empty or carries an
/// include marker; a prompt program that fails or prints an include marker; an
/// option a fragment needs that has no value.
pub fn assemble(request: &AssemblyRequest<'_>) -> anyhow::Result<PromptSnapshot> {
    let selection = request
        .role
        .map(|role| resolve_role(role, request.config))
        .transpose()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let loaded_role = selection
        .as_ref()
        .map(|selection| selection.load(request.agent, request.ah_lib))
        .transpose()?;
    let mode = selection
        .as_ref()
        .map_or_else(|| unrolled_mode(request.config), |selection| selection.mode);
    let delivery = loaded_role.as_ref().map_or_else(
        || RolePromptDelivery::resolve(mode, request.agent),
        |loaded| loaded.delivery,
    );
    let tier = mode.tier(delivery);
    // The role a fragment's `roles` filter and a prompt program's input see:
    // none for a launch without a role, so only a fragment that names no role
    // applies to it.
    let role = request.role.unwrap_or_default();
    let (base_reference, base_text) = load_base_prompt(request.config, tier, request.ah_lib)?;

    let slots = slot_providers(request.extensions);
    let mut chosen: Vec<Chosen<'_>> = request
        .extensions
        .iter()
        .flat_map(|extension| {
            extension
                .manifest
                .prompt_fragments
                .iter()
                .filter(|fragment| applies(fragment, request.role, tier))
                .map(move |fragment| Chosen {
                    target: fragment.target,
                    order: fragment.order,
                    extension,
                    fragment,
                })
        })
        .collect();
    chosen.sort_by(|a, b| {
        (
            a.target,
            a.order,
            a.extension.name(),
            a.fragment.id.as_str(),
        )
            .cmp(&(
                b.target,
                b.order,
                b.extension.name(),
                b.fragment.id.as_str(),
            ))
    });

    let mut base_fragments = Vec::new();
    let mut role_fragments = Vec::new();
    let mut task_fragments = Vec::new();
    let mut contributed: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for item in &chosen {
        let Some(text) = render_fragment(
            item.extension,
            item.fragment,
            &FragmentContext {
                role,
                tier,
                slots: &slots,
                ah_lib: request.ah_lib,
                runtime: request.runtime,
                virtual_files: request.virtual_files,
            },
        )?
        else {
            continue;
        };
        contributed
            .entry(item.extension.name().to_string())
            .or_default()
            .push(item.fragment.id.clone());
        match item.target {
            PromptFragmentTarget::Base => base_fragments.push(text),
            PromptFragmentTarget::Role => role_fragments.push(text),
            PromptFragmentTarget::Task => task_fragments.push(text),
        }
    }

    let mut system_parts: Vec<&str> = vec![base_text.as_str()];
    system_parts.extend(base_fragments.iter().map(String::as_str));
    if let Some(loaded_role) = &loaded_role {
        system_parts.push(loaded_role.text.as_str());
    }
    system_parts.extend(role_fragments.iter().map(String::as_str));
    let system_text = format!("{}\n", join_parts(&system_parts));
    let task_text = join_parts(&task_fragments.iter().map(String::as_str).collect::<Vec<_>>());

    let mut config_origins = BTreeMap::new();
    let role_reference = selection
        .as_ref()
        .map(|selection| selection.reference(tier))
        .unwrap_or_default();
    let mut keys = vec![base_prompt_key(tier).to_string()];
    if let Some(role) = request.role {
        keys.extend([
            format!("prompts.roles.{role}.{tier}-prompt"),
            format!("prompts.{tier}-prompt"),
            format!("prompts.roles.{role}.system-prompt-mode"),
        ]);
    }
    keys.push("prompts.system-prompt-mode".to_string());
    keys.extend(
        request
            .extensions
            .iter()
            .map(|extension| format!("extensions.{}.enabled", extension.name())),
    );
    for key in keys {
        if let Some(origin) = (request.config_origin)(&key) {
            config_origins.insert(key, origin);
        }
    }

    Ok(PromptSnapshot {
        format: PROMPT_SNAPSHOT_FORMAT,
        role: role.to_string(),
        tier: tier.to_string(),
        delivery: delivery.token().to_string(),
        system_sha256: sha256_hex(&system_text),
        system_text,
        task_text,
        base_reference,
        role_reference,
        extensions: request
            .extensions
            .iter()
            .map(|extension| SnapshotExtension {
                version: extension.version(),
                origin: extension.origin.clone(),
                fragments: contributed.remove(extension.name()).unwrap_or_default(),
            })
            .collect(),
        task_extensions: request.task_extensions.clone(),
        config: config_sections(request.config),
        config_origins,
        extension_options: request
            .per_task_options
            .iter()
            .filter(|(_, options)| !options.is_empty())
            .map(|(name, options)| (name.clone(), options.clone()))
            .collect(),
        virtual_files: request.virtual_files.cloned().unwrap_or_default(),
        role_selections: request.role_selections.clone(),
    })
}

/// The mode of a launch without a role: `prompts.system-prompt-mode`, else
/// `auto`, as a role that states no mode of its own resolves it.
fn unrolled_mode(config: &serde_json::Value) -> SystemPromptMode {
    config
        .get("prompts")
        .and_then(|prompts| prompts.get("system-prompt-mode"))
        .and_then(serde_json::Value::as_str)
        .and_then(SystemPromptMode::parse)
        .unwrap_or_default()
}

/// Whether `fragment` applies to the launch's `role` at `tier`. A launch
/// without a role has no role prompt, so a `target = "role"` fragment, which
/// extends one, never applies to it, and nor does a fragment that names roles.
fn applies(fragment: &PromptFragment, role: Option<&str>, tier: &str) -> bool {
    match role {
        Some(role) => fragment.applies_to(role, tier),
        None => {
            fragment.target != PromptFragmentTarget::Role
                && fragment.roles.is_empty()
                && fragment.applies_to("", tier)
        }
    }
}

/// What rendering one fragment reads besides the fragment itself.
struct FragmentContext<'a> {
    role: &'a str,
    tier: &'a str,
    slots: &'a BTreeMap<String, String>,
    ah_lib: &'a AhLib,
    runtime: &'a PromptProgramRuntime,
    virtual_files: Option<&'a BTreeMap<String, String>>,
}

/// Join prompt parts with one blank line between them, each without trailing
/// whitespace or leading blank lines, so the joins are stable whatever line
/// endings the assets end with.
fn join_parts(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|part| part.trim_start_matches(['\n', '\r']).trim_end())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The provider of each slot within the role's set, the `slots` member of a
/// prompt program's input. A slot with more than one provider (only possible
/// for a non-exclusive slot) lists them comma-separated in name order.
fn slot_providers(extensions: &[AssemblyExtension]) -> BTreeMap<String, String> {
    let mut providers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for extension in extensions {
        for slot in &extension.manifest.provides {
            providers.entry(slot.clone()).or_default().push(extension.name().to_string());
        }
    }
    providers
        .into_iter()
        .map(|(slot, mut names)| {
            names.sort();
            (slot, names.join(","))
        })
        .collect()
}

/// The text one fragment contributes, or `None` for a prompt program that
/// printed nothing (a program may decide its Extension has nothing to say for
/// this role and tier).
fn render_fragment(
    extension: &AssemblyExtension,
    fragment: &PromptFragment,
    context: &FragmentContext<'_>,
) -> anyhow::Result<Option<String>> {
    let FragmentContext {
        role,
        tier,
        slots,
        ah_lib,
        runtime,
        virtual_files,
    } = *context;
    let name = extension.name();
    let id = &fragment.id;
    let options =
        extension
            .manifest
            .resolve_options(&extension.option_overrides)
            .with_context(|| {
                format!("prompt fragment '{id}' of Extension '{name}' has an unresolved option")
            })?;
    if let Some(program) = fragment.program.as_deref() {
        let input = serde_json::to_value(ProgramInput {
            options: &options,
            slots,
            role,
            tier,
        })?;
        let output = run_prompt_program(&extension.dir.join(program), &input, runtime)
            .with_context(|| format!("prompt fragment '{id}' of Extension '{name}'"))?;
        anyhow::ensure!(
            !output.contains(AH_LIB_INCLUDE_MARKER),
            "prompt fragment '{id}' of Extension '{name}': the program '{program}' printed an \
             `<!-- ah-lib:include … -->` marker; include markers are not expanded in fragment \
             text"
        );
        return Ok((!output.trim().is_empty()).then_some(output));
    }

    let path = fragment.path.as_deref().ok_or_else(|| {
        anyhow::anyhow!("prompt fragment '{id}' of Extension '{name}' declares no path")
    })?;
    let raw = match fragment.payload_path() {
        Some(relative) => {
            let bytes = extension.payload_file(relative).ok_or_else(|| {
                anyhow::anyhow!(
                    "prompt fragment '{id}' of Extension '{name}': file '{relative}' is missing \
                     from the Extension's payload"
                )
            })?;
            String::from_utf8(bytes.to_vec()).map_err(|_| {
                anyhow::anyhow!(
                    "prompt fragment '{id}' of Extension '{name}': file '{relative}' is not UTF-8"
                )
            })?
        }
        None if is_virtual_file(path) => {
            let files = virtual_files.ok_or_else(|| {
                anyhow::anyhow!(
                    "prompt fragment '{id}' of Extension '{name}' names the admin virtual file \
                     '{path}', which this launch cannot read: the organization's virtual files \
                     are held by the server this launch is configured to use, and a local \
                     launch reads them only from this machine's database (no server \
                     configured). Launch the session through that server (`--server`, or a \
                     task created over the REST API), which assembles its prompt with them, or \
                     ship the fragment as a file inside the Extension"
                )
            })?;
            files.get(path).cloned().ok_or_else(|| {
                anyhow::anyhow!(
                    "prompt fragment '{id}' of Extension '{name}': the virtual file '{path}' \
                     does not exist at its scope, so assembling it would silently drop the \
                     instructions it is declared to carry"
                )
            })?
        }
        None => load_reference(path, ah_lib)
            .with_context(|| format!("prompt fragment '{id}' of Extension '{name}'"))?,
    };
    anyhow::ensure!(
        !raw.contains(AH_LIB_INCLUDE_MARKER),
        "prompt fragment '{id}' of Extension '{name}': '{path}' carries an \
         `<!-- ah-lib:include … -->` marker; include markers are not expanded in fragment text"
    );
    let text = ah_extensions::interpolate_options(&raw, &options).with_context(|| {
        format!("prompt fragment '{id}' of Extension '{name}' has an unresolved option")
    })?;
    anyhow::ensure!(
        !text.trim().is_empty(),
        "prompt fragment '{id}' of Extension '{name}': '{path}' is empty, so assembling it would \
         silently drop the instructions it is declared to carry"
    );
    Ok(Some(text))
}
