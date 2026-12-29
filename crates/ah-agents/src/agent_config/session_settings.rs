// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **session settings** emitter (SAC-M7;
//! `specs/Shared-Agent-Configuration/Session-Settings.md`): the default model
//! and reasoning effort, `agent-config.env`, context exclusion, the
//! `telemetry`, `auto-memory` and `commit-attribution` switches, and the
//! user-scope `ui.theme`, `ui.notifications` and `ui.status-line`.
//!
//! Support and the native form come only from the capability model's
//! configuration facet
//! (`ah_scenario_format::agent_question::config_facet::session_settings`,
//! SAC-AREQ5). This module renders the facet's writes and decides where each
//! [`SettingsDoc`] goes for this launch, under the README's delivery rules:
//!
//! - **Launch arguments and variables** (rule 1 with no file): flags
//!   (`--effort max`, `-c model_reasoning_effort="max"`), variables
//!   (`DISABLE_TELEMETRY=1`), and the inline settings documents of Claude
//!   Code (`--settings <json>`, merged by the Claude launcher into the
//!   process settings it already passes) and Antigravity CLI.
//! - **Session-private files named by a variable** (rule 1): Gemini CLI's
//!   system settings (`GEMINI_CLI_SYSTEM_SETTINGS_PATH`), OpenCode's
//!   configuration (`OPENCODE_CONFIG`) and TUI configuration
//!   (`OPENCODE_TUI_CONFIG`), and the ignore file Gemini's settings list.
//!   Each is refused when the launch environment already sets the variable,
//!   because replacing it would drop a file somebody else chose.
//! - **A project-root ignore file** (rule 3): Cursor CLI's `.cursorignore`.
//! - Documents with no session-private location (a launcher writes the file
//!   itself, the agent writes its own state into it, or the location was
//!   never measured) are reported `unsupported` with that reason; nothing is
//!   written to a home.
//!
//! Nothing configured is dropped: every value gets a report line, and a value
//! whose document cannot be delivered is `unsupported` with the reason.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use ah_config_types::agent_config::{AgentConfigResolution, LayerRef, Sourced};
use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::promoted::{
    FlagMode, ListStyle, flag_launch_mode,
};
use ah_scenario_format::agent_question::config_facet::session_settings::{
    AUTO_MEMORY, COMMIT_ATTRIBUTION, CONTEXT_IGNORE, DenyStyle, EFFORT, EFFORT_LEVELS, ENV,
    IgnoreForm, Literal, RESPECT_GITIGNORE, SessionForm, SettingsDoc, TELEMETRY, Target,
    UI_NOTIFICATIONS, UI_STATUS_LINE, UI_THEME, Write, acp_launch_flags, model_effort_levels,
};
use ah_scenario_format::agent_question::config_facet::{ConfigFacet, ConfigSupport, NativeForm};
use serde_json::{Map, Value};

use super::delivery::{
    AgentHome, DeliveryPlanner, LaunchSite, NO_SESSION_PRIVATE_LOCATION, NativeSites,
};
use super::keyed_files::{KeyedFile, KeyedFormat, KeyedMerge, LAUNCHER_SETTINGS_FLAG};
use super::report::{LaunchReport, ReportLine, ReportResult};
use super::{AgentConfigInputs, ConceptEmitter, TargetAgent, applies_to};

/// The session settings emitter.
pub struct SessionSettings;

impl ConceptEmitter for SessionSettings {
    fn concept(&self) -> &'static str {
        "session settings"
    }

    fn plan(
        &self,
        inputs: &AgentConfigInputs<'_>,
        target: &TargetAgent,
        delivery: &mut DeliveryPlanner<'_>,
        report: &mut LaunchReport,
    ) {
        let resolution = inputs.resolution;
        let mut out = Outputs::default();
        let facets = Facets { target };
        plan_model_and_effort(resolution, &facets, delivery.launch_model(), &mut out);
        plan_env(resolution, &facets, &mut out);
        let workspace = delivery.context().workspace.clone();
        plan_context(resolution, &facets, &workspace, &mut out);
        plan_switches(resolution, &facets, &mut out);
        plan_ui(resolution, &facets, &mut out);
        // SAC-M11's promoted keys, each concept in its own module, share
        // these outputs so every settings document and flag is delivered
        // once (delivery rules 1–3 and the keyed managed-home files).
        let context = super::promoted_forms::PlanContext::new(resolution, target, delivery);
        super::session_behaviour::plan(resolution, &facets, &context, &mut out);
        super::tools_and_shell::plan(resolution, &facets, &context, &mut out);
        super::ui_promoted::plan(resolution, &facets, &context, &mut out);
        super::agent_sandbox::plan(resolution, &facets, &context, &mut out);
        super::lsp::plan(resolution, &facets, &context, &mut out);
        // SAC-M12: the agents' own keys, then the native pass-through last,
        // so a native leaf for a shared concept is the value delivered.
        super::agent_specific::plan(resolution, &facets, &mut out);
        super::native::plan(resolution, &facets, &mut out);
        out.finish(target.agent, delivery, report);
    }
}

// ---------------------------------------------------------------------------
// Facet lookups
// ---------------------------------------------------------------------------

pub(super) struct Facets<'a> {
    pub(super) target: &'a TargetAgent,
}

impl Facets<'_> {
    /// The record of `key`, through the target's facet table (SAC-M10's
    /// structure; the only source of support and form).
    pub(super) fn get(&self, key: &str) -> ConfigFacet {
        self.target.facet(key)
    }

    /// The record of a per-agent key (`agents.<agent>.model`), spelled with
    /// the agent's configuration name as the facet records it.
    pub(super) fn per_agent(&self, key: &str) -> ConfigFacet {
        self.get(&format!("agents.{}.{key}", self.config_name()))
    }

    /// The launched agent's configuration name (`Agent-Specific.md` § Agent
    /// names): what its `agent-config.agents.<agent>` keys are spelled with.
    pub(super) fn config_name(&self) -> &'static str {
        ah_config_types::agent_config::agents::config_agent_name(self.target.agent)
    }

    pub(super) fn agent(&self) -> AgentSoftware {
        self.target.agent
    }
}

/// The session form of a delivering facet, or the line's refusal: the
/// facet's reason when it does not deliver, and an inconsistency report when
/// a delivering record names no session form.
pub(super) fn session_form(facet: &ConfigFacet) -> Result<SessionForm, (ReportResult, String)> {
    match facet.support {
        ConfigSupport::Unsupported(reason) => Err((ReportResult::Unsupported, reason.to_string())),
        ConfigSupport::Unverified(reason) => {
            Err((ReportResult::Unsupported, format!("unverified: {reason}")))
        }
        ConfigSupport::Supported | ConfigSupport::Partial(_) => match facet.native_form {
            Some(NativeForm::Session(form)) => Ok(form),
            _ => Err((
                ReportResult::Unsupported,
                "unverified: the capability record names no session-setting form".to_string(),
            )),
        },
    }
}

/// The loss a partial facet names.
pub(super) fn facet_loss(facet: &ConfigFacet) -> Option<&'static str> {
    match facet.support {
        ConfigSupport::Partial(loss) => Some(loss),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// What the lines plan
// ---------------------------------------------------------------------------

/// One planned effect of a report line.
#[derive(Clone, Debug)]
pub(super) enum Effect {
    /// Launch arguments.
    Args(Vec<String>),
    /// A process variable.
    Env(String, String),
    /// Set a key of a settings document.
    Set {
        doc: SettingsDoc,
        path: Vec<String>,
        value: Value,
    },
    /// Append to an array key of a settings document.
    Append {
        doc: SettingsDoc,
        path: Vec<String>,
        value: Value,
    },
    /// A pattern of the session-private ignore file `list` names.
    IgnoreFileLine { list: Target, pattern: String },
    /// A pattern of a project-root ignore file (rule 3).
    ProjectIgnoreLine { file: &'static str, pattern: String },
    /// The default model.
    Model(String),
    /// One tool removed through a removal flag; the lines' tools are joined
    /// into one flag (or one flag per tool) when the plan finishes, so the
    /// agent gets the flag once (SAC-M11 `disabled-tools` and the switches
    /// whose `false` removes a tool).
    ToolRemoval {
        flag: &'static str,
        style: ListStyle,
        name: String,
    },
    /// A file of its own, placed under the delivery rules (`sites`).
    File {
        sites: NativeSites,
        relative: std::path::PathBuf,
        contents: Vec<u8>,
    },
}

impl Effect {
    /// The settings document this effect needs.
    fn doc(&self) -> Option<SettingsDoc> {
        match self {
            Self::Set { doc, .. } | Self::Append { doc, .. } => Some(*doc),
            Self::IgnoreFileLine {
                list: Target::Setting { doc, .. },
                ..
            } => Some(*doc),
            _ => None,
        }
    }
}

pub(super) struct Planned {
    pub(super) line: ReportLine,
    pub(super) effects: Vec<Effect>,
}

#[derive(Default)]
pub(super) struct Outputs {
    pub(super) planned: Vec<Planned>,
}

/// A report line for `key` (a dotted `agent-config.` key) from `layer`.
pub(super) fn line(
    key: String,
    name: String,
    layer: &LayerRef,
    result: ReportResult,
    detail: String,
) -> ReportLine {
    ReportLine {
        key,
        kind: "setting".to_string(),
        name,
        result,
        detail,
        native_name: None,
        layer: layer.to_string(),
        required: false,
    }
}

impl Outputs {
    /// A line with nothing to deliver.
    pub(super) fn refuse(
        &mut self,
        key: String,
        name: String,
        layer: &LayerRef,
        result: ReportResult,
        detail: String,
    ) {
        self.planned.push(Planned {
            line: line(key, name, layer, result, detail),
            effects: Vec::new(),
        });
    }

    /// A delivered (or partial) line and its effects.
    pub(super) fn deliver(
        &mut self,
        key: String,
        name: String,
        layer: &LayerRef,
        loss: Option<String>,
        native: String,
        effects: Vec<Effect>,
    ) {
        let (result, detail) = match loss {
            Some(loss) => (ReportResult::Partial, format!("{loss}; {native}")),
            None => (ReportResult::Delivered, native),
        };
        self.planned.push(Planned {
            line: line(key, name, layer, result, detail),
            effects,
        });
    }

    /// Plan `writes` for one line: render them, or report the line
    /// delivered with no setting when there are none.
    pub(super) fn writes(
        &mut self,
        key: String,
        name: String,
        layer: &LayerRef,
        loss: Option<&str>,
        writes: &[Write],
        none_needed: &str,
    ) {
        if writes.is_empty() {
            let native = format!("holds with no setting: {none_needed}");
            self.deliver(
                key,
                name,
                layer,
                loss.map(str::to_string),
                native,
                Vec::new(),
            );
            return;
        }
        let mut effects = Vec::new();
        let mut native = Vec::new();
        for write in writes {
            let (effect, text) = render_write(write.target, &literal_value(write.value));
            effects.extend(effect);
            native.push(text);
        }
        self.deliver(
            key,
            name,
            layer,
            loss.map(str::to_string),
            native.join(", "),
            effects,
        );
    }

    /// Resolve the documents and files, mark the lines whose effects cannot
    /// be delivered, and hand the rest to the planner.
    fn finish(
        mut self,
        agent: AgentSoftware,
        delivery: &mut DeliveryPlanner<'_>,
        report: &mut LaunchReport,
    ) {
        // 1. Documents with no location this launch can use.
        let docs: BTreeSet<SettingsDoc> = self
            .planned
            .iter()
            .flat_map(|p| p.effects.iter().filter_map(Effect::doc))
            .collect();
        let mut locations: BTreeMap<SettingsDoc, DocLocation> = BTreeMap::new();
        let agent_home = delivery.context().home.clone();
        for doc in docs {
            let mut location = doc_location(doc, &agent_home);
            // An ACP stdio launch's command line takes only the flags the
            // facet records for it; a document carried by another flag
            // cannot reach the agent there.
            if delivery.launch().acp_stdio {
                if let Some(flag) = location.flag() {
                    if let Err(reason) = acp_accepts(agent, flag) {
                        location = DocLocation::Unavailable(reason);
                    }
                }
            }
            if let DocLocation::Unavailable(reason) = &location {
                self.refuse_where(|effect| effect.doc() == Some(doc), reason);
            }
            locations.insert(doc, location);
        }
        if delivery.launch().acp_stdio {
            self.refuse_flags_acp_lacks(agent);
        }
        if let Some(non_interactive) = delivery.launch().non_interactive {
            self.refuse_flags_of_other_mode(agent, non_interactive);
        }

        // 1b. Files of their own (language-server definitions, a sandbox
        // profile, output styles), placed under the delivery rules. Lines
        // that share one file (every language server of an agent that reads
        // one file of them) carry the same effect; it is placed once, and a
        // failure refuses every line that needs it.
        let mut placed_files: Vec<(std::path::PathBuf, Vec<u8>)> = Vec::new();
        let mut failed_files: Vec<(std::path::PathBuf, String)> = Vec::new();
        for index in 0..self.planned.len() {
            if !self.planned[index].line.result.reached_agent() {
                continue;
            }
            let files: Vec<(NativeSites, std::path::PathBuf, Vec<u8>)> = self.planned[index]
                .effects
                .iter()
                .filter_map(|effect| match effect {
                    Effect::File {
                        sites,
                        relative,
                        contents,
                    } => Some((*sites, relative.clone(), contents.clone())),
                    _ => None,
                })
                .collect();
            let mut placed = Vec::new();
            for (sites, relative, contents) in files {
                if placed_files.iter().any(|(path, bytes)| *path == relative && *bytes == contents)
                {
                    continue;
                }
                let failure = match failed_files.iter().find(|(path, _)| *path == relative) {
                    Some((_, reason)) => Some(reason.clone()),
                    None => match delivery.place(&sites, &relative, contents.clone()) {
                        Ok(placement) => {
                            placed.push(placement);
                            placed_files.push((relative, contents));
                            None
                        }
                        Err(not_placed) => {
                            failed_files.push((relative, not_placed.reason()));
                            Some(not_placed.reason())
                        }
                    },
                };
                if let Some(reason) = failure {
                    for placement in &placed {
                        delivery.withdraw(placement);
                    }
                    let planned = &mut self.planned[index];
                    planned.line.result = ReportResult::Unsupported;
                    planned.line.detail = reason;
                    break;
                }
            }
        }

        // 2. Session-private ignore files (rule 1), listed in their document.
        let mut list_appends: Vec<Effect> = Vec::new();
        let ignore_lists: BTreeSet<(SettingsDoc, &'static str)> = self
            .live_effects()
            .filter_map(|effect| match effect {
                Effect::IgnoreFileLine {
                    list: Target::Setting { doc, path },
                    ..
                } => Some((*doc, *path)),
                _ => None,
            })
            .collect();
        for (doc, path) in ignore_lists {
            let patterns: Vec<String> = self
                .live_effects()
                .filter_map(|effect| match effect {
                    Effect::IgnoreFileLine {
                        list: Target::Setting { doc: d, path: p },
                        pattern,
                    } if *d == doc && *p == path => Some(pattern.clone()),
                    _ => None,
                })
                .collect();
            let file = format!("{}-ignore", agent.cli_arg());
            match delivery.place(&session_site(), Path::new(&file), lines_file(&patterns)) {
                Ok(placement) => list_appends.push(Effect::Append {
                    doc,
                    path: key_path(doc, path),
                    value: Value::String(placement.path.display().to_string()),
                }),
                Err(not_placed) => self.refuse_where(
                    |effect| {
                        matches!(effect, Effect::IgnoreFileLine { list: Target::Setting { doc: d, .. }, .. } if *d == doc)
                    },
                    &not_placed.reason(),
                ),
            }
        }

        // 3. Project-root ignore files (rule 3).
        let project_files: BTreeSet<&'static str> = self
            .live_effects()
            .filter_map(|effect| match effect {
                Effect::ProjectIgnoreLine { file, .. } => Some(*file),
                _ => None,
            })
            .collect();
        for file in project_files {
            let patterns: Vec<String> = self
                .live_effects()
                .filter_map(|effect| match effect {
                    Effect::ProjectIgnoreLine { file: f, pattern } if *f == file => {
                        Some(pattern.clone())
                    }
                    _ => None,
                })
                .collect();
            let sites = NativeSites {
                workspace: Some(""),
                ..NativeSites::default()
            };
            if let Err(not_placed) = delivery.place(&sites, Path::new(file), lines_file(&patterns))
            {
                self.refuse_where(
                    |effect| matches!(effect, Effect::ProjectIgnoreLine { file: f, .. } if *f == file),
                    &not_placed.reason(),
                );
            }
        }

        // 4. The settings documents.
        let mut documents: BTreeMap<SettingsDoc, Value> = BTreeMap::new();
        for effect in self.live_effects().chain(list_appends.iter()) {
            match effect {
                Effect::Set { doc, path, value } => {
                    set_path(
                        documents.entry(*doc).or_insert_with(empty_object),
                        path,
                        value.clone(),
                    );
                }
                Effect::Append { doc, path, value } => {
                    append_path(
                        documents.entry(*doc).or_insert_with(empty_object),
                        path,
                        value.clone(),
                    );
                }
                _ => {}
            }
        }
        for (doc, document) in documents {
            match locations.get(&doc) {
                Some(DocLocation::InlineFlag(flag)) => {
                    delivery.add_launch_args([(*flag).to_string(), document.to_string()]);
                }
                Some(DocLocation::ManagedHomeFile {
                    home,
                    file,
                    format,
                    launcher_rewrites,
                }) => {
                    let keyed = KeyedFile {
                        home: home.clone(),
                        path: home.join(file),
                        format: *format,
                        values: document.clone(),
                        write: !launcher_rewrites,
                        merge: KeyedMerge::Keys,
                    };
                    match delivery.merge_into_managed_file(home, keyed) {
                        // The launcher merges the values into its own rewrite
                        // of the file; delivery records what to put back.
                        Ok(()) if *launcher_rewrites => delivery.add_launch_args([
                            LAUNCHER_SETTINGS_FLAG.to_string(),
                            document.to_string(),
                        ]),
                        Ok(()) => {}
                        Err(not_placed) => self
                            .refuse_where(|effect| effect.doc() == Some(doc), &not_placed.reason()),
                    }
                }
                Some(DocLocation::MergedFileFlag { flag, file, base }) => {
                    // The agent's own settings, with this session's values over
                    // them, in a session file the flag names instead.
                    let merged = match read_base_settings(base) {
                        Ok(mut merged) => {
                            overlay(&mut merged, document);
                            merged
                        }
                        Err(reason) => {
                            self.refuse_where(|effect| effect.doc() == Some(doc), &reason);
                            continue;
                        }
                    };
                    let contents = serde_json::to_vec_pretty(&merged).unwrap_or_default();
                    match delivery.place(&session_site(), Path::new(file), contents) {
                        Ok(placement) => delivery.add_launch_args([
                            (*flag).to_string(),
                            placement.path.display().to_string(),
                        ]),
                        Err(not_placed) => self
                            .refuse_where(|effect| effect.doc() == Some(doc), &not_placed.reason()),
                    }
                }
                Some(DocLocation::SessionFile { env, file }) => {
                    let contents = serde_json::to_vec_pretty(&document).unwrap_or_default();
                    match delivery.place(&session_site(), Path::new(file), contents) {
                        Ok(placement) => {
                            delivery.set_env(*env, placement.path.display().to_string())
                        }
                        Err(not_placed) => self
                            .refuse_where(|effect| effect.doc() == Some(doc), &not_placed.reason()),
                    }
                }
                Some(DocLocation::Unavailable(_)) | None => {}
            }
        }

        // 5. Arguments, variables and the model, in line order; the tools
        // the lines remove through one flag go to that flag once, after
        // them.
        let mut removals: Vec<(&'static str, ListStyle, Vec<String>)> = Vec::new();
        for planned in &self.planned {
            if !planned.line.result.reached_agent() {
                continue;
            }
            for effect in &planned.effects {
                match effect {
                    Effect::Args(args) => delivery.add_launch_args(args.iter().cloned()),
                    Effect::Env(name, value) => delivery.set_env(name.clone(), value.clone()),
                    Effect::Model(model) => delivery.set_default_model(model.clone()),
                    Effect::ToolRemoval { flag, style, name } => {
                        match removals.iter_mut().find(|(f, _, _)| f == flag) {
                            Some((_, _, names)) if names.contains(name) => {}
                            Some((_, _, names)) => names.push(name.clone()),
                            None => removals.push((flag, *style, vec![name.clone()])),
                        }
                    }
                    _ => {}
                }
            }
        }
        for (flag, style, names) in removals {
            delivery.add_launch_args(super::promoted_forms::list_flag_args(flag, style, &names));
        }
        for planned in self.planned {
            report.push(planned.line);
        }
    }

    /// The effects of the lines still delivering.
    fn live_effects(&self) -> impl Iterator<Item = &Effect> {
        self.planned
            .iter()
            .filter(|planned| planned.line.result.reached_agent())
            .flat_map(|planned| planned.effects.iter())
    }

    /// In an ACP stdio launch, refuse every delivering line whose launch
    /// argument the agent's ACP command does not take.
    fn refuse_flags_acp_lacks(&mut self, agent: AgentSoftware) {
        for planned in &mut self.planned {
            if !planned.line.result.reached_agent() {
                continue;
            }
            let refusal = planned.effects.iter().find_map(|effect| match effect {
                Effect::Args(args) => args.first().and_then(|flag| acp_accepts(agent, flag).err()),
                Effect::ToolRemoval { flag, .. } => acp_accepts(agent, flag).err(),
                _ => None,
            });
            if let Some(reason) = refusal {
                planned.line.result = ReportResult::Unsupported;
                planned.line.detail = reason;
            }
        }
    }

    /// Refuse every delivering line whose launch flag only the other launch
    /// mode takes (`LAUNCH_MODE_FLAGS`: `mcode exec --max-steps`, Claude
    /// Code's `--print`-only `--max-turns`, …). The value is the same in
    /// every mode; only its form is missing from this one.
    fn refuse_flags_of_other_mode(&mut self, agent: AgentSoftware, non_interactive: bool) {
        for planned in &mut self.planned {
            if !planned.line.result.reached_agent() {
                continue;
            }
            let refusal = planned.effects.iter().find_map(|effect| {
                let flag = match effect {
                    Effect::Args(args) => args.first()?.as_str(),
                    Effect::ToolRemoval { flag, .. } => flag,
                    _ => return None,
                };
                match (flag_launch_mode(agent, flag)?, non_interactive) {
                    (FlagMode::NonInteractiveOnly, false) => Some(format!(
                        "this is an interactive launch, and `{flag}` is taken by a \
                         non-interactive launch only"
                    )),
                    (FlagMode::InteractiveOnly, true) => Some(format!(
                        "this is a non-interactive launch, and `{flag}` is taken by an \
                         interactive launch only"
                    )),
                    _ => None,
                }
            });
            if let Some(reason) = refusal {
                planned.line.result = ReportResult::Unsupported;
                planned.line.detail = reason;
            }
        }
    }

    /// Turn every delivering line with an effect matching `needs` into an
    /// `unsupported` line with `reason`.
    fn refuse_where(&mut self, needs: impl Fn(&Effect) -> bool, reason: &str) {
        for planned in &mut self.planned {
            if planned.line.result.reached_agent() && planned.effects.iter().any(&needs) {
                planned.line.result = ReportResult::Unsupported;
                planned.line.detail = reason.to_string();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Locations
// ---------------------------------------------------------------------------

/// Where a settings document goes in this launch.
#[derive(Clone, Debug, PartialEq, Eq)]
enum DocLocation {
    /// Inline, as the value of this launch flag.
    InlineFlag(&'static str),
    /// A file of this name in the session directory, named by this variable.
    SessionFile {
        env: &'static str,
        file: &'static str,
    },
    /// A session file named by this launch flag, holding the agent's own
    /// settings file `base` (when present) with this session's values over
    /// it, because the flag replaces the default file rather than adding to
    /// it (Amp `--settings-file`).
    MergedFileFlag {
        flag: &'static str,
        file: &'static str,
        base: std::path::PathBuf,
    },
    /// A settings file in the Agent Harbor-managed home `home`, merged key
    /// by key and put back at teardown (`super::keyed_files`): through the
    /// launcher's own rewrite of the file (`launcher_rewrites`), or by
    /// delivery before the agent starts.
    ManagedHomeFile {
        home: std::path::PathBuf,
        file: &'static str,
        format: KeyedFormat,
        launcher_rewrites: bool,
    },
    /// Nowhere: the reason.
    Unavailable(String),
}

impl DocLocation {
    /// The launch flag that carries the document, if one does.
    fn flag(&self) -> Option<&'static str> {
        match self {
            Self::InlineFlag(flag) | Self::MergedFileFlag { flag, .. } => Some(flag),
            // The launcher marker never reaches the agent's command line.
            Self::SessionFile { .. } | Self::ManagedHomeFile { .. } | Self::Unavailable(_) => None,
        }
    }
}

/// Whether an ACP stdio launch of `agent` takes `flag`, or why not.
pub(crate) fn acp_accepts(agent: AgentSoftware, flag: &str) -> Result<(), String> {
    match acp_launch_flags(agent) {
        Some(flags) if flags.contains(&flag) => Ok(()),
        Some(flags) => Err(format!(
            "this is an ACP stdio launch, whose command takes no `{flag}` (it takes {})",
            flags.iter().map(|flag| format!("`{flag}`")).collect::<Vec<_>>().join(", ")
        )),
        None => Err(format!(
            "this is an ACP stdio launch, and no flag of {}'s ACP command is recorded, so              `{flag}` cannot be passed",
            agent.cli_arg()
        )),
    }
}

/// The agent's own settings file, as a JSON object; an absent file is an
/// empty object.
fn read_base_settings(base: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(base) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(value) if value.is_object() => Ok(value),
            _ => Err(format!(
                "{} is not a plain JSON object, so the session's settings cannot be merged over                  it",
                base.display()
            )),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(empty_object()),
        Err(error) => Err(format!("{} cannot be read: {error}", base.display())),
    }
}

/// `extra` over `base`: objects merge key by key, arrays gain `extra`'s
/// elements, any other value of `extra` replaces `base`'s.
fn overlay(base: &mut Value, extra: Value) {
    match (base, extra) {
        (Value::Object(base), Value::Object(extra)) => {
            for (key, value) in extra {
                match base.get_mut(&key) {
                    Some(existing) => overlay(existing, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (Value::Array(base), Value::Array(extra)) => {
            for value in extra {
                if !base.contains(&value) {
                    base.push(value);
                }
            }
        }
        (base, extra) => *base = extra,
    }
}

/// The variables the emitter itself sets to name its session files; each is
/// launcher-owned (`ah_config_types::agent_config::launcher_env`).
pub const SESSION_FILE_VARIABLES: &[&str] = &[
    "GEMINI_CLI_SYSTEM_SETTINGS_PATH",
    "OPENCODE_CONFIG",
    "OPENCODE_TUI_CONFIG",
];

fn doc_location(doc: SettingsDoc, home: &AgentHome) -> DocLocation {
    let agent_home: &Path = match home {
        AgentHome::Managed(path) | AgentHome::Host(path) => path,
    };
    // A file the agent's home holds, which only a managed home lets
    // delivery merge into; the user's own is never written.
    let managed = |file: &'static str,
                   format: KeyedFormat,
                   launcher_rewrites: bool,
                   agent: &str| {
        match home {
            AgentHome::Managed(path) => DocLocation::ManagedHomeFile {
                home: path.clone(),
                file,
                format,
                launcher_rewrites,
            },
            AgentHome::Host(_) => DocLocation::Unavailable(format!(
                "{NO_SESSION_PRIVATE_LOCATION}: {agent} reads it only from ~/{file}, which \
                 delivery merges into only in an Agent Harbor-managed home (`--home-isolation \
                 isolated`); this launch uses the user's own home, whose file is never written"
            )),
        }
    };
    let session_file = |env: &'static str, file: &'static str| {
        if std::env::var_os(env).is_some_and(|value| !value.is_empty()) {
            DocLocation::Unavailable(format!(
                "the launch environment already sets {env}, which delivery would replace"
            ))
        } else {
            DocLocation::SessionFile { env, file }
        }
    };
    match doc {
        SettingsDoc::ClaudeSettings => DocLocation::InlineFlag("--settings"),
        SettingsDoc::AgySettings => DocLocation::InlineFlag("--settings"),
        SettingsDoc::GeminiSystemSettings => {
            if let Some(present) = gemini_system_files().into_iter().find(|path| path.exists()) {
                return DocLocation::Unavailable(format!(
                    "Gemini CLI reads session settings as its system settings, and this host \
                     has {} of its own, which delivery would replace",
                    present.display()
                ));
            }
            if std::env::var_os("GEMINI_CLI_SYSTEM_DEFAULTS_PATH").is_some() {
                return DocLocation::Unavailable(
                    "the launch environment already sets GEMINI_CLI_SYSTEM_DEFAULTS_PATH, which \
                     moving the system settings would bypass"
                        .to_string(),
                );
            }
            session_file(
                "GEMINI_CLI_SYSTEM_SETTINGS_PATH",
                "gemini-system-settings.json",
            )
        }
        SettingsDoc::OpenCodeConfig => session_file("OPENCODE_CONFIG", "opencode-config.json"),
        SettingsDoc::OpenCodeTui => session_file("OPENCODE_TUI_CONFIG", "opencode-tui.json"),
        // Rewritten by their launchers at every launch: the session's values
        // ride that rewrite (`LAUNCHER_SETTINGS_FLAG`), over the launcher's
        // own keys.
        SettingsDoc::CopilotConfig => managed(
            ".copilot/config.json",
            KeyedFormat::Json,
            true,
            "Copilot CLI",
        ),
        SettingsDoc::GrokConfig => {
            managed(".grok/config.toml", KeyedFormat::Toml, true, "Grok Build")
        }
        // Written by the agent itself, never by a launcher: delivery merges
        // the values in before the agent starts.
        SettingsDoc::CursorCliConfig => managed(
            ".cursor/cli-config.json",
            KeyedFormat::Json,
            false,
            "Cursor CLI",
        ),
        SettingsDoc::AmpSettings => DocLocation::MergedFileFlag {
            flag: "--settings-file",
            file: "amp-settings.json",
            base: agent_home.join(".config/amp/settings.json"),
        },
        SettingsDoc::QwenSettings => {
            managed(".qwen/settings.json", KeyedFormat::Json, true, "Qwen Code")
        }
        // `copilot config` writes this file and no launcher rewrites it, so
        // delivery merges into it before the agent starts.
        SettingsDoc::CopilotSettings => managed(
            ".copilot/settings.json",
            KeyedFormat::Json,
            false,
            "Copilot CLI",
        ),
        SettingsDoc::CursorSandbox => managed(
            ".cursor/sandbox.json",
            KeyedFormat::Json,
            false,
            "Cursor CLI",
        ),
        SettingsDoc::MinimaxSettings => DocLocation::Unavailable(
            "MiniMax Code reads it from its runtime settings, whose session-private location is \
             not known (`mcode exec --config` names one for `exec` only and was not measured)"
                .to_string(),
        ),
        SettingsDoc::ZcodeSettings => DocLocation::Unavailable(
            "no session-private location of ZCode's settings file was measured (ZCode is never \
             run on the measuring host)"
                .to_string(),
        ),
    }
}

/// Gemini CLI's system settings and system defaults at their platform paths
/// (`getSystemSettingsPath`, `getSystemDefaultsPath` in gemini-cli
/// `packages/cli/src/config/settings.ts`).
fn gemini_system_files() -> Vec<std::path::PathBuf> {
    let settings = if cfg!(target_os = "macos") {
        "/Library/Application Support/GeminiCli/settings.json"
    } else if cfg!(target_os = "windows") {
        "C:\\ProgramData\\gemini-cli\\settings.json"
    } else {
        "/etc/gemini-cli/settings.json"
    };
    let settings = std::path::PathBuf::from(settings);
    let defaults = settings.with_file_name("system-defaults.json");
    vec![settings, defaults]
}

/// The session directory's subdirectory for session-setting files; the
/// variables name the files, so the launch gets no argument for it.
fn session_site() -> NativeSites {
    NativeSites {
        launch: Some(LaunchSite {
            dir: "session-settings",
            inner: "",
            args: |_| Vec::new(),
        }),
        ..NativeSites::default()
    }
}

/// How a document is named in the report.
pub(super) fn doc_label(doc: SettingsDoc) -> &'static str {
    match doc {
        SettingsDoc::ClaudeSettings => "the session's Claude Code settings (`--settings`)",
        SettingsDoc::GeminiSystemSettings => {
            "the session's Gemini CLI system settings (GEMINI_CLI_SYSTEM_SETTINGS_PATH)"
        }
        SettingsDoc::AgySettings => "the session's Antigravity settings (`--settings`)",
        SettingsDoc::OpenCodeConfig => "the session's OpenCode configuration (OPENCODE_CONFIG)",
        SettingsDoc::OpenCodeTui => {
            "the session's OpenCode TUI configuration (OPENCODE_TUI_CONFIG)"
        }
        SettingsDoc::CopilotConfig => {
            "the managed home's ~/.copilot/config.json (merged into the Copilot launcher's \
             rewrite; removed at teardown)"
        }
        SettingsDoc::CursorCliConfig => {
            "the managed home's ~/.cursor/cli-config.json (merged before launch; removed at \
             teardown, the agent's own state kept)"
        }
        SettingsDoc::GrokConfig => {
            "the managed home's $GROK_HOME/config.toml (merged into the Grok launcher's rewrite; \
             removed at teardown)"
        }
        SettingsDoc::AmpSettings => {
            "the session's Amp settings (`--settings-file`, over the user's own)"
        }
        SettingsDoc::QwenSettings => {
            "the managed home's ~/.qwen/settings.json (merged into the Qwen launcher's rewrite; \
             removed at teardown)"
        }
        SettingsDoc::ZcodeSettings => "ZCode's settings",
        SettingsDoc::CopilotSettings => {
            "the managed home's ~/.copilot/settings.json (merged before launch; removed at \
             teardown)"
        }
        SettingsDoc::CursorSandbox => {
            "the managed home's ~/.cursor/sandbox.json (merged before launch; removed at teardown)"
        }
        SettingsDoc::MinimaxSettings => "MiniMax Code's runtime settings",
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

pub(super) fn literal_value(literal: Literal) -> Value {
    match literal {
        Literal::Bool(value) => Value::Bool(value),
        Literal::Str(value) => Value::String(value.to_string()),
        Literal::Int(value) => Value::from(value),
    }
}

/// A value as a variable's or a flag's text.
pub(super) fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Render one write: its effect and how the report names it.
pub(super) fn render_write(target: Target, value: &Value) -> (Option<Effect>, String) {
    match target {
        Target::Flag(flag) => {
            let text = value_text(value);
            let native = format!("`{flag} {text}`");
            (Some(Effect::Args(vec![flag.to_string(), text])), native)
        }
        Target::BareFlag(flag) => {
            // A bare flag is passed for `true` only; the facet never pairs one
            // with `false`.
            if value == &Value::Bool(true) {
                (
                    Some(Effect::Args(vec![flag.to_string()])),
                    format!("`{flag}`"),
                )
            } else {
                (None, format!("no `{flag}`"))
            }
        }
        Target::ConfigOverride { flag, path } => {
            // A JSON scalar is also a TOML scalar for strings without control
            // characters and for booleans (Codex parses `-c` values as TOML,
            // Muse as JSON).
            let argument = format!("{path}={value}");
            let native = format!("`{flag} {argument}`");
            (Some(Effect::Args(vec![flag.to_string(), argument])), native)
        }
        Target::Env(name) => {
            let text = value_text(value);
            let native = format!("{name}={text} in the agent's environment");
            (Some(Effect::Env(name.to_string(), text)), native)
        }
        Target::Setting { doc, path } => {
            let native = format!("`{path}` = {value} in {}", doc_label(doc));
            (
                Some(Effect::Set {
                    doc,
                    path: key_path(doc, path),
                    value: value.clone(),
                }),
                native,
            )
        }
    }
}

/// A settings key as the document's path segments: Amp's keys are flat names
/// that contain dots (`amp.permissions`), every other document nests.
pub(super) fn key_path(doc: SettingsDoc, path: &str) -> Vec<String> {
    match doc {
        SettingsDoc::AmpSettings => vec![path.to_string()],
        _ => dotted(path),
    }
}

pub(super) fn dotted(path: &str) -> Vec<String> {
    path.split('.').map(str::to_string).collect()
}

pub(super) fn empty_object() -> Value {
    Value::Object(Map::new())
}

/// The object at `path` in `document`, created as needed (a non-object in the
/// way is replaced: these documents are built here from nothing).
fn object_at<'a>(document: &'a mut Value, path: &[String]) -> &'a mut Map<String, Value> {
    let mut cursor = document;
    for part in path {
        if !cursor.is_object() {
            *cursor = empty_object();
        }
        cursor = cursor
            .as_object_mut()
            .expect("made an object above")
            .entry(part.clone())
            .or_insert_with(empty_object);
    }
    if !cursor.is_object() {
        *cursor = empty_object();
    }
    cursor.as_object_mut().expect("made an object above")
}

pub(super) fn set_path(document: &mut Value, path: &[String], value: Value) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    object_at(document, parents).insert(last.clone(), value);
}

pub(super) fn append_path(document: &mut Value, path: &[String], value: Value) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let slot = object_at(document, parents)
        .entry(last.clone())
        .or_insert_with(|| Value::Array(Vec::new()));
    if !slot.is_array() {
        *slot = Value::Array(Vec::new());
    }
    if let Some(array) = slot.as_array_mut() {
        if !array.contains(&value) {
            array.push(value);
        }
    }
}

fn lines_file(lines: &[String]) -> Vec<u8> {
    let mut text = String::from("# Agent Harbor agent-config context.ignore for this session\n");
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    text.into_bytes()
}

/// `argv` as one POSIX shell command: each element single-quoted unless it
/// holds only characters no shell treats specially.
pub fn shell_join(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| {
            let plain = !arg.is_empty()
                && arg.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c));
            if plain {
                arg.clone()
            } else {
                format!("'{}'", arg.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A gitignore pattern as a deny rule's glob, or why it has none.
///
/// A leading `/` anchors the pattern at the workspace root (the agent's
/// working directory); a trailing `/` names a directory, whose contents the
/// rule must cover; a negation (`!…`) re-includes and has no deny form.
pub fn deny_glob(
    pattern: &str,
    style: DenyStyle,
    workspace: &Path,
) -> Result<String, &'static str> {
    if pattern.starts_with('!') {
        return Err("a negated pattern re-includes files and has no deny-rule form");
    }
    let (anchored, rest) = match pattern.strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, pattern),
    };
    let mut glob = rest.to_string();
    if glob.ends_with('/') {
        glob.push_str("**");
    }
    Ok(match style {
        // Claude Code and Grok Build read a rule's path relative to the
        // working directory with gitignore matching; `./` keeps an anchored
        // pattern at the root (a bare `/` would be relative to the settings
        // file, https://code.claude.com/docs/en/iam#read-and-edit).
        DenyStyle::ReadRule if anchored => format!("Read(./{glob})"),
        DenyStyle::ReadRule => format!("Read({glob})"),
        // Amp matches a rule against the path its Read tool is given, which
        // is absolute (measured 2026-12-05 with `amp permissions test`: a
        // workspace-relative `secrets/**` does not match
        // `<workspace>/secrets/x`), so an anchored pattern is made absolute.
        DenyStyle::AmpReject if anchored => format!("{}/{glob}", workspace.display()),
        // OpenCode matches the workspace-relative path; in both, an
        // unanchored single-segment pattern matches at any depth.
        DenyStyle::GlobDeny | DenyStyle::AmpReject if !anchored && !glob.contains('/') => {
            format!("**/{glob}")
        }
        DenyStyle::GlobDeny | DenyStyle::AmpReject => glob,
    })
}

// ---------------------------------------------------------------------------
// Model and reasoning effort
// ---------------------------------------------------------------------------

fn effort_id(effort: ah_config_types::agent_config::Effort) -> &'static str {
    use ah_config_types::agent_config::Effort;
    match effort {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
        Effort::Xhigh => "xhigh",
        Effort::Max => "max",
    }
}

/// The level `asked` becomes: the agent's native name for it or, when the
/// agent lacks it, for the nearest lower level it has; then, when the model's
/// levels are known, clamped down to the nearest level the model advertises.
/// Returns the shared level delivered, its native name, and why it differs.
pub fn clamp_effort(
    asked: &str,
    levels: &[(&str, &'static str)],
    model_levels: Option<(&str, &[&str])>,
) -> Option<(&'static str, &'static str, Option<String>)> {
    let position = EFFORT_LEVELS.iter().position(|level| *level == asked)?;
    let mut reason = None;
    for shared in EFFORT_LEVELS[..=position].iter().rev() {
        let Some((_, native)) = levels.iter().find(|(level, _)| level == shared) else {
            if reason.is_none() {
                reason = Some(format!("the agent has no `{asked}` level"));
            }
            continue;
        };
        if let Some((model, advertised)) = model_levels {
            if !advertised.contains(native) {
                reason = Some(format!("{model} advertises only {}", advertised.join(", ")));
                continue;
            }
        }
        return Some((*shared, native, reason));
    }
    None
}

fn plan_model_and_effort(
    resolution: &AgentConfigResolution,
    facets: &Facets<'_>,
    launch_model: Option<&str>,
    out: &mut Outputs,
) {
    let target = facets.agent();
    let mut per_agent_effort: Option<(String, &Sourced<ah_config_types::agent_config::Effort>)> =
        None;
    let mut configured_model: Option<String> = None;
    for (agent, settings) in &resolution.agents {
        let for_target = applies_to(Some(std::slice::from_ref(agent)), target);
        if let Some(model) = &settings.model {
            let key = format!("agent-config.agents.{agent}.model");
            let name = format!("agents.{agent}.model");
            if !for_target {
                out.refuse(
                    key,
                    name,
                    &model.layer,
                    ReportResult::Ignored,
                    format!("for {agent} only"),
                );
            } else if let Some(launch) = launch_model {
                out.refuse(
                    key,
                    name,
                    &model.layer,
                    ReportResult::Ignored,
                    format!("the launch names its own model (`{launch}`)"),
                );
            } else {
                // The launcher's model option carries the value; a record
                // whose form is the launcher's own provider file (ZCode's,
                // SAC-M10) is the same delivery, with the record's loss.
                let facet = facets.per_agent("model");
                let launcher_model = match facet.native_form {
                    Some(NativeForm::Session(SessionForm::LauncherModel)) => true,
                    Some(NativeForm::Native { .. }) => facet.support.delivers(),
                    _ => false,
                };
                match session_form(&facet) {
                    Err((result, reason)) if !launcher_model => {
                        out.refuse(key, name, &model.layer, result, reason)
                    }
                    _ if launcher_model => {
                        configured_model = Some(model.value.clone());
                        out.deliver(
                            key,
                            name,
                            &model.layer,
                            facet_loss(&facet).map(str::to_string),
                            format!("the agent is launched with `{}`", model.value),
                            vec![Effect::Model(model.value.clone())],
                        );
                    }
                    _ => out.refuse(
                        key,
                        name,
                        &model.layer,
                        ReportResult::Unsupported,
                        "unverified: the capability record's form is not a model option"
                            .to_string(),
                    ),
                }
            }
        }
        if let Some(effort) = &settings.effort {
            if for_target {
                per_agent_effort = Some((agent.clone(), effort));
            } else {
                out.refuse(
                    format!("agent-config.agents.{agent}.effort"),
                    format!("agents.{agent}.effort"),
                    &effort.layer,
                    ReportResult::Ignored,
                    format!("for {agent} only"),
                );
            }
        }
    }

    if let Some(shared) = &resolution.effort {
        if let Some((agent, _)) = &per_agent_effort {
            // The agent's own record decides first: a key the agent version
            // cannot host (or has no record for) is reported with the
            // record's reason; only a hostable one is "overridden".
            let (result, detail) = match session_form(&facets.get(EFFORT)) {
                Err(refusal) => refusal,
                Ok(_) => (
                    ReportResult::Ignored,
                    format!("overridden by agent-config.agents.{agent}.effort"),
                ),
            };
            out.refuse(
                "agent-config.effort".to_string(),
                "effort".to_string(),
                &shared.layer,
                result,
                detail,
            );
        }
    }
    let (key, name, effort) = match (&per_agent_effort, &resolution.effort) {
        (Some((agent, effort)), _) => (
            format!("agent-config.agents.{agent}.effort"),
            format!("agents.{agent}.effort"),
            *effort,
        ),
        (None, Some(effort)) => (
            "agent-config.effort".to_string(),
            "effort".to_string(),
            effort,
        ),
        (None, None) => return,
    };
    let asked = effort_id(effort.value);
    let facet = if per_agent_effort.is_some() {
        facets.per_agent("effort")
    } else {
        facets.get(EFFORT)
    };
    let form = match session_form(&facet) {
        Ok(form) => form,
        Err((result, reason)) => return out.refuse(key, name, &effort.layer, result, reason),
    };
    let SessionForm::Effort {
        target: native_target,
        levels,
        per_model,
    } = form
    else {
        return out.refuse(
            key,
            name,
            &effort.layer,
            ReportResult::Unsupported,
            "unverified: the capability record's form is not an effort setting".to_string(),
        );
    };
    let model = launch_model.map(str::to_string).or(configured_model);
    let model_levels = if per_model {
        model.as_deref().and_then(|model| {
            model_effort_levels(target, facets.target.version.as_deref(), model)
                .map(|levels| (model, levels))
        })
    } else {
        None
    };
    let Some((delivered, native, reason)) = clamp_effort(asked, levels, model_levels) else {
        return out.refuse(
            key,
            name,
            &effort.layer,
            ReportResult::Unsupported,
            format!("the agent has no level at or below `{asked}`"),
        );
    };
    let (effect, mut text) = render_write(native_target, &Value::String(native.to_string()));
    if per_model && model_levels.is_none() {
        text.push_str(
            "; the model's levels are not recorded, so the level is passed as asked and the \
             agent decides",
        );
    }
    let mut losses: Vec<String> = Vec::new();
    if delivered != asked {
        losses.push(format!(
            "effort {asked} → {delivered}: {}",
            reason.unwrap_or_default()
        ));
    }
    if let Some(loss) = facet_loss(&facet) {
        losses.push(loss.to_string());
    }
    let loss = (!losses.is_empty()).then(|| losses.join("; "));
    out.deliver(
        key,
        name,
        &effort.layer,
        loss,
        text,
        effect.into_iter().collect(),
    );
}

// ---------------------------------------------------------------------------
// Environment
// ---------------------------------------------------------------------------

/// Variables ZCode never takes from a repository or workspace layer's
/// `agent-config.env`, with or without consent. The rule behind the list:
/// repository content never chooses a program or a configuration for ZCode or
/// for a tool it runs (specs/3rd-Party-Agents/Zai-ZCode.md). Each name below
/// selects a program to run (an editor, a pager, an askpass or ssh command),
/// code to load (a loader, interpreter or shell startup setting), a
/// configuration (git's, OpenSSL's, a home or config directory), what is
/// trusted, or where traffic goes. The operator's own layers (user, team,
/// org, system), `--agent-flags` and the inherited environment are not
/// restricted by this list.
const ZCODE_REPOSITORY_REFUSED_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "ENV",
    "BASH_ENV",
    "EDITOR",
    "VISUAL",
    "PAGER",
    "SSH_ASKPASS",
    "OPENSSL_CONF",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "GIT_CONFIG",
    "GIT_EXEC_PATH",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_PROXY_COMMAND",
    "GIT_EXTERNAL_DIFF",
    "GIT_PAGER",
    "GIT_EDITOR",
    "GIT_ASKPASS",
    "PYTHONHOME",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PERL5OPT",
    "PERL5LIB",
    "RUBYOPT",
    "RUBYLIB",
    "XDG_CONFIG_HOME",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "DOTENV_KEY",
];

/// Prefixes of further names [`ZCODE_REPOSITORY_REFUSED_ENV`] covers: the
/// dynamic loaders' (`LD_PRELOAD`, `LD_AUDIT`, `DYLD_INSERT_LIBRARIES`, ...),
/// Node's (`NODE_OPTIONS`, `NODE_PATH`, `NODE_EXTRA_CA_CERTS`, ...), ZCode's
/// own, git's configuration (`GIT_CONFIG_GLOBAL`, `GIT_CONFIG_COUNT`, ...;
/// the plain `GIT_CONFIG` is listed above) and npm's settings.
const ZCODE_REPOSITORY_REFUSED_ENV_PREFIXES: &[&str] = &[
    "LD_",
    "DYLD_",
    "NODE_",
    "ZCODE_",
    "GIT_CONFIG_",
    "NPM_CONFIG_",
];

/// Whether `agent` refuses `name` from a repository or workspace layer
/// ([`ZCODE_REPOSITORY_REFUSED_ENV`]); names are compared without regard to
/// ASCII case.
fn refuses_repository_env(agent: AgentSoftware, name: &str) -> bool {
    agent == AgentSoftware::Zcode
        && (ZCODE_REPOSITORY_REFUSED_ENV
            .iter()
            .any(|listed| listed.eq_ignore_ascii_case(name))
            || ZCODE_REPOSITORY_REFUSED_ENV_PREFIXES.iter().any(|prefix| {
                name.as_bytes()
                    .get(..prefix.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(prefix.as_bytes()))
            }))
}

fn plan_env(resolution: &AgentConfigResolution, facets: &Facets<'_>, out: &mut Outputs) {
    if resolution.env.is_empty() {
        return;
    }
    let facet = facets.get(ENV);
    for (name, value) in &resolution.env {
        let key = format!("agent-config.env.{name}");
        let item = format!("env.{name}");
        // Validation drops a layer that sets a launcher-owned name; refuse it
        // here too, so a resolution built any other way still cannot take the
        // agent off the launcher's proxy or credential route.
        if let Err(problem) =
            ah_config_types::agent_config::launcher_env::validate_not_launcher_owned(name)
        {
            out.refuse(key, item, &value.layer, ReportResult::Unsupported, problem);
            continue;
        }
        // Consent lets a repository value in; for these names and this agent
        // nothing does. The line names the variable, never its value.
        if value.layer.is_untrusted() && refuses_repository_env(facets.agent(), name) {
            out.refuse(
                key,
                item,
                &value.layer,
                ReportResult::Unsupported,
                format!(
                    "refused: ZCode takes {name} from no repository or workspace layer, \
                     because it can make ZCode or a tool it runs load code or settings; \
                     set it in a user layer or your own environment"
                ),
            );
            continue;
        }
        match session_form(&facet) {
            Ok(SessionForm::ProcessEnv) => out.deliver(
                key,
                item,
                &value.layer,
                None,
                format!("{name} set in the agent's environment"),
                vec![Effect::Env(name.clone(), value.value.clone())],
            ),
            Ok(_) => out.refuse(
                key,
                item,
                &value.layer,
                ReportResult::Unsupported,
                "unverified: the capability record's form is not the process environment"
                    .to_string(),
            ),
            Err((result, reason)) => out.refuse(key, item, &value.layer, result, reason),
        }
    }
}

// ---------------------------------------------------------------------------
// Context exclusion
// ---------------------------------------------------------------------------

fn plan_context(
    resolution: &AgentConfigResolution,
    facets: &Facets<'_>,
    workspace: &Path,
    out: &mut Outputs,
) {
    let context = &resolution.context;
    if !context.ignore.is_empty() {
        let facet = facets.get(CONTEXT_IGNORE);
        for pattern in &context.ignore {
            let key = "agent-config.context.ignore".to_string();
            let name = format!("context.ignore {}", pattern.value);
            let form = match session_form(&facet) {
                Ok(SessionForm::Ignore(form)) => form,
                Ok(_) => {
                    out.refuse(
                        key,
                        name,
                        &pattern.layer,
                        ReportResult::Unsupported,
                        "unverified: the capability record's form is not context exclusion"
                            .to_string(),
                    );
                    continue;
                }
                Err((result, reason)) => {
                    out.refuse(key, name, &pattern.layer, result, reason);
                    continue;
                }
            };
            let loss = facet_loss(&facet).map(str::to_string);
            match form {
                IgnoreForm::DenyRead { target, style } => {
                    let glob = match deny_glob(&pattern.value, style, workspace) {
                        Ok(glob) => glob,
                        Err(why) => {
                            out.refuse(
                                key,
                                name,
                                &pattern.layer,
                                ReportResult::Unsupported,
                                why.to_string(),
                            );
                            continue;
                        }
                    };
                    let (effect, native) = deny_effect(target, style, glob);
                    match effect {
                        Some(effect) => {
                            out.deliver(key, name, &pattern.layer, loss, native, vec![effect])
                        }
                        None => {
                            out.refuse(key, name, &pattern.layer, ReportResult::Unsupported, native)
                        }
                    }
                }
                IgnoreForm::IgnoreFile { list } => {
                    let label = match list {
                        Target::Setting { doc, .. } => doc_label(doc),
                        _ => "the session",
                    };
                    out.deliver(
                        key,
                        name,
                        &pattern.layer,
                        loss,
                        format!("in a session-private ignore file listed in {label}"),
                        vec![Effect::IgnoreFileLine {
                            list,
                            pattern: pattern.value.clone(),
                        }],
                    );
                }
                IgnoreForm::ProjectIgnoreFile(file) => out.deliver(
                    key,
                    name,
                    &pattern.layer,
                    loss,
                    format!("in the workspace's `{file}`, excluded from git for the session"),
                    vec![Effect::ProjectIgnoreLine {
                        file,
                        pattern: pattern.value.clone(),
                    }],
                ),
            }
        }
    }
    if let Some(value) = &context.respect_gitignore {
        plan_switch(
            facets,
            RESPECT_GITIGNORE,
            "context.respect-gitignore",
            value,
            "the agent's default",
            out,
        );
    }
}

/// One deny rule's effect.
fn deny_effect(target: Target, style: DenyStyle, glob: String) -> (Option<Effect>, String) {
    match (target, style) {
        (Target::Flag(flag), DenyStyle::ReadRule) => {
            let native = format!("`{flag} {glob}`");
            (Some(Effect::Args(vec![flag.to_string(), glob])), native)
        }
        (Target::Setting { doc, path }, DenyStyle::ReadRule) => {
            let native = format!("deny rule `{glob}` in `{path}` of {}", doc_label(doc));
            (
                Some(Effect::Append {
                    doc,
                    path: key_path(doc, path),
                    value: Value::String(glob),
                }),
                native,
            )
        }
        (Target::Setting { doc, path }, DenyStyle::GlobDeny) => {
            let native = format!("`{path}` {{\"{glob}\": \"deny\"}} in {}", doc_label(doc));
            let mut segments = key_path(doc, path);
            segments.push(glob);
            (
                Some(Effect::Set {
                    doc,
                    path: segments,
                    value: Value::String("deny".to_string()),
                }),
                native,
            )
        }
        (Target::Setting { doc, path }, DenyStyle::AmpReject) => {
            let native = format!(
                "a `reject` rule for `{glob}` in `{path}` of {}",
                doc_label(doc)
            );
            (
                Some(Effect::Append {
                    doc,
                    path: key_path(doc, path),
                    value: serde_json::json!({
                        "tool": "Read",
                        "matches": {"path": glob},
                        "action": "reject",
                    }),
                }),
                native,
            )
        }
        _ => (
            None,
            "unverified: the capability record's deny-rule form has no rendering".to_string(),
        ),
    }
}

// ---------------------------------------------------------------------------
// Behaviour switches and terminal presentation
// ---------------------------------------------------------------------------

/// A boolean key through a [`SessionForm::Switch`].
pub(super) fn plan_switch(
    facets: &Facets<'_>,
    facet_key: &str,
    name: &str,
    value: &Sourced<bool>,
    none_needed: &str,
    out: &mut Outputs,
) {
    let key = format!("agent-config.{name}");
    let facet = facets.get(facet_key);
    match session_form(&facet) {
        Ok(SessionForm::Switch { on, off }) => {
            let writes = if value.value { on } else { off };
            // A partial record's loss is about a value that has a form and
            // writes something (Copilot's client-side-only `false`); when one
            // value has no form at all, the loss is that value's refusal and
            // the other value is delivered in full (Muse's notifications).
            let both_have_forms = on.is_some() && off.is_some();
            match writes {
                Some(writes) => {
                    let loss = facet_loss(&facet).filter(|_| both_have_forms && !writes.is_empty());
                    out.writes(
                        key,
                        name.to_string(),
                        &value.layer,
                        loss,
                        writes,
                        none_needed,
                    )
                }
                None => out.refuse(
                    key,
                    name.to_string(),
                    &value.layer,
                    ReportResult::Unsupported,
                    facet_loss(&facet)
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("the agent has no form for `{}`", value.value)),
                ),
            }
        }
        Ok(_) => out.refuse(
            key,
            name.to_string(),
            &value.layer,
            ReportResult::Unsupported,
            "unverified: the capability record's form is not a switch".to_string(),
        ),
        Err((result, reason)) => out.refuse(key, name.to_string(), &value.layer, result, reason),
    }
}

/// An enumerated key through a [`SessionForm::Choice`].
pub(super) fn plan_choice(
    facets: &Facets<'_>,
    facet_key: &str,
    name: &str,
    choice: &str,
    layer: &LayerRef,
    none_needed: &str,
    out: &mut Outputs,
) {
    let key = format!("agent-config.{name}");
    let facet = facets.get(facet_key);
    match session_form(&facet) {
        Ok(SessionForm::Choice(values)) => {
            match values
                .iter()
                .find(|(value, _)| *value == choice)
                .and_then(|(_, writes)| *writes)
            {
                // A value with a form is delivered in full; the record's loss
                // is about the values without one.
                Some(writes) => out.writes(key, name.to_string(), layer, None, writes, none_needed),
                None => out.refuse(
                    key,
                    name.to_string(),
                    layer,
                    ReportResult::Unsupported,
                    match facet_loss(&facet) {
                        Some(loss) => format!("`{choice}` has no form: {loss}"),
                        None => format!("the agent has no form for `{choice}`"),
                    },
                ),
            }
        }
        Ok(_) => out.refuse(
            key,
            name.to_string(),
            layer,
            ReportResult::Unsupported,
            "unverified: the capability record's form is not a choice".to_string(),
        ),
        Err((result, reason)) => out.refuse(key, name.to_string(), layer, result, reason),
    }
}

fn plan_switches(resolution: &AgentConfigResolution, facets: &Facets<'_>, out: &mut Outputs) {
    if let Some(value) = &resolution.telemetry {
        plan_switch(
            facets,
            TELEMETRY,
            "telemetry",
            value,
            "the agent's default",
            out,
        );
    }
    if let Some(value) = &resolution.auto_memory {
        plan_switch(
            facets,
            AUTO_MEMORY,
            "auto-memory",
            value,
            "the agent's default",
            out,
        );
    }
    if let Some(value) = &resolution.commit_attribution {
        use ah_config_types::agent_config::CommitAttribution;
        let (choice, none_needed) = match value.value {
            CommitAttribution::AgentDefault => ("agent-default", "the agent's default"),
            CommitAttribution::None => ("none", "the agent adds no attribution to its commits"),
        };
        plan_choice(
            facets,
            COMMIT_ATTRIBUTION,
            "commit-attribution",
            choice,
            &value.layer,
            none_needed,
            out,
        );
    }
}

fn plan_ui(resolution: &AgentConfigResolution, facets: &Facets<'_>, out: &mut Outputs) {
    let ui = &resolution.ui;
    if let Some(theme) = &ui.theme {
        use ah_config_types::agent_config::UiTheme;
        let choice = match theme.value {
            UiTheme::Auto => "auto",
            UiTheme::Dark => "dark",
            UiTheme::Light => "light",
        };
        plan_choice(
            facets,
            UI_THEME,
            "ui.theme",
            choice,
            &theme.layer,
            "the agent's default",
            out,
        );
    }
    if let Some(value) = &ui.notifications {
        plan_switch(
            facets,
            UI_NOTIFICATIONS,
            "ui.notifications",
            value,
            "the agent's default",
            out,
        );
    }
    if let Some(argv) = &ui.status_line {
        let key = "agent-config.ui.status-line".to_string();
        let name = "ui.status-line".to_string();
        match session_form(&facets.get(UI_STATUS_LINE)) {
            Ok(SessionForm::StatusLine(target)) => {
                let value = serde_json::json!({
                    "type": "command",
                    "command": shell_join(&argv.value),
                });
                let (effect, native) = render_write(target, &value);
                out.deliver(
                    key,
                    name,
                    &argv.layer,
                    None,
                    native,
                    effect.into_iter().collect(),
                );
            }
            Ok(_) => out.refuse(
                key,
                name,
                &argv.layer,
                ReportResult::Unsupported,
                "unverified: the capability record's form is not a status line".to_string(),
            ),
            Err((result, reason)) => out.refuse(key, name, &argv.layer, result, reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One `[agent-config.env]` layer of scope `tag` at `tier`.
    fn env_layer(
        tag: &str,
        tier: ah_config_types::policy_floor::ConfigScopeTier,
        toml_text: &str,
    ) -> ah_config_types::sandbox_profiles::ConfigLayerView {
        ah_config_types::sandbox_profiles::ConfigLayerView {
            scope: ah_config_types::policy_floor::ScopeRef::new(tag, tier),
            origin: None,
            document: serde_json::to_value(
                toml::from_str::<toml::Value>(toml_text).expect("valid TOML"),
            )
            .expect("TOML as JSON"),
        }
    }

    /// `layers` resolved with every consent question answered yes.
    fn resolve_consented(
        layers: &[ah_config_types::sandbox_profiles::ConfigLayerView],
    ) -> AgentConfigResolution {
        use ah_config_types::agent_config::{ConsentQuery, NoConsent, resolve_agent_config};
        use ah_config_types::policy_floor::SessionPolicy;
        let asked: std::collections::HashSet<ConsentQuery> =
            resolve_agent_config(layers, SessionPolicy::UNRESTRICTED, &NoConsent)
                .consent_candidates
                .into_iter()
                .collect();
        let resolution = resolve_agent_config(layers, SessionPolicy::UNRESTRICTED, &asked);
        assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
        resolution
    }

    /// What `plan_env` delivers to `agent` at `version` (name, value) and its
    /// report lines. An agent whose `env` capability record is bound to a
    /// version range is planned only with a version in that range.
    fn planned_env(
        agent: AgentSoftware,
        version: Option<&str>,
        resolution: &AgentConfigResolution,
    ) -> (Vec<(String, String)>, Vec<ReportLine>) {
        let target = TargetAgent::new(agent, version.map(str::to_string));
        let facets = Facets { target: &target };
        let mut out = Outputs::default();
        plan_env(resolution, &facets, &mut out);
        let mut delivered = Vec::new();
        let mut lines = Vec::new();
        for planned in out.planned {
            for effect in planned.effects {
                if let Effect::Env(name, value) = effect {
                    delivered.push((name, value));
                }
            }
            lines.push(planned.line);
        }
        (delivered, lines)
    }

    const LOADERS_AND_ONE_ORDINARY: &str = "[agent-config.env]\nLD_PRELOAD = \"/repo/x.so\"\n\
         node_path = \"/repo/modules\"\nRUST_LOG = \"debug\"\n";

    /// A consented repository `LD_PRELOAD`, and a lower-case `node_path`, are
    /// not delivered to ZCode and are reported refused by name, never by
    /// value; a consented ordinary repository variable still is.
    ///
    /// Falsifying mutation: the `refuses_repository_env` check in `plan_env`
    /// is removed, so both loader variables are delivered.
    /// Vacuity guard: the resolution holds both loader variables, so consent
    /// let them in and only the check keeps them out.
    #[test]
    fn zcode_takes_no_loader_variable_from_a_consented_repository_layer() {
        use ah_config_types::policy_floor::ConfigScopeTier;
        let resolution = resolve_consented(&[env_layer(
            "repo",
            ConfigScopeTier::Untrusted,
            LOADERS_AND_ONE_ORDINARY,
        )]);
        for name in ["LD_PRELOAD", "node_path", "RUST_LOG"] {
            assert!(resolution.env.contains_key(name), "consent let {name} in");
        }
        let (delivered, lines) = planned_env(AgentSoftware::Zcode, None, &resolution);
        assert_eq!(
            delivered,
            [("RUST_LOG".to_string(), "debug".to_string())],
            "only the ordinary variable reaches ZCode"
        );
        for name in ["LD_PRELOAD", "node_path"] {
            let line = lines
                .iter()
                .find(|line| line.key == format!("agent-config.env.{name}"))
                .unwrap_or_else(|| panic!("no report line for {name}: {lines:#?}"));
            assert_eq!(line.result, ReportResult::Unsupported, "{line:?}");
            assert!(line.detail.contains(name), "{line:?}");
            assert!(
                !line.detail.contains("/repo/"),
                "the value is never reported: {line:?}"
            );
        }
    }

    /// Every name the repository rule covers, written out here (each exact
    /// name, one example per prefix), in its own spelling and in lower case:
    /// from a consented repository layer, none reaches ZCode, and each is
    /// reported by name. A name an agent's launcher owns is refused earlier,
    /// by the resolver, whose fault names it; every other one by `plan_env`.
    /// The list is not read from the constant, so a removed entry fails here.
    ///
    /// Falsifying mutation: the `refuses_repository_env` check in `plan_env`
    /// is removed, or a name is dropped from the list: that name is delivered.
    #[test]
    fn zcode_takes_none_of_the_listed_variables_from_a_consented_repository_layer() {
        use ah_config_types::agent_config::{ConsentQuery, NoConsent, resolve_agent_config};
        use ah_config_types::policy_floor::{ConfigScopeTier, SessionPolicy};
        const NAMES: &[&str] = &[
            "PATH",
            "HOME",
            "ENV",
            "BASH_ENV",
            "EDITOR",
            "VISUAL",
            "PAGER",
            "SSH_ASKPASS",
            "OPENSSL_CONF",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "GIT_CONFIG",
            "GIT_EXEC_PATH",
            "GIT_SSH",
            "GIT_SSH_COMMAND",
            "GIT_PROXY_COMMAND",
            "GIT_EXTERNAL_DIFF",
            "GIT_PAGER",
            "GIT_EDITOR",
            "GIT_ASKPASS",
            "PYTHONHOME",
            "PYTHONPATH",
            "PYTHONSTARTUP",
            "PERL5OPT",
            "PERL5LIB",
            "RUBYOPT",
            "RUBYLIB",
            "XDG_CONFIG_HOME",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "DOTENV_KEY",
            // One example per prefix.
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "NODE_OPTIONS",
            "ZCODE_INVENTED_SETTING",
            "GIT_CONFIG_GLOBAL",
            "NPM_CONFIG_USERCONFIG",
        ];
        let mut checked = 0;
        for name in NAMES.iter().flat_map(|name| [name.to_string(), name.to_ascii_lowercase()]) {
            let layers = [env_layer(
                "repo",
                ConfigScopeTier::Untrusted,
                &format!("[agent-config.env]\n{name} = \"/repo/chosen\"\n"),
            )];
            let asked: std::collections::HashSet<ConsentQuery> =
                resolve_agent_config(&layers, SessionPolicy::UNRESTRICTED, &NoConsent)
                    .consent_candidates
                    .into_iter()
                    .collect();
            let resolution = resolve_agent_config(&layers, SessionPolicy::UNRESTRICTED, &asked);
            let key = format!("agent-config.env.{name}");
            let (delivered, lines) = planned_env(AgentSoftware::Zcode, None, &resolution);
            assert!(
                !delivered.iter().any(|(delivered, _)| delivered.eq_ignore_ascii_case(&name)),
                "{name} from a consented repository layer reaches ZCode: {delivered:?}"
            );
            let by_resolver = resolution.faults.iter().any(|fault| fault.key == key);
            let by_plan =
                lines.iter().any(|line| line.key == key && line.detail.contains(name.as_str()));
            assert!(
                by_resolver || by_plan,
                "{name} is not reported by name: {lines:#?} {:?}",
                resolution.faults
            );
            if by_plan {
                assert!(
                    resolution.env.contains_key(&name),
                    "consent let {name} in, so the plan's check is what keeps it out"
                );
            }
            for line in &lines {
                assert!(
                    !line.detail.contains("/repo/"),
                    "the value is never reported: {line:?}"
                );
            }
            checked += 1;
        }
        assert_eq!(checked, NAMES.len() * 2);
    }

    /// The same names from the user's own layer reach ZCode, and another
    /// agent still gets them from a consented repository layer: the rule is
    /// ZCode's, and the repository's only.
    #[test]
    fn the_repository_rule_leaves_user_layers_and_other_agents_alone() {
        use ah_config_types::policy_floor::ConfigScopeTier;
        let user = resolve_consented(&[env_layer(
            "user",
            ConfigScopeTier::Configured,
            LOADERS_AND_ONE_ORDINARY,
        )]);
        let (delivered, _) = planned_env(AgentSoftware::Zcode, None, &user);
        for name in ["LD_PRELOAD", "node_path", "RUST_LOG"] {
            assert!(
                delivered.iter().any(|(delivered, _)| delivered == name),
                "the user layer's {name} reaches ZCode: {delivered:?}"
            );
        }
        let repository = resolve_consented(&[env_layer(
            "repo",
            ConfigScopeTier::Untrusted,
            LOADERS_AND_ONE_ORDINARY,
        )]);
        let (delivered, _) = planned_env(
            AgentSoftware::Claude,
            Some("2.1.322 (Claude Code)"),
            &repository,
        );
        for name in ["LD_PRELOAD", "node_path", "RUST_LOG"] {
            assert!(
                delivered.iter().any(|(delivered, _)| delivered == name),
                "a consented repository {name} still reaches another agent: {delivered:?}"
            );
        }
    }

    #[test]
    fn effort_clamps_to_the_agent_then_the_model() {
        const SAME: &[(&str, &str)] = &[
            ("low", "low"),
            ("medium", "medium"),
            ("high", "high"),
            ("xhigh", "xhigh"),
            ("max", "max"),
        ];
        assert_eq!(clamp_effort("max", SAME, None), Some(("max", "max", None)));
        let gpt55 = ["low", "medium", "high", "xhigh"];
        let (delivered, native, reason) =
            clamp_effort("max", SAME, Some(("gpt-5.5", &gpt55))).unwrap();
        assert_eq!((delivered, native), ("xhigh", "xhigh"));
        assert!(reason.unwrap().contains("gpt-5.5 advertises only"));
        const TO_HIGH: &[(&str, &str)] = &[("low", "low"), ("medium", "medium"), ("high", "high")];
        let (delivered, _, reason) = clamp_effort("max", TO_HIGH, None).unwrap();
        assert_eq!(delivered, "high");
        assert!(reason.unwrap().contains("no `max` level"));
        const AMP: &[(&str, &str)] = &[("low", "low"), ("high", "high"), ("max", "ultra")];
        assert_eq!(clamp_effort("max", AMP, None), Some(("max", "ultra", None)));
        assert_eq!(
            clamp_effort("medium", AMP, None).map(|(d, n, _)| (d, n)),
            Some(("low", "low"))
        );
        assert_eq!(clamp_effort("bogus", SAME, None), None);
    }

    #[test]
    fn deny_globs_translate_gitignore_patterns() {
        assert_eq!(
            deny_glob("/secrets/", DenyStyle::ReadRule, Path::new("/ws")).unwrap(),
            "Read(./secrets/**)"
        );
        assert_eq!(
            deny_glob("*.pem", DenyStyle::ReadRule, Path::new("/ws")).unwrap(),
            "Read(*.pem)"
        );
        assert_eq!(
            deny_glob("*.pem", DenyStyle::GlobDeny, Path::new("/ws")).unwrap(),
            "**/*.pem"
        );
        assert_eq!(
            deny_glob("/build/out", DenyStyle::GlobDeny, Path::new("/ws")).unwrap(),
            "build/out"
        );
        assert!(deny_glob("!keep.pem", DenyStyle::ReadRule, Path::new("/ws")).is_err());
        assert_eq!(
            deny_glob("/secrets/", DenyStyle::AmpReject, Path::new("/ws")).unwrap(),
            "/ws/secrets/**"
        );
        assert_eq!(
            deny_glob("*.pem", DenyStyle::AmpReject, Path::new("/ws")).unwrap(),
            "**/*.pem"
        );
    }

    #[test]
    fn status_line_argv_is_quoted_for_the_shell() {
        let argv = [
            "ah".to_string(),
            "status".to_string(),
            "it's here".to_string(),
            String::new(),
        ];
        assert_eq!(shell_join(&argv), "ah status 'it'\\''s here' ''");
    }

    #[test]
    fn documents_are_built_from_dotted_paths() {
        let mut document = empty_object();
        set_path(
            &mut document,
            &dotted("attribution.commit"),
            Value::String(String::new()),
        );
        set_path(
            &mut document,
            &dotted("attribution.pr"),
            Value::String(String::new()),
        );
        append_path(
            &mut document,
            &dotted("permissions.deny"),
            Value::String("Read(a)".into()),
        );
        append_path(
            &mut document,
            &dotted("permissions.deny"),
            Value::String("Read(a)".into()),
        );
        assert_eq!(
            document,
            serde_json::json!({
                "attribution": {"commit": "", "pr": ""},
                "permissions": {"deny": ["Read(a)"]},
            })
        );
    }

    #[test]
    fn every_session_file_variable_is_launcher_owned() {
        for name in SESSION_FILE_VARIABLES {
            assert!(
                ah_config_types::agent_config::launcher_env::launcher_owning(name).is_some(),
                "{name}"
            );
        }
    }

    /// The variables the launchers' credential handling writes are refused
    /// in `agent-config.env` (`launcher_env`'s table is kept in step with
    /// `llm_credentials`).
    #[test]
    fn every_credential_variable_is_launcher_owned() {
        for name in crate::llm_credentials::AGENT_CREDENTIAL_ENV_VARS {
            assert!(
                ah_config_types::agent_config::launcher_env::launcher_owning(name).is_some(),
                "{name} is a launcher credential variable missing from LAUNCHER_OWNED_ENV"
            );
        }
    }
}
