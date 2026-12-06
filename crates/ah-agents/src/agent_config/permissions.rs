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
//! Grok Build's `--deny`. Support, the form and the rule kinds a form can
//! express are the capability model's configuration facet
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
//! # Delivery
//!
//! Rules travel with this launch only: launch arguments, a file in the
//! session's own directory that a launch argument names (rule 1), the
//! adapter's own process settings, or a workspace file excluded for the
//! session (rule 3, Codex). Never the managed home (rule 2): it is shared by
//! every concurrent session of the agent, and an `allow` written there would
//! widen sessions that never configured it.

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

use super::delivery::{AgentHome, DeliveryPlanner, LaunchSite, NativeSites};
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
/// text so its order survives, and it replaces a `permission` member of
/// `base` (JSON's last duplicate wins in OpenCode's parser). `None` when
/// there is nothing to add; `base` that is not a JSON object is replaced.
pub fn opencode_config_content(
    base: Option<&str>,
    permissions: &NativePermissions,
) -> Option<String> {
    let ours = permissions.setting("permission")?;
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

/// Gemini CLI: a policy file of `[[rule]]`s at the user tier, `deny` above
/// `ask` above `allow` (`Permissions.md`: deny, then ask, then allow).
pub fn render_gemini(rules: &[(List, String, Option<String>)]) -> String {
    let mut out = String::from(
        "# Agent Harbor agent-config permission rules for this session \
         (specs/Shared-Agent-Configuration/Permissions.md).\n",
    );
    for (list, tool, regex) in rules {
        let (decision, priority) = match list {
            List::Allow => ("allow", 100),
            List::Ask => ("ask_user", 200),
            List::Deny => ("deny", 300),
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

/// Rule-1 site of a Gemini CLI policy directory, named by `--policy`.
const GEMINI_POLICY_SITE: LaunchSite = LaunchSite {
    dir: "gemini-policies",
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

        // Render and place what is delivered.
        let file = rules_form(target);
        let mut collected = Collected::default();
        for rule in &decided {
            if rule.result.reached_agent() && !(strict && rule.weakening) {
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
            let delivered_here = rule.result.reached_agent() && !(strict && rule.weakening);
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
            native.settings.push((
                "permission".to_string(),
                render_opencode(opencode_mode, rules),
            ));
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
            let mut policies = Vec::new();
            for (list, native_rules) in rules.lists() {
                for rule in native_rules {
                    if let NativeRule::Policy { tool, regex } = rule {
                        policies.push((list, tool.clone(), regex.clone()));
                    }
                }
            }
            let sites = NativeSites {
                launch: Some(GEMINI_POLICY_SITE),
                home: None,
                workspace: None,
            };
            delivery
                .place(
                    &sites,
                    std::path::Path::new(GEMINI_POLICY_FILE),
                    render_gemini(&policies).into_bytes(),
                )
                .map_err(|not_placed| not_placed.reason())?;
            // `--policy` replaces Gemini's user policy directory, so the
            // user's own policies are named too and stay in effect.
            let home = match &delivery.context().home {
                AgentHome::Managed(home) | AgentHome::Host(home) => home.clone(),
            };
            let user_policies = home.join(".gemini").join("policies");
            if user_policies.is_dir() {
                delivery
                    .pass_arguments(["--policy".to_string(), user_policies.display().to_string()]);
            }
            Ok(())
        }
    }
}

/// The launch flag that carries `file`'s form to the agent, if one does:
/// Claude Code's process `--settings`, Grok Build's `--deny`, Gemini CLI's
/// `--policy`. Codex's workspace file and OpenCode's variable ride none.
fn file_flag(file: PermissionRuleFile) -> Option<&'static str> {
    match file {
        PermissionRuleFile::ClaudeSettings => Some("--settings"),
        PermissionRuleFile::GrokFlags => Some("--deny"),
        PermissionRuleFile::GeminiPolicy => Some("--policy"),
        PermissionRuleFile::CodexPrefixRules | PermissionRuleFile::OpenCodePermission => None,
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
            serde_json::json!({"permissions": {"allow": ["Bash(ah agent monitor)"]}});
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
                "allow": ["Bash(ah agent monitor)", "Read"],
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
}
