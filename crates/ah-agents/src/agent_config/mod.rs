// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **Shared Agent Configuration translator**: the resolved
//! `[agent-config]` section, as the implicit `agent-config` Extension, plus the
//! `[[commands]]`, `[[instructions]]`, `[[subagents]]` and `[[hooks]]` pieces of
//! the task's enabled Extensions, translated into the launched agent's native
//! form (`specs/Shared-Agent-Configuration/README.md`).
//!
//! # Shape
//!
//! - [`plan`] decides everything and writes nothing: per concept, an emitter
//!   reads its items, reads the agent's support and native form from the
//!   Agent Capability Model's configuration facet through
//!   [`TargetAgent::facet`] (`ah_scenario_format::agent_question::config_facet`,
//!   the only source of support; `specs/Agent-Capability-Model.md`
//!   § Configuration Facet),
//!   renders the native artifact and asks the [`delivery::DeliveryPlanner`] for a location under
//!   the spec's three delivery rules; every item gets a line in the
//!   [`report::LaunchReport`]. `ah agent-config preview` stops here.
//! - [`AgentConfigPlan::deliver`] writes the planned files; the returned
//!   [`delivery::DeliveredAgentConfig`] removes exactly them at teardown.
//!
//! # Adding a concept
//!
//! Each concept lives in its own module (`commands.rs`, `instructions.rs`
//! with `rules.rs`, `subagents.rs`, `permissions.rs`, `session_settings.rs`
//! and `hooks/` here, and the keys SAC-M11 promoted in
//! `session_behaviour.rs`, `tools_and_shell.rs`, `ui_promoted.rs`,
//! `agent_sandbox.rs` and `lsp.rs`, which plan into the session settings'
//! shared outputs through `promoted_forms.rs`) implementing
//! [`ConceptEmitter`], and is listed once in
//! [`EMITTERS`]. Until its module exists, a concept is reported by
//! [`pending`], so nothing configured is ever silently dropped: replacing the
//! concept's `pending` entry in [`EMITTERS`] with the new emitter is the only
//! shared edit a concept needs. The shared helpers an emitter uses — item
//! sources ([`ItemSource`]), shadowing ([`shadow`]), agent filters
//! ([`applies_to`]), file references ([`read_file_reference`]) — are here.
//! The neutral tool vocabulary and its one mapping per agent, which
//! subagents, permission rules and hook matchers share, is [`tools`]; the
//! model-tier resolver commands and subagents share (the operator's
//! `model-tiers`, else ah-lib's world data limited to the agent version's
//! built-in model catalog) is [`model_tiers`].

pub mod agent_sandbox;
pub mod agent_specific;
pub mod agents_md;
pub use ah_domain_types::beneath;
pub mod commands;
pub mod delivery;
pub mod hooks;
pub mod instructions;
pub mod keyed_files;
pub mod launch_pieces;
pub mod lsp;
pub mod model_tiers;
pub mod native;
pub mod pending;
pub mod permissions;
pub mod promoted_forms;
pub mod report;
pub mod rules;
pub mod session_behaviour;
pub mod session_settings;
pub mod subagents;
pub mod tools;
pub mod tools_and_shell;
pub mod ui_promoted;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_config_types::agent_config::agents::{config_agent, config_agent_name};
use ah_config_types::agent_config::{AgentConfigResolution, ConsentLookup, LayerRef};
use ah_domain_types::AgentSoftware;
use ah_extensions::ExtensionManifest;
use ah_scenario_format::agent_question::config_facet::{CONFIG_FACETS, ConfigFacet, ConfigFacets};

use delivery::{
    DeliveredAgentConfig, DeliveryContext, DeliveryError, DeliveryPlan, DeliveryPlanner,
};
use report::{LaunchReport, ReportLine, ReportResult};

/// One enabled Extension, as the launch hands it to the translator.
#[derive(Clone, Copy)]
pub struct ExtensionInput<'a> {
    /// The Extension's name.
    pub name: &'a str,
    /// The directory its manifest and payload live in.
    pub dir: &'a Path,
    /// Its manifest.
    pub manifest: &'a ExtensionManifest,
}

/// Everything a launch knows about Shared Agent Configuration.
pub struct AgentConfigInputs<'a> {
    /// The resolved `[agent-config]` section: the implicit Extension.
    pub resolution: &'a AgentConfigResolution,
    /// The task's enabled Extensions, in their resolution order.
    pub extensions: Vec<ExtensionInput<'a>>,
    /// The consent answers, for values classified only when a file is read at
    /// launch (a `prompt-file` template using `!{…}`, `README.md` § Security).
    pub consent: &'a dyn ConsentLookup,
    /// The `ah` a hook registration runs and the command execution shell
    /// (`hooks::HookRuntime`), fixed at launch.
    pub hook_runtime: hooks::HookRuntime,
}

/// The launched agent, and the configuration facet its support is read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetAgent {
    /// The agent.
    pub agent: AgentSoftware,
    /// Its version, when known (a capability facet is per version).
    pub version: Option<String>,
    /// The capability model's configuration facet: the only source of
    /// support and native form for every emitter ([`TargetAgent::facet`]).
    /// [`TargetAgent::new`] sets the authored records
    /// ([`CONFIG_FACETS`]); a test passes a table with a record changed.
    pub facets: ConfigFacets,
}

impl TargetAgent {
    /// `agent` at `version`, read against the authored configuration facet.
    pub fn new(agent: AgentSoftware, version: Option<String>) -> Self {
        Self {
            agent,
            version,
            facets: CONFIG_FACETS,
        }
    }

    /// What the configuration facet says of `key` (relative to
    /// `agent-config.`) for this agent version. Emitters read support and
    /// the native form here and nowhere else.
    pub fn facet(&self, key: &str) -> ConfigFacet {
        self.facets.lookup(self.agent, self.version.as_deref(), key)
    }
}

/// Where an item came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemSource {
    /// The `[agent-config]` section (the implicit Extension), from this layer.
    Config(LayerRef),
    /// An enabled Extension's manifest piece.
    Extension {
        /// The Extension's name.
        name: String,
        /// Its directory.
        dir: PathBuf,
    },
}

impl ItemSource {
    /// The report's `layer` text.
    pub fn describe(&self) -> String {
        match self {
            Self::Config(layer) => layer.to_string(),
            Self::Extension { name, .. } => format!("extension {name}"),
        }
    }

    /// The dotted key of an item of `section` named `name`.
    pub fn key(&self, section: &str, name: &str) -> String {
        match self {
            Self::Config(_) => format!("agent-config.{section}.{name}"),
            Self::Extension {
                name: extension, ..
            } => {
                format!("extensions.{extension}.{section}.{name}")
            }
        }
    }

    /// Whether the item came from the configuration section.
    pub fn is_config(&self) -> bool {
        matches!(self, Self::Config(_))
    }
}

/// What an emitter's items share, for [`shadow`].
pub trait NamedItem {
    /// The item's name.
    fn item_name(&self) -> &str;
    /// Where it came from.
    fn source(&self) -> &ItemSource;
}

/// Apply the shadowing rule: of the items sharing a name, the first wins —
/// callers order configuration items before Extension items, and Extensions
/// in their resolution order, so the configuration wins
/// (`README.md` § "One translator"). Each shadowed item gets an `ignored`
/// line naming who shadowed it.
pub fn shadow<T: NamedItem>(
    items: Vec<T>,
    kind: &str,
    section: &str,
    report: &mut LaunchReport,
) -> Vec<T> {
    let mut winners: BTreeMap<String, ItemSource> = BTreeMap::new();
    let mut kept = Vec::new();
    for item in items {
        match winners.get(item.item_name()) {
            Some(winner) => report.push(ReportLine {
                key: item.source().key(section, item.item_name()),
                kind: kind.to_string(),
                name: item.item_name().to_string(),
                result: ReportResult::Ignored,
                detail: format!(
                    "shadowed by the {kind} of the same name from {}",
                    winner.describe()
                ),
                native_name: None,
                layer: item.source().describe(),
                required: false,
            }),
            None => {
                winners.insert(item.item_name().to_string(), item.source().clone());
                kept.push(item);
            }
        }
    }
    kept
}

/// Whether an item restricted to `agents` is for `target`. `None` or an
/// empty list: every agent.
///
/// The names are Shared Agent Configuration's agent names
/// (`Agent-Specific.md` § Agent names), not the `ah <agent>` launcher
/// spellings: `cursor` is the Cursor GUI here, while `ah cursor` runs the
/// Cursor CLI, so the launcher's flexible parsing must not be used.
pub fn applies_to(agents: Option<&[String]>, target: AgentSoftware) -> bool {
    match agents {
        None => true,
        Some([]) => true,
        Some(list) => list
            .iter()
            .any(|name| config_agent(name).is_some_and(|agent| agent.software == target)),
    }
}

/// Read a file-reference value (`specs/Configuration.md` § "File references
/// and virtual files") for an item from `source`: a configuration value is
/// relative to its layer's file (or `~/`-relative, or absolute); an Extension's
/// is relative to the Extension directory. `ah-lib://` and `ah-db://` are not
/// resolved at launch yet, and say so.
pub fn read_file_reference(value: &str, source: &ItemSource) -> Result<(PathBuf, String), String> {
    if value.starts_with("ah-lib://") || value.starts_with("ah-db://") {
        return Err(format!(
            "`{value}`: ah-lib:// and ah-db:// file references are not resolved at launch yet"
        ));
    }
    let path = match source {
        ItemSource::Extension { dir, .. } => dir.join(value),
        ItemSource::Config(layer) => {
            if let Some(rest) = value.strip_prefix("~/") {
                let home = dirs::home_dir()
                    .ok_or_else(|| format!("`{value}`: the user's home is unknown"))?;
                home.join(rest)
            } else if Path::new(value).is_absolute() {
                PathBuf::from(value)
            } else {
                let origin = layer
                    .origin
                    .as_deref()
                    .map(Path::new)
                    .filter(|origin| origin.is_file())
                    .ok_or_else(|| {
                        format!(
                            "`{value}`: a relative file reference needs the layer's file, and \
                             the {layer} has none"
                        )
                    })?;
                origin.parent().unwrap_or_else(|| Path::new(".")).join(value)
            }
        }
    };
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("`{value}` ({}): {error}", path.display()))?;
    Ok((path, text))
}

/// A concept's translator: reads its items from the inputs, checks the
/// target's facet, plans its artifacts and reports every item.
pub trait ConceptEmitter: Sync {
    /// The concept's name, for diagnostics.
    fn concept(&self) -> &'static str;

    /// Plan this concept's items for `target`.
    fn plan(
        &self,
        inputs: &AgentConfigInputs<'_>,
        target: &TargetAgent,
        delivery: &mut DeliveryPlanner<'_>,
        report: &mut LaunchReport,
    );
}

/// Every concept, in report order. A concept without its emitter yet is
/// reported by [`pending`] (see the module documentation).
pub static EMITTERS: &[&dyn ConceptEmitter] = &[
    &commands::Commands,
    &instructions::InstructionsAndRules,
    &subagents::Subagents,
    &hooks::Hooks,
    &pending::SKILLS_AND_MCP,
    &launch_pieces::LaunchSkillsAndMcp,
    &permissions::Permissions,
    &session_settings::SessionSettings,
];

/// The translation of one launch: the report and what to write.
#[derive(Clone, Debug)]
pub struct AgentConfigPlan {
    /// The launch report.
    pub report: LaunchReport,
    /// The files and launch arguments.
    pub delivery: DeliveryPlan,
}

impl AgentConfigPlan {
    /// Write the planned files ([`delivery::deliver`]).
    pub fn deliver(&self) -> Result<DeliveredAgentConfig, DeliveryError> {
        delivery::deliver(&self.delivery)
    }

    /// The launch arguments delivery rule 1 adds.
    pub fn launch_args(&self) -> &[String] {
        &self.delivery.launch_args
    }

    /// The permission values the adapter merges into its own arguments and
    /// settings (SAC-M6).
    pub fn permissions(&self) -> Option<&permissions::NativePermissions> {
        self.delivery.permissions.as_ref()
    }
}

/// What a launch tells the emitters beyond where it runs
/// ([`delivery::DeliveryContext`]).
#[derive(Clone, Debug, Default)]
pub struct LaunchFacts {
    /// The model the launch itself names (`--model`, a `default-agents`
    /// entry's `model`): a configured default model then stays unused, and
    /// the effort is clamped to this model's levels
    /// (`specs/Shared-Agent-Configuration/Session-Settings.md` § Model and
    /// reasoning effort).
    pub model: Option<String>,
    /// The launch drives the agent over ACP on stdio (an `acp_binary` or
    /// `acp_stdio_command` launch), whose command line takes only the flags
    /// the facet records for it (`session_settings::ACP_LAUNCH_FLAGS`).
    pub acp_stdio: bool,
    /// How the launcher runs the agent when no `approval-mode` is configured
    /// ([`permissions::launcher_approval`] of the launch's configuration):
    /// the posture permission rules compose with (SAC-M6). `None` reads as a
    /// default `ah <agent>` launch ([`permissions::default_launcher_approval`]),
    /// as `ah agent-config preview` plans.
    pub launcher_approval: Option<permissions::LauncherApproval>,
    /// The variables the launch sets for the agent over the environment it
    /// inherits from `ah` (`AgentLaunchConfig::env_vars`), the later of two
    /// entries for one name winning. Permission rules read the agent's own
    /// configuration locations from them (`OPENCODE_CONFIG`,
    /// `GEMINI_CLI_HOME`, …; [`permissions::launch_var`]), so the report can
    /// say when a native rule outside the launch outranks a delivered one
    /// (SAC-M6).
    pub env: Vec<(String, String)>,
    /// Whether the launch is non-interactive (`--print`, `exec`, a headless
    /// run): `Some(true)`, an interactive one `Some(false)`, unknown (`ah
    /// agent-config preview`) `None`. A flag only the other mode takes
    /// (`config_facet::promoted::LAUNCH_MODE_FLAGS`) cannot carry its value
    /// in this launch, which reports it `unsupported`; the value itself
    /// never depends on the mode.
    pub non_interactive: Option<bool>,
    /// The ah-lib overlay chain the launch's trusted configuration layers
    /// select, which the model-tier resolver reads world data through
    /// ([`model_tiers::ModelTiers`];
    /// `specs/ah-lib/ah-lib-overview.md` § 5 "World Data"). `None` reads the
    /// world data embedded in this release only (a plan made with no
    /// configuration, as unit tests make).
    pub world_data: Option<ah_lib_loader::AhLib>,
    /// Whether an LLM API proxy relays the agent's model traffic in this
    /// launch (request capture, or a managed proxy): `Some(false)` when none
    /// does, `None` when unknown (`ah agent-config preview`). Without one the
    /// `agents-md` chain takes its last resort where it would reach the
    /// proxy (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § Where
    /// proxy delivery ranks; [`agents_md::proxy_step`]).
    pub proxy_in_path: Option<bool>,
    /// The skills the launch hands the agent (`AgentLaunchConfig::skill_files`:
    /// an Extension's `[[skills]]`, the desktop automation skill). The Cursor
    /// launchers' are delivered by [`launch_pieces`] (SEC-914); every other
    /// agent's launcher installs its own, and nothing here reads them for it.
    pub skills: Vec<crate::traits::SkillConfig>,
    /// The MCP servers the launch hands the agent
    /// (`AgentLaunchConfig::mcp_servers`: `--mcp`, `--mcp-config`, an
    /// Extension's `[[mcp_servers]]`), delivered for the Cursor launchers by
    /// [`launch_pieces`] like [`Self::skills`].
    pub mcp_servers: Vec<crate::mcp_config::McpServerConfig>,
}

impl LaunchFacts {
    /// The launcher's approval posture for `agent` in this launch.
    pub fn launcher_approval_for(&self, agent: AgentSoftware) -> permissions::LauncherApproval {
        self.launcher_approval
            .unwrap_or_else(|| permissions::default_launcher_approval(agent))
    }
}

/// Translate everything for `target` under `context`, writing nothing.
pub fn plan(
    inputs: &AgentConfigInputs<'_>,
    target: &TargetAgent,
    context: &DeliveryContext,
) -> AgentConfigPlan {
    plan_for_launch(inputs, target, context, &LaunchFacts::default())
}

/// [`plan`] with what the launch knows ([`LaunchFacts`]).
pub fn plan_for_launch(
    inputs: &AgentConfigInputs<'_>,
    target: &TargetAgent,
    context: &DeliveryContext,
    launch: &LaunchFacts,
) -> AgentConfigPlan {
    let mut report = LaunchReport::new(target.agent.cli_arg(), target.version.clone());
    let mut planner = DeliveryPlanner::new(context);
    planner.set_launch(launch.clone());
    // The section as this agent receives it: its per-agent forms over the
    // shared values (`README.md` § Per-agent forms and precedence). Every
    // emitter reads this view, so none of them needs to know the forms.
    let projected = inputs.resolution.for_agent(config_agent_name(target.agent));
    let inputs = &AgentConfigInputs {
        resolution: &projected,
        extensions: inputs.extensions.clone(),
        consent: inputs.consent,
        hook_runtime: inputs.hook_runtime.clone(),
    };
    for emitter in EMITTERS {
        emitter.plan(inputs, target, &mut planner, &mut report);
    }
    // After every emitter: commands and subagents both use the tiers.
    model_tiers::report_model_tiers(inputs.resolution, target, &mut report);
    report_resolution_outcomes(inputs.resolution, &mut report);
    name_the_forms(inputs.resolution, &mut report);
    AgentConfigPlan {
        report,
        delivery: planner.finish(),
    }
}

/// The resolver's own outcomes: values withheld for consent or refused under
/// a grant, ignored values, and layers whose section was dropped.
fn report_resolution_outcomes(resolution: &AgentConfigResolution, report: &mut LaunchReport) {
    for value in resolution.withheld() {
        report.push(ReportLine {
            key: value.item.clone(),
            kind: kind_of_key(&value.item).to_string(),
            name: value.item.trim_start_matches("agent-config.").to_string(),
            result: ReportResult::Withheld,
            detail: value.state.describe(),
            native_name: None,
            layer: value.layer.to_string(),
            required: false,
        });
    }
    for ignored in &resolution.ignored {
        report.push(ReportLine {
            key: ignored.key.clone(),
            kind: kind_of_key(&ignored.key).to_string(),
            name: ignored.key.trim_start_matches("agent-config.").to_string(),
            result: ReportResult::Ignored,
            detail: ignored.reason.clone(),
            native_name: None,
            layer: ignored.layer.to_string(),
            required: false,
        });
    }
    for fault in &resolution.faults {
        report.push(ReportLine {
            key: fault.key.clone(),
            kind: "layer".to_string(),
            name: fault.key.trim_start_matches("agent-config.").to_string(),
            result: ReportResult::Ignored,
            detail: format!(
                "the layer's [agent-config] section was dropped: {}",
                fault.problem
            ),
            native_name: None,
            layer: fault.layer.to_string(),
            required: false,
        });
    }
}

/// Name the form that supplied each value (`README.md` § Capability facets
/// and the launch report: "the form that supplied it (shared, per-agent or
/// native)"): a line a per-agent form supplied names that key and its layer,
/// and the shared value it shadowed; a line of a deprecated alias's key
/// carries the deprecation. Lines with neither came from the shared form
/// (native leaves name themselves, `native (<layer>)`).
fn name_the_forms(resolution: &AgentConfigResolution, report: &mut LaunchReport) {
    for line in &mut report.lines {
        let notes: Vec<_> = resolution
            .forms_applied
            .iter()
            .filter(|note| {
                line.key == note.key
                    || line
                        .key
                        .strip_prefix(note.key.as_str())
                        .is_some_and(|rest| rest.starts_with('.'))
            })
            .collect();
        let Some(note) = notes.last() else { continue };
        line.key = format!("{}{}", note.per_agent_key, &line.key[note.key.len()..]);
        let agent_table = note
            .per_agent_key
            .trim_start_matches("agent-config.")
            .rsplit_once(&format!(
                ".{}",
                note.key.trim_start_matches("agent-config.")
            ))
            .map_or(note.per_agent_key.as_str(), |(table, _)| table)
            .to_string();
        let mut layer = format!("{agent_table} ({})", note.layer);
        if let Some((value, shared_layer)) = &note.shadowed {
            layer.push_str(&format!("; shared value {value} ({shared_layer}) shadowed"));
        }
        line.layer = layer;
    }
    for deprecated in &resolution.deprecated {
        let mut annotated = false;
        for line in report.lines.iter_mut().filter(|line| line.key == deprecated.replacement) {
            line.key = deprecated.key.clone();
            line.detail = format!("{}; {}", line.detail, deprecated.describe());
            annotated = true;
        }
        if !annotated {
            report.push(ReportLine {
                key: deprecated.key.clone(),
                kind: "setting".to_string(),
                name: deprecated.key.trim_start_matches("agent-config.").to_string(),
                result: ReportResult::Ignored,
                detail: deprecated.describe(),
                native_name: None,
                layer: deprecated.layer.to_string(),
                required: false,
            });
        }
    }
}

/// The report kind of a dotted `agent-config.*` key.
fn kind_of_key(key: &str) -> &'static str {
    let rest = key.trim_start_matches("agent-config.");
    match rest.split('.').next().unwrap_or_default() {
        "commands" => "command",
        "rules" | "instructions" => "rule",
        "subagents" => "subagent",
        "hooks" => "hook",
        "skills" => "skill",
        "mcp-servers" => "mcp-server",
        _ => "setting",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_filters_use_the_configuration_names() {
        let list = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        assert!(applies_to(None, AgentSoftware::Claude));
        assert!(applies_to(Some(&[]), AgentSoftware::Claude));
        assert!(applies_to(Some(&list(&["claude"])), AgentSoftware::Claude));
        assert!(applies_to(
            Some(&list(&["claude-code"])),
            AgentSoftware::Claude
        ));
        assert!(!applies_to(Some(&list(&["gemini"])), AgentSoftware::Claude));
        // The `-cli` rule (Agent-Specific.md § Agent names): every spelling
        // reaches its agent and no other.
        let cases: &[(&str, AgentSoftware, AgentSoftware)] = &[
            ("cursor", AgentSoftware::Cursor, AgentSoftware::CursorCli),
            (
                "cursor-gui",
                AgentSoftware::Cursor,
                AgentSoftware::CursorCli,
            ),
            (
                "cursor-app",
                AgentSoftware::Cursor,
                AgentSoftware::CursorCli,
            ),
            ("grok-build-app", AgentSoftware::Cursor, AgentSoftware::Grok),
            (
                "cursor-cli",
                AgentSoftware::CursorCli,
                AgentSoftware::Cursor,
            ),
            (
                "cursor-agent",
                AgentSoftware::CursorCli,
                AgentSoftware::Cursor,
            ),
            (
                "antigravity",
                AgentSoftware::Antigravity,
                AgentSoftware::AntiGravity,
            ),
            (
                "antigravity-gui",
                AgentSoftware::Antigravity,
                AgentSoftware::AntiGravity,
            ),
            (
                "antigravity-app",
                AgentSoftware::Antigravity,
                AgentSoftware::AntiGravity,
            ),
            (
                "antigravity-cli",
                AgentSoftware::AntiGravity,
                AgentSoftware::Antigravity,
            ),
            (
                "agy",
                AgentSoftware::AntiGravity,
                AgentSoftware::Antigravity,
            ),
            (
                "minimax-code",
                AgentSoftware::MinimaxCode,
                AgentSoftware::Claude,
            ),
            ("mcode", AgentSoftware::MinimaxCode, AgentSoftware::Claude),
        ];
        for (name, reaches, not) in cases {
            assert!(
                applies_to(Some(&list(&[name])), *reaches),
                "`{name}` reaches {reaches:?}"
            );
            assert!(
                !applies_to(Some(&list(&[name])), *not),
                "`{name}` is not {not:?}"
            );
        }
        // The launcher's looser spellings are not configuration names.
        assert!(!applies_to(
            Some(&list(&["Cursor"])),
            AgentSoftware::CursorCli
        ));
        assert!(!applies_to(Some(&list(&["Cursor"])), AgentSoftware::Cursor));
        assert!(!applies_to(
            Some(&list(&["cursorcli"])),
            AgentSoftware::CursorCli
        ));
    }

    #[test]
    fn keys_map_to_report_kinds() {
        assert_eq!(
            kind_of_key("agent-config.commands.review.prompt"),
            "command"
        );
        assert_eq!(kind_of_key("agent-config.hooks.fmt"), "hook");
        assert_eq!(kind_of_key("agent-config.env.FOO"), "setting");
    }
}
