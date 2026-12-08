// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M4 Verification tests: the neutral tool vocabulary and its per-agent
//! mapping, and the subagents emitter under the "never wider" rule
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/Subagents.md`).
//!
//! No mocks: the configuration is resolved by the real resolver from real
//! layer documents, support and forms come from the real configuration facet,
//! the translator renders the real native definitions, and delivery writes
//! them into real temporary homes and git workspaces (and reads them back).
//! That the installed agents honour these definitions is the SAC-M4
//! measurement (the plan's Implementation Details) and SAC-M8's matrix; the
//! launch-level test with a fake agent binary is
//! `crates/ah-cli/tests/agent_config_sac_m4.rs`.
//!
//! Golden files live in `tests/golden/agent_config/subagents/`, named
//! `<agent>.<native extension>.golden`; run with `AH_UPDATE_GOLDEN=1` to
//! rewrite them after an intended change, and review the diff.

use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::report::{ReportLine, ReportResult};
use ah_agents::agent_config::subagents::{NativeSubagent, SubagentFields, render, subagent_sites};
use ah_agents::agent_config::tools::{
    NativeTools, ToolMapping, ToolRequest, native_mcp_tool, native_tool, neutral_tool_for,
    permission_keys, restrict,
};
use ah_agents::agent_config::{AgentConfigInputs, AgentConfigPlan, TargetAgent, plan};
use ah_config_types::agent_config::defaults::{
    BUILTIN_MODEL_TIERS_ASSET, builtin_model_tiers_document,
};
use ah_config_types::agent_config::validate::{NEUTRAL_TOOLS, NeutralTool};
use ah_config_types::agent_config::{AgentConfigResolution, ConsentQuery, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::{NativeForm, SUBAGENTS, config_facet};

/// A per-test log under `.result/sac-m4-tests/`, named on failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m4-tests");
        fs::create_dir_all(&root).expect("create the log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(root)
            .expect("create the log")
            .keep()
            .expect("keep the log");
        Self { file, path }
    }

    fn record(&mut self, label: &str, value: impl std::fmt::Debug) {
        let _ = writeln!(self.file, "== {label}\n{value:#?}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "SAC-M4 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Resolve `[agent-config]` from one user-layer document.
fn resolve_user(toml_text: &str) -> AgentConfigResolution {
    let document: serde_json::Value =
        serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("valid TOML"))
            .expect("TOML as JSON");
    let layer = ConfigLayerView {
        scope: ScopeRef::new("user", ConfigScopeTier::Configured),
        origin: None,
        document,
    };
    let resolution = resolve_agent_config(
        std::slice::from_ref(&layer),
        SessionPolicy::UNRESTRICTED,
        &ah_config_types::agent_config::NoConsent,
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

/// A git workspace (rule 3 needs one), a managed home and a session
/// directory, all temporary.
struct Launch {
    root: tempfile::TempDir,
}

impl Launch {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(root.path().join("home")).unwrap();
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&workspace)
            .status()
            .expect("run git init");
        assert!(status.success(), "git init");
        Self { root }
    }

    fn context(&self) -> DeliveryContext {
        DeliveryContext {
            session_dir: self.root.path().join("session"),
            home: AgentHome::Managed(self.root.path().join("home")),
            workspace: self.root.path().join("workspace"),
            // A launch given a prompt, as the other SAC tests plan (SAC-M3's
            // first-turn fallback; subagents do not depend on it).
            first_turn: true,
        }
    }

    fn plan(
        &self,
        resolution: &AgentConfigResolution,
        agent: AgentSoftware,
        version: &str,
    ) -> AgentConfigPlan {
        let consent: HashSet<ConsentQuery> = HashSet::new();
        let inputs = AgentConfigInputs {
            resolution,
            extensions: Vec::new(),
            consent: &consent,
            hook_runtime: Default::default(),
        };
        let target = TargetAgent::new(agent, Some(version.to_string()));
        plan(&inputs, &target, &self.context())
    }
}

fn line<'a>(plan: &'a AgentConfigPlan, name: &str) -> &'a ReportLine {
    plan.report
        .lines
        .iter()
        .find(|line| line.kind == "subagent" && line.name == name)
        .unwrap_or_else(|| panic!("a report line for {name}: {:#?}", plan.report))
}

/// Every neutral tool name maps to a native name or an explicit unsupported
/// (with its reason), for every agent; every native name maps back to a
/// neutral tool that names it, and every recorded MCP spelling maps back to
/// the same MCP reference.
#[test]
fn sac_m4_tool_mapping_round_trip() {
    let mut log = TestLog::new("sac_m4_tool_mapping_round_trip");
    for &agent in AgentSoftware::all() {
        for &tool in NEUTRAL_TOOLS {
            for (what, mapping) in [
                ("tool", native_tool(agent, tool)),
                ("permission key", permission_keys(agent, tool)),
            ] {
                log.record(&format!("{agent:?} {tool} {what}"), mapping);
                match mapping {
                    ToolMapping::Native(names) => {
                        assert!(!names.is_empty(), "{agent:?} {tool}: an empty {what} list");
                        assert!(
                            names.iter().all(|name| !name.is_empty()),
                            "{agent:?} {tool}: {names:?}"
                        );
                    }
                    ToolMapping::Unnamed(reason) | ToolMapping::Absent(reason) => {
                        assert!(
                            !reason.is_empty(),
                            "{agent:?} {tool}: an unsupported {what} names why"
                        );
                    }
                }
            }
            let Some(names) = native_tool(agent, tool).names() else {
                continue;
            };
            for name in names {
                let back = neutral_tool_for(agent, name)
                    .unwrap_or_else(|| panic!("{agent:?}: `{name}` maps back to no neutral tool"));
                let NeutralTool::Builtin(back) = back else {
                    panic!("{agent:?}: `{name}` maps back to an MCP tool: {back:?}");
                };
                assert!(
                    native_tool(agent, back).names().is_some_and(|names| names.contains(name)),
                    "{agent:?}: `{name}` ({tool}) maps back to `{back}`, which does not name it"
                );
                // A name only one neutral tool uses maps back to that tool.
                let owners = NEUTRAL_TOOLS
                    .iter()
                    .filter(|other| {
                        native_tool(agent, other).names().is_some_and(|names| names.contains(name))
                    })
                    .count();
                if owners == 1 {
                    assert_eq!(back, tool, "{agent:?}: `{name}`");
                }
            }
        }
        for (server, tool) in [("github", None), ("github", Some("create_issue"))] {
            if let Ok(native) = native_mcp_tool(agent, server, tool) {
                assert_eq!(
                    neutral_tool_for(agent, &native),
                    Some(NeutralTool::Mcp {
                        server: server.to_string(),
                        tool: tool.map(str::to_string),
                    }),
                    "{agent:?}: `{native}`"
                );
            }
        }
    }
    // The measured spellings (the plan's SAC-M4 Measurements).
    assert_eq!(
        native_tool(AgentSoftware::Claude, "search"),
        ToolMapping::Native(&["Grep", "Glob"])
    );
    assert_eq!(
        native_tool(AgentSoftware::Gemini, "read"),
        ToolMapping::Native(&["read_file"])
    );
    assert_eq!(
        permission_keys(AgentSoftware::Opencode, "write"),
        ToolMapping::Native(&["edit"])
    );
    assert!(matches!(
        native_tool(AgentSoftware::Claude, "todo"),
        ToolMapping::Absent(_)
    ));
    assert_eq!(
        neutral_tool_for(AgentSoftware::Codex, "Bash"),
        Some(NeutralTool::Builtin("shell"))
    );
    assert_eq!(neutral_tool_for(AgentSoftware::Claude, "ToolSearch"), None);
}

const NEVER_WIDER: &str = r#"
[agent-config.subagents.explorer]
description = "Explores the code base"
prompt = "You explore. Never change anything."
tools = ["read", "search"]

[agent-config.subagents.auditor]
description = "Audits without changing anything"
prompt = "You audit."
read-only = true

[agent-config.subagents.helper]
description = "Helps with anything"
prompt = "You help."
"#;

/// A read+search subagent never gets more than read and search: Claude Code
/// names exactly those tools; Cursor's only control, `readonly`, would leave
/// it the web, todo, skill and subagent tools, so it is unsupported there,
/// while a `read-only` subagent becomes `readonly` (partial: the switch also
/// removes MCP tools); Codex, with no per-subagent restriction, refuses both
/// restricted subagents and delivers only the unrestricted one.
#[test]
fn sac_m4_subagent_never_wider_than_requested() {
    let mut log = TestLog::new("sac_m4_subagent_never_wider_than_requested");
    let resolution = resolve_user(NEVER_WIDER);

    // Cursor CLI: delivery rule 3, `<workspace>/.cursor/agents/`.
    let launch = Launch::new();
    let cursor = launch.plan(&resolution, AgentSoftware::CursorCli, "2026.11.10-731fb78");
    log.record("cursor-cli", &cursor.report);
    let explorer = line(&cursor, "explorer");
    assert_eq!(explorer.result, ReportResult::Unsupported, "{explorer:?}");
    assert!(
        explorer.detail.contains("never wider")
            && explorer.detail.contains("web-fetch")
            && explorer.detail.contains("web-search"),
        "the report names the tools readonly would leave: {explorer:?}"
    );
    let auditor = line(&cursor, "auditor");
    assert_eq!(auditor.result, ReportResult::Partial, "{auditor:?}");
    assert!(auditor.detail.contains("mcp"), "{auditor:?}");
    let helper = line(&cursor, "helper");
    assert_eq!(helper.result, ReportResult::Delivered, "{helper:?}");
    let files: Vec<&Path> = cursor.delivery.files.iter().map(|file| file.path.as_path()).collect();
    let workspace = launch.context().workspace;
    assert_eq!(
        files,
        [
            workspace.join(".cursor/agents/auditor.md").as_path(),
            workspace.join(".cursor/agents/helper.md").as_path(),
        ],
        "the refused subagent is not written"
    );
    let auditor_file = &cursor.delivery.files[0];
    let text = String::from_utf8(auditor_file.contents.clone()).unwrap();
    assert!(text.contains("readonly: true"), "{text}");
    let helper_text = String::from_utf8(cursor.delivery.files[1].contents.clone()).unwrap();
    assert!(!helper_text.contains("readonly"), "{helper_text}");

    // Codex: no per-subagent tool list at all.
    let launch = Launch::new();
    let codex = launch.plan(&resolution, AgentSoftware::Codex, "codex-cli 0.167.1");
    log.record("codex", &codex.report);
    for name in ["explorer", "auditor"] {
        let refused = line(&codex, name);
        assert_eq!(refused.result, ReportResult::Unsupported, "{refused:?}");
        assert!(
            refused.detail.contains("no per-subagent tool restriction"),
            "{refused:?}"
        );
    }
    let helper = line(&codex, "helper");
    assert_eq!(
        helper.result,
        ReportResult::Partial,
        "the facet's multi_agent_v2 loss: {helper:?}"
    );
    assert_eq!(codex.delivery.files.len(), 1, "{:?}", codex.delivery.files);
    assert!(codex.delivery.files[0].path.ends_with(".codex/agents/helper.toml"));

    // Claude Code: exact allow and deny lists, in one `--agents` argument.
    let launch = Launch::new();
    let claude = launch.plan(&resolution, AgentSoftware::Claude, "2.1.322 (Claude Code)");
    log.record("claude", &claude.report);
    for name in ["explorer", "auditor", "helper"] {
        assert_eq!(
            line(&claude, name).result,
            ReportResult::Delivered,
            "{name}"
        );
    }
    let args = claude.launch_args();
    assert_eq!(args.len(), 2, "{args:?}");
    assert_eq!(args[0], "--agents");
    let agents: serde_json::Value = serde_json::from_str(&args[1]).expect("JSON");
    assert_eq!(
        agents["explorer"]["tools"],
        serde_json::json!(["Read", "Grep", "Glob"])
    );
    assert_eq!(
        agents["auditor"]["disallowedTools"],
        serde_json::json!(["Edit", "NotebookEdit", "Write", "Bash"])
    );
    assert!(agents["helper"].get("tools").is_none(), "{agents}");
    assert!(
        claude.delivery.files.is_empty(),
        "nothing is written for Claude Code"
    );
}

const TIERS: &str = r#"
[agent-config.model-tiers.fast]
claude = "haiku"
opencode = "anthropic/claude-haiku-5-5"

[agent-config.subagents.scout]
description = "Finds things fast"
prompt = "You find things."
tools = ["read", "search"]
model = "fast"
effort = "max"
max-turns = 5
"#;

/// A tier resolves through `agent-config.model-tiers.<tier>.<agent>`; a tier
/// the agent has no model for, and a field the facet records as partial, are
/// partial losses; the tier values are reported.
#[test]
fn sac_m4_model_tiers_resolve_per_agent() {
    let mut log = TestLog::new("sac_m4_model_tiers_resolve_per_agent");
    let resolution = resolve_user(TIERS);

    let launch = Launch::new();
    let claude = launch.plan(&resolution, AgentSoftware::Claude, "2.1.322 (Claude Code)");
    log.record("claude", &claude.report);
    let agents: serde_json::Value = serde_json::from_str(&claude.launch_args()[1]).expect("JSON");
    assert_eq!(agents["scout"]["model"], "haiku");
    assert_eq!(agents["scout"]["effort"], "max");
    assert_eq!(agents["scout"]["maxTurns"], 5, "{agents}");
    let scout = line(&claude, "scout");
    assert_eq!(scout.result, ReportResult::Delivered, "{scout:?}");
    let tier = claude
        .report
        .lines
        .iter()
        .find(|line| line.name == "model-tiers.fast.claude")
        .expect("the tier value is reported");
    assert_eq!(tier.result, ReportResult::Delivered, "{tier:?}");
    assert!(tier.detail.contains("scout"), "{tier:?}");
    let other = claude
        .report
        .lines
        .iter()
        .find(|line| line.name == "model-tiers.fast.opencode")
        .expect("another agent's tier value is reported");
    assert_eq!(other.result, ReportResult::Ignored, "{other:?}");

    let launch = Launch::new();
    let gemini = launch.plan(&resolution, AgentSoftware::Gemini, "0.68.0");
    log.record("gemini", &gemini.report);
    let scout = line(&gemini, "scout");
    assert_eq!(scout.result, ReportResult::Partial, "{scout:?}");
    assert!(
        scout.detail.contains("the `fast` tier has no model for gemini"),
        "{scout:?}"
    );
    // The subagent's own file: since SAC-M3 the plan may hold others (Gemini
    // CLI's `agents-md` settings for the default `agents-md = true`).
    let scout_file = |plan: &AgentConfigPlan| {
        let file = plan
            .delivery
            .files
            .iter()
            .find(|file| file.path.file_stem().is_some_and(|stem| stem == "scout"))
            .unwrap_or_else(|| panic!("scout's file: {:?}", plan.delivery.files));
        String::from_utf8(file.contents.clone()).unwrap()
    };
    let text = scout_file(&gemini);
    assert!(!text.contains("model:"), "{text}");
    assert!(text.contains("- read_file"), "{text}");
    assert!(text.contains("max_turns: 5"), "{text}");

    let launch = Launch::new();
    let opencode = launch.plan(&resolution, AgentSoftware::Opencode, "1.19.5");
    log.record("opencode", &opencode.report);
    let text = scout_file(&opencode);
    assert!(text.contains("model: anthropic/claude-haiku-5-5"), "{text}");
    // OpenCode's `steps` is a soft limit: carried, and reported as a loss.
    assert!(text.contains("steps: 5"), "{text}");
    let scout = line(&opencode, "scout");
    assert_eq!(scout.result, ReportResult::Partial, "{scout:?}");
    assert!(
        scout.detail.contains("max-turns: OpenCode's `steps`"),
        "{scout:?}"
    );
}

/// The `--agents` JSON among a plan's launch arguments (commands add their
/// own `--add-dir` before it).
fn agents_json(plan: &AgentConfigPlan) -> serde_json::Value {
    let args = plan.launch_args();
    let at = args
        .iter()
        .position(|arg| arg == "--agents")
        .unwrap_or_else(|| panic!("an --agents argument: {args:?}"));
    serde_json::from_str(&args[at + 1]).expect("the --agents JSON")
}

/// The built-in defaults layer holding the model tiers that ship in ah-lib,
/// read from the repository's `ah-lib/` and checked by the loader's parser.
fn shipped_tiers_layer() -> ConfigLayerView {
    let asset = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../ah-lib")
        .join(BUILTIN_MODEL_TIERS_ASSET);
    let text = fs::read_to_string(&asset).expect("the shipped model tiers");
    ConfigLayerView {
        scope: ScopeRef::new("built-in", ConfigScopeTier::Configured),
        origin: Some("built-in defaults (ah-lib)".to_string()),
        document: builtin_model_tiers_document(&text).expect("the shipped tiers are valid"),
    }
}

/// Resolve the shipped tiers under one user-layer document.
fn resolve_over_shipped_tiers(toml_text: &str) -> AgentConfigResolution {
    let user: serde_json::Value =
        serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("valid TOML"))
            .expect("TOML as JSON");
    let layers = [
        shipped_tiers_layer(),
        ConfigLayerView {
            scope: ScopeRef::new("user", ConfigScopeTier::Configured),
            origin: None,
            document: user,
        },
    ];
    let resolution = resolve_agent_config(
        &layers,
        SessionPolicy::UNRESTRICTED,
        &ah_config_types::agent_config::NoConsent,
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

const SHIPPED_TIERS: &str = r#"
[agent-config.model-tiers.balanced]
claude = "claude-sonnet-of-the-user"

[agent-config.subagents.scout]
description = "Finds things fast"
prompt = "You find things."
model = "fast"

[agent-config.subagents.planner]
description = "Plans changes"
prompt = "You plan."
model = "balanced"

[agent-config.commands.review]
description = "Review the change"
prompt = "Review $ARGUMENTS"
model = "strongest"
"#;

/// The model tiers that ship in ah-lib resolve for a subagent and for a
/// command (one resolver); a user layer overrides a shipped value; an agent
/// the defaults leave out gets a `partial` line; a shipped value no item of
/// the launch uses is not reported, a used one is.
#[test]
fn sac_m4_shipped_model_tiers_resolve_for_subagents_and_commands() {
    let mut log = TestLog::new("sac_m4_shipped_model_tiers_resolve_for_subagents_and_commands");
    let resolution = resolve_over_shipped_tiers(SHIPPED_TIERS);

    let launch = Launch::new();
    let claude = launch.plan(&resolution, AgentSoftware::Claude, "2.1.322 (Claude Code)");
    log.record("claude", &claude.report);
    let agents = agents_json(&claude);
    // Shipped: `fast` is `haiku` for Claude Code.
    assert_eq!(agents["scout"]["model"], "haiku", "{agents}");
    // The user's own value wins over the shipped `sonnet`.
    assert_eq!(
        agents["planner"]["model"], "claude-sonnet-of-the-user",
        "{agents}"
    );
    // A command's tier goes through the same resolver: shipped `strongest`.
    let review = claude
        .delivery
        .files
        .iter()
        .find(|file| file.path.ends_with("review.md"))
        .unwrap_or_else(|| panic!("the command is delivered: {:#?}", claude.report));
    let text = String::from_utf8(review.contents.clone()).unwrap();
    assert!(text.contains("model: opus"), "{text}");
    let tier = |plan: &AgentConfigPlan, name: &str| {
        plan.report.lines.iter().find(|line| line.name == name).cloned()
    };
    let fast = tier(&claude, "model-tiers.fast.claude").expect("a used shipped tier is reported");
    assert_eq!(fast.result, ReportResult::Delivered, "{fast:?}");
    assert!(
        fast.detail.contains("`haiku` for subagent scout"),
        "{fast:?}"
    );
    assert!(fast.layer.starts_with("built-in layer"), "{fast:?}");
    let strongest = tier(&claude, "model-tiers.strongest.claude").expect("reported");
    assert!(
        strongest.detail.contains("command /review"),
        "{strongest:?}"
    );
    let balanced = tier(&claude, "model-tiers.balanced.claude").expect("reported");
    assert!(balanced.layer.starts_with("user layer"), "{balanced:?}");
    assert!(
        tier(&claude, "model-tiers.fast.gemini").is_none(),
        "an unused shipped value is not reported: {:#?}",
        claude.report
    );

    // Gemini CLI has shipped tiers too; its subagent files carry them.
    let launch = Launch::new();
    let gemini = launch.plan(&resolution, AgentSoftware::Gemini, "0.68.0");
    log.record("gemini", &gemini.report);
    let scout = gemini
        .delivery
        .files
        .iter()
        .find(|file| file.path.ends_with("scout.md"))
        .expect("the Gemini subagent file");
    let text = String::from_utf8(scout.contents.clone()).unwrap();
    assert!(text.contains("model: gemini-3.1-flash-lite"), "{text}");

    // OpenCode has no shipped tier: the subagent and the command each get a
    // `partial` line and run on the session's model.
    let launch = Launch::new();
    let opencode = launch.plan(&resolution, AgentSoftware::Opencode, "1.19.5");
    log.record("opencode", &opencode.report);
    let scout = line(&opencode, "scout");
    assert_eq!(scout.result, ReportResult::Partial, "{scout:?}");
    assert!(
        scout.detail.contains("the `fast` tier has no model for opencode"),
        "{scout:?}"
    );
    let review = opencode
        .report
        .lines
        .iter()
        .find(|line| line.kind == "command" && line.name == "review")
        .expect("the command line");
    assert_eq!(review.result, ReportResult::Partial, "{review:?}");
    assert!(
        review.detail.contains("the `strongest` tier has no model for opencode"),
        "{review:?}"
    );
    for file in &opencode.delivery.files {
        let text = String::from_utf8(file.contents.clone()).unwrap();
        assert!(!text.contains("model:"), "{}: {text}", file.path.display());
    }
}

const FIELDS: &str = r#"
[agent-config.subagents.auditor]
description = "Audits a change"
prompt = "You audit."
tools = ["read", "search"]
max-turns = 4
skills = ["review-checklist"]
mcp-servers = ["tracker"]

[agent-config.commands.audit]
description = "Audit the change"
prompt = "Audit $ARGUMENTS"
subagent = "auditor"
"#;

/// `max-turns`, `skills` and `mcp-servers` follow the facet's measured
/// records: carried where supported (Claude Code `maxTurns`, `skills`; Gemini
/// `max_turns`), carried with a loss where partial (OpenCode `steps`), and
/// dropped with a loss elsewhere (never written in a spelling the agent
/// ignores or refuses). A command's `subagent` runs it in that subagent where
/// the form can (Claude Code `context: fork` + `agent`, OpenCode `agent` +
/// `subtask`) and is a `partial` loss elsewhere.
#[test]
fn sac_m4_subagent_fields_follow_the_facet() {
    let mut log = TestLog::new("sac_m4_subagent_fields_follow_the_facet");
    let resolution = resolve_user(FIELDS);
    let command_text = |plan: &AgentConfigPlan, file: &str| {
        let planned = plan
            .delivery
            .files
            .iter()
            .find(|planned| planned.path.ends_with(file))
            .unwrap_or_else(|| panic!("{file} is delivered: {:#?}", plan.report));
        String::from_utf8(planned.contents.clone()).unwrap()
    };
    let command_line = |plan: &AgentConfigPlan| {
        plan.report
            .lines
            .iter()
            .find(|line| line.kind == "command" && line.name == "audit")
            .cloned()
            .expect("the command line")
    };

    let launch = Launch::new();
    let claude = launch.plan(&resolution, AgentSoftware::Claude, "2.1.322 (Claude Code)");
    log.record("claude", &claude.report);
    let agents = agents_json(&claude);
    assert_eq!(agents["auditor"]["maxTurns"], 4, "{agents}");
    assert_eq!(
        agents["auditor"]["skills"],
        serde_json::json!(["review-checklist"])
    );
    assert!(agents["auditor"].get("mcpServers").is_none(), "{agents}");
    let auditor = line(&claude, "auditor");
    assert_eq!(auditor.result, ReportResult::Partial, "{auditor:?}");
    assert!(
        auditor.detail.contains("mcp-servers: measured on Claude Code 2.1.322"),
        "{auditor:?}"
    );
    let text = command_text(&claude, "audit.md");
    assert!(
        text.contains(
            "context: fork
agent: auditor
"
        ),
        "{text}"
    );
    assert_eq!(command_line(&claude).result, ReportResult::Delivered);

    let launch = Launch::new();
    let gemini = launch.plan(&resolution, AgentSoftware::Gemini, "0.68.0");
    log.record("gemini", &gemini.report);
    let text = command_text(&gemini, "auditor.md");
    assert!(text.contains("max_turns: 4"), "{text}");
    assert!(
        !text.contains("mcpServers") && !text.contains("skills"),
        "Gemini's schema refuses keys it does not list: {text}"
    );
    let auditor = line(&gemini, "auditor");
    assert_eq!(auditor.result, ReportResult::Partial, "{auditor:?}");
    assert!(
        auditor.detail.contains("skills: a Gemini CLI"),
        "{auditor:?}"
    );
    assert!(
        auditor.detail.contains("mcp-servers: a Gemini CLI"),
        "{auditor:?}"
    );
    let audit = command_line(&gemini);
    assert_eq!(audit.result, ReportResult::Partial, "{audit:?}");
    assert!(
        audit.detail.contains("the command runs in the main conversation"),
        "{audit:?}"
    );

    let launch = Launch::new();
    let opencode = launch.plan(&resolution, AgentSoftware::Opencode, "1.19.5");
    log.record("opencode", &opencode.report);
    let text = command_text(&opencode, "auditor.md");
    assert!(text.contains("steps: 4"), "{text}");
    let auditor = line(&opencode, "auditor");
    assert_eq!(auditor.result, ReportResult::Partial, "{auditor:?}");
    for lost in [
        "max-turns: OpenCode's `steps`",
        "skills: an OpenCode",
        "mcp-servers: an OpenCode",
    ] {
        assert!(auditor.detail.contains(lost), "{lost}: {auditor:?}");
    }
    let text = command_text(&opencode, "audit.md");
    assert!(
        text.contains(
            "agent: auditor
subtask: true
"
        ),
        "{text}"
    );
    assert_eq!(command_line(&opencode).result, ReportResult::Delivered);
}

/// Every agent whose configuration facet records a subagent form, the version
/// whose record names it, the golden file and the definition's path.
const GOLDEN_AGENTS: &[(AgentSoftware, Option<&str>, &str, &str)] = &[
    (
        AgentSoftware::Claude,
        Some("2.1.322"),
        "claude.json.golden",
        "",
    ),
    (
        AgentSoftware::Codex,
        Some("0.167.1"),
        "codex.toml.golden",
        "reviewer.toml",
    ),
    (
        AgentSoftware::Gemini,
        Some("0.68.0"),
        "gemini.md.golden",
        "reviewer.md",
    ),
    (AgentSoftware::Qwen, None, "qwen.md.golden", "reviewer.md"),
    (
        AgentSoftware::Copilot,
        None,
        "copilot.md.golden",
        "reviewer.agent.md",
    ),
    (
        AgentSoftware::CursorCli,
        Some("2026.11.10-731fb78"),
        "cursor-cli.md.golden",
        "reviewer.md",
    ),
    (
        AgentSoftware::Opencode,
        Some("1.19.5"),
        "opencode.md.golden",
        "reviewer.md",
    ),
    (
        AgentSoftware::AntiGravity,
        None,
        "agy.md.golden",
        "reviewer.md",
    ),
];

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/agent_config/subagents")
}

fn check_golden(name: &str, actual: &str, log: &mut TestLog) {
    let path = golden_dir().join(name);
    if std::env::var_os("AH_UPDATE_GOLDEN").is_some() {
        fs::create_dir_all(golden_dir()).expect("create the golden directory");
        fs::write(&path, actual).expect("write the golden file");
        return;
    }
    let expected = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("golden file {}: {error}", path.display()));
    log.record(name, actual);
    assert_eq!(
        actual,
        expected,
        "the native definition differs from {}",
        path.display()
    );
}

/// One `read-only` subagent produces the expected native definition for each
/// agent with a recorded form (golden files): its restriction where the form
/// has one, each optional field in the form's spelling (none where the form
/// has no spelling for it), and the form's file under the agent's subagent
/// directory.
#[test]
fn sac_m4_subagent_golden_per_agent() {
    let mut log = TestLog::new("sac_m4_subagent_golden_per_agent");
    let request = ToolRequest::new(None, &[], true).expect("read-only");
    for &(agent, version, golden, relative) in GOLDEN_AGENTS {
        let facet = config_facet(agent, version, SUBAGENTS);
        let Some(NativeForm::Subagent { file, tools }) = facet.native_form else {
            panic!("{agent:?} {version:?}: the facet records a subagent form: {facet:?}");
        };
        let tools = restrict(agent, tools, &request).unwrap_or_else(|_| NativeTools::default());
        // Every optional field, to show each form's spelling of it (whether
        // a launch carries one is the facet's, tested above).
        let fields = SubagentFields {
            model: Some("model-of-the-tier".to_string()),
            max_turns: Some(8),
            skills: vec!["review-checklist".to_string()],
            mcp_servers: vec!["tracker".to_string()],
            tools,
            ..SubagentFields::default()
        };
        let native = render(
            file,
            "reviewer",
            "Reviews changes without editing them",
            "You review changes.\nReport each finding with a file and a line.\n",
            &fields,
        );
        match native {
            NativeSubagent::AgentsJson(entry) => {
                assert!(relative.is_empty(), "{agent:?}");
                let text = serde_json::to_string_pretty(&entry).unwrap() + "\n";
                check_golden(golden, &text, &mut log);
            }
            NativeSubagent::File {
                relative: path,
                contents,
            } => {
                assert_eq!(path, Path::new(relative), "{agent:?}");
                check_golden(golden, &contents, &mut log);
                let sites = subagent_sites(agent);
                assert!(
                    sites.home.is_some() || sites.workspace.is_some(),
                    "{agent:?}: a file form has a location"
                );
            }
        }
    }
}
