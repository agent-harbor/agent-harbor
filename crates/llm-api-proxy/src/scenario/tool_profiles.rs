// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tool profiles for different coding agents
//!
//! This module implements the tool profile system equivalent to the Python server.py
//! tools_mapping, providing agent-specific tool mappings and validation.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

// Re-export AgentSoftware as the agent type for tool profiles
pub use ah_domain_types::AgentSoftware;

/// Tool mapping entry for a specific scenario tool event
/// ZCode's first-party tools, as 0.18.0 (tag `v4.0.0`) declares them in its
/// first `/v1/messages` request (`agent-requests/zcode/0.18.0/tools.json`).
/// The bundled-plugin MCP tools (`mcp__node_repl__*`, `mcp__plugin_*`) are
/// left out: no scenario event maps onto them.
pub const ZCODE_TOOLS: &[&str] = &[
    "Agent",
    "AskUserQuestion",
    "Bash",
    "CreateSession",
    "Edit",
    "EnterPlanMode",
    "ExitPlanMode",
    "ForkSession",
    "InterruptSession",
    "ListModels",
    "ListSessions",
    "Read",
    "ReadSession",
    "RenameSession",
    "SendMessage",
    "SendToSession",
    "Skill",
    "TaskOutput",
    "TaskStop",
    "TodoRead",
    "TodoWrite",
    "WaitSessions",
    "WebFetch",
    "Write",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolMapping {
    /// Agent-specific tool name
    pub name: String,
    /// Whether this uses direct mapping (vs template-based)
    pub direct: bool,
    /// Argument mapping from scenario event args to agent tool args
    pub args_map: HashMap<String, String>,
    /// Template args. For non-direct mappings these are interpreted as a
    /// template (string values may reference scenario args via `{name}`
    /// placeholders) and they replace the agent-side args entirely. For
    /// direct mappings these act as constant seeds: each key is inserted
    /// into the output args unless the scenario already supplied a value
    /// for it via `args_map`. This lets a single agent-side tool (for
    /// example Goose's `developer__text_editor`) be reached with a
    /// discriminator argument (`command: "write"` / `command: "str_replace"`)
    /// while still passing through scenario-supplied `path` / `file_text` /
    /// `old_str` / `new_str` payloads.
    pub template_args: Option<HashMap<String, serde_yaml::Value>>,
}

/// Tool profiles for all supported agents
#[derive(Debug)]
pub struct ToolProfiles {
    /// Valid tool names for each agent
    pub valid_tools: HashMap<AgentSoftware, std::collections::HashSet<String>>,
    /// Tool mappings from scenario event types to agent-specific implementations
    pub tool_mappings: HashMap<AgentSoftware, HashMap<String, ToolMapping>>,
    /// Workspace root used when an agent requires absolute native file-tool paths.
    workspace_root: Option<PathBuf>,
}

impl Default for ToolProfiles {
    fn default() -> Self {
        Self::new()
    }
}

/// The data a generated `python3 -c` command operates on, handed to it as
/// base64 command-line arguments (`sys.argv[1..]`) rather than embedded in
/// its code (see `ToolProfiles::python_command` for why the code may hold no
/// quote).
#[derive(Debug, Default)]
struct PythonArgs {
    /// The base64 of each value, in `sys.argv` order from `sys.argv[1]`.
    encoded: Vec<String>,
}

impl PythonArgs {
    /// A Python expression evaluating to `value`'s raw UTF-8 bytes.
    fn bytes(&mut self, value: &str) -> String {
        use base64::Engine;
        self.encoded
            .push(base64::engine::general_purpose::STANDARD.encode(value.as_bytes()));
        format!("base64.b64decode(sys.argv[{}])", self.encoded.len())
    }

    /// Like [`Self::bytes`] but decoded to a Python `str` (`decode()` is
    /// UTF-8).
    fn text(&mut self, value: &str) -> String {
        format!("{}.decode()", self.bytes(value))
    }
}

impl ToolProfiles {
    /// Create tool profiles with all supported agent mappings
    pub fn new() -> Self {
        Self::new_with_workspace_root(None)
    }

    /// Create tool profiles with a workspace root for agent-native file tools.
    pub fn with_workspace_root(workspace_root: impl Into<PathBuf>) -> Self {
        Self::new_with_workspace_root(Some(workspace_root.into()))
    }

    fn new_with_workspace_root(workspace_root: Option<PathBuf>) -> Self {
        let mut profiles = Self {
            valid_tools: HashMap::new(),
            tool_mappings: HashMap::new(),
            workspace_root: workspace_root.map(Self::normalize_workspace_root),
        };

        profiles.initialize_codex_tools();
        profiles.initialize_claude_tools();
        profiles.initialize_other_agents();

        profiles
    }

    /// Get valid tools for an agent
    pub fn get_valid_tools(
        &self,
        agent: AgentSoftware,
    ) -> Option<&std::collections::HashSet<String>> {
        self.valid_tools.get(&agent)
    }

    /// Get tool mapping for an agent and scenario event type
    pub fn get_tool_mapping(
        &self,
        agent: AgentSoftware,
        scenario_event_type: &str,
    ) -> Option<&ToolMapping> {
        self.tool_mappings.get(&agent)?.get(scenario_event_type)
    }

    /// Validate if a tool name is valid for the given agent
    pub fn is_valid_tool(&self, agent: AgentSoftware, tool_name: &str) -> bool {
        self.valid_tools
            .get(&agent)
            .map(|tools| tools.contains(tool_name))
            .unwrap_or(false)
    }

    /// Get valid tools for an agent (returns empty set if agent not found)
    pub fn valid_tools_for_agent_type(
        &self,
        agent: AgentSoftware,
    ) -> std::collections::HashSet<String> {
        self.valid_tools.get(&agent).cloned().unwrap_or_default()
    }

    /// Map scenario tool event to agent-specific tool call
    pub fn map_tool_call(
        &self,
        agent: AgentSoftware,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
    ) -> Option<super::ToolCall> {
        self.map_tool_call_with_id(agent, scenario_event_type, scenario_args, None)
    }

    /// Map a scenario tool event to an agent-native tool call, optionally
    /// using a stable call ID from the scenario's `toolCallId` field.
    /// When `scenario_call_id` is None, a random UUID is generated.
    pub fn map_tool_call_with_id(
        &self,
        agent: AgentSoftware,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
    ) -> Option<super::ToolCall> {
        if agent == AgentSoftware::Codex {
            if let Some(call) =
                self.map_codex_tool_call(scenario_event_type, scenario_args, scenario_call_id)
            {
                return Some(call);
            }
        }
        // ZCode's file, shell and question tools are Claude Code's, name for
        // name and argument for argument (`agent-requests/zcode/0.18.0/
        // tools.json`), so both take the same mapping.
        if matches!(agent, AgentSoftware::Claude | AgentSoftware::Zcode) {
            if let Some(call) =
                self.map_claude_tool_call(scenario_event_type, scenario_args, scenario_call_id)
            {
                return Some(call);
            }
        }
        if agent == AgentSoftware::Copilot {
            if let Some(call) =
                self.map_copilot_tool_call(scenario_event_type, scenario_args, scenario_call_id)
            {
                return Some(call);
            }
        }
        if agent == AgentSoftware::Gemini {
            if let Some(call) =
                self.map_gemini_tool_call(scenario_event_type, scenario_args, scenario_call_id)
            {
                return Some(call);
            }
        }
        if agent == AgentSoftware::Qwen {
            if let Some(call) =
                self.map_qwen_tool_call(scenario_event_type, scenario_args, scenario_call_id)
            {
                return Some(call);
            }
        }
        if agent == AgentSoftware::Opencode {
            if let Some(call) =
                self.map_opencode_tool_call(scenario_event_type, scenario_args, scenario_call_id)
            {
                return Some(call);
            }
        }
        if agent == AgentSoftware::Grok {
            if let Some(call) =
                self.map_grok_tool_call(scenario_event_type, scenario_args, scenario_call_id)
            {
                return Some(call);
            }
        }
        if agent == AgentSoftware::AntiGravity {
            if let Some(call) =
                self.map_antigravity_tool_call(scenario_event_type, scenario_args, scenario_call_id)
            {
                return Some(call);
            }
        }
        if agent == AgentSoftware::Muse {
            if let Some(call) =
                Self::map_muse_tool_call(scenario_event_type, scenario_args, scenario_call_id)
            {
                return Some(call);
            }
        }
        if agent == AgentSoftware::MinimaxCode {
            if let Some(call) = self.map_minimax_code_tool_call(
                scenario_event_type,
                scenario_args,
                scenario_call_id,
            ) {
                return Some(call);
            }
        }

        let mapping = self.get_tool_mapping(agent, scenario_event_type)?;

        if mapping.direct {
            // Direct mapping - use the mapped tool name and remap arguments
            let mut mapped_args = HashMap::new();
            for (scenario_key, agent_key) in &mapping.args_map {
                if let Some(value) = scenario_args.get(scenario_key) {
                    mapped_args.insert(agent_key.clone(), value.clone());
                }
            }

            // Include any unmapped arguments
            for (key, value) in scenario_args {
                if !mapping.args_map.contains_key(key) {
                    mapped_args.insert(key.clone(), value.clone());
                }
            }

            // `template_args` on a direct mapping seeds constant arguments
            // (e.g. a `command` discriminator for tools like Goose's
            // `developer__text_editor` that overload one tool name with
            // multiple operations). Scenario-supplied values take precedence,
            // matching the docs on `ToolMapping::template_args`.
            if let Some(template_args) = mapping.template_args.as_ref() {
                for (key, value) in template_args {
                    mapped_args.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }

            let id = scenario_call_id
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("call_{}", uuid::Uuid::new_v4()));
            Some(super::ToolCall {
                id,
                name: mapping.name.clone(),
                args: mapped_args,
            })
        } else {
            // Template-based mapping (typically run_terminal_cmd with command templates)
            let template_args = mapping.template_args.as_ref()?;

            // Normalize scenario arg names using args_map before template substitution.
            // This allows scenarios to use either canonical names (path, text) or
            // agent-specific names (file_path, content) — the args_map maps aliases
            // back to the canonical placeholder names used in templates.
            let normalized_args: HashMap<String, serde_yaml::Value> = if mapping.args_map.is_empty()
            {
                scenario_args.clone()
            } else {
                let mut normalized = HashMap::new();
                for (key, value) in scenario_args {
                    if let Some(canonical) = mapping.args_map.get(key) {
                        normalized.insert(canonical.clone(), value.clone());
                    } else {
                        normalized.insert(key.clone(), value.clone());
                    }
                }
                normalized
            };

            // Substitute scenario args into the template
            let mut mapped_args = HashMap::new();
            for (key, value) in template_args {
                if let serde_yaml::Value::String(template) = value {
                    // String template substitution
                    let substituted = self.substitute_template(template, &normalized_args);
                    mapped_args.insert(key.clone(), serde_yaml::Value::String(substituted));
                } else {
                    mapped_args.insert(key.clone(), value.clone());
                }
            }

            let id = scenario_call_id
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("call_{}", uuid::Uuid::new_v4()));
            Some(super::ToolCall {
                id,
                name: mapping.name.clone(),
                args: mapped_args,
            })
        }
    }

    fn map_codex_tool_call(
        &self,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
    ) -> Option<super::ToolCall> {
        let id = Self::tool_call_id(scenario_call_id);

        // Codex 0.131+ renamed `exec_command` -> `shell_command` (and its `cmd`
        // argument to `command`). Codex 0.144.x no longer emits a `tools` array
        // on the wire for reconciliation to observe — every /v1/responses
        // request omits `tools` and relies on server-side tool profiles — so
        // the mock proxy must default to the current native tool names.
        //
        // Older codex builds that DO declare `exec_command` in their `tools`
        // array still work end-to-end: `reconcile_tool_call` sees the alias
        // group `[exec_command, shell_command]`, rewrites `name` back to
        // `exec_command`, and renames `command` -> `cmd` via
        // `shell_command_arg_key`. The reconciliation coverage lives in
        // `map_tool_call_for_declared_keeps_codex_exec_command_on_older_codex`.
        const CODEX_SHELL_TOOL: &str = "shell_command";
        const CODEX_SHELL_CMD_KEY: &str = "command";

        match scenario_event_type {
            "writeFile" | "write_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let content = Self::first_string_arg(scenario_args, &["content", "text"])?;
                Some(super::ToolCall {
                    id,
                    name: CODEX_SHELL_TOOL.to_string(),
                    args: HashMap::from([
                        (
                            CODEX_SHELL_CMD_KEY.to_string(),
                            serde_yaml::Value::String(Self::python_write_file_command(
                                path, content,
                            )),
                        ),
                        ("login".to_string(), serde_yaml::Value::Bool(false)),
                    ]),
                })
            }
            "editFile" | "edit_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let old_string = Self::first_string_arg(scenario_args, &["old_string", "old_str"])?;
                let new_string = Self::first_string_arg(scenario_args, &["new_string", "new_str"])?;
                let replace_all = scenario_args
                    .get("replace_all")
                    .and_then(serde_yaml::Value::as_bool)
                    .unwrap_or(false);
                Some(super::ToolCall {
                    id,
                    name: CODEX_SHELL_TOOL.to_string(),
                    args: HashMap::from([
                        (
                            CODEX_SHELL_CMD_KEY.to_string(),
                            serde_yaml::Value::String(Self::python_replace_file_command(
                                path,
                                old_string,
                                new_string,
                                replace_all,
                            )),
                        ),
                        ("login".to_string(), serde_yaml::Value::Bool(false)),
                    ]),
                })
            }
            "agentEdits" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let command = if let Some(content) =
                    Self::first_string_arg(scenario_args, &["content", "text"])
                {
                    Self::python_write_file_command(path, content)
                } else {
                    Self::file_exists_command(path)
                };
                Some(super::ToolCall {
                    id,
                    name: CODEX_SHELL_TOOL.to_string(),
                    args: HashMap::from([
                        (
                            CODEX_SHELL_CMD_KEY.to_string(),
                            serde_yaml::Value::String(command),
                        ),
                        ("login".to_string(), serde_yaml::Value::Bool(false)),
                    ]),
                })
            }
            "runCmd" => {
                let command = Self::first_string_arg(scenario_args, &["command", "cmd"])?;
                let mut args = HashMap::from([(
                    CODEX_SHELL_CMD_KEY.to_string(),
                    serde_yaml::Value::String(command.to_string()),
                )]);
                if let Some(workdir) = Self::first_string_arg(scenario_args, &["workdir", "cwd"]) {
                    // Keep the historical `workdir` key: `reconcile_tool_call`
                    // does not currently know how to rename it to `cwd` on
                    // codex 0.131+, and the current codex shell handler still
                    // accepts `workdir` alongside `cwd`.
                    args.insert(
                        "workdir".to_string(),
                        serde_yaml::Value::String(workdir.to_string()),
                    );
                }
                if let Some(value) = scenario_args.get("yield_time_ms") {
                    args.insert("yield_time_ms".to_string(), value.clone());
                }
                if let Some(value) = scenario_args.get("max_output_tokens") {
                    args.insert("max_output_tokens".to_string(), value.clone());
                }

                Some(super::ToolCall {
                    id,
                    name: CODEX_SHELL_TOOL.to_string(),
                    args,
                })
            }
            // Genuine agent-initiated question tool (Agent-Question-Automation
            // M10): the proxy scripts Codex's `request_user_input` as a
            // pass-through tool call. `map_tool_call_with_id`'s caller has
            // already shaped the tool-input `args` (the `questions` array) via
            // the capability shaper; emit them verbatim under the genuine tool
            // name so a real Codex sees exactly the captured schema shape.
            "request_user_input" => Some(super::ToolCall {
                id,
                name: "request_user_input".to_string(),
                args: scenario_args.clone(),
            }),
            "send_message" => Some(super::ToolCall {
                id,
                name: "send_message".to_string(),
                args: scenario_args.clone(),
            }),
            "wait_agent" => Some(super::ToolCall {
                id,
                name: "wait_agent".to_string(),
                args: scenario_args.clone(),
            }),
            "interrupt_agent" => Some(super::ToolCall {
                id,
                name: "interrupt_agent".to_string(),
                args: scenario_args.clone(),
            }),
            "close_agent" => Some(super::ToolCall {
                id,
                name: "close_agent".to_string(),
                args: scenario_args.clone(),
            }),
            _ => None,
        }
    }

    fn map_claude_tool_call(
        &self,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
    ) -> Option<super::ToolCall> {
        let id = Self::tool_call_id(scenario_call_id);

        match scenario_event_type {
            "readFile" | "read_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let file_path = self.resolve_workspace_relative_path(path);
                Some(super::ToolCall {
                    id,
                    name: "Read".to_string(),
                    args: HashMap::from([(
                        "file_path".to_string(),
                        serde_yaml::Value::String(file_path),
                    )]),
                })
            }
            "writeFile" | "write_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let content = Self::first_string_arg(scenario_args, &["content", "text"])?;
                let file_path = self.resolve_workspace_relative_path(path);
                Some(super::ToolCall {
                    id,
                    name: "Write".to_string(),
                    args: HashMap::from([
                        (
                            "file_path".to_string(),
                            serde_yaml::Value::String(file_path),
                        ),
                        (
                            "content".to_string(),
                            serde_yaml::Value::String(content.to_string()),
                        ),
                    ]),
                })
            }
            "editFile" | "edit_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let old_string = Self::first_string_arg(scenario_args, &["old_string", "old_str"])?;
                let new_string = Self::first_string_arg(scenario_args, &["new_string", "new_str"])?;
                let file_path = self.resolve_workspace_relative_path(path);
                let mut args = HashMap::from([
                    (
                        "file_path".to_string(),
                        serde_yaml::Value::String(file_path),
                    ),
                    (
                        "old_string".to_string(),
                        serde_yaml::Value::String(old_string.to_string()),
                    ),
                    (
                        "new_string".to_string(),
                        serde_yaml::Value::String(new_string.to_string()),
                    ),
                ]);
                if let Some(replace_all) = scenario_args.get("replace_all") {
                    args.insert("replace_all".to_string(), replace_all.clone());
                }
                Some(super::ToolCall {
                    id,
                    name: "Edit".to_string(),
                    args,
                })
            }
            "agentEdits" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                if let Some(content) = Self::first_string_arg(scenario_args, &["content", "text"]) {
                    Some(super::ToolCall {
                        id,
                        name: "Write".to_string(),
                        args: HashMap::from([
                            (
                                "file_path".to_string(),
                                serde_yaml::Value::String(path.to_string()),
                            ),
                            (
                                "content".to_string(),
                                serde_yaml::Value::String(content.to_string()),
                            ),
                        ]),
                    })
                } else {
                    Some(super::ToolCall {
                        id,
                        name: "Bash".to_string(),
                        args: HashMap::from([
                            (
                                "command".to_string(),
                                serde_yaml::Value::String(Self::file_exists_command(
                                    &self.resolve_workspace_relative_path(path),
                                )),
                            ),
                            (
                                "description".to_string(),
                                serde_yaml::Value::String("Verify edited file exists".to_string()),
                            ),
                        ]),
                    })
                }
            }
            // Genuine agent-initiated question tool (Agent-Question-Automation):
            // the proxy scripts Claude's `AskUserQuestion` as a pass-through tool
            // call — `question_tool_use_for` / the capability shaper has already
            // shaped the tool-input `args` (the `questions` array) — so emit them
            // verbatim under the genuine tool name. Without this case the tool call
            // falls through to `_ => None` and `process_response_parts` SILENTLY
            // DROPS it, so real Claude receives an empty end_turn and never renders
            // the question (mirrors the Codex `request_user_input` pass-through).
            "AskUserQuestion" => Some(super::ToolCall {
                id,
                name: "AskUserQuestion".to_string(),
                args: scenario_args.clone(),
            }),
            _ => None,
        }
    }

    fn map_copilot_tool_call(
        &self,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
    ) -> Option<super::ToolCall> {
        let id = Self::tool_call_id(scenario_call_id);

        match scenario_event_type {
            "writeFile" | "write_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let content = Self::first_string_arg(scenario_args, &["text", "content"])?;
                let path = self.copilot_patch_path(path)?;
                Some(super::ToolCall {
                    id,
                    name: "apply_patch".to_string(),
                    args: HashMap::from([(
                        "input".to_string(),
                        serde_yaml::Value::String(Self::copilot_add_file_patch(&path, content)),
                    )]),
                })
            }
            "readFile" | "read_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let path = self.resolve_copilot_native_file_path(path);
                Some(super::ToolCall {
                    id,
                    name: "view".to_string(),
                    args: HashMap::from([("path".to_string(), serde_yaml::Value::String(path))]),
                })
            }
            "editFile" | "edit_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let old_str = Self::first_string_arg(scenario_args, &["old_string", "old_str"])?;
                let new_str = Self::first_string_arg(scenario_args, &["new_string", "new_str"])?;
                let path = self.copilot_patch_path(path)?;
                Some(super::ToolCall {
                    id,
                    name: "apply_patch".to_string(),
                    args: HashMap::from([(
                        "input".to_string(),
                        serde_yaml::Value::String(Self::copilot_update_file_patch(
                            &path, old_str, new_str,
                        )),
                    )]),
                })
            }
            "runCmd" | "run_command" => {
                let command = Self::first_string_arg(scenario_args, &["command", "cmd"])?;
                let description = Self::first_string_arg(scenario_args, &["description"])
                    .unwrap_or("Run command");
                Some(super::ToolCall {
                    id,
                    name: "bash".to_string(),
                    args: HashMap::from([
                        (
                            "command".to_string(),
                            serde_yaml::Value::String(command.to_string()),
                        ),
                        (
                            "description".to_string(),
                            serde_yaml::Value::String(description.to_string()),
                        ),
                        (
                            "mode".to_string(),
                            serde_yaml::Value::String("sync".to_string()),
                        ),
                    ]),
                })
            }
            // The scenario's generic "the agent edited these files" step.
            //
            // Every loop-mode scenario expresses the documents a phase leaves
            // behind as `agentEdits`, and an agent family with no case here does
            // not merely lose the mapping: `generate_response_parts` falls back
            // to a tool call literally named `edit_file`, which Copilot answers
            // with `Tool 'edit_file' does not exist.` — the session then writes
            // nothing and the loop fails reading a file that was never created.
            //
            // Copilot 1.0.80 advertises exactly one file-mutating tool,
            // `apply_patch`, and its patch language distinguishes creating a
            // file from changing one: `*** Add File` REFUSES a path that already
            // exists. `agentEdits` carries only a path and the file's whole new
            // body, so which of the two is required is a fact about the
            // WORKSPACE, not about the step — and the proxy already knows the
            // workspace root, so it is read from disk rather than guessed. An
            // `Add File` emitted over an existing document is rejected by the
            // CLI and the loop then reads the stale text, which is the harder
            // failure to see: the file is there, it is simply the old one.
            "agentEdits" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let resolved = self.resolve_copilot_native_file_path(path);
                let Some(content) = Self::first_string_arg(scenario_args, &["content", "text"])
                else {
                    // The simple form declares a path and a line count but no
                    // body, so there is nothing to write — only the claim that
                    // the file is there to check. `view` is that check: it is
                    // Copilot's own read tool and it FAILS on a path that does
                    // not exist, so a step that lied still fails the run.
                    return Some(super::ToolCall {
                        id,
                        name: "view".to_string(),
                        args: HashMap::from([(
                            "path".to_string(),
                            serde_yaml::Value::String(resolved),
                        )]),
                    });
                };
                let patch_path = self.copilot_patch_path(&resolved)?;
                // Only an ABSOLUTE path names the same file for the proxy and
                // for the agent. A relative one would be read against the
                // PROXY's working directory, which is a different place, and
                // the answer to "does this already exist?" would be about the
                // wrong file — so it is left to `Add File`, the behaviour
                // before a workspace root was known.
                let existing = Path::new(&resolved)
                    .is_absolute()
                    .then(|| std::fs::read_to_string(&resolved).ok())
                    .flatten();
                let patch = match existing {
                    // Replacing a file whole is spelled as one hunk that
                    // deletes every line it has and adds every line it should
                    // have. The `-` side is read back from the file itself, so
                    // the context the CLI verifies is the context on disk.
                    Some(existing) => {
                        Self::copilot_update_file_patch(&patch_path, &existing, content)
                    }
                    None => Self::copilot_add_file_patch(&patch_path, content),
                };
                Some(super::ToolCall {
                    id,
                    name: "apply_patch".to_string(),
                    args: HashMap::from([("input".to_string(), serde_yaml::Value::String(patch))]),
                })
            }
            _ => None,
        }
    }

    fn map_gemini_tool_call(
        &self,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
    ) -> Option<super::ToolCall> {
        let id = Self::tool_call_id(scenario_call_id);

        match scenario_event_type {
            "writeFile" | "write_file" => {
                let file_path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let content = Self::first_string_arg(scenario_args, &["text", "content"])?;
                Some(super::ToolCall {
                    id,
                    name: "write_file".to_string(),
                    args: HashMap::from([
                        (
                            "file_path".to_string(),
                            serde_yaml::Value::String(
                                self.resolve_workspace_relative_path_for_gemini(file_path),
                            ),
                        ),
                        (
                            "content".to_string(),
                            serde_yaml::Value::String(content.to_string()),
                        ),
                    ]),
                })
            }
            // The scenario's generic "the agent edited these files" step.
            //
            // Every loop-mode scenario expresses the documents a phase leaves
            // behind as `agentEdits`, so an agent family with no case here does
            // not merely lose the mapping: `generate_response_parts` falls back
            // to a tool call literally named `edit_file`, which Gemini answers
            // with `Tool "edit_file" not found. Did you mean one of:
            // "write_file", "read_file", "replace"?` — the session then writes
            // nothing and the loop fails reading a file that was never created.
            "agentEdits" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let file_path = self.resolve_workspace_relative_path_for_gemini(path);
                if let Some(content) = Self::first_string_arg(scenario_args, &["content", "text"]) {
                    Some(super::ToolCall {
                        id,
                        name: "write_file".to_string(),
                        args: HashMap::from([
                            (
                                "file_path".to_string(),
                                serde_yaml::Value::String(file_path),
                            ),
                            (
                                "content".to_string(),
                                serde_yaml::Value::String(content.to_string()),
                            ),
                        ]),
                    })
                } else {
                    Some(super::ToolCall {
                        id,
                        name: "run_shell_command".to_string(),
                        args: HashMap::from([
                            (
                                "command".to_string(),
                                serde_yaml::Value::String(Self::file_exists_command(&file_path)),
                            ),
                            (
                                "description".to_string(),
                                serde_yaml::Value::String("Verify edited file exists".to_string()),
                            ),
                        ]),
                    })
                }
            }
            "readFile" | "read_file" => {
                let file_path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                Some(super::ToolCall {
                    id,
                    name: "read_file".to_string(),
                    args: HashMap::from([(
                        "file_path".to_string(),
                        serde_yaml::Value::String(
                            self.resolve_workspace_relative_path_for_gemini(file_path),
                        ),
                    )]),
                })
            }
            "editFile" | "edit_file" => {
                let file_path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let old_string = Self::first_string_arg(scenario_args, &["old_string", "old_str"])?;
                let new_string = Self::first_string_arg(scenario_args, &["new_string", "new_str"])?;
                let instruction = Self::first_string_arg(scenario_args, &["instruction"])
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("Replace text in {file_path}."));
                let mut args = HashMap::from([
                    (
                        "file_path".to_string(),
                        serde_yaml::Value::String(
                            self.resolve_workspace_relative_path_for_gemini(file_path),
                        ),
                    ),
                    (
                        "instruction".to_string(),
                        serde_yaml::Value::String(instruction),
                    ),
                    (
                        "old_string".to_string(),
                        serde_yaml::Value::String(old_string.to_string()),
                    ),
                    (
                        "new_string".to_string(),
                        serde_yaml::Value::String(new_string.to_string()),
                    ),
                ]);
                if let Some(value) = scenario_args.get("allow_multiple") {
                    args.insert("allow_multiple".to_string(), value.clone());
                }
                Some(super::ToolCall {
                    id,
                    name: "replace".to_string(),
                    args,
                })
            }
            "runCmd" | "run_command" => {
                let command = Self::first_string_arg(scenario_args, &["command", "cmd"])?;
                let mut args = HashMap::from([(
                    "command".to_string(),
                    serde_yaml::Value::String(command.to_string()),
                )]);
                if let Some(description) = Self::first_string_arg(scenario_args, &["description"]) {
                    args.insert(
                        "description".to_string(),
                        serde_yaml::Value::String(description.to_string()),
                    );
                }
                if let Some(dir_path) = Self::first_string_arg(scenario_args, &["dir_path", "cwd"])
                {
                    args.insert(
                        "dir_path".to_string(),
                        serde_yaml::Value::String(dir_path.to_string()),
                    );
                }
                // Gemini CLI's own background parameters, passed through as the
                // scenario gives them, so a probe can script a command the agent
                // backgrounds itself (`tests/scenarios/agent-background/gemini-cli/`,
                // BG1 of milestones/2026-12-18-Agent-Backgrounding.milestones.org).
                for key in ["is_background", "delay_ms"] {
                    if let Some(value) = scenario_args.get(key) {
                        args.insert(key.to_string(), value.clone());
                    }
                }
                Some(super::ToolCall {
                    id,
                    name: "run_shell_command".to_string(),
                    args,
                })
            }
            // Directory listing / glob. Gemini's dedicated `glob` tool takes a
            // `pattern`; the scenario's `listDir` (with a `pattern` and/or
            // `path`) maps to it (mirrors opencode's listDir -> glob).
            "listDir" | "list_directory" | "glob" => {
                let pattern =
                    Self::first_string_arg(scenario_args, &["pattern", "path", "dir_path"])?;
                Some(super::ToolCall {
                    id,
                    name: "glob".to_string(),
                    args: HashMap::from([(
                        "pattern".to_string(),
                        serde_yaml::Value::String(pattern.to_string()),
                    )]),
                })
            }
            // Content search. Gemini's `grep_search` takes a `pattern` (+ optional
            // `path` / `include`).
            "grep" | "grep_search" | "search" => {
                let pattern = Self::first_string_arg(scenario_args, &["pattern", "query"])?;
                let mut args = HashMap::from([(
                    "pattern".to_string(),
                    serde_yaml::Value::String(pattern.to_string()),
                )]);
                if let Some(path) = Self::first_string_arg(scenario_args, &["path", "dir_path"]) {
                    args.insert(
                        "path".to_string(),
                        serde_yaml::Value::String(path.to_string()),
                    );
                }
                if let Some(include) = Self::first_string_arg(scenario_args, &["include", "glob"]) {
                    args.insert(
                        "include".to_string(),
                        serde_yaml::Value::String(include.to_string()),
                    );
                }
                Some(super::ToolCall {
                    id,
                    name: "grep_search".to_string(),
                    args,
                })
            }
            // Genuine agent-initiated question tool: Gemini CLI's `ask_user`,
            // scripted as a pass-through tool call (the capability shaper already
            // shaped the tool-input `args`). Without this case the call falls to
            // `_ => None` and `process_response_parts` SILENTLY DROPS it (the same
            // bug that blocked RA-Claude's `AskUserQuestion`).
            "ask_user" => Some(super::ToolCall {
                id,
                name: "ask_user".to_string(),
                args: scenario_args.clone(),
            }),
            _ => None,
        }
    }

    fn map_qwen_tool_call(
        &self,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
    ) -> Option<super::ToolCall> {
        let id = Self::tool_call_id(scenario_call_id);

        match scenario_event_type {
            "writeFile" | "write_file" => {
                let file_path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let content = Self::first_string_arg(scenario_args, &["text", "content"])?;
                let file_path = self.resolve_workspace_relative_path(file_path);
                Some(super::ToolCall {
                    id,
                    name: "write_file".to_string(),
                    args: HashMap::from([
                        (
                            "file_path".to_string(),
                            serde_yaml::Value::String(file_path),
                        ),
                        (
                            "content".to_string(),
                            serde_yaml::Value::String(content.to_string()),
                        ),
                    ]),
                })
            }
            "readFile" | "read_file" => {
                let file_path =
                    Self::first_string_arg(scenario_args, &["path", "file_path", "absolute_path"])?;
                let file_path = self.resolve_workspace_relative_path(file_path);
                Some(super::ToolCall {
                    id,
                    name: "read_file".to_string(),
                    args: HashMap::from([(
                        "absolute_path".to_string(),
                        serde_yaml::Value::String(file_path),
                    )]),
                })
            }
            "editFile" | "edit_file" => {
                let file_path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let old_string = Self::first_string_arg(scenario_args, &["old_string", "old_str"])?;
                let new_string = Self::first_string_arg(scenario_args, &["new_string", "new_str"])?;
                let file_path = self.resolve_workspace_relative_path(file_path);
                let mut args = HashMap::from([
                    (
                        "file_path".to_string(),
                        serde_yaml::Value::String(file_path),
                    ),
                    (
                        "old_string".to_string(),
                        serde_yaml::Value::String(old_string.to_string()),
                    ),
                    (
                        "new_string".to_string(),
                        serde_yaml::Value::String(new_string.to_string()),
                    ),
                ]);
                if let Some(replace_all) = scenario_args.get("replace_all") {
                    args.insert("replace_all".to_string(), replace_all.clone());
                }
                Some(super::ToolCall {
                    id,
                    name: "edit".to_string(),
                    args,
                })
            }
            // Genuine agent-initiated question tool: Qwen Code (a Gemini CLI fork)
            // uses `ask_user_question` (Claude-shaped schema; NOT Gemini's
            // `ask_user`), captured from qwen-code 0.14.5. Pass it through so it is
            // not dropped.
            "ask_user_question" => Some(super::ToolCall {
                id,
                name: "ask_user_question".to_string(),
                args: scenario_args.clone(),
            }),
            _ => None,
        }
    }

    fn map_opencode_tool_call(
        &self,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
    ) -> Option<super::ToolCall> {
        let id = Self::tool_call_id(scenario_call_id);

        match scenario_event_type {
            "readFile" | "read_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                Some(super::ToolCall {
                    id,
                    name: "read".to_string(),
                    args: HashMap::from([(
                        "filePath".to_string(),
                        serde_yaml::Value::String(
                            self.resolve_workspace_relative_path_for_opencode(path),
                        ),
                    )]),
                })
            }
            "writeFile" | "write_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let content = Self::first_string_arg(scenario_args, &["content", "text"])?;
                Some(super::ToolCall {
                    id,
                    name: "write".to_string(),
                    args: HashMap::from([
                        (
                            "filePath".to_string(),
                            serde_yaml::Value::String(
                                self.resolve_workspace_relative_path_for_opencode(path),
                            ),
                        ),
                        (
                            "content".to_string(),
                            serde_yaml::Value::String(content.to_string()),
                        ),
                    ]),
                })
            }
            "editFile" | "edit_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let old_string = Self::first_string_arg(scenario_args, &["old_string", "old_str"])?;
                let new_string = Self::first_string_arg(scenario_args, &["new_string", "new_str"])?;
                let mut args = HashMap::from([
                    (
                        "filePath".to_string(),
                        serde_yaml::Value::String(
                            self.resolve_workspace_relative_path_for_opencode(path),
                        ),
                    ),
                    (
                        "oldString".to_string(),
                        serde_yaml::Value::String(old_string.to_string()),
                    ),
                    (
                        "newString".to_string(),
                        serde_yaml::Value::String(new_string.to_string()),
                    ),
                ]);
                if let Some(replace_all) = scenario_args.get("replace_all") {
                    args.insert("replaceAll".to_string(), replace_all.clone());
                }
                Some(super::ToolCall {
                    id,
                    name: "edit".to_string(),
                    args,
                })
            }
            "agentEdits" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let resolved_path = self.resolve_workspace_relative_path_for_opencode(path);
                if let Some(content) = Self::first_string_arg(scenario_args, &["content", "text"]) {
                    Some(super::ToolCall {
                        id,
                        name: "write".to_string(),
                        args: HashMap::from([
                            (
                                "filePath".to_string(),
                                serde_yaml::Value::String(resolved_path),
                            ),
                            (
                                "content".to_string(),
                                serde_yaml::Value::String(content.to_string()),
                            ),
                        ]),
                    })
                } else {
                    Some(super::ToolCall {
                        id,
                        name: "bash".to_string(),
                        args: HashMap::from([
                            (
                                "command".to_string(),
                                serde_yaml::Value::String(Self::file_exists_command(
                                    &resolved_path,
                                )),
                            ),
                            (
                                "description".to_string(),
                                serde_yaml::Value::String("Verify edited file exists".to_string()),
                            ),
                        ]),
                    })
                }
            }
            "runCmd" | "run_command" => {
                let command = Self::first_string_arg(scenario_args, &["command", "cmd"])?;
                let description = Self::first_string_arg(scenario_args, &["description"])
                    .unwrap_or("Run command");
                let mut args = HashMap::from([
                    (
                        "command".to_string(),
                        serde_yaml::Value::String(command.to_string()),
                    ),
                    (
                        "description".to_string(),
                        serde_yaml::Value::String(description.to_string()),
                    ),
                ]);
                if let Some(timeout) = scenario_args.get("timeout") {
                    args.insert("timeout".to_string(), timeout.clone());
                }
                if let Some(workdir) = Self::first_string_arg(scenario_args, &["workdir", "cwd"]) {
                    args.insert(
                        "workdir".to_string(),
                        serde_yaml::Value::String(workdir.to_string()),
                    );
                }

                Some(super::ToolCall {
                    id,
                    name: "bash".to_string(),
                    args,
                })
            }
            _ => None,
        }
    }

    /// Map scenario tool events to Grok Build CLI native tool names.
    ///
    /// Grok v0.2.x advertises lowercase Responses API tools
    /// (`read_file`, `write`, `search_replace`, `run_terminal_command`).
    /// Native argument keys use `target_file` (read_file) and `file_path`
    /// (write / search_replace) plus `command` (run_terminal_command).
    ///
    /// Note: Grok's `write` tool schema switched its path-argument key from
    /// camelCase `filePath` (v0.2.73 and earlier) to snake_case `file_path`
    /// (v0.2.82+). The current mapping targets the newer schema; emitting
    /// `filePath` against a v0.2.82 binary causes tool-argument parsing to
    /// fail with `missing field \`file_path\``, which in scenario mode
    /// surfaces upstream as `serialization error: missing field \`code\``
    /// (Grok cannot deserialize the resulting `response.failed` event).
    fn map_grok_tool_call(
        &self,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
    ) -> Option<super::ToolCall> {
        let id = Self::tool_call_id(scenario_call_id);

        match scenario_event_type {
            "readFile" | "read_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                Some(super::ToolCall {
                    id,
                    name: "read_file".to_string(),
                    args: HashMap::from([(
                        "target_file".to_string(),
                        serde_yaml::Value::String(self.resolve_workspace_relative_path(path)),
                    )]),
                })
            }
            "writeFile" | "write_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let content = Self::first_string_arg(scenario_args, &["content", "text"])?;
                Some(super::ToolCall {
                    id,
                    name: "write".to_string(),
                    // Grok 0.2.82+ renamed the write tool's path key from
                    // `filePath` to `file_path`; emitting the old key produces
                    // `missing field \`file_path\`` at parse time.
                    args: HashMap::from([
                        (
                            "file_path".to_string(),
                            serde_yaml::Value::String(self.resolve_workspace_relative_path(path)),
                        ),
                        (
                            "content".to_string(),
                            serde_yaml::Value::String(content.to_string()),
                        ),
                    ]),
                })
            }
            "editFile" | "edit_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let old_string = Self::first_string_arg(scenario_args, &["old_string", "old_str"])?;
                let new_string = Self::first_string_arg(scenario_args, &["new_string", "new_str"])?;
                let mut args = HashMap::from([
                    (
                        "file_path".to_string(),
                        serde_yaml::Value::String(self.resolve_workspace_relative_path(path)),
                    ),
                    (
                        "old_string".to_string(),
                        serde_yaml::Value::String(old_string.to_string()),
                    ),
                    (
                        "new_string".to_string(),
                        serde_yaml::Value::String(new_string.to_string()),
                    ),
                ]);
                if let Some(replace_all) = scenario_args.get("replace_all") {
                    args.insert("replace_all".to_string(), replace_all.clone());
                }
                Some(super::ToolCall {
                    id,
                    name: "search_replace".to_string(),
                    args,
                })
            }
            "agentEdits" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let content = Self::first_string_arg(scenario_args, &["content", "text"])?;
                Some(super::ToolCall {
                    id,
                    name: "write".to_string(),
                    args: HashMap::from([
                        (
                            "file_path".to_string(),
                            serde_yaml::Value::String(path.to_string()),
                        ),
                        (
                            "content".to_string(),
                            serde_yaml::Value::String(content.to_string()),
                        ),
                    ]),
                })
            }
            "runCmd" | "run_command" => {
                let command = Self::first_string_arg(scenario_args, &["command", "cmd"])?;
                let description = Self::first_string_arg(scenario_args, &["description"])
                    .unwrap_or("Run command");
                Some(super::ToolCall {
                    id,
                    name: "run_terminal_command".to_string(),
                    args: HashMap::from([
                        (
                            "command".to_string(),
                            serde_yaml::Value::String(command.to_string()),
                        ),
                        (
                            "description".to_string(),
                            serde_yaml::Value::String(description.to_string()),
                        ),
                    ]),
                })
            }
            "listDir" | "glob" => {
                let pattern = Self::first_string_arg(scenario_args, &["pattern", "glob_pattern"])
                    .unwrap_or("**/*");
                Some(super::ToolCall {
                    id,
                    name: "list_dir".to_string(),
                    args: HashMap::from([(
                        "target_directory".to_string(),
                        serde_yaml::Value::String(if pattern == "**/*" {
                            ".".to_string()
                        } else {
                            pattern.to_string()
                        }),
                    )]),
                })
            }
            "grep" => {
                let pattern = Self::first_string_arg(scenario_args, &["pattern"])?;
                let mut args = HashMap::from([(
                    "pattern".to_string(),
                    serde_yaml::Value::String(pattern.to_string()),
                )]);
                if let Some(path) = Self::first_string_arg(scenario_args, &["path"]) {
                    args.insert(
                        "path".to_string(),
                        serde_yaml::Value::String(path.to_string()),
                    );
                }
                if let Some(include) = Self::first_string_arg(scenario_args, &["include"]) {
                    args.insert(
                        "glob".to_string(),
                        serde_yaml::Value::String(include.to_string()),
                    );
                }
                Some(super::ToolCall {
                    id,
                    name: "grep".to_string(),
                    args,
                })
            }
            // Genuine agent-initiated question tool: Grok Build advertises
            // `ask_user_question` (Claude-shaped `questions` schema) among its
            // native tools (verified first-hand — grok 0.2.82 declares it over
            // both the Responses and chat-completions backends). The
            // Agent-Question-Automation capability model classifies grok
            // Supported over both Native and ACP transports and `build_tool_call`
            // emits the tool call as `ask_user_question`; pass it through
            // unchanged so the mock LLM's question tool call actually reaches grok
            // (otherwise it is silently dropped in `process_response_parts` and
            // grok never surfaces the question). Mirrors the Qwen
            // `ask_user_question` pass-through.
            "ask_user_question" => Some(super::ToolCall {
                id,
                name: "ask_user_question".to_string(),
                args: scenario_args.clone(),
            }),
            _ => None,
        }
    }

    /// Map a scenario tool event onto Muse Code's native tools.
    ///
    /// Muse 1.4.8 declares every tool inside one Responses `namespace` tool
    /// named `muse` (`agent-requests/muse/1.4.8/tools.json`). The call emitted
    /// here carries the bare child name (`read_file`, `bash`, …); the Responses
    /// handler adds `namespace: "muse"` from the request's declaration
    /// (`apply_openai_responses_tool_namespaces`). Verified against the real
    /// binary in M2 (specs/3rd-Party-Agents/Muse.md, "Provider wire shape"):
    /// the bare name, the bare name with `namespace: "muse"` and the dotted
    /// `muse.<name>` all dispatch, while `muse__<name>` is an unknown tool.
    ///
    /// Argument names follow the declared schemas. Relative paths stay
    /// relative: Muse resolves them from its Active Workspace Root, so no
    /// workspace-root rewriting is needed (unlike Grok or AntiGravity).
    fn map_muse_tool_call(
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
    ) -> Option<super::ToolCall> {
        let string = |value: &str| serde_yaml::Value::String(value.to_string());
        let (name, args) = match scenario_event_type {
            "readFile" | "read_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                (
                    "read_file",
                    HashMap::from([("path".to_string(), string(path))]),
                )
            }
            "writeFile" | "write_file" | "agentEdits" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let content = Self::first_string_arg(scenario_args, &["content", "text"])?;
                (
                    "write_file",
                    HashMap::from([
                        ("path".to_string(), string(path)),
                        ("content".to_string(), string(content)),
                    ]),
                )
            }
            // Muse's edit tool names its strings `find` / `replace`.
            "editFile" | "edit_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let find =
                    Self::first_string_arg(scenario_args, &["old_string", "old_str", "find"])?;
                let replace =
                    Self::first_string_arg(scenario_args, &["new_string", "new_str", "replace"])?;
                (
                    "edit_file",
                    HashMap::from([
                        ("path".to_string(), string(path)),
                        ("find".to_string(), string(find)),
                        ("replace".to_string(), string(replace)),
                    ]),
                )
            }
            // `bash` requires a `description` alongside the command.
            "runCmd" | "run_command" => {
                let command = Self::first_string_arg(scenario_args, &["command", "cmd"])?;
                let description = Self::first_string_arg(scenario_args, &["description"])
                    .unwrap_or("Run the command");
                (
                    "bash",
                    HashMap::from([
                        ("command".to_string(), string(command)),
                        ("description".to_string(), string(description)),
                    ]),
                )
            }
            // Muse's content search takes `paths` and `glob` as arrays.
            "grep" => {
                let pattern = Self::first_string_arg(scenario_args, &["pattern"])?;
                let mut args = HashMap::from([("pattern".to_string(), string(pattern))]);
                if let Some(path) = Self::first_string_arg(scenario_args, &["path"]) {
                    args.insert(
                        "paths".to_string(),
                        serde_yaml::Value::Sequence(vec![string(path)]),
                    );
                }
                if let Some(include) = Self::first_string_arg(scenario_args, &["include"]) {
                    args.insert(
                        "glob".to_string(),
                        serde_yaml::Value::Sequence(vec![string(include)]),
                    );
                }
                ("search", args)
            }
            // Muse's genuine question tool, declared by `exec
            // --user-input-auto-resolve` and by `serve` with
            // `userInputDialogs: true`; the scenario supplies its `questions`
            // verbatim (the M8 question automation builds them).
            "request_user_input" => ("request_user_input", scenario_args.clone()),
            // No native directory-listing tool exists (`search` reads file
            // contents only); a scenario lists a directory with `runCmd`.
            _ => return None,
        };
        Some(super::ToolCall {
            id: Self::tool_call_id(scenario_call_id),
            name: name.to_string(),
            args,
        })
    }

    /// Map a scenario tool event onto MiniMax Code's native tools.
    ///
    /// Names and argument keys follow the schemas MiniMax Code 0.7.6 declares
    /// over Anthropic Messages (captured in the campaign's M1 PoC,
    /// specs/3rd-Party-Agents/MiniMax-Code.md § Measured behaviour): `read`
    /// and `write` take `path`, `edit` takes `file_path` / `old_string` /
    /// `new_string` (Claude-shaped), `bash` takes `command`, and `grep` /
    /// `glob` take `pattern` plus an optional `path`. Paths are resolved
    /// against the scenario workspace so a relative scenario path names the
    /// same file whatever directory `mcode` resolves from.
    fn map_minimax_code_tool_call(
        &self,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
    ) -> Option<super::ToolCall> {
        let string = |value: &str| serde_yaml::Value::String(value.to_string());
        let (name, args) = match scenario_event_type {
            "readFile" | "read_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                (
                    "read",
                    HashMap::from([(
                        "path".to_string(),
                        string(&self.resolve_workspace_relative_path(path)),
                    )]),
                )
            }
            "writeFile" | "write_file" | "agentEdits" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let content = Self::first_string_arg(scenario_args, &["content", "text"])?;
                (
                    "write",
                    HashMap::from([
                        (
                            "path".to_string(),
                            string(&self.resolve_workspace_relative_path(path)),
                        ),
                        ("content".to_string(), string(content)),
                    ]),
                )
            }
            "editFile" | "edit_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let old_string = Self::first_string_arg(scenario_args, &["old_string", "old_str"])?;
                let new_string = Self::first_string_arg(scenario_args, &["new_string", "new_str"])?;
                let mut args = HashMap::from([
                    (
                        "file_path".to_string(),
                        string(&self.resolve_workspace_relative_path(path)),
                    ),
                    ("old_string".to_string(), string(old_string)),
                    ("new_string".to_string(), string(new_string)),
                ]);
                if let Some(replace_all) = scenario_args.get("replace_all") {
                    args.insert("replace_all".to_string(), replace_all.clone());
                }
                ("edit", args)
            }
            "runCmd" | "run_command" => {
                let command = Self::first_string_arg(scenario_args, &["command", "cmd"])?;
                let mut args = HashMap::from([("command".to_string(), string(command))]);
                if let Some(description) = Self::first_string_arg(scenario_args, &["description"]) {
                    args.insert("description".to_string(), string(description));
                }
                ("bash", args)
            }
            "grep" | "glob" => {
                let pattern = Self::first_string_arg(scenario_args, &["pattern"])?;
                let mut args = HashMap::from([("pattern".to_string(), string(pattern))]);
                if let Some(path) = Self::first_string_arg(scenario_args, &["path"]) {
                    args.insert(
                        "path".to_string(),
                        string(&self.resolve_workspace_relative_path(path)),
                    );
                }
                if scenario_event_type == "grep" {
                    if let Some(include) = Self::first_string_arg(scenario_args, &["include"]) {
                        args.insert("glob".to_string(), string(include));
                    }
                }
                (scenario_event_type, args)
            }
            // MiniMax Code's genuine question tool (ACP and TUI only; a
            // headless `exec` turn does not declare it). The scenario supplies
            // its `steps` verbatim (the M12 question automation builds them).
            "ask_user" => ("ask_user", scenario_args.clone()),
            _ => return None,
        };
        Some(super::ToolCall {
            id: Self::tool_call_id(scenario_call_id),
            name: name.to_string(),
            args,
        })
    }

    fn resolve_copilot_native_file_path(&self, path: &str) -> String {
        self.resolve_workspace_relative_path(path)
    }

    fn copilot_patch_path(&self, path: &str) -> Option<String> {
        if path.is_empty() || path.chars().any(|ch| matches!(ch, '\0' | '\n' | '\r')) {
            return None;
        }
        Some(path.to_string())
    }

    fn copilot_add_file_patch(path: &str, content: &str) -> String {
        let mut patch = format!("*** Begin Patch\n*** Add File: {path}\n");
        Self::push_copilot_patch_lines(&mut patch, '+', content);
        patch.push_str("*** End Patch\n");
        patch
    }

    fn copilot_update_file_patch(path: &str, old_str: &str, new_str: &str) -> String {
        let mut patch = format!("*** Begin Patch\n*** Update File: {path}\n@@\n");
        Self::push_copilot_patch_lines(&mut patch, '-', old_str);
        Self::push_copilot_patch_lines(&mut patch, '+', new_str);
        patch.push_str("*** End Patch\n");
        patch
    }

    fn push_copilot_patch_lines(patch: &mut String, prefix: char, text: &str) {
        for line in text.split_inclusive('\n') {
            patch.push(prefix);
            patch.push_str(line.trim_end_matches('\n'));
            patch.push('\n');
        }
        if text.is_empty() {
            patch.push(prefix);
            patch.push('\n');
        }
    }

    fn resolve_workspace_relative_path(&self, path: &str) -> String {
        if path.is_empty() || path.contains('\0') || Path::new(path).is_absolute() {
            return path.to_string();
        }

        let Some(workspace_root) = &self.workspace_root else {
            return path.to_string();
        };

        Self::join_workspace_relative_path(workspace_root, path)
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string())
    }

    /// Resolve a scenario path under the active workspace without allowing an
    /// absolute path or lexical traversal to escape that workspace.
    fn resolve_workspace_confined_path(&self, path: &str) -> Option<PathBuf> {
        if path.is_empty() || path.contains('\0') {
            return None;
        }

        let workspace_root = self.workspace_root.as_ref()?;
        if Path::new(path).is_absolute() {
            let target = Self::lexically_normalize_path(Path::new(path));
            return target.starts_with(workspace_root).then_some(target);
        }

        Self::join_workspace_relative_path(workspace_root, path)
    }

    /// Resolve a scenario path the way Gemini CLI's file tools need it.
    ///
    /// Gemini's `write_file` / `read_file` / `replace` take an ABSOLUTE
    /// `file_path` and then check it against the workspace root the CLI
    /// computed for itself, which on Windows is the ordinary `C:\…` spelling.
    /// A root produced by `std::fs::canonicalize` is, on Windows, the VERBATIM
    /// form `\\?\C:\…`. Gemini's check is a prefix comparison, so the verbatim
    /// spelling of the very directory the session is running in is refused with
    /// `Path not in workspace: … resolves outside the allowed workspace
    /// directories`, and the file the loop is about to read is never written.
    ///
    /// [`Self::canonicalize_workspace_root`] now keeps the root non-verbatim for
    /// EVERY agent, so this strip is normally a no-op. It is retained because a
    /// scenario may declare an already-ABSOLUTE path, which
    /// [`Self::resolve_workspace_relative_path`] passes through untouched — such
    /// a path can still carry the verbatim prefix.
    fn resolve_workspace_relative_path_for_gemini(&self, path: &str) -> String {
        Self::strip_windows_verbatim_prefix(&self.resolve_workspace_relative_path(path))
    }

    /// `\\?\C:\x` -> `C:\x`, `\\?\UNC\host\share` -> `\\host\share`.
    fn strip_windows_verbatim_prefix(path: &str) -> String {
        if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        path.strip_prefix(r"\\?\")
            .map(str::to_string)
            .unwrap_or_else(|| path.to_string())
    }

    /// Resolve a scenario path the way OpenCode's file tools need it.
    ///
    /// OpenCode's `read` / `write` / `edit` take an absolute `filePath` and
    /// classify it against the project directory it computed for itself
    /// (`--dir`, i.e. the ordinary `C:\…` spelling on Windows). Anything that
    /// does not prefix-match that directory is treated as an
    /// `external_directory` access, which non-interactive `opencode run`
    /// AUTO-REJECTS — so the tool call fails with "The user rejected permission
    /// to use this specific tool call" and the run ends there. The root must
    /// therefore stay in the same spelling OpenCode uses; see
    /// [`Self::canonicalize_workspace_root`].
    ///
    /// Differs from [`Self::resolve_workspace_relative_path`] only in
    /// re-canonicalizing at CALL time: construction-time canonicalization falls
    /// back to a lexical normalization if the workspace did not exist yet, and
    /// OpenCode's containment check is unforgiving of that difference.
    fn resolve_workspace_relative_path_for_opencode(&self, path: &str) -> String {
        if path.is_empty() || path.contains('\0') || Path::new(path).is_absolute() {
            return path.to_string();
        }

        let Some(workspace_root) = &self.workspace_root else {
            return path.to_string();
        };

        let workspace_root = Self::canonicalize_workspace_root(workspace_root);
        Self::join_workspace_relative_path(&workspace_root, path)
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string())
    }

    fn normalize_workspace_root(workspace_root: PathBuf) -> PathBuf {
        let absolute_root = if workspace_root.is_absolute() {
            workspace_root
        } else if let Ok(cwd) = std::env::current_dir() {
            cwd.join(workspace_root)
        } else {
            workspace_root
        };
        Self::canonicalize_workspace_root(&absolute_root)
    }

    /// Canonicalize a workspace root into the spelling the AGENT will use.
    ///
    /// Canonicalization is required on macOS, where the session's `/tmp/…`
    /// working directory is a symlink to `/private/tmp/…`: an agent reports the
    /// resolved form, so a scenario path built on the unresolved root never
    /// matches. `std::fs::canonicalize` resolves that, but on Windows it also
    /// rewrites `C:\x` into the VERBATIM form `\\?\C:\x`.
    ///
    /// No agent produces or accepts that spelling for its own project root:
    /// every one of them compares tool paths against the plain `C:\…` directory
    /// it was launched in, using a prefix/containment test. Handing an agent a
    /// verbatim path therefore says "this file is OUTSIDE your workspace" about
    /// a file that is plainly inside it — OpenCode auto-rejects the write as an
    /// `external_directory` access and aborts the run; Gemini refuses with
    /// "Path not in workspace".
    ///
    /// `dunce::canonicalize` performs the identical resolution and then returns
    /// the shortest spelling Windows APIs still accept, i.e. it drops the
    /// `\\?\` prefix whenever the result is a normal path. On every non-Windows
    /// target `dunce::canonicalize` IS `std::fs::canonicalize` (re-exported), so
    /// unix and macOS behaviour is byte-identical to before.
    fn canonicalize_workspace_root(workspace_root: &Path) -> PathBuf {
        dunce::canonicalize(workspace_root)
            .unwrap_or_else(|_| Self::lexically_normalize_path(workspace_root))
    }

    fn join_workspace_relative_path(workspace_root: &Path, relative_path: &str) -> Option<PathBuf> {
        let workspace_root = Self::lexically_normalize_path(workspace_root);
        let mut resolved = workspace_root.clone();

        for component in Path::new(relative_path).components() {
            match component {
                Component::Normal(part) => resolved.push(part),
                Component::CurDir => {}
                Component::ParentDir => {
                    if resolved == workspace_root || !resolved.pop() {
                        return None;
                    }
                    if !resolved.starts_with(&workspace_root) {
                        return None;
                    }
                }
                Component::RootDir | Component::Prefix(_) => return None,
            }
        }

        resolved.starts_with(&workspace_root).then_some(resolved)
    }

    fn lexically_normalize_path(path: &Path) -> PathBuf {
        let mut normalized = PathBuf::new();
        for component in path.components() {
            match component {
                Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
                Component::RootDir => normalized.push(component.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    normalized.pop();
                }
                Component::Normal(part) => normalized.push(part),
            }
        }
        normalized
    }

    fn tool_call_id(scenario_call_id: Option<&str>) -> String {
        scenario_call_id
            .map(str::to_string)
            .unwrap_or_else(|| format!("call_{}", uuid::Uuid::new_v4()))
    }

    fn first_string_arg<'a>(
        args: &'a HashMap<String, serde_yaml::Value>,
        keys: &[&str],
    ) -> Option<&'a str> {
        keys.iter().find_map(|key| args.get(*key)?.as_str())
    }

    fn shell_single_quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\\''"))
    }

    /// `python3 -c '<code>' '<arg>'...`: `code` reads its data from `args`
    /// ([`PythonArgs`]), so `code` holds no string literal and no quote of any
    /// kind, and each argument is base64 (`[A-Za-z0-9+/=]`).
    ///
    /// Codex runs its shell tool through Windows PowerShell 5.1 on Windows,
    /// which passes an argument to a native program without escaping the
    /// double quotes inside it, so the program's command-line parser drops
    /// them: a `base64.b64decode("…")` literal in the code reached Python as
    /// `base64.b64decode(…)`, a syntax error, and no file effect ran
    /// (<https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_parsing#passing-arguments-that-contain-quote-characters>).
    /// The POSIX `'\''` quote-escaping sequence is a syntax error there too.
    /// Without any quote inside the single-quoted words, the one form is
    /// valid, and means the same, under `sh`, `bash` and PowerShell alike.
    fn python_command(code: String, args: PythonArgs) -> String {
        debug_assert!(
            !code.contains(['"', '\'']),
            "the generated Python code must hold no quote: {code}"
        );
        std::iter::once(format!("python3 -c {}", Self::shell_single_quote(&code)))
            .chain(args.encoded.iter().map(|arg| Self::shell_single_quote(arg)))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn python_replace_file_command(
        path: &str,
        old_string: &str,
        new_string: &str,
        replace_all: bool,
    ) -> String {
        let mut args = PythonArgs::default();
        let path = args.text(path);
        let old_string = args.text(old_string);
        let new_string = args.text(new_string);
        let not_found = args.text("old_string not found in ");
        let count = if replace_all { "-1" } else { "1" };

        // Read and write the file as raw UTF-8 bytes. `Path.read_text` /
        // `write_text` open the file in text mode, which on Windows performs
        // newline translation (`\r\n` <-> `\n`) — that silently rewrites every
        // line ending and breaks the scenario's exact-content assertions. Byte
        // I/O reproduces the scenario content verbatim on every platform.
        Self::python_command(
            format!(
                r#"import base64, sys
from pathlib import Path

path = Path({path})
old = {old_string}
new = {new_string}
text = path.read_bytes().decode()
if old not in text:
    raise SystemExit({not_found} + str(path))
path.write_bytes(text.replace(old, new, {count}).encode())
"#
            ),
            args,
        )
    }

    fn python_write_file_command(path: &str, content: &str) -> String {
        let mut args = PythonArgs::default();
        let path = args.text(path);
        let content = args.bytes(content);

        // Write raw UTF-8 bytes rather than `Path.write_text`: text mode on
        // Windows translates `\n` to `\r\n`, so `write_text` would corrupt the
        // line endings and fail the scenario's byte-exact content check.
        Self::python_command(
            format!(
                r#"import base64, sys
from pathlib import Path

path = Path({path})
path.parent.mkdir(parents=True, exist_ok=True)
path.write_bytes({content})
"#
            ),
            args,
        )
    }

    fn file_exists_command(path: &str) -> String {
        let mut args = PythonArgs::default();
        let path = args.text(path);
        let missing = args.text("expected edited file does not exist: ");

        Self::python_command(
            format!(
                r#"import base64, sys
from pathlib import Path

path = Path({path})
if not path.exists():
    raise SystemExit({missing} + str(path))
"#
            ),
            args,
        )
    }

    /// Substitute template variables with scenario args
    fn substitute_template(
        &self,
        template: &str,
        args: &HashMap<String, serde_yaml::Value>,
    ) -> String {
        let mut result = template.to_string();
        for (key, value) in args {
            let placeholder = format!("{{{}}}", key);
            if let serde_yaml::Value::String(value_str) = value {
                result = result.replace(&placeholder, value_str);
            } else {
                // For non-string values, convert to string
                result = result.replace(
                    &placeholder,
                    &serde_json::to_string(&value).unwrap_or_default(),
                );
            }
        }
        result
    }

    /// Initialize Codex tool mappings.
    ///
    /// Codex v0.125 exposes `exec_command` in Responses requests for shell and
    /// file operations. The scenario format uses canonical names like
    /// `writeFile` and `runCmd` which are mapped here.
    fn initialize_codex_tools(&mut self) {
        let mut codex_tools = std::collections::HashSet::new();
        codex_tools.insert("apply_patch".to_string());
        codex_tools.insert("exec_command".to_string());
        codex_tools.insert("write_stdin".to_string());
        // codex 0.131 / codex-acp 0.14.0 renamed `exec_command` → `shell_command`
        // (and `write_stdin` → `send_input`). Both names are accepted so the
        // proxy recognizes either agent build; the live-request reconciliation
        // in `reconcile_tool_name` picks the one the agent actually declared.
        codex_tools.insert("shell_command".to_string());
        codex_tools.insert("send_input".to_string());
        // codex 0.144+ moved the shell/file tools behind a JavaScript host tool
        // named `exec` and added the turn-control tools alongside it. These are
        // the names such a build declares on the wire; the nested tools it
        // advertises inside `exec` are recognised via `NestedToolDeclaration`.
        codex_tools.insert("exec".to_string());
        codex_tools.insert("wait".to_string());
        codex_tools.insert("sleep".to_string());
        codex_tools.insert("request_user_input".to_string());
        codex_tools.insert("request_user_input_async".to_string());
        codex_tools.insert("followup_task".to_string());
        codex_tools.insert("list_agents".to_string());
        codex_tools.insert("send_message".to_string());
        codex_tools.insert("spawn_agent".to_string());
        codex_tools.insert("wait_agent".to_string());
        codex_tools.insert("interrupt_agent".to_string());
        codex_tools.insert("close_agent".to_string());
        // Keep legacy names for backward compat with older codex versions
        codex_tools.insert("write_file".to_string());
        codex_tools.insert("read_file".to_string());
        codex_tools.insert("run_command".to_string());

        self.valid_tools.insert(AgentSoftware::Codex, codex_tools);

        let mut codex_mappings = HashMap::new();

        // Canonical tool names from Scenario Format → Codex tools.
        // `writeFile` uses a shell heredoc through `exec_command`; Codex 0.125
        // does not advertise `apply_patch` in non-interactive Responses runs.
        // The args_map normalizes common aliases (file_path→path, content→text)
        // so template placeholders {path} and {text} resolve correctly.
        codex_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "exec_command".to_string(),
                direct: false,
                args_map: [
                    ("file_path".to_string(), "path".to_string()),
                    ("content".to_string(), "text".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: Some(
                    [(
                        "cmd".to_string(),
                        serde_yaml::Value::String(
                            "mkdir -p \"$(dirname \"{path}\")\" && cat > \"{path}\" <<'AH_EOF'\n{text}\nAH_EOF"
                                .to_string(),
                        ),
                    )]
                    .into_iter()
                    .collect(),
                ),
            },
        );

        codex_mappings.insert(
            "readFile".to_string(),
            ToolMapping {
                name: "exec_command".to_string(),
                direct: false,
                args_map: [("file_path".to_string(), "path".to_string())].into_iter().collect(),
                template_args: Some(
                    [(
                        "cmd".to_string(),
                        serde_yaml::Value::String("cat \"{path}\"".to_string()),
                    )]
                    .into_iter()
                    .collect(),
                ),
            },
        );

        codex_mappings.insert(
            "runCmd".to_string(),
            ToolMapping {
                name: "exec_command".to_string(),
                direct: true,
                args_map: [
                    // Codex's exec_command expects `cmd` (not `command`)
                    // and `workdir` (not `cwd`)
                    ("command".to_string(), "cmd".to_string()),
                    ("cmd".to_string(), "cmd".to_string()),
                    ("cwd".to_string(), "workdir".to_string()),
                    ("workdir".to_string(), "workdir".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        codex_mappings.insert(
            "task".to_string(),
            ToolMapping {
                name: "spawn_agent".to_string(),
                direct: true,
                args_map: [
                    ("prompt".to_string(), "message".to_string()),
                    ("message".to_string(), "message".to_string()),
                    ("subagent_type".to_string(), "agent_type".to_string()),
                    ("agent_type".to_string(), "agent_type".to_string()),
                    ("fork_context".to_string(), "fork_context".to_string()),
                    ("task_name".to_string(), "task_name".to_string()),
                    ("fork_turns".to_string(), "fork_turns".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        // Backward compatibility for old playbook tool names (snake_case)
        codex_mappings.insert(
            "write_file".to_string(),
            ToolMapping {
                name: "exec_command".to_string(),
                direct: false,
                args_map: [
                    ("file_path".to_string(), "path".to_string()),
                    ("content".to_string(), "text".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: Some(
                    [(
                        "cmd".to_string(),
                        serde_yaml::Value::String(
                            "mkdir -p \"$(dirname \"{path}\")\" && cat > \"{path}\" <<'AH_EOF'\n{text}\nAH_EOF"
                                .to_string(),
                        ),
                    )]
                    .into_iter()
                    .collect(),
                ),
            },
        );

        codex_mappings.insert(
            "run_command".to_string(),
            ToolMapping {
                name: "run_command".to_string(),
                direct: true,
                args_map: [
                    ("command".to_string(), "command".to_string()),
                    ("cwd".to_string(), "cwd".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        codex_mappings.insert(
            "append_file".to_string(),
            ToolMapping {
                name: "append_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("text".to_string(), "text".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        codex_mappings.insert(
            "replace_in_file".to_string(),
            ToolMapping {
                name: "replace_in_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("old".to_string(), "old".to_string()),
                    ("new".to_string(), "new".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        self.tool_mappings.insert(AgentSoftware::Codex, codex_mappings);
    }

    /// Initialize Claude tool mappings (comprehensive)
    fn initialize_claude_tools(&mut self) {
        let mut claude_tools = std::collections::HashSet::new();
        // Updated to match actual Claude 2.0.5 tool definitions
        claude_tools.insert("Bash".to_string());
        // claude-code-acp advertises `PowerShell` instead of `Bash` on Windows
        // (captured live: a Windows request declared `PowerShell` and no
        // `Bash`). Both names are accepted; live-request reconciliation in
        // `reconcile_tool_name` picks whichever the agent actually declared.
        claude_tools.insert("PowerShell".to_string());
        claude_tools.insert("Grep".to_string());
        claude_tools.insert("Read".to_string());
        claude_tools.insert("Glob".to_string());
        claude_tools.insert("Edit".to_string());
        claude_tools.insert("Write".to_string());
        claude_tools.insert("Task".to_string());
        claude_tools.insert("WebFetch".to_string());
        claude_tools.insert("WebSearch".to_string());
        claude_tools.insert("TodoWrite".to_string());
        claude_tools.insert("NotebookEdit".to_string());
        claude_tools.insert("ExitPlanMode".to_string());
        claude_tools.insert("BashOutput".to_string());
        claude_tools.insert("KillShell".to_string());
        claude_tools.insert("SlashCommand".to_string());
        // `AskUserQuestion` — Claude's genuine structured-question tool. Added in
        // 2.1.x (absent from the original 2.0.5 profile above), confirmed by the
        // captured `agent-requests/claude-code/2.1.123/tools.json`. Without it in
        // the valid-tools profile the proxy DROPS the scripted `AskUserQuestion`
        // tool call when serving a native-TUI `agentQuestion`, so real Claude
        // receives an empty end_turn and never renders the question (RA-Claude).
        claude_tools.insert("AskUserQuestion".to_string());

        self.valid_tools.insert(AgentSoftware::Claude, claude_tools);

        let mut claude_mappings = HashMap::new();

        // Canonical tool names from Scenario Format
        claude_mappings.insert(
            "runCmd".to_string(),
            ToolMapping {
                name: "Bash".to_string(),
                direct: true,
                args_map: [
                    ("cmd".to_string(), "command".to_string()),
                    ("cwd".to_string(), "cwd".to_string()),
                    ("timeout".to_string(), "timeout".to_string()),
                    ("description".to_string(), "description".to_string()),
                    (
                        "run_in_background".to_string(),
                        "run_in_background".to_string(),
                    ),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "grep".to_string(),
            ToolMapping {
                name: "Grep".to_string(),
                direct: true,
                args_map: [
                    ("pattern".to_string(), "pattern".to_string()),
                    ("path".to_string(), "path".to_string()),
                    ("glob".to_string(), "glob".to_string()),
                    ("output_mode".to_string(), "output_mode".to_string()),
                    ("-B".to_string(), "-B".to_string()),
                    ("-A".to_string(), "-A".to_string()),
                    ("-C".to_string(), "-C".to_string()),
                    ("-n".to_string(), "-n".to_string()),
                    ("-i".to_string(), "-i".to_string()),
                    ("type".to_string(), "type".to_string()),
                    ("head_limit".to_string(), "head_limit".to_string()),
                    ("multiline".to_string(), "multiline".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "readFile".to_string(),
            ToolMapping {
                name: "Read".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "file_path".to_string()),
                    ("offset".to_string(), "offset".to_string()),
                    ("limit".to_string(), "limit".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "Write".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "file_path".to_string()),
                    ("text".to_string(), "content".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "editFile".to_string(),
            ToolMapping {
                name: "Edit".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "file_path".to_string()),
                    ("old_string".to_string(), "old_string".to_string()),
                    ("new_string".to_string(), "new_string".to_string()),
                    ("replace_all".to_string(), "replace_all".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        // Claude doesn't have native append, so map to Edit
        claude_mappings.insert(
            "appendFile".to_string(),
            ToolMapping {
                name: "Edit".to_string(),
                direct: true,
                args_map: [("path".to_string(), "file_path".to_string())].into_iter().collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "replaceInFile".to_string(),
            ToolMapping {
                name: "Edit".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "file_path".to_string()),
                    ("old_string".to_string(), "old_string".to_string()),
                    ("new_string".to_string(), "new_string".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "listDir".to_string(),
            ToolMapping {
                name: "Glob".to_string(),
                direct: true,
                args_map: [
                    ("pattern".to_string(), "pattern".to_string()),
                    ("path".to_string(), "path".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "task".to_string(),
            ToolMapping {
                name: "Task".to_string(),
                direct: true,
                args_map: [
                    ("description".to_string(), "description".to_string()),
                    ("prompt".to_string(), "prompt".to_string()),
                    ("subagent_type".to_string(), "subagent_type".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "webFetch".to_string(),
            ToolMapping {
                name: "WebFetch".to_string(),
                direct: true,
                args_map: [
                    ("url".to_string(), "url".to_string()),
                    ("prompt".to_string(), "prompt".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "webSearch".to_string(),
            ToolMapping {
                name: "WebSearch".to_string(),
                direct: true,
                args_map: [
                    ("query".to_string(), "query".to_string()),
                    ("allowed_domains".to_string(), "allowed_domains".to_string()),
                    ("blocked_domains".to_string(), "blocked_domains".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "todoWrite".to_string(),
            ToolMapping {
                name: "TodoWrite".to_string(),
                direct: true,
                args_map: [("todos".to_string(), "todos".to_string())].into_iter().collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "notebookEdit".to_string(),
            ToolMapping {
                name: "NotebookEdit".to_string(),
                direct: true,
                args_map: [
                    ("notebook_path".to_string(), "notebook_path".to_string()),
                    ("cell_id".to_string(), "cell_id".to_string()),
                    ("new_source".to_string(), "new_source".to_string()),
                    ("cell_type".to_string(), "cell_type".to_string()),
                    ("edit_mode".to_string(), "edit_mode".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "exitPlanMode".to_string(),
            ToolMapping {
                name: "ExitPlanMode".to_string(),
                direct: true,
                args_map: [("plan".to_string(), "plan".to_string())].into_iter().collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "bashOutput".to_string(),
            ToolMapping {
                name: "BashOutput".to_string(),
                direct: true,
                args_map: [
                    ("bash_id".to_string(), "bash_id".to_string()),
                    ("filter".to_string(), "filter".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "killShell".to_string(),
            ToolMapping {
                name: "KillShell".to_string(),
                direct: true,
                args_map: [("shell_id".to_string(), "shell_id".to_string())].into_iter().collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "slashCommand".to_string(),
            ToolMapping {
                name: "SlashCommand".to_string(),
                direct: true,
                args_map: [("command".to_string(), "command".to_string())].into_iter().collect(),
                template_args: None,
            },
        );

        // Backward compatibility mappings for old playbook tool names (snake_case)
        claude_mappings.insert(
            "write_file".to_string(),
            ToolMapping {
                name: "Write".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "file_path".to_string()),
                    ("text".to_string(), "content".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "read_file".to_string(),
            ToolMapping {
                name: "Read".to_string(),
                direct: true,
                args_map: [("path".to_string(), "file_path".to_string())].into_iter().collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "append_file".to_string(),
            ToolMapping {
                name: "Edit".to_string(),
                direct: true,
                args_map: [("path".to_string(), "file_path".to_string())].into_iter().collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "replace_in_file".to_string(),
            ToolMapping {
                name: "Edit".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "file_path".to_string()),
                    ("old_string".to_string(), "old".to_string()),
                    ("new_string".to_string(), "new".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        claude_mappings.insert(
            "run_command".to_string(),
            ToolMapping {
                name: "Bash".to_string(),
                direct: true,
                args_map: [
                    ("command".to_string(), "command".to_string()),
                    ("cwd".to_string(), "cwd".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        self.tool_mappings.insert(AgentSoftware::Claude, claude_mappings);
    }

    /// Initialize other agents
    fn initialize_other_agents(&mut self) {
        self.initialize_gemini_tools();
        self.initialize_goose_tools();
        self.initialize_grok_tools();
        self.initialize_copilot_tools();
        self.initialize_cursor_cli_tools();
        self.initialize_amp_tools();
        self.initialize_qwen_tools();
        self.initialize_opencode_tools();
        self.initialize_antigravity_tools();
        self.initialize_muse_tools();
        self.initialize_zcode_tools();
    }

    /// ZCode's tool profile.
    ///
    /// The valid set is [`ZCODE_TOOLS`]. ZCode's file, shell, web, todo and
    /// question tools are Claude Code's own shapes (`Read`/`Write`/`Edit` take
    /// `file_path`, `Bash` takes `command`, `AskUserQuestion` takes
    /// `questions`), so its scenario mappings are Claude's, restricted to the
    /// tools ZCode declares. ZCode declares no `Grep`, `Glob`, `Task` or
    /// `WebSearch`, so those scenario events have no ZCode mapping. Must run
    /// after [`Self::initialize_claude_tools`].
    fn initialize_zcode_tools(&mut self) {
        let zcode_tools: std::collections::HashSet<String> =
            ZCODE_TOOLS.iter().map(|name| (*name).to_string()).collect();
        let mappings: HashMap<String, ToolMapping> = self
            .tool_mappings
            .get(&AgentSoftware::Claude)
            .into_iter()
            .flatten()
            .filter(|(_, mapping)| zcode_tools.contains(&mapping.name))
            .map(|(event, mapping)| (event.clone(), mapping.clone()))
            .collect();
        self.tool_mappings.insert(AgentSoftware::Zcode, mappings);
        self.valid_tools.insert(AgentSoftware::Zcode, zcode_tools);
        self.initialize_minimax_code_tools();
    }

    /// Muse Code's tool names: the children of its `muse` namespace tool.
    ///
    /// The main-agent set is the union of what 1.4.8 declares under
    /// `exec`, `exec --user-input-auto-resolve` and `serve` (spec
    /// "Provider wire shape", `agent-requests/muse/1.4.8/tools.json`).
    /// `submit_reminder_decision` is the only tool a reminder child
    /// (`x-tbh-agent-role: reminder:*`) declares; the scenario player answers
    /// those requests itself (`super::muse_reminder_decision_args`).
    fn initialize_muse_tools(&mut self) {
        let muse_tools = [
            "workflow",
            "read_file",
            "search",
            "write_file",
            "edit_file",
            "read_memory",
            "add_memory",
            "edit_memory",
            "work_stop",
            "work_list",
            "web_fetch",
            "web_search",
            "bash",
            "bash_input",
            "monitor",
            "cron_create",
            "cron_delete",
            "cron_list",
            "get_goal",
            "create_goal",
            "update_goal",
            "report_progress",
            "request_user_input",
            "read_skill",
            "work_status",
            "snooze_reminder",
            "write_todos",
            "submit_reminder_decision",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        self.valid_tools.insert(AgentSoftware::Muse, muse_tools);
    }

    /// Initialize MiniMax Code's valid tool set: every tool 0.7.6 declares in
    /// an ACP session (a headless `exec` turn declares the same set minus
    /// `ask_user` and `request_feature_enable`), from the M1 PoC capture.
    fn initialize_minimax_code_tools(&mut self) {
        let tools = [
            "read",
            "write",
            "edit",
            "bash",
            "grep",
            "glob",
            "todowrite",
            "skill",
            "ask_user",
            "request_feature_enable",
            "web_fetch",
            "web_search",
            "task",
            "task_append",
            "task_query",
            "task_output",
            "task_stop",
            "website_deploy",
            "update_goal",
            "get_goal",
            "tool_search",
            "mcp_invoke",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        self.valid_tools.insert(AgentSoftware::MinimaxCode, tools);
    }

    /// Initialize Grok Build CLI tool mappings.
    ///
    /// Grok v0.2.x uses OpenAI-compatible function calling over
    /// `/v1/responses`. Keep legacy aliases in the valid set so archived
    /// requests from older Grok builds continue to validate.
    fn initialize_grok_tools(&mut self) {
        let mut grok_tools = std::collections::HashSet::new();
        grok_tools.insert("Read".to_string());
        grok_tools.insert("Write".to_string());
        grok_tools.insert("Edit".to_string());
        grok_tools.insert("Shell".to_string());
        grok_tools.insert("Glob".to_string());
        grok_tools.insert("Grep".to_string());
        grok_tools.insert("read_file".to_string());
        grok_tools.insert("write".to_string());
        grok_tools.insert("search_replace".to_string());
        grok_tools.insert("run_terminal_command".to_string());
        grok_tools.insert("grep".to_string());
        grok_tools.insert("list_dir".to_string());
        grok_tools.insert("todo_write".to_string());
        grok_tools.insert("ask_user_question".to_string());
        grok_tools.insert("enter_plan_mode".to_string());
        grok_tools.insert("exit_plan_mode".to_string());
        grok_tools.insert("get_command_or_subagent_output".to_string());
        grok_tools.insert("kill_command_or_subagent".to_string());
        grok_tools.insert("monitor".to_string());
        grok_tools.insert("spawn_subagent".to_string());
        grok_tools.insert("search_tool".to_string());
        grok_tools.insert("use_tool".to_string());
        grok_tools.insert("update_goal".to_string());
        grok_tools.insert("web_search".to_string());
        grok_tools.insert("image_gen".to_string());
        grok_tools.insert("image_edit".to_string());
        grok_tools.insert("image_to_video".to_string());
        grok_tools.insert("reference_to_video".to_string());
        grok_tools.insert("scheduler_create".to_string());
        grok_tools.insert("scheduler_delete".to_string());
        grok_tools.insert("scheduler_list".to_string());
        grok_tools.insert("session_title".to_string());

        self.valid_tools.insert(AgentSoftware::Grok, grok_tools);
    }

    /// Initialize Gemini tool mappings.
    ///
    /// Gemini CLI 0.33.x uses the native Google GenerateContent function
    /// calling shape with tool names such as `write_file`, `read_file`,
    /// `replace`, and `run_shell_command`.
    fn initialize_gemini_tools(&mut self) {
        let mut gemini_tools = std::collections::HashSet::new();
        gemini_tools.insert("write_file".to_string());
        gemini_tools.insert("read_file".to_string());
        gemini_tools.insert("replace".to_string());
        gemini_tools.insert("run_shell_command".to_string());
        gemini_tools.insert("list_directory".to_string());
        gemini_tools.insert("grep_search".to_string());
        gemini_tools.insert("glob".to_string());
        gemini_tools.insert("web_fetch".to_string());
        gemini_tools.insert("google_web_search".to_string());
        gemini_tools.insert("save_memory".to_string());
        gemini_tools.insert("write_todos".to_string());
        // Genuine structured-question tool (see map_gemini_tool_call pass-through).
        gemini_tools.insert("ask_user".to_string());

        self.valid_tools.insert(AgentSoftware::Gemini, gemini_tools);

        let mut gemini_mappings = HashMap::new();

        gemini_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "write_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "file_path".to_string()),
                    ("file_path".to_string(), "file_path".to_string()),
                    ("text".to_string(), "content".to_string()),
                    ("content".to_string(), "content".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        gemini_mappings.insert(
            "readFile".to_string(),
            ToolMapping {
                name: "read_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "file_path".to_string()),
                    ("file_path".to_string(), "file_path".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        gemini_mappings.insert(
            "runCmd".to_string(),
            ToolMapping {
                name: "run_shell_command".to_string(),
                direct: true,
                args_map: [
                    ("cmd".to_string(), "command".to_string()),
                    ("command".to_string(), "command".to_string()),
                    ("cwd".to_string(), "dir_path".to_string()),
                    ("dir_path".to_string(), "dir_path".to_string()),
                    ("description".to_string(), "description".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        gemini_mappings.insert(
            "editFile".to_string(),
            ToolMapping {
                name: "replace".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "file_path".to_string()),
                    ("file_path".to_string(), "file_path".to_string()),
                    ("old_string".to_string(), "old_string".to_string()),
                    ("new_string".to_string(), "new_string".to_string()),
                    ("instruction".to_string(), "instruction".to_string()),
                    ("allow_multiple".to_string(), "allow_multiple".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        self.tool_mappings.insert(AgentSoftware::Gemini, gemini_mappings);
    }

    /// Initialize Goose tool mappings.
    ///
    /// Goose 1.23.x advertises the built-in `developer` extension's tools to
    /// OpenAI-compatible providers with an `<extension>__<tool>` prefix:
    /// - `developer__shell` for shell commands
    /// - `developer__text_editor` for file view/write/str_replace/insert
    /// - `developer__analyze`, `developer__list_windows`,
    ///   `developer__screen_capture`, `developer__image_processor` for the
    ///   remaining developer tools (not exercised by the snapshot scenarios).
    ///
    /// Earlier Goose releases exposed the same tools under bare names
    /// (`shell`/`write`/`edit`/`tree`). The bare forms remain in the
    /// `valid_tools` set so test harnesses that target older binaries do not
    /// spam tool-validation warnings, but the `runCmd`/`writeFile`/`editFile`
    /// mappings emit the prefixed names that current Goose binaries actually
    /// register and execute. Without the prefix, Goose 1.23.x rejects the
    /// scripted tool calls with `-32002: Tool 'shell' not found`, never
    /// spawns the underlying shell child process, and the `DirectChildCommand`
    /// shim trace records zero accepted snapshots.
    fn initialize_goose_tools(&mut self) {
        let mut goose_tools = std::collections::HashSet::new();
        // Goose 1.23.x developer-extension tools (prefixed).
        goose_tools.insert("developer__shell".to_string());
        goose_tools.insert("developer__text_editor".to_string());
        // Goose 1.28+ developer-extension file tools: the builtin `developer`
        // extension advertises `shell`, `write`, `edit`, `tree` (see the tool
        // list a real `goose` binary sends), reached over the wire as
        // `developer__<tool>`. `developer__text_editor` is only exposed by older
        // 1.2x betas; current releases reject it with "Unknown tool:
        // text_editor", so the mock must emit `developer__write` /
        // `developer__edit` / `developer__tree` for these versions.
        goose_tools.insert("developer__write".to_string());
        goose_tools.insert("developer__edit".to_string());
        goose_tools.insert("developer__tree".to_string());
        goose_tools.insert("developer__analyze".to_string());
        goose_tools.insert("developer__list_windows".to_string());
        goose_tools.insert("developer__screen_capture".to_string());
        goose_tools.insert("developer__image_processor".to_string());
        // Legacy bare names (kept for older Goose releases that pre-date the
        // `<extension>__<tool>` naming scheme).
        goose_tools.insert("shell".to_string());
        goose_tools.insert("write".to_string());
        goose_tools.insert("edit".to_string());
        goose_tools.insert("tree".to_string());

        self.valid_tools.insert(AgentSoftware::Goose, goose_tools);

        let mut goose_mappings = HashMap::new();

        // Goose 1.28+ builtin `developer` extension exposes a dedicated
        // `write` tool taking `path` + `content` (reached as
        // `developer__write`). Older 1.2x betas overloaded a single
        // `developer__text_editor` with a `command` discriminator, but current
        // releases reject that name, so map to the dedicated tool.
        goose_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "developer__write".to_string(),
                direct: true,
                args_map: [
                    ("file_path".to_string(), "path".to_string()),
                    ("path".to_string(), "path".to_string()),
                    ("content".to_string(), "content".to_string()),
                    ("text".to_string(), "content".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        // Directory listing / glob maps to the developer `tree` tool
        // (`developer__tree`), which takes a `path` (and optional `depth`).
        goose_mappings.insert(
            "listDir".to_string(),
            ToolMapping {
                name: "developer__tree".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("dir".to_string(), "path".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        goose_mappings.insert(
            "readFile".to_string(),
            ToolMapping {
                name: "developer__shell".to_string(),
                direct: false,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: Some(
                    [(
                        "command".to_string(),
                        serde_yaml::Value::String("cat {path}".to_string()),
                    )]
                    .into_iter()
                    .collect(),
                ),
            },
        );

        // Goose 1.28+ builtin `developer` extension exposes a dedicated `edit`
        // tool taking `path` + `before` + `after` (reached as
        // `developer__edit`). The scenario's `old_string`/`new_string` (and
        // their `old_str`/`new_str` aliases) map onto `before`/`after`.
        goose_mappings.insert(
            "editFile".to_string(),
            ToolMapping {
                name: "developer__edit".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                    ("old_string".to_string(), "before".to_string()),
                    ("old_str".to_string(), "before".to_string()),
                    ("before".to_string(), "before".to_string()),
                    ("new_string".to_string(), "after".to_string()),
                    ("new_str".to_string(), "after".to_string()),
                    ("after".to_string(), "after".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        goose_mappings.insert(
            "runCmd".to_string(),
            ToolMapping {
                name: "developer__shell".to_string(),
                direct: true,
                args_map: [
                    ("cmd".to_string(), "command".to_string()),
                    ("command".to_string(), "command".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        self.tool_mappings.insert(AgentSoftware::Goose, goose_mappings);
    }

    /// Initialize Copilot tool mappings.
    ///
    /// GitHub Copilot CLI uses OpenAI Chat format and selects one of two native
    /// file-mutating vocabularies per process: either `apply_patch`, or
    /// `create` plus `edit`. The request-aware mapper below follows the live
    /// declaration; the valid-tool profile contains the union so both genuine
    /// catalogs pass request and response validation.
    ///
    /// The shell tool is named after the SHELL, so it differs per platform:
    /// 1.0.80 on Windows advertises `powershell` / `read_powershell` /
    /// `stop_powershell` / `list_powershell` where the same build on a Unix host
    /// advertises the `bash` family. Both spellings are in the profile because
    /// the profile answers "is this a tool Copilot has?", and the answer must
    /// not depend on which machine recorded it — otherwise every request from a
    /// Windows Copilot logs a tools-validation warning for a tool that is
    /// perfectly real.
    fn initialize_copilot_tools(&mut self) {
        let mut copilot_tools = std::collections::HashSet::new();
        copilot_tools.insert("bash".to_string());
        copilot_tools.insert("write_bash".to_string());
        copilot_tools.insert("read_bash".to_string());
        copilot_tools.insert("stop_bash".to_string());
        copilot_tools.insert("list_bash".to_string());
        copilot_tools.insert("powershell".to_string());
        copilot_tools.insert("write_powershell".to_string());
        copilot_tools.insert("read_powershell".to_string());
        copilot_tools.insert("stop_powershell".to_string());
        copilot_tools.insert("list_powershell".to_string());
        copilot_tools.insert("apply_patch".to_string());
        copilot_tools.insert("create".to_string());
        copilot_tools.insert("edit".to_string());
        copilot_tools.insert("view".to_string());
        copilot_tools.insert("rg".to_string());
        copilot_tools.insert("grep".to_string());
        copilot_tools.insert("glob".to_string());
        copilot_tools.insert("task".to_string());
        copilot_tools.insert("web_fetch".to_string());
        copilot_tools.insert("report_intent".to_string());
        copilot_tools.insert("fetch_copilot_cli_documentation".to_string());
        copilot_tools.insert("skill".to_string());
        copilot_tools.insert("sql".to_string());
        copilot_tools.insert("read_agent".to_string());
        copilot_tools.insert("list_agents".to_string());

        self.valid_tools.insert(AgentSoftware::Copilot, copilot_tools);

        let mut copilot_mappings = HashMap::new();

        copilot_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "apply_patch".to_string(),
                direct: false,
                args_map: HashMap::new(),
                template_args: None,
            },
        );

        copilot_mappings.insert(
            "readFile".to_string(),
            ToolMapping {
                name: "view".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        copilot_mappings.insert(
            "runCmd".to_string(),
            ToolMapping {
                name: "bash".to_string(),
                direct: true,
                args_map: [
                    ("command".to_string(), "command".to_string()),
                    ("cmd".to_string(), "command".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        copilot_mappings.insert(
            "editFile".to_string(),
            ToolMapping {
                name: "apply_patch".to_string(),
                direct: false,
                args_map: HashMap::new(),
                template_args: None,
            },
        );

        self.tool_mappings.insert(AgentSoftware::Copilot, copilot_mappings);
    }

    /// Initialize Cursor CLI tool mappings.
    ///
    /// The scenario engine still aggregates canonical events through an
    /// OpenAI-shaped internal response, then the Cursor mock handler converts
    /// writable file-editor calls to Cursor's native AgentService WriteArgs.
    fn initialize_cursor_cli_tools(&mut self) {
        let mut cursor_tools = std::collections::HashSet::new();
        cursor_tools.insert("file_editor".to_string());
        cursor_tools.insert("shell".to_string());
        cursor_tools.insert("read_file".to_string());

        self.valid_tools.insert(AgentSoftware::CursorCli, cursor_tools.clone());
        self.valid_tools.insert(AgentSoftware::Cursor, cursor_tools);

        let mut cursor_mappings = HashMap::new();

        cursor_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "file_editor".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                    ("text".to_string(), "content".to_string()),
                    ("content".to_string(), "content".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        cursor_mappings.insert(
            "readFile".to_string(),
            ToolMapping {
                name: "read_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        cursor_mappings.insert(
            "editFile".to_string(),
            ToolMapping {
                name: "file_editor".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                    ("old_string".to_string(), "old_string".to_string()),
                    ("new_string".to_string(), "new_string".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        cursor_mappings.insert(
            "runCmd".to_string(),
            ToolMapping {
                name: "shell".to_string(),
                direct: true,
                args_map: [
                    ("cmd".to_string(), "command".to_string()),
                    ("command".to_string(), "command".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        self.tool_mappings.insert(AgentSoftware::CursorCli, cursor_mappings.clone());
        self.tool_mappings.insert(AgentSoftware::Cursor, cursor_mappings);
    }

    /// Initialize Amp tool mappings.
    ///
    /// Amp (Sourcegraph) drives a *client-side* executor whose native tool
    /// vocabulary was reconstructed FIRST-HAND from the real amp binary's
    /// `executor_tools_register` frame (build 0.0.1782851652-gfd0e56): the
    /// file-write tool is `create_file` (`{path (absolute), content}`), edits use
    /// `edit_file` (`{path, old_str, new_str, replace_all?}`), reads use `Read`
    /// (`{path}`), and shell uses `Bash` (`{cmd}`). Amp has NO `write_file` /
    /// `read_file` / `run_command` tools — a leased tool amp does not recognize is
    /// never executed — so those canonical scenario verbs map onto amp's real
    /// executor tools here. `create_file`/`edit_file`/`Read` require ABSOLUTE
    /// paths (amp rejects relative paths), which the amp backend resolves against
    /// the scenario `workspace_root` before leasing.
    fn initialize_amp_tools(&mut self) {
        let mut amp_tools = std::collections::HashSet::new();
        amp_tools.insert("create_file".to_string());
        amp_tools.insert("edit_file".to_string());
        amp_tools.insert("Read".to_string());
        amp_tools.insert("Bash".to_string());
        amp_tools.insert("shell_command".to_string());
        amp_tools.insert("Grep".to_string());
        amp_tools.insert("glob".to_string());

        self.valid_tools.insert(AgentSoftware::Amp, amp_tools);

        let mut amp_mappings = HashMap::new();

        amp_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "create_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                    ("text".to_string(), "content".to_string()),
                    ("content".to_string(), "content".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        amp_mappings.insert(
            "readFile".to_string(),
            ToolMapping {
                name: "Read".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        amp_mappings.insert(
            "runCmd".to_string(),
            ToolMapping {
                name: "Bash".to_string(),
                direct: true,
                args_map: [
                    ("cmd".to_string(), "cmd".to_string()),
                    ("command".to_string(), "cmd".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        amp_mappings.insert(
            "editFile".to_string(),
            ToolMapping {
                name: "edit_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                    ("old_string".to_string(), "old_str".to_string()),
                    ("old_str".to_string(), "old_str".to_string()),
                    ("new_string".to_string(), "new_str".to_string()),
                    ("new_str".to_string(), "new_str".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        // Content search maps to amp's real `Grep` executor tool (ripgrep-backed,
        // reconstructed first-hand from amp's `executor_tools_register` frame:
        // required `pattern`, optional `path` / `glob` / `caseSensitive` /
        // `literal`). Note amp's Grep rejects `path` together with `glob`, so the
        // amp scenario scopes the search with `path` only.
        amp_mappings.insert(
            "grep".to_string(),
            ToolMapping {
                name: "Grep".to_string(),
                direct: true,
                args_map: [
                    ("pattern".to_string(), "pattern".to_string()),
                    ("path".to_string(), "path".to_string()),
                    ("include".to_string(), "glob".to_string()),
                    ("glob".to_string(), "glob".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        // Directory listing / file discovery maps to amp's real `glob` executor
        // tool (required `filePattern`, optional `limit` / `offset`;
        // `additionalProperties:false`, so ONLY those keys may be leased). The
        // scenario's canonical `listDir` `pattern` becomes amp's `filePattern`.
        amp_mappings.insert(
            "listDir".to_string(),
            ToolMapping {
                name: "glob".to_string(),
                direct: true,
                args_map: [
                    ("pattern".to_string(), "filePattern".to_string()),
                    ("glob_pattern".to_string(), "filePattern".to_string()),
                    ("filePattern".to_string(), "filePattern".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        self.tool_mappings.insert(AgentSoftware::Amp, amp_mappings);
    }

    /// Initialize Qwen tool mappings.
    ///
    /// Qwen Code 0.10.x uses OpenAI API format with snake_case tool names:
    /// `write_file`, `read_file`, `run_shell_command`, and `edit`.
    fn initialize_qwen_tools(&mut self) {
        // Valid tool set from the captured qwen-code 0.14.5 request
        // (agent-requests/qwen/0.14.5/tools.json).
        let mut qwen_tools = std::collections::HashSet::new();
        qwen_tools.insert("write_file".to_string());
        qwen_tools.insert("read_file".to_string());
        qwen_tools.insert("run_shell_command".to_string());
        qwen_tools.insert("edit".to_string());
        qwen_tools.insert("glob".to_string());
        qwen_tools.insert("grep_search".to_string());
        qwen_tools.insert("list_directory".to_string());
        qwen_tools.insert("agent".to_string());
        qwen_tools.insert("skill".to_string());
        qwen_tools.insert("save_memory".to_string());
        qwen_tools.insert("todo_write".to_string());
        qwen_tools.insert("web_fetch".to_string());
        qwen_tools.insert("exit_plan_mode".to_string());
        // Genuine structured-question tool: qwen-code uses `ask_user_question`
        // (Claude-shaped; NOT Gemini's `ask_user`). Pass-through.
        qwen_tools.insert("ask_user_question".to_string());

        self.valid_tools.insert(AgentSoftware::Qwen, qwen_tools);

        let mut qwen_mappings = HashMap::new();

        qwen_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "write_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "file_path".to_string()),
                    ("file_path".to_string(), "file_path".to_string()),
                    ("text".to_string(), "content".to_string()),
                    ("content".to_string(), "content".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        qwen_mappings.insert(
            "readFile".to_string(),
            ToolMapping {
                name: "read_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "absolute_path".to_string()),
                    ("file_path".to_string(), "absolute_path".to_string()),
                    ("absolute_path".to_string(), "absolute_path".to_string()),
                    ("offset".to_string(), "offset".to_string()),
                    ("limit".to_string(), "limit".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        qwen_mappings.insert(
            "runCmd".to_string(),
            ToolMapping {
                name: "run_shell_command".to_string(),
                direct: true,
                args_map: [
                    ("cmd".to_string(), "command".to_string()),
                    ("command".to_string(), "command".to_string()),
                    ("description".to_string(), "description".to_string()),
                    ("cwd".to_string(), "directory".to_string()),
                    ("directory".to_string(), "directory".to_string()),
                    ("timeout".to_string(), "timeout".to_string()),
                    ("is_background".to_string(), "is_background".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        qwen_mappings.insert(
            "editFile".to_string(),
            ToolMapping {
                name: "edit".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "file_path".to_string()),
                    ("file_path".to_string(), "file_path".to_string()),
                    ("old_string".to_string(), "old_string".to_string()),
                    ("new_string".to_string(), "new_string".to_string()),
                    ("replace_all".to_string(), "replace_all".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        qwen_mappings.insert(
            "listDir".to_string(),
            ToolMapping {
                name: "glob".to_string(),
                direct: true,
                args_map: [
                    ("pattern".to_string(), "pattern".to_string()),
                    ("path".to_string(), "path".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        qwen_mappings.insert(
            "grep".to_string(),
            ToolMapping {
                name: "grep_search".to_string(),
                direct: true,
                args_map: [
                    ("pattern".to_string(), "pattern".to_string()),
                    ("path".to_string(), "path".to_string()),
                    ("include".to_string(), "include".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        self.tool_mappings.insert(AgentSoftware::Qwen, qwen_mappings);
    }

    /// Initialize OpenCode tool mappings.
    ///
    /// OpenCode v1.x uses short tool names (`bash`, `read`, `write`, `edit`,
    /// `glob`, `grep`) with **camelCase** parameter names derived from the
    /// TypeScript zod schemas in `vendor/opencode/packages/opencode/src/tool/`:
    ///
    /// - `read`:  `filePath`, `offset?`, `limit?`
    /// - `write`: `filePath`, `content`
    /// - `edit`:  `filePath`, `oldString`, `newString`, `replaceAll?`
    /// - `bash`:  `command`, `timeout?`, `workdir?`, `description`
    /// - `grep`:  `pattern`, `path?`, `include?`
    /// - `glob`:  `pattern`, `path?`
    fn initialize_opencode_tools(&mut self) {
        let mut opencode_tools = std::collections::HashSet::new();
        opencode_tools.insert("bash".to_string());
        opencode_tools.insert("read".to_string());
        opencode_tools.insert("write".to_string());
        opencode_tools.insert("edit".to_string());
        opencode_tools.insert("glob".to_string());
        opencode_tools.insert("grep".to_string());
        self.valid_tools.insert(AgentSoftware::Opencode, opencode_tools);

        let mut opencode_mappings = HashMap::new();

        opencode_mappings.insert(
            "runCmd".to_string(),
            ToolMapping {
                name: "bash".to_string(),
                direct: true,
                args_map: [
                    ("cmd".to_string(), "command".to_string()),
                    ("command".to_string(), "command".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        opencode_mappings.insert(
            "readFile".to_string(),
            ToolMapping {
                name: "read".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "filePath".to_string()),
                    ("file_path".to_string(), "filePath".to_string()),
                    ("offset".to_string(), "offset".to_string()),
                    ("limit".to_string(), "limit".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        opencode_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "write".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "filePath".to_string()),
                    ("file_path".to_string(), "filePath".to_string()),
                    ("text".to_string(), "content".to_string()),
                    ("content".to_string(), "content".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        opencode_mappings.insert(
            "editFile".to_string(),
            ToolMapping {
                name: "edit".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "filePath".to_string()),
                    ("file_path".to_string(), "filePath".to_string()),
                    ("old_string".to_string(), "oldString".to_string()),
                    ("new_string".to_string(), "newString".to_string()),
                    ("replace_all".to_string(), "replaceAll".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        opencode_mappings.insert(
            "listDir".to_string(),
            ToolMapping {
                name: "glob".to_string(),
                direct: true,
                args_map: [
                    ("pattern".to_string(), "pattern".to_string()),
                    ("path".to_string(), "path".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        opencode_mappings.insert(
            "grep".to_string(),
            ToolMapping {
                name: "grep".to_string(),
                direct: true,
                args_map: [
                    ("pattern".to_string(), "pattern".to_string()),
                    ("path".to_string(), "path".to_string()),
                    ("include".to_string(), "include".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        self.tool_mappings.insert(AgentSoftware::Opencode, opencode_mappings);
    }

    fn map_antigravity_tool_call(
        &self,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
    ) -> Option<super::ToolCall> {
        let id = Self::tool_call_id(scenario_call_id);

        match scenario_event_type {
            "writeFile" | "write_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let content = Self::first_string_arg(scenario_args, &["content", "text"])?;
                Some(super::ToolCall {
                    id,
                    name: "write_to_file".to_string(),
                    args: HashMap::from([
                        (
                            "path".to_string(),
                            serde_yaml::Value::String(path.to_string()),
                        ),
                        (
                            "content".to_string(),
                            serde_yaml::Value::String(content.to_string()),
                        ),
                    ]),
                })
            }
            "readFile" | "read_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                Some(super::ToolCall {
                    id,
                    name: "read_file".to_string(),
                    args: HashMap::from([(
                        "path".to_string(),
                        serde_yaml::Value::String(path.to_string()),
                    )]),
                })
            }
            "editFile" | "edit_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let old_string = Self::first_string_arg(scenario_args, &["old_string", "old_str"])?;
                let new_string = Self::first_string_arg(scenario_args, &["new_string", "new_str"])?;
                Some(super::ToolCall {
                    id,
                    name: "edit_file".to_string(),
                    args: HashMap::from([
                        (
                            "path".to_string(),
                            serde_yaml::Value::String(path.to_string()),
                        ),
                        (
                            "old_string".to_string(),
                            serde_yaml::Value::String(old_string.to_string()),
                        ),
                        (
                            "new_string".to_string(),
                            serde_yaml::Value::String(new_string.to_string()),
                        ),
                    ]),
                })
            }
            "agentEdits" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let target = self.resolve_workspace_confined_path(path)?;

                if let Some(content) = Self::first_string_arg(scenario_args, &["content", "text"]) {
                    return Some(super::ToolCall {
                        id,
                        name: "write_to_file".to_string(),
                        args: HashMap::from([
                            (
                                "TargetFile".to_string(),
                                serde_yaml::Value::String(target.to_string_lossy().into_owned()),
                            ),
                            ("Overwrite".to_string(), serde_yaml::Value::Bool(true)),
                            (
                                "CodeContent".to_string(),
                                serde_yaml::Value::String(content.to_string()),
                            ),
                            (
                                "Description".to_string(),
                                serde_yaml::Value::String(
                                    "Create the requested scenario file.".to_string(),
                                ),
                            ),
                            (
                                "toolAction".to_string(),
                                serde_yaml::Value::String("Writing marker file".to_string()),
                            ),
                            (
                                "toolSummary".to_string(),
                                serde_yaml::Value::String("Marker file write".to_string()),
                            ),
                        ]),
                    });
                }

                let command = Self::file_exists_command(&target.to_string_lossy());

                // AntiGravity validates both the command target and Cwd against
                // its active workspace before executing a tool. ScenarioSession
                // rebuilds this profile from the live request's workspace
                // declaration, because REST provisioning can happen after the
                // scenario proxy starts and make its configured root stale.
                let workspace_root = self.workspace_root.as_ref()?;
                Some(super::ToolCall {
                    id,
                    name: "run_command".to_string(),
                    args: HashMap::from([
                        (
                            "CommandLine".to_string(),
                            serde_yaml::Value::String(command),
                        ),
                        (
                            "Cwd".to_string(),
                            serde_yaml::Value::String(
                                workspace_root.to_string_lossy().into_owned(),
                            ),
                        ),
                        (
                            "WaitMsBeforeAsync".to_string(),
                            serde_yaml::Value::Number(serde_yaml::Number::from(10_000_u64)),
                        ),
                        (
                            "toolAction".to_string(),
                            serde_yaml::Value::String("Writing marker file".to_string()),
                        ),
                        (
                            "toolSummary".to_string(),
                            serde_yaml::Value::String("Marker file write".to_string()),
                        ),
                    ]),
                })
            }
            "runCmd" | "run_command" => {
                let command = Self::first_string_arg(scenario_args, &["command", "cmd"])?;
                let cwd = Self::first_string_arg(scenario_args, &["cwd", "workdir"]).unwrap_or(".");
                let cwd = self.resolve_workspace_confined_path(cwd)?;
                Some(super::ToolCall {
                    id,
                    name: "run_command".to_string(),
                    args: HashMap::from([
                        (
                            "CommandLine".to_string(),
                            serde_yaml::Value::String(command.to_string()),
                        ),
                        (
                            "Cwd".to_string(),
                            serde_yaml::Value::String(cwd.to_string_lossy().into_owned()),
                        ),
                        (
                            "WaitMsBeforeAsync".to_string(),
                            serde_yaml::Value::Number(serde_yaml::Number::from(10_000_u64)),
                        ),
                        (
                            "toolAction".to_string(),
                            serde_yaml::Value::String("Running command".to_string()),
                        ),
                        (
                            "toolSummary".to_string(),
                            serde_yaml::Value::String("Command execution".to_string()),
                        ),
                    ]),
                })
            }
            "webSearch" | "web_search" => {
                let query = Self::first_string_arg(scenario_args, &["query"])?;
                Some(super::ToolCall {
                    id,
                    name: "web_search".to_string(),
                    args: HashMap::from([(
                        "query".to_string(),
                        serde_yaml::Value::String(query.to_string()),
                    )]),
                })
            }
            _ => None,
        }
    }

    fn initialize_antigravity_tools(&mut self) {
        let mut agy_tools = std::collections::HashSet::new();
        agy_tools.insert("read_file".to_string());
        agy_tools.insert("write_to_file".to_string());
        agy_tools.insert("edit_file".to_string());
        agy_tools.insert("run_command".to_string());
        agy_tools.insert("web_search".to_string());

        self.valid_tools.insert(AgentSoftware::AntiGravity, agy_tools);

        let mut agy_mappings = HashMap::new();

        agy_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "write_to_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                    ("text".to_string(), "content".to_string()),
                    ("content".to_string(), "content".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        agy_mappings.insert(
            "readFile".to_string(),
            ToolMapping {
                name: "read_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        agy_mappings.insert(
            "runCmd".to_string(),
            ToolMapping {
                name: "run_command".to_string(),
                direct: true,
                args_map: [
                    ("cmd".to_string(), "command".to_string()),
                    ("command".to_string(), "command".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        agy_mappings.insert(
            "editFile".to_string(),
            ToolMapping {
                name: "edit_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                    ("old_string".to_string(), "old_string".to_string()),
                    ("new_string".to_string(), "new_string".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        agy_mappings.insert(
            "webSearch".to_string(),
            ToolMapping {
                name: "web_search".to_string(),
                direct: true,
                args_map: [("query".to_string(), "query".to_string())].into_iter().collect(),
                template_args: None,
            },
        );

        // Backward compatibility mappings (snake_case)
        agy_mappings.insert(
            "write_file".to_string(),
            ToolMapping {
                name: "write_to_file".to_string(),
                direct: true,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("content".to_string(), "content".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: None,
            },
        );

        agy_mappings.insert(
            "read_file".to_string(),
            ToolMapping {
                name: "read_file".to_string(),
                direct: true,
                args_map: [("path".to_string(), "path".to_string())].into_iter().collect(),
                template_args: None,
            },
        );

        agy_mappings.insert(
            "run_command".to_string(),
            ToolMapping {
                name: "run_command".to_string(),
                direct: true,
                args_map: [("command".to_string(), "command".to_string())].into_iter().collect(),
                template_args: None,
            },
        );

        agy_mappings.insert(
            "web_search".to_string(),
            ToolMapping {
                name: "web_search".to_string(),
                direct: true,
                args_map: [("query".to_string(), "query".to_string())].into_iter().collect(),
                template_args: None,
            },
        );

        self.tool_mappings.insert(AgentSoftware::AntiGravity, agy_mappings);
    }
}

/// The set of tool names an agent declared in its incoming API request.
///
/// Every API request the proxy receives carries a `tools` array — the agent
/// telling the LLM which tools it is allowed to call. That array is the ground
/// truth for *this* agent build on *this* platform, regardless of how the
/// static per-family [`ToolProfiles`] was authored.
///
/// An **empty** `DeclaredTools` means "no live request observed" — in that case
/// reconciliation is a no-op and the static profile default is used verbatim.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclaredTools {
    names: std::collections::HashSet<String>,
    argument_names: HashMap<String, std::collections::HashSet<String>>,
    /// Tools advertised *inside* a `type: "custom"` host tool, keyed by the
    /// nested tool's name. See [`NestedToolDeclaration`].
    nested_tools: HashMap<String, NestedToolDeclaration>,
}

/// A tool the agent advertised *inside* a `type: "custom"` host tool rather
/// than as a structured entry of its own.
///
/// Codex 0.144 moved its shell and file tools behind a JavaScript-orchestration
/// host tool named `exec`: the wire `tools` array declares only
/// `{"type": "custom", "name": "exec", …}`, and the tools that used to be
/// callable directly (`exec_command`, `apply_patch`, `write_stdin`, `view_image`,
/// …) are reachable only from JavaScript passed as that host tool's freeform
/// input — "All nested tools are available on the global `tools` object, for
/// example `await tools.exec_command(...)`", as its own description puts it.
///
/// Those nested tools ARE declared: codex spells each one out in the host
/// tool's description as a ``### `name` `` section carrying a TypeScript
/// `declare const tools: { name(args: { … }): … };` block, which names every
/// argument and its type. The declaration is prose only because the Responses
/// `tools` schema has no structured slot for a tool nested inside a tool.
///
/// Parsing those blocks is what keeps declared-tool reconciliation honest
/// across the rolling codex window (see the "Rolling-window policy" section of
/// `milestones/Multi-Version-Agent-Compatibility.milestones.org`): codex
/// 0.137–0.143 declare `exec_command` flat, 0.144+ declare it nested, and the
/// proxy has to emit whichever shape the connected build actually advertised
/// rather than switching on a version number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedToolDeclaration {
    /// Name of the `type: "custom"` tool this nested tool is reached through.
    pub host: String,
    /// Argument names the nested tool's TypeScript declaration lists. Empty
    /// when it takes no arguments, or when `freeform` is set.
    pub argument_names: std::collections::HashSet<String>,
    /// Whether the nested tool takes one raw string
    /// (`apply_patch(input: string)`) instead of an object literal.
    pub freeform: bool,
}

impl DeclaredTools {
    /// Build a declared-tool set from an iterator of tool names.
    pub fn from_names<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            names: names.into_iter().map(Into::into).collect(),
            argument_names: HashMap::new(),
            nested_tools: HashMap::new(),
        }
    }

    /// Extract the declared tool names from a raw API request payload.
    ///
    /// Handles the tool-array shapes the proxy serves:
    /// - Anthropic / OpenAI Responses: `tools: [{ "name": "Bash", ... }]`
    /// - OpenAI chat-completions:      `tools: [{ "type": "function",
    ///   "function": { "name": "Bash", ... } }]`
    /// - Codex 0.144+ Responses WebSocket: tools nested under a developer
    ///   `additional_tools` input item, and further nested inside `namespace`
    ///   entries (e.g. `functions.exec.shell_command`).
    /// - Codex 0.144+ `type: "custom"` JavaScript hosts: tools advertised in a
    ///   host tool's description rather than as entries of their own (see
    ///   [`NestedToolDeclaration`]).
    ///
    /// Returns an empty set (a no-op for reconciliation) when no tools are
    /// present, so callers can always thread the result through unconditionally.
    pub fn from_request_payload(payload: &serde_json::Value) -> Self {
        let mut names = std::collections::HashSet::new();
        let mut argument_names = HashMap::new();
        let mut nested_tools = HashMap::new();
        if let Some(tools) = super::declared_tool_definitions(payload) {
            for entry in tools {
                Self::collect_tool_entry(entry, &mut names, &mut argument_names, &mut nested_tools);
            }
        }
        Self {
            names,
            argument_names,
            nested_tools,
        }
    }

    /// Recurse into a tool entry, expanding `type: "namespace"` wrappers.
    ///
    /// Codex 0.144+ groups tools under namespaces (e.g. the
    /// `functions.collaboration` and `functions.exec` groups the codex CLI
    /// advertises). Each namespace entry has a `type: "namespace"` marker, its
    /// own `name` (the namespace, not a callable tool), and a `tools` array
    /// listing the actual functions. Flatten those child function names into
    /// the declared-tool set so reconciliation can still see e.g. `exec_command`
    /// when it lives inside `namespace: "collaboration"`.
    fn collect_tool_entry(
        entry: &serde_json::Value,
        names: &mut std::collections::HashSet<String>,
        argument_names: &mut HashMap<String, std::collections::HashSet<String>>,
        nested_tools: &mut HashMap<String, NestedToolDeclaration>,
    ) {
        if entry.get("type").and_then(|v| v.as_str()) == Some("namespace") {
            if let Some(children) = entry.get("tools").and_then(|v| v.as_array()) {
                for child in children {
                    Self::collect_tool_entry(child, names, argument_names, nested_tools);
                }
            }
            return;
        }

        if let Some(name) = Self::tool_entry_name(entry) {
            let name = name.to_string();

            // A `type: "custom"` tool may be a JavaScript host that advertises
            // further tools in its description. Record those too: they are the
            // only declaration the agent makes of capabilities that used to be
            // flat tools, so reconciliation has to be able to see them.
            if entry.get("type").and_then(|v| v.as_str()) == Some("custom") {
                if let Some(description) = entry.get("description").and_then(|v| v.as_str()) {
                    for (nested, declaration) in
                        Self::parse_nested_tool_declarations(&name, description)
                    {
                        // First host to advertise a name wins, so a later host
                        // cannot silently re-point an established capability.
                        nested_tools.entry(nested).or_insert(declaration);
                    }
                }
            }

            let arguments = Self::tool_entry_argument_names(entry);
            if !arguments.is_empty() {
                argument_names.insert(name.clone(), arguments);
            }
            names.insert(name);
        }
    }

    /// Marker that opens a nested tool's TypeScript declaration inside a
    /// JavaScript host tool's description.
    ///
    /// Codex emits one of these per nested tool, inside a fenced TypeScript
    /// block. The layout is significant — see
    /// [`Self::parse_nested_argument_names`]:
    ///
    /// ```text
    /// declare const tools: { exec_command(args: {
    ///   // Shell command to execute.
    ///   cmd: string;
    /// }): Promise<{ ... }>; };
    /// ```
    const NESTED_TOOL_DECL_MARKER: &str = "declare const tools: {";

    /// Parse the nested tool declarations out of a JavaScript host tool's
    /// description. See [`NestedToolDeclaration`] for why they live there.
    ///
    /// Deliberately tolerant: an unrecognised or reshaped block is skipped
    /// rather than guessed at, which degrades to today's flat-only behaviour
    /// instead of emitting a call the agent cannot route.
    fn parse_nested_tool_declarations(
        host: &str,
        description: &str,
    ) -> Vec<(String, NestedToolDeclaration)> {
        let mut declarations = Vec::new();
        for block in description.split(Self::NESTED_TOOL_DECL_MARKER).skip(1) {
            let block = block.trim_start();
            // The tool name runs up to the opening paren of its parameter list.
            let Some(paren) = block.find('(') else {
                continue;
            };
            let name = block[..paren].trim();
            if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }

            // "Nested tool methods take either a string or an object as their
            // input argument" — `apply_patch(input: string)` is the former,
            // `exec_command(args: { … })` the latter.
            let parameters = &block[paren + 1..];
            let Some(colon) = parameters.find(':') else {
                continue;
            };
            let parameter_type = parameters[colon + 1..].trim_start();
            let freeform = !parameter_type.starts_with('{');
            let argument_names = if freeform {
                std::collections::HashSet::new()
            } else {
                Self::parse_nested_argument_names(parameter_type)
            };

            declarations.push((
                name.to_string(),
                NestedToolDeclaration {
                    host: host.to_string(),
                    argument_names,
                    freeform,
                },
            ));
        }
        declarations
    }

    /// Argument names of a nested tool's object parameter type.
    ///
    /// The declaration is pretty-printed with one property per line at a fixed
    /// two-space indent, and the object literal is closed by a `}` in column
    /// zero (`}): Promise<…>; };`). Nested object and union types are indented
    /// deeper, so the exact-indent check keeps only the tool's own top-level
    /// arguments and never descends into a property's own shape.
    fn parse_nested_argument_names(object_type: &str) -> std::collections::HashSet<String> {
        let mut names = std::collections::HashSet::new();
        for line in object_type.lines().skip(1) {
            if line.starts_with('}') {
                break;
            }
            let Some(property) = line.strip_prefix("  ") else {
                continue;
            };
            // Deeper indentation is a nested type; `//` is a doc comment.
            if property.starts_with(' ') || property.starts_with("//") {
                continue;
            }
            let Some(colon) = property.find(':') else {
                continue;
            };
            // `token_budget?: number` — the `?` marks the argument optional.
            let name = property[..colon].trim_end().trim_end_matches('?');
            if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                names.insert(name.to_string());
            }
        }
        names
    }
    /// Extract the declared name of a single tool entry.
    ///
    /// Handles both tool-array shapes the proxy serves:
    /// - Anthropic / OpenAI Responses: `{ "name": "Bash", ... }`
    /// - OpenAI chat-completions:      `{ "type": "function",
    ///   "function": { "name": "Bash", ... } }`
    ///
    /// Public so fixture canonicalization (agent-request tool-definition
    /// tracking) can key/sort tools by their declared name without duplicating
    /// the shape handling.
    pub fn tool_entry_name(tool: &serde_json::Value) -> Option<&str> {
        tool.get("name")
            .and_then(|n| n.as_str())
            .or_else(|| tool.get("function").and_then(|f| f.get("name")).and_then(|n| n.as_str()))
    }

    fn tool_entry_argument_names(tool: &serde_json::Value) -> std::collections::HashSet<String> {
        let Some(schema) = tool
            .get("parameters")
            .or_else(|| tool.get("input_schema"))
            .or_else(|| tool.get("function").and_then(|f| f.get("parameters")))
        else {
            return std::collections::HashSet::new();
        };

        let mut names = std::collections::HashSet::new();
        if let Some(properties) = schema.get("properties").and_then(|value| value.as_object()) {
            names.extend(properties.keys().cloned());
        }
        if let Some(required) = schema.get("required").and_then(|value| value.as_array()) {
            names.extend(required.iter().filter_map(|value| value.as_str().map(str::to_string)));
        }
        names
    }

    /// Whether the agent declared no tools (no live request observed).
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Whether the agent declared a tool with exactly this name.
    pub fn contains(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    /// Every tool name the agent declared as a callable entry of its own.
    ///
    /// Namespace wrappers are already flattened away, so this is the set that
    /// incoming-request validation should be judged against.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.names.iter().map(String::as_str)
    }

    /// How `name` is reached when the agent advertised it inside a
    /// `type: "custom"` JavaScript host tool instead of as a tool of its own.
    ///
    /// Returns `None` for a tool the agent declared flat (or did not declare at
    /// all), which is what keeps the flat path in charge on the codex builds
    /// that still offer it.
    pub fn nested_tool(&self, name: &str) -> Option<&NestedToolDeclaration> {
        self.nested_tools.get(name)
    }

    fn declared_argument_names(
        &self,
        tool_name: &str,
    ) -> Option<&std::collections::HashSet<String>> {
        self.argument_names.get(tool_name)
    }
}

/// Equivalence classes for tools that provide the *same logical capability*
/// under different names across agent families, versions and platforms.
///
/// The static per-agent [`ToolProfiles`] map a scenario step to one concrete
/// native tool name (e.g. Codex `runCmd` → `exec_command`). Those names drift:
///
/// - `claude-code-acp` advertises `Bash` on POSIX but `PowerShell` on Windows.
/// - `codex-acp` 0.10.x / codex ≤0.130 advertise `exec_command`; codex-acp
///   0.14.0 / codex 0.131 renamed it to `shell_command`.
///
/// Rather than special-casing every drift with `cfg!` flags or version checks,
/// the proxy reconciles the profile default against the tool names the agent
/// *actually declared* in its request: if the default is gone but a sibling
/// from the same group is present, the declared sibling is emitted instead.
///
/// Each inner slice is one capability class. Order is irrelevant; membership is
/// what matters. Keep the canonical/profile-default names in here too so a
/// declared canonical name still resolves within its own group.
const TOOL_ALIAS_GROUPS: &[&[&str]] = &[
    // Shell / command execution.
    &[
        "Bash",
        "PowerShell",
        "exec_command",
        "shell_command",
        "shell",
        "run_command",
        "run_terminal_command",
        "run_terminal_cmd",
        "run_shell_command",
        "bash",
        "execute_bash",
    ],
    // Streaming stdin to a running shell process (Codex companion to the
    // shell tool — renamed alongside exec_command → shell_command).
    &["write_stdin", "send_input"],
    // Whole-file write / create. `file_editor` is Cursor's client-side
    // whole-file write/create tool: the scenario tool-map lowers cursor
    // `writeFile`/`editFile` to `file_editor`, while the `cursor_proto` mock
    // broadcasts the SAME served AgentService Write as `write_file` (cursor
    // rewrites the whole file for both create and edit). Grouping them here
    // makes the expected native name and the proxy→AHR broadcast canonicalize
    // to the same capability so the ScenarioExpectation agreement holds.
    &[
        "Write",
        "write_file",
        "write",
        "create_file",
        "file_editor",
        "write_to_file",
    ],
    // File read.
    &["Read", "read_file", "read", "view", "cat"],
    // In-place edit / string replacement.
    &[
        "Edit",
        "edit_file",
        "edit",
        "replace",
        "search_replace",
        "replace_in_file",
        "str_replace",
        "apply_patch",
    ],
];

impl ToolProfiles {
    /// Look up the alias group containing `name`, if any.
    fn alias_group_for(name: &str) -> Option<&'static [&'static str]> {
        TOOL_ALIAS_GROUPS.iter().copied().find(|group| group.contains(&name))
    }

    /// Map a native tool name to the canonical name of its capability group.
    ///
    /// Aliases for the *same* capability then compare equal regardless of the
    /// agent build or platform that produced them — `PowerShell`,
    /// `shell_command`, and `exec_command` all canonicalize to `Bash`;
    /// `read_file` and `cat` to `Read`. Names with no known alias group are
    /// returned unchanged. This lets callers (e.g. the session-file agreement
    /// tests) compare observed tool sequences against profile expectations
    /// without re-encoding every platform-specific tool rename.
    pub fn canonical_capability_name(name: &str) -> &str {
        match Self::alias_group_for(name) {
            Some(group) => group.first().copied().unwrap_or(name),
            None => name,
        }
    }

    /// Reconcile a profile's default native tool name against the tool set the
    /// connected agent actually declared in its incoming request.
    ///
    /// Resolution rules (in order):
    /// 1. No declared tools observed → keep `default` (static profile wins).
    /// 2. `default` is itself declared → keep `default`.
    /// 3. `default` is not declared but a sibling from the same alias group is
    ///    declared → emit that declared sibling. (If several siblings are
    ///    declared, the first in group order is chosen, deterministically.)
    /// 4. Nothing in the group is declared → keep `default` and warn: the
    ///    profile is stale and the archive should be refreshed.
    ///
    /// This is what makes the proxy platform- and version-agnostic: the Claude
    /// `Bash`↔`PowerShell` split and the Codex `exec_command`↔`shell_command`
    /// rename are both resolved purely by observation.
    pub fn reconcile_tool_name(default: &str, declared: &DeclaredTools) -> String {
        if declared.is_empty() || declared.contains(default) {
            return default.to_string();
        }

        let Some(group) = Self::alias_group_for(default) else {
            // `default` has no known siblings — nothing we can do but keep it.
            tracing::warn!(
                "tool reconciliation: profile tool '{default}' is not declared by the agent \
                 and has no known alias group; emitting it unchanged",
            );
            return default.to_string();
        };

        if let Some(alias) = group
            .iter()
            .copied()
            .find(|alias| *alias != default && declared.contains(alias))
        {
            tracing::info!(
                "tool reconciliation: profile tool '{default}' not declared; \
                 emitting declared alias '{alias}' from the same capability group",
            );
            return alias.to_string();
        }

        tracing::warn!(
            "tool reconciliation: neither profile tool '{default}' nor any alias \
             {group:?} is declared by the agent; emitting '{default}' unchanged \
             (the static profile or the agent-requests archive is likely stale)",
        );
        default.to_string()
    }

    /// Spelling of the "command string" argument for a shell-class tool.
    ///
    /// Every shell alias takes a single command/script string, but they
    /// disagree on the argument's *name*: Codex's legacy `exec_command` calls
    /// it `cmd`, while codex-acp 0.14.0's `shell_command`, Claude's
    /// `Bash`/`PowerShell`, and Gemini/Qwen's `run_shell_command` all call it
    /// `command`. Returns `None` for tools that are not shell tools.
    fn shell_command_arg_key(tool: &str) -> Option<&'static str> {
        match tool {
            "exec_command" => Some("cmd"),
            "shell_command"
            | "Bash"
            | "PowerShell"
            | "shell"
            | "run_command"
            | "run_terminal_command"
            | "run_terminal_cmd"
            | "run_shell_command"
            | "bash"
            | "execute_bash" => Some("command"),
            _ => None,
        }
    }

    /// Redirect a mapped call onto the `type: "custom"` JavaScript host tool
    /// the agent advertised it inside, rewriting the arguments into the host's
    /// freeform JavaScript input.
    ///
    /// Codex 0.144 stopped declaring `exec_command` / `apply_patch` /
    /// `write_stdin` as callable tools and made them reachable only from the
    /// JavaScript body of a custom tool named `exec` (see
    /// [`NestedToolDeclaration`]). Flat-name reconciliation cannot repair that
    /// on its own: no member of the shell alias group is declared any more, so
    /// [`Self::reconcile_tool_name`] falls through to its "profile is stale"
    /// branch and emits the static name unchanged.
    ///
    /// What that costs is worth spelling out, because it is why this is not a
    /// cosmetic mismatch. Codex 0.153.4's tool router answers the undeclared
    /// call with `error=unsupported call: shell_command` — and then *reports
    /// the turn as successful anyway*, emitting the scripted "Created test.txt
    /// successfully." agent message while having written nothing. The failure
    /// therefore surfaces at whatever later step reads the file, arbitrarily
    /// far from the tool call that never ran.
    ///
    /// Returns `false` — leaving flat reconciliation in charge — whenever the
    /// agent declared nothing at all (a unit test, or a request with no tools),
    /// declared this capability flat under any of its alias spellings (codex
    /// ≤ 0.143 and every other agent family), or advertised no nested tool for
    /// it. That is what satisfies the rolling-window rule in
    /// `milestones/Multi-Version-Agent-Compatibility.milestones.org`: both
    /// shapes stay supported, and which one is emitted is decided purely by
    /// what the connected build declared.
    fn redirect_call_to_nested_host(call: &mut super::ToolCall, declared: &DeclaredTools) -> bool {
        if declared.is_empty() {
            return false;
        }

        // Every spelling of this capability: the mapped name first, then its
        // aliases. A flat declaration of ANY of them means the build still
        // routes a direct call, and flat reconciliation is the right answer.
        let aliases = Self::alias_group_for(&call.name).unwrap_or(&[]);
        // Owned, because the candidate may be borrowed from `call.name` and the
        // rewrite below needs `call` mutably.
        let mut nested_match: Option<(String, &NestedToolDeclaration)> = None;
        for candidate in std::iter::once(call.name.as_str())
            .chain(aliases.iter().copied().filter(|alias| *alias != call.name))
        {
            if declared.contains(candidate) {
                return false;
            }
            if nested_match.is_none() {
                if let Some(declaration) = declared.nested_tool(candidate) {
                    nested_match = Some((candidate.to_string(), declaration));
                }
            }
        }
        let Some((nested, declaration)) = nested_match else {
            return false;
        };

        // Aliases spell their arguments differently, and it is the NESTED
        // tool's schema the JavaScript call has to satisfy: the static Codex
        // profile emits `shell_command`'s `command`, while the nested
        // `exec_command` declares `cmd`.
        if let (Some(from_key), Some(to_key)) = (
            Self::shell_command_arg_key(&call.name),
            Self::shell_command_arg_key(&nested),
        ) {
            if from_key != to_key {
                if let Some(value) = call.args.remove(from_key) {
                    call.args.insert(to_key.to_string(), value);
                }
            }
        }

        // Drop arguments the nested declaration does not list. The JavaScript
        // bridge hands the object to the same `additionalProperties: false`
        // deserializer the flat tool used, so one stale key fails the call as a
        // whole. Only done when the declaration actually parsed some arguments,
        // so an unrecognised block degrades to passing them all through.
        if !declaration.argument_names.is_empty() {
            call.args.retain(|key, _| {
                let kept = declaration.argument_names.contains(key);
                if !kept {
                    tracing::info!(
                        "tool reconciliation: nested tool '{nested}' does not declare \
                         argument '{key}'; dropping it",
                    );
                }
                kept
            });
        }

        let input = Self::nested_tool_js_input(&nested, declaration, &call.args);
        tracing::info!(
            "tool reconciliation: profile tool '{}' is not declared; the agent advertises \
             '{nested}' inside custom tool '{}', emitting it as JavaScript",
            call.name,
            declaration.host,
        );
        call.name = declaration.host.clone();
        call.args = HashMap::from([("input".to_string(), serde_yaml::Value::String(input))]);
        true
    }

    /// Build the JavaScript body that invokes `nested` through its custom host
    /// tool.
    ///
    /// The shape comes from the host tool's own description: "All nested tools
    /// are available on the global `tools` object, for example
    /// `await tools.exec_command(...)`", and "Nested tool methods take either a
    /// string or an object as their input argument."
    ///
    /// The result is forwarded through the host's `text()` helper so the tool's
    /// output still reaches the transcript — `text` "Appends a text item.
    /// Non-string values are stringified with `JSON.stringify(...)` when
    /// possible" — keeping the recorded session comparable to what the flat
    /// tool produced on older builds.
    fn nested_tool_js_input(
        nested: &str,
        declaration: &NestedToolDeclaration,
        args: &HashMap<String, serde_yaml::Value>,
    ) -> String {
        let argument = if declaration.freeform {
            // A freeform nested tool takes the raw text its flat counterpart
            // carried. JSON string escaping is valid JavaScript escaping.
            serde_json::to_string(&Self::freeform_argument_text(args))
                .unwrap_or_else(|_| "\"\"".to_string())
        } else {
            // A BTreeMap, not the call's HashMap: this JavaScript is recorded
            // into session fixtures and asserted on, so key order must be
            // stable across runs.
            let ordered: std::collections::BTreeMap<&String, &serde_yaml::Value> =
                args.iter().collect();
            serde_json::to_string(&ordered).unwrap_or_else(|_| "{}".to_string())
        };
        format!("const result = await tools.{nested}({argument});\ntext(result);\n")
    }

    /// The single text payload a freeform tool carries.
    ///
    /// Mirrors the precedence the Responses `custom_tool_call` serializer uses:
    /// the conventional key first, then the sole string argument — iterated in
    /// sorted order so a multi-argument call is at least deterministic.
    fn freeform_argument_text(args: &HashMap<String, serde_yaml::Value>) -> String {
        for key in ["patch", "input"] {
            if let Some(serde_yaml::Value::String(text)) = args.get(key) {
                return text.clone();
            }
        }
        let ordered: std::collections::BTreeMap<&String, &serde_yaml::Value> =
            args.iter().collect();
        ordered
            .values()
            .find_map(|value| match value {
                serde_yaml::Value::String(text) => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Reconcile a fully-built [`super::ToolCall`] in place against the agent's
    /// declared tool set, rewriting `name` to the declared alias when needed.
    ///
    /// Renaming the tool is not enough: aliased tools share a logical
    /// capability but may spell their *arguments* differently. The shell group
    /// is the live example — codex-acp 0.14.0's `shell_command` requires the
    /// command-string argument to be named `command`, whereas the static Codex
    /// profile emits `exec_command`'s `cmd`. When the name changes we also
    /// rename that argument so the emitted call matches the declared alias's
    /// schema (which is `additionalProperties: false`, so a stale key name is
    /// rejected with `missing field 'command'`).
    fn reconcile_tool_call(call: &mut super::ToolCall, declared: &DeclaredTools) {
        // A capability the agent only advertised *inside* a JavaScript host
        // tool cannot be reached by any flat name, so that redirection has to
        // be tried before flat-name reconciliation gets to keep a stale one.
        if Self::redirect_call_to_nested_host(call, declared) {
            return;
        }

        let reconciled = Self::reconcile_tool_name(&call.name, declared);
        if reconciled != call.name {
            if let (Some(from_key), Some(to_key)) = (
                Self::shell_command_arg_key(&call.name),
                Self::shell_command_arg_key(&reconciled),
            ) {
                if from_key != to_key {
                    if let Some(value) = call.args.remove(from_key) {
                        call.args.insert(to_key.to_string(), value);
                    }
                }
            }
            call.name = reconciled;
        }
        Self::reconcile_declared_argument_alias(call, declared, &["file_path", "filePath"]);

        if call.name == "wait_agent" {
            let Some(declared_arguments) = declared.declared_argument_names(&call.name) else {
                return;
            };
            if !declared_arguments.contains("targets") && call.args.remove("targets").is_some() {
                tracing::info!(
                    "tool reconciliation: declared wait_agent schema is mailbox-wide; \
                     removing the legacy targets argument"
                );
            }
        }
    }

    fn reconcile_declared_argument_alias(
        call: &mut super::ToolCall,
        declared: &DeclaredTools,
        aliases: &[&str],
    ) {
        let Some(declared_arguments) = declared.declared_argument_names(&call.name) else {
            return;
        };
        let Some(target_key) =
            aliases.iter().copied().find(|alias| declared_arguments.contains(*alias))
        else {
            return;
        };
        if call.args.contains_key(target_key) {
            return;
        }
        let Some(source_key) = aliases
            .iter()
            .copied()
            .find(|alias| *alias != target_key && call.args.contains_key(*alias))
        else {
            return;
        };
        if let Some(value) = call.args.remove(source_key) {
            tracing::info!(
                "tool reconciliation: declared tool '{}' expects argument '{}'; \
                 renaming stale argument '{}'",
                call.name,
                target_key,
                source_key
            );
            call.args.insert(target_key.to_string(), value);
        }
    }

    /// Map a scenario tool event to an agent-native tool call, reconciling the
    /// resulting tool name against the tools the agent declared in its request.
    ///
    /// This is the version-/platform-agnostic entry point: callers that have
    /// observed a live request thread the [`DeclaredTools`] through here so the
    /// emitted tool name always matches what the connected agent build accepts.
    /// [`Self::map_tool_call`] / [`Self::map_tool_call_with_id`] delegate here
    /// with an empty declared set, preserving the static-profile behavior for
    /// callers that have no live request (e.g. unit tests).
    pub fn map_tool_call_for_declared(
        &self,
        agent: AgentSoftware,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
        declared: &DeclaredTools,
    ) -> Option<super::ToolCall> {
        // Copilot ships TWO file-editing vocabularies and picks one per run, so
        // the choice cannot be made from the static profile; see
        // [`Self::map_copilot_native_file_call`].
        if agent == AgentSoftware::Copilot {
            if let Some(call) = self.map_copilot_native_file_call(
                scenario_event_type,
                scenario_args,
                scenario_call_id,
                declared,
            ) {
                return Some(call);
            }
        }

        let mut call = self.map_tool_call_with_id(
            agent,
            scenario_event_type,
            scenario_args,
            scenario_call_id,
        )?;
        Self::reconcile_tool_call(&mut call, declared);
        Some(call)
    }

    /// A file write expressed in Copilot's `create` / `edit` vocabulary, for the
    /// runs that offer it instead of `apply_patch`.
    ///
    /// Copilot CLI 1.0.80 advertises ONE of two file-editing vocabularies, and
    /// which one is decided per run rather than by version or platform: some
    /// runs offer `apply_patch` (with `rg`), others offer `create` + `edit`
    /// (with `grep`). Both are the same binary — a session spawned by the
    /// launcher and an `ah ask` dispatch on the same machine, minutes apart, got
    /// one each. So neither can be baked into the static profile; the tool the
    /// agent DECLARED in its live request is the only reliable statement of what
    /// it will accept.
    ///
    /// Name reconciliation alone is not enough here, and that is the trap this
    /// exists to close: `apply_patch` and `edit` sit in the same capability
    /// group, so a mapped `apply_patch` call was renamed to `edit` and sent with
    /// `apply_patch`'s freeform `input` argument. Copilot answered every one of
    /// them with `Invalid input: "path": Required`, the session ended reporting
    /// success, and the phase that read the file it should have written failed
    /// far away from the cause. The ARGUMENTS have to change with the name.
    ///
    /// Returns `None` — leaving the `apply_patch` mapping in charge — whenever
    /// the request declared `apply_patch`, declared nothing at all (a unit test,
    /// or a request with no tools), or names a step that is not a file write.
    fn map_copilot_native_file_call(
        &self,
        scenario_event_type: &str,
        scenario_args: &HashMap<String, serde_yaml::Value>,
        scenario_call_id: Option<&str>,
        declared: &DeclaredTools,
    ) -> Option<super::ToolCall> {
        if declared.is_empty() || declared.contains("apply_patch") {
            return None;
        }
        if !declared.contains("create") && !declared.contains("edit") {
            return None;
        }

        let id = Self::tool_call_id(scenario_call_id);
        let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
        // Both tools document "Path *MUST* be absolute", and reject a relative
        // one outright.
        let resolved = self.resolve_copilot_native_file_path(path);
        if !Path::new(&resolved).is_absolute() {
            return None;
        }

        match scenario_event_type {
            // A string replacement is what `edit` already is.
            "editFile" | "edit_file" => {
                let old_str = Self::first_string_arg(scenario_args, &["old_string", "old_str"])?;
                let new_str = Self::first_string_arg(scenario_args, &["new_string", "new_str"])?;
                declared.contains("edit").then(|| super::ToolCall {
                    id,
                    name: "edit".to_string(),
                    args: HashMap::from([
                        ("path".to_string(), serde_yaml::Value::String(resolved)),
                        (
                            "old_str".to_string(),
                            serde_yaml::Value::String(old_str.to_string()),
                        ),
                        (
                            "new_str".to_string(),
                            serde_yaml::Value::String(new_str.to_string()),
                        ),
                    ]),
                })
            }
            // A whole-file body.
            //
            // `edit` replaces a string inside a file that must already exist, so
            // it carries a rewrite: the string it replaces is the file's ENTIRE
            // current body, read back from the file itself and therefore unique
            // in it by construction.
            //
            // A file that does not exist yet cannot go through `create`, which
            // is the obvious candidate and the wrong one: it refuses a path
            // whose parent directory is missing ("Parent directory … does not
            // exist. You need to create it before creating the file."), and the
            // directory a phase writes into is routinely one the phase is
            // expected to make — `ah design` names a per-concept directory in
            // the prompt and creates nothing. One scenario step is one tool
            // call, so a step that needed `mkdir` and then `create` had no way
            // to say so, and every concept failed on its first file. The shell
            // tool does both in one call, and it is the same tool a real
            // Copilot run would reach for.
            "writeFile" | "write_file" | "agentEdits" => {
                let content = Self::first_string_arg(scenario_args, &["text", "content"])?;
                if let Ok(existing) = std::fs::read_to_string(&resolved) {
                    return declared.contains("edit").then(|| super::ToolCall {
                        id,
                        name: "edit".to_string(),
                        args: HashMap::from([
                            ("path".to_string(), serde_yaml::Value::String(resolved)),
                            ("old_str".to_string(), serde_yaml::Value::String(existing)),
                            (
                                "new_str".to_string(),
                                serde_yaml::Value::String(content.to_string()),
                            ),
                        ]),
                    });
                }
                // Named after the SHELL, so which one the run offers says which
                // host it is on, and the command has to be written in that
                // shell's language.
                let (shell, command) = if declared.contains("powershell") {
                    (
                        "powershell",
                        Self::powershell_write_file_command(&resolved, content),
                    )
                } else if declared.contains("bash") {
                    ("bash", Self::python_write_file_command(&resolved, content))
                } else {
                    return None;
                };
                Some(super::ToolCall {
                    id,
                    name: shell.to_string(),
                    args: HashMap::from([
                        ("command".to_string(), serde_yaml::Value::String(command)),
                        (
                            "description".to_string(),
                            serde_yaml::Value::String(
                                "Write the file this step produces".to_string(),
                            ),
                        ),
                        (
                            "mode".to_string(),
                            serde_yaml::Value::String("sync".to_string()),
                        ),
                    ]),
                })
            }
            _ => None,
        }
    }

    /// A PowerShell one-liner that writes `content` to `path`, parents and all.
    ///
    /// The body travels as base64 and is written as RAW BYTES: PowerShell's text
    /// cmdlets would both re-encode it and translate `\n` to `\r\n`, and a
    /// scenario's content check is byte-exact. Only the path is interpolated,
    /// and it is single-quoted (PowerShell's literal string) with its own quotes
    /// doubled, so a path containing a quote cannot end the string.
    fn powershell_write_file_command(path: &str, content: &str) -> String {
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
        let quoted = format!("'{}'", path.replace('\'', "''"));
        format!(
            "$ErrorActionPreference = 'Stop'; \
             $target = {quoted}; \
             $parent = Split-Path -Parent $target; \
             if ($parent -and -not (Test-Path -LiteralPath $parent)) {{ \
             New-Item -ItemType Directory -Force -Path $parent | Out-Null }}; \
             [IO.File]::WriteAllBytes($target, [Convert]::FromBase64String('{encoded}'))"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The code and the decoded base64 arguments of a generated
    /// `python3 -c '<code>' '<arg>'...` command (`ToolProfiles::python_command`).
    fn python_code_and_args(cmd: &str) -> (String, Vec<String>) {
        use base64::Engine as _;
        assert!(cmd.starts_with("python3 -c '"), "{cmd}");
        // Every word after `-c` is single-quoted and holds no single quote,
        // so the quoted words are the odd pieces between quotes.
        let words: Vec<&str> = cmd.split('\'').skip(1).step_by(2).collect();
        let args = words[1..]
            .iter()
            .map(|arg| {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(arg)
                    .expect("every argument is base64");
                String::from_utf8(bytes).expect("UTF-8")
            })
            .collect();
        (words[0].to_string(), args)
    }

    fn string_arg(value: &str) -> serde_yaml::Value {
        serde_yaml::Value::String(value.to_string())
    }

    /// RA-Gemini / RA-Qwen guard: each agent's genuine question tool must map as a
    /// pass-through (not fall to `_ => None`, which `process_response_parts` would
    /// silently drop — the bug that blocked RA-Claude's `AskUserQuestion`). Gemini
    /// uses `ask_user`; qwen-code uses `ask_user_question` (Claude-shaped; captured
    /// from qwen-code 0.14.5). Also confirms the tool is in each valid-tools profile.
    #[test]
    fn gemini_and_qwen_ask_user_maps_as_passthrough_and_is_valid() {
        let profiles = ToolProfiles::new();
        let mut args = HashMap::new();
        args.insert("questions".to_string(), serde_yaml::Value::Sequence(vec![]));
        for (agent, tool) in [
            (AgentSoftware::Gemini, "ask_user"),
            (AgentSoftware::Qwen, "ask_user_question"),
        ] {
            let call = profiles
                .map_tool_call_with_id(agent, tool, &args, Some("q1"))
                .unwrap_or_else(|| panic!("{agent:?} must map {tool} as a pass-through"));
            assert_eq!(call.name, tool, "{agent:?} keeps the genuine tool name");
            assert!(
                profiles.valid_tools_for_agent_type(agent).contains(tool),
                "{agent:?} valid-tools profile must include {tool}"
            );
        }
    }

    /// MiniMax Code campaign M7: scenario events map onto the tool names and
    /// argument keys MiniMax Code 0.7.6 declares, every mapped name is in its
    /// valid-tools profile, and its genuine question tool passes through.
    #[test]
    fn minimax_code_scenario_events_map_to_declared_tools() {
        let profiles = ToolProfiles::with_workspace_root("/work");
        let agent = AgentSoftware::MinimaxCode;
        let map = |event: &str, args: &[(&str, &str)]| {
            let args: HashMap<String, serde_yaml::Value> =
                args.iter().map(|(k, v)| (k.to_string(), string_arg(v))).collect();
            profiles
                .map_tool_call_with_id(agent, event, &args, Some("call-1"))
                .unwrap_or_else(|| panic!("{event} must map for MiniMax Code"))
        };

        let read = map("readFile", &[("path", "src/lib.rs")]);
        assert_eq!(read.name, "read");
        assert_eq!(read.args.get("path"), Some(&string_arg("/work/src/lib.rs")));

        let write = map("writeFile", &[("path", "out.txt"), ("content", "hi")]);
        assert_eq!(write.name, "write");
        assert_eq!(write.args.get("path"), Some(&string_arg("/work/out.txt")));
        assert_eq!(write.args.get("content"), Some(&string_arg("hi")));

        let edit = map(
            "editFile",
            &[("path", "a.rs"), ("old_string", "x"), ("new_string", "y")],
        );
        assert_eq!(edit.name, "edit");
        assert_eq!(edit.args.get("file_path"), Some(&string_arg("/work/a.rs")));
        assert_eq!(edit.args.get("old_string"), Some(&string_arg("x")));
        assert_eq!(edit.args.get("new_string"), Some(&string_arg("y")));

        let bash = map("runCmd", &[("command", "ls")]);
        assert_eq!(bash.name, "bash");
        assert_eq!(bash.args.get("command"), Some(&string_arg("ls")));
        assert_eq!(bash.id, "call-1");

        let grep = map("grep", &[("pattern", "fn"), ("include", "*.rs")]);
        assert_eq!(grep.name, "grep");
        assert_eq!(grep.args.get("glob"), Some(&string_arg("*.rs")));

        let ask = map("ask_user", &[]);
        assert_eq!(ask.name, "ask_user", "the question tool passes through");

        let valid = profiles.valid_tools_for_agent_type(agent);
        for call in [&read, &write, &edit, &bash, &grep, &ask] {
            assert!(
                valid.contains(&call.name),
                "{} must be in MiniMax Code's valid tools",
                call.name
            );
        }
    }

    #[test]
    fn test_tool_profiles_codex_run_cmd_uses_shell_command_schema() {
        let profiles = ToolProfiles::new();

        let mut shell_args = HashMap::new();
        shell_args.insert("command".to_string(), string_arg("ls -la"));
        shell_args.insert("cwd".to_string(), string_arg("/workspace"));
        shell_args.insert("description".to_string(), string_arg("List files"));
        let shell = profiles
            .map_tool_call_with_id(
                AgentSoftware::Codex,
                "runCmd",
                &shell_args,
                Some("codex-terminal-test"),
            )
            .expect("runCmd should map for Codex");

        // Codex 0.131+ renamed `exec_command` -> `shell_command` and its `cmd`
        // argument to `command`. The static Codex profile now defaults to the
        // current native names; older codex builds get reconciled back to
        // `exec_command`/`cmd` when they declare the legacy tool in `tools[]`.
        assert_eq!(shell.id, "codex-terminal-test");
        assert_eq!(shell.name, "shell_command");
        assert_eq!(shell.args.get("command"), Some(&string_arg("ls -la")));
        assert_eq!(shell.args.get("workdir"), Some(&string_arg("/workspace")));
        assert!(
            !shell.args.contains_key("cmd"),
            "Codex shell_command uses `command`, not the legacy `cmd`"
        );
        assert!(
            !shell.args.contains_key("cwd"),
            "runCmd historically emits the `workdir` argument; the codex shell \
             handler accepts either spelling but reconciliation cannot rename it"
        );
        assert!(
            !shell.args.contains_key("description"),
            "scenario descriptions are not part of Codex shell_command arguments"
        );
    }

    #[test]
    fn codex_manager_tools_map_as_passthrough_and_are_valid() {
        let profiles = ToolProfiles::new();
        let spawn_args = HashMap::from([
            ("task_name".to_string(), string_arg("validation_tests")),
            ("message".to_string(), string_arg("Create validation tests")),
            ("fork_turns".to_string(), string_arg("all")),
        ]);
        let call = profiles
            .map_tool_call_with_id(
                AgentSoftware::Codex,
                "task",
                &spawn_args,
                Some("codex-task-tests"),
            )
            .expect("task should map to spawn_agent for Codex");

        assert_eq!(call.id, "codex-task-tests");
        assert_eq!(call.name, "spawn_agent");
        assert_eq!(call.args, spawn_args);

        let wait_args = HashMap::from([(
            "timeout_ms".to_string(),
            serde_yaml::Value::Number(serde_yaml::Number::from(30_000)),
        )]);

        let call = profiles
            .map_tool_call_with_id(
                AgentSoftware::Codex,
                "wait_agent",
                &wait_args,
                Some("codex-wait-tests"),
            )
            .expect("wait_agent should map for Codex");

        assert_eq!(call.id, "codex-wait-tests");
        assert_eq!(call.name, "wait_agent");
        assert_eq!(call.args, wait_args);
        assert!(
            profiles.valid_tools_for_agent_type(AgentSoftware::Codex).contains("wait_agent"),
            "Codex valid-tools profile must include wait_agent"
        );

        let interrupt_args = HashMap::from([("target".to_string(), string_arg("agent-123"))]);
        let call = profiles
            .map_tool_call_with_id(
                AgentSoftware::Codex,
                "interrupt_agent",
                &interrupt_args,
                Some("codex-interrupt-tests"),
            )
            .expect("interrupt_agent should map for Codex");

        assert_eq!(call.id, "codex-interrupt-tests");
        assert_eq!(call.name, "interrupt_agent");
        assert_eq!(call.args, interrupt_args);
        assert!(
            profiles
                .valid_tools_for_agent_type(AgentSoftware::Codex)
                .contains("interrupt_agent"),
            "Codex valid-tools profile must include interrupt_agent"
        );
    }

    #[test]
    fn codex_send_message_maps_for_declared_v2_collaboration_namespace() {
        use std::io::Write as _;

        struct FailureLog(std::path::PathBuf);

        impl Drop for FailureLog {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    let size = std::fs::metadata(&self.0).map(|entry| entry.len()).unwrap_or(0);
                    let mut stderr = std::io::stderr().lock();
                    let _ = writeln!(stderr, "test log: {} ({} bytes)", self.0.display(), size);
                }
            }
        }

        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("workspace root");
        let log_dir = workspace.join("target/test-logs/llm-api-proxy");
        std::fs::create_dir_all(&log_dir).expect("create send_message regression log directory");
        let log_path = log_dir.join(format!(
            "codex-send-message-v2-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let failure_log = FailureLog(log_path.clone());

        let profiles = ToolProfiles::new();
        let args = HashMap::from([
            ("target".to_string(), string_arg("/root")),
            (
                "message".to_string(),
                string_arg("Validation tests complete: 3 passed."),
            ),
        ]);
        let declared = DeclaredTools::from_request_payload(&serde_json::json!({
            "type": "response.create",
            "generate": false,
            "input": [{
                "type": "additional_tools",
                "tools": [{
                    "type": "namespace",
                    "name": "collaboration",
                    "tools": [{
                        "type": "function",
                        "name": "send_message",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "target": { "type": "string" },
                                "message": { "type": "string" }
                            },
                            "required": ["target", "message"],
                            "additionalProperties": false
                        }
                    }]
                }]
            }]
        }));
        let call = profiles.map_tool_call_for_declared(
            AgentSoftware::Codex,
            "send_message",
            &args,
            Some("codex-sub-notify-parent"),
            &declared,
        );
        std::fs::write(
            &log_path,
            format!("declared={declared:#?}\ncall={call:#?}\nexpected_args={args:#?}\n"),
        )
        .expect("write send_message regression log");

        assert!(
            declared.contains("send_message"),
            "the Codex V2 collaboration namespace must declare send_message as a callable tool; log={}",
            log_path.display()
        );
        let call = call.unwrap_or_else(|| {
            panic!(
                "Codex V2 send_message must not be dropped by the scenario mapper; log={}",
                log_path.display()
            )
        });
        assert_eq!(
            call.id,
            "codex-sub-notify-parent",
            "log={}",
            log_path.display()
        );
        assert_eq!(call.name, "send_message", "log={}", log_path.display());
        assert_eq!(call.args, args, "log={}", log_path.display());
        assert!(
            profiles
                .valid_tools_for_agent_type(AgentSoftware::Codex)
                .contains("send_message"),
            "Codex valid-tools profile must include send_message; log={}",
            log_path.display()
        );

        drop(failure_log);
    }

    #[test]
    fn codex_wait_agent_reconciles_current_and_legacy_declared_schemas() {
        let profiles = ToolProfiles::new();
        let args = HashMap::from([
            (
                "targets".to_string(),
                serde_yaml::Value::Sequence(vec![string_arg("/root/validation_tests")]),
            ),
            (
                "timeout_ms".to_string(),
                serde_yaml::Value::Number(serde_yaml::Number::from(30_000)),
            ),
        ]);
        let current = DeclaredTools::from_request_payload(&serde_json::json!({
            "type": "response.create",
            "generate": false,
            "input": [{
                "type": "additional_tools",
                "tools": [{
                    "type": "namespace",
                    "name": "collaboration",
                    "tools": [{
                        "type": "function",
                        "name": "wait_agent",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "timeout_ms": { "type": "number" }
                            },
                            "additionalProperties": false
                        }
                    }]
                }]
            }]
        }));
        let legacy = DeclaredTools::from_request_payload(&serde_json::json!({
            "tools": [{
                "type": "function",
                "name": "wait_agent",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "targets": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "timeout_ms": { "type": "number" }
                    },
                    "additionalProperties": false
                }
            }]
        }));

        let current_call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Codex,
                "wait_agent",
                &args,
                Some("codex-wait-current"),
                &current,
            )
            .expect("current Codex wait_agent should map");
        let legacy_call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Codex,
                "wait_agent",
                &args,
                Some("codex-wait-legacy"),
                &legacy,
            )
            .expect("legacy Codex wait_agent should map");

        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("workspace root");
        let log_dir = workspace.join("target/test-logs/llm-api-proxy");
        std::fs::create_dir_all(&log_dir).expect("create wait_agent regression log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after UNIX epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "codex-wait-agent-schema-{}-{unique}.log",
            std::process::id()
        ));
        std::fs::write(
            &log_path,
            format!("current={current_call:#?}\nlegacy={legacy_call:#?}\n"),
        )
        .expect("write wait_agent regression log");

        assert_eq!(
            current_call.name,
            "wait_agent",
            "current schema result logged at {}",
            log_path.display()
        );
        assert_eq!(
            current_call.args.get("timeout_ms"),
            args.get("timeout_ms"),
            "current mailbox-wide wait keeps its timeout; log={}",
            log_path.display()
        );
        assert!(
            !current_call.args.contains_key("targets"),
            "current mailbox-wide wait_agent rejects legacy targets; log={}",
            log_path.display()
        );
        assert_eq!(
            legacy_call.args,
            args,
            "legacy targeted wait_agent keeps both target and timeout; log={}",
            log_path.display()
        );
    }

    #[test]
    fn test_tool_profiles_codex_edit_file_uses_supported_shell_command() {
        let profiles = ToolProfiles::new();

        let mut edit_args = HashMap::new();
        edit_args.insert("file_path".to_string(), string_arg("hello.py"));
        edit_args.insert("old_string".to_string(), string_arg("Hello, World!"));
        edit_args.insert("new_string".to_string(), string_arg("Hello, Agent!"));

        let edit = profiles
            .map_tool_call_with_id(
                AgentSoftware::Codex,
                "editFile",
                &edit_args,
                Some("edit-hello-1"),
            )
            .expect("editFile should map for Codex");

        // Codex 0.131+ renamed `exec_command` -> `shell_command`; the mock
        // proxy now emits the current native name and lets reconciliation
        // rewrite it back to `exec_command`/`cmd` for pre-0.131 codex builds
        // that declare the legacy tool.
        assert_eq!(edit.id, "edit-hello-1");
        assert_eq!(edit.name, "shell_command");
        let cmd = edit
            .args
            .get("command")
            .and_then(serde_yaml::Value::as_str)
            .expect("Codex editFile should provide shell_command command");
        assert!(cmd.starts_with("python3 -c "));
        assert!(!cmd.contains("<<"), "Codex commands must not use heredocs");
        assert!(
            !cmd.contains("'\\''"),
            "Codex commands run under PowerShell, which rejects POSIX quote \
             escaping; the embedded data must be base64-encoded instead: {cmd}"
        );
        // The target path travels as the first base64 argument, so the code
        // holds no quote that Windows PowerShell 5.1 would strip on its way
        // to `python3` (`ToolProfiles::python_command`).
        let (code, args) = python_code_and_args(cmd);
        assert!(
            !code.contains(['"', '\'']),
            "the Python code must hold no quote, or PowerShell 5.1 strips it: {code}"
        );
        assert!(
            code.contains("path = Path(base64.b64decode(sys.argv[1]).decode())"),
            "{code}"
        );
        assert_eq!(args.first().map(String::as_str), Some("hello.py"), "{cmd}");
        assert!(cmd.contains("text.replace(old, new, 1)"));
        assert!(
            !edit.args.contains_key("file_path"),
            "Codex shell_command must not receive scenario-only edit arguments"
        );
        assert!(
            !edit.args.contains_key("old_string"),
            "Codex shell_command must not receive unsupported edit_file arguments"
        );
    }

    #[test]
    fn test_tool_profiles_agent_edits_do_not_fallback_to_unsupported_edit_file() {
        let profiles = ToolProfiles::new();

        let mut edit_args = HashMap::new();
        edit_args.insert("path".to_string(), string_arg("hello.py"));

        let codex = profiles
            .map_tool_call(AgentSoftware::Codex, "agentEdits", &edit_args)
            .expect("agentEdits should map for Codex");
        // Codex 0.131+ default (reconciled to `exec_command` when older codex
        // builds declare the legacy alias in their tools array).
        assert_eq!(codex.name, "shell_command");
        assert_ne!(codex.name, "edit_file");

        let opencode = profiles
            .map_tool_call(AgentSoftware::Opencode, "agentEdits", &edit_args)
            .expect("agentEdits should map for OpenCode");
        assert_eq!(opencode.name, "bash");
        assert_ne!(opencode.name, "edit_file");

        let claude = profiles
            .map_tool_call(AgentSoftware::Claude, "agentEdits", &edit_args)
            .expect("agentEdits should map for Claude");
        assert_eq!(claude.name, "Bash");
        assert_ne!(claude.name, "edit_file");
    }

    /// ZCode campaign M6: ZCode's scenario events map onto the tools ZCode
    /// 0.18.0 declares, in Claude Code's argument shapes, and an event whose
    /// Claude target ZCode lacks (`grep` → `Grep`) has no mapping at all
    /// rather than a call to a tool ZCode would reject.
    #[test]
    fn test_tool_profiles_zcode_maps_onto_its_declared_tools() {
        let profiles = ToolProfiles::new();
        let args = |pairs: &[(&str, &str)]| -> HashMap<String, serde_yaml::Value> {
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_string(), string_arg(value)))
                .collect()
        };
        let cases = [
            (
                "readFile",
                args(&[("path", "notes.txt")]),
                "Read",
                "file_path",
            ),
            (
                "writeFile",
                args(&[("path", "notes.txt"), ("content", "invented")]),
                "Write",
                "file_path",
            ),
            (
                "editFile",
                args(&[
                    ("path", "notes.txt"),
                    ("old_string", "a"),
                    ("new_string", "b"),
                ]),
                "Edit",
                "file_path",
            ),
            ("runCmd", args(&[("cmd", "true")]), "Bash", "command"),
            (
                "agentEdits",
                args(&[("path", "notes.txt")]),
                "Bash",
                "command",
            ),
        ];
        for (event, scenario_args, tool, key) in cases {
            let call = profiles
                .map_tool_call(AgentSoftware::Zcode, event, &scenario_args)
                .unwrap_or_else(|| panic!("{event} must map for ZCode"));
            assert_eq!(call.name, tool, "{event}");
            assert!(call.args.contains_key(key), "{event}: {:?}", call.args);
            assert!(
                profiles.is_valid_tool(AgentSoftware::Zcode, &call.name),
                "{event} maps to {}, which ZCode does not declare",
                call.name
            );
        }
        let question = args(&[("questions", "[]")]);
        let call = profiles
            .map_tool_call(AgentSoftware::Zcode, "AskUserQuestion", &question)
            .expect("AskUserQuestion passes through for ZCode");
        assert_eq!(call.name, "AskUserQuestion");

        for event in ["grep", "listDir", "task", "webSearch"] {
            assert!(
                profiles
                    .map_tool_call(AgentSoftware::Zcode, event, &args(&[("pattern", "x")]))
                    .is_none(),
                "ZCode declares no tool for {event}"
            );
        }
        for mapping in profiles.tool_mappings[&AgentSoftware::Zcode].values() {
            assert!(
                ZCODE_TOOLS.contains(&mapping.name.as_str()),
                "the ZCode profile maps onto undeclared {}",
                mapping.name
            );
        }
    }

    #[test]
    fn test_tool_profiles_claude_file_tools_use_native_claude_schema() {
        let profiles = ToolProfiles::new();

        let mut read_args = HashMap::new();
        read_args.insert("file_path".to_string(), string_arg("hello.py"));
        let read = profiles
            .map_tool_call_with_id(
                AgentSoftware::Claude,
                "readFile",
                &read_args,
                Some("read-hello-1"),
            )
            .expect("readFile should map for Claude");

        let mut edit_args = HashMap::new();
        edit_args.insert("file_path".to_string(), string_arg("hello.py"));
        edit_args.insert("old_string".to_string(), string_arg("Hello, World!"));
        edit_args.insert("new_string".to_string(), string_arg("Hello, Agent!"));
        let edit = profiles
            .map_tool_call_with_id(
                AgentSoftware::Claude,
                "editFile",
                &edit_args,
                Some("edit-hello-1"),
            )
            .expect("editFile should map for Claude");

        assert_eq!(read.name, "Read");
        assert_eq!(read.args.get("file_path"), Some(&string_arg("hello.py")));
        assert!(!read.args.contains_key("filePath"));

        assert_eq!(edit.name, "Edit");
        assert_eq!(edit.args.get("file_path"), Some(&string_arg("hello.py")));
        assert_eq!(
            edit.args.get("old_string"),
            Some(&string_arg("Hello, World!"))
        );
        assert_eq!(
            edit.args.get("new_string"),
            Some(&string_arg("Hello, Agent!"))
        );
        assert!(!edit.args.contains_key("oldString"));
    }

    #[test]
    fn test_tool_profiles_claude_file_tools_resolve_workspace_relative_paths() {
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let profiles = ToolProfiles::with_workspace_root(workspace.path());
        // `dunce`, not `Path::canonicalize`: the mapper must hand the agent the
        // plain `C:\…` spelling of its own workspace, never the `\\?\C:\…`
        // verbatim form (see `canonicalize_workspace_root`). Identical on unix.
        let expected_path = dunce::canonicalize(workspace.path())
            .expect("workspace tempdir should canonicalize")
            .join("hello.py")
            .to_string_lossy()
            .into_owned();

        let mut read_args = HashMap::new();
        read_args.insert("file_path".to_string(), string_arg("hello.py"));
        let read = profiles
            .map_tool_call_with_id(
                AgentSoftware::Claude,
                "readFile",
                &read_args,
                Some("read-hello-1"),
            )
            .expect("readFile should map for Claude");

        let mut write_args = HashMap::new();
        write_args.insert("file_path".to_string(), string_arg("hello.py"));
        write_args.insert("content".to_string(), string_arg("print('hello')"));
        let write = profiles
            .map_tool_call_with_id(
                AgentSoftware::Claude,
                "writeFile",
                &write_args,
                Some("write-hello-1"),
            )
            .expect("writeFile should map for Claude");

        assert_eq!(read.name, "Read");
        assert_eq!(
            read.args.get("file_path"),
            Some(&string_arg(&expected_path))
        );
        assert_eq!(write.name, "Write");
        assert_eq!(
            write.args.get("file_path"),
            Some(&string_arg(&expected_path))
        );
    }

    #[test]
    fn test_tool_profiles_opencode_file_tools_use_absolute_workspace_paths() {
        let temp_dir = tempfile::tempdir().expect("create temp workspace");
        let workspace_root = temp_dir.path().to_path_buf();
        let profiles = ToolProfiles::with_workspace_root(&workspace_root);

        let mut read_args = HashMap::new();
        read_args.insert("file_path".to_string(), string_arg("hello.py"));
        let read = profiles
            .map_tool_call_with_id(
                AgentSoftware::Opencode,
                "readFile",
                &read_args,
                Some("read-hello-1"),
            )
            .expect("readFile should map for OpenCode");

        let mut edit_args = HashMap::new();
        edit_args.insert("file_path".to_string(), string_arg("hello.py"));
        edit_args.insert("old_string".to_string(), string_arg("Hello, World!"));
        edit_args.insert("new_string".to_string(), string_arg("Hello, Agent!"));
        let edit = profiles
            .map_tool_call_with_id(
                AgentSoftware::Opencode,
                "editFile",
                &edit_args,
                Some("edit-hello-1"),
            )
            .expect("editFile should map for OpenCode");

        // `dunce`, not `std::fs`: the mapper must hand OpenCode the plain
        // `C:\…` spelling of the workspace, never the `\\?\C:\…` verbatim form
        // (see `canonicalize_workspace_root`). Identical on unix.
        let expected = dunce::canonicalize(&workspace_root)
            .unwrap_or(workspace_root)
            .join("hello.py")
            .to_string_lossy()
            .into_owned();
        assert_eq!(read.args.get("filePath"), Some(&string_arg(&expected)));
        assert_eq!(edit.args.get("filePath"), Some(&string_arg(&expected)));
        assert_eq!(
            edit.args.get("oldString"),
            Some(&string_arg("Hello, World!"))
        );
        assert_eq!(
            edit.args.get("newString"),
            Some(&string_arg("Hello, Agent!"))
        );
    }

    // The fixture root `/var/folders/...` is Unix-specific (macOS temp
    // layout) and the assertion expects forward-slash path joining.
    // On Windows, `Path::join` rewrites that into drive-anchored
    // `D:\var\folders\...` form, breaking the string-equality
    // assertion.  The test's intent — that the tool-profile mapper
    // preserves the caller's exact spelling for native file paths —
    // is platform-agnostic, but the chosen fixture only round-trips
    // cleanly on Unix.  Cfg-gate accordingly; a future
    // Windows-flavoured variant would use a fixture like
    // `C:\\AgentHarbor\\workspace`.
    #[cfg(unix)]
    #[test]
    fn test_tool_profiles_preserve_workspace_root_spelling_for_native_file_paths() {
        let profiles =
            ToolProfiles::with_workspace_root("/var/folders/agent-harbor-test/workspace");

        let mut write_args = HashMap::new();
        write_args.insert("file_path".to_string(), string_arg("src/lib.rs"));
        write_args.insert("content".to_string(), string_arg("pub fn example() {}"));

        let write = profiles
            .map_tool_call_with_id(
                AgentSoftware::Claude,
                "writeFile",
                &write_args,
                Some("write-lib-1"),
            )
            .expect("writeFile should map for Claude");

        assert_eq!(
            write.args.get("file_path"),
            Some(&string_arg(
                "/var/folders/agent-harbor-test/workspace/src/lib.rs"
            ))
        );
    }

    #[test]
    fn test_tool_profiles_opencode_canonicalizes_workspace_root_spelling() {
        let temp_dir = tempfile::tempdir().expect("create temp workspace");
        let private_root = PathBuf::from("/private/var");
        let var_root = PathBuf::from("/var");
        if !temp_dir.path().starts_with(&private_root) {
            return;
        }
        let var_spelled_root =
            var_root.join(temp_dir.path().strip_prefix(&private_root).expect("strip /private/var"));
        let profiles = ToolProfiles::with_workspace_root(var_spelled_root);

        let mut read_args = HashMap::new();
        read_args.insert("path".to_string(), string_arg("Cargo.toml"));
        let read = profiles
            .map_tool_call_with_id(
                AgentSoftware::Opencode,
                "readFile",
                &read_args,
                Some("read-cargo-1"),
            )
            .expect("readFile should map for OpenCode");

        let expected = temp_dir.path().join("Cargo.toml").to_string_lossy().into_owned();
        assert_eq!(read.args.get("filePath"), Some(&string_arg(&expected)));
    }

    /// Regression: scenario file-tool paths must never carry the Windows
    /// `\\?\` verbatim prefix.
    ///
    /// A verbatim root reaches the agent as a path that does not prefix-match
    /// the project directory the agent was launched in, so the agent decides
    /// the file lies OUTSIDE its workspace. Non-interactive `opencode run`
    /// auto-rejects that as an `external_directory` permission request and
    /// aborts the whole run — observed as `opencode_all_events.yaml` stopping
    /// after `write` with 5 of its 9 tool events. Gemini refuses the same
    /// spelling with "Path not in workspace".
    ///
    /// Asserted for EVERY agent whose profile resolves relative scenario paths
    /// against the workspace root, because the root is shared. The
    /// prefix-match assertion is the real contract and is meaningful on unix
    /// too, where it simply always held.
    #[test]
    fn test_tool_profiles_workspace_paths_are_never_windows_verbatim() {
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let profiles = ToolProfiles::with_workspace_root(workspace.path());
        // The spelling the agent itself uses for its project directory.
        let agent_root = dunce::canonicalize(workspace.path())
            .expect("canonicalize temp workspace")
            .to_string_lossy()
            .into_owned();
        assert!(
            !agent_root.starts_with(r"\\?\"),
            "dunce::canonicalize must not return a verbatim root: {agent_root}"
        );

        for (software, tool, path_key) in [
            (AgentSoftware::Opencode, "writeFile", "filePath"),
            (AgentSoftware::Opencode, "readFile", "filePath"),
            (AgentSoftware::Opencode, "editFile", "filePath"),
            (AgentSoftware::Claude, "writeFile", "file_path"),
            (AgentSoftware::Gemini, "writeFile", "file_path"),
            (AgentSoftware::Qwen, "writeFile", "file_path"),
        ] {
            let mut args = HashMap::new();
            args.insert("path".to_string(), string_arg("src/strings.rs"));
            args.insert("file_path".to_string(), string_arg("src/strings.rs"));
            args.insert("content".to_string(), string_arg("pub fn helper() {}"));
            args.insert("text".to_string(), string_arg("pub fn helper() {}"));
            args.insert("old_string".to_string(), string_arg("pub fn helper"));
            args.insert("new_string".to_string(), string_arg("pub fn helper2"));

            let call = profiles
                .map_tool_call_with_id(software, tool, &args, Some("verbatim-probe"))
                .unwrap_or_else(|| panic!("{tool} should map for {software:?}"));
            let resolved = call
                .args
                .get(path_key)
                .and_then(|value| value.as_str())
                .unwrap_or_else(|| panic!("{software:?}/{tool} must carry `{path_key}`"))
                .to_string();

            assert!(
                !resolved.starts_with(r"\\?\"),
                "{software:?}/{tool} handed the agent a Windows verbatim path: {resolved}"
            );
            assert!(
                resolved.starts_with(&agent_root),
                "{software:?}/{tool} path {resolved} does not prefix-match the project \
                 directory the agent computes for itself ({agent_root}); the agent will \
                 treat it as an external-directory access"
            );
        }
    }

    #[test]
    fn test_tool_profiles_opencode_run_cmd_supplies_required_bash_description() {
        let profiles = ToolProfiles::new();

        let mut shell_args = HashMap::new();
        shell_args.insert("command".to_string(), string_arg("ls -la"));
        let shell = profiles
            .map_tool_call_with_id(
                AgentSoftware::Opencode,
                "runCmd",
                &shell_args,
                Some("opencode-terminal-test"),
            )
            .expect("runCmd should map for OpenCode");

        assert_eq!(shell.id, "opencode-terminal-test");
        assert_eq!(shell.name, "bash");
        assert_eq!(shell.args.get("command"), Some(&string_arg("ls -la")));
        assert_eq!(
            shell.args.get("description"),
            Some(&string_arg("Run command"))
        );
        assert!(!shell.args.contains_key("cmd"));

        let mut described_args = HashMap::new();
        described_args.insert("cmd".to_string(), string_arg("pwd"));
        described_args.insert("description".to_string(), string_arg("Print workspace"));
        described_args.insert("cwd".to_string(), string_arg("/workspace"));
        let described = profiles
            .map_tool_call(AgentSoftware::Opencode, "runCmd", &described_args)
            .expect("runCmd aliases should map for OpenCode");

        assert_eq!(described.name, "bash");
        assert_eq!(described.args.get("command"), Some(&string_arg("pwd")));
        assert_eq!(
            described.args.get("description"),
            Some(&string_arg("Print workspace"))
        );
        assert_eq!(
            described.args.get("workdir"),
            Some(&string_arg("/workspace"))
        );
        assert!(!described.args.contains_key("cwd"));
        assert!(!described.args.contains_key("cmd"));
    }

    #[test]
    fn test_tool_profiles_qwen_mapping() {
        let profiles = ToolProfiles::new();

        assert!(profiles.is_valid_tool(AgentSoftware::Qwen, "write_file"));
        assert!(profiles.is_valid_tool(AgentSoftware::Qwen, "read_file"));
        assert!(profiles.is_valid_tool(AgentSoftware::Qwen, "run_shell_command"));
        assert!(profiles.is_valid_tool(AgentSoftware::Qwen, "edit"));
        assert!(profiles.is_valid_tool(AgentSoftware::Qwen, "glob"));
        assert!(profiles.is_valid_tool(AgentSoftware::Qwen, "grep_search"));
        assert!(!profiles.is_valid_tool(AgentSoftware::Qwen, "run_command"));

        let mut write_args = HashMap::new();
        write_args.insert("path".to_string(), string_arg("/workspace/test.txt"));
        write_args.insert("text".to_string(), string_arg("hello"));
        let write = profiles
            .map_tool_call(AgentSoftware::Qwen, "writeFile", &write_args)
            .expect("writeFile should map for Qwen");
        assert_eq!(write.name, "write_file");
        assert_eq!(
            write.args.get("file_path"),
            Some(&string_arg("/workspace/test.txt"))
        );
        assert_eq!(write.args.get("content"), Some(&string_arg("hello")));

        let mut read_args = HashMap::new();
        read_args.insert("file_path".to_string(), string_arg("/workspace/test.txt"));
        let read = profiles
            .map_tool_call(AgentSoftware::Qwen, "readFile", &read_args)
            .expect("readFile should map for Qwen");
        assert_eq!(read.name, "read_file");
        assert_eq!(
            read.args.get("absolute_path"),
            Some(&string_arg("/workspace/test.txt"))
        );

        let mut shell_args = HashMap::new();
        shell_args.insert("cmd".to_string(), string_arg("printf hi > test.txt"));
        shell_args.insert("cwd".to_string(), string_arg("/workspace"));
        let shell = profiles
            .map_tool_call(AgentSoftware::Qwen, "runCmd", &shell_args)
            .expect("runCmd should map for Qwen");
        assert_eq!(shell.name, "run_shell_command");
        assert_eq!(
            shell.args.get("command"),
            Some(&string_arg("printf hi > test.txt"))
        );
        assert_eq!(shell.args.get("directory"), Some(&string_arg("/workspace")));

        let mut edit_args = HashMap::new();
        edit_args.insert("path".to_string(), string_arg("/workspace/test.txt"));
        edit_args.insert("old_string".to_string(), string_arg("hello"));
        edit_args.insert("new_string".to_string(), string_arg("hello qwen"));
        let edit = profiles
            .map_tool_call(AgentSoftware::Qwen, "editFile", &edit_args)
            .expect("editFile should map for Qwen");
        assert_eq!(edit.name, "edit");
        assert_eq!(
            edit.args.get("file_path"),
            Some(&string_arg("/workspace/test.txt"))
        );

        let mut list_args = HashMap::new();
        list_args.insert("pattern".to_string(), string_arg("src/**/*.rs"));
        list_args.insert("path".to_string(), string_arg("/workspace"));
        let list = profiles
            .map_tool_call(AgentSoftware::Qwen, "listDir", &list_args)
            .expect("listDir should map for Qwen");
        assert_eq!(list.name, "glob");
        assert_eq!(list.args.get("pattern"), Some(&string_arg("src/**/*.rs")));

        let mut grep_args = HashMap::new();
        grep_args.insert("pattern".to_string(), string_arg("hello"));
        grep_args.insert("path".to_string(), string_arg("/workspace"));
        grep_args.insert("include".to_string(), string_arg("*.rs"));
        let grep = profiles
            .map_tool_call(AgentSoftware::Qwen, "grep", &grep_args)
            .expect("grep should map for Qwen");
        assert_eq!(grep.name, "grep_search");
        assert_eq!(grep.args.get("include"), Some(&string_arg("*.rs")));
    }

    #[test]
    fn test_tool_profiles_gemini_mapping_uses_native_generate_content_tools() {
        let profiles = ToolProfiles::new();

        assert!(profiles.is_valid_tool(AgentSoftware::Gemini, "write_file"));
        assert!(profiles.is_valid_tool(AgentSoftware::Gemini, "read_file"));
        assert!(profiles.is_valid_tool(AgentSoftware::Gemini, "replace"));
        assert!(profiles.is_valid_tool(AgentSoftware::Gemini, "run_shell_command"));
        assert!(!profiles.is_valid_tool(AgentSoftware::Gemini, "run_command"));
        assert!(!profiles.is_valid_tool(AgentSoftware::Gemini, "edit_file"));

        let mut write_args = HashMap::new();
        write_args.insert("path".to_string(), string_arg("test.txt"));
        write_args.insert("text".to_string(), string_arg("hello"));
        let write = profiles
            .map_tool_call_with_id(
                AgentSoftware::Gemini,
                "writeFile",
                &write_args,
                Some("gemini-write-test"),
            )
            .expect("writeFile should map for Gemini");
        assert_eq!(write.id, "gemini-write-test");
        assert_eq!(write.name, "write_file");
        assert_eq!(write.args.get("file_path"), Some(&string_arg("test.txt")));
        assert_eq!(write.args.get("content"), Some(&string_arg("hello")));
        assert!(!write.args.contains_key("path"));

        let mut shell_args = HashMap::new();
        shell_args.insert("cmd".to_string(), string_arg("printf hi > test.txt"));
        shell_args.insert("cwd".to_string(), string_arg("/workspace"));
        let shell = profiles
            .map_tool_call(AgentSoftware::Gemini, "runCmd", &shell_args)
            .expect("runCmd should map for Gemini");
        assert_eq!(shell.name, "run_shell_command");
        assert_eq!(
            shell.args.get("command"),
            Some(&string_arg("printf hi > test.txt"))
        );
        assert_eq!(shell.args.get("dir_path"), Some(&string_arg("/workspace")));
        assert!(
            !shell.args.contains_key("is_background") && !shell.args.contains_key("delay_ms"),
            "a runCmd that names no background parameter gets none"
        );

        // BG1: Gemini CLI's own background parameters pass through as given.
        let mut background_args = HashMap::new();
        background_args.insert("command".to_string(), string_arg("sleep 60"));
        background_args.insert("is_background".to_string(), serde_yaml::Value::Bool(true));
        background_args.insert(
            "delay_ms".to_string(),
            serde_yaml::Value::Number(500.into()),
        );
        let background = profiles
            .map_tool_call(AgentSoftware::Gemini, "runCmd", &background_args)
            .expect("runCmd with is_background should map for Gemini");
        assert_eq!(background.name, "run_shell_command");
        assert_eq!(
            background.args.get("is_background"),
            Some(&serde_yaml::Value::Bool(true))
        );
        assert_eq!(
            background.args.get("delay_ms"),
            Some(&serde_yaml::Value::Number(500.into()))
        );

        let mut edit_args = HashMap::new();
        edit_args.insert("file_path".to_string(), string_arg("test.txt"));
        edit_args.insert("old_string".to_string(), string_arg("hello"));
        edit_args.insert("new_string".to_string(), string_arg("hello gemini"));
        let edit = profiles
            .map_tool_call(AgentSoftware::Gemini, "editFile", &edit_args)
            .expect("editFile should map for Gemini");
        assert_eq!(edit.name, "replace");
        assert_eq!(edit.args.get("file_path"), Some(&string_arg("test.txt")));
        assert_eq!(
            edit.args.get("instruction"),
            Some(&string_arg("Replace text in test.txt."))
        );
        assert_eq!(edit.args.get("old_string"), Some(&string_arg("hello")));
        assert_eq!(
            edit.args.get("new_string"),
            Some(&string_arg("hello gemini"))
        );
    }

    /// A scenario's `agentEdits` step reaches Gemini as its OWN write tool, at a
    /// path Gemini's workspace check accepts.
    ///
    /// Two defects, both of which left the file the loop was about to read
    /// unwritten while the run looked like it had "answered":
    ///
    ///   * with no `agentEdits` case at all the mapping fell through to the
    ///     generic fallback, which emits a call literally named `edit_file` —
    ///     Gemini answers `Tool "edit_file" not found. Did you mean one of:
    ///     "write_file", "read_file", "replace"?`;
    ///   * Gemini's file tools take an ABSOLUTE `file_path` and check it against
    ///     the workspace root the CLI computed for itself, which on Windows is
    ///     the plain `C:\…` spelling. A path built on a `canonicalize`d root is
    ///     the VERBATIM `\\?\C:\…` form, and the prefix comparison rejects the
    ///     very directory the session is running in with `Path not in
    ///     workspace`.
    #[test]
    fn gemini_agent_edits_map_to_its_own_write_tool_at_an_absolute_workspace_path() {
        let workspace = tempfile::tempdir().expect("workspace");
        let profiles = ToolProfiles::with_workspace_root(workspace.path().to_path_buf());

        let mut args = HashMap::new();
        args.insert("path".to_string(), string_arg(".ah/report.json"));
        args.insert("content".to_string(), string_arg("{}"));
        let call = profiles
            .map_tool_call(AgentSoftware::Gemini, "agentEdits", &args)
            .expect("agentEdits must map for Gemini rather than fall through to `edit_file`");

        assert_eq!(call.name, "write_file");
        assert!(
            profiles.is_valid_tool(AgentSoftware::Gemini, &call.name),
            "`{}` is not a tool Gemini declares",
            call.name
        );
        let file_path = match call.args.get("file_path") {
            Some(serde_yaml::Value::String(path)) => path.clone(),
            other => panic!("write_file needs a string file_path, got {other:?}"),
        };
        assert!(
            Path::new(&file_path).is_absolute(),
            "Gemini's write_file requires an absolute path, got {file_path}"
        );
        assert!(
            !file_path.starts_with(r"\\?\"),
            "the Windows verbatim prefix makes Gemini's workspace check reject the path: \
             {file_path}"
        );
        assert!(
            file_path.ends_with("report.json"),
            "the scenario's path must survive resolution: {file_path}"
        );
        assert_eq!(call.args.get("content"), Some(&string_arg("{}")));
    }

    #[test]
    fn test_tool_profiles_goose_mapping() {
        let profiles = ToolProfiles::new();

        // Goose 1.23.x advertises developer-extension tools with the
        // `<extension>__<tool>` prefix, so the mock must recognize them as
        // valid and emit the prefixed names in scripted tool calls — otherwise
        // Goose rejects the LLM response with `-32002: Tool 'shell' not found`
        // and never spawns the underlying child process, breaking
        // DirectChildCommand shim snapshots.
        assert!(profiles.is_valid_tool(AgentSoftware::Goose, "developer__shell"));
        assert!(profiles.is_valid_tool(AgentSoftware::Goose, "developer__text_editor"));
        // Goose 1.28+ dedicated developer file tools.
        assert!(profiles.is_valid_tool(AgentSoftware::Goose, "developer__write"));
        assert!(profiles.is_valid_tool(AgentSoftware::Goose, "developer__edit"));
        assert!(profiles.is_valid_tool(AgentSoftware::Goose, "developer__tree"));
        assert!(profiles.is_valid_tool(AgentSoftware::Goose, "developer__analyze"));
        // Legacy bare names from older Goose releases are also still accepted
        // so harnesses targeting older binaries do not log validation warnings.
        assert!(profiles.is_valid_tool(AgentSoftware::Goose, "shell"));
        assert!(profiles.is_valid_tool(AgentSoftware::Goose, "write"));
        assert!(profiles.is_valid_tool(AgentSoftware::Goose, "edit"));
        assert!(profiles.is_valid_tool(AgentSoftware::Goose, "tree"));
        assert!(!profiles.is_valid_tool(AgentSoftware::Goose, "write_file"));

        let mut write_args = HashMap::new();
        write_args.insert("file_path".to_string(), string_arg("/workspace/test.txt"));
        write_args.insert("content".to_string(), string_arg("hello goose"));
        let write = profiles
            .map_tool_call(AgentSoftware::Goose, "writeFile", &write_args)
            .expect("writeFile should map for Goose");
        // Goose 1.28+ dedicated `write` tool takes `path` + `content`.
        assert_eq!(write.name, "developer__write");
        assert_eq!(
            write.args.get("path"),
            Some(&string_arg("/workspace/test.txt"))
        );
        assert_eq!(write.args.get("content"), Some(&string_arg("hello goose")));

        let mut read_args = HashMap::new();
        read_args.insert("path".to_string(), string_arg("/workspace/test.txt"));
        let read = profiles
            .map_tool_call(AgentSoftware::Goose, "readFile", &read_args)
            .expect("readFile should map for Goose");
        assert_eq!(read.name, "developer__shell");
        assert_eq!(
            read.args.get("command"),
            Some(&string_arg("cat /workspace/test.txt"))
        );

        let mut list_args = HashMap::new();
        list_args.insert("path".to_string(), string_arg("src"));
        let list = profiles
            .map_tool_call(AgentSoftware::Goose, "listDir", &list_args)
            .expect("listDir should map for Goose");
        assert_eq!(list.name, "developer__tree");
        assert_eq!(list.args.get("path"), Some(&string_arg("src")));

        let mut edit_args = HashMap::new();
        edit_args.insert("path".to_string(), string_arg("/workspace/test.txt"));
        edit_args.insert("old_string".to_string(), string_arg("hello"));
        edit_args.insert("new_string".to_string(), string_arg("hello goose"));
        let edit = profiles
            .map_tool_call(AgentSoftware::Goose, "editFile", &edit_args)
            .expect("editFile should map for Goose");
        // Goose 1.28+ dedicated `edit` tool uses `before` / `after` argument
        // names; the scenario's `old_string` / `new_string` map onto them.
        assert_eq!(edit.name, "developer__edit");
        assert_eq!(edit.args.get("before"), Some(&string_arg("hello")));
        assert_eq!(edit.args.get("after"), Some(&string_arg("hello goose")));

        let mut shell_args = HashMap::new();
        shell_args.insert("cmd".to_string(), string_arg("printf hi > test.txt"));
        let shell = profiles
            .map_tool_call(AgentSoftware::Goose, "runCmd", &shell_args)
            .expect("runCmd should map for Goose");
        assert_eq!(shell.name, "developer__shell");
        assert_eq!(
            shell.args.get("command"),
            Some(&string_arg("printf hi > test.txt"))
        );
    }

    #[test]
    fn test_tool_profiles_amp_mapping() {
        let profiles = ToolProfiles::new();

        // amp's REAL executor tools (reconstructed first-hand from the amp
        // binary's `executor_tools_register` frame): create_file / edit_file /
        // Read / Bash. amp has NO write_file / read_file / run_command tools.
        assert!(profiles.is_valid_tool(AgentSoftware::Amp, "create_file"));
        assert!(profiles.is_valid_tool(AgentSoftware::Amp, "edit_file"));
        assert!(profiles.is_valid_tool(AgentSoftware::Amp, "Read"));
        assert!(profiles.is_valid_tool(AgentSoftware::Amp, "Bash"));
        assert!(!profiles.is_valid_tool(AgentSoftware::Amp, "write_file"));
        assert!(!profiles.is_valid_tool(AgentSoftware::Amp, "run_command"));

        let mut write_args = HashMap::new();
        write_args.insert("path".to_string(), string_arg("test.txt"));
        write_args.insert("text".to_string(), string_arg("hello amp"));
        let write = profiles
            .map_tool_call_with_id(
                AgentSoftware::Amp,
                "writeFile",
                &write_args,
                Some("amp-write-test"),
            )
            .expect("writeFile should map for Amp");
        assert_eq!(write.id, "amp-write-test");
        assert_eq!(write.name, "create_file");
        assert_eq!(write.args.get("path"), Some(&string_arg("test.txt")));
        assert_eq!(write.args.get("content"), Some(&string_arg("hello amp")));
        assert!(!write.args.contains_key("text"));

        let mut read_args = HashMap::new();
        read_args.insert("file_path".to_string(), string_arg("test.txt"));
        let read = profiles
            .map_tool_call(AgentSoftware::Amp, "readFile", &read_args)
            .expect("readFile should map for Amp");
        assert_eq!(read.name, "Read");
        assert_eq!(read.args.get("path"), Some(&string_arg("test.txt")));
        assert!(!read.args.contains_key("file_path"));

        let mut edit_args = HashMap::new();
        edit_args.insert("path".to_string(), string_arg("test.txt"));
        edit_args.insert("old_string".to_string(), string_arg("hello"));
        edit_args.insert("new_string".to_string(), string_arg("hello amp"));
        let edit = profiles
            .map_tool_call(AgentSoftware::Amp, "editFile", &edit_args)
            .expect("editFile should map for Amp");
        assert_eq!(edit.name, "edit_file");
        assert_eq!(edit.args.get("path"), Some(&string_arg("test.txt")));
        // amp's edit_file uses old_str / new_str (NOT old_string / new_string).
        assert_eq!(edit.args.get("old_str"), Some(&string_arg("hello")));
        assert_eq!(edit.args.get("new_str"), Some(&string_arg("hello amp")));
        assert!(!edit.args.contains_key("old_string"));
        assert!(!edit.args.contains_key("new_string"));

        let mut shell_args = HashMap::new();
        shell_args.insert("cmd".to_string(), string_arg("printf hi > test.txt"));
        let shell = profiles
            .map_tool_call(AgentSoftware::Amp, "runCmd", &shell_args)
            .expect("runCmd should map for Amp");
        assert_eq!(shell.name, "Bash");
        // amp's Bash tool takes `cmd` (NOT `command`).
        assert_eq!(
            shell.args.get("cmd"),
            Some(&string_arg("printf hi > test.txt"))
        );
    }

    #[test]
    fn test_tool_profiles_qwen_relative_path_uses_workspace_root() {
        // Use a real tempdir so the workspace root is platform-absolute on
        // both Windows (e.g. `D:\Users\...`) and unix (`/tmp/...`). Compute
        // the expected joined path the same way the impl does
        // (`tool_profiles::join_workspace_relative_path` -> `to_string_lossy`).
        // Mirrors the pattern used by
        // `test_tool_profiles_claude_file_tools_resolve_workspace_relative_paths`.
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let profiles = ToolProfiles::with_workspace_root(workspace.path());
        let expected_path = dunce::canonicalize(workspace.path())
            .expect("canonicalize temp workspace")
            .join("src")
            .join("test.txt")
            .to_string_lossy()
            .into_owned();

        let mut write_args = HashMap::new();
        write_args.insert("path".to_string(), string_arg("src/test.txt"));
        write_args.insert("text".to_string(), string_arg("hello qwen"));
        let write = profiles
            .map_tool_call(AgentSoftware::Qwen, "writeFile", &write_args)
            .expect("writeFile should map for Qwen");
        assert_eq!(write.name, "write_file");
        assert_eq!(
            write.args.get("file_path"),
            Some(&string_arg(&expected_path))
        );

        let mut edit_args = HashMap::new();
        edit_args.insert("file_path".to_string(), string_arg("./src/test.txt"));
        edit_args.insert("old_string".to_string(), string_arg("hello"));
        edit_args.insert("new_string".to_string(), string_arg("hello qwen"));
        let edit = profiles
            .map_tool_call(AgentSoftware::Qwen, "editFile", &edit_args)
            .expect("editFile should map for Qwen");
        assert_eq!(edit.name, "edit");
        assert_eq!(
            edit.args.get("file_path"),
            Some(&string_arg(&expected_path))
        );
        assert_eq!(edit.args.get("old_string"), Some(&string_arg("hello")));
        assert_eq!(edit.args.get("new_string"), Some(&string_arg("hello qwen")));
    }

    #[test]
    fn test_tool_profiles_qwen_relative_escape_is_not_absolutized() {
        let profiles = ToolProfiles::with_workspace_root("/tmp/ah-qwen-workspace");

        let mut write_args = HashMap::new();
        write_args.insert("path".to_string(), string_arg("../outside.txt"));
        write_args.insert("text".to_string(), string_arg("hello qwen"));
        let write = profiles
            .map_tool_call(AgentSoftware::Qwen, "writeFile", &write_args)
            .expect("writeFile should map for Qwen");

        assert_eq!(write.name, "write_file");
        assert_eq!(
            write.args.get("file_path"),
            Some(&string_arg("../outside.txt"))
        );
    }

    /// The scenario's generic file step reaches Copilot as a tool Copilot has.
    ///
    /// Without a `agentEdits` case, `generate_response_parts` falls back to a
    /// call literally named `edit_file`, which Copilot answers with `Tool
    /// 'edit_file' does not exist.` — the session writes nothing and the loop
    /// fails much later, reading a file that was never created. The two shapes
    /// asserted here are the two the CLI actually accepts: `Add File` for a path
    /// that is new and `Update File` for one that is not, because `Add File`
    /// over an existing document is rejected.
    #[test]
    fn copilot_agent_edits_map_to_apply_patch_and_respect_whether_the_file_exists() {
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let profiles = ToolProfiles::with_workspace_root(workspace.path());
        std::fs::write(workspace.path().join("existing.md"), "old body\n")
            .expect("seed the existing document");

        let edits = |path: &str| {
            let mut args = HashMap::new();
            args.insert("path".to_string(), string_arg(path));
            args.insert("content".to_string(), string_arg("new body\n"));
            profiles
                .map_tool_call(AgentSoftware::Copilot, "agentEdits", &args)
                .expect("agentEdits should map for Copilot")
        };

        let created = edits("fresh.md");
        assert_eq!(created.name, "apply_patch");
        let patch = created.args.get("input").and_then(serde_yaml::Value::as_str).unwrap_or("");
        assert!(
            patch.contains("*** Add File:") && patch.contains("+new body"),
            "a new file is created, not patched: {patch}"
        );

        let updated = edits("existing.md");
        assert_eq!(updated.name, "apply_patch");
        let patch = updated.args.get("input").and_then(serde_yaml::Value::as_str).unwrap_or("");
        assert!(
            patch.contains("*** Update File:") && patch.contains("-old body"),
            "an existing file is updated against the body on disk: {patch}"
        );
    }

    /// Copilot's OTHER file vocabulary is served from what the request declared.
    ///
    /// The same CLI build offers `apply_patch` on some runs and `create`+`edit`
    /// on others. Name reconciliation alone renames `apply_patch` to `edit` and
    /// keeps `apply_patch`'s freeform `input` argument, which Copilot rejects
    /// with `Invalid input: "path": Required` while still exiting successfully —
    /// so the arguments have to change with the name.
    #[test]
    fn copilot_agent_edits_use_the_file_vocabulary_the_request_declared() {
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let profiles = ToolProfiles::with_workspace_root(workspace.path());
        std::fs::write(workspace.path().join("existing.md"), "old body\n")
            .expect("seed the existing document");
        // A run that offers no `apply_patch`, as observed from a spawned session.
        let declared = DeclaredTools::from_names(["create", "edit", "view", "powershell", "grep"]);

        let edits = |path: &str| {
            let mut args = HashMap::new();
            args.insert("path".to_string(), string_arg(path));
            args.insert("content".to_string(), string_arg("new body\n"));
            profiles
                .map_tool_call_for_declared(
                    AgentSoftware::Copilot,
                    "agentEdits",
                    &args,
                    None,
                    &declared,
                )
                .expect("agentEdits should map for Copilot")
        };

        // A file that does not exist yet needs its parent directory made in the
        // same step, which `create` cannot do — it refuses a missing parent.
        let created = edits("nested/fresh.md");
        assert_eq!(created.name, "powershell");
        let command = created.args.get("command").and_then(serde_yaml::Value::as_str).unwrap_or("");
        assert!(
            command.contains("New-Item -ItemType Directory") && command.contains("WriteAllBytes"),
            "the write must create its parent directory too: {command}"
        );

        // An existing file is rewritten through `edit`, whose `old_str` is the
        // body on disk.
        let updated = edits("existing.md");
        assert_eq!(updated.name, "edit");
        assert_eq!(updated.args.get("old_str"), Some(&string_arg("old body\n")));
        assert_eq!(updated.args.get("new_str"), Some(&string_arg("new body\n")));
        assert!(
            !updated.args.contains_key("input"),
            "`edit` has no freeform `input` argument; sending one is rejected"
        );
    }

    #[test]
    fn test_tool_profiles_copilot_mapping_uses_advertised_tools() {
        let profiles = ToolProfiles::new();

        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "bash"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "apply_patch"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "create"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "edit"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "view"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "grep"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "web_fetch"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "report_intent"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "fetch_copilot_cli_documentation"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "skill"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "sql"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "read_agent"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "list_agents"));
        assert!(!profiles.is_valid_tool(AgentSoftware::Copilot, "write_file"));

        let mut write_args = HashMap::new();
        write_args.insert("path".to_string(), string_arg("test.txt"));
        write_args.insert("text".to_string(), string_arg("hello copilot"));
        let write = profiles
            .map_tool_call(AgentSoftware::Copilot, "writeFile", &write_args)
            .expect("writeFile should map for Copilot");
        assert_eq!(write.name, "apply_patch");
        assert_eq!(
            write.args.get("input"),
            Some(&string_arg(
                "*** Begin Patch\n*** Add File: test.txt\n+hello copilot\n*** End Patch\n"
            ))
        );
        assert!(
            !write.args.contains_key("command"),
            "Copilot writeFile must not use the multiline bash command shape that can time out"
        );
        assert!(!write.args.contains_key("path"));
        assert!(!write.args.contains_key("file_text"));
        assert!(!write.args.contains_key("text"));
        assert!(!write.args.contains_key("content"));

        let mut quoted_write_args = HashMap::new();
        quoted_write_args.insert("file_path".to_string(), string_arg("src/it's.txt"));
        quoted_write_args.insert(
            "content".to_string(),
            string_arg("don't substitute $(pwd)\nsecond line"),
        );
        let quoted_write = profiles
            .map_tool_call(AgentSoftware::Copilot, "writeFile", &quoted_write_args)
            .expect("writeFile aliases should map for Copilot");
        assert_eq!(quoted_write.name, "apply_patch");
        assert_eq!(
            quoted_write.args.get("input"),
            Some(&string_arg(
                "*** Begin Patch\n*** Add File: src/it's.txt\n+don't substitute $(pwd)\n+second line\n*** End Patch\n"
            ))
        );
        assert!(!quoted_write.args.contains_key("command"));

        let mut read_args = HashMap::new();
        read_args.insert("file_path".to_string(), string_arg("test.txt"));
        let read = profiles
            .map_tool_call(AgentSoftware::Copilot, "readFile", &read_args)
            .expect("readFile should map for Copilot");
        assert_eq!(read.name, "view");
        assert_eq!(read.args.get("path"), Some(&string_arg("test.txt")));
        assert!(!read.args.contains_key("command"));

        let mut shell_args = HashMap::new();
        shell_args.insert("cmd".to_string(), string_arg("printf hi > test.txt"));
        let shell = profiles
            .map_tool_call(AgentSoftware::Copilot, "runCmd", &shell_args)
            .expect("runCmd should map for Copilot");
        assert_eq!(shell.name, "bash");
        assert_eq!(
            shell.args.get("command"),
            Some(&string_arg("printf hi > test.txt"))
        );
        assert_eq!(
            shell.args.get("description"),
            Some(&string_arg("Run command"))
        );
        assert_eq!(shell.args.get("mode"), Some(&string_arg("sync")));

        let mut edit_args = HashMap::new();
        edit_args.insert("path".to_string(), string_arg("/workspace/test.txt"));
        edit_args.insert("old_string".to_string(), string_arg("hello"));
        edit_args.insert("new_string".to_string(), string_arg("hello copilot"));
        let edit = profiles
            .map_tool_call(AgentSoftware::Copilot, "editFile", &edit_args)
            .expect("editFile should map for Copilot");
        assert_eq!(edit.name, "apply_patch");
        assert_eq!(
            edit.args.get("input"),
            Some(&string_arg(
                "*** Begin Patch\n*** Update File: /workspace/test.txt\n@@\n-hello\n+hello copilot\n*** End Patch\n"
            ))
        );
        assert!(!edit.args.contains_key("old_str"));
        assert!(!edit.args.contains_key("new_str"));
        assert!(!edit.args.contains_key("old_string"));
    }

    #[test]
    fn test_tool_profiles_copilot_relative_path_uses_workspace_root() {
        // Same rationale as `test_tool_profiles_qwen_relative_path_uses_workspace_root`:
        // hardcoded `/tmp/...` workspace roots don't behave as absolute paths
        // on Windows.
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let profiles = ToolProfiles::with_workspace_root(workspace.path());
        let expected_read_path = dunce::canonicalize(workspace.path())
            .expect("canonicalize temp workspace")
            .join("test.txt")
            .to_string_lossy()
            .into_owned();

        let mut write_args = HashMap::new();
        write_args.insert("path".to_string(), string_arg("src/test.txt"));
        write_args.insert("text".to_string(), string_arg("hello copilot"));
        let write = profiles
            .map_tool_call(AgentSoftware::Copilot, "writeFile", &write_args)
            .expect("writeFile should map for Copilot");
        assert_eq!(write.name, "apply_patch");
        // The patch payload is the original (un-rewritten) relative path
        // because Copilot's apply_patch consumes the raw user input.
        assert_eq!(
            write.args.get("input"),
            Some(&string_arg(
                "*** Begin Patch\n*** Add File: src/test.txt\n+hello copilot\n*** End Patch\n"
            ))
        );

        let mut read_args = HashMap::new();
        read_args.insert("file_path".to_string(), string_arg("./test.txt"));
        let read = profiles
            .map_tool_call(AgentSoftware::Copilot, "readFile", &read_args)
            .expect("readFile should map for Copilot");
        assert_eq!(read.name, "view");
        assert_eq!(
            read.args.get("path"),
            Some(&string_arg(&expected_read_path))
        );

        let mut edit_args = HashMap::new();
        edit_args.insert("path".to_string(), string_arg("notes/test.txt"));
        edit_args.insert("old_string".to_string(), string_arg("hello"));
        edit_args.insert("new_string".to_string(), string_arg("hello copilot"));
        let edit = profiles
            .map_tool_call(AgentSoftware::Copilot, "editFile", &edit_args)
            .expect("editFile should map for Copilot");
        assert_eq!(edit.name, "apply_patch");
        assert_eq!(
            edit.args.get("input"),
            Some(&string_arg(
                "*** Begin Patch\n*** Update File: notes/test.txt\n@@\n-hello\n+hello copilot\n*** End Patch\n"
            ))
        );
    }

    #[test]
    fn test_tool_profiles_copilot_absolute_path_stays_absolute() {
        let profiles = ToolProfiles::with_workspace_root("/tmp/ah-copilot-workspace");

        let mut write_args = HashMap::new();
        write_args.insert("path".to_string(), string_arg("/already/absolute/test.txt"));
        write_args.insert("text".to_string(), string_arg("hello copilot"));
        let write = profiles
            .map_tool_call(AgentSoftware::Copilot, "writeFile", &write_args)
            .expect("writeFile should map for Copilot");

        assert_eq!(write.name, "apply_patch");
        assert_eq!(
            write.args.get("input"),
            Some(&string_arg(
                "*** Begin Patch\n*** Add File: /already/absolute/test.txt\n+hello copilot\n*** End Patch\n"
            ))
        );
    }

    #[test]
    fn test_tool_profiles_copilot_relative_escape_is_not_absolutized() {
        let profiles = ToolProfiles::with_workspace_root("/tmp/ah-copilot-workspace");

        let mut write_args = HashMap::new();
        write_args.insert("path".to_string(), string_arg("../outside.txt"));
        write_args.insert("text".to_string(), string_arg("hello copilot"));
        let write = profiles
            .map_tool_call(AgentSoftware::Copilot, "writeFile", &write_args)
            .expect("writeFile should map for Copilot");

        assert_eq!(write.name, "apply_patch");
        assert_eq!(
            write.args.get("input"),
            Some(&string_arg(
                "*** Begin Patch\n*** Add File: ../outside.txt\n+hello copilot\n*** End Patch\n"
            ))
        );
    }

    // -------------------------------------------------------------------
    // Alias-group reconciliation: resolving the static profile's native tool
    // name against the tools the connected agent actually declared.
    // -------------------------------------------------------------------

    #[test]
    fn reconcile_keeps_default_when_no_tools_declared() {
        // No live request observed → the static profile default wins verbatim.
        let declared = DeclaredTools::default();
        assert!(declared.is_empty());
        assert_eq!(ToolProfiles::reconcile_tool_name("Bash", &declared), "Bash");
        assert_eq!(
            ToolProfiles::reconcile_tool_name("exec_command", &declared),
            "exec_command"
        );
    }

    #[test]
    fn reconcile_keeps_default_when_canonical_name_is_declared() {
        // The agent declared exactly the profile's name → keep it.
        let declared = DeclaredTools::from_names(["Bash", "Read", "Write"]);
        assert_eq!(ToolProfiles::reconcile_tool_name("Bash", &declared), "Bash");
    }

    #[test]
    fn reconcile_claude_bash_to_powershell_on_windows_request() {
        // claude-code-acp on Windows declares `PowerShell` and no `Bash`.
        // The Claude profile defaults `runCmd` → `Bash`; reconciliation must
        // rewrite it to the declared `PowerShell` alias.
        let declared = DeclaredTools::from_names(["PowerShell", "Read", "Write", "Edit", "Grep"]);
        assert_eq!(
            ToolProfiles::reconcile_tool_name("Bash", &declared),
            "PowerShell"
        );
    }

    #[test]
    fn reconcile_codex_exec_command_to_shell_command_on_newer_codex() {
        // codex-acp 0.14.0 / codex 0.131 declares `shell_command` instead of
        // `exec_command`. The Codex profile defaults to `exec_command`;
        // reconciliation must rewrite it to the declared `shell_command`.
        let declared = DeclaredTools::from_names(["shell_command", "send_input", "apply_patch"]);
        assert_eq!(
            ToolProfiles::reconcile_tool_name("exec_command", &declared),
            "shell_command"
        );
        // The companion stdin tool drifts in lockstep.
        assert_eq!(
            ToolProfiles::reconcile_tool_name("write_stdin", &declared),
            "send_input"
        );
    }

    #[test]
    fn reconcile_codex_exec_command_kept_on_older_codex() {
        // codex 0.130 still declares `exec_command` → keep the default.
        let declared = DeclaredTools::from_names(["exec_command", "write_stdin", "apply_patch"]);
        assert_eq!(
            ToolProfiles::reconcile_tool_name("exec_command", &declared),
            "exec_command"
        );
    }

    #[test]
    fn reconcile_keeps_default_when_no_alias_is_declared() {
        // The agent declared tools, but none from the shell capability group.
        // We cannot invent a tool — keep the profile default (and warn).
        let declared = DeclaredTools::from_names(["Read", "Write", "Edit"]);
        assert_eq!(ToolProfiles::reconcile_tool_name("Bash", &declared), "Bash");
        assert_eq!(
            ToolProfiles::reconcile_tool_name("exec_command", &declared),
            "exec_command"
        );
    }

    #[test]
    fn reconcile_keeps_default_for_tool_with_no_alias_group() {
        // A profile tool that has no known siblings is emitted unchanged even
        // when it is not declared (nothing better to fall back to).
        let declared = DeclaredTools::from_names(["something_else"]);
        assert_eq!(
            ToolProfiles::reconcile_tool_name("update_plan", &declared),
            "update_plan"
        );
    }

    #[test]
    fn reconcile_resolves_edit_family_aliases() {
        // Edit-capability drift: profile default `Edit`, agent declares `edit`.
        let declared = DeclaredTools::from_names(["read", "write", "edit"]);
        assert_eq!(ToolProfiles::reconcile_tool_name("Edit", &declared), "edit");
        // ...and write/read families too.
        assert_eq!(
            ToolProfiles::reconcile_tool_name("Write", &declared),
            "write"
        );
        assert_eq!(ToolProfiles::reconcile_tool_name("Read", &declared), "read");
    }

    #[test]
    fn declared_tools_parses_anthropic_style_tool_array() {
        // Anthropic / OpenAI-Responses requests: top-level `name`.
        let payload = serde_json::json!({
            "tools": [
                { "name": "PowerShell", "description": "run a command" },
                { "name": "Read" },
                { "name": "Edit" }
            ]
        });
        let declared = DeclaredTools::from_request_payload(&payload);
        assert!(declared.contains("PowerShell"));
        assert!(declared.contains("Read"));
        assert!(!declared.contains("Bash"));
    }

    #[test]
    fn declared_tools_parses_openai_chat_completions_tool_array() {
        // OpenAI chat-completions requests: nested `function.name`.
        let payload = serde_json::json!({
            "tools": [
                { "type": "function", "function": { "name": "shell_command" } },
                { "type": "function", "function": { "name": "apply_patch" } }
            ]
        });
        let declared = DeclaredTools::from_request_payload(&payload);
        assert!(declared.contains("shell_command"));
        assert!(declared.contains("apply_patch"));
        assert!(!declared.contains("exec_command"));
    }

    #[test]
    fn declared_tools_is_empty_when_request_has_no_tools() {
        let payload = serde_json::json!({ "messages": [] });
        let declared = DeclaredTools::from_request_payload(&payload);
        assert!(declared.is_empty());
    }

    #[test]
    fn map_tool_call_for_declared_rewrites_codex_run_cmd_to_shell_command() {
        // End-to-end: a Codex `runCmd` step against a codex 0.131 agent that
        // declared `shell_command` must emit a `shell_command` tool call. The
        // static Codex profile builds `exec_command`'s `cmd` argument; codex-acp
        // 0.14.0's `shell_command` schema requires the argument to be named
        // `command`, so reconciliation must rename the key alongside the tool.
        let profiles = ToolProfiles::new();
        let declared = DeclaredTools::from_names(["shell_command", "apply_patch"]);

        let mut args = HashMap::new();
        args.insert("command".to_string(), string_arg("ls -la"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Codex,
                "runCmd",
                &args,
                Some("codex-shell-1"),
                &declared,
            )
            .expect("runCmd should map for Codex");

        assert_eq!(call.name, "shell_command");
        assert_eq!(call.args.get("command"), Some(&string_arg("ls -la")));
        assert!(
            !call.args.contains_key("cmd"),
            "shell_command schema rejects exec_command's `cmd` key"
        );
    }

    #[test]
    fn map_tool_call_for_declared_keeps_codex_exec_command_on_older_codex() {
        // Same step against codex 0.130 (declares `exec_command`) is unchanged.
        let profiles = ToolProfiles::new();
        let declared = DeclaredTools::from_names(["exec_command", "apply_patch"]);

        let mut args = HashMap::new();
        args.insert("command".to_string(), string_arg("ls -la"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Codex,
                "runCmd",
                &args,
                Some("codex-shell-2"),
                &declared,
            )
            .expect("runCmd should map for Codex");

        assert_eq!(call.name, "exec_command");
    }

    /// The tool catalog codex 0.153.4 declares, trimmed to the entries that
    /// matter here but structurally verbatim.
    ///
    /// Reproduced from a captured `/v1/responses` request
    /// (`mock-llm-requests.jsonl`, top-level `tools`): three `type: "namespace"`
    /// wrappers, no flat shell tool of any spelling, and the real shell/patch
    /// tools declared only as TypeScript blocks inside the `exec` custom tool's
    /// description.
    fn codex_0_153_tool_catalog() -> serde_json::Value {
        serde_json::json!({
            "tools": [
                {
                    "type": "namespace",
                    "name": "functions",
                    "tools": [
                        {
                            "type": "custom",
                            "name": "exec",
                            "description": concat!(
                                "Run JavaScript code to orchestrate/compose tool calls\n",
                                "- All nested tools are available on the global `tools` object, ",
                                "for example `await tools.exec_command(...)`.\n",
                                "\n### `apply_patch`\n",
                                "The `apply_patch` tool can be used to edit files. This is a ",
                                "FREEFORM tool, so do not wrap the patch in JSON.\n",
                                "\nexec tool declaration:\n```ts\n",
                                "declare const tools: { apply_patch(input: string): ",
                                "Promise<unknown>; };\n```\n",
                                "\n### `exec_command`\n",
                                "Runs a command in a PTY, returning output or a session ID.\n",
                                "\nexec tool declaration:\n```ts\n",
                                "declare const tools: { exec_command(args: {\n",
                                "  // Shell command to execute.\n",
                                "  cmd: string;\n",
                                "  // True runs the shell with -l/-i semantics.\n",
                                "  login?: boolean;\n",
                                "  // Working directory for the command.\n",
                                "  workdir?: string;\n",
                                "  // Maximum time to wait before returning a session ID.\n",
                                "  yield_time_ms?: number;\n",
                                "}): Promise<{\n",
                                "  // Command output text, possibly truncated.\n",
                                "  output: string;\n",
                                "}>; };\n```\n",
                                "\n### `get_goal`\n",
                                "Read the active goal.\n",
                                "\nexec tool declaration:\n```ts\n",
                                "declare const tools: { get_goal(args: {}): Promise<unknown>; };\n",
                                "```\n",
                            ),
                            "format": {
                                "type": "grammar",
                                "syntax": "lark",
                                "definition": "start: SOURCE\nSOURCE: /[\\s\\S]+/\n"
                            }
                        },
                        { "type": "function", "name": "wait" },
                        { "type": "function", "name": "request_user_input" }
                    ]
                },
                {
                    "type": "namespace",
                    "name": "clock",
                    "tools": [{ "type": "function", "name": "sleep" }]
                },
                {
                    "type": "namespace",
                    "name": "collaboration",
                    "tools": [
                        { "type": "function", "name": "spawn_agent" },
                        { "type": "function", "name": "wait_agent" }
                    ]
                }
            ]
        })
    }

    #[test]
    fn test_declared_tools_parses_codex_nested_javascript_tool_declarations() {
        // codex 0.144+ declares its shell and patch tools ONLY as TypeScript
        // blocks inside the `exec` custom tool's description. Reading just the
        // structured entries sees `exec` and concludes the shell capability is
        // gone, which is what made reconciliation fall back to a stale name.
        let declared = DeclaredTools::from_request_payload(&codex_0_153_tool_catalog());

        // Namespace wrappers are flattened, and their own names are not tools.
        assert!(declared.contains("exec"));
        assert!(declared.contains("spawn_agent"));
        assert!(declared.contains("sleep"));
        assert!(
            !declared.contains("functions") && !declared.contains("collaboration"),
            "namespace wrappers are not callable tools"
        );

        // The shell tool is genuinely NOT a flat declaration on this build...
        assert!(
            !declared.contains("exec_command") && !declared.contains("shell_command"),
            "codex 0.153 declares no flat shell tool under any spelling"
        );

        // ...it is declared inside `exec`, with its own argument schema.
        let nested = declared
            .nested_tool("exec_command")
            .expect("exec_command is advertised inside the `exec` custom tool");
        assert_eq!(nested.host, "exec");
        assert!(
            !nested.freeform,
            "exec_command takes an object, not a raw string"
        );
        let mut arguments: Vec<&str> = nested.argument_names.iter().map(String::as_str).collect();
        arguments.sort_unstable();
        assert_eq!(arguments, ["cmd", "login", "workdir", "yield_time_ms"]);

        // A freeform nested tool is distinguished from an object one, because
        // the two need different JavaScript.
        let patch = declared
            .nested_tool("apply_patch")
            .expect("apply_patch is advertised inside the `exec` custom tool");
        assert!(patch.freeform, "apply_patch(input: string) is freeform");
        assert!(patch.argument_names.is_empty());

        // An argument-less declaration parses without inventing arguments.
        let goal = declared.nested_tool("get_goal").expect("get_goal is advertised");
        assert!(!goal.freeform);
        assert!(goal.argument_names.is_empty());

        // Return-type properties must not leak in as arguments.
        assert!(
            !nested.argument_names.contains("output"),
            "`output` belongs to exec_command's Promise result, not its arguments"
        );
    }

    #[test]
    fn map_tool_call_for_declared_routes_codex_write_through_nested_exec() {
        // End-to-end regression for the codex 0.153.4 drift: a `writeFile` step
        // must reach the shell through the `exec` custom tool's JavaScript,
        // because a direct `shell_command` call is answered with
        // `error=unsupported call: shell_command` — after which codex still
        // reports the turn successful while having written nothing.
        let profiles = ToolProfiles::new();
        let declared = DeclaredTools::from_request_payload(&codex_0_153_tool_catalog());

        let mut args = HashMap::new();
        args.insert("path".to_string(), string_arg("test.txt"));
        args.insert("text".to_string(), string_arg("Test content"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Codex,
                "writeFile",
                &args,
                Some("codex-write-test-file"),
                &declared,
            )
            .expect("writeFile should map for Codex");

        assert_eq!(
            call.name, "exec",
            "the call must target the declared JavaScript host tool"
        );
        assert_eq!(
            call.args.len(),
            1,
            "a freeform custom tool carries exactly one text payload, so the \
             Responses serializer's choice of it is unambiguous"
        );
        let input = match call.args.get("input") {
            Some(serde_yaml::Value::String(text)) => text.clone(),
            other => panic!("expected a freeform JavaScript input, got {other:?}"),
        };

        assert!(
            input.contains("await tools.exec_command("),
            "nested tools are invoked off the global `tools` object: {input}"
        );
        assert!(
            !input.contains("shell_command"),
            "`shell_command` is not routable on this build: {input}"
        );
        // The nested declaration names the command argument `cmd`, not the
        // `command` the static profile builds for `shell_command`.
        assert!(
            input.contains("\"cmd\":") && !input.contains("\"command\":"),
            "the JavaScript object must match exec_command's declared schema: {input}"
        );
        assert!(
            input.contains("\"login\":false"),
            "declared optional arguments are preserved: {input}"
        );
        // The output has to come back to the transcript.
        assert!(input.contains("text(result)"), "{input}");
    }

    #[test]
    fn map_tool_call_for_declared_keeps_flat_codex_shell_when_still_declared() {
        // The other half of the rolling window (see the "Rolling-window policy"
        // section of Multi-Version-Agent-Compatibility.milestones.org): codex
        // 0.137-0.143 declare `exec_command` flat AND ship an `apply_patch`
        // custom tool. Nothing may be redirected into a JavaScript host on
        // those builds — the shape is chosen by observation, not by version.
        let profiles = ToolProfiles::new();
        let declared = DeclaredTools::from_request_payload(&serde_json::json!({
            "tools": [
                { "type": "function", "name": "exec_command" },
                { "type": "custom", "name": "apply_patch", "description": "Edit files." },
                { "type": "function", "name": "write_stdin" }
            ]
        }));

        let mut args = HashMap::new();
        args.insert("path".to_string(), string_arg("test.txt"));
        args.insert("text".to_string(), string_arg("Test content"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Codex,
                "writeFile",
                &args,
                Some("codex-write-flat"),
                &declared,
            )
            .expect("writeFile should map for Codex");

        assert_eq!(call.name, "exec_command");
        assert!(
            call.args.contains_key("cmd") && !call.args.contains_key("command"),
            "exec_command's schema names the command argument `cmd`"
        );
        assert!(
            !call.args.contains_key("input"),
            "a flat declaration must not be wrapped in JavaScript: {:?}",
            call.args
        );
    }

    #[test]
    fn nested_redirect_follows_the_nested_name_and_schema_codex_0_144_1_declares() {
        // The nested name is NOT stable across the rolling window, which is the
        // sharpest argument against switching on a version number. Taken from
        // the recorded archives:
        //
        //   codex 0.144.0  ->  exec_command(args: { cmd: string, … })
        //   codex 0.144.1  ->  shell_command(args: { command: string, … })
        //   codex 0.153.4  ->  exec_command(args: { cmd: string, … })
        //
        // So the emitted JavaScript has to name whichever spelling THIS build
        // advertised, with that spelling's own argument key.
        let declared = DeclaredTools::from_request_payload(&serde_json::json!({
            "tools": [{
                "type": "custom",
                "name": "exec",
                "description": concat!(
                    "Run JavaScript code to orchestrate/compose tool calls\n",
                    "\n### `shell_command`\n",
                    "Runs a shell script.\n",
                    "\nexec tool declaration:\n```ts\n",
                    "declare const tools: { shell_command(args: {\n",
                    "  // Shell script to run in the user's default shell.\n",
                    "  command: string;\n",
                    "  // True runs with login shell semantics.\n",
                    "  login?: boolean;\n",
                    "  // Maximum command runtime. Defaults to 10000 ms.\n",
                    "  timeout_ms?: number;\n",
                    "}): Promise<unknown>; };\n```\n",
                ),
            }]
        }));

        let nested = declared
            .nested_tool("shell_command")
            .expect("0.144.1 advertises shell_command inside exec");
        assert_eq!(nested.host, "exec");
        let mut arguments: Vec<&str> = nested.argument_names.iter().map(String::as_str).collect();
        arguments.sort_unstable();
        assert_eq!(arguments, ["command", "login", "timeout_ms"]);
        assert!(
            declared.nested_tool("exec_command").is_none(),
            "this build advertises no exec_command under any host"
        );

        let profiles = ToolProfiles::new();
        let mut args = HashMap::new();
        args.insert("command".to_string(), string_arg("ls -la"));
        // `workdir` is in 0.153.4's exec_command schema but NOT in 0.144.1's
        // shell_command schema, so it has to be dropped rather than sent.
        args.insert("workdir".to_string(), string_arg("/tmp"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Codex,
                "runCmd",
                &args,
                Some("codex-run-0-144-1"),
                &declared,
            )
            .expect("runCmd should map for Codex");

        assert_eq!(call.name, "exec");
        let input = match call.args.get("input") {
            Some(serde_yaml::Value::String(text)) => text.clone(),
            other => panic!("expected a freeform JavaScript input, got {other:?}"),
        };
        assert!(
            input.contains("await tools.shell_command("),
            "must call the spelling this build advertises: {input}"
        );
        assert!(
            !input.contains("exec_command"),
            "0.153.4's spelling must not leak onto a 0.144.1 build: {input}"
        );
        assert!(
            input.contains("\"command\":\"ls -la\"") && !input.contains("\"cmd\":"),
            "shell_command declares `command`, not `cmd`: {input}"
        );
        assert!(
            !input.contains("workdir"),
            "an argument the nested schema does not declare must be dropped: {input}"
        );
    }

    #[test]
    fn nested_redirect_emits_a_raw_string_for_a_freeform_nested_tool() {
        // `apply_patch(input: string)` is declared FREEFORM — "do not wrap the
        // patch in JSON" — so its JavaScript argument is the patch text itself,
        // not an object literal.
        let declared = DeclaredTools::from_request_payload(&codex_0_153_tool_catalog());

        let mut call = crate::scenario::ToolCall {
            id: "codex-patch".to_string(),
            name: "apply_patch".to_string(),
            args: HashMap::from([(
                "patch".to_string(),
                string_arg("*** Begin Patch\n*** End Patch\n"),
            )]),
        };
        ToolProfiles::reconcile_tool_call(&mut call, &declared);

        assert_eq!(call.name, "exec");
        let input = match call.args.get("input") {
            Some(serde_yaml::Value::String(text)) => text.clone(),
            other => panic!("expected a freeform JavaScript input, got {other:?}"),
        };
        assert!(
            input.contains(r#"await tools.apply_patch("*** Begin Patch\n*** End Patch\n")"#),
            "the patch text is passed as a JavaScript string literal: {input}"
        );
    }

    #[test]
    fn nested_redirect_is_a_no_op_without_an_observed_request() {
        // An empty declared set means "no live request observed" — the static
        // profile must be emitted verbatim, exactly as before.
        let declared = DeclaredTools::default();
        let mut call = crate::scenario::ToolCall {
            id: "codex-static".to_string(),
            name: "shell_command".to_string(),
            args: HashMap::from([("command".to_string(), string_arg("ls"))]),
        };
        ToolProfiles::reconcile_tool_call(&mut call, &declared);

        assert_eq!(call.name, "shell_command");
        assert_eq!(call.args.get("command"), Some(&string_arg("ls")));
    }

    #[test]
    fn nested_redirect_leaves_declared_flat_tools_alone() {
        // `spawn_agent` IS declared flat on codex 0.153, so it must be called
        // directly even though a JavaScript host tool is present.
        let declared = DeclaredTools::from_request_payload(&codex_0_153_tool_catalog());
        let mut call = crate::scenario::ToolCall {
            id: "codex-spawn".to_string(),
            name: "spawn_agent".to_string(),
            args: HashMap::from([("message".to_string(), string_arg("go"))]),
        };
        ToolProfiles::reconcile_tool_call(&mut call, &declared);

        assert_eq!(call.name, "spawn_agent");
        assert_eq!(call.args.get("message"), Some(&string_arg("go")));
    }

    #[test]
    fn map_tool_call_for_declared_rewrites_claude_run_cmd_to_powershell() {
        // End-to-end: a Claude `runCmd` step against a Windows claude-code-acp
        // that declared `PowerShell` must emit a `PowerShell` tool call.
        let profiles = ToolProfiles::new();
        let declared = DeclaredTools::from_names(["PowerShell", "Read", "Write", "Edit", "Grep"]);

        let mut args = HashMap::new();
        args.insert("command".to_string(), string_arg("echo hi"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Claude,
                "runCmd",
                &args,
                Some("claude-shell-1"),
                &declared,
            )
            .expect("runCmd should map for Claude");

        assert_eq!(call.name, "PowerShell");
        assert_eq!(call.args.get("command"), Some(&string_arg("echo hi")));
    }

    #[test]
    fn map_tool_call_for_declared_keeps_claude_bash_on_posix() {
        // Same step against a POSIX claude-code-acp (declares `Bash`).
        let profiles = ToolProfiles::new();
        let declared = DeclaredTools::from_names(["Bash", "Read", "Write", "Edit"]);

        let mut args = HashMap::new();
        args.insert("command".to_string(), string_arg("echo hi"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Claude,
                "runCmd",
                &args,
                Some("claude-shell-2"),
                &declared,
            )
            .expect("runCmd should map for Claude");

        assert_eq!(call.name, "Bash");
    }

    #[test]
    fn map_grok_write_file_uses_current_declared_write_tool() {
        let profiles = ToolProfiles::new();
        let declared = DeclaredTools::from_names([
            "read_file",
            "write",
            "search_replace",
            "run_terminal_command",
        ]);

        let mut args = HashMap::new();
        args.insert("path".to_string(), string_arg("greeting.txt"));
        args.insert("text".to_string(), string_arg("Hello from launcher test"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Grok,
                "writeFile",
                &args,
                Some("grok-write-1"),
                &declared,
            )
            .expect("writeFile should map for Grok");

        assert_eq!(call.id, "grok-write-1");
        assert_eq!(call.name, "write");
        // Grok 0.2.82 renamed the write tool's path arg from `filePath` to
        // `file_path`; make sure the mapping tracks the current schema (the
        // old key produces `missing field \`file_path\`` at parse time).
        assert_eq!(
            call.args.get("file_path"),
            Some(&string_arg("greeting.txt"))
        );
        assert!(
            !call.args.contains_key("filePath"),
            "Grok write tool no longer accepts camelCase `filePath` (>=0.2.82)"
        );
        assert_eq!(
            call.args.get("content"),
            Some(&string_arg("Hello from launcher test"))
        );
    }

    #[test]
    fn map_grok_write_file_reconciles_legacy_declared_file_path_argument() {
        let profiles = ToolProfiles::new();
        let declared = DeclaredTools::from_request_payload(&serde_json::json!({
            "tools": [{
                "type": "function",
                "name": "write",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "filePath": { "type": "string" },
                        "content": { "type": "string" }
                    },
                    "required": ["filePath", "content"]
                }
            }]
        }));

        let mut args = HashMap::new();
        args.insert("path".to_string(), string_arg("greeting.txt"));
        args.insert("text".to_string(), string_arg("Hello from launcher test"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Grok,
                "writeFile",
                &args,
                Some("grok-write-legacy"),
                &declared,
            )
            .expect("writeFile should map for legacy Grok");

        assert_eq!(call.name, "write");
        assert_eq!(
            call.args.get("filePath"),
            Some(&string_arg("greeting.txt")),
            "Grok 0.2.73-acp declares camelCase filePath"
        );
        assert!(
            !call.args.contains_key("file_path"),
            "legacy declared schema should receive only the argument key it accepts"
        );
    }

    #[test]
    fn map_grok_write_file_keeps_current_declared_file_path_argument() {
        let profiles = ToolProfiles::new();
        let declared = DeclaredTools::from_request_payload(&serde_json::json!({
            "tools": [{
                "type": "function",
                "name": "write",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "file_path": { "type": "string" },
                        "content": { "type": "string" }
                    },
                    "required": ["file_path", "content"]
                }
            }]
        }));

        let mut args = HashMap::new();
        args.insert("path".to_string(), string_arg("greeting.txt"));
        args.insert("text".to_string(), string_arg("Hello from launcher test"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Grok,
                "writeFile",
                &args,
                Some("grok-write-current"),
                &declared,
            )
            .expect("writeFile should map for current Grok");

        assert_eq!(call.name, "write");
        assert_eq!(
            call.args.get("file_path"),
            Some(&string_arg("greeting.txt")),
            "Grok 0.2.82+ declares snake_case file_path"
        );
        assert!(
            !call.args.contains_key("filePath"),
            "current declared schema should not be downgraded to legacy camelCase"
        );
    }

    #[test]
    fn map_grok_run_cmd_uses_current_terminal_tool() {
        let profiles = ToolProfiles::new();
        let declared = DeclaredTools::from_names(["run_terminal_command"]);

        let mut args = HashMap::new();
        args.insert("cmd".to_string(), string_arg("printf hello"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Grok,
                "runCmd",
                &args,
                Some("grok-shell-1"),
                &declared,
            )
            .expect("runCmd should map for Grok");

        assert_eq!(call.id, "grok-shell-1");
        assert_eq!(call.name, "run_terminal_command");
        assert_eq!(call.args.get("command"), Some(&string_arg("printf hello")));
    }

    #[test]
    fn map_grok_agent_edits_writes_relative_to_live_agent_workspace() {
        let profiles = ToolProfiles::with_workspace_root("/tmp/stale-source-workspace");
        let declared = DeclaredTools::from_names(["write", "run_terminal_command"]);

        let mut args = HashMap::new();
        args.insert("path".to_string(), string_arg(".fs_test_marker"));
        args.insert("content".to_string(), string_arg("written_by_grok"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Grok,
                "agentEdits",
                &args,
                Some("grok-agent-edit-1"),
                &declared,
            )
            .expect("agentEdits should map to Grok's native write tool");

        assert_eq!(call.id, "grok-agent-edit-1");
        assert_eq!(call.name, "write");
        assert_eq!(
            call.args.get("file_path"),
            Some(&string_arg(".fs_test_marker")),
            "the native write must resolve against the real agent process cwd, not the proxy's stale source root"
        );
        assert_eq!(
            call.args.get("content"),
            Some(&string_arg("written_by_grok"))
        );
    }

    #[test]
    fn map_antigravity_agent_edits_uses_native_write_schema() {
        // A real directory, not the literal `/tmp/stale-source-workspace` this
        // used to pass. `Path::is_absolute()` is FALSE for `/tmp/x` on Windows
        // (no drive prefix), so `normalize_workspace_root` grafted the cwd's
        // drive on and produced `D:\tmp\stale-source-workspace` — a value the
        // hardcoded forward-slash expectation could never match. The test was
        // Windows-broken from birth (9eda56135) and only ever "passed" for an
        // observer on Linux or one whose runner swallowed nextest's exit code.
        // `tempfile::tempdir()` + `dunce::canonicalize` is the pattern the
        // Claude/OpenCode neighbours in this module already use.
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let profiles = ToolProfiles::with_workspace_root(workspace.path());
        let expected_target = dunce::canonicalize(workspace.path())
            .expect("workspace tempdir should canonicalize")
            .join(".fs_test_marker")
            .to_string_lossy()
            .into_owned();
        let declared = DeclaredTools::from_request_payload(&serde_json::json!({
            "tools": [{
                "type": "function",
                "function": {
                    "name": "write_to_file",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "TargetFile": { "type": "string" },
                            "Overwrite": { "type": "boolean" },
                            "CodeContent": { "type": "string" },
                            "Description": { "type": "string" },
                            "toolAction": { "type": "string" },
                            "toolSummary": { "type": "string" }
                        },
                        "required": [
                            "TargetFile",
                            "Overwrite",
                            "CodeContent",
                            "Description",
                            "toolAction",
                            "toolSummary"
                        ]
                    }
                }
            }]
        }));
        let mut args = HashMap::new();
        args.insert("path".to_string(), string_arg(".fs_test_marker"));
        args.insert("content".to_string(), string_arg("written_by_antigravity"));

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::AntiGravity,
                "agentEdits",
                &args,
                Some("antigravity-agent-edit-1"),
                &declared,
            )
            .expect("agentEdits should map to AntiGravity's native write tool");

        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("workspace root");
        let log_dir = workspace.join("target/test-logs/llm-api-proxy");
        std::fs::create_dir_all(&log_dir)
            .expect("create AntiGravity agentEdits regression log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after UNIX epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "antigravity-agent-edits-schema-{}-{unique}.log",
            std::process::id()
        ));
        std::fs::write(&log_path, format!("call={call:#?}\n"))
            .expect("write AntiGravity agentEdits regression log");
        let log_context = format!("log={}", log_path.display());

        assert_eq!(call.id, "antigravity-agent-edit-1", "{log_context}");
        assert_eq!(call.name, "write_to_file", "{log_context}");
        assert_eq!(
            call.args.get("TargetFile"),
            Some(&string_arg(&expected_target)),
            "{log_context}"
        );
        assert_eq!(
            call.args.get("Overwrite"),
            Some(&serde_yaml::Value::Bool(true)),
            "{log_context}"
        );
        assert_eq!(
            call.args.get("CodeContent"),
            Some(&string_arg("written_by_antigravity")),
            "{log_context}"
        );
        assert_eq!(call.args.len(), 6, "{log_context}");
    }

    #[test]
    fn map_antigravity_run_cmd_uses_native_command_schema() {
        // See the note on `map_antigravity_agent_edits_uses_native_write_schema`:
        // a `/tmp/...` literal is not an absolute path on Windows, so the old
        // expectation was unreachable there. AntiGravity's command validator
        // requires an absolute `Cwd`, which is exactly what this asserts, so
        // the root must be genuinely absolute on the host running the test.
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let profiles = ToolProfiles::with_workspace_root(workspace.path());
        let expected_cwd = dunce::canonicalize(workspace.path())
            .expect("workspace tempdir should canonicalize")
            .to_string_lossy()
            .into_owned();
        let declared = DeclaredTools::from_request_payload(&serde_json::json!({
            "tools": [{
                "type": "function",
                "function": {
                    "name": "run_command",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "CommandLine": { "type": "string" },
                            "Cwd": { "type": "string" },
                            "WaitMsBeforeAsync": { "type": "integer" },
                            "toolAction": { "type": "string" },
                            "toolSummary": { "type": "string" }
                        },
                        "required": [
                            "CommandLine",
                            "Cwd",
                            "WaitMsBeforeAsync",
                            "toolAction",
                            "toolSummary"
                        ]
                    }
                }
            }]
        }));
        let args = HashMap::from([
            ("cmd".to_string(), string_arg("printf NETWORK_BLOCKED")),
            ("cwd".to_string(), string_arg(".")),
        ]);

        let call = profiles
            .map_tool_call_for_declared(
                AgentSoftware::AntiGravity,
                "runCmd",
                &args,
                Some("antigravity-command-1"),
                &declared,
            )
            .expect("runCmd should map to AntiGravity's native command tool");

        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("workspace root");
        let log_dir = workspace.join("target/test-logs/llm-api-proxy");
        std::fs::create_dir_all(&log_dir)
            .expect("create AntiGravity command regression log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after UNIX epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "antigravity-command-schema-{}-{unique}.log",
            std::process::id()
        ));
        std::fs::write(&log_path, format!("call={call:#?}\n"))
            .expect("write AntiGravity command regression log");
        let log_context = format!("log={}", log_path.display());

        assert_eq!(call.id, "antigravity-command-1", "{log_context}");
        assert_eq!(call.name, "run_command", "{log_context}");
        assert_eq!(
            call.args.get("CommandLine"),
            Some(&string_arg("printf NETWORK_BLOCKED")),
            "{log_context}"
        );
        assert_eq!(
            call.args.get("Cwd"),
            Some(&string_arg(&expected_cwd)),
            "{log_context}"
        );
        assert!(
            std::path::Path::new(&expected_cwd).is_absolute(),
            "AntiGravity's command validator requires an absolute Cwd; \
             the test root must be absolute on THIS host. {log_context}"
        );
        assert_eq!(
            call.args.get("WaitMsBeforeAsync"),
            Some(&serde_yaml::Value::Number(serde_yaml::Number::from(
                10_000_u64
            ))),
            "{log_context}"
        );
        assert_eq!(call.args.len(), 5, "{log_context}");
    }

    #[test]
    fn map_tool_call_for_declared_without_live_request_uses_static_profile() {
        // No declared tools (no live request) → identical to the static path.
        let profiles = ToolProfiles::new();
        let declared = DeclaredTools::default();

        let mut args = HashMap::new();
        args.insert("command".to_string(), string_arg("echo hi"));

        let reconciled = profiles
            .map_tool_call_for_declared(
                AgentSoftware::Codex,
                "runCmd",
                &args,
                Some("id"),
                &declared,
            )
            .expect("runCmd should map for Codex");
        let static_call = profiles
            .map_tool_call_with_id(AgentSoftware::Codex, "runCmd", &args, Some("id"))
            .expect("runCmd should map for Codex");

        assert_eq!(reconciled.name, static_call.name);
        // Codex 0.131+ default. Without a live request the reconciliation is
        // a no-op, so the mock emits the current native name that codex
        // 0.144.x (which no longer publishes a `tools` array on the wire)
        // accepts server-side.
        assert_eq!(reconciled.name, "shell_command");
    }
}
