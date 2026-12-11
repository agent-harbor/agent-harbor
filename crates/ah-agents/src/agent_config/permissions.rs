// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Permission rules and the approval mode** (SAC-M6;
//! `specs/Shared-Agent-Configuration/Permissions.md`).
//!
//! `agent-config.permissions.{allow,ask,deny}` rules in the neutral syntax
//! (`shell(git push*)`, `read(**/.env)`, `mcp:github`) and the
//! `approval-mode` are translated into the launched agent's native form:
//! Claude Code's process `--settings` `permissions`, Codex's Starlark
//! `prefix_rule`s, a Gemini CLI policy file, OpenCode's `permission` object,
//! Grok Build's `--deny`, Copilot CLI's `--deny-tool`. Support, the form
//! and the rule kinds a form can express are the capability model's
//! configuration facet
//! (`config_facet::PERMISSION_RECORDS`); the native tool names are the one
//! neutral tool mapping ([`super::tools`]); the bytes and where they go are
//! rendered here.
//!
//! # Never wider, and weakenings
//!
//! A native rule matches either exactly what the neutral rule asks for, more
//! ([`Fit::Broader`]) or less ([`Fit::Narrower`]). An `allow` that would
//! match more is refused (it would let the agent run what nobody allowed);
//! one that matches less is delivered as a `partial` loss. A `deny` or `ask`
//! that matches less, or that cannot be expressed at all, or that the
//! launcher's unattended flag would override, is a **weakening**: its line
//! says so (`weakening: …`), and with `agent-config.permissions.strict` its
//! line is `required` and `unsupported`, so the launch fails before the agent
//! starts (the report's `required` refusal). A `deny` or `ask` that matches
//! more is delivered as a `partial` loss: it refuses or asks more, never
//! less.
//!
//! # The launcher's unattended flags
//!
//! Every launcher already chooses an approval posture
//! ([`launcher_approval`]): most pass the agent's approve-everything flag
//! (Claude Code `--dangerously-skip-permissions`, Codex
//! `--dangerously-bypass-approvals-and-sandbox`, Gemini CLI `--approval-mode
//! yolo`, …), OpenCode passes none, and a Claude Code launch with a tool
//! allow-list passes its own refusing mode. **An absent `approval-mode`
//! changes nothing about that posture**: the plan carries no mode, and
//! [`NativePermissions::replaces_unattended_flag`] stays `false`, so every
//! adapter builds today's argv. A configured mode the facet supports is
//! rendered as the agent's own mode flag or setting and replaces the
//! unattended flag ([`NativePermissions::replaces_unattended_flag`], read by
//! the Claude Code and Gemini CLI adapters); a mode the agent cannot take is
//! reported `unsupported` and the launcher's posture stays. Rules compose
//! with whichever posture is in effect: where the facet records that a rule
//! kind does not hold under the unattended flag
//! ([`config_facet::RULE_UNDER_UNATTENDED`]), a `deny` or `ask` is a
//! weakening.
//!
//! # Native rules outside the launch
//!
//! Deny, then ask, then allow holds whichever layer a rule comes from, the
//! agent's own configuration included. Where the agent ranks or orders
//! Agent Harbor's rules together with its own ([`NativeOverride`]), the
//! report says what can outrank what: Gemini CLI's session `deny` and `ask`
//! rules take the top priority of the user tier and are named before the
//! user's own policies, its `allow` rules the bottom one after them, so only
//! an admin-tier policy (a system policy or a settings `adminPolicyPaths`)
//! can outrank a `deny` or `ask` (a weakening), only a project or
//! extension policy can be outranked by an `allow` (refused), and an `ask`
//! that would outrank a native `deny` is refused (a weakening); OpenCode
//! merges every layer's `permission` by key and lets the last matching rule
//! decide, so with any native `permission` source a `deny` is a weakening
//! and an `allow` or `ask` is refused (the `ask` a weakening).
//!
//! # Delivery
//!
//! Rules travel with this launch only: launch arguments, a file in the
//! session's own directory that a launch argument names (rule 1), the
//! adapter's own process settings, or a workspace file excluded for the
//! session (rule 3, Codex). Never the managed home (rule 2): it is shared by
//! every concurrent session of the agent, and an `allow` written there would
//! widen sessions that never configured it.

use std::path::{Path, PathBuf};

use ah_config_types::agent_config::validate::{
    NEUTRAL_TOOLS, NeutralTool, PermissionRule, parse_permission_rule,
};
use ah_config_types::agent_config::{ApprovalMode, Sourced};
use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::{
    ConfigFacet, ConfigSupport, NativeForm, PERMISSIONS_ALLOW, PERMISSIONS_APPROVAL_MODE,
    PERMISSIONS_ASK, PERMISSIONS_DENY, PERMISSIONS_STRICT, PermissionRuleFile, RULE_BARE_TOOL,
    RULE_MCP, RULE_PATH_PATTERN, RULE_SHELL_PATTERN, RULE_UNDER_UNATTENDED, RULE_WEB_FETCH_DOMAIN,
};

use super::delivery::{AgentHome, DeliveryContext, DeliveryPlanner, LaunchSite, NativeSites};
use super::report::{LaunchReport, ReportLine, ReportResult};
use super::tools::{ToolMapping, native_mcp_tool, native_tool, path_rule_key, permission_keys};
use super::{AgentConfigInputs, ConceptEmitter, TargetAgent};
use crate::AgentLaunchConfig;

/// The report kind of a permission line.
pub const KIND: &str = "permission";

/// The prefix of a line whose `deny` or `ask` rule the agent enforces less
/// than asked (`Permissions.md`: "the launch report marks the gap as a
/// weakening").
pub const WEAKENING: &str = "weakening: ";

// ---------------------------------------------------------------------------
// The launcher's own posture
// ---------------------------------------------------------------------------

/// How the launcher runs the agent when no `approval-mode` is configured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LauncherApproval {
    /// The launcher passes the agent's approve-everything flag or setting
    /// ([`unattended_flag`]), or the operator passed one after `--`.
    Unattended,
    /// The launcher passes none: the agent's own default mode decides.
    AgentDefault,
    /// A Claude Code launch with a per-task tool allow-list
    /// (`AgentLaunchConfig::allowed_tools`): it runs exactly the listed tools
    /// and refuses everything else, so neither an `allow` rule nor a mode may
    /// change it.
    ToolAllowList,
}

/// The posture of a launch of `agent` with `config`, as each adapter decides
/// it today (the adapters are the source; each arm names the code it
/// mirrors). An operator's own bypass flag after `--`
/// (`passthrough_args::disables_native_sandbox`) is unattended whatever the
/// launcher chose.
pub fn launcher_approval(agent: AgentSoftware, config: &AgentLaunchConfig) -> LauncherApproval {
    use LauncherApproval::{AgentDefault, ToolAllowList, Unattended};
    if crate::passthrough_args::disables_native_sandbox(agent, &config.passthrough_args) {
        return Unattended;
    }
    let unrestricted = config.unrestricted;
    let headless = config.output_config.non_interactive || !config.interactive;
    match agent {
        // claude.rs: an allow-list launch passes `ClaudeToolAllowList`'s
        // refusing mode and never `--dangerously-skip-permissions`.
        AgentSoftware::Claude if config.allowed_tools.is_some() => ToolAllowList,
        // claude.rs, codex.rs, gemini.rs, qwen.rs, copilot.rs, amp.rs,
        // zcode.rs (TUI), minimax_code.rs, goose (`GOOSE_MODE=auto`): the
        // flag follows `unrestricted`.
        AgentSoftware::Claude
        | AgentSoftware::Codex
        | AgentSoftware::Gemini
        | AgentSoftware::Qwen
        | AgentSoftware::Copilot
        | AgentSoftware::Amp
        | AgentSoftware::Zcode
        | AgentSoftware::MinimaxCode
        | AgentSoftware::Goose => {
            if unrestricted {
                Unattended
            } else {
                AgentDefault
            }
        }
        // grok.rs: `apply_automation_flags` (`--always-approve` for an
        // unrestricted or headless launch) runs for a headless launch and
        // for `grok agent` over ACP, never for the TUI.
        AgentSoftware::Grok => {
            let acp = config.acp_stdio_command.is_some()
                || config
                    .acp_binary
                    .as_ref()
                    .is_some_and(|binary| binary.file_name().is_some_and(|name| name == "grok"));
            if headless || (acp && unrestricted) {
                Unattended
            } else {
                AgentDefault
            }
        }
        // muse.rs `apply_session_flags`: `--approval-mode never` for an
        // unrestricted or headless launch.
        AgentSoftware::Muse if unrestricted || headless => Unattended,
        AgentSoftware::Muse => AgentDefault,
        // opencode.rs passes no approval flag at all.
        AgentSoftware::Opencode => AgentDefault,
        // antigravity.rs always passes `--dangerously-skip-permissions`;
        // cursor.rs seeds `approvalMode: unrestricted` (except under typed-
        // prompt gating); the GUI and cloud launchers are not known to
        // ask, so they are taken as unattended, the stricter reading for a
        // `deny` or `ask` rule.
        AgentSoftware::AntiGravity
        | AgentSoftware::CursorCli
        | AgentSoftware::Cursor
        | AgentSoftware::Antigravity
        | AgentSoftware::Acp
        | AgentSoftware::CloudCodex
        | AgentSoftware::CloudCopilot
        | AgentSoftware::CloudCursor
        | AgentSoftware::CloudJules => Unattended,
    }
}

/// The posture of a default `ah <agent>` launch (`ah agent start` makes
/// every launch `unrestricted`), for `ah agent-config preview` and for a
/// target built without a launch.
pub fn default_launcher_approval(agent: AgentSoftware) -> LauncherApproval {
    launcher_approval(
        agent,
        &AgentLaunchConfig::new(std::path::PathBuf::new())
            .interactive(true)
            .unrestricted(true),
    )
}

/// The flag or setting with which `agent`'s launcher approves every call,
/// as the report names it.
pub fn unattended_flag(agent: AgentSoftware) -> &'static str {
    match agent {
        AgentSoftware::Claude | AgentSoftware::AntiGravity => "`--dangerously-skip-permissions`",
        AgentSoftware::Codex => "`--dangerously-bypass-approvals-and-sandbox`",
        AgentSoftware::Gemini | AgentSoftware::Qwen => "`--approval-mode yolo`",
        AgentSoftware::Copilot => "`--allow-all-tools`",
        AgentSoftware::Amp => "`--dangerously-allow-all`",
        AgentSoftware::Grok => "`--always-approve`",
        AgentSoftware::Muse => "`--approval-mode never`",
        AgentSoftware::Zcode => "`--mode yolo`",
        AgentSoftware::MinimaxCode => "`permissionMode: bypassPermissions`",
        AgentSoftware::Goose => "`GOOSE_MODE=auto`",
        AgentSoftware::CursorCli => "`approvalMode: unrestricted`",
        AgentSoftware::Opencode
        | AgentSoftware::Cursor
        | AgentSoftware::Antigravity
        | AgentSoftware::Acp
        | AgentSoftware::CloudCodex
        | AgentSoftware::CloudCopilot
        | AgentSoftware::CloudCursor
        | AgentSoftware::CloudJules => "the launcher's approve-everything posture",
    }
}

// ---------------------------------------------------------------------------
// What the adapter receives
// ---------------------------------------------------------------------------

/// The permission values an adapter merges into what it already builds
/// (`AgentLaunchConfig::agent_config_permissions`). Launch arguments travel
/// with the plan's other rule-1 arguments (`agent_config_args`); files are
/// planned like every other artifact.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativePermissions {
    /// Members to add to the settings document the adapter owns for this
    /// process, as `(member, JSON text)` in order: Claude Code's `--settings`
    /// (`permissions`, whose `allow`, `ask` and `deny` lists are appended to
    /// the adapter's own) and OpenCode's `OPENCODE_CONFIG_CONTENT`
    /// (`permission`, an object whose member order is significant).
    pub settings: Vec<(String, String)>,
    /// A configured `approval-mode` is delivered (in the launch arguments or
    /// the settings above) and takes the place of the launcher's unattended
    /// flag: the adapter passes none of its own. `false` whenever no mode is
    /// configured, so an absent mode keeps today's launch exactly.
    pub replaces_unattended_flag: bool,
}

impl NativePermissions {
    /// Whether there is nothing for the adapter to do.
    pub fn is_empty(&self) -> bool {
        self.settings.is_empty() && !self.replaces_unattended_flag
    }

    /// The JSON text of `member`, when present.
    pub fn setting(&self, member: &str) -> Option<&str> {
        self.settings
            .iter()
            .find(|(name, _)| name == member)
            .map(|(_, text)| text.as_str())
    }
}

/// Whether `config`'s adapter must leave out its own unattended flag because
/// the configured approval mode replaces it.
pub fn mode_replaces_unattended_flag(config: &AgentLaunchConfig) -> bool {
    config
        .agent_config_permissions
        .as_ref()
        .is_some_and(|permissions| permissions.replaces_unattended_flag)
}

/// Merge Claude Code's `permissions` member of `permissions` into
/// `settings` (the adapter's process `--settings` document): each list is
/// appended to the adapter's own, so its rules (the monitor bootstrap's
/// allow rule, a tool allow-list's) stay.
pub fn merge_claude_settings(settings: &mut serde_json::Value, permissions: &NativePermissions) {
    let Some(text) = permissions.setting("permissions") else {
        return;
    };
    let Ok(serde_json::Value::Object(ours)) = serde_json::from_str::<serde_json::Value>(text)
    else {
        return;
    };
    if !settings.is_object() {
        *settings = serde_json::json!({});
    }
    let target = settings
        .as_object_mut()
        .expect("an object")
        .entry("permissions")
        .or_insert_with(|| serde_json::json!({}));
    if !target.is_object() {
        *target = serde_json::json!({});
    }
    let target = target.as_object_mut().expect("an object");
    for (list, rules) in ours {
        let serde_json::Value::Array(rules) = rules else {
            continue;
        };
        let entry = target.entry(list).or_insert_with(|| serde_json::json!([]));
        if let serde_json::Value::Array(existing) = entry {
            for rule in rules {
                if !existing.contains(&rule) {
                    existing.push(rule);
                }
            }
        }
    }
}

/// OpenCode's `OPENCODE_CONFIG_CONTENT` with the `permission` member of
/// `permissions` added to `base` (the adapter's own inline configuration, or
/// the one the launch inherits, as JSON text). The member is appended as
/// text so its order survives. `None` when there is nothing to add, and when
/// `base` has a `permission` of its own: JSON's last duplicate wins in
/// OpenCode's parser, so appending ours would drop its rules (the planner
/// refuses that launch's rules, [`Permissions`]). `base` that is not a JSON
/// object is replaced.
pub fn opencode_config_content(
    base: Option<&str>,
    permissions: &NativePermissions,
) -> Option<String> {
    let ours = permissions.setting("permission")?;
    if base.is_some_and(json_mentions_permission) {
        return None;
    }
    let base = base
        .map(str::trim)
        .filter(|text| {
            serde_json::from_str::<serde_json::Value>(text).is_ok_and(|value| value.is_object())
        })
        .unwrap_or("{}");
    let body = base.strip_suffix('}').unwrap_or("{").trim_end();
    let separator = if body.trim_end().ends_with('{') {
        ""
    } else {
        ","
    };
    Some(format!("{body}{separator}\"permission\":{ours}}}"))
}

// ---------------------------------------------------------------------------
// Rules: kinds, fit and translation
// ---------------------------------------------------------------------------

/// The three rule lists, in the order the report lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    /// `allow`.
    Allow,
    /// `ask`.
    Ask,
    /// `deny`.
    Deny,
}

impl List {
    /// The configuration spelling.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    /// The facet key.
    pub const fn facet_key(self) -> &'static str {
        match self {
            Self::Allow => PERMISSIONS_ALLOW,
            Self::Ask => PERMISSIONS_ASK,
            Self::Deny => PERMISSIONS_DENY,
        }
    }

    /// Whether a gap in this list weakens the session (`deny`, `ask`).
    pub const fn narrows(self) -> bool {
        matches!(self, Self::Ask | Self::Deny)
    }
}

/// How a native rule's matches compare with the neutral rule's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fit {
    /// The same calls.
    Exact,
    /// More calls: what else it matches.
    Broader(String),
    /// Fewer calls: what it misses.
    Narrower(String),
}

impl Fit {
    fn and(self, other: Fit) -> Fit {
        match (self, other) {
            (Fit::Narrower(a), _) => Fit::Narrower(a),
            (_, Fit::Narrower(b)) => Fit::Narrower(b),
            (Fit::Broader(a), _) => Fit::Broader(a),
            (_, Fit::Broader(b)) => Fit::Broader(b),
            (Fit::Exact, Fit::Exact) => Fit::Exact,
        }
    }
}

/// One native rule, before it is rendered into its form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeRule {
    /// A rule string (Claude Code's lists, Grok Build's flags):
    /// `Bash(git push*)`, `Read`, `mcp__github`.
    Text(String),
    /// A Codex `prefix_rule` pattern: the leading words of a command.
    Prefix(Vec<String>),
    /// A Gemini CLI policy rule: the tool, and the `commandRegex` of a shell
    /// rule.
    Policy {
        /// `toolName`.
        tool: String,
        /// `commandRegex`, for a shell pattern.
        regex: Option<String>,
    },
    /// An OpenCode permission: the key and its pattern (`*` for every call).
    Key {
        /// The permission key (`bash`, `edit`).
        key: String,
        /// The pattern.
        pattern: String,
    },
}

impl NativeRule {
    /// The rule as the report shows it.
    pub fn describe(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Prefix(words) => format!("prefix_rule({words:?})"),
            Self::Policy { tool, regex: None } => format!("toolName={tool}"),
            Self::Policy {
                tool,
                regex: Some(regex),
            } => format!("toolName={tool} commandRegex={regex}"),
            Self::Key { key, pattern } => format!("{key}: {pattern}"),
        }
    }
}

/// A rule's translation: the native rules (none when the agent has no such
/// tool to govern) and how they fit; `Err` with the reason when the form
/// cannot express it.
pub type Translation = Result<(Vec<NativeRule>, Fit), String>;

/// The facet feature a rule needs.
pub fn rule_feature(rule: &PermissionRule) -> &'static str {
    match (&rule.tool, &rule.pattern) {
        (NeutralTool::Mcp { .. }, _) => RULE_MCP,
        (NeutralTool::Builtin(_), None) => RULE_BARE_TOOL,
        (NeutralTool::Builtin("shell"), Some(_)) => RULE_SHELL_PATTERN,
        (NeutralTool::Builtin("web-fetch"), Some(_)) => RULE_WEB_FETCH_DOMAIN,
        (NeutralTool::Builtin(_), Some(_)) => RULE_PATH_PATTERN,
    }
}

/// Translate `rule` into `file`'s form for `agent`.
pub fn translate(
    agent: AgentSoftware,
    file: PermissionRuleFile,
    rule: &PermissionRule,
) -> Translation {
    match (&rule.tool, rule.pattern.as_deref()) {
        (NeutralTool::Builtin(tool), None) => bare_tool(agent, file, tool),
        (NeutralTool::Builtin("shell"), Some(pattern)) => shell_rule(agent, file, pattern),
        (NeutralTool::Builtin(tool), Some(pattern)) if *tool != "web-fetch" => {
            path_rule(agent, file, tool, pattern)
        }
        (NeutralTool::Builtin(_), Some(_)) => Err(format!(
            "{}'s rules cannot express a `web-fetch` domain",
            agent.cli_arg()
        )),
        (NeutralTool::Mcp { server, tool }, _) => mcp_rule(agent, file, server, tool.as_deref()),
    }
}

/// The other neutral tools that share one of `keys` in `agent`: a rule on
/// such a key covers them too.
fn sharing(agent: AgentSoftware, tool: &str, keys: &[&str]) -> Vec<&'static str> {
    NEUTRAL_TOOLS
        .iter()
        .copied()
        .filter(|other| *other != tool)
        .filter(|other| {
            permission_keys(agent, other)
                .names()
                .is_some_and(|names| names.iter().any(|name| keys.contains(name)))
        })
        .collect()
}

fn shared_fit(agent: AgentSoftware, tool: &str, keys: &[&str]) -> Fit {
    let others = sharing(agent, tool, keys);
    if others.is_empty() {
        Fit::Exact
    } else {
        Fit::Broader(format!(
            "the native `{}` also governs {}",
            keys.join("`, `"),
            others.join(", ")
        ))
    }
}

fn bare_tool(agent: AgentSoftware, file: PermissionRuleFile, tool: &str) -> Translation {
    let keys = match permission_keys(agent, tool) {
        ToolMapping::Native(names) => names,
        ToolMapping::Absent(_) => return Ok((Vec::new(), Fit::Exact)),
        ToolMapping::Unnamed(reason) => return Err(format!("`{tool}`: {reason}")),
    };
    let fit = shared_fit(agent, tool, keys);
    let rules = match file {
        PermissionRuleFile::ClaudeSettings | PermissionRuleFile::GrokFlags => {
            keys.iter().map(|key| NativeRule::Text((*key).to_string())).collect()
        }
        PermissionRuleFile::GeminiPolicy => keys
            .iter()
            .map(|key| NativeRule::Policy {
                tool: (*key).to_string(),
                regex: None,
            })
            .collect(),
        PermissionRuleFile::OpenCodePermission => keys
            .iter()
            .map(|key| NativeRule::Key {
                key: (*key).to_string(),
                pattern: "*".to_string(),
            })
            .collect(),
        PermissionRuleFile::CodexPrefixRules => {
            return Err("Codex's rules match shell command prefixes only".to_string());
        }
        PermissionRuleFile::CopilotFlags => return Err(COPILOT_UNMEASURED_RULE.to_string()),
    };
    Ok((rules, fit))
}

fn shell_rule(agent: AgentSoftware, file: PermissionRuleFile, pattern: &str) -> Translation {
    match file {
        // `Bash(<glob>)`: `*` anywhere, measured matching `git pushx` for
        // `git push*` (Claude Code 2.1.322 and Grok Build 1.0.77).
        PermissionRuleFile::ClaudeSettings | PermissionRuleFile::GrokFlags => Ok((
            vec![NativeRule::Text(format!("Bash({pattern})"))],
            Fit::Exact,
        )),
        PermissionRuleFile::CodexPrefixRules => {
            let (words, fit) = codex_prefix(pattern)?;
            Ok((vec![NativeRule::Prefix(words)], fit))
        }
        PermissionRuleFile::CopilotFlags => Err(COPILOT_UNMEASURED_RULE.to_string()),
        PermissionRuleFile::GeminiPolicy => {
            let tool = native_tool(agent, "shell")
                .names()
                .and_then(|names| names.first())
                .ok_or_else(|| "no native shell tool name is recorded".to_string())?;
            let (regex, fit) = gemini_command_regex(pattern);
            Ok((
                vec![NativeRule::Policy {
                    tool: (*tool).to_string(),
                    regex: Some(regex),
                }],
                fit,
            ))
        }
        PermissionRuleFile::OpenCodePermission => {
            let key = permission_keys(agent, "shell")
                .names()
                .and_then(|names| names.first())
                .ok_or_else(|| "no native shell permission key is recorded".to_string())?;
            // OpenCode's wildcard also reads `?` as one character.
            let fit = if pattern.contains('?') {
                Fit::Broader("OpenCode reads `?` as a wildcard for one character".to_string())
            } else {
                Fit::Exact
            };
            Ok((
                vec![NativeRule::Key {
                    key: (*key).to_string(),
                    pattern: pattern.to_string(),
                }],
                fit,
            ))
        }
    }
}

fn path_rule(
    agent: AgentSoftware,
    file: PermissionRuleFile,
    tool: &str,
    glob: &str,
) -> Translation {
    match file {
        PermissionRuleFile::ClaudeSettings => {
            let (key, covers) = path_rule_key(agent, tool)
                .ok_or_else(|| format!("no path rule spelling of `{tool}` is recorded"))?;
            let others: Vec<&str> = covers.iter().copied().filter(|t| *t != tool).collect();
            let fit = if others.is_empty() {
                Fit::Exact
            } else {
                Fit::Broader(format!(
                    "a `{key}(…)` path rule also governs {}",
                    others.join(", ")
                ))
            };
            Ok((vec![NativeRule::Text(format!("{key}({glob})"))], fit))
        }
        PermissionRuleFile::CopilotFlags => copilot_path_rule(tool, glob),
        _ => Err(format!("{}'s path rules are not recorded", agent.cli_arg())),
    }
}

fn mcp_rule(
    agent: AgentSoftware,
    file: PermissionRuleFile,
    server: &str,
    tool: Option<&str>,
) -> Translation {
    match file {
        PermissionRuleFile::ClaudeSettings => {
            let name = native_mcp_tool(agent, server, tool).map_err(str::to_string)?;
            Ok((vec![NativeRule::Text(name)], Fit::Exact))
        }
        _ => Err(format!("{}'s MCP rules are not recorded", agent.cli_arg())),
    }
}

/// Why a Copilot CLI rule kind other than the measured one is refused.
const COPILOT_UNMEASURED_RULE: &str = "only a Copilot CLI `read(**/<file name>)` deny was measured (1.0.105); other rule shapes \
     are not delivered";

/// A neutral path rule as Copilot CLI's `read(<glob>)` (`--deny-tool`).
/// Measured on 1.0.105: `read(**/secret.txt)` refused the `view` of
/// `notes/secret.txt` under `--allow-all-tools`. Only that shape, `**/`
/// followed by one literal file name, is delivered: Copilot CLI documents
/// that a relative path matches by trailing path components
/// (`copilot help permissions`), and how it reads other globs was not
/// measured, so any other glob, and a path rule on another tool (its
/// `write(…)` among them), is refused, a `deny` thus reported as a
/// weakening rather than delivered as something that may match less.
fn copilot_path_rule(tool: &str, glob: &str) -> Translation {
    let literal_name = glob.strip_prefix("**/").filter(|name| {
        !name.is_empty()
            && !name.chars().any(|c| {
                matches!(
                    c,
                    '/' | '\\' | '*' | '?' | '[' | ']' | '{' | '}' | '(' | ')'
                )
            })
    });
    match (tool, literal_name) {
        ("read", Some(name)) => Ok((
            vec![NativeRule::Text(format!("read(**/{name})"))],
            Fit::Exact,
        )),
        _ => Err(COPILOT_UNMEASURED_RULE.to_string()),
    }
}

/// Characters that may appear in a word of a Codex prefix rule: a word with
/// quoting, expansion or an operator would be split by the shell
/// differently from the text.
fn plain_shell_word(word: &str) -> bool {
    !word.is_empty()
        && word.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_' | '.' | '/' | '=' | ':' | '+' | ',' | '@' | '%')
        })
}

/// A neutral shell pattern as a Codex `prefix_rule` pattern: a rule matches
/// a command whose leading words are the pattern's (Codex 0.167.1).
///
/// - `git status` (no `*`): the prefix also matches `git status --short`:
///   broader.
/// - `git push *`: the prefix also matches a bare `git push`: broader.
/// - `git push*`: the prefix misses `git pushx` (a last word that only
///   begins with `push`): narrower.
/// - a `*` before the end, or a word with quoting or shell syntax: not
///   expressible.
pub fn codex_prefix(pattern: &str) -> Result<(Vec<String>, Fit), String> {
    let (head, fit) = if let Some(head) = pattern.strip_suffix(" *") {
        (
            head,
            Fit::Broader(format!("also `{}` with no further arguments", head.trim())),
        )
    } else if let Some(head) = pattern.strip_suffix('*') {
        (
            head,
            Fit::Narrower(format!(
                "a command whose last word only begins with `{}` (such as `{}x`)",
                head.split_whitespace().last().unwrap_or_default(),
                head.trim()
            )),
        )
    } else {
        (
            pattern,
            Fit::Broader(format!(
                "also `{}` followed by more arguments",
                pattern.trim()
            )),
        )
    };
    if head.contains('*') {
        return Err(
            "Codex's prefix rules cannot express a `*` before the end of a shell pattern"
                .to_string(),
        );
    }
    let words: Vec<String> = head.split_whitespace().map(str::to_string).collect();
    if words.is_empty() {
        return Err("the shell pattern has no command words for a Codex prefix rule".to_string());
    }
    if let Some(word) = words.iter().find(|word| !plain_shell_word(word)) {
        return Err(format!(
            "Codex's prefix rules match parsed words, and `{word}` holds quoting or shell syntax"
        ));
    }
    Ok((words, fit))
}

/// Escape regex syntax characters (JavaScript `RegExp`, no flags).
fn regex_escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '^'
                | '$'
                | '.'
                | '|'
                | '?'
                | '*'
                | '+'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '/'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A neutral shell pattern as a Gemini CLI `commandRegex`. Gemini matches it
/// against the call's arguments as JSON, after `"command":"`, unanchored at
/// the end, and checks each command of a compound command line (measured on
/// 0.68.0). A pattern ending in `*` becomes a prefix; one without `*` is
/// anchored at the JSON string's closing quote. A `*` before the end is
/// `.*`, which may run past the command into the call's other arguments:
/// broader. (Gemini refuses a regex with a quantified group, so the escaped
/// JSON string cannot be matched exactly.)
pub fn gemini_command_regex(pattern: &str) -> (String, Fit) {
    let (body, anchored) = match pattern.strip_suffix('*') {
        Some(head) => (head, false),
        None => (pattern, true),
    };
    let mut fit = Fit::Exact;
    let mut regex = String::new();
    for (index, part) in body.split('*').enumerate() {
        if index > 0 {
            regex.push_str(".*");
            fit = Fit::Broader(
                "a `*` before the end may also match text of the call's other arguments"
                    .to_string(),
            );
        }
        // The literal as it appears inside the JSON string.
        let json = serde_json::to_string(part).expect("a string serializes");
        let inner = json
            .strip_prefix('"')
            .and_then(|json| json.strip_suffix('"'))
            .unwrap_or_default();
        regex.push_str(&regex_escape(inner));
    }
    if anchored {
        regex.push('"');
    }
    (regex, fit)
}

// ---------------------------------------------------------------------------
// Rendering per form
// ---------------------------------------------------------------------------

/// The rules of one launch, by list, in configuration order.
#[derive(Default)]
struct Collected {
    allow: Vec<NativeRule>,
    ask: Vec<NativeRule>,
    deny: Vec<NativeRule>,
}

impl Collected {
    fn list_mut(&mut self, list: List) -> &mut Vec<NativeRule> {
        match list {
            List::Allow => &mut self.allow,
            List::Ask => &mut self.ask,
            List::Deny => &mut self.deny,
        }
    }

    fn lists(&self) -> [(List, &Vec<NativeRule>); 3] {
        [
            (List::Allow, &self.allow),
            (List::Ask, &self.ask),
            (List::Deny, &self.deny),
        ]
    }

    fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.ask.is_empty() && self.deny.is_empty()
    }
}

fn texts(rules: &[NativeRule]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for rule in rules {
        if let NativeRule::Text(text) = rule {
            if !out.contains(text) {
                out.push(text.clone());
            }
        }
    }
    out
}

/// Claude Code: `{"allow": […], "ask": […], "deny": […]}`.
fn render_claude(rules: &Collected) -> String {
    let mut object = serde_json::Map::new();
    for (list, native) in rules.lists() {
        let texts = texts(native);
        if !texts.is_empty() {
            object.insert(list.id().to_string(), serde_json::json!(texts));
        }
    }
    serde_json::Value::Object(object).to_string()
}

/// Codex: one `prefix_rule` per rule (Codex applies the most restrictive
/// decision of the rules that match).
pub fn render_codex(rules: &[(List, Vec<String>)]) -> String {
    let mut out = String::from(
        "# Agent Harbor agent-config permission rules for this session \
         (specs/Shared-Agent-Configuration/Permissions.md).\n",
    );
    for (list, words) in rules {
        let decision = match list {
            List::Allow => "allow",
            List::Ask => "prompt",
            List::Deny => "forbidden",
        };
        let pattern: Vec<String> = words
            .iter()
            .map(|word| serde_json::to_string(word).unwrap_or_default())
            .collect();
        out.push_str(&format!(
            "prefix_rule(pattern=[{}], decision=\"{decision}\")\n",
            pattern.join(", ")
        ));
    }
    out
}

/// A TOML basic string.
fn toml_string(text: &str) -> String {
    toml::Value::String(text.to_string()).to_string()
}

/// The priority of a Gemini CLI `deny` or `ask_user` rule: the highest a
/// policy file may give (Gemini CLI 0.68.0 `policy/toml-loader.ts` refuses
/// a priority outside `[0, 999]`, "to prevent tier overflow"). Every
/// `--policy` file is in the user tier, whose rules rank at `4 +
/// priority/1000` (`policy/config.ts`, `USER_POLICY_TIER = 4`), above the
/// settings-derived user-tier rules (`4.1` to `4.9`) and every lower tier.
/// The policy engine sorts its rules by that number with a stable sort and
/// takes the first that matches (`policy/policy-engine.ts`), so a tie goes
/// to the file loaded first: the session's `deny` and `ask` file is named
/// before the user's own policies, and a user rule at 999 cannot outrank it
/// (measured on nixos-ci-bare-003, the plan's SAC-M6 Implementation
/// Details). Only the admin tier ranks higher ([`gemini_native_override`]).
pub const GEMINI_NARROWING_PRIORITY: u32 = 999;

/// The priority of a Gemini CLI `allow` rule: the lowest, in a file named
/// after the user's own policies, so every user-tier `deny` or `ask_user`
/// (a policy file's at any priority, ties going to the file loaded first,
/// and the settings-derived ones above `4.0`) outranks it: a native deny or
/// ask beats an Agent Harbor allow (`Permissions.md`: deny, then ask, then
/// allow).
pub const GEMINI_ALLOW_PRIORITY: u32 = 0;

/// Gemini CLI: a policy file of `[[rule]]`s, in the order given. `deny` and
/// `ask_user` rules take [`GEMINI_NARROWING_PRIORITY`], so the caller lists
/// `deny` before `ask` (the tie goes to the earlier rule), and `allow` rules
/// take [`GEMINI_ALLOW_PRIORITY`] in a file of their own.
pub fn render_gemini(rules: &[(List, String, Option<String>)]) -> String {
    let mut out = String::from(
        "# Agent Harbor agent-config permission rules for this session \
         (specs/Shared-Agent-Configuration/Permissions.md).\n",
    );
    for (list, tool, regex) in rules {
        let (decision, priority) = match list {
            List::Allow => ("allow", GEMINI_ALLOW_PRIORITY),
            List::Ask => ("ask_user", GEMINI_NARROWING_PRIORITY),
            List::Deny => ("deny", GEMINI_NARROWING_PRIORITY),
        };
        out.push_str("\n[[rule]]\n");
        out.push_str(&format!("toolName = {}\n", toml_string(tool)));
        if let Some(regex) = regex {
            out.push_str(&format!("commandRegex = {}\n", toml_string(regex)));
        }
        out.push_str(&format!(
            "decision = \"{decision}\"\npriority = {priority}\n"
        ));
    }
    out
}

/// OpenCode: the `permission` object. The last matching rule decides, so the
/// mode's catch-all comes first, then `allow`, `ask` and `deny` rules; a key
/// with only a catch-all is a plain action.
fn render_opencode(mode: Option<&str>, rules: &Collected) -> String {
    let mut keys: Vec<(String, Vec<(String, &'static str)>)> = Vec::new();
    if let Some(mode) = mode {
        keys.push(("*".to_string(), vec![("*".to_string(), mode_action(mode))]));
    }
    for (list, native) in rules.lists() {
        let action = list_action(list);
        for rule in native {
            let NativeRule::Key { key, pattern } = rule else {
                continue;
            };
            let index = match keys.iter().position(|(name, _)| name == key) {
                Some(index) => index,
                None => {
                    keys.push((key.clone(), Vec::new()));
                    keys.len() - 1
                }
            };
            let entry = &mut keys[index].1;
            // A pattern named again by a stronger list moves to the end.
            entry.retain(|(existing, _)| existing != pattern);
            entry.push((pattern.clone(), action));
        }
    }
    let quote = |text: &str| serde_json::to_string(text).unwrap_or_default();
    let members: Vec<String> = keys
        .iter()
        .map(|(key, entry)| match entry.as_slice() {
            [(pattern, action)] if pattern == "*" => format!("{}:{}", quote(key), quote(action)),
            _ => {
                let patterns: Vec<String> = entry
                    .iter()
                    .map(|(pattern, action)| format!("{}:{}", quote(pattern), quote(action)))
                    .collect();
                format!("{}:{{{}}}", quote(key), patterns.join(","))
            }
        })
        .collect();
    format!("{{{}}}", members.join(","))
}

fn list_action(list: List) -> &'static str {
    match list {
        List::Allow => "allow",
        List::Ask => "ask",
        List::Deny => "deny",
    }
}

fn mode_action(mode: &str) -> &'static str {
    if mode == "allow" { "allow" } else { "ask" }
}

// ---------------------------------------------------------------------------
// The approval mode
// ---------------------------------------------------------------------------

/// How a supported approval mode is delivered.
enum ModeDelivery {
    /// Launch arguments that replace the unattended flag.
    Arguments(Vec<String>),
    /// OpenCode's catch-all permission (`ask` or `allow`).
    OpenCodeCatchAll(&'static str),
}

/// The native spelling of `mode` in `agent`, for a mode the facet supports.
fn render_mode(agent: AgentSoftware, mode: ApprovalMode) -> Option<ModeDelivery> {
    let argument = |flag: &str, value: &str| {
        Some(ModeDelivery::Arguments(vec![
            flag.to_string(),
            value.to_string(),
        ]))
    };
    match agent {
        AgentSoftware::Claude => argument(
            "--permission-mode",
            match mode {
                ApprovalMode::Ask => "manual",
                ApprovalMode::AcceptEdits => "acceptEdits",
                ApprovalMode::Plan => "plan",
                ApprovalMode::Auto => "auto",
                ApprovalMode::NeverAsk => "bypassPermissions",
            },
        ),
        AgentSoftware::Gemini => argument(
            "--approval-mode",
            match mode {
                ApprovalMode::Ask => "default",
                ApprovalMode::AcceptEdits => "auto_edit",
                ApprovalMode::Plan => "plan",
                ApprovalMode::NeverAsk => "yolo",
                ApprovalMode::Auto => return None,
            },
        ),
        AgentSoftware::Opencode => match mode {
            ApprovalMode::Ask => Some(ModeDelivery::OpenCodeCatchAll("ask")),
            ApprovalMode::NeverAsk => Some(ModeDelivery::OpenCodeCatchAll("allow")),
            ApprovalMode::AcceptEdits | ApprovalMode::Plan | ApprovalMode::Auto => None,
        },
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// The emitter
// ---------------------------------------------------------------------------

/// The permissions emitter.
pub struct Permissions;

/// Rule-1 site of the Gemini CLI policy directory of `deny` and `ask` rules,
/// named by `--policy` before the user's own policies.
const GEMINI_POLICY_SITE: LaunchSite = LaunchSite {
    dir: "gemini-policies",
    inner: "",
    args: |dir| vec!["--policy".to_string(), dir.display().to_string()],
};

/// Rule-1 site of the Gemini CLI policy directory of `allow` rules, named by
/// `--policy` after the user's own policies (see [`GEMINI_ALLOW_PRIORITY`]).
const GEMINI_ALLOW_POLICY_SITE: LaunchSite = LaunchSite {
    dir: "gemini-allow-policies",
    inner: "",
    args: |dir| vec!["--policy".to_string(), dir.display().to_string()],
};

/// The Gemini CLI policy file's name in its directory.
pub const GEMINI_POLICY_FILE: &str = "agent-harbor.toml";

/// Codex reads a workspace's `.codex/rules/*.rules`; the file's name.
pub const CODEX_RULES_FILE: &str = "agent-harbor.rules";

fn support_detail(support: ConfigSupport) -> Result<Option<String>, String> {
    match support {
        ConfigSupport::Supported => Ok(None),
        ConfigSupport::Partial(loss) => Ok(Some(loss.to_string())),
        ConfigSupport::Unsupported(reason) => Err(reason.to_string()),
        ConfigSupport::Unverified(reason) => Err(format!("unverified: {reason}")),
    }
}

/// One rule's line, decided but not yet placed.
struct Decided {
    list: List,
    sourced: Sourced<String>,
    result: ReportResult,
    detail: String,
    weakening: bool,
    native: Vec<NativeRule>,
    /// For a tool removal that falls back to a bare `deny` rule (SAC-M11,
    /// `promoted_forms::deny_fallbacks`): the report line's key and name.
    /// `permissions.strict` governs only configured rules, not these.
    fallback: Option<(String, String)>,
}

impl Decided {
    /// Whether `permissions.strict` applies to this rule.
    fn strict_applies(&self, strict: bool) -> bool {
        strict && self.fallback.is_none()
    }
}

impl ConceptEmitter for Permissions {
    fn concept(&self) -> &'static str {
        "permission rules and approval modes"
    }

    fn plan(
        &self,
        inputs: &AgentConfigInputs<'_>,
        target: &TargetAgent,
        delivery: &mut DeliveryPlanner<'_>,
        report: &mut LaunchReport,
    ) {
        let permissions = &inputs.resolution.permissions;
        let strict = permissions.strict();
        let mut native = NativePermissions::default();
        let mut lines: Vec<ReportLine> = Vec::new();

        // The launcher's own posture (`LaunchFacts::launcher_approval`).
        let launcher = delivery.launch().launcher_approval_for(target.agent);
        let acp_stdio = delivery.launch().acp_stdio;

        // The approval mode first: it decides the posture the rules run under.
        let mut posture = launcher;
        let mut opencode_mode = None;
        if let Some(mode) = &permissions.approval_mode {
            let (line, delivered) = decide_mode(mode, target, launcher, acp_stdio);
            if let Some(delivered) = delivered {
                match delivered {
                    ModeDelivery::Arguments(args) => {
                        delivery.pass_arguments(args);
                        native.replaces_unattended_flag = true;
                    }
                    ModeDelivery::OpenCodeCatchAll(action) => opencode_mode = Some(action),
                }
                posture = if mode.value == ApprovalMode::NeverAsk {
                    LauncherApproval::Unattended
                } else {
                    LauncherApproval::AgentDefault
                };
            }
            lines.push(line);
        }

        // The rules.
        let mut decided = Vec::new();
        for (list, rules) in [
            (List::Allow, &permissions.allow),
            (List::Ask, &permissions.ask),
            (List::Deny, &permissions.deny),
        ] {
            for sourced in rules {
                decided.push(decide_rule(list, sourced, target, posture));
            }
        }
        // Tool removals the agent can take only as a bare `deny` rule
        // (SAC-M11, `Session-Settings.md` § Tools and shell): decided and
        // delivered exactly as a configured `deny` rule is, never wider.
        for fallback in super::promoted_forms::deny_fallbacks(inputs.resolution, target) {
            let sourced = Sourced {
                value: fallback.tool.clone(),
                layer: fallback.layer.clone(),
            };
            let mut rule = decide_rule(List::Deny, &sourced, target, posture);
            rule.fallback = Some((fallback.key, fallback.name));
            decided.push(rule);
        }

        // A native rule outside the launch can outrank a delivered one
        // (Gemini CLI's admin tier, OpenCode's merged order): `deny`, then
        // `ask`, then `allow` holds whichever layer a rule comes from.
        let file = rules_form(target);
        if !decided.is_empty() {
            let outranking = native_override(file, delivery.context(), delivery.launch());
            if !outranking.is_empty() {
                for rule in &mut decided {
                    apply_native_override(rule, &outranking);
                }
            }
        }

        // Render and place what is delivered.
        let mut collected = Collected::default();
        for rule in &decided {
            if rule.result.reached_agent() && !(rule.strict_applies(strict) && rule.weakening) {
                collected.list_mut(rule.list).extend(rule.native.iter().cloned());
            }
        }
        let placed = place_rules(
            target.agent,
            file,
            &collected,
            opencode_mode,
            delivery,
            &mut native,
        );
        for mut rule in decided {
            let delivered_here =
                rule.result.reached_agent() && !(rule.strict_applies(strict) && rule.weakening);
            if delivered_here && !rule.native.is_empty() {
                if let Err(reason) = &placed {
                    rule.result = ReportResult::Unsupported;
                    rule.detail = reason.clone();
                    rule.weakening = rule.list.narrows();
                }
            }
            lines.push(rule_line(rule, strict));
        }
        if opencode_mode.is_some() && placed.is_err() {
            if let Some(line) = lines.iter_mut().find(|line| line.key.ends_with("approval-mode")) {
                line.result = ReportResult::Unsupported;
                line.detail = placed.clone().err().unwrap_or_default();
            }
        }

        if let Some(value) = &permissions.strict {
            let facet = target.facet(PERMISSIONS_STRICT);
            let (result, detail) = match support_detail(facet.support) {
                Ok(_) => (
                    ReportResult::Delivered,
                    if value.value {
                        "Agent Harbor fails the launch when a deny or ask rule cannot be \
                         expressed in this agent"
                            .to_string()
                    } else {
                        "weakenings are reported, not refused".to_string()
                    },
                ),
                Err(reason) => (ReportResult::Unsupported, reason),
            };
            lines.push(ReportLine {
                key: "agent-config.permissions.strict".to_string(),
                kind: KIND.to_string(),
                name: format!("strict {}", value.value),
                result,
                detail,
                native_name: None,
                layer: value.layer.to_string(),
                required: false,
            });
        }

        if !native.is_empty() {
            delivery.set_permissions(native);
        }
        for line in lines {
            report.push(line);
        }
    }
}

/// The rules form the facet records for the target (the `deny` record's,
/// which every agent with rules has).
fn rules_form(target: &TargetAgent) -> Option<PermissionRuleFile> {
    [List::Deny, List::Ask, List::Allow].iter().find_map(|list| {
        match target.facet(list.facet_key()).native_form {
            Some(NativeForm::PermissionRules { file }) => Some(file),
            _ => None,
        }
    })
}

/// Place the collected rules in `file`'s form. `Err` is the reason nothing
/// could be placed (every rule it carried is then undelivered).
fn place_rules(
    agent: AgentSoftware,
    file: Option<PermissionRuleFile>,
    rules: &Collected,
    opencode_mode: Option<&'static str>,
    delivery: &mut DeliveryPlanner<'_>,
    native: &mut NativePermissions,
) -> Result<(), String> {
    let Some(file) = file else {
        return Ok(());
    };
    if rules.is_empty() && opencode_mode.is_none() {
        return Ok(());
    }
    // An ACP stdio launch's command takes only the flags the facet records
    // for it (SAC-M7, `session_settings::acp_accepts`): a form carried by
    // another flag cannot reach the agent there.
    if let Some(flag) = file_flag(file) {
        if delivery.launch().acp_stdio {
            super::session_settings::acp_accepts(agent, flag)?;
        }
    }
    match file {
        PermissionRuleFile::ClaudeSettings => {
            if !rules.is_empty() {
                native.settings.push(("permissions".to_string(), render_claude(rules)));
            }
            Ok(())
        }
        PermissionRuleFile::OpenCodePermission => {
            // The variable is one configuration layer whose last duplicate
            // member wins, so Agent Harbor's `permission` would replace an
            // inherited one and drop its rules ([`opencode_config_content`]
            // leaves such a variable alone).
            if let Some(inherited) = launch_var(delivery.launch(), OPENCODE_CONFIG_CONTENT) {
                if json_mentions_permission(&inherited) {
                    return Err(
                        "the launch's inherited `OPENCODE_CONFIG_CONTENT` has a `permission` of \
                         its own, which Agent Harbor's would replace (the variable is one \
                         configuration layer, its last duplicate member winning), dropping \
                         native rules"
                            .to_string(),
                    );
                }
            }
            native.settings.push((
                "permission".to_string(),
                render_opencode(opencode_mode, rules),
            ));
            Ok(())
        }
        PermissionRuleFile::CopilotFlags => {
            // Deny rules only: the facet records Copilot CLI's allow rules
            // unverified and its ask rules unsupported, so neither reaches
            // here.
            let mut args = Vec::new();
            for (list, native_rules) in rules.lists() {
                if list != List::Deny {
                    continue;
                }
                for text in texts(native_rules) {
                    args.push("--deny-tool".to_string());
                    args.push(text);
                }
            }
            delivery.pass_arguments(args);
            Ok(())
        }
        PermissionRuleFile::GrokFlags => {
            let mut args = Vec::new();
            for (list, native_rules) in rules.lists() {
                let flag = match list {
                    List::Allow => "--allow",
                    List::Deny => "--deny",
                    // The facet records no ask rule for Grok Build.
                    List::Ask => continue,
                };
                for text in texts(native_rules) {
                    args.push(flag.to_string());
                    args.push(text);
                }
            }
            delivery.pass_arguments(args);
            Ok(())
        }
        PermissionRuleFile::CodexPrefixRules => {
            let mut prefixes = Vec::new();
            for (list, native_rules) in rules.lists() {
                for rule in native_rules {
                    if let NativeRule::Prefix(words) = rule {
                        prefixes.push((list, words.clone()));
                    }
                }
            }
            // Rule 3 only: the managed home's `.codex/rules` is read by every
            // concurrent session of the agent.
            let sites = NativeSites {
                launch: None,
                home: None,
                workspace: Some(".codex/rules"),
            };
            delivery
                .place(
                    &sites,
                    std::path::Path::new(CODEX_RULES_FILE),
                    render_codex(&prefixes).into_bytes(),
                )
                .map(|_| ())
                .map_err(|not_placed| not_placed.reason())
        }
        PermissionRuleFile::GeminiPolicy => {
            let policies = |lists: &[List]| -> Vec<(List, String, Option<String>)> {
                let mut out = Vec::new();
                for list in lists {
                    let native_rules = match list {
                        List::Allow => &rules.allow,
                        List::Ask => &rules.ask,
                        List::Deny => &rules.deny,
                    };
                    for rule in native_rules {
                        if let NativeRule::Policy { tool, regex } = rule {
                            out.push((*list, tool.clone(), regex.clone()));
                        }
                    }
                }
                out
            };
            // `deny` before `ask`: both take the top priority, and the tie
            // goes to the earlier rule.
            let narrowing = policies(&[List::Deny, List::Ask]);
            let allow = policies(&[List::Allow]);
            // The order of the `--policy` arguments is the order Gemini
            // loads the files in, which decides ties of priority: the
            // session's `deny` and `ask` rules, the user's own policies, the
            // session's `allow` rules.
            place_gemini_policy(delivery, GEMINI_POLICY_SITE, &narrowing)?;
            // `--policy` replaces Gemini's user tier (its settings'
            // `policyPaths`, else `~/.gemini/policies`), so the user's own
            // policies are named again and stay in effect, in Gemini's own
            // order; what cannot be named again is reported
            // (`gemini_native_override`).
            let home = gemini_home(delivery.context(), delivery.launch());
            let workspace = delivery.context().workspace.clone();
            let launch = delivery.launch().clone();
            let var = |name: &str| launch_var(&launch, name);
            let user_tier =
                gemini_user_tier(Path::new(GEMINI_SYSTEM_CONFIG_DIR), &home, &workspace, &var);
            for path in user_tier.paths {
                delivery.pass_arguments(["--policy".to_string(), path.display().to_string()]);
            }
            place_gemini_policy(delivery, GEMINI_ALLOW_POLICY_SITE, &allow)
        }
    }
}

/// Place one Gemini CLI policy file of `rules` at `site` (nothing when there
/// are none); its `--policy` argument is added now, after those already
/// passed.
fn place_gemini_policy(
    delivery: &mut DeliveryPlanner<'_>,
    site: LaunchSite,
    rules: &[(List, String, Option<String>)],
) -> Result<(), String> {
    if rules.is_empty() {
        return Ok(());
    }
    let sites = NativeSites {
        launch: Some(site),
        home: None,
        workspace: None,
    };
    delivery
        .place(
            &sites,
            std::path::Path::new(GEMINI_POLICY_FILE),
            render_gemini(rules).into_bytes(),
        )
        .map(|_| ())
        .map_err(|not_placed| not_placed.reason())
}

/// The launch flag that carries `file`'s form to the agent, if one does:
/// Claude Code's process `--settings`, Grok Build's `--deny`, Copilot CLI's
/// `--deny-tool`, Gemini CLI's `--policy`. Codex's workspace file and OpenCode's variable ride none.
fn file_flag(file: PermissionRuleFile) -> Option<&'static str> {
    match file {
        PermissionRuleFile::ClaudeSettings => Some("--settings"),
        PermissionRuleFile::GrokFlags => Some("--deny"),
        PermissionRuleFile::CopilotFlags => Some("--deny-tool"),
        PermissionRuleFile::GeminiPolicy => Some("--policy"),
        PermissionRuleFile::CodexPrefixRules | PermissionRuleFile::OpenCodePermission => None,
    }
}

// ---------------------------------------------------------------------------
// Native rules outside the launch
// ---------------------------------------------------------------------------

/// `OPENCODE_CONFIG_CONTENT`, OpenCode's inline configuration layer.
pub const OPENCODE_CONFIG_CONTENT: &str = "OPENCODE_CONFIG_CONTENT";

/// The value of `name` in the agent's environment for this launch: the
/// launch's own variables ([`super::LaunchFacts::env`], the last entry
/// winning), else the one the agent inherits from `ah`. An empty value reads
/// as unset.
pub fn launch_var(launch: &super::LaunchFacts, name: &str) -> Option<String> {
    launch
        .env
        .iter()
        .rev()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var(name).ok())
        .filter(|value| !value.is_empty())
}

/// Whether the inline OpenCode configuration `text` has a top-level
/// `permission`. Text that is not JSON (OpenCode also reads comments)
/// counts when it mentions `permission` at all.
fn json_mentions_permission(text: &str) -> bool {
    match serde_json::from_str::<serde_json::Value>(text.trim()) {
        Ok(serde_json::Value::Object(map)) => map.contains_key("permission"),
        Ok(_) => false,
        Err(_) => text.contains("permission"),
    }
}

/// The home Gemini CLI reads its user files from: `GEMINI_CLI_HOME` when the
/// launch sets it (Gemini CLI 0.68.0 `utils/paths.ts` `homedir()`), else the
/// launch's home.
fn gemini_home(context: &DeliveryContext, launch: &super::LaunchFacts) -> PathBuf {
    launch_var(launch, "GEMINI_CLI_HOME").map(PathBuf::from).unwrap_or_else(|| {
        match &context.home {
            AgentHome::Managed(home) | AgentHome::Host(home) => home.clone(),
        }
    })
}

/// What the agent's own configuration, outside this launch, can do to the
/// rules Agent Harbor delivers. A delivered rule's line takes it into
/// account: `Permissions.md` evaluates deny, then ask, then allow in every
/// agent, whichever layer a rule comes from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeOverride {
    /// Why a native rule can outrank a delivered `deny` or `ask` (the line
    /// is then a weakening).
    pub narrowing: Option<String>,
    /// Why a delivered `allow` can outrank a native `deny` or `ask` (the
    /// allow is then refused: never wider).
    pub allow: Option<String>,
    /// Why a delivered `ask` can outrank a native `deny`, turning a refusal
    /// into a question (the ask is then refused, never wider, and is a
    /// weakening: the question it asked for is not delivered).
    pub ask: Option<String>,
}

impl NativeOverride {
    /// Whether nothing outranks anything.
    pub fn is_empty(&self) -> bool {
        self.narrowing.is_none() && self.allow.is_none() && self.ask.is_none()
    }
}

/// The [`NativeOverride`] of a launch whose rules take `file`'s form. Gemini
/// CLI and OpenCode rank or order Agent Harbor's rules together with the
/// agent's own, by priority or by position; Claude Code's settings lists and
/// Codex's prefix rules are evaluated by decision (a matching deny refuses
/// whatever else matches; Codex applies the most restrictive decision), so
/// they report nothing here. Grok Build's `--deny` was measured against no
/// rules of the user's own.
fn native_override(
    file: Option<PermissionRuleFile>,
    context: &DeliveryContext,
    launch: &super::LaunchFacts,
) -> NativeOverride {
    let var = |name: &str| launch_var(launch, name);
    match file {
        Some(PermissionRuleFile::GeminiPolicy) => gemini_native_override(
            Path::new(GEMINI_SYSTEM_CONFIG_DIR),
            &gemini_home(context, launch),
            &context.workspace,
            &var,
        ),
        Some(PermissionRuleFile::OpenCodePermission) => {
            let sources =
                opencode_native_permission_sources(&OpenCodeLocations::of(context, &var), &var);
            opencode_native_override(&sources)
        }
        _ => NativeOverride::default(),
    }
}

/// Gemini CLI's system configuration directory (0.68.0
/// `config/storage.ts` `getSystemConfigDir`): its `policies` are the admin
/// tier, and its `settings.json` is the system settings file.
pub const GEMINI_SYSTEM_CONFIG_DIR: &str = if cfg!(target_os = "macos") {
    "/Library/Application Support/GeminiCli"
} else if cfg!(windows) {
    "C:\\ProgramData\\gemini-cli"
} else {
    "/etc/gemini-cli"
};

/// Whether `dir` holds a file with extension `extension` whose text
/// satisfies `matches` (not recursive; an unreadable file counts, the
/// conservative reading).
fn dir_has_file(dir: &Path, extension: &str, matches: impl Fn(&str) -> bool) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        path.extension().is_some_and(|ext| ext == extension)
            && path.is_file()
            && std::fs::read(&path)
                .map(|bytes| matches(&String::from_utf8_lossy(&bytes)))
                .unwrap_or(true)
    })
}

/// Whether the file at `path` exists and its text contains `needle` (an
/// unreadable file counts, the conservative reading).
fn file_mentions(path: &Path, needle: &str) -> bool {
    path.is_file()
        && std::fs::read(path)
            .map(|bytes| String::from_utf8_lossy(&bytes).contains(needle))
            .unwrap_or(true)
}

/// Gemini CLI 0.68.0's system settings file and system defaults file
/// (`config/settings.ts` `getSystemSettingsPath`, honouring
/// `GEMINI_CLI_SYSTEM_SETTINGS_PATH`, and `getSystemDefaultsPath`, honouring
/// `GEMINI_CLI_SYSTEM_DEFAULTS_PATH`, else beside the system settings).
fn gemini_system_settings(
    system_config_dir: &Path,
    var: &dyn Fn(&str) -> Option<String>,
) -> (PathBuf, PathBuf) {
    let system_settings = var("GEMINI_CLI_SYSTEM_SETTINGS_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| system_config_dir.join("settings.json"));
    let system_defaults =
        var("GEMINI_CLI_SYSTEM_DEFAULTS_PATH").map(PathBuf::from).unwrap_or_else(|| {
            system_settings
                .parent()
                .unwrap_or(system_config_dir)
                .join("system-defaults.json")
        });
    (system_settings, system_defaults)
}

/// `text` without its `//` and `/* */` comments, strings left intact: what
/// Gemini CLI parses a settings file as (`JSON.parse(stripJsonComments(…))`
/// in `config/settings.ts`; trailing commas are not removed, so a file with
/// one fails there as here).
fn strip_json_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => {
                    if let Some(escaped) = chars.next() {
                        out.push(escaped);
                    }
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        let following = chars.peek().copied();
        match (c, following) {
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

/// A `policyPaths` entry resolved as Gemini CLI 0.68.0 resolves it
/// (`utils/resolvePath.ts`: a leading `%userprofile%` (any case) or `~` /
/// `~/` becomes Gemini's home, `GEMINI_CLI_HOME` or the launch's; then
/// `path.normalize`, and a relative path is read from the working
/// directory, the workspace).
fn gemini_resolve_path(raw: &str, home: &Path, workspace: &Path) -> PathBuf {
    const USERPROFILE: &str = "%userprofile%";
    let home_text = home.display().to_string();
    let expanded = if raw.len() >= USERPROFILE.len()
        && raw.is_char_boundary(USERPROFILE.len())
        && raw[..USERPROFILE.len()].eq_ignore_ascii_case(USERPROFILE)
    {
        format!("{home_text}{}", &raw[USERPROFILE.len()..])
    } else if raw == "~" || raw.starts_with("~/") {
        format!("{home_text}{}", &raw[1..])
    } else {
        raw.to_string()
    };
    let path = PathBuf::from(expanded);
    if path.is_absolute() {
        path
    } else {
        workspace.join(path)
    }
}

/// The user tier Gemini CLI loads when no `--policy` is passed
/// ([`gemini_user_tier`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GeminiUserTier {
    /// The directories and files to name with `--policy`, after the
    /// session's `deny` and `ask` file and before its `allow` file, in
    /// Gemini's own order.
    pub paths: Vec<PathBuf>,
    /// The settings whose `policyPaths` Agent Harbor cannot name for the
    /// launch, as the report names them: `--policy` drops them, so their
    /// rules are lost.
    pub unreproducible: Vec<String>,
}

/// Gemini CLI 0.68.0's user tier, which `--policy` replaces
/// (`config/config.ts`: `policyPaths: argv.policy ?? settings.policyPaths`;
/// `policy/config.ts` `getPolicyDirectories`: the user tier is
/// `policyPaths` when non-empty, else `~/.gemini/policies`, measured: a
/// `policyPaths` entry hides `~/.gemini/policies`). `settings.policyPaths`
/// is the union, in order and without repeats, of the system defaults, user,
/// workspace (only in a trusted folder) and system settings' lists
/// (`config/settings.ts` `mergeSettings`, `MergeStrategy.UNION`).
///
/// - The user's own settings file (`<home>/.gemini/settings.json`, `home`
///   honouring `GEMINI_CLI_HOME`) is read as Gemini reads it, and its
///   `policyPaths` are named again, resolved as Gemini resolves them.
/// - An entry Agent Harbor cannot reproduce exactly is not named: one with
///   a `$` (Gemini expands `$VAR` and `${VAR}` against an environment that
///   includes the project's `.env`), a `,` or surrounding space (`--policy`
///   values are split at commas and trimmed), or a list that is not
///   strings; nor a settings file Agent Harbor cannot parse that mentions
///   `policyPaths`.
/// - The workspace settings apply only in a trusted folder, which the
///   planner cannot know, and the system settings files only when Gemini
///   finds them secure; their `policyPaths` are not reproduced either.
///
/// Each unreproduced source is listed: a `deny` or `ask` is then a
/// weakening and an `allow` is refused ([`gemini_native_override`]). With no
/// `policyPaths` named, `~/.gemini/policies` is named when it exists.
pub fn gemini_user_tier(
    system_config_dir: &Path,
    home: &Path,
    workspace: &Path,
    var: &dyn Fn(&str) -> Option<String>,
) -> GeminiUserTier {
    let mut tier = GeminiUserTier::default();
    let user_settings = home.join(".gemini").join("settings.json");
    // `policyPaths`, case-sensitive, is not part of `adminPolicyPaths`.
    if file_mentions(&user_settings, "policyPaths") {
        let parsed = std::fs::read_to_string(&user_settings).ok().and_then(|text| {
            serde_json::from_str::<serde_json::Value>(&strip_json_comments(&text)).ok()
        });
        match parsed {
            Some(serde_json::Value::Object(settings)) => match settings.get("policyPaths") {
                None | Some(serde_json::Value::Null) => {}
                Some(serde_json::Value::Array(entries)) => {
                    for entry in entries {
                        match entry.as_str() {
                            Some(raw)
                                if !raw.is_empty()
                                    && !raw.contains('$')
                                    && !raw.contains(',')
                                    && raw.trim() == raw =>
                            {
                                let path = gemini_resolve_path(raw, home, workspace);
                                if !tier.paths.contains(&path) {
                                    tier.paths.push(path);
                                }
                            }
                            _ => tier.unreproducible.push(format!(
                                "the `policyPaths` entry {entry} of {}",
                                user_settings.display()
                            )),
                        }
                    }
                }
                Some(_) => tier
                    .unreproducible
                    .push(format!("the `policyPaths` of {}", user_settings.display())),
            },
            // Not a JSON object: Gemini reads no settings from it either,
            // but Agent Harbor cannot tell a comment form it misreads.
            _ => tier
                .unreproducible
                .push(format!("the `policyPaths` of {}", user_settings.display())),
        }
    }
    let (system_settings, system_defaults) = gemini_system_settings(system_config_dir, var);
    let workspace_settings = workspace.join(".gemini").join("settings.json");
    for (settings, why) in [
        (
            system_defaults,
            "a system file Gemini reads only when it is secure",
        ),
        (
            workspace_settings,
            "the workspace settings, read only in a trusted folder",
        ),
        (
            system_settings,
            "a system file Gemini reads only when it is secure",
        ),
    ] {
        if settings != user_settings && file_mentions(&settings, "policyPaths") {
            tier.unreproducible.push(format!(
                "the `policyPaths` of {} ({why})",
                settings.display()
            ));
        }
    }
    if tier.paths.is_empty() {
        let default = home.join(".gemini").join("policies");
        if default.is_dir() {
            tier.paths.push(default);
        }
    }
    tier
}

/// Gemini CLI 0.68.0. Every `--policy` file is in the user tier
/// (`policy/config.ts`: a user-provided path "that isn't already
/// categorized as ADMIN" is `USER_POLICY_TIER`), so the session's `deny`
/// and `ask` rules at [`GEMINI_NARROWING_PRIORITY`] outrank every rule of
/// the user tier and below, and only the admin tier (5) outranks them,
/// whatever its priority: the system `policies` directory, and the
/// `adminPolicyPaths` any settings file may name (`config/config.ts`:
/// `argv.adminPolicy ?? settings.adminPolicyPaths`, merged over the system
/// defaults, user, workspace and system settings), measured to override a
/// `deny` at 999 with an `allow` at 0. Where either may hold rules, a `deny`
/// or `ask` is a weakening. (Passing `--admin-policy` ourselves would not
/// help: it replaces the settings' `adminPolicyPaths`, dropping their
/// rules, and Gemini ignores it altogether when the system directory holds
/// policies.)
///
/// `--policy` also replaces the settings' `policyPaths`: the ones Agent
/// Harbor cannot name again ([`GeminiUserTier::unreproducible`]) are lost
/// to the launch, which would then run what they deny, so each `deny` and
/// `ask` is a weakening and each `allow` is refused.
///
/// The session's `allow` rules at [`GEMINI_ALLOW_PRIORITY`] rank below every
/// user-tier rule but above the workspace tier (3), the project's own
/// `.gemini/policies` loaded in a trusted folder, and the extension tier
/// (2), the `policies` of each extension installed in
/// `<home>/.gemini/extensions` (`cli/src/config/extension-manager.ts`; a
/// linked extension's from its source directory; extensions may not
/// contribute `allow` rules). Where they hold a `deny` or `ask_user` rule,
/// an `allow` could override it and is refused.
///
/// The session's `ask_user` rules at [`GEMINI_NARROWING_PRIORITY`] outrank
/// every user-tier `deny` too, and would turn it into a question: a `deny`
/// in the user's own policies named after them (the tie goes to the file
/// loaded first, and a lower priority loses), a settings-derived one
/// (`tools.exclude` at 4.4, `mcp.excluded` at 4.9; `policy/config.ts`), a
/// project or extension policy's. Where one may be held, each `ask` is
/// refused (never wider), a weakening.
///
/// `system_config_dir` is [`GEMINI_SYSTEM_CONFIG_DIR`] outside tests;
/// `home` is the home Gemini reads its user files from.
pub fn gemini_native_override(
    system_config_dir: &Path,
    home: &Path,
    workspace: &Path,
    var: &dyn Fn(&str) -> Option<String>,
) -> NativeOverride {
    let mut admin = Vec::new();
    let system_policies = system_config_dir.join("policies");
    if dir_has_file(&system_policies, "toml", |_| true) {
        admin.push(format!(
            "the system policies in {}",
            system_policies.display()
        ));
    }
    let (system_settings, system_defaults) = gemini_system_settings(system_config_dir, var);
    for settings in [
        system_defaults,
        home.join(".gemini").join("settings.json"),
        workspace.join(".gemini").join("settings.json"),
        system_settings,
    ] {
        if file_mentions(&settings, "adminPolicyPaths") {
            admin.push(format!("the `adminPolicyPaths` of {}", settings.display()));
        }
    }
    let unreproducible = gemini_user_tier(system_config_dir, home, workspace, var).unreproducible;
    let mut narrowing = Vec::new();
    if !admin.is_empty() {
        narrowing.push(format!(
            "Gemini CLI ranks admin-tier policies above every `--policy` rule whatever their \
             priority, and {} can hold them",
            admin.join(" and ")
        ));
    }
    let dropped = (!unreproducible.is_empty()).then(|| {
        format!(
            "`--policy` replaces Gemini CLI's settings `policyPaths`, and Agent Harbor cannot \
             name {} again for the launch, so a native rule there is dropped",
            unreproducible.join(" or ")
        )
    });
    narrowing.extend(dropped.clone());

    // The policies ranked below a `--policy` allow: the project's
    // (`config/storage.ts` `getWorkspacePoliciesDir`; a workspace that is
    // the home itself is not loaded as a workspace, `isWorkspaceHomeDir`,
    // and the user's own policies there are named before the allow file)
    // and the extensions'.
    let workspace_policies = workspace.join(".gemini").join("policies");
    let is_home = workspace.join(".gemini") == home.join(".gemini");
    let mut lower_tiers = gemini_extension_policies(home);
    if !is_home {
        lower_tiers.insert(0, workspace_policies);
    }
    let mut allow = Vec::new();
    for dir in &lower_tiers {
        if dir_has_file(dir, "toml", |text| {
            text.contains("deny") || text.contains("ask_user")
        }) {
            allow.push(format!(
                "Gemini CLI ranks a `--policy` allow (user tier) above the policies in {}, \
                 which hold a deny or ask_user rule it could override",
                dir.display()
            ));
        }
    }
    allow.extend(dropped);

    // Every native `deny` below the session's `ask_user` rules at the top
    // of the user tier: the user's own policies named again, the settings'
    // `tools.exclude` and `mcp.excluded` (and the legacy `excludeTools`),
    // and the lower tiers' policies.
    let mut denying = Vec::new();
    for path in gemini_user_tier(system_config_dir, home, workspace, var).paths {
        let holds_deny = if path.is_dir() {
            dir_has_file(&path, "toml", |text| text.contains("deny"))
        } else {
            file_mentions(&path, "deny")
        };
        if holds_deny {
            denying.push(format!("the user's own policies in {}", path.display()));
        }
    }
    let (system_settings, system_defaults) = gemini_system_settings(system_config_dir, var);
    for settings in [
        system_defaults,
        home.join(".gemini").join("settings.json"),
        workspace.join(".gemini").join("settings.json"),
        system_settings,
    ] {
        // `exclude` is part of `excluded` and `excludeTools`.
        if file_mentions(&settings, "exclude") {
            denying.push(format!("the excluded tools of {}", settings.display()));
        }
    }
    for dir in &lower_tiers {
        if dir_has_file(dir, "toml", |text| text.contains("deny")) {
            denying.push(format!("the policies in {}", dir.display()));
        }
    }
    denying.dedup();
    NativeOverride {
        narrowing: (!narrowing.is_empty()).then(|| narrowing.join("; ")),
        allow: (!allow.is_empty()).then(|| format!("{}; never wider", allow.join("; "))),
        ask: (!denying.is_empty()).then(|| {
            format!(
                "Gemini CLI ranks a `--policy` ask_user rule at the top of the user tier above \
                 a native deny in {}, which it would turn into a question; never wider",
                denying.join(", ")
            )
        }),
    }
}

/// The `policies` directories of the extensions Gemini CLI 0.68.0 loads
/// from `<home>/.gemini/extensions` (`cli/src/config/extension-manager.ts`
/// `loadExtensions` and `_buildExtension`): each extension directory's, or,
/// for one installed as a link (`.gemini-extension-install.json`
/// `"type": "link"`), its `source` directory's. An install record that
/// cannot be read is taken to be a link nowhere, so only the directory's
/// own policies count (Gemini skips such an extension).
fn gemini_extension_policies(home: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(home.join(".gemini").join("extensions")) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .map(|extension| {
            let linked = std::fs::read_to_string(extension.join(".gemini-extension-install.json"))
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .filter(|record| record.get("type").and_then(|t| t.as_str()) == Some("link"))
                .and_then(|record| {
                    record.get("source").and_then(|s| s.as_str()).map(PathBuf::from)
                });
            linked.unwrap_or(extension).join("policies")
        })
        .collect();
    dirs.sort();
    dirs
}

/// Where OpenCode reads its configuration for a launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenCodeLocations {
    /// Its home (`Global.Path.home`: `OPENCODE_TEST_HOME`, else `$HOME`).
    pub home: PathBuf,
    /// `$XDG_CONFIG_HOME/opencode`.
    pub config: PathBuf,
    /// `$XDG_DATA_HOME/opencode`.
    pub data: PathBuf,
    /// The directory the agent runs in.
    pub workspace: PathBuf,
    /// The managed (administrator's) configuration directory
    /// (`OPENCODE_TEST_MANAGED_CONFIG_DIR`, else the platform's).
    pub managed: PathBuf,
}

impl OpenCodeLocations {
    /// The locations of a launch: a managed home has the adapter's `HOME`
    /// and `XDG_*` (`opencode.rs`, the isolated-home launch), the caller's
    /// own home the inherited ones.
    pub fn of(context: &DeliveryContext, var: &dyn Fn(&str) -> Option<String>) -> Self {
        let (home, config, data) = match &context.home {
            AgentHome::Managed(home) => (
                home.clone(),
                home.join(".config"),
                home.join(".local").join("share"),
            ),
            AgentHome::Host(home) => (
                home.clone(),
                var("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config")),
                var("XDG_DATA_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".local").join("share")),
            ),
        };
        Self {
            home: var("OPENCODE_TEST_HOME").map(PathBuf::from).unwrap_or(home),
            config: config.join("opencode"),
            data: data.join("opencode"),
            workspace: context.workspace.clone(),
            managed: var("OPENCODE_TEST_MANAGED_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(OPENCODE_MANAGED_CONFIG_DIR)),
        }
    }
}

/// OpenCode 1.19.5's managed configuration directory (`Lt()` in its config
/// module), read after `OPENCODE_CONFIG_CONTENT`.
const OPENCODE_MANAGED_CONFIG_DIR: &str = if cfg!(target_os = "macos") {
    "/Library/Application Support/opencode"
} else if cfg!(windows) {
    "C:\\ProgramData\\opencode"
} else {
    "/etc/opencode"
};

/// The Markdown agent and mode files of an OpenCode configuration
/// directory whose text mentions `permission` (`{agent,agents}/**/*.md`,
/// `{mode,modes}/*.md`: their front matter may carry an agent's own
/// `permission`).
fn opencode_markdown_permissions(dir: &Path, sources: &mut Vec<String>) {
    fn walk(dir: &Path, depth: usize, recursive: bool, sources: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if recursive && depth < 16 {
                    walk(&path, depth + 1, recursive, sources);
                }
            } else if path.extension().is_some_and(|ext| ext == "md")
                && file_mentions(&path, "permission")
            {
                sources.push(path.display().to_string());
            }
        }
    }
    for (sub, recursive) in [
        ("agent", true),
        ("agents", true),
        ("mode", false),
        ("modes", false),
    ] {
        walk(&dir.join(sub), 0, recursive, sources);
    }
}

/// Whether OpenCode reads `value` of a boolean flag variable as set.
fn opencode_flag(value: Option<String>) -> bool {
    value.is_some_and(|value| {
        let value = value.trim().to_ascii_lowercase();
        value == "true" || value == "1"
    })
}

/// Every place a native OpenCode `permission` can come from in a launch at
/// `at`, in the order OpenCode 1.19.5 reads them (`Config.loadInstanceState`
/// in its config module), as the report names them. Files count when their
/// text mentions `permission` at all (a conservative reading: no JSONC
/// parser decides it), and the remote layers when they are configured:
///
/// - the global `config.json`, `opencode.json`, `opencode.jsonc` and legacy
///   `config` of `$XDG_CONFIG_HOME/opencode`, and the file `OPENCODE_CONFIG`
///   names;
/// - unless `OPENCODE_DISABLE_PROJECT_CONFIG`, the project's
///   `opencode.json(c)` and `.opencode/opencode.json(c)` from the workspace
///   up to its git worktree (`ConfigPaths.projectFiles` and `.directories`);
///   `~/.opencode` and `OPENCODE_CONFIG_DIR`; and the Markdown agents and
///   modes of those directories and the global one;
/// - a well-known remote configuration (an `auth.json` entry of type
///   `wellknown`), fetched first;
/// - after `OPENCODE_CONFIG_CONTENT`: the console organisation's
///   configuration of the active account (`account_state.active_org_id` in
///   `opencode.db`), the managed directory's `opencode.json(c)`, and the
///   `OPENCODE_PERMISSION` variable.
///
/// The launch's inherited `OPENCODE_CONFIG_CONTENT` is not one of them: a
/// `permission` there is refused outright (see `place_rules`).
pub fn opencode_native_permission_sources(
    at: &OpenCodeLocations,
    var: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    let mut sources = Vec::new();
    let check = |path: PathBuf, sources: &mut Vec<String>| {
        if file_mentions(&path, "permission") {
            sources.push(path.display().to_string());
        }
    };
    // Remote, read first.
    let auth = at.data.join("auth.json");
    if file_mentions(&auth, "wellknown")
        || var("OPENCODE_AUTH_CONTENT").is_some_and(|text| text.contains("wellknown"))
    {
        sources.push(format!(
            "a well-known remote configuration ({})",
            auth.display()
        ));
    }
    // Global.
    for name in ["config.json", "opencode.json", "opencode.jsonc", "config"] {
        check(at.config.join(name), &mut sources);
    }
    if let Some(custom) = var("OPENCODE_CONFIG") {
        check(PathBuf::from(custom), &mut sources);
    }
    // Project files and directories, from the workspace up to its worktree.
    let mut dot_dirs = vec![at.config.clone()];
    if !opencode_flag(var("OPENCODE_DISABLE_PROJECT_CONFIG")) {
        let mut dir = Some(at.workspace.as_path());
        while let Some(current) = dir {
            for name in ["opencode.json", "opencode.jsonc"] {
                check(current.join(name), &mut sources);
            }
            dot_dirs.push(current.join(".opencode"));
            if current.join(".git").exists() {
                break;
            }
            dir = current.parent();
        }
    }
    dot_dirs.push(at.home.join(".opencode"));
    if let Some(dir) = var("OPENCODE_CONFIG_DIR") {
        dot_dirs.push(PathBuf::from(dir));
    }
    for (index, dir) in dot_dirs.iter().enumerate() {
        // The global directory's `opencode.json(c)` is checked above.
        if index > 0 {
            for name in ["opencode.json", "opencode.jsonc"] {
                check(dir.join(name), &mut sources);
            }
        }
        opencode_markdown_permissions(dir, &mut sources);
    }
    // Read after `OPENCODE_CONFIG_CONTENT`.
    if opencode_active_org(&at.data.join("opencode.db")) {
        sources.push(format!(
            "the console organisation's configuration of the active account ({})",
            at.data.join("opencode.db").display()
        ));
    }
    for name in ["opencode.json", "opencode.jsonc"] {
        check(at.managed.join(name), &mut sources);
    }
    if var("OPENCODE_PERMISSION").is_some() {
        sources.push("the `OPENCODE_PERMISSION` variable".to_string());
    }
    sources.dedup();
    sources
}

/// Whether OpenCode's database at `db` records an active console
/// organisation, whose configuration OpenCode fetches and merges after
/// `OPENCODE_CONFIG_CONTENT`. A database that exists but cannot be read
/// counts (the conservative reading); one without the table does not.
fn opencode_active_org(db: &Path) -> bool {
    if !db.is_file() {
        return false;
    }
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(connection) = rusqlite::Connection::open_with_flags(db, flags) else {
        return true;
    };
    let _ = connection.busy_timeout(std::time::Duration::from_millis(500));
    match connection.query_row(
        "SELECT COUNT(*) FROM account_state WHERE active_org_id IS NOT NULL",
        [],
        |row| row.get::<_, i64>(0),
    ) {
        Ok(count) => count > 0,
        Err(error) => !error.to_string().contains("no such table"),
    }
}

/// OpenCode 1.19.5 deep-merges each configuration layer's `permission`
/// (remeda `mergeDeep`: a key keeps the place the first layer that has it
/// gave it, a later layer's value replacing the earlier in place), appends
/// each agent's own `permission` after it, flattens the result in key order
/// and lets the last matching rule decide (`Permission.evaluate`'s
/// `findLast`). So with any native `permission` source, a native rule can
/// come after a delivered one: a `deny` or `ask` can be overridden (a
/// weakening; measured: a native top-level `"*": "allow"` after the user's
/// `bash` overrides a delivered `bash` deny), and an `allow` can override a
/// native `deny` or `ask` (refused; measured: re-emitting the native deny
/// after the allow does not help, as the key keeps its first place), and an
/// `ask` can override a native `deny` the same way, turning it into a
/// question (refused, and a weakening).
pub fn opencode_native_override(sources: &[String]) -> NativeOverride {
    if sources.is_empty() {
        return NativeOverride::default();
    }
    let sources = sources.join(", ");
    NativeOverride {
        narrowing: Some(format!(
            "OpenCode merges each layer's `permission` by key, a key keeping its first layer's \
             place, appends each agent's own, and lets the last matching rule decide, so a \
             native rule in {sources} can come after this one and override it"
        )),
        allow: Some(format!(
            "OpenCode merges each layer's `permission` by key, a key keeping its first layer's \
             place, and lets the last matching rule decide, so this allow can come after a \
             native deny or ask in {sources} and override it; never wider"
        )),
        ask: Some(format!(
            "OpenCode merges each layer's `permission` by key, a key keeping its first layer's \
             place, and lets the last matching rule decide, so this ask can come after a \
             native deny in {sources} and turn it into a question; never wider"
        )),
    }
}

/// Apply `native` to a decided rule that reaches the agent with native
/// rules: an `allow` that can override a native `deny` or `ask` is refused,
/// an `ask` that can override a native `deny` is refused and a weakening,
/// and a `deny` or `ask` that can be overridden is a weakening.
fn apply_native_override(rule: &mut Decided, native: &NativeOverride) {
    if !rule.result.reached_agent() || rule.native.is_empty() {
        return;
    }
    if rule.list == List::Ask {
        if let Some(reason) = &native.ask {
            rule.result = ReportResult::Unsupported;
            rule.weakening = true;
            rule.detail = reason.clone();
            rule.native.clear();
            return;
        }
    }
    let reason = if rule.list.narrows() {
        native.narrowing.as_ref()
    } else {
        native.allow.as_ref()
    };
    let Some(reason) = reason else {
        return;
    };
    if rule.list.narrows() {
        rule.weakening = true;
        if rule.result == ReportResult::Delivered {
            rule.result = ReportResult::Partial;
        }
        rule.detail = if rule.detail.is_empty() {
            reason.clone()
        } else {
            format!("{}; {reason}", rule.detail)
        };
    } else {
        rule.result = ReportResult::Unsupported;
        rule.detail = reason.clone();
        rule.native.clear();
    }
}

/// Decide the approval mode under the launcher's posture `launcher`: its
/// report line, and how it is delivered when it is.
fn decide_mode(
    mode: &Sourced<ApprovalMode>,
    target: &TargetAgent,
    launcher: LauncherApproval,
    acp_stdio: bool,
) -> (ReportLine, Option<ModeDelivery>) {
    let id = mode.value.id();
    let mut line = ReportLine {
        key: "agent-config.permissions.approval-mode".to_string(),
        kind: KIND.to_string(),
        name: format!("approval-mode {id}"),
        result: ReportResult::Unsupported,
        detail: String::new(),
        native_name: None,
        layer: mode.layer.to_string(),
        required: false,
    };
    let stays = match launcher {
        LauncherApproval::Unattended => format!(
            "the launcher's {} stays in effect",
            unattended_flag(target.agent)
        ),
        LauncherApproval::AgentDefault => {
            "the agent's own default mode stays in effect".to_string()
        }
        LauncherApproval::ToolAllowList => String::new(),
    };
    if launcher == LauncherApproval::ToolAllowList {
        line.result = ReportResult::Ignored;
        line.detail = "the launch's tool allow-list decides every call: it runs the listed tools \
                       and refuses the rest"
            .to_string();
        return (line, None);
    }
    let facet: ConfigFacet = target.facet(PERMISSIONS_APPROVAL_MODE);
    let support = support_detail(facet.support).and_then(|loss| {
        support_detail(facet.feature(id)).map(|feature_loss| feature_loss.or(loss))
    });
    let loss = match support {
        Ok(loss) => loss,
        Err(reason) => {
            line.detail = format!("{reason}; {stays}");
            return (line, None);
        }
    };
    let Some(delivery) = render_mode(target.agent, mode.value) else {
        line.detail = format!(
            "Agent Harbor has no spelling of this mode for {}; {stays}",
            target.agent.cli_arg()
        );
        return (line, None);
    };
    // An ACP stdio launch's command takes only the flags the facet records
    // for it (SAC-M7).
    if let ModeDelivery::Arguments(args) = &delivery {
        if let (true, Some(flag)) = (acp_stdio, args.first()) {
            if let Err(reason) = super::session_settings::acp_accepts(target.agent, flag) {
                line.detail = format!("{reason}; {stays}");
                return (line, None);
            }
        }
    }
    line.result = if loss.is_some() {
        ReportResult::Partial
    } else {
        ReportResult::Delivered
    };
    let mut detail = Vec::new();
    match &delivery {
        ModeDelivery::Arguments(args) => {
            line.native_name = Some(args.join(" "));
            if launcher == LauncherApproval::Unattended {
                detail.push(format!(
                    "replaces the launcher's {}",
                    unattended_flag(target.agent)
                ));
            }
        }
        ModeDelivery::OpenCodeCatchAll(action) => {
            line.native_name = Some(format!("permission \"*\": {action}"));
        }
    }
    detail.extend(loss);
    line.detail = detail.join("; ");
    (line, Some(delivery))
}

/// Decide one rule for `target` under `posture`.
fn decide_rule(
    list: List,
    sourced: &Sourced<String>,
    target: &TargetAgent,
    posture: LauncherApproval,
) -> Decided {
    let mut decided = Decided {
        list,
        sourced: sourced.clone(),
        result: ReportResult::Unsupported,
        detail: String::new(),
        weakening: false,
        native: Vec::new(),
        fallback: None,
    };
    let refuse = |mut decided: Decided, reason: String| {
        decided.weakening = list.narrows();
        decided.result = ReportResult::Unsupported;
        decided.detail = reason;
        decided
    };
    if list == List::Allow && posture == LauncherApproval::ToolAllowList {
        decided.result = ReportResult::Ignored;
        decided.detail = "the launch's tool allow-list decides which calls run; an allow rule \
                          would widen it"
            .to_string();
        return decided;
    }
    let rule = match parse_permission_rule(&sourced.value) {
        Ok(rule) => rule,
        Err(problem) => return refuse(decided, problem),
    };
    let facet = target.facet(list.facet_key());
    let mut losses = Vec::new();
    match support_detail(facet.support) {
        Ok(loss) => losses.extend(loss),
        Err(reason) => return refuse(decided, reason),
    }
    let Some(NativeForm::PermissionRules { file }) = facet.native_form else {
        return refuse(
            decided,
            "the capability model records no native rule form for this agent version".to_string(),
        );
    };
    let feature = rule_feature(&rule);
    match support_detail(facet.feature(feature)) {
        Ok(loss) => losses.extend(loss),
        Err(reason) => return refuse(decided, format!("{feature} rules: {reason}")),
    }
    let (native, fit) = match translate(target.agent, file, &rule) {
        Ok(translated) => translated,
        Err(reason) => return refuse(decided, reason),
    };
    // The launcher's unattended flag, where it is in effect.
    let mut fit = fit;
    if posture == LauncherApproval::Unattended && list.narrows() {
        match facet.feature(RULE_UNDER_UNATTENDED) {
            ConfigSupport::Supported => {}
            ConfigSupport::Partial(loss) => losses.push(loss.to_string()),
            ConfigSupport::Unsupported(reason) | ConfigSupport::Unverified(reason) => {
                fit = fit.and(Fit::Narrower(format!(
                    "the launcher's {} overrides it ({reason})",
                    unattended_flag(target.agent)
                )));
            }
        }
    }
    let shown: Vec<String> = native.iter().map(NativeRule::describe).collect();
    decided.native = native;
    decided.result = ReportResult::Delivered;
    if shown.is_empty() {
        losses.push("the agent has no such tool, so there is nothing to govern".to_string());
    }
    match fit {
        Fit::Exact => {}
        Fit::Broader(what) if list == List::Allow => {
            return refuse(
                decided,
                format!("the native rule would allow more than requested ({what}); never wider"),
            );
        }
        Fit::Broader(what) => losses.push(format!("the native rule also matches more: {what}")),
        Fit::Narrower(what) if list.narrows() => {
            decided.weakening = true;
            losses.push(format!("the native rule misses {what}"));
        }
        Fit::Narrower(what) => losses.push(format!("the native rule misses {what}")),
    }
    if !losses.is_empty() && decided.result == ReportResult::Delivered {
        decided.result = ReportResult::Partial;
    }
    decided.detail = if shown.is_empty() {
        losses.join("; ")
    } else if losses.is_empty() {
        shown.join(", ")
    } else {
        format!("{}; {}", shown.join(", "), losses.join("; "))
    };
    decided
}

/// The report line of a decided rule. A weakening is marked, and under
/// `strict` a `deny` or `ask` line is `required`, a weakening one
/// `unsupported`, so the launch fails before the agent starts.
fn rule_line(rule: Decided, strict: bool) -> ReportLine {
    if let Some((key, name)) = rule.fallback.clone() {
        return fallback_line(rule, key, name);
    }
    let mut result = rule.result;
    let mut detail = rule.detail;
    if rule.weakening {
        detail = format!("{WEAKENING}{detail}");
        if strict {
            result = ReportResult::Unsupported;
            detail = format!("{detail} (strict: the launch fails)");
        }
    }
    ReportLine {
        key: format!("agent-config.permissions.{}", rule.list.id()),
        kind: KIND.to_string(),
        name: format!("{} {}", rule.list.id(), rule.sourced.value),
        result,
        detail,
        native_name: None,
        layer: rule.sourced.layer.to_string(),
        required: strict && rule.list.narrows(),
    }
}

/// The report line of a tool removal delivered as a bare `deny` rule: at
/// best `partial` (the tool stays offered and its calls are refused), and,
/// like a `deny` rule, a weakening when the agent enforces it less than
/// asked.
fn fallback_line(rule: Decided, key: String, name: String) -> ReportLine {
    const OFFERED: &str = "offered, refused: a bare `deny` rule";
    let (result, detail) = match rule.result {
        ReportResult::Delivered | ReportResult::Partial => (
            ReportResult::Partial,
            if rule.weakening {
                format!(
                    "{OFFERED} {}; {WEAKENING}{}",
                    rule.sourced.value, rule.detail
                )
            } else {
                format!("{OFFERED} {}: {}", rule.sourced.value, rule.detail)
            },
        ),
        other => (
            other,
            format!(
                "{}the bare `deny` rule {} the removal falls back to: {}",
                if rule.weakening { WEAKENING } else { "" },
                rule.sourced.value,
                rule.detail
            ),
        ),
    };
    ReportLine {
        key,
        kind: "setting".to_string(),
        name,
        result,
        detail,
        native_name: None,
        layer: rule.sourced.layer.to_string(),
        required: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_prefixes_say_how_they_fit() {
        assert_eq!(
            codex_prefix("git push*").unwrap().0,
            vec!["git".to_string(), "push".to_string()]
        );
        assert!(matches!(
            codex_prefix("git push*").unwrap().1,
            Fit::Narrower(_)
        ));
        assert!(matches!(
            codex_prefix("git push *").unwrap().1,
            Fit::Broader(_)
        ));
        assert!(matches!(
            codex_prefix("git status").unwrap().1,
            Fit::Broader(_)
        ));
        assert!(codex_prefix("git * --force").is_err());
        assert!(codex_prefix("echo 'a b'").is_err());
        assert!(codex_prefix("*").is_err());
    }

    #[test]
    fn gemini_regexes_match_the_json_string() {
        assert_eq!(
            gemini_command_regex("git push*"),
            ("git push".to_string(), Fit::Exact)
        );
        assert_eq!(
            gemini_command_regex("touch m1"),
            ("touch m1\"".to_string(), Fit::Exact)
        );
        let (regex, fit) = gemini_command_regex("rm -rf *.tmp");
        assert_eq!(regex, "rm -rf .*\\.tmp\"");
        assert!(matches!(fit, Fit::Broader(_)));
        // A quote in the command is escaped as JSON, then as a regex.
        assert_eq!(gemini_command_regex("echo \"a\"").0, "echo \\\\\"a\\\\\"\"");
    }

    #[test]
    fn opencode_orders_allow_ask_deny_after_the_mode() {
        let rules = Collected {
            allow: vec![NativeRule::Key {
                key: "bash".into(),
                pattern: "git*".into(),
            }],
            ask: Vec::new(),
            deny: vec![
                NativeRule::Key {
                    key: "bash".into(),
                    pattern: "git push*".into(),
                },
                NativeRule::Key {
                    key: "edit".into(),
                    pattern: "*".into(),
                },
            ],
        };
        assert_eq!(
            render_opencode(Some("ask"), &rules),
            r#"{"*":"ask","bash":{"git*":"allow","git push*":"deny"},"edit":"deny"}"#
        );
    }

    #[test]
    fn opencode_content_keeps_the_base_and_appends_the_permission() {
        let native = NativePermissions {
            settings: vec![("permission".into(), r#"{"bash":"deny"}"#.into())],
            replaces_unattended_flag: false,
        };
        assert_eq!(
            opencode_config_content(Some(r#"{"provider":{"local":{}}}"#), &native).as_deref(),
            Some(r#"{"provider":{"local":{}},"permission":{"bash":"deny"}}"#)
        );
        assert_eq!(
            opencode_config_content(None, &native).as_deref(),
            Some(r#"{"permission":{"bash":"deny"}}"#)
        );
        assert_eq!(
            opencode_config_content(Some("not json"), &native).as_deref(),
            Some(r#"{"permission":{"bash":"deny"}}"#)
        );
        assert_eq!(
            opencode_config_content(None, &NativePermissions::default()),
            None
        );
    }

    #[test]
    fn claude_lists_are_appended_to_the_adapters_own() {
        let mut settings =
            serde_json::json!({"permissions": {"allow": ["Bash(ah agent notifications)"]}});
        let native = NativePermissions {
            settings: vec![(
                "permissions".into(),
                r#"{"allow":["Read"],"deny":["Bash(git push*)"]}"#.into(),
            )],
            replaces_unattended_flag: false,
        };
        merge_claude_settings(&mut settings, &native);
        assert_eq!(
            settings,
            serde_json::json!({"permissions": {
                "allow": ["Bash(ah agent notifications)", "Read"],
                "deny": ["Bash(git push*)"],
            }})
        );
    }

    #[test]
    fn an_absent_mode_leaves_the_launch_alone() {
        let config = AgentLaunchConfig::new("/tmp");
        assert!(!mode_replaces_unattended_flag(&config));
        assert_eq!(
            launcher_approval(AgentSoftware::Opencode, &config),
            LauncherApproval::AgentDefault
        );
        assert_eq!(
            launcher_approval(AgentSoftware::Claude, &config),
            LauncherApproval::Unattended
        );
        assert_eq!(
            launcher_approval(
                AgentSoftware::Claude,
                &config.clone().allowed_tools(Some(vec!["Read".into()]))
            ),
            LauncherApproval::ToolAllowList
        );
    }

    /// The Gemini CLI rule ranks of `Permissions.md` § Native forms: `deny`
    /// and `ask_user` at the top of the user tier (999, the most a policy
    /// file may give), `deny` first so it wins the tie; `allow` at the
    /// bottom (0).
    #[test]
    fn gemini_narrowing_rules_take_the_top_priority_and_allow_the_bottom() {
        assert_eq!(GEMINI_NARROWING_PRIORITY, 999);
        assert_eq!(GEMINI_ALLOW_PRIORITY, 0);
        let text = render_gemini(&[
            (
                List::Deny,
                "run_shell_command".into(),
                Some("git push".into()),
            ),
            (List::Ask, "run_shell_command".into(), Some("rm ".into())),
        ]);
        let deny = text.find("decision = \"deny\"\npriority = 999").expect("deny at 999");
        let ask = text.find("decision = \"ask_user\"\npriority = 999").expect("ask at 999");
        assert!(deny < ask, "{text}");
        let allow = render_gemini(&[(List::Allow, "glob".into(), None)]);
        assert!(
            allow.contains("decision = \"allow\"\npriority = 0\n"),
            "{allow}"
        );
    }

    fn no_var(_: &str) -> Option<String> {
        None
    }

    /// Only the admin tier outranks a Gemini CLI `--policy` deny: the
    /// system policies directory or a settings `adminPolicyPaths`. A project
    /// policy with a deny or ask_user rule ranks below a `--policy` allow.
    #[test]
    fn gemini_admin_tier_and_project_policies_are_found() {
        let root = tempfile::tempdir().unwrap();
        let system = root.path().join("system");
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(home.join(".gemini/policies")).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        // The user's own policies, even an allow at 999, do not outrank.
        std::fs::write(
            home.join(".gemini/policies/mine.toml"),
            "[[rule]]\ntoolName = \"run_shell_command\"\ndecision = \"allow\"\npriority = 999\n",
        )
        .unwrap();
        assert!(gemini_native_override(&system, &home, &workspace, &no_var).is_empty());

        // A settings file naming admin policy paths.
        std::fs::write(
            home.join(".gemini/settings.json"),
            r#"{"adminPolicyPaths": ["~/allow"]}"#,
        )
        .unwrap();
        let found = gemini_native_override(&system, &home, &workspace, &no_var);
        let narrowing = found.narrowing.expect("an admin-tier source");
        assert!(narrowing.contains("adminPolicyPaths"), "{narrowing}");
        assert!(found.allow.is_none());
        std::fs::remove_file(home.join(".gemini/settings.json")).unwrap();

        // The system policies directory.
        std::fs::create_dir_all(system.join("policies")).unwrap();
        std::fs::write(system.join("policies/site.toml"), "").unwrap();
        let found = gemini_native_override(&system, &home, &workspace, &no_var);
        assert!(found.narrowing.expect("admin").contains("system policies"));
        std::fs::remove_file(system.join("policies/site.toml")).unwrap();

        // A system settings file moved by `GEMINI_CLI_SYSTEM_SETTINGS_PATH`.
        let moved = root.path().join("elsewhere.json");
        std::fs::write(&moved, r#"{"adminPolicyPaths": []}"#).unwrap();
        let var = |name: &str| {
            (name == "GEMINI_CLI_SYSTEM_SETTINGS_PATH").then(|| moved.display().to_string())
        };
        assert!(gemini_native_override(&system, &home, &workspace, &var).narrowing.is_some());

        // A project policy: an allow rule only does not matter, a deny does.
        std::fs::create_dir_all(workspace.join(".gemini/policies")).unwrap();
        std::fs::write(
            workspace.join(".gemini/policies/p.toml"),
            "[[rule]]\ntoolName = \"glob\"\ndecision = \"allow\"\npriority = 1\n",
        )
        .unwrap();
        assert!(gemini_native_override(&system, &home, &workspace, &no_var).is_empty());
        std::fs::write(
            workspace.join(".gemini/policies/p.toml"),
            "[[rule]]\ntoolName = \"glob\"\ndecision = \"deny\"\npriority = 1\n",
        )
        .unwrap();
        let found = gemini_native_override(&system, &home, &workspace, &no_var);
        assert!(found.narrowing.is_none());
        assert!(found.allow.expect("a project deny").contains("never wider"));
        // A session ask at the top of the user tier would turn the project
        // deny into a question.
        assert!(found.ask.expect("a project deny").contains("never wider"));
        // A workspace that is the home is not loaded as a workspace: its
        // policies are the user's own, named before the allow file, so the
        // allow stands; the ask still outranks their deny.
        let at_home = gemini_native_override(&system, &workspace, &workspace, &no_var);
        assert!(
            at_home.narrowing.is_none() && at_home.allow.is_none(),
            "{at_home:?}"
        );
        assert!(at_home.ask.expect("the user's own deny").contains("user's own policies"));
    }

    /// A Gemini CLI session `ask_user` rule at the top of the user tier
    /// outranks every native `deny` below it, which it would turn into a
    /// question: one in the user's own policies, a settings `tools.exclude`
    /// or `mcp.excluded`, an extension's policy (linked ones read from their
    /// source). Each makes the ask refused; an extension's deny or ask_user
    /// also refuses an allow (the extension tier ranks below it).
    #[test]
    fn gemini_ask_never_turns_a_native_deny_into_a_question() {
        let root = tempfile::tempdir().unwrap();
        let system = root.path().join("system");
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(home.join(".gemini/policies")).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let found = || gemini_native_override(&system, &home, &workspace, &no_var);
        // The user's own ask_user and allow rules leave the ask alone.
        std::fs::write(
            home.join(".gemini/policies/mine.toml"),
            "[[rule]]\ntoolName = \"glob\"\ndecision = \"ask_user\"\npriority = 999\n",
        )
        .unwrap();
        assert!(found().is_empty(), "{:?}", found());
        // A user deny, at any priority.
        std::fs::write(
            home.join(".gemini/policies/mine.toml"),
            "[[rule]]\ntoolName = \"glob\"\ndecision = \"deny\"\npriority = 0\n",
        )
        .unwrap();
        let user = found();
        assert!(user.narrowing.is_none() && user.allow.is_none(), "{user:?}");
        let ask = user.ask.expect("a user deny");
        assert!(
            ask.contains("user's own policies") && ask.contains(".gemini/policies"),
            "{ask}"
        );
        std::fs::remove_file(home.join(".gemini/policies/mine.toml")).unwrap();
        assert!(found().is_empty());

        // Settings-derived denies, in the user's or the workspace's settings.
        for (settings, text) in [
            (
                home.join(".gemini/settings.json"),
                r#"{"tools": {"exclude": ["run_shell_command"]}}"#,
            ),
            (
                workspace.join(".gemini/settings.json"),
                r#"{"mcp": {"excluded": ["github"]}}"#,
            ),
        ] {
            std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
            std::fs::write(&settings, text).unwrap();
            let excluded = found();
            assert!(excluded.allow.is_none(), "{excluded:?}");
            let ask = excluded.ask.expect("an excluded tool");
            assert!(
                ask.contains(&*settings.display().to_string()) && ask.contains("never wider"),
                "{ask}"
            );
            std::fs::remove_file(&settings).unwrap();
        }
        assert!(found().is_empty());

        // An installed extension's ask_user refuses an allow only; its deny
        // refuses an allow and an ask.
        let installed = home.join(".gemini/extensions/ext/policies");
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(
            installed.join("p.toml"),
            "[[rule]]\ntoolName = \"glob\"\ndecision = \"ask_user\"\npriority = 1\n",
        )
        .unwrap();
        let asking = found();
        assert!(asking.allow.clone().expect("an extension ask_user").contains("never wider"));
        assert!(
            asking.ask.is_none() && asking.narrowing.is_none(),
            "{asking:?}"
        );
        std::fs::remove_file(installed.join("p.toml")).unwrap();
        assert!(found().is_empty());
        // A linked extension's policies are read from its source.
        let source = root.path().join("linked-source");
        std::fs::create_dir_all(source.join("policies")).unwrap();
        std::fs::write(
            source.join("policies/p.toml"),
            "[[rule]]\ntoolName = \"glob\"\ndecision = \"deny\"\npriority = 1\n",
        )
        .unwrap();
        let link = home.join(".gemini/extensions/linked");
        std::fs::create_dir_all(&link).unwrap();
        std::fs::write(
            link.join(".gemini-extension-install.json"),
            serde_json::json!({"type": "link", "source": source.display().to_string()}).to_string(),
        )
        .unwrap();
        let linked = found();
        let policies = source.join("policies").display().to_string();
        assert!(linked.allow.expect("a linked deny").contains(&*policies));
        assert!(linked.ask.expect("a linked deny").contains(&*policies));
    }

    /// Gemini CLI's settings are JSON with comments; strings keep a `//`.
    #[test]
    fn gemini_settings_comments_are_stripped_outside_strings() {
        let text = "// head\n{\"a\": \"http://x\", /* note */ \"b\": \"\\\"/*\"} // tail";
        let value: serde_json::Value = serde_json::from_str(&strip_json_comments(text)).unwrap();
        assert_eq!(value, serde_json::json!({"a": "http://x", "b": "\"/*"}));
    }

    /// `--policy` replaces Gemini CLI's user tier, so the user's own
    /// settings `policyPaths` are named again, resolved as Gemini resolves
    /// them and in their order, and hide `~/.gemini/policies` as they do in
    /// Gemini; what cannot be named again (a `$`, a comma, the workspace's
    /// list) is listed and makes deny and ask weakenings and allow refused.
    #[test]
    fn gemini_user_tier_names_the_users_policy_paths_again() {
        let root = tempfile::tempdir().unwrap();
        let system = root.path().join("system");
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(home.join(".gemini")).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let tier = || gemini_user_tier(&system, &home, &workspace, &no_var);
        assert_eq!(tier(), GeminiUserTier::default());
        let default = home.join(".gemini/policies");
        std::fs::create_dir_all(&default).unwrap();
        assert_eq!(tier().paths, vec![default.clone()]);

        let absolute = root.path().join("abs");
        std::fs::write(
            home.join(".gemini/settings.json"),
            format!(
                "// mine\n{{\"policyPaths\": [\"~/a\", \"rel/p\", {}, \"%USERPROFILE%/b\", \
                 \"~/a\"], /* note */ \"general\": {{\"x\": \"http://y\"}}}}",
                serde_json::to_string(&absolute.display().to_string()).unwrap()
            ),
        )
        .unwrap();
        let named = tier();
        assert_eq!(
            named.paths,
            vec![
                PathBuf::from(format!("{}/a", home.display())),
                workspace.join("rel/p"),
                absolute.clone(),
                PathBuf::from(format!("{}/b", home.display())),
            ]
        );
        assert!(named.unreproducible.is_empty(), "{named:?}");
        assert!(gemini_native_override(&system, &home, &workspace, &no_var).is_empty());

        std::fs::write(
            home.join(".gemini/settings.json"),
            r#"{"policyPaths": ["$HOME/p", "a,b", "~/ok"]}"#,
        )
        .unwrap();
        let partly = tier();
        assert_eq!(
            partly.paths,
            vec![PathBuf::from(format!("{}/ok", home.display()))]
        );
        assert_eq!(partly.unreproducible.len(), 2, "{partly:?}");
        let found = gemini_native_override(&system, &home, &workspace, &no_var);
        assert!(found.narrowing.expect("dropped").contains("policyPaths"));
        assert!(found.allow.expect("refused").contains("never wider"));

        std::fs::write(home.join(".gemini/settings.json"), "{}").unwrap();
        std::fs::create_dir_all(workspace.join(".gemini")).unwrap();
        std::fs::write(
            workspace.join(".gemini/settings.json"),
            r#"{"policyPaths": ["project-policies"]}"#,
        )
        .unwrap();
        let trusted = tier();
        assert_eq!(trusted.paths, vec![default]);
        assert_eq!(trusted.unreproducible.len(), 1, "{trusted:?}");
        assert!(
            trusted.unreproducible[0].contains("trusted folder"),
            "{trusted:?}"
        );
        let found = gemini_native_override(&system, &home, &workspace, &no_var);
        assert!(found.narrowing.is_some() && found.allow.is_some());
    }

    fn opencode_at(root: &Path) -> OpenCodeLocations {
        let home = root.join("home");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(workspace.join(".git")).unwrap();
        OpenCodeLocations {
            config: home.join(".config/opencode"),
            data: home.join(".local/share/opencode"),
            home,
            workspace,
            managed: root.join("managed"),
        }
    }

    /// Every layer OpenCode 1.19.5 reads a `permission` from is found, and
    /// a configuration without one is not.
    #[test]
    fn opencode_native_permission_sources_are_found() {
        let root = tempfile::tempdir().unwrap();
        let at = opencode_at(root.path());
        std::fs::create_dir_all(&at.config).unwrap();
        std::fs::write(at.config.join("opencode.json"), r#"{"model": "x/y"}"#).unwrap();
        assert!(opencode_native_permission_sources(&at, &no_var).is_empty());
        assert!(opencode_native_override(&[]).is_empty());

        let cases: Vec<(PathBuf, &str)> = vec![
            (
                at.config.join("opencode.json"),
                r#"{"permission": {"bash": "deny"}}"#,
            ),
            (at.workspace.join("opencode.jsonc"), r#"{"permission": {}}"#),
            (
                at.workspace.join(".opencode/opencode.json"),
                r#"{"permission": {}}"#,
            ),
            (
                at.workspace.join(".opencode/agent/sub/a.md"),
                "---\npermission:\n  bash: allow\n---\n",
            ),
            (
                at.config.join("mode/m.md"),
                "---\npermission:\n  edit: allow\n---\n",
            ),
            (
                at.home.join(".opencode/opencode.json"),
                r#"{"permission": {}}"#,
            ),
            (at.managed.join("opencode.json"), r#"{"permission": {}}"#),
            (at.data.join("auth.json"), r#"{"x": {"type": "wellknown"}}"#),
        ];
        for (path, text) in &cases {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
            let sources = opencode_native_permission_sources(&at, &no_var);
            assert!(
                sources.iter().any(|source| source.contains(&*path.display().to_string())),
                "{}: {sources:?}",
                path.display()
            );
            std::fs::remove_file(path).unwrap();
        }
        assert!(opencode_native_permission_sources(&at, &no_var).is_empty());

        // `OPENCODE_PERMISSION`, and the project files when project
        // configuration is disabled.
        let var = |name: &str| (name == "OPENCODE_PERMISSION").then(|| "{}".to_string());
        let sources = opencode_native_permission_sources(&at, &var);
        assert_eq!(
            sources,
            vec!["the `OPENCODE_PERMISSION` variable".to_string()]
        );
        std::fs::write(at.workspace.join("opencode.json"), r#"{"permission": {}}"#).unwrap();
        let disabled =
            |name: &str| (name == "OPENCODE_DISABLE_PROJECT_CONFIG").then(|| "true".to_string());
        assert!(opencode_native_permission_sources(&at, &disabled).is_empty());

        let found = opencode_native_override(&["x".to_string()]);
        assert!(found.allow.expect("refused").contains("never wider"));
        assert!(found.ask.expect("refused").contains("never wider"));
        assert!(found.narrowing.is_some());
    }

    /// OpenCode merges the active console organisation's configuration after
    /// `OPENCODE_CONFIG_CONTENT`, so `opencode.db` is a native `permission`
    /// source when its `account_state` records an active organisation, and
    /// not when the account has none (`active_org_id` NULL).
    #[test]
    fn an_opencode_database_is_a_source_only_with_an_active_organisation() {
        let root = tempfile::tempdir().unwrap();
        let at = opencode_at(root.path());
        std::fs::create_dir_all(&at.data).unwrap();
        let db = at.data.join("opencode.db");
        let connection = rusqlite::Connection::open(&db).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE account_state (id INTEGER PRIMARY KEY, active_org_id TEXT);
                 INSERT INTO account_state (id, active_org_id) VALUES (1, NULL);",
            )
            .unwrap();
        let sources = opencode_native_permission_sources(&at, &no_var);
        assert!(sources.is_empty(), "no active organisation: {sources:?}");

        connection
            .execute_batch("UPDATE account_state SET active_org_id = 'org_1' WHERE id = 1;")
            .unwrap();
        let sources = opencode_native_permission_sources(&at, &no_var);
        assert!(
            sources.len() == 1
                && sources[0].contains("console organisation")
                && sources[0].contains(&*db.display().to_string()),
            "{sources:?}"
        );
    }

    /// An inherited inline configuration with a `permission` of its own is
    /// left alone: appending Agent Harbor's would drop its rules.
    #[test]
    fn opencode_content_leaves_an_inherited_permission_alone() {
        let native = NativePermissions {
            settings: vec![("permission".into(), r#"{"bash":"allow"}"#.into())],
            replaces_unattended_flag: false,
        };
        assert_eq!(
            opencode_config_content(Some(r#"{"permission":{"bash":"deny"}}"#), &native),
            None
        );
        assert!(json_mentions_permission("// c\n{\"permission\": {}}"));
        assert!(!json_mentions_permission(r#"{"provider": {}}"#));
    }

    /// A native override refuses a delivered allow and weakens a delivered
    /// deny; an undelivered rule is left as it was.
    #[test]
    fn native_override_refuses_allow_and_weakens_deny() {
        let outranking = NativeOverride {
            narrowing: Some("N".into()),
            allow: Some("A; never wider".into()),
            ask: None,
        };
        let decided = |list: List, result: ReportResult| Decided {
            list,
            sourced: Sourced {
                value: "shell(x)".to_string(),
                layer: ah_config_types::agent_config::LayerRef {
                    scope: ah_config_types::policy_floor::ScopeRef::new(
                        "user",
                        ah_config_types::policy_floor::ConfigScopeTier::Configured,
                    ),
                    origin: None,
                },
            },
            result,
            detail: "bash: x".into(),
            weakening: false,
            native: vec![NativeRule::Key {
                key: "bash".into(),
                pattern: "x".into(),
            }],
            fallback: None,
        };
        let mut allow = decided(List::Allow, ReportResult::Delivered);
        apply_native_override(&mut allow, &outranking);
        assert_eq!(allow.result, ReportResult::Unsupported);
        assert!(allow.native.is_empty() && !allow.weakening);
        let mut deny = decided(List::Deny, ReportResult::Delivered);
        apply_native_override(&mut deny, &outranking);
        assert_eq!(deny.result, ReportResult::Partial);
        assert!(deny.weakening);
        assert_eq!(
            rule_line(deny, false).detail,
            format!("{WEAKENING}bash: x; N")
        );
        let mut refused = decided(List::Deny, ReportResult::Unsupported);
        apply_native_override(&mut refused, &outranking);
        assert!(!refused.weakening);
        // An ask that cannot override a native deny is a weakening only.
        let mut ask = decided(List::Ask, ReportResult::Delivered);
        apply_native_override(&mut ask, &outranking);
        assert_eq!(ask.result, ReportResult::Partial);
        assert!(ask.weakening && !ask.native.is_empty());
        // One that can is refused, and still a weakening.
        let over_deny = NativeOverride {
            ask: Some("Q; never wider".into()),
            ..outranking.clone()
        };
        let mut ask = decided(List::Ask, ReportResult::Delivered);
        apply_native_override(&mut ask, &over_deny);
        assert_eq!(ask.result, ReportResult::Unsupported);
        assert!(ask.weakening && ask.native.is_empty());
        assert_eq!(
            rule_line(ask, false).detail,
            format!("{WEAKENING}Q; never wider")
        );
        // A deny is untouched by the ask reason.
        let mut deny = decided(List::Deny, ReportResult::Delivered);
        apply_native_override(
            &mut deny,
            &NativeOverride {
                ask: Some("Q".into()),
                ..NativeOverride::default()
            },
        );
        assert_eq!(deny.result, ReportResult::Delivered);
        assert!(!deny.weakening);
    }
}
