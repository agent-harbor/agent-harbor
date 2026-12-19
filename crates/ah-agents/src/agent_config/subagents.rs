// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Custom subagents, translated into each agent's native definition
//! (`specs/Shared-Agent-Configuration/Subagents.md`).
//!
//! - **Support and form** are read from the Agent Capability Model's
//!   configuration facet (key [`SUBAGENTS`]): whether the agent hosts
//!   subagents, the definition they become ([`SubagentFile`]), how that
//!   definition restricts tools ([`ToolRestriction`]) and which optional
//!   fields (`tools`, `model`, `effort`, `max-turns`, `skills`,
//!   `mcp-servers`) take effect. A field the facet does not record as
//!   working is dropped and reported as a `partial` loss.
//! - **Tools** go through the neutral tool vocabulary ([`super::tools`]) under
//!   the **never wider** rule: the delivered tool set may be narrower than the
//!   request (each lost tool reported, `partial`) but never wider; a request
//!   the agent cannot restrict to is `unsupported`.
//! - **Model**: `inherit` (or absent) names no model; a tier (`fast`,
//!   `balanced`, `strongest`) resolves through
//!   `agent-config.model-tiers.<tier>.<agent>`, else through ah-lib's world
//!   data limited to the models the agent version can select, and a tier
//!   with no model for the agent version is a `partial` loss (the subagent
//!   runs on the session's model); anything else is an exact model passed
//!   through. The resolver is the one commands use ([`super::model_tiers`]).
//! - **Delivery**: Claude Code's subagents are one `--agents '<json>'` launch
//!   argument (rule 1); every other form is a file under
//!   [`subagent_sites`]. The subagents that used a tier are recorded for its
//!   report line ([`super::model_tiers::report_model_tiers`]).

use std::collections::BTreeMap;
use std::path::PathBuf;

use ah_config_types::agent_config::Effort;
use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::{
    ConfigSupport, NativeForm, SUBAGENTS, SubagentFile, ToolRestriction,
};

use super::commands::TemplateSource;
use super::delivery::{DeliveryPlanner, NativeSites};
use super::model_tiers::{ModelChoice, ModelTiers, TierUse, unresolved_tier_loss};
use super::report::{LaunchReport, ReportLine, ReportResult};
use super::tools::{NativeTools, ToolRequest, Wider, restrict};
use super::{
    AgentConfigInputs, ConceptEmitter, ItemSource, NamedItem, TargetAgent, applies_to,
    read_file_reference, shadow,
};

// ---------------------------------------------------------------------------
// The neutral subagent
// ---------------------------------------------------------------------------

/// One subagent, from the configuration section or an Extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentItem {
    /// The name.
    pub name: String,
    /// When the main agent should delegate to it.
    pub description: String,
    /// The system prompt.
    pub prompt: TemplateSource,
    /// The neutral tools it may use (`None`: the main agent's tools).
    pub tools: Option<Vec<String>>,
    /// Neutral tools removed from `tools`.
    pub disallowed_tools: Vec<String>,
    /// Whether `edit`, `write` and `shell` are removed.
    pub read_only: bool,
    /// `inherit`, a tier or an exact model.
    pub model: Option<String>,
    /// Reasoning effort.
    pub effort: Option<Effort>,
    /// A turn limit.
    pub max_turns: Option<u32>,
    /// Skills preloaded for it.
    pub skills: Vec<String>,
    /// MCP servers it may use.
    pub mcp_servers: Vec<String>,
    /// The agents it is for (`None`: every agent).
    pub agents: Option<Vec<String>>,
    /// Whether the launch fails when it cannot be delivered.
    pub required: bool,
    /// Where it came from.
    pub source: ItemSource,
}

impl NamedItem for SubagentItem {
    fn item_name(&self) -> &str {
        &self.name
    }

    fn source(&self) -> &ItemSource {
        &self.source
    }
}

fn prompt_source(prompt: Option<&String>, prompt_file: Option<&String>) -> TemplateSource {
    match (prompt, prompt_file) {
        (Some(prompt), _) => TemplateSource::Inline(prompt.clone()),
        (None, Some(file)) => TemplateSource::File(file.clone()),
        // The validator refuses a definition with neither; keep the item so
        // the report says so.
        (None, None) => TemplateSource::Inline(String::new()),
    }
}

/// The subagents of a launch, configuration first, then each Extension's in
/// resolution order (the order [`super::shadow`] relies on).
pub fn collect(inputs: &AgentConfigInputs<'_>) -> Vec<SubagentItem> {
    let mut items = Vec::new();
    for (name, resolved) in &inputs.resolution.subagents {
        let entry = &resolved.entry;
        items.push(SubagentItem {
            name: name.clone(),
            description: entry.description.clone().unwrap_or_default(),
            prompt: prompt_source(entry.prompt.as_ref(), entry.prompt_file.as_ref()),
            tools: entry.tools.clone(),
            disallowed_tools: entry.disallowed_tools.clone().unwrap_or_default(),
            read_only: entry.read_only == Some(true),
            model: entry.model.clone(),
            effort: entry.effort,
            max_turns: entry.max_turns,
            skills: entry.skills.clone().unwrap_or_default(),
            mcp_servers: entry.mcp_servers.clone().unwrap_or_default(),
            agents: entry.agents.clone(),
            required: entry.required == Some(true),
            source: ItemSource::Config(resolved.defined_by.clone()),
        });
    }
    for extension in &inputs.extensions {
        for piece in &extension.manifest.subagents {
            items.push(SubagentItem {
                name: piece.name.clone(),
                description: piece.description.clone(),
                prompt: prompt_source(piece.prompt.as_ref(), piece.prompt_file.as_ref()),
                // An Extension's empty list is "the main agent's tools".
                tools: (!piece.tools.is_empty()).then(|| piece.tools.clone()),
                disallowed_tools: piece.disallowed_tools.clone(),
                read_only: piece.read_only,
                model: piece.model.clone(),
                effort: piece.effort,
                max_turns: piece.max_turns,
                skills: Vec::new(),
                mcp_servers: Vec::new(),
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

/// Where subagent definition files are written in `agent`, under the three
/// delivery rules (Subagents.md § Native forms: the session's own home, or
/// Cursor's project directory). Claude Code's subagents are a launch
/// argument instead, and an agent with no location gets nothing written.
pub fn subagent_sites(agent: AgentSoftware) -> NativeSites {
    let home = |dir| NativeSites {
        launch: None,
        home: Some(dir),
        workspace: None,
    };
    match agent {
        AgentSoftware::Codex => home(".codex/agents"),
        AgentSoftware::Gemini => home(".gemini/agents"),
        AgentSoftware::Qwen => home(".qwen/agents"),
        AgentSoftware::Copilot => home(".copilot/agents"),
        // The Cursor CLI reads only `<workspace>/.cursor/agents`.
        AgentSoftware::CursorCli | AgentSoftware::Cursor => NativeSites {
            launch: None,
            home: None,
            workspace: Some(".cursor/agents"),
        },
        AgentSoftware::Opencode => home(".config/opencode/agents"),
        AgentSoftware::AntiGravity => home(".gemini/config/agents"),
        // The Antigravity GUI runs with the user's own home whatever home the
        // launch names, so no home location is the session's, and no
        // workspace location for subagents was measured (SAC-M9): none.
        AgentSoftware::Antigravity => NativeSites::default(),
        _ => NativeSites::default(),
    }
}

/// The fields of a decided subagent that a native form may carry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentFields {
    /// The resolved model, when one is carried.
    pub model: Option<String>,
    /// The effort level as the agent spells it, when carried.
    pub effort: Option<String>,
    /// The turn limit, when carried.
    pub max_turns: Option<u32>,
    /// Preloaded skills, when carried.
    pub skills: Vec<String>,
    /// MCP server names, when carried.
    pub mcp_servers: Vec<String>,
    /// The tool restriction.
    pub tools: NativeTools,
}

/// A rendered native subagent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeSubagent {
    /// One entry of an `--agents '<json>'` launch argument.
    AgentsJson(serde_json::Value),
    /// A definition file.
    File {
        /// The path under the agent's subagent directory.
        relative: PathBuf,
        /// Its contents.
        contents: String,
    },
}

fn frontmatter_file(frontmatter: &serde_yaml::Mapping, body: &str) -> String {
    let yaml = serde_yaml::to_string(frontmatter).unwrap_or_default();
    let mut out = format!("---\n{yaml}---\n{body}");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn yaml_str(value: &str) -> serde_yaml::Value {
    serde_yaml::Value::String(value.to_string())
}

fn yaml_list(values: &[String]) -> serde_yaml::Value {
    serde_yaml::Value::Sequence(values.iter().map(|value| yaml_str(value)).collect())
}

/// Render one subagent in `form`. `prompt` is the system prompt text.
pub fn render(
    form: SubagentFile,
    name: &str,
    description: &str,
    prompt: &str,
    fields: &SubagentFields,
) -> NativeSubagent {
    let tools = &fields.tools;
    let markdown = |extension: &str, frontmatter: serde_yaml::Mapping| NativeSubagent::File {
        relative: PathBuf::from(format!("{name}.{extension}")),
        contents: frontmatter_file(&frontmatter, prompt),
    };
    let mut head = serde_yaml::Mapping::new();
    let mut put = |key: &str, value: serde_yaml::Value| {
        head.insert(yaml_str(key), value);
    };
    match form {
        SubagentFile::ClaudeAgentsJson | SubagentFile::AgentsJsonFlag => {
            let mut entry = serde_json::Map::new();
            entry.insert("description".into(), description.into());
            entry.insert("prompt".into(), prompt.into());
            if let Some(allow) = &tools.allow {
                entry.insert("tools".into(), allow.clone().into());
            }
            if !tools.deny.is_empty() {
                entry.insert("disallowedTools".into(), tools.deny.clone().into());
            }
            if let Some(model) = &fields.model {
                entry.insert("model".into(), model.clone().into());
            }
            if let Some(effort) = &fields.effort {
                entry.insert("effort".into(), effort.clone().into());
            }
            if let Some(turns) = fields.max_turns {
                entry.insert("maxTurns".into(), turns.into());
            }
            if !fields.skills.is_empty() {
                entry.insert("skills".into(), fields.skills.clone().into());
            }
            // No `mcpServers`: naming a configured server there changes
            // nothing on Claude Code 2.1.322 (the facet records it
            // unsupported), so the form has no spelling for server names.
            NativeSubagent::AgentsJson(serde_json::Value::Object(entry))
        }
        SubagentFile::CodexAgentToml => {
            #[derive(serde::Serialize)]
            struct CodexAgent<'a> {
                name: &'a str,
                description: &'a str,
                developer_instructions: &'a str,
                #[serde(skip_serializing_if = "Option::is_none")]
                model: Option<&'a str>,
                #[serde(skip_serializing_if = "Option::is_none")]
                model_reasoning_effort: Option<&'a str>,
            }
            let contents = toml::to_string(&CodexAgent {
                name,
                description,
                developer_instructions: prompt,
                model: fields.model.as_deref(),
                model_reasoning_effort: fields.effort.as_deref(),
            })
            .unwrap_or_default();
            NativeSubagent::File {
                relative: PathBuf::from(format!("{name}.toml")),
                contents,
            }
        }
        SubagentFile::GeminiAgentMarkdown
        | SubagentFile::QwenAgentMarkdown
        | SubagentFile::CopilotAgentMarkdown
        | SubagentFile::AntigravityAgentMarkdown => {
            put("name", yaml_str(name));
            put("description", yaml_str(description));
            if let Some(allow) = &tools.allow {
                put("tools", yaml_list(allow));
            }
            if form == SubagentFile::QwenAgentMarkdown && !tools.deny.is_empty() {
                put("disallowedTools", yaml_list(&tools.deny));
            }
            if let Some(model) = &fields.model {
                put("model", yaml_str(model));
            }
            if let (SubagentFile::CopilotAgentMarkdown, Some(effort)) = (form, &fields.effort) {
                put("reasoningEffort", yaml_str(effort));
            }
            if let (SubagentFile::GeminiAgentMarkdown, Some(turns)) = (form, fields.max_turns) {
                put("max_turns", serde_yaml::Value::Number(turns.into()));
            }
            if form == SubagentFile::AntigravityAgentMarkdown && !fields.skills.is_empty() {
                put("skills", yaml_list(&fields.skills));
            }
            // Server names, in the forms documented to take them. Gemini
            // CLI's `mcp_servers` takes inline definitions and its schema
            // refuses `mcpServers` (0.68.0), so it gets none.
            if !fields.mcp_servers.is_empty() {
                match form {
                    SubagentFile::CopilotAgentMarkdown => {
                        put("mcp-servers", yaml_list(&fields.mcp_servers));
                    }
                    SubagentFile::AntigravityAgentMarkdown => {
                        put("mcpServers", yaml_list(&fields.mcp_servers));
                    }
                    _ => {}
                }
            }
            let extension = if form == SubagentFile::CopilotAgentMarkdown {
                "agent.md"
            } else {
                "md"
            };
            markdown(extension, head)
        }
        SubagentFile::CursorAgentMarkdown => {
            put("name", yaml_str(name));
            put("description", yaml_str(description));
            if let Some(model) = &fields.model {
                put("model", yaml_str(model));
            }
            if tools.read_only {
                put("readonly", serde_yaml::Value::Bool(true));
            }
            markdown("md", head)
        }
        SubagentFile::OpenCodeAgentMarkdown => {
            put("description", yaml_str(description));
            put("mode", yaml_str("subagent"));
            if let Some(model) = &fields.model {
                put("model", yaml_str(model));
            }
            // OpenCode's turn limit (a soft one; the facet records the loss).
            if let Some(turns) = fields.max_turns {
                put("steps", serde_yaml::Value::Number(turns.into()));
            }
            if let Some(allow) = &tools.allow {
                // Deny everything, then allow the requested permission keys
                // (measured on 1.19.5: the subagent is sent only those tools).
                let mut permission = serde_yaml::Mapping::new();
                permission.insert(yaml_str("*"), yaml_str("deny"));
                for key in allow {
                    permission.insert(yaml_str(key), yaml_str("allow"));
                }
                put("permission", serde_yaml::Value::Mapping(permission));
            }
            markdown("md", head)
        }
    }
}

/// The effort level as `form` spells it, and the loss when it is clamped.
fn effort_spelling(form: SubagentFile, effort: Effort) -> (String, Option<String>) {
    let spelled = serde_json::to_value(effort)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default();
    // Codex's `model_reasoning_effort` stops at `xhigh`.
    if form == SubagentFile::CodexAgentToml && effort == Effort::Max {
        return (
            "xhigh".to_string(),
            Some("effort: `max` is delivered as `xhigh`, Codex's highest level".to_string()),
        );
    }
    (spelled, None)
}

// ---------------------------------------------------------------------------
// The emitter
// ---------------------------------------------------------------------------

/// The subagents emitter.
pub struct Subagents;

/// What became of one subagent, before it is placed.
pub enum Outcome {
    /// Rendered, with these losses.
    Render {
        /// The native subagent.
        native: NativeSubagent,
        /// What the request lost.
        losses: Vec<String>,
        /// The model tier the definition used, if any (boxed to keep the
        /// variant small).
        tier: Option<Box<TierUse>>,
    },
    /// Not delivered.
    Refuse {
        /// The report result.
        result: ReportResult,
        /// The reason.
        detail: String,
    },
}

/// Whether a definition carries a field whose feature has `support`, and the
/// loss to report: a supported field is carried; a `partial` one is carried
/// with the facet's loss (OpenCode's soft `steps` limit); an unsupported or
/// unverified one is dropped, with a `partial` loss naming the reason.
fn field_decision(support: ConfigSupport, feature: &str) -> (bool, Option<String>) {
    match support {
        ConfigSupport::Supported => (true, None),
        ConfigSupport::Partial(loss) => (true, Some(format!("{feature}: {loss}"))),
        ConfigSupport::Unsupported(reason) => (false, Some(format!("{feature}: {reason}"))),
        ConfigSupport::Unverified(reason) => (
            false,
            Some(format!("{feature}: unverified in this agent ({reason})")),
        ),
    }
}

/// Decide one subagent for `target`: support and form from the facet, the
/// prompt, the never-wider tool restriction, the model tier and the optional
/// fields.
pub fn decide(subagent: &SubagentItem, target: &TargetAgent, tiers: &ModelTiers<'_>) -> Outcome {
    let refuse = |result, detail: String| Outcome::Refuse { result, detail };
    let facet = target.facet(SUBAGENTS);
    let mut losses = Vec::new();
    match facet.support {
        ConfigSupport::Supported => {}
        ConfigSupport::Partial(loss) => losses.push(format!("subagents: {loss}")),
        ConfigSupport::Unsupported(reason) => {
            return refuse(ReportResult::Unsupported, reason.to_string());
        }
        ConfigSupport::Unverified(reason) => {
            return refuse(ReportResult::Unsupported, format!("unverified: {reason}"));
        }
    }
    let Some(NativeForm::Subagent { file, tools }) = facet.native_form else {
        return refuse(
            ReportResult::Unsupported,
            "the capability model records no native subagent form for this agent version".into(),
        );
    };
    let prompt = match &subagent.prompt {
        TemplateSource::Inline(text) => text.clone(),
        TemplateSource::File(reference) => match read_file_reference(reference, &subagent.source) {
            Ok((_, text)) => text,
            Err(error) => {
                return refuse(ReportResult::Unsupported, format!("prompt-file: {error}"));
            }
        },
    };

    // Tools: never wider. A restriction the facet does not record as taking
    // effect is no restriction at all.
    let request = match ToolRequest::new(
        subagent.tools.as_deref(),
        &subagent.disallowed_tools,
        subagent.read_only,
    ) {
        Ok(request) => request,
        Err(problem) => return refuse(ReportResult::Unsupported, format!("tools: {problem}")),
    };
    let tools_support = facet.feature("tools");
    let restriction = if tools_support.delivers() {
        tools
    } else {
        ToolRestriction::None
    };
    let native_tools = match restrict(target.agent, restriction, &request) {
        Ok(native_tools) => native_tools,
        Err(Wider(reason)) => {
            let why = match tools_support {
                ConfigSupport::Unsupported(record) | ConfigSupport::Unverified(record)
                    if restriction != tools =>
                {
                    format!("tools: {reason}; {record}")
                }
                _ => format!("tools: {reason}"),
            };
            return refuse(ReportResult::Unsupported, why);
        }
    };
    for lost in &native_tools.losses {
        losses.push(format!("tools: {lost} is not given"));
    }

    let mut fields = SubagentFields {
        tools: native_tools,
        ..SubagentFields::default()
    };
    let mut tier = None;
    match tiers.resolve(subagent.model.as_deref()) {
        ModelChoice::Inherit => {}
        ModelChoice::UnresolvedTier { tier, reason } => {
            losses.push(unresolved_tier_loss(
                tier,
                target.agent,
                &reason,
                "the subagent",
            ));
        }
        ModelChoice::Model {
            model,
            tier: resolved_from,
        } => {
            let (carry, loss) = field_decision(facet.feature("model"), "model");
            losses.extend(loss);
            if carry {
                fields.model = Some(model);
                tier = resolved_from.map(Box::new);
            }
        }
    }
    if let Some(effort) = subagent.effort {
        let (carry, loss) = field_decision(facet.feature("effort"), "effort");
        losses.extend(loss);
        if carry {
            let (spelled, clamped) = effort_spelling(file, effort);
            fields.effort = Some(spelled);
            losses.extend(clamped);
        }
    }
    if let Some(turns) = subagent.max_turns {
        let (carry, loss) = field_decision(facet.feature("max-turns"), "max-turns");
        losses.extend(loss);
        if carry {
            fields.max_turns = Some(turns);
        }
    }
    if !subagent.skills.is_empty() {
        let (carry, loss) = field_decision(facet.feature("skills"), "skills");
        losses.extend(loss);
        if carry {
            fields.skills = subagent.skills.clone();
        }
    }
    if !subagent.mcp_servers.is_empty() {
        let (carry, loss) = field_decision(facet.feature("mcp-servers"), "mcp-servers");
        losses.extend(loss);
        if carry {
            fields.mcp_servers = subagent.mcp_servers.clone();
        }
    }
    Outcome::Render {
        native: render(
            file,
            &subagent.name,
            &subagent.description,
            &prompt,
            &fields,
        ),
        losses,
        tier,
    }
}

impl ConceptEmitter for Subagents {
    fn concept(&self) -> &'static str {
        "subagents"
    }

    fn plan(
        &self,
        inputs: &AgentConfigInputs<'_>,
        target: &TargetAgent,
        delivery: &mut DeliveryPlanner<'_>,
        report: &mut LaunchReport,
    ) {
        let subagents = shadow(collect(inputs), "subagent", "subagents", report);
        let sites = subagent_sites(target.agent);
        let tiers = ModelTiers::new(inputs.resolution, target, delivery.launch());
        let mut lines: Vec<ReportLine> = Vec::new();
        // Entries of the one `--agents` argument, and the lines waiting for it.
        let mut agents_json: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        let mut json_lines: Vec<(usize, Vec<String>)> = Vec::new();
        for subagent in subagents {
            let mut line = ReportLine {
                key: subagent.source.key("subagents", &subagent.name),
                kind: "subagent".to_string(),
                name: subagent.name.clone(),
                result: ReportResult::Unsupported,
                detail: String::new(),
                native_name: None,
                layer: subagent.source.describe(),
                required: subagent.required,
            };
            if !applies_to(subagent.agents.as_deref(), target.agent) {
                line.result = ReportResult::Ignored;
                line.detail = format!(
                    "for {} only",
                    subagent.agents.as_deref().unwrap_or_default().join(", ")
                );
                lines.push(line);
                continue;
            }
            match decide(&subagent, target, &tiers) {
                Outcome::Refuse { result, detail } => {
                    line.result = result;
                    line.detail = detail;
                }
                Outcome::Render {
                    native,
                    losses,
                    tier,
                } => match native {
                    NativeSubagent::AgentsJson(entry) => {
                        agents_json.insert(subagent.name.clone(), entry);
                        if let Some(tier) = tier {
                            report.use_model_tier(&tier, format!("subagent {}", subagent.name));
                        }
                        json_lines.push((lines.len(), losses));
                        line.native_name = Some(subagent.name.clone());
                    }
                    NativeSubagent::File { relative, contents } => {
                        match delivery.place(&sites, &relative, contents.into_bytes()) {
                            Ok(placement) => {
                                if let Some(tier) = tier {
                                    report.use_model_tier(
                                        &tier,
                                        format!("subagent {}", subagent.name),
                                    );
                                }
                                line.native_name = Some(subagent.name.clone());
                                if losses.is_empty() {
                                    line.result = ReportResult::Delivered;
                                    line.detail = placement.rule.describe().to_string();
                                } else {
                                    line.result = ReportResult::Partial;
                                    line.detail = losses.join("; ");
                                }
                            }
                            Err(not_placed) => line.detail = not_placed.reason(),
                        }
                    }
                },
            }
            lines.push(line);
        }
        if !agents_json.is_empty() {
            let json = serde_json::to_string(&agents_json).unwrap_or_default();
            let rule = delivery.pass_arguments(["--agents".to_string(), json]);
            for (index, losses) in json_lines {
                let line = &mut lines[index];
                if losses.is_empty() {
                    line.result = ReportResult::Delivered;
                    line.detail = rule.describe().to_string();
                } else {
                    line.result = ReportResult::Partial;
                    line.detail = losses.join("; ");
                }
            }
        }
        for line in lines {
            report.push(line);
        }
        tiers.record_refusals(report);
    }
}
