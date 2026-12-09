// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Instructions: `agent-config.instructions` (`text`, `files`, `agents-md`;
//! `inherit` is applied by the resolver) and, through [`super::rules`], the
//! scoped rules, delivered to each agent
//! (`specs/Shared-Agent-Configuration/Instructions-and-Rules.md`).
//!
//! # The fallback chain
//!
//! The instructions (each layer's `text` and `files`, then the `always`
//! rules folded into them) travel through the first of these the agent's
//! configuration facet allows (`instructions` key), each reported:
//!
//! 1. the agent's **native user-level instruction file** (the record's
//!    `native_form`), at the launcher's location for it
//!    ([`instruction_site`]) under the delivery rules: `delivered`;
//! 2. Agent Harbor's **system-prompt delivery** (`lite` append, the
//!    `system-prompt` feature): `delivered`, naming the channel and why the
//!    file was not used;
//! 3. the **first user turn** (the `first-turn` feature), when the launch has
//!    one: `partial: first-turn only`.
//!
//! Otherwise each value is `unsupported` with the reasons.
//!
//! # The session preamble
//!
//! A launch of an agent with no system-prompt channel hands the emitter
//! Agent Harbor's session preamble ([`super::LaunchFacts::session_preamble`]).
//! When the facet allows step 1 and the file has a session-private location,
//! the preamble heads that file, before the user's instructions, and the
//! plan records the file ([`super::delivery::DeliveryPlan::session_preamble_file`])
//! so the launch leaves the preamble out of the first user turn, which is then
//! exactly the prompt the user gave. Otherwise nothing is planned for it: it
//! stays in front of the first user turn. It has no line in the launch report,
//! because it is not an `agent-config` value.
//!
//! # `agents-md`
//!
//! Read from the facet's `instructions.agents-md` record: no form means the
//! agent reads `AGENTS.md` itself; a [`Via::File`] form is Claude Code's
//! `@`-import in the delivered `CLAUDE.md`, made only when the workspace has
//! both files; a [`Via::Setting`] form is the agent's context file-name
//! setting, written where the session may own a settings document
//! ([`agents_md_setting_site`]: Gemini CLI's workspace
//! `.gemini/settings.json`, delivery rule 3).

use std::path::{Path, PathBuf};

use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::{ConfigSupport, NativeForm, Via};
use ah_scenario_format::agent_question::config_facet_records::{
    INSTRUCTIONS, INSTRUCTIONS_AGENTS_MD,
};

use super::delivery::{AgentHome, DeliveryPlanner, NativeSites, Placement};
use super::report::{LaunchReport, ReportLine, ReportResult};
use super::rules::{self, RulesOutcome};
use super::{
    AgentConfigInputs, ConceptEmitter, ItemSource, TargetAgent, read_file_reference, shadow,
};

/// The instructions and rules emitter.
pub struct InstructionsAndRules;

impl ConceptEmitter for InstructionsAndRules {
    fn concept(&self) -> &'static str {
        "instructions and rules"
    }

    fn plan(
        &self,
        inputs: &AgentConfigInputs<'_>,
        target: &TargetAgent,
        delivery: &mut DeliveryPlanner<'_>,
        report: &mut LaunchReport,
    ) {
        let rules = shadow(rules::collect(inputs), "rule", "rules", report);
        let folded_and_mentioned = rules::plan(rules, target, delivery, report);
        let sections = collect_sections(inputs);
        let agents_md = plan_agents_md(inputs, target, delivery, report);
        place_instructions(
            sections,
            folded_and_mentioned,
            agents_md,
            target,
            delivery,
            report,
        );
    }
}

// ---------------------------------------------------------------------------
// Locations
// ---------------------------------------------------------------------------

/// The user-level instruction file of `agent`: its location under the
/// delivery rules and its file name. `None` for an agent with no such file
/// Agent Harbor writes. Whether the file is used at all is the facet's.
pub fn instruction_site(agent: AgentSoftware) -> Option<(NativeSites, &'static str)> {
    let home = |dir| NativeSites {
        launch: None,
        home: Some(dir),
        workspace: None,
    };
    Some(match agent {
        AgentSoftware::Claude => (home(".claude"), "CLAUDE.md"),
        // `$CODEX_HOME`; the launcher keeps the default `~/.codex`.
        AgentSoftware::Codex => (home(".codex"), "AGENTS.md"),
        AgentSoftware::Gemini => (home(".gemini"), "GEMINI.md"),
        AgentSoftware::Qwen => (home(".qwen"), "QWEN.md"),
        // `$COPILOT_HOME`; the launcher keeps the default `~/.copilot`.
        AgentSoftware::Copilot => (home(".copilot"), "copilot-instructions.md"),
        AgentSoftware::Opencode => (home(".config/opencode"), "AGENTS.md"),
        AgentSoftware::Goose => (home(".config/goose"), ".goosehints"),
        // `$GROK_HOME/rules/`: Grok loads every rule there, so the
        // instructions are one rule file of their own.
        AgentSoftware::Grok => (home(".grok/rules"), "agent-config-instructions.md"),
        AgentSoftware::Amp => (home(".config/amp"), "AGENTS.md"),
        AgentSoftware::Zcode => (home(".zcode"), "AGENTS.md"),
        AgentSoftware::AntiGravity => (home(".gemini"), "AGENTS.md"),
        _ => return None,
    })
}

/// Gemini CLI's settings, relative to the workspace and the home.
const GEMINI_SETTINGS: &str = ".gemini/settings.json";
const GEMINI_SETTINGS_ENV: &str = "GEMINI_CLI_SYSTEM_SETTINGS_PATH";

/// Where `agents-md`'s context file-name setting goes in `agent`: the
/// settings document the session may own and the agent's own instruction
/// file name, which the setting keeps. `None` when there is none.
///
/// Gemini CLI: the workspace's `.gemini/settings.json`, under delivery rule 3
/// only (absent, untracked, excluded for the session). Its system settings
/// and system defaults are read only from a file and directory root owns
/// (gemini-cli 0.68.0 `packages/core/src/utils/security.ts`; measured
/// 2026-12-06: a session-owned `GEMINI_CLI_SYSTEM_DEFAULTS_PATH` file is
/// skipped with "is not owned by root"), and its user settings in the
/// managed home are the launcher's, rewritten by every launch of the agent.
/// Qwen Code has none (its launcher owns the home's `settings.json`), and its
/// facet record says so, so this is never asked for it.
pub fn agents_md_setting_site(agent: AgentSoftware) -> Option<(NativeSites, &'static str)> {
    match agent {
        AgentSoftware::Gemini => Some((
            NativeSites {
                launch: None,
                home: None,
                workspace: Some(".gemini"),
            },
            "GEMINI.md",
        )),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// The instruction text
// ---------------------------------------------------------------------------

/// One piece of the instructions and its report line.
struct Section {
    line: ReportLine,
    text: String,
}

/// Each layer's `text` and `files` (system first, CLI last, after the last
/// `inherit = false`, as the resolver hands them), each headed by a comment
/// naming its layer. A file that cannot be read is reported and left out.
fn collect_sections(inputs: &AgentConfigInputs<'_>) -> Vec<Result<Section, ReportLine>> {
    let mut sections = Vec::new();
    for part in &inputs.resolution.instructions.parts {
        let source = ItemSource::Config(part.layer.clone());
        let line = |name: &str, section: &str| ReportLine {
            key: format!("agent-config.instructions.{section}"),
            kind: "instructions".to_string(),
            name: name.to_string(),
            result: ReportResult::Unsupported,
            detail: String::new(),
            native_name: None,
            layer: source.describe(),
            required: false,
        };
        if let Some(text) = &part.text {
            sections.push(Ok(Section {
                line: line("text", "text"),
                text: format!(
                    "<!-- agent-config: instructions from the {} -->\n{}",
                    source.describe(),
                    text.trim_end()
                ),
            }));
        }
        for file in &part.files {
            let mut line = line(file, "files");
            sections.push(match read_file_reference(file, &source) {
                Ok((path, text)) => Ok(Section {
                    line,
                    text: format!(
                        "<!-- agent-config: instructions file {} from the {} -->\n{}",
                        path.display(),
                        source.describe(),
                        text.trim_end()
                    ),
                }),
                Err(error) => {
                    line.detail = format!("file: {error}");
                    Err(line)
                }
            });
        }
    }
    sections
}

// ---------------------------------------------------------------------------
// agents-md
// ---------------------------------------------------------------------------

/// What `agents-md` needs from the instructions file.
struct AgentsMdImport {
    line: ReportLine,
    /// The workspace's `AGENTS.md`, imported by absolute path: an `@`-import
    /// resolves relative to the file that holds it, which is the user-level
    /// `CLAUDE.md`, not the workspace
    /// (<https://docs.claude.com/en/docs/claude-code/memory#claude-md-imports>).
    agents_md: PathBuf,
}

/// Decide `agents-md` for `target`: report what needs no instructions file,
/// plan a setting, and return the import the instructions file must carry.
fn plan_agents_md(
    inputs: &AgentConfigInputs<'_>,
    target: &TargetAgent,
    delivery: &mut DeliveryPlanner<'_>,
    report: &mut LaunchReport,
) -> Option<AgentsMdImport> {
    let instructions = &inputs.resolution.instructions;
    let wanted = instructions.agents_md();
    // A line is reported when a layer set the value, or when the default
    // makes Agent Harbor deliver something.
    let explicit = instructions.agents_md.as_ref();
    let mut line = ReportLine {
        key: format!("agent-config.{INSTRUCTIONS_AGENTS_MD}"),
        kind: "setting".to_string(),
        name: INSTRUCTIONS_AGENTS_MD.to_string(),
        result: ReportResult::Unsupported,
        detail: String::new(),
        native_name: None,
        layer: explicit.map_or_else(|| "default".to_string(), |value| value.layer.to_string()),
        required: false,
    };
    let mut finish = |mut line: ReportLine, result, detail: String, always: bool| {
        if explicit.is_some() || always {
            line.result = result;
            line.detail = detail;
            report.push(line);
        }
    };
    let facet = target.facet(INSTRUCTIONS_AGENTS_MD);
    match facet.support {
        ConfigSupport::Supported | ConfigSupport::Partial(_) => {}
        // An agent the capability model records as unable to read AGENTS.md
        // gets a line for the default `true` too: the spec reports the
        // default when it cannot be delivered (Instructions-and-Rules.md §
        // Delivery). An unverified one stays silent unless a layer set it.
        ConfigSupport::Unsupported(reason) => {
            finish(line, ReportResult::Unsupported, reason.to_string(), wanted);
            return None;
        }
        ConfigSupport::Unverified(reason) => {
            finish(
                line,
                ReportResult::Unsupported,
                format!("unverified: {reason}"),
                false,
            );
            return None;
        }
    }
    let Some(form) = facet.native_form else {
        // The agent reads AGENTS.md itself.
        if wanted {
            finish(
                line,
                ReportResult::Delivered,
                "the agent reads the workspace's AGENTS.md itself".to_string(),
                false,
            );
        } else {
            finish(
                line,
                ReportResult::Unsupported,
                "the agent reads the workspace's AGENTS.md itself, and Agent Harbor cannot stop \
                 it"
                .to_string(),
                false,
            );
        }
        return None;
    };
    if !wanted {
        finish(
            line,
            ReportResult::Delivered,
            "nothing added: the agent does not read AGENTS.md unless told to".to_string(),
            false,
        );
        return None;
    }
    let workspace = delivery.context().workspace.clone();
    match form {
        NativeForm::Native { via: Via::File, .. } => {
            let agents_md = workspace.join("AGENTS.md");
            let has_claude_md = ["CLAUDE.md", ".claude/CLAUDE.md"]
                .iter()
                .any(|name| workspace.join(name).is_file());
            if !agents_md.is_file() {
                finish(
                    line,
                    ReportResult::Ignored,
                    format!("the workspace {} has no AGENTS.md", workspace.display()),
                    false,
                );
                None
            } else if !has_claude_md {
                finish(
                    line,
                    ReportResult::Delivered,
                    "the workspace has no CLAUDE.md, so the agent reads its AGENTS.md itself"
                        .to_string(),
                    false,
                );
                None
            } else {
                Some(AgentsMdImport { line, agents_md })
            }
        }
        NativeForm::Native {
            via: Via::Setting,
            at,
            ..
        } => {
            // The facet supports a setting the launcher has no location for:
            // a record ahead of the launcher. Reported, never guessed.
            let Some((sites, own_name)) = agents_md_setting_site(target.agent) else {
                finish(
                    line,
                    ReportResult::Unsupported,
                    format!(
                        "the agent reads AGENTS.md when its {at} setting lists it, and Agent \
                         Harbor has no settings document of the session's own for this agent"
                    ),
                    true,
                );
                return None;
            };
            match plan_gemini_context_file_name(delivery, &sites, own_name) {
                Ok(GeminiSetting::AlreadyListed(path)) => finish(
                    line,
                    ReportResult::Delivered,
                    format!("{} already lists AGENTS.md in {at}", path.display()),
                    false,
                ),
                Ok(GeminiSetting::Placed(placement)) => {
                    line.native_name = Some(placement.path.display().to_string());
                    finish(
                        line,
                        ReportResult::Partial,
                        format!(
                            "{at} lists AGENTS.md in {} ({}); Gemini CLI reads workspace \
                             settings only in a folder it trusts (a non-interactive launch \
                             trusts it, an interactive one asks)",
                            placement.path.display(),
                            placement.rule.describe()
                        ),
                        true,
                    );
                }
                Err(reason) => finish(line, ReportResult::Unsupported, reason, true),
            }
            None
        }
        _ => {
            finish(
                line,
                ReportResult::Unsupported,
                "the capability model's form for agents-md has no spelling in this launcher"
                    .to_string(),
                true,
            );
            None
        }
    }
}

enum GeminiSetting {
    /// A settings layer already lists it.
    AlreadyListed(PathBuf),
    /// The session's workspace settings list it.
    Placed(Placement),
}

/// Plan Gemini CLI's `context.fileName` with `AGENTS.md`.
///
/// Settings layers, lowest first: system defaults, user, workspace, system
/// (gemini-cli `packages/cli/src/config/settings.ts`, `mergeSettings`); a
/// higher layer's `context.fileName` replaces a lower one's, and Gemini CLI
/// adds the names to its own `GEMINI.md`. The session's workspace settings
/// list the user's names (or `GEMINI.md`) and `AGENTS.md`, so the user's own
/// context files stay read. Only the system settings outrank them: when they
/// set `context.fileName` without `AGENTS.md`, the value would not take
/// effect and is reported instead of written. A workspace settings file that
/// already exists is not Agent Harbor's to replace: it is reported, unless it
/// already lists `AGENTS.md`.
fn plan_gemini_context_file_name(
    delivery: &mut DeliveryPlanner<'_>,
    sites: &NativeSites,
    own_name: &str,
) -> Result<GeminiSetting, String> {
    let context = delivery.context();
    let home = match &context.home {
        AgentHome::Managed(home) | AgentHome::Host(home) => home.clone(),
    };
    let system_settings = std::env::var_os(GEMINI_SETTINGS_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(gemini_platform_system_settings);
    if let Some(names) = read_settings(&system_settings)?.as_ref().and_then(context_file_names) {
        return if names.iter().any(|name| name == "AGENTS.md") {
            Ok(GeminiSetting::AlreadyListed(system_settings))
        } else {
            Err(format!(
                "{} sets context.fileName to {names:?}, which outranks the workspace settings, \
                 so AGENTS.md would not be read",
                system_settings.display()
            ))
        };
    }
    let workspace_settings = context.workspace.join(GEMINI_SETTINGS);
    if let Some(settings) = read_settings(&workspace_settings)? {
        if context_file_names(&settings).is_some_and(|names| names.iter().any(|n| n == "AGENTS.md"))
        {
            return Ok(GeminiSetting::AlreadyListed(workspace_settings));
        }
    }
    let user_settings = home.join(GEMINI_SETTINGS);
    let mut names = read_settings(&user_settings)?
        .as_ref()
        .and_then(context_file_names)
        .unwrap_or_else(|| vec![own_name.to_string()]);
    if !names.iter().any(|name| name == "AGENTS.md") {
        names.push("AGENTS.md".to_string());
    }
    let mut contents =
        serde_json::to_string_pretty(&serde_json::json!({ "context": { "fileName": names } }))
            .map_err(|error| format!("could not write the settings: {error}"))?;
    contents.push('\n');
    delivery
        .place(sites, Path::new("settings.json"), contents.into_bytes())
        .map(GeminiSetting::Placed)
        .map_err(|not_placed| not_placed.reason())
}

/// Gemini CLI's system settings path when `GEMINI_CLI_SYSTEM_SETTINGS_PATH`
/// is unset (`getSystemSettingsPath`).
fn gemini_platform_system_settings() -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/GeminiCli/settings.json")
    } else if cfg!(windows) {
        PathBuf::from(r"C:\ProgramData\gemini-cli\settings.json")
    } else {
        PathBuf::from("/etc/gemini-cli/settings.json")
    }
}

/// A settings file as JSON, `None` when it does not exist. Gemini CLI allows
/// comments in its settings (it strips them before parsing), so this does
/// too.
fn read_settings(path: &Path) -> Result<Option<serde_json::Value>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&strip_json_comments(&text))
        .map(Some)
        .map_err(|error| format!("could not read {} as JSON: {error}", path.display()))
}

/// `context.fileName` of a settings document: a string or an array of
/// strings.
fn context_file_names(settings: &serde_json::Value) -> Option<Vec<String>> {
    match settings.get("context")?.get("fileName")? {
        serde_json::Value::String(name) => Some(vec![name.clone()]),
        serde_json::Value::Array(names) => {
            Some(names.iter().filter_map(|name| name.as_str().map(str::to_string)).collect())
        }
        _ => None,
    }
}

/// Remove `//` and `/* */` comments outside JSON strings.
fn strip_json_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut previous = '\0';
                for next in chars.by_ref() {
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Placing the instructions
// ---------------------------------------------------------------------------

/// The comment that heads Agent Harbor's session preamble in an instruction
/// file ([`super::LaunchFacts::session_preamble`]).
pub const SESSION_PREAMBLE_HEADER: &str =
    "<!-- Agent Harbor: this session's instructions (the session preamble) -->";

/// Where the instructions went.
enum Carried {
    /// The native file.
    File(Placement),
    /// The system prompt (`lite`); why the file was not used.
    SystemPrompt(String),
    /// The first user turn; why neither earlier step was used.
    FirstTurn(String),
    /// Nowhere: why.
    Not(String),
}

/// Assemble the instructions, deliver them through the first step of the
/// fallback chain the facet allows, and finish every line that depends on
/// where they went.
fn place_instructions(
    sections: Vec<Result<Section, ReportLine>>,
    rules: RulesOutcome,
    import: Option<AgentsMdImport>,
    target: &TargetAgent,
    delivery: &mut DeliveryPlanner<'_>,
    report: &mut LaunchReport,
) {
    let mut kept = Vec::new();
    for section in sections {
        match section {
            Ok(section) => kept.push(section),
            Err(line) => report.push(line),
        }
    }
    let mut texts: Vec<&str> = kept.iter().map(|section| section.text.as_str()).collect();
    texts.extend(rules.folded.iter().map(|rule| rule.text.as_str()));
    // The text every channel can carry, and what only the file can.
    let text = texts.join("\n\n");
    let mut file_only: Vec<String> = rules
        .mentions
        .iter()
        .map(|mention| {
            format!(
                "<!-- agent-config: rule `{}` -->\n{}",
                mention.line.name, mention.mention
            )
        })
        .collect();
    if let Some(import) = &import {
        file_only.push(format!(
            "<!-- agent-config: the workspace's AGENTS.md (agents-md) -->\n@{}",
            import.agents_md.display()
        ));
    }
    // Agent Harbor's own session preamble, for an agent with no
    // system-prompt channel: it heads the file, as the system text heads an
    // appended system prompt, and the user's instructions follow it. Only the
    // file carries it here; without the file it stays in the first user turn,
    // where the launch already put it.
    let preamble = delivery
        .launch()
        .session_preamble
        .as_deref()
        .map(str::trim)
        .filter(|preamble| !preamble.is_empty())
        .map(|preamble| format!("{SESSION_PREAMBLE_HEADER}\n{preamble}"));
    if text.is_empty() && file_only.is_empty() && preamble.is_none() {
        return;
    }
    let mut file_text = preamble.clone().unwrap_or_default();
    for part in std::iter::once(&text).chain(&file_only) {
        if part.is_empty() {
            continue;
        }
        if !file_text.is_empty() {
            file_text.push_str("\n\n");
        }
        file_text.push_str(part);
    }
    file_text.push('\n');

    let facet = target.facet(INSTRUCTIONS);
    let mut loss = None;
    let mut why = match facet.support {
        ConfigSupport::Supported => None,
        ConfigSupport::Partial(what) => {
            loss = Some(what);
            None
        }
        ConfigSupport::Unsupported(reason) => Some(reason.to_string()),
        ConfigSupport::Unverified(reason) => Some(format!("unverified: {reason}")),
    };
    let mut carried = None;
    if why.is_none() {
        match (facet.native_form, instruction_site(target.agent)) {
            (Some(NativeForm::Native { via: Via::File, .. }), Some((sites, name))) => {
                match delivery.place(&sites, Path::new(name), file_text.into_bytes()) {
                    Ok(placement) => {
                        if preamble.is_some() {
                            delivery.set_session_preamble_file(placement.path.clone());
                        }
                        carried = Some(Carried::File(placement));
                    }
                    Err(not_placed) => why = Some(not_placed.reason()),
                }
            }
            (Some(_), _) => {
                why = Some(
                    "the capability model's instruction form has no location in this launcher"
                        .to_string(),
                );
            }
            (None, _) => {
                why = Some(loss.map_or_else(
                    || "the agent has no user-level instruction file".to_string(),
                    str::to_string,
                ));
                // The loss is the reason for the fallback, not a second loss.
                loss = None;
            }
        }
    }
    let carried = match carried {
        Some(carried) => carried,
        None => {
            let why = why.unwrap_or_default();
            if text.is_empty() {
                Carried::Not(why)
            } else if facet.feature("system-prompt").delivers() {
                delivery.append_system_prompt(text);
                Carried::SystemPrompt(why)
            } else if facet.feature("first-turn").delivers() {
                if delivery.prepend_first_turn(text) {
                    Carried::FirstTurn(why)
                } else {
                    Carried::Not(format!(
                        "{why}; the agent has no system-prompt channel and this launch has no \
                         initial prompt to carry them in the first user turn"
                    ))
                }
            } else {
                Carried::Not(why)
            }
        }
    };

    // Every line that rides the instruction text.
    let finish = |line: &mut ReportLine, folded_why: Option<&str>| {
        let prefix = match folded_why {
            Some(why) => format!("folded into the instructions ({why}); "),
            None if line.kind == "rule" => "folded into the instructions; ".to_string(),
            None => String::new(),
        };
        let earlier_loss = std::mem::take(&mut line.detail);
        let mut losses: Vec<String> = [Some(earlier_loss), loss.map(str::to_string)]
            .into_iter()
            .flatten()
            .filter(|loss| !loss.is_empty())
            .collect();
        match &carried {
            Carried::File(placement) => {
                line.native_name = Some(placement.path.display().to_string());
                if losses.is_empty() {
                    line.result = ReportResult::Delivered;
                    line.detail = format!("{prefix}{}", placement.rule.describe());
                } else {
                    line.result = ReportResult::Partial;
                    line.detail = format!("{prefix}{}", losses.join("; "));
                }
            }
            Carried::SystemPrompt(why) => {
                line.native_name = Some("system prompt".to_string());
                if losses.is_empty() {
                    line.result = ReportResult::Delivered;
                } else {
                    line.result = ReportResult::Partial;
                }
                losses.insert(0, format!("system prompt (`lite` append): {why}"));
                line.detail = format!("{prefix}{}", losses.join("; "));
            }
            Carried::FirstTurn(why) => {
                line.native_name = Some("first user turn".to_string());
                line.result = ReportResult::Partial;
                losses.insert(0, format!("partial: first-turn only ({why})"));
                line.detail = format!("{prefix}{}", losses.join("; "));
            }
            Carried::Not(why) => {
                line.result = ReportResult::Unsupported;
                line.detail = format!("{prefix}{why}");
            }
        }
    };
    for mut section in kept {
        finish(&mut section.line, None);
        report.push(section.line);
    }
    for mut rule in rules.folded {
        finish(&mut rule.line, rule.why.as_deref());
        report.push(rule.line);
    }
    // What only the native file can carry.
    let file_path = match &carried {
        Carried::File(placement) => Some(placement.path.clone()),
        _ => None,
    };
    let not_in_file = |what: &str| match &carried {
        Carried::File(_) => String::new(),
        Carried::SystemPrompt(why) | Carried::FirstTurn(why) | Carried::Not(why) => {
            format!("{what}, and the instructions file was not delivered: {why}")
        }
    };
    for mut mention in rules.mentions {
        match &file_path {
            Some(path) => {
                mention.line.result = if mention.line.detail.is_empty() {
                    ReportResult::Delivered
                } else {
                    ReportResult::Partial
                };
                let prefix = format!(
                    "{}, mentioned from {}",
                    mention.placement.rule.describe(),
                    path.display()
                );
                mention.line.detail = if mention.line.detail.is_empty() {
                    prefix
                } else {
                    format!("{prefix}; {}", mention.line.detail)
                };
            }
            None => {
                delivery.withdraw(&mention.placement);
                mention.line.native_name = None;
                mention.line.result = ReportResult::Unsupported;
                mention.line.detail = not_in_file(
                    "the agent loads a path-scoped rule only through an @-mention in its \
                     AGENTS.md",
                );
            }
        }
        report.push(mention.line);
    }
    if let Some(mut import) = import {
        match &file_path {
            Some(path) => {
                import.line.result = ReportResult::Delivered;
                import.line.native_name = Some(path.display().to_string());
                import.line.detail = format!(
                    "@{} imported from {}",
                    import.agents_md.display(),
                    path.display()
                );
            }
            None => {
                import.line.result = ReportResult::Unsupported;
                import.line.detail = not_in_file(
                    "the workspace has CLAUDE.md, so Claude Code reads its AGENTS.md only \
                     through an @-import in a CLAUDE.md file",
                );
            }
        }
        report.push(import.line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_comments_are_stripped_outside_strings() {
        let text = "{\n  // a comment\n  \"a\": \"http://x\", /* b */ \"c\": 1\n}";
        let value: serde_json::Value = serde_json::from_str(&strip_json_comments(text)).unwrap();
        assert_eq!(value["a"], "http://x");
        assert_eq!(value["c"], 1);
    }

    #[test]
    fn context_file_names_reads_a_string_or_a_list() {
        let one = serde_json::json!({"context": {"fileName": "CONTEXT.md"}});
        assert_eq!(
            context_file_names(&one),
            Some(vec!["CONTEXT.md".to_string()])
        );
        let many = serde_json::json!({"context": {"fileName": ["A.md", "AGENTS.md"]}});
        assert_eq!(context_file_names(&many).unwrap().len(), 2);
        assert_eq!(context_file_names(&serde_json::json!({})), None);
    }
}
