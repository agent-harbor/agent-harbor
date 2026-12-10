// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **neutral tool vocabulary** and its one mapping per agent
//! (`specs/Shared-Agent-Configuration/Subagents.md` § Neutral tool names).
//!
//! The neutral names themselves (`read`, `search`, `edit`, `write`, `shell`,
//! `web-fetch`, `web-search`, `subagent`, `skill`, `todo`, `mcp:<server>` and
//! `mcp:<server>:<tool>`) and their parser are
//! [`ah_config_types::agent_config::validate`]'s, because the configuration
//! validator needs them and cannot depend on this crate. Everything an agent
//! adds to them is here, once, for every reader: a subagent's tool list
//! ([`super::subagents`]), permission rules (`Permissions.md`) and the
//! `matcher` of a hook and the hook shim's native-to-neutral mapping
//! (`Hooks.md`).
//!
//! - [`native_tool`]: the native tool names that make up one neutral tool in
//!   an agent, or why there are none ([`ToolMapping`]).
//! - [`permission_keys`]: the names the agent's own permission rules and
//!   subagent restrictions use, where they differ from the tool names
//!   (OpenCode's `edit` key covers its `write` tool too).
//! - [`path_rule_key`]: the key a path permission rule uses, and what it
//!   governs (Claude Code's `Edit(<glob>)` also governs `Write`).
//! - [`native_mcp_tool`]: an MCP tool's native name, where it is recorded.
//! - [`neutral_tool_for`]: the reverse, a native name to the neutral tool.
//! - [`read_only_switch`]: what an agent's single read-only switch removes.
//! - [`ToolRequest`] and [`restrict`]: a subagent's requested tool set and its
//!   restriction in one agent under the **never wider** rule: a native
//!   restriction may give the subagent fewer tools than requested (each loss
//!   reported) but never more; a request no native restriction can stay
//!   within is refused ([`Wider`]).
//!
//! Each agent's names come from a model request or hook payload recorded on
//! the installed agent where one exists: the SAC-M4 measurements (the plan's
//! SAC-M4 Implementation Details), the hook fixtures under
//! `crates/ah-agents/tests/fixtures/agent-hooks/` and the tool definitions in
//! `agent-requests/<agent>/<version>/tools.json`. A name nobody recorded is
//! [`ToolMapping::Unnamed`], never guessed: a restriction that would need it
//! is narrowed or refused instead.

use std::collections::BTreeSet;

use ah_config_types::agent_config::validate::{NEUTRAL_TOOLS, NeutralTool, parse_neutral_tool};
use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::ToolRestriction;

/// The neutral tools a read-only subagent loses (`Subagents.md` § Keys,
/// `read-only`).
pub const READ_ONLY_REMOVES: &[&str] = &["edit", "write", "shell"];

/// How one neutral tool appears in one agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolMapping {
    /// The agent's tools that make up the neutral tool. The first name is the
    /// spelling the agent's configuration uses for it (a hook matcher, a
    /// permission rule); the others are further tools or aliases the agent
    /// reports.
    Native(&'static [&'static str]),
    /// The agent may have such a tool, but no native name for it is
    /// recorded: a list cannot name it, and a restriction that must remove it
    /// cannot.
    Unnamed(&'static str),
    /// The agent has no such tool (a recorded tool list lacks it): removing
    /// it is free, and asking for it is a loss.
    Absent(&'static str),
}

impl ToolMapping {
    /// The native names, when there are any.
    pub const fn names(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Native(names) => Some(names),
            Self::Unnamed(_) | Self::Absent(_) => None,
        }
    }

    /// Why there are no native names, when there are none.
    pub const fn reason(self) -> Option<&'static str> {
        match self {
            Self::Native(_) => None,
            Self::Unnamed(reason) | Self::Absent(reason) => Some(reason),
        }
    }
}

use ToolMapping::{Absent, Native, Unnamed};

const NOT_RECORDED: ToolMapping =
    Unnamed("no native name for this tool is recorded for this agent");

/// The native tool names of the neutral tool `tool` (one of
/// [`NEUTRAL_TOOLS`]) in `agent`. A name outside the vocabulary is
/// [`ToolMapping::Unnamed`].
pub fn native_tool(agent: AgentSoftware, tool: &str) -> ToolMapping {
    match agent {
        // Measured on 2.1.322 (2026-12-05): a subagent given
        // `Read, Glob, Grep` is sent exactly those; `WebFetch`, `WebSearch`,
        // `Skill` and `Agent` reach a subagent that lists them; no todo tool
        // is sent at all. `NotebookEdit` is the main agent's other edit tool.
        AgentSoftware::Claude => match tool {
            "read" => Native(&["Read"]),
            "search" => Native(&["Grep", "Glob"]),
            "edit" => Native(&["Edit", "NotebookEdit"]),
            "write" => Native(&["Write"]),
            "shell" => Native(&["Bash"]),
            "web-fetch" => Native(&["WebFetch"]),
            "web-search" => Native(&["WebSearch"]),
            "subagent" => Native(&["Agent"]),
            "skill" => Native(&["Skill"]),
            "todo" => Absent("Claude Code 2.1.322 sends no todo tool"),
            _ => NOT_RECORDED,
        },
        // Measured on 0.167.1 (2026-12-05): exec_command, write_stdin,
        // apply_patch, view_image, web_search, request_user_input, the goal
        // tools and (with `multi_agent_v2`) spawn_agent. Its hooks report the
        // shell tool as `Bash` (Hooks.md § Shim translation).
        AgentSoftware::Codex => match tool {
            "read" | "search" => Absent("Codex reads and searches files with its shell tool"),
            "edit" | "write" => Native(&["apply_patch"]),
            "shell" => Native(&["Bash", "exec_command", "write_stdin"]),
            "web-fetch" => Absent("Codex 0.167.1 sends no web fetch tool"),
            "web-search" => Native(&["web_search"]),
            "subagent" => Native(&["spawn_agent"]),
            "skill" => Absent("Codex 0.167.1 sends no skill tool"),
            "todo" => Absent("Codex 0.167.1 sends no plan tool"),
            _ => NOT_RECORDED,
        },
        // Measured on 0.68.0 (2026-12-05, 2026-12-06) and recorded on 0.54.0
        // (`agent-requests/gemini/0.54.0/tools.json`).
        AgentSoftware::Gemini => match tool {
            "read" => Native(&["read_file"]),
            "search" => Native(&["grep_search", "glob", "list_directory"]),
            "edit" => Native(&["replace"]),
            "write" => Native(&["write_file"]),
            "shell" => Native(&["run_shell_command"]),
            "web-fetch" => Native(&["web_fetch"]),
            "web-search" => Native(&["google_web_search"]),
            "subagent" => Native(&["invoke_agent"]),
            "skill" => Native(&["activate_skill"]),
            // SAC-M6 (2026-12-06): a headless 0.68.0 run with
            // `--approval-mode yolo` sent `write_todos`.
            "todo" => Native(&["write_todos"]),
            _ => NOT_RECORDED,
        },
        // Recorded on 0.21.4 (`agent-requests/qwen/0.21.4/tools.json`).
        AgentSoftware::Qwen => match tool {
            "read" => Native(&["read_file"]),
            "search" => Native(&["grep_search", "glob", "list_directory"]),
            "edit" => Native(&["edit"]),
            "write" => Native(&["write_file"]),
            "shell" => Native(&["run_shell_command"]),
            "web-fetch" => Native(&["web_fetch"]),
            "subagent" => Native(&["agent"]),
            "skill" => Native(&["skill"]),
            "todo" => Native(&["todo_write"]),
            _ => NOT_RECORDED,
        },
        // Recorded on 1.0.78 (`agent-requests/copilot/1.0.78/tools.json`).
        AgentSoftware::Copilot => match tool {
            "read" => Native(&["view"]),
            "search" => Native(&["grep", "glob"]),
            "edit" => Native(&["edit"]),
            "write" => Native(&["create"]),
            "shell" => Native(&["bash", "read_bash", "write_bash", "stop_bash", "list_bash"]),
            "web-fetch" => Native(&["web_fetch"]),
            "subagent" => Native(&["task"]),
            "skill" => Native(&["skill"]),
            _ => NOT_RECORDED,
        },
        // The names of Cursor's permission rules (Permissions.md § Native
        // forms): `Read(...)`, `Write(...)`, `Shell(...)`; its other tools'
        // names are not recorded.
        AgentSoftware::CursorCli | AgentSoftware::Cursor => match tool {
            "read" => Native(&["Read"]),
            "edit" | "write" => Native(&["Write"]),
            "shell" => Native(&["Shell"]),
            _ => NOT_RECORDED,
        },
        // Measured on 1.19.5 (2026-12-05): bash, edit, glob, grep, read,
        // skill, task, todowrite, webfetch, write (websearch when enabled).
        AgentSoftware::Opencode => match tool {
            "read" => Native(&["read"]),
            "search" => Native(&["grep", "glob"]),
            "edit" => Native(&["edit"]),
            "write" => Native(&["write"]),
            "shell" => Native(&["bash"]),
            "web-fetch" => Native(&["webfetch"]),
            "web-search" => Native(&["websearch"]),
            "subagent" => Native(&["task"]),
            "skill" => Native(&["skill"]),
            "todo" => Native(&["todowrite"]),
            _ => NOT_RECORDED,
        },
        // Measured on 1.0.77 (2026-12-05). The web tools are read from
        // 1.0.77's embedded documentation (2026-12-07, SAC-M11: its tool
        // table "`web_search` / `web_fetch` | Search the web and fetch
        // URLs", and its example `--disallowed-tools
        // "web_search,web_fetch,write,search_replace"`).
        AgentSoftware::Grok => match tool {
            "read" => Native(&["read_file"]),
            "search" => Native(&["grep", "list_dir"]),
            "edit" => Native(&["search_replace"]),
            "write" => Native(&["write"]),
            "shell" => Native(&["run_terminal_command"]),
            "web-fetch" => Native(&["web_fetch"]),
            "web-search" => Native(&["web_search"]),
            "subagent" => Native(&["spawn_subagent"]),
            "todo" => Native(&["todo_write"]),
            _ => NOT_RECORDED,
        },
        // Antigravity's own names (its Claude Code migration guide, and its
        // permission rules in Permissions.md § Native forms).
        AgentSoftware::AntiGravity | AgentSoftware::Antigravity => match tool {
            "read" => Native(&["read_file"]),
            "edit" => Native(&["edit_file"]),
            "write" => Native(&["write_file"]),
            "shell" => Native(&["run_command"]),
            "web-fetch" => Native(&["read_url"]),
            _ => NOT_RECORDED,
        },
        // Muse's hooks report the shell tool as `bash` (Hooks.md).
        AgentSoftware::Muse => match tool {
            "shell" => Native(&["bash"]),
            _ => NOT_RECORDED,
        },
        // Recorded on 0.0.1785701947 (`agent-requests/amp/…/tools.json`).
        AgentSoftware::Amp => match tool {
            "read" => Native(&["Read"]),
            "search" => Native(&["Grep", "glob"]),
            "edit" => Native(&["edit_file", "apply_patch"]),
            "write" => Native(&["create_file"]),
            "shell" => Native(&[
                "shell_command",
                "async_shell_command",
                "shell_command_status",
            ]),
            "web-fetch" => Native(&["read_web_page"]),
            "web-search" => Native(&["web_search"]),
            "skill" => Native(&["skill"]),
            _ => NOT_RECORDED,
        },
        // Recorded on 1.46.0 (`agent-requests/goose/1.46.0/tools.json`).
        AgentSoftware::Goose => match tool {
            "search" => Native(&["tree"]),
            "edit" => Native(&["edit"]),
            "write" => Native(&["write"]),
            "shell" => Native(&["shell"]),
            _ => NOT_RECORDED,
        },
        // Recorded on 0.7.8 (`agent-requests/minimax-code/0.7.8/tools.json`).
        AgentSoftware::MinimaxCode => match tool {
            "read" => Native(&["read"]),
            "search" => Native(&["grep", "glob"]),
            "edit" => Native(&["edit"]),
            "write" => Native(&["write"]),
            "shell" => Native(&["bash"]),
            "web-fetch" => Native(&["web_fetch"]),
            "web-search" => Native(&["web_search"]),
            "subagent" => Native(&["task"]),
            "skill" => Native(&["skill"]),
            "todo" => Native(&["todowrite"]),
            _ => NOT_RECORDED,
        },
        // Recorded on 0.18.0 (`agent-requests/zcode/0.18.0/tools.json`).
        AgentSoftware::Zcode => match tool {
            "read" => Native(&["Read"]),
            "edit" => Native(&["Edit"]),
            "write" => Native(&["Write"]),
            "shell" => Native(&["Bash"]),
            "web-fetch" => Native(&["WebFetch"]),
            "subagent" => Native(&["Agent"]),
            "skill" => Native(&["Skill"]),
            "todo" => Native(&["TodoWrite", "TodoRead"]),
            _ => NOT_RECORDED,
        },
        AgentSoftware::Acp
        | AgentSoftware::CloudCodex
        | AgentSoftware::CloudCopilot
        | AgentSoftware::CloudCursor
        | AgentSoftware::CloudJules => {
            Unnamed("this launcher does not run a local agent whose tools Agent Harbor configures")
        }
    }
}

/// The names `agent`'s permission rules and subagent restrictions use for the
/// neutral tool `tool`. They are the tool names ([`native_tool`]) except
/// where the agent groups tools under one key: OpenCode's `edit` permission
/// covers its `write` tool (measured on 1.19.5: denying `edit` removed both).
pub fn permission_keys(agent: AgentSoftware, tool: &str) -> ToolMapping {
    match (agent, tool) {
        (AgentSoftware::Opencode, "write") => Native(&["edit"]),
        _ => native_tool(agent, tool),
    }
}

/// The key a path permission rule (`read(<glob>)`, `edit(<glob>)`,
/// `write(<glob>)`) of the neutral tool `tool` uses in `agent`, and every
/// neutral tool a rule on that key governs; `None` where no spelling is
/// recorded. Claude Code 2.1.322 (measured in SAC-M6): `Read(<glob>)`
/// governs `Read`; `Edit(<glob>)` refused a `Write` of a matching file while
/// `Write(<glob>)` did not, so `edit` and `write` paths are both `Edit`.
pub fn path_rule_key(
    agent: AgentSoftware,
    tool: &str,
) -> Option<(&'static str, &'static [&'static str])> {
    match (agent, tool) {
        (AgentSoftware::Claude, "read") => Some(("Read", &["read"])),
        (AgentSoftware::Claude, "edit" | "write") => Some(("Edit", &["edit", "write"])),
        _ => None,
    }
}

/// The native name of the MCP tool `tool` of `server` (or of every tool of
/// the server, when `tool` is `None`) in `agent`; `Err` with the reason when
/// the agent's spelling is not recorded.
pub fn native_mcp_tool(
    agent: AgentSoftware,
    server: &str,
    tool: Option<&str>,
) -> Result<String, &'static str> {
    match agent {
        // `mcp__<server>__<tool>`, and `mcp__<server>` for the whole server
        // (ZCode's recorded tools carry the same spelling).
        AgentSoftware::Claude | AgentSoftware::Zcode => Ok(match tool {
            Some(tool) => format!("mcp__{server}__{tool}"),
            None => format!("mcp__{server}"),
        }),
        _ => Err("this agent's spelling of an MCP tool is not recorded"),
    }
}

/// The MCP tool spelling of `agent` reversed: `(server, tool)`.
fn mcp_from_native(agent: AgentSoftware, native: &str) -> Option<NeutralTool> {
    match agent {
        AgentSoftware::Claude | AgentSoftware::Zcode => {
            let rest = native.strip_prefix("mcp__")?;
            let (server, tool) = match rest.split_once("__") {
                Some((server, tool)) => (server, Some(tool)),
                None => (rest, None),
            };
            parse_neutral_tool(&match tool {
                Some(tool) => format!("mcp:{server}:{tool}"),
                None => format!("mcp:{server}"),
            })
            .ok()
        }
        _ => None,
    }
}

/// The neutral tool a native tool name of `agent` belongs to (the first, in
/// vocabulary order, when the agent shares one tool between two neutral
/// tools, as Codex's `apply_patch` is both `edit` and `write`); `None` for a
/// name outside the vocabulary (the agent's own extra tools).
pub fn neutral_tool_for(agent: AgentSoftware, native: &str) -> Option<NeutralTool> {
    NEUTRAL_TOOLS
        .iter()
        .find(|tool| native_tool(agent, tool).names().is_some_and(|names| names.contains(&native)))
        .map(|tool| NeutralTool::Builtin(tool))
        .or_else(|| mcp_from_native(agent, native))
}

/// What one agent's single read-only switch removes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadOnlySwitch {
    /// The neutral tools it removes.
    pub removes: &'static [&'static str],
    /// Whether it removes every MCP tool too.
    pub removes_mcp: bool,
}

/// The read-only switch of `agent`, when it has one. Cursor's `readonly: true`
/// "restricts shell, write, delete, and MCP operations" (the installed
/// cursor-agent 2026.11.10-731fb78 replaces those executors with a refusal);
/// its read, search, web, todo, skill and subagent tools stay.
pub fn read_only_switch(agent: AgentSoftware) -> Option<ReadOnlySwitch> {
    match agent {
        AgentSoftware::CursorCli | AgentSoftware::Cursor => Some(ReadOnlySwitch {
            removes: READ_ONLY_REMOVES,
            removes_mcp: true,
        }),
        _ => None,
    }
}

/// An MCP reference: a server and one of its tools, or every tool.
pub type McpRef = (String, Option<String>);

/// Which MCP tools a subagent may use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpAllow {
    /// Every MCP tool the main agent has.
    All,
    /// Only these.
    Only(Vec<McpRef>),
}

/// A subagent's requested tool set, in neutral terms: `tools` (absent: the
/// main agent's tools), minus `disallowed-tools`, minus `edit`, `write` and
/// `shell` when `read-only`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolRequest {
    /// The built-in neutral tools it may use.
    pub builtins: BTreeSet<&'static str>,
    /// The MCP tools it may use, before `mcp_denied`.
    pub mcp: McpAllow,
    /// MCP tools removed by `disallowed-tools`.
    pub mcp_denied: Vec<McpRef>,
    /// Whether `tools` named the set (an allow list) rather than the main
    /// agent's tools less some.
    pub listed: bool,
}

impl ToolRequest {
    /// The request of a subagent's `tools`, `disallowed-tools` and
    /// `read-only`. `Err` names a value that is not a neutral tool name.
    pub fn new(
        tools: Option<&[String]>,
        disallowed: &[String],
        read_only: bool,
    ) -> Result<Self, String> {
        let mut request = Self {
            builtins: NEUTRAL_TOOLS.iter().copied().collect(),
            mcp: McpAllow::All,
            mcp_denied: Vec::new(),
            listed: false,
        };
        if let Some(tools) = tools {
            request.listed = true;
            request.builtins.clear();
            let mut only = Vec::new();
            for name in tools {
                match parse_neutral_tool(name)? {
                    NeutralTool::Builtin(tool) => {
                        request.builtins.insert(tool);
                    }
                    NeutralTool::Mcp { server, tool } => only.push((server, tool)),
                }
            }
            request.mcp = McpAllow::Only(only);
        }
        let read_only_names = READ_ONLY_REMOVES.iter().map(|tool| (*tool).to_string());
        let removed: Vec<String> = disallowed
            .iter()
            .cloned()
            .chain(read_only.then_some(read_only_names).into_iter().flatten())
            .collect();
        for name in &removed {
            match parse_neutral_tool(name)? {
                NeutralTool::Builtin(tool) => {
                    request.builtins.remove(tool);
                }
                NeutralTool::Mcp { server, tool } => {
                    let denied = (server, tool);
                    match &mut request.mcp {
                        // A denied reference that covers an allowed one
                        // removes it outright.
                        McpAllow::Only(only) => only.retain(|allowed| !covers(&denied, allowed)),
                        McpAllow::All => {}
                    }
                    if !request.mcp_denied.contains(&denied) {
                        request.mcp_denied.push(denied);
                    }
                }
            }
        }
        if let McpAllow::Only(only) = &request.mcp {
            // Keep only the denials that still cut into an allowed server.
            let only = only.clone();
            request
                .mcp_denied
                .retain(|denied| only.iter().any(|allowed| covers(allowed, denied)));
        }
        Ok(request)
    }

    /// Whether the request is the main agent's whole tool set.
    pub fn is_unrestricted(&self) -> bool {
        self.builtins.len() == NEUTRAL_TOOLS.len()
            && self.mcp == McpAllow::All
            && self.mcp_denied.is_empty()
    }

    /// Whether any MCP tool is requested.
    fn wants_mcp(&self) -> bool {
        match &self.mcp {
            McpAllow::All => true,
            McpAllow::Only(only) => !only.is_empty(),
        }
    }
}

/// Whether the MCP reference `outer` includes `inner`.
fn covers(outer: &McpRef, inner: &McpRef) -> bool {
    outer.0 == inner.0 && (outer.1.is_none() || outer.1 == inner.1)
}

fn mcp_text((server, tool): &McpRef) -> String {
    match tool {
        Some(tool) => format!("mcp:{server}:{tool}"),
        None => format!("mcp:{server}"),
    }
}

/// A subagent's tool restriction in one agent's terms.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeTools {
    /// The allow list (native tool names, or permission keys for
    /// [`ToolRestriction::PermissionAllowList`]); `None` when the definition
    /// names no allow list.
    pub allow: Option<Vec<String>>,
    /// The deny list (native tool names).
    pub deny: Vec<String>,
    /// Whether the agent's read-only switch is on.
    pub read_only: bool,
    /// What the subagent was asked for and does not get, one entry per
    /// neutral tool.
    pub losses: Vec<String>,
}

/// Why a request cannot be delivered without widening it: the reason, for
/// the report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wider(pub String);

fn cannot_remove(what: &[String], how: &str) -> Wider {
    Wider(format!(
        "{how} cannot remove {} from a subagent, so it would get more tools than it asked for \
         (never wider)",
        what.join(", ")
    ))
}

/// The restriction of `request` in `agent`, whose subagent definition
/// restricts tools as `restriction`: never wider than requested. Each tool the
/// native restriction cannot give is a loss; a tool it cannot take away is a
/// [`Wider`] refusal.
pub fn restrict(
    agent: AgentSoftware,
    restriction: ToolRestriction,
    request: &ToolRequest,
) -> Result<NativeTools, Wider> {
    if request.is_unrestricted() {
        return Ok(NativeTools::default());
    }
    match restriction {
        ToolRestriction::AllowAndDenyLists if !request.listed => deny_list(agent, request),
        ToolRestriction::AllowAndDenyLists | ToolRestriction::AllowList => Ok(allow_list(
            agent,
            request,
            restriction == ToolRestriction::AllowAndDenyLists,
        )),
        ToolRestriction::PermissionAllowList => Ok(permission_allow_list(agent, request)),
        ToolRestriction::ReadOnlySwitch => switch(agent, request),
        ToolRestriction::None => Err(Wider(
            "the agent has no per-subagent tool restriction, so the subagent would get every \
             tool of the main agent (never wider)"
                .to_string(),
        )),
    }
}

/// The builtins the request leaves out that the agent may have.
fn removed_builtins(agent: AgentSoftware, request: &ToolRequest) -> Vec<&'static str> {
    NEUTRAL_TOOLS
        .iter()
        .copied()
        .filter(|tool| !request.builtins.contains(tool))
        .filter(|tool| !matches!(native_tool(agent, tool), Absent(_)))
        .collect()
}

fn loss(tool: &str, reason: &str) -> String {
    format!("{tool} ({reason})")
}

/// An allow list naming every requested tool the agent can name; with deny
/// lists available, MCP tools cut out of an allowed server go on the deny
/// list, and otherwise that server is dropped.
fn allow_list(agent: AgentSoftware, request: &ToolRequest, can_deny: bool) -> NativeTools {
    let mut out = NativeTools {
        allow: Some(Vec::new()),
        ..NativeTools::default()
    };
    let allow = out.allow.get_or_insert_with(Vec::new);
    for tool in &request.builtins {
        match native_tool(agent, tool) {
            Native(names) => allow.extend(names.iter().map(|name| (*name).to_string())),
            other => out.losses.push(loss(tool, other.reason().unwrap_or_default())),
        }
    }
    match &request.mcp {
        McpAllow::All => out.losses.push(loss(
            "mcp",
            "an allow list cannot name every MCP tool of the main agent",
        )),
        McpAllow::Only(only) => {
            for reference in only {
                let cut: Vec<&McpRef> =
                    request.mcp_denied.iter().filter(|denied| covers(reference, denied)).collect();
                let named = native_mcp_tool(agent, &reference.0, reference.1.as_deref());
                let denied: Result<Vec<String>, &str> = cut
                    .iter()
                    .map(|denied| native_mcp_tool(agent, &denied.0, denied.1.as_deref()))
                    .collect();
                match (named, denied) {
                    (Ok(name), Ok(denied)) if denied.is_empty() || can_deny => {
                        allow.push(name);
                        out.deny.extend(denied);
                    }
                    (Err(reason), _) | (Ok(_), Err(reason)) => {
                        out.losses.push(loss(&mcp_text(reference), reason));
                    }
                    (Ok(_), Ok(_)) => out.losses.push(loss(
                        &mcp_text(reference),
                        "the agent's list cannot remove single tools of an allowed server",
                    )),
                }
            }
        }
    }
    out
}

/// The main agent's tools less a deny list; refused when a removed tool has
/// no native name.
fn deny_list(agent: AgentSoftware, request: &ToolRequest) -> Result<NativeTools, Wider> {
    let mut out = NativeTools::default();
    let mut unnamed = Vec::new();
    for tool in removed_builtins(agent, request) {
        match native_tool(agent, tool) {
            Native(names) => out.deny.extend(names.iter().map(|name| (*name).to_string())),
            _ => unnamed.push(tool.to_string()),
        }
    }
    for denied in &request.mcp_denied {
        match native_mcp_tool(agent, &denied.0, denied.1.as_deref()) {
            Ok(name) => out.deny.push(name),
            Err(_) => unnamed.push(mcp_text(denied)),
        }
    }
    if unnamed.is_empty() {
        Ok(out)
    } else {
        Err(cannot_remove(&unnamed, "the agent's deny list"))
    }
}

/// OpenCode's form: every tool denied, the requested tools' permission keys
/// allowed. A key shared with a tool the request leaves out is not allowed
/// (that would widen), so the requested tool behind it is a loss.
fn permission_allow_list(agent: AgentSoftware, request: &ToolRequest) -> NativeTools {
    let mut out = NativeTools::default();
    let mut allowed: Vec<String> = Vec::new();
    for tool in &request.builtins {
        let keys = match permission_keys(agent, tool) {
            Native(keys) => keys,
            other => {
                out.losses.push(loss(tool, other.reason().unwrap_or_default()));
                continue;
            }
        };
        let shared_with_removed: Vec<&str> = NEUTRAL_TOOLS
            .iter()
            .copied()
            .filter(|other| !request.builtins.contains(other))
            .filter(|other| {
                permission_keys(agent, other)
                    .names()
                    .is_some_and(|other_keys| other_keys.iter().any(|key| keys.contains(key)))
            })
            .collect();
        if shared_with_removed.is_empty() {
            for key in keys {
                if !allowed.iter().any(|allowed| allowed == key) {
                    allowed.push((*key).to_string());
                }
            }
        } else {
            out.losses.push(loss(
                tool,
                &format!(
                    "the agent allows it only together with {}",
                    shared_with_removed.join(", ")
                ),
            ));
        }
    }
    if request.wants_mcp() {
        out.losses.push(loss(
            "mcp",
            "this agent's permission key for an MCP tool is not recorded",
        ));
    }
    out.allow = Some(allowed);
    out
}

/// A single read-only switch: on when everything the request removes is
/// among what the switch removes; each requested tool the switch also takes
/// away is a loss.
fn switch(agent: AgentSoftware, request: &ToolRequest) -> Result<NativeTools, Wider> {
    let Some(switch) = read_only_switch(agent) else {
        return Err(Wider(
            "no read-only switch is recorded for this agent (never wider)".to_string(),
        ));
    };
    let beyond: Vec<String> = removed_builtins(agent, request)
        .into_iter()
        .filter(|tool| !switch.removes.contains(tool))
        .map(str::to_string)
        .collect();
    let mcp_restricted = request.mcp != McpAllow::All || !request.mcp_denied.is_empty();
    let mut beyond = beyond;
    if mcp_restricted && !switch.removes_mcp {
        beyond.push("MCP tools".to_string());
    }
    if !beyond.is_empty() {
        return Err(cannot_remove(&beyond, "the agent's read-only switch"));
    }
    let mut out = NativeTools {
        read_only: true,
        ..NativeTools::default()
    };
    for tool in switch.removes {
        if request.builtins.contains(tool) {
            out.losses.push(loss(tool, "the read-only switch removes it"));
        }
    }
    if switch.removes_mcp && request.wants_mcp() {
        out.losses.push(loss("mcp", "the read-only switch removes every MCP tool"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(tools: Option<&[&str]>, disallowed: &[&str], read_only: bool) -> ToolRequest {
        let tools: Option<Vec<String>> =
            tools.map(|tools| tools.iter().map(|tool| (*tool).to_string()).collect());
        let disallowed: Vec<String> = disallowed.iter().map(|tool| (*tool).to_string()).collect();
        ToolRequest::new(tools.as_deref(), &disallowed, read_only).expect("valid tool names")
    }

    #[test]
    fn requests_combine_tools_disallowed_and_read_only() {
        let all = request(None, &[], false);
        assert!(all.is_unrestricted());
        let read_only = request(None, &[], true);
        assert!(!read_only.builtins.contains("shell"));
        assert!(read_only.builtins.contains("web-fetch"));
        assert_eq!(read_only.mcp, McpAllow::All);
        let listed = request(
            Some(&["read", "mcp:github"]),
            &["mcp:github:delete_repo"],
            false,
        );
        assert_eq!(
            listed.builtins.iter().copied().collect::<Vec<_>>(),
            ["read"]
        );
        assert_eq!(
            listed.mcp_denied,
            [("github".to_string(), Some("delete_repo".to_string()))]
        );
        let cut = request(Some(&["mcp:github:issues"]), &["mcp:github"], false);
        assert_eq!(cut.mcp, McpAllow::Only(Vec::new()));
        assert!(ToolRequest::new(Some(&["Read".to_string()]), &[], false).is_err());
    }

    #[test]
    fn claude_lists_exactly_the_requested_tools() {
        let tools = restrict(
            AgentSoftware::Claude,
            ToolRestriction::AllowAndDenyLists,
            &request(
                Some(&["read", "search", "mcp:github"]),
                &["mcp:github:delete_repo"],
                false,
            ),
        )
        .expect("expressible");
        assert_eq!(
            tools.allow.unwrap(),
            ["Read", "Grep", "Glob", "mcp__github"].map(String::from)
        );
        assert_eq!(tools.deny, ["mcp__github__delete_repo"]);
        assert!(tools.losses.is_empty());

        let denied = restrict(
            AgentSoftware::Claude,
            ToolRestriction::AllowAndDenyLists,
            &request(None, &["todo"], true),
        )
        .expect("expressible");
        assert_eq!(denied.allow, None);
        assert_eq!(
            denied.deny,
            ["Edit", "NotebookEdit", "Write", "Bash"].map(String::from)
        );
    }

    #[test]
    fn an_unnamed_tool_narrows_an_allow_list_and_refuses_a_deny_list() {
        let narrowed = restrict(
            AgentSoftware::Grok,
            ToolRestriction::AllowList,
            &request(Some(&["read", "skill"]), &[], false),
        )
        .expect("an allow list only narrows");
        assert_eq!(narrowed.allow.unwrap(), ["read_file"]);
        assert_eq!(narrowed.losses.len(), 1, "{:?}", narrowed.losses);
        assert!(narrowed.losses[0].starts_with("skill"));

        let refused = restrict(
            AgentSoftware::Qwen,
            ToolRestriction::AllowAndDenyLists,
            &request(None, &["web-search"], false),
        );
        assert!(refused.is_err(), "{refused:?}");
    }

    #[test]
    fn opencode_never_allows_write_through_a_shared_edit_key() {
        let tools = restrict(
            AgentSoftware::Opencode,
            ToolRestriction::PermissionAllowList,
            &request(Some(&["read", "edit"]), &[], false),
        )
        .expect("narrows");
        assert_eq!(tools.allow.unwrap(), ["read"]);
        assert!(tools.losses[0].starts_with("edit"), "{:?}", tools.losses);

        let both = restrict(
            AgentSoftware::Opencode,
            ToolRestriction::PermissionAllowList,
            &request(Some(&["edit", "write"]), &[], false),
        )
        .expect("expressible");
        assert_eq!(both.allow.unwrap(), ["edit"]);
        assert!(both.losses.is_empty(), "{:?}", both.losses);
    }

    #[test]
    fn a_switch_turns_on_only_when_it_stays_within_the_request() {
        let read_only = restrict(
            AgentSoftware::CursorCli,
            ToolRestriction::ReadOnlySwitch,
            &request(None, &[], true),
        )
        .expect("the switch removes exactly edit, write and shell, plus MCP");
        assert!(read_only.read_only);
        assert_eq!(read_only.losses.len(), 1, "{:?}", read_only.losses);
        assert!(read_only.losses[0].starts_with("mcp"));

        let narrower = restrict(
            AgentSoftware::CursorCli,
            ToolRestriction::ReadOnlySwitch,
            &request(None, &["shell"], false),
        )
        .expect("the switch is narrower");
        assert!(narrower.read_only);
        assert_eq!(
            narrower.losses.len(),
            3,
            "edit, write and MCP: {:?}",
            narrower.losses
        );

        let wider = restrict(
            AgentSoftware::CursorCli,
            ToolRestriction::ReadOnlySwitch,
            &request(Some(&["read", "search"]), &[], false),
        );
        let Err(Wider(reason)) = wider else {
            panic!("read+search is narrower than the switch: {wider:?}");
        };
        assert!(
            reason.contains("web-fetch") && reason.contains("web-search"),
            "{reason}"
        );
    }

    #[test]
    fn no_restriction_delivers_only_an_unrestricted_request() {
        assert_eq!(
            restrict(
                AgentSoftware::Codex,
                ToolRestriction::None,
                &request(None, &[], false)
            ),
            Ok(NativeTools::default())
        );
        assert!(
            restrict(
                AgentSoftware::Codex,
                ToolRestriction::None,
                &request(None, &[], true)
            )
            .is_err()
        );
    }
}
