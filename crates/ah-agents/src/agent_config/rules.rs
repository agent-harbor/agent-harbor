// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scoped rules: `agent-config.rules.<name>` and the Extensions'
//! `[[instructions]]`, translated into each agent's native rule form
//! (`specs/Shared-Agent-Configuration/Instructions-and-Rules.md` § Native
//! forms).
//!
//! A rule's `apply` value (`always`, `paths`, `model-decision`, `manual`) is
//! delivered only where the agent's configuration facet lists it as a
//! supported feature of the `rules` key, in the form the facet records
//! ([`RuleFile`]); anything else is reported `unsupported`. A rule is never
//! delivered with a wider apply than it asks for: a `paths` rule is not
//! loaded always, and a glob the agent would match more widely than the
//! workspace-relative glob means is refused ([`native_globs`]).
//!
//! An `always` rule of an agent without scoped rules ([`RuleFile::Folded`])
//! is folded into the user-level instructions, and so is an `always` rule
//! whose own file finds no location this launch can use; the instructions
//! emitter (`super::instructions`) delivers the folded text and finishes those
//! rules' report lines, as it does for Amp's `@`-mentions ([`Mention`]).
//! This module renders each form ([`render`]) and knows its locations under
//! the three delivery rules ([`rule_sites`]); support and form come only from
//! the facet (SAC-AREQ5).

use std::path::{Path, PathBuf};

use ah_config_types::agent_config::RuleApply;
use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::{ConfigSupport, NativeForm, RuleFile};
use ah_scenario_format::agent_question::config_facet_records::RULES;

use super::delivery::{DeliveryPlanner, NativeSites, Placement};
use super::report::{LaunchReport, ReportLine, ReportResult};
use super::{
    AgentConfigInputs, ItemSource, NamedItem, TargetAgent, applies_to, read_file_reference,
};

/// Where a rule's text is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleText {
    /// Inline (`text`).
    Inline(String),
    /// A file reference (`file`), read at launch.
    File(String),
}

/// One rule, from the configuration section or an Extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleItem {
    /// The rule's name.
    pub name: String,
    /// Its text.
    pub text: RuleText,
    /// When it is in context.
    pub apply: RuleApply,
    /// Workspace-relative globs (`apply = "paths"`).
    pub paths: Vec<String>,
    /// What the model or the user selects it by.
    pub description: Option<String>,
    /// The agents it is for (`None`: every agent).
    pub agents: Option<Vec<String>>,
    /// Whether the launch fails when it cannot be delivered.
    pub required: bool,
    /// Where it came from.
    pub source: ItemSource,
}

impl NamedItem for RuleItem {
    fn item_name(&self) -> &str {
        &self.name
    }

    fn source(&self) -> &ItemSource {
        &self.source
    }
}

impl RuleItem {
    /// The report key: `agent-config.rules.<name>` for a configured rule,
    /// `extensions.<ext>.rules.<name>` for an Extension's `[[instructions]]`
    /// entry (the spelling [`super::shadow`] reports a shadowed one under).
    pub fn key(&self) -> String {
        self.source.key("rules", &self.name)
    }

    /// A report line for this rule, not yet decided.
    fn line(&self) -> ReportLine {
        ReportLine {
            key: self.key(),
            kind: "rule".to_string(),
            name: self.name.clone(),
            result: ReportResult::Unsupported,
            detail: String::new(),
            native_name: None,
            layer: self.source.describe(),
            required: self.required,
        }
    }
}

/// The spelling of an `apply` value, which is also its feature name in the
/// facet's `rules` entry.
pub fn apply_name(apply: RuleApply) -> &'static str {
    match apply {
        RuleApply::Always => "always",
        RuleApply::Paths => "paths",
        RuleApply::ModelDecision => "model-decision",
        RuleApply::Manual => "manual",
    }
}

/// The rules of a launch, configuration first, then each Extension's
/// `[[instructions]]` in resolution order (the order [`super::shadow`]
/// relies on).
pub fn collect(inputs: &AgentConfigInputs<'_>) -> Vec<RuleItem> {
    let mut items = Vec::new();
    for (name, resolved) in &inputs.resolution.rules {
        let entry = &resolved.entry;
        let text = match (&entry.text, &entry.file) {
            (Some(text), _) => RuleText::Inline(text.clone()),
            (None, Some(file)) => RuleText::File(file.clone()),
            // The validator refuses a definition with neither; keep the item
            // so the report says so rather than dropping it.
            (None, None) => RuleText::Inline(String::new()),
        };
        items.push(RuleItem {
            name: name.clone(),
            text,
            apply: entry.apply.unwrap_or(RuleApply::Always),
            paths: entry.paths.clone().unwrap_or_default(),
            description: entry.description.clone(),
            agents: entry.agents.clone(),
            required: entry.required == Some(true),
            source: ItemSource::Config(resolved.defined_by.clone()),
        });
    }
    for extension in &inputs.extensions {
        for piece in &extension.manifest.instructions {
            let text = match (&piece.text, &piece.file) {
                (Some(text), _) => RuleText::Inline(text.clone()),
                (None, Some(file)) => RuleText::File(file.clone()),
                (None, None) => RuleText::Inline(String::new()),
            };
            items.push(RuleItem {
                name: piece.name.clone(),
                text,
                apply: piece.apply.unwrap_or(RuleApply::Always),
                paths: piece.paths.clone(),
                description: piece.description.clone(),
                agents: (!piece.agents.is_empty()).then(|| piece.agents.clone()),
                required: piece.required,
                source: ItemSource::Extension {
                    name: extension.name.to_string(),
                    dir: extension.dir.to_path_buf(),
                },
            });
        }
    }
    items
}

// ---------------------------------------------------------------------------
// Locations and rendering
// ---------------------------------------------------------------------------

/// Where rule files are written in `agent`, under the three delivery rules.
/// The form itself, and whether a rule is delivered, are the facet's.
pub fn rule_sites(agent: AgentSoftware) -> NativeSites {
    match agent {
        // `~/.claude/rules/` (user rules) and the project's `.claude/rules/`.
        AgentSoftware::Claude => NativeSites {
            launch: None,
            home: Some(".claude/rules"),
            workspace: Some(".claude/rules"),
        },
        // `$COPILOT_HOME/instructions/` (the launcher keeps the default
        // `~/.copilot`) and the repository's `.github/instructions/`.
        AgentSoftware::Copilot => NativeSites {
            launch: None,
            home: Some(".copilot/instructions"),
            workspace: Some(".github/instructions"),
        },
        // The CLI reads `.mdc` rules from the project only; `~/.cursor/rules`
        // is read by self-hosted workers alone (the survey).
        AgentSoftware::CursorCli => NativeSites {
            launch: None,
            home: None,
            workspace: Some(".cursor/rules"),
        },
        // `$GROK_HOME/rules/`; the project's `.grok/rules/` loads only in a
        // folder Grok trusts, which a launch does not decide here.
        AgentSoftware::Grok => NativeSites {
            launch: None,
            home: Some(".grok/rules"),
            workspace: None,
        },
        // `~/.gemini/config/rules/` and the workspace's `.agents/rules/`.
        AgentSoftware::AntiGravity => NativeSites {
            launch: None,
            home: Some(".gemini/config/rules"),
            workspace: Some(".agents/rules"),
        },
        // The GUI applications. Their user-level location is rule 2's only
        // when the application instance runs with the launch's home
        // (`delivery::runs_with_launch_home`); `ah antigravity` and
        // `ah cursor-gui` reach the user's own application, so their rules
        // fall back to the workspace (rule 3). Antigravity 2.41.1 loads
        // `$HOME/.gemini/config/rules/<name>.md` (user global scope) and
        // `.agents/rules/<name>.md` (workspace) with the `trigger:` its
        // frontmatter names, a user-level `glob` rule's globs as written
        // (SAC-M9, macOS 26.5.1, 2026-12-16/17, through its language server's
        // `GetAllRules`); `$HOME/.agents/rules` is not read. It also loads
        // `$HOME/.gemini/GEMINI.md`, `$HOME/.gemini/AGENTS.md` and the same
        // two under `$HOME/.gemini/config/` as always-on user rules, which
        // delivery does not write (instructions are not SAC-M9's).
        // Cursor 3.35.4 lists each workspace rule `.cursor/rules/<name>.mdc`
        // in its Customize view under the open workspaces (SAC-M9,
        // 2026-12-18, `sac_m9_gui_launchers_rule3_delivery_cursor`); its
        // bundle's `cursor-agent-exec` extension loads `.cursor/rules/**/*.mdc`
        // of the workspace folder and every ancestor, with `AGENTS.md` and
        // `.cursorrules`. It has no user-level rule file: `~/.cursor/rules` is
        // read only as an ancestor of a workspace under the home, and its
        // "User Rules" are its server's. So its rules stay in the workspace
        // whatever the home.
        AgentSoftware::Antigravity => NativeSites {
            launch: None,
            home: Some(".gemini/config/rules"),
            workspace: Some(".agents/rules"),
        },
        AgentSoftware::Cursor => NativeSites {
            launch: None,
            home: None,
            workspace: Some(".cursor/rules"),
        },
        // Beside the user-level `AGENTS.md` that `@`-mentions it
        // (`super::instructions`): only the managed home has both.
        AgentSoftware::Amp => NativeSites {
            launch: None,
            home: Some(AMP_RULES_DIR),
            workspace: None,
        },
        _ => NativeSites::default(),
    }
}

/// Amp's rule files, relative to the home; the user-level `AGENTS.md` in
/// `.config/amp/` mentions each as `@agent-config-rules/<name>.md`.
pub const AMP_RULES_DIR: &str = ".config/amp/agent-config-rules";

/// A rendered rule file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeRule {
    /// The path under the form's directory.
    pub relative: PathBuf,
    /// The file's contents.
    pub contents: String,
}

#[derive(serde::Serialize, Default)]
struct Frontmatter<'a> {
    // Antigravity's trigger, first so the file starts with it.
    #[serde(skip_serializing_if = "Option::is_none")]
    trigger: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    // Claude Code's `paths:` and Amp's `globs:` lists.
    #[serde(skip_serializing_if = "Option::is_none")]
    paths: Option<&'a [String]>,
    // Cursor's and Antigravity's comma-separated `globs`, or Amp's list
    // (`globs_list`).
    #[serde(skip_serializing_if = "Option::is_none")]
    globs: Option<String>,
    #[serde(rename = "globs", skip_serializing_if = "Option::is_none")]
    globs_list: Option<&'a [String]>,
    #[serde(rename = "applyTo", skip_serializing_if = "Option::is_none")]
    apply_to: Option<String>,
    #[serde(rename = "alwaysApply", skip_serializing_if = "Option::is_none")]
    always_apply: Option<bool>,
}

fn with_frontmatter(frontmatter: &Frontmatter<'_>, body: &str) -> String {
    let yaml = serde_yaml::to_string(frontmatter).unwrap_or_default();
    let mut out = format!("---\n{yaml}---\n{body}");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn plain(body: &str) -> String {
    let mut out = body.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// The globs of a `paths` rule as `form` must spell them to match exactly the
/// workspace-relative files they name, or why they cannot be.
///
/// - Claude Code, Copilot and the Cursor CLI match a rule's globs relative to
///   the workspace root, as Agent Harbor's `paths` are; a comma-separated
///   list (Copilot's `applyTo`, Cursor's `globs`) cannot carry a glob with a
///   comma.
/// - Antigravity matches `globs` (one comma-separated string) against
///   absolute paths and file names, so a workspace-relative glob is anchored
///   at the workspace's absolute path (agy 1.5.5's built-in
///   `migrate-workflows` skill documents the matching).
/// - Amp prefixes a glob with `**/` (unless it starts with `./` or `../`), so
///   only a glob that already starts with `**/` keeps its meaning
///   (<https://ampcode.com/docs/customize/agents-md>).
pub fn native_globs(
    form: RuleFile,
    paths: &[String],
    workspace: &Path,
) -> Result<Vec<String>, String> {
    let comma_free = |paths: &[String]| -> Result<(), String> {
        match paths.iter().find(|glob| glob.contains(',')) {
            Some(glob) => Err(format!(
                "the glob `{glob}` contains a comma, which the agent's comma-separated list \
                 would split"
            )),
            None => Ok(()),
        }
    };
    match form {
        RuleFile::ClaudeRule => Ok(paths.to_vec()),
        RuleFile::CopilotInstructions | RuleFile::CursorMdc => {
            comma_free(paths)?;
            Ok(paths.to_vec())
        }
        RuleFile::AntigravityRule => {
            comma_free(paths)?;
            let root = workspace.to_str().ok_or_else(|| {
                format!("the workspace path {} is not UTF-8", workspace.display())
            })?;
            if root.contains(['*', '?', '[', ']', '{', '}', ',']) {
                return Err(format!(
                    "the workspace path {root} holds glob characters, so an absolute glob \
                     anchored at it would match other paths"
                ));
            }
            let root = root.trim_end_matches('/');
            Ok(paths.iter().map(|glob| format!("{root}/{glob}")).collect())
        }
        RuleFile::AmpInclude => match paths.iter().find(|glob| !glob.starts_with("**/")) {
            Some(glob) => Err(format!(
                "Amp matches the glob `{glob}` as `**/{glob}`, below every directory, which is \
                 wider than the workspace-relative glob it is"
            )),
            None => Ok(paths.to_vec()),
        },
        RuleFile::Folded | RuleFile::GrokRule => {
            Err("the agent's rules have no path scope".to_string())
        }
    }
}

/// Render `rule` (with its `body` read) in `form` for a launch in
/// `workspace`. `Ok(None)` for a form that is folded into the instructions
/// (an agent without scoped rules, and Amp's `always` rules); `Err` with the
/// reason when the rule cannot be spelled exactly.
pub fn render(
    form: RuleFile,
    rule: &RuleItem,
    body: &str,
    workspace: &Path,
) -> Result<Option<NativeRule>, String> {
    let globs = || native_globs(form, &rule.paths, workspace);
    let md = |name: &str| PathBuf::from(format!("{name}.md"));
    let rendered = match (form, rule.apply) {
        (RuleFile::Folded, RuleApply::Always) | (RuleFile::AmpInclude, RuleApply::Always) => {
            return Ok(None);
        }
        (RuleFile::ClaudeRule, RuleApply::Always) | (RuleFile::GrokRule, RuleApply::Always) => {
            NativeRule {
                relative: md(&rule.name),
                contents: plain(body),
            }
        }
        (RuleFile::ClaudeRule, RuleApply::Paths) => {
            let globs = globs()?;
            NativeRule {
                relative: md(&rule.name),
                contents: with_frontmatter(
                    &Frontmatter {
                        paths: Some(&globs),
                        ..Frontmatter::default()
                    },
                    body,
                ),
            }
        }
        (RuleFile::AmpInclude, RuleApply::Paths) => {
            let globs = globs()?;
            NativeRule {
                relative: md(&rule.name),
                contents: with_frontmatter(
                    &Frontmatter {
                        globs_list: Some(&globs),
                        ..Frontmatter::default()
                    },
                    body,
                ),
            }
        }
        (RuleFile::CopilotInstructions, RuleApply::Always | RuleApply::Paths) => {
            let apply_to = if rule.apply == RuleApply::Always {
                "**".to_string()
            } else {
                globs()?.join(",")
            };
            NativeRule {
                relative: PathBuf::from(format!("{}.instructions.md", rule.name)),
                contents: with_frontmatter(
                    &Frontmatter {
                        apply_to: Some(apply_to),
                        ..Frontmatter::default()
                    },
                    body,
                ),
            }
        }
        // Cursor's rule type follows the frontmatter: `alwaysApply: true` is
        // Always, `globs` Auto Attached, a `description` alone Agent
        // Requested, none of them Manual. Only the field the `apply` value
        // needs is written, so no rule gains a wider type.
        (RuleFile::CursorMdc, apply) => {
            let mut frontmatter = Frontmatter {
                always_apply: Some(apply == RuleApply::Always),
                ..Frontmatter::default()
            };
            match apply {
                RuleApply::Paths => frontmatter.globs = Some(globs()?.join(",")),
                RuleApply::ModelDecision => frontmatter.description = rule.description.as_deref(),
                RuleApply::Always | RuleApply::Manual => {}
            }
            NativeRule {
                relative: PathBuf::from(format!("{}.mdc", rule.name)),
                contents: with_frontmatter(&frontmatter, body),
            }
        }
        // agy drops a rule without `trigger:`, so every rule carries one.
        (RuleFile::AntigravityRule, apply) => {
            let mut frontmatter = Frontmatter::default();
            match apply {
                RuleApply::Always => frontmatter.trigger = Some("always_on"),
                RuleApply::Paths => {
                    frontmatter.trigger = Some("glob");
                    frontmatter.globs = Some(globs()?.join(","));
                }
                RuleApply::ModelDecision => {
                    frontmatter.trigger = Some("model_decision");
                    frontmatter.description = rule.description.as_deref();
                }
                RuleApply::Manual => frontmatter.trigger = Some("manual"),
            }
            NativeRule {
                relative: md(&rule.name),
                contents: with_frontmatter(&frontmatter, body),
            }
        }
        (form, apply) => {
            return Err(format!(
                "the {form:?} form has no spelling for `apply = \"{}\"`",
                apply_name(apply)
            ));
        }
    };
    Ok(Some(rendered))
}

// ---------------------------------------------------------------------------
// Planning
// ---------------------------------------------------------------------------

/// An `always` rule folded into the instructions; its line is finished when
/// the instructions are placed.
#[derive(Debug)]
pub struct FoldedRule {
    /// The rule's report line, its result and detail still to be set.
    pub line: ReportLine,
    /// The text to fold, headed by a comment naming the rule.
    pub text: String,
    /// Why it is folded rather than in a file of its own, when it could have
    /// had one.
    pub why: Option<String>,
}

/// A rule file that is in context only through an `@`-mention in the
/// user-level instructions file (Amp); its line is finished, and the file
/// withdrawn when the instructions file is not placed, by the instructions
/// emitter.
#[derive(Debug)]
pub struct Mention {
    /// The rule's report line, still to be finished.
    pub line: ReportLine,
    /// The planned rule file.
    pub placement: Placement,
    /// The mention, relative to the instructions file's directory.
    pub mention: String,
}

/// What the rules leave to the instructions emitter.
#[derive(Debug, Default)]
pub struct RulesOutcome {
    /// Rules folded into the instructions.
    pub folded: Vec<FoldedRule>,
    /// Rule files the instructions file must mention.
    pub mentions: Vec<Mention>,
}

/// The text a folded rule contributes to the instructions.
fn folded_text(rule: &RuleItem, body: &str) -> String {
    format!(
        "<!-- agent-config: rule `{}` from the {} -->\n{}",
        rule.name,
        rule.source.describe(),
        body.trim_end()
    )
}

/// Plan every rule (already shadowed) for `target`: rule files go to their
/// location, refused rules get their report line, and what folds into the
/// instructions, or must be mentioned there, is returned.
pub fn plan(
    rules: Vec<RuleItem>,
    target: &TargetAgent,
    delivery: &mut DeliveryPlanner<'_>,
    report: &mut LaunchReport,
) -> RulesOutcome {
    let mut outcome = RulesOutcome::default();
    let facet = target.facet(RULES);
    let sites = rule_sites(target.agent);
    let workspace = delivery.context().workspace.clone();
    for rule in rules {
        let mut line = rule.line();
        if !applies_to(rule.agents.as_deref(), target.agent) {
            line.result = ReportResult::Ignored;
            line.detail = format!(
                "for {} only",
                rule.agents.as_deref().unwrap_or_default().join(", ")
            );
            report.push(line);
            continue;
        }
        let refuse = |mut line: ReportLine, detail: String, report: &mut LaunchReport| {
            line.result = ReportResult::Unsupported;
            line.detail = detail;
            report.push(line);
        };
        // Support and form: the capability model's alone.
        match facet.support {
            ConfigSupport::Supported | ConfigSupport::Partial(_) => {}
            ConfigSupport::Unsupported(reason) => {
                refuse(line, reason.to_string(), report);
                continue;
            }
            ConfigSupport::Unverified(reason) => {
                refuse(line, format!("unverified: {reason}"), report);
                continue;
            }
        }
        let Some(NativeForm::Rule { file: form }) = facet.native_form else {
            refuse(
                line,
                "the capability model records no native rule form for this agent version".into(),
                report,
            );
            continue;
        };
        let apply = apply_name(rule.apply);
        let mut losses = Vec::new();
        if let ConfigSupport::Partial(loss) = facet.support {
            losses.push(format!("rules: {loss}"));
        }
        match facet.feature(apply) {
            ConfigSupport::Supported => {}
            ConfigSupport::Partial(loss) => losses.push(format!("apply = \"{apply}\": {loss}")),
            // Never a wider apply: a rule the agent cannot scope as asked is
            // not delivered at all.
            ConfigSupport::Unsupported(reason) => {
                refuse(line, format!("apply = \"{apply}\": {reason}"), report);
                continue;
            }
            ConfigSupport::Unverified(reason) => {
                refuse(
                    line,
                    format!("apply = \"{apply}\": unverified in this agent ({reason})"),
                    report,
                );
                continue;
            }
        }
        let body = match &rule.text {
            RuleText::Inline(text) => text.clone(),
            RuleText::File(reference) => match read_file_reference(reference, &rule.source) {
                Ok((_, text)) => text,
                Err(error) => {
                    refuse(line, format!("file: {error}"), report);
                    continue;
                }
            },
        };
        if body.trim().is_empty() {
            refuse(line, "the rule's text is empty".to_string(), report);
            continue;
        }
        let rendered = match render(form, &rule, &body, &workspace) {
            Ok(rendered) => rendered,
            Err(reason) => {
                refuse(line, format!("apply = \"{apply}\": {reason}"), report);
                continue;
            }
        };
        if !losses.is_empty() {
            line.detail = losses.join("; ");
        }
        let Some(native) = rendered else {
            // Folded by its form: the instructions emitter finishes the line.
            outcome.folded.push(FoldedRule {
                text: folded_text(&rule, &body),
                line,
                why: None,
            });
            continue;
        };
        match delivery.place(&sites, &native.relative, native.contents.into_bytes()) {
            Ok(placement) if form == RuleFile::AmpInclude => {
                let mention = format!(
                    "@{}/{}",
                    Path::new(AMP_RULES_DIR)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("agent-config-rules"),
                    native.relative.display()
                );
                line.native_name = Some(placement.path.display().to_string());
                outcome.mentions.push(Mention {
                    line,
                    placement,
                    mention,
                });
            }
            Ok(placement) => {
                line.native_name = Some(placement.path.display().to_string());
                if line.detail.is_empty() {
                    line.result = ReportResult::Delivered;
                    line.detail = delivery.placement_detail(target.agent, &sites, &placement);
                } else {
                    line.result = ReportResult::Partial;
                }
                report.push(line);
            }
            // An `always` rule loses nothing by joining the instructions.
            Err(not_placed) if rule.apply == RuleApply::Always => {
                outcome.folded.push(FoldedRule {
                    text: folded_text(&rule, &body),
                    line,
                    why: Some(not_placed.reason()),
                });
            }
            Err(not_placed) => refuse(line, not_placed.reason(), report),
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    //! The rule forms' spellings, on literal rules; nothing is mocked and
    //! nothing is written.
    use super::*;
    use ah_config_types::agent_config::LayerRef;
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};

    fn rule(apply: RuleApply, paths: &[&str], description: Option<&str>) -> RuleItem {
        RuleItem {
            name: "style".to_string(),
            text: RuleText::Inline("Use tabs.".to_string()),
            apply,
            paths: paths.iter().map(|p| p.to_string()).collect(),
            description: description.map(str::to_string),
            agents: None,
            required: false,
            source: ItemSource::Config(LayerRef {
                scope: ScopeRef::new("user", ConfigScopeTier::Configured),
                origin: None,
            }),
        }
    }

    fn rendered(form: RuleFile, item: &RuleItem) -> String {
        render(form, item, "Use tabs.", Path::new("/ws"))
            .expect("renders")
            .expect("a file")
            .contents
    }

    #[test]
    fn antigravity_rules_always_carry_a_trigger() {
        for (apply, paths, description, trigger) in [
            (RuleApply::Always, &[][..], None, "trigger: always_on"),
            (RuleApply::Paths, &["src/**"][..], None, "trigger: glob"),
            (
                RuleApply::ModelDecision,
                &[][..],
                Some("Style"),
                "trigger: model_decision",
            ),
            (RuleApply::Manual, &[][..], Some("Style"), "trigger: manual"),
        ] {
            let text = rendered(RuleFile::AntigravityRule, &rule(apply, paths, description));
            assert!(text.starts_with(&format!("---\n{trigger}\n")), "{text}");
        }
        let manual = rendered(
            RuleFile::AntigravityRule,
            &rule(RuleApply::Manual, &[], Some("x")),
        );
        assert!(
            !manual.contains("description"),
            "a manual rule is not offered to the model"
        );
        let glob = rendered(
            RuleFile::AntigravityRule,
            &rule(RuleApply::Paths, &["src/**", "*.rs"], None),
        );
        assert!(glob.contains("globs: /ws/src/**,/ws/*.rs"), "{glob}");
    }

    #[test]
    fn cursor_writes_only_the_field_the_apply_value_needs() {
        let manual = rendered(
            RuleFile::CursorMdc,
            &rule(RuleApply::Manual, &[], Some("x")),
        );
        assert_eq!(manual, "---\nalwaysApply: false\n---\nUse tabs.\n");
        let decision = rendered(
            RuleFile::CursorMdc,
            &rule(RuleApply::ModelDecision, &[], Some("Style")),
        );
        assert_eq!(
            decision,
            "---\ndescription: Style\nalwaysApply: false\n---\nUse tabs.\n"
        );
        let paths = rendered(
            RuleFile::CursorMdc,
            &rule(RuleApply::Paths, &["src/**", "lib/*.rs"], None),
        );
        assert_eq!(
            paths,
            "---\nglobs: src/**,lib/*.rs\nalwaysApply: false\n---\nUse tabs.\n"
        );
    }

    #[test]
    fn a_glob_the_agent_would_widen_is_refused() {
        let amp = rule(RuleApply::Paths, &["src/**"], None);
        let error = render(RuleFile::AmpInclude, &amp, "x", Path::new("/ws")).unwrap_err();
        assert!(error.contains("**/src/**"), "{error}");
        let anywhere = rule(RuleApply::Paths, &["**/*.rs"], None);
        assert!(render(RuleFile::AmpInclude, &anywhere, "x", Path::new("/ws")).is_ok());
        let comma = rule(RuleApply::Paths, &["src/*.{ts,tsx}"], None);
        assert!(render(RuleFile::CopilotInstructions, &comma, "x", Path::new("/ws")).is_err());
        assert!(render(RuleFile::CursorMdc, &comma, "x", Path::new("/ws")).is_err());
        assert!(render(RuleFile::ClaudeRule, &comma, "x", Path::new("/ws")).is_ok());
        let paths = rule(RuleApply::Paths, &["src/**"], None);
        assert!(
            render(RuleFile::AntigravityRule, &paths, "x", Path::new("/w[s]")).is_err(),
            "a workspace path with glob characters cannot anchor a glob"
        );
    }

    #[test]
    fn folded_forms_and_unspellable_applies() {
        assert_eq!(
            render(
                RuleFile::Folded,
                &rule(RuleApply::Always, &[], None),
                "x",
                Path::new("/ws")
            ),
            Ok(None)
        );
        assert_eq!(
            render(
                RuleFile::AmpInclude,
                &rule(RuleApply::Always, &[], None),
                "x",
                Path::new("/ws")
            ),
            Ok(None)
        );
        assert!(
            render(
                RuleFile::GrokRule,
                &rule(RuleApply::Paths, &["a"], None),
                "x",
                Path::new("/ws")
            )
            .is_err()
        );
        assert!(
            render(
                RuleFile::Folded,
                &rule(RuleApply::Manual, &[], Some("d")),
                "x",
                Path::new("/ws")
            )
            .is_err()
        );
    }
}
