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

/// Claude Code's built-in shell/execute tool is platform-specific:
/// `claude-code-acp` advertises `Bash` on POSIX hosts but `PowerShell` on
/// Windows (it registers whichever shell the host actually provides — the
/// Windows tool set contains no `Bash` entry at all). Scenario `runCmd` /
/// `run_command` steps must therefore translate to the name the agent
/// actually registered; emitting a `Bash` tool call to a Windows agent is
/// rejected with `No such tool available: Bash`.
///
/// The proxy and the agent always run on the same host in our test and
/// production topologies, so the proxy's own compile target identifies the
/// agent's shell tool correctly.
#[cfg(windows)]
const CLAUDE_SHELL_TOOL: &str = "PowerShell";
#[cfg(not(windows))]
const CLAUDE_SHELL_TOOL: &str = "Bash";

/// Tool mapping entry for a specific scenario tool event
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
        if agent == AgentSoftware::Claude {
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

        match scenario_event_type {
            "writeFile" | "write_file" => {
                let path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                let content = Self::first_string_arg(scenario_args, &["content", "text"])?;
                Some(super::ToolCall {
                    id,
                    name: "exec_command".to_string(),
                    args: HashMap::from([
                        (
                            "cmd".to_string(),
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
                    name: "exec_command".to_string(),
                    args: HashMap::from([
                        (
                            "cmd".to_string(),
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
                    name: "exec_command".to_string(),
                    args: HashMap::from([
                        ("cmd".to_string(), serde_yaml::Value::String(command)),
                        ("login".to_string(), serde_yaml::Value::Bool(false)),
                    ]),
                })
            }
            "runCmd" => {
                let command = Self::first_string_arg(scenario_args, &["command", "cmd"])?;
                let mut args = HashMap::from([(
                    "cmd".to_string(),
                    serde_yaml::Value::String(command.to_string()),
                )]);
                if let Some(workdir) = Self::first_string_arg(scenario_args, &["workdir", "cwd"]) {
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
                    name: "exec_command".to_string(),
                    args,
                })
            }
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
                        name: CLAUDE_SHELL_TOOL.to_string(),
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
                            serde_yaml::Value::String(file_path.to_string()),
                        ),
                        (
                            "content".to_string(),
                            serde_yaml::Value::String(content.to_string()),
                        ),
                    ]),
                })
            }
            "readFile" | "read_file" => {
                let file_path = Self::first_string_arg(scenario_args, &["path", "file_path"])?;
                Some(super::ToolCall {
                    id,
                    name: "read_file".to_string(),
                    args: HashMap::from([(
                        "file_path".to_string(),
                        serde_yaml::Value::String(file_path.to_string()),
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
                        serde_yaml::Value::String(file_path.to_string()),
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
                Some(super::ToolCall {
                    id,
                    name: "run_shell_command".to_string(),
                    args,
                })
            }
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
                    args: HashMap::from([
                        (
                            "filePath".to_string(),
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
                        "filePath".to_string(),
                        serde_yaml::Value::String(self.resolve_workspace_relative_path(path)),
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
                let resolved_path = self.resolve_workspace_relative_path(path);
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

    fn normalize_workspace_root(workspace_root: PathBuf) -> PathBuf {
        let absolute_root = if workspace_root.is_absolute() {
            workspace_root
        } else if let Ok(cwd) = std::env::current_dir() {
            cwd.join(workspace_root)
        } else {
            workspace_root
        };
        std::fs::canonicalize(&absolute_root)
            .map(|path| Self::lexically_normalize_path(&path))
            .unwrap_or_else(|_| Self::lexically_normalize_path(&absolute_root))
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

    fn python_string_literal(value: &str) -> String {
        serde_json::to_string(value).expect("serializing a string literal cannot fail")
    }

    fn shell_single_quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\\''"))
    }

    fn python_command(code: String) -> String {
        format!("python3 -c {}", Self::shell_single_quote(&code))
    }

    fn python_replace_file_command(
        path: &str,
        old_string: &str,
        new_string: &str,
        replace_all: bool,
    ) -> String {
        let path = Self::python_string_literal(path);
        let old_string = Self::python_string_literal(old_string);
        let new_string = Self::python_string_literal(new_string);
        let count = if replace_all { "-1" } else { "1" };

        Self::python_command(format!(
            r#"from pathlib import Path

path = Path({path})
old = {old_string}
new = {new_string}
text = path.read_text()
if old not in text:
    raise SystemExit(f"old_string not found in {{path}}")
path.write_text(text.replace(old, new, {count}))
"#
        ))
    }

    fn python_write_file_command(path: &str, content: &str) -> String {
        let path = Self::python_string_literal(path);
        let content = Self::python_string_literal(content);

        Self::python_command(format!(
            r#"from pathlib import Path

path = Path({path})
path.parent.mkdir(parents=True, exist_ok=True)
path.write_text({content})
"#
        ))
    }

    fn file_exists_command(path: &str) -> String {
        let path = Self::python_string_literal(path);

        Self::python_command(format!(
            r#"from pathlib import Path

path = Path({path})
if not path.exists():
    raise SystemExit(f"expected edited file does not exist: {{path}}")
"#
        ))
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
        codex_tools.insert("spawn_agent".to_string());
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
        claude_tools.insert(CLAUDE_SHELL_TOOL.to_string());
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

        self.valid_tools.insert(AgentSoftware::Claude, claude_tools);

        let mut claude_mappings = HashMap::new();

        // Canonical tool names from Scenario Format
        claude_mappings.insert(
            "runCmd".to_string(),
            ToolMapping {
                name: CLAUDE_SHELL_TOOL.to_string(),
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
                name: CLAUDE_SHELL_TOOL.to_string(),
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
        self.initialize_copilot_tools();
        self.initialize_cursor_cli_tools();
        self.initialize_amp_tools();
        self.initialize_qwen_tools();
        self.initialize_opencode_tools();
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

        // `developer__text_editor` uses a single tool with a `command`
        // discriminator (`write`/`view`/`str_replace`/`insert`/`undo_edit`)
        // and command-specific argument keys: `file_text` for write,
        // `old_str`/`new_str` for str_replace. The `template_args` block
        // seeds the discriminator on top of the directly-mapped args.
        goose_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "developer__text_editor".to_string(),
                direct: true,
                args_map: [
                    ("file_path".to_string(), "path".to_string()),
                    ("path".to_string(), "path".to_string()),
                    ("content".to_string(), "file_text".to_string()),
                    ("text".to_string(), "file_text".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: Some(
                    [(
                        "command".to_string(),
                        serde_yaml::Value::String("write".to_string()),
                    )]
                    .into_iter()
                    .collect(),
                ),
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

        goose_mappings.insert(
            "editFile".to_string(),
            ToolMapping {
                name: "developer__text_editor".to_string(),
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
                template_args: Some(
                    [(
                        "command".to_string(),
                        serde_yaml::Value::String("str_replace".to_string()),
                    )]
                    .into_iter()
                    .collect(),
                ),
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
    /// GitHub Copilot CLI 1.0.21 uses OpenAI Chat format with tools such as
    /// `bash`, `view`, and `apply_patch`. Copilot 1.0.40 no longer advertises
    /// the older `create`/`edit` native file tools, so canonical file-write
    /// scenario events are expressed as concrete patches.
    fn initialize_copilot_tools(&mut self) {
        let mut copilot_tools = std::collections::HashSet::new();
        copilot_tools.insert("bash".to_string());
        copilot_tools.insert("write_bash".to_string());
        copilot_tools.insert("read_bash".to_string());
        copilot_tools.insert("stop_bash".to_string());
        copilot_tools.insert("list_bash".to_string());
        copilot_tools.insert("apply_patch".to_string());
        copilot_tools.insert("view".to_string());
        copilot_tools.insert("rg".to_string());
        copilot_tools.insert("glob".to_string());
        copilot_tools.insert("task".to_string());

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

        self.valid_tools.insert(AgentSoftware::CursorCli, cursor_tools);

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

        self.tool_mappings.insert(AgentSoftware::CursorCli, cursor_mappings);
    }

    /// Initialize Amp tool mappings.
    ///
    /// Amp (Sourcegraph) uses Anthropic API format with snake_case tool names:
    /// `write_file`, `read_file`, `run_command`.
    fn initialize_amp_tools(&mut self) {
        let mut amp_tools = std::collections::HashSet::new();
        amp_tools.insert("write_file".to_string());
        amp_tools.insert("read_file".to_string());
        amp_tools.insert("run_command".to_string());
        amp_tools.insert("edit_file".to_string());

        self.valid_tools.insert(AgentSoftware::Amp, amp_tools);

        let mut amp_mappings = HashMap::new();

        amp_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "write_file".to_string(),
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

        amp_mappings.insert(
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

        amp_mappings.insert(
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

        self.tool_mappings.insert(AgentSoftware::Amp, amp_mappings);
    }

    /// Initialize Qwen tool mappings.
    ///
    /// Qwen Code 0.10.x uses OpenAI API format with snake_case tool names:
    /// `write_file`, `read_file`, `run_shell_command`, and `edit`.
    fn initialize_qwen_tools(&mut self) {
        let mut qwen_tools = std::collections::HashSet::new();
        qwen_tools.insert("write_file".to_string());
        qwen_tools.insert("read_file".to_string());
        qwen_tools.insert("run_shell_command".to_string());
        qwen_tools.insert("edit".to_string());
        qwen_tools.insert("glob".to_string());
        qwen_tools.insert("grep_search".to_string());
        qwen_tools.insert("list_directory".to_string());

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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string_arg(value: &str) -> serde_yaml::Value {
        serde_yaml::Value::String(value.to_string())
    }

    #[test]
    fn test_tool_profiles_codex_run_cmd_uses_exec_command_schema() {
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

        assert_eq!(shell.id, "codex-terminal-test");
        assert_eq!(shell.name, "exec_command");
        assert_eq!(shell.args.get("cmd"), Some(&string_arg("ls -la")));
        assert_eq!(shell.args.get("workdir"), Some(&string_arg("/workspace")));
        assert!(
            !shell.args.contains_key("command"),
            "Codex exec_command rejects canonical scenario key `command`; it requires `cmd`"
        );
        assert!(
            !shell.args.contains_key("cwd"),
            "Codex exec_command expects `workdir` instead of `cwd`"
        );
        assert!(
            !shell.args.contains_key("description"),
            "scenario descriptions are not part of Codex exec_command arguments"
        );
    }

    #[test]
    fn test_tool_profiles_codex_edit_file_uses_supported_exec_command() {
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

        assert_eq!(edit.id, "edit-hello-1");
        assert_eq!(edit.name, "exec_command");
        let cmd = edit
            .args
            .get("cmd")
            .and_then(serde_yaml::Value::as_str)
            .expect("Codex editFile should provide exec_command cmd");
        assert!(cmd.starts_with("python3 -c "));
        assert!(!cmd.contains("<<"), "Codex commands must not use heredocs");
        assert!(cmd.contains("path = Path(\"hello.py\")"));
        assert!(cmd.contains("text.replace(old, new, 1)"));
        assert!(
            !edit.args.contains_key("file_path"),
            "Codex exec_command must not receive scenario-only edit arguments"
        );
        assert!(
            !edit.args.contains_key("old_string"),
            "Codex exec_command must not receive unsupported edit_file arguments"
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
        assert_eq!(codex.name, "exec_command");
        assert_ne!(codex.name, "edit_file");

        let opencode = profiles
            .map_tool_call(AgentSoftware::Opencode, "agentEdits", &edit_args)
            .expect("agentEdits should map for OpenCode");
        assert_eq!(opencode.name, "bash");
        assert_ne!(opencode.name, "edit_file");

        let claude = profiles
            .map_tool_call(AgentSoftware::Claude, "agentEdits", &edit_args)
            .expect("agentEdits should map for Claude");
        // Claude Code's shell tool is `Bash` on POSIX, `PowerShell` on Windows.
        assert_eq!(claude.name, CLAUDE_SHELL_TOOL);
        assert_ne!(claude.name, "edit_file");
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
        let expected_path = std::fs::canonicalize(workspace.path())
            .expect("canonicalize temp workspace")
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
    fn test_tool_profiles_opencode_file_tools_use_canonical_workspace_paths() {
        let temp_dir = tempfile::tempdir().expect("create temp workspace");
        let var_root = PathBuf::from("/var");
        let private_root = PathBuf::from("/private/var");
        let workspace_root = if temp_dir.path().starts_with(&private_root) {
            var_root.join(temp_dir.path().strip_prefix(&private_root).expect("strip /private/var"))
        } else {
            temp_dir.path().to_path_buf()
        };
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

        let expected = std::fs::canonicalize(temp_dir.path())
            .expect("canonicalize temp workspace")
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
        assert_eq!(write.name, "developer__text_editor");
        // developer__text_editor uses a `command` discriminator + `file_text`
        // payload for the `write` operation.
        assert_eq!(write.args.get("command"), Some(&string_arg("write")));
        assert_eq!(
            write.args.get("path"),
            Some(&string_arg("/workspace/test.txt"))
        );
        assert_eq!(
            write.args.get("file_text"),
            Some(&string_arg("hello goose"))
        );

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

        let mut edit_args = HashMap::new();
        edit_args.insert("path".to_string(), string_arg("/workspace/test.txt"));
        edit_args.insert("old_string".to_string(), string_arg("hello"));
        edit_args.insert("new_string".to_string(), string_arg("hello goose"));
        let edit = profiles
            .map_tool_call(AgentSoftware::Goose, "editFile", &edit_args)
            .expect("editFile should map for Goose");
        assert_eq!(edit.name, "developer__text_editor");
        // developer__text_editor's `str_replace` operation uses `old_str` /
        // `new_str` argument names — the scenario's `old_string` / `new_string`
        // aliases are normalized via args_map.
        assert_eq!(edit.args.get("command"), Some(&string_arg("str_replace")));
        assert_eq!(edit.args.get("old_str"), Some(&string_arg("hello")));
        assert_eq!(edit.args.get("new_str"), Some(&string_arg("hello goose")));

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

        assert!(profiles.is_valid_tool(AgentSoftware::Amp, "write_file"));
        assert!(profiles.is_valid_tool(AgentSoftware::Amp, "read_file"));
        assert!(profiles.is_valid_tool(AgentSoftware::Amp, "edit_file"));
        assert!(profiles.is_valid_tool(AgentSoftware::Amp, "run_command"));
        assert!(!profiles.is_valid_tool(AgentSoftware::Amp, "Write"));
        assert!(!profiles.is_valid_tool(AgentSoftware::Amp, "Bash"));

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
        assert_eq!(write.name, "write_file");
        assert_eq!(write.args.get("path"), Some(&string_arg("test.txt")));
        assert_eq!(write.args.get("content"), Some(&string_arg("hello amp")));
        assert!(!write.args.contains_key("text"));

        let mut read_args = HashMap::new();
        read_args.insert("file_path".to_string(), string_arg("test.txt"));
        let read = profiles
            .map_tool_call(AgentSoftware::Amp, "readFile", &read_args)
            .expect("readFile should map for Amp");
        assert_eq!(read.name, "read_file");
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
        assert_eq!(edit.args.get("old_string"), Some(&string_arg("hello")));
        assert_eq!(edit.args.get("new_string"), Some(&string_arg("hello amp")));

        let mut shell_args = HashMap::new();
        shell_args.insert("cmd".to_string(), string_arg("printf hi > test.txt"));
        let shell = profiles
            .map_tool_call(AgentSoftware::Amp, "runCmd", &shell_args)
            .expect("runCmd should map for Amp");
        assert_eq!(shell.name, "run_command");
        assert_eq!(
            shell.args.get("command"),
            Some(&string_arg("printf hi > test.txt"))
        );
        assert!(!shell.args.contains_key("cmd"));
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
        let expected_path = std::fs::canonicalize(workspace.path())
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
        assert_eq!(write.args.get("file_path"), Some(&string_arg(&expected_path)));

        let mut edit_args = HashMap::new();
        edit_args.insert("file_path".to_string(), string_arg("./src/test.txt"));
        edit_args.insert("old_string".to_string(), string_arg("hello"));
        edit_args.insert("new_string".to_string(), string_arg("hello qwen"));
        let edit = profiles
            .map_tool_call(AgentSoftware::Qwen, "editFile", &edit_args)
            .expect("editFile should map for Qwen");
        assert_eq!(edit.name, "edit");
        assert_eq!(edit.args.get("file_path"), Some(&string_arg(&expected_path)));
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

    #[test]
    fn test_tool_profiles_copilot_mapping_uses_advertised_tools() {
        let profiles = ToolProfiles::new();

        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "bash"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "apply_patch"));
        assert!(profiles.is_valid_tool(AgentSoftware::Copilot, "view"));
        assert!(!profiles.is_valid_tool(AgentSoftware::Copilot, "create"));
        assert!(!profiles.is_valid_tool(AgentSoftware::Copilot, "edit"));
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
        let expected_read_path = std::fs::canonicalize(workspace.path())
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
        assert_eq!(read.args.get("path"), Some(&string_arg(&expected_read_path)));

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
}
