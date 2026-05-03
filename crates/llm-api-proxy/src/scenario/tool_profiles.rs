// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tool profiles for different coding agents
//!
//! This module implements the tool profile system equivalent to the Python server.py
//! tools_mapping, providing agent-specific tool mappings and validation.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// Re-export AgentSoftware as the agent type for tool profiles
pub use ah_domain_types::AgentSoftware;

/// Tool mapping entry for a specific scenario tool event
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolMapping {
    /// Agent-specific tool name
    pub name: String,
    /// Whether this uses direct mapping (vs template-based)
    pub direct: bool,
    /// Argument mapping from scenario event args to agent tool args
    pub args_map: HashMap<String, String>,
    /// Template args for non-direct mappings
    pub template_args: Option<HashMap<String, serde_yaml::Value>>,
}

/// Tool profiles for all supported agents
#[derive(Debug)]
pub struct ToolProfiles {
    /// Valid tool names for each agent
    pub valid_tools: HashMap<AgentSoftware, std::collections::HashSet<String>>,
    /// Tool mappings from scenario event types to agent-specific implementations
    pub tool_mappings: HashMap<AgentSoftware, HashMap<String, ToolMapping>>,
}

impl Default for ToolProfiles {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolProfiles {
    /// Create tool profiles with all supported agent mappings
    pub fn new() -> Self {
        let mut profiles = Self {
            valid_tools: HashMap::new(),
            tool_mappings: HashMap::new(),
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
                    ("cmd".to_string(), "cmd".to_string()),
                    ("cwd".to_string(), "workdir".to_string()),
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
        claude_tools.insert("Bash".to_string());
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
        self.initialize_copilot_tools();
        self.initialize_cursor_cli_tools();
        self.initialize_amp_tools();
        self.initialize_qwen_tools();
        self.initialize_opencode_tools();
    }

    /// Initialize Gemini tool mappings.
    ///
    /// Gemini CLI uses OpenAI-compatible function calling with snake_case
    /// tool names: `write_file`, `read_file`, `run_command`.
    fn initialize_gemini_tools(&mut self) {
        let mut gemini_tools = std::collections::HashSet::new();
        gemini_tools.insert("write_file".to_string());
        gemini_tools.insert("read_file".to_string());
        gemini_tools.insert("run_command".to_string());
        gemini_tools.insert("edit_file".to_string());

        self.valid_tools.insert(AgentSoftware::Gemini, gemini_tools);

        let mut gemini_mappings = HashMap::new();

        gemini_mappings.insert(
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

        gemini_mappings.insert(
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

        gemini_mappings.insert(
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

        gemini_mappings.insert(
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

        self.tool_mappings.insert(AgentSoftware::Gemini, gemini_mappings);
    }

    /// Initialize Goose tool mappings.
    ///
    /// Goose uses OpenAI or Anthropic provider APIs with `developer__` prefixed
    /// tool names from the built-in developer extension:
    /// - `developer__shell` for shell commands
    /// - `developer__text_editor` for all file operations (read, write, edit)
    fn initialize_goose_tools(&mut self) {
        let mut goose_tools = std::collections::HashSet::new();
        goose_tools.insert("developer__shell".to_string());
        goose_tools.insert("developer__text_editor".to_string());

        self.valid_tools.insert(AgentSoftware::Goose, goose_tools);

        let mut goose_mappings = HashMap::new();

        goose_mappings.insert(
            "writeFile".to_string(),
            ToolMapping {
                name: "developer__text_editor".to_string(),
                direct: false,
                args_map: [
                    ("file_path".to_string(), "path".to_string()),
                    ("content".to_string(), "text".to_string()),
                    ("path".to_string(), "path".to_string()),
                    ("text".to_string(), "text".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: Some(
                    [
                        (
                            "command".to_string(),
                            serde_yaml::Value::String("write".to_string()),
                        ),
                        (
                            "path".to_string(),
                            serde_yaml::Value::String("{path}".to_string()),
                        ),
                        (
                            "file_text".to_string(),
                            serde_yaml::Value::String("{text}".to_string()),
                        ),
                    ]
                    .into_iter()
                    .collect(),
                ),
            },
        );

        goose_mappings.insert(
            "readFile".to_string(),
            ToolMapping {
                name: "developer__text_editor".to_string(),
                direct: false,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: Some(
                    [
                        (
                            "command".to_string(),
                            serde_yaml::Value::String("view".to_string()),
                        ),
                        (
                            "path".to_string(),
                            serde_yaml::Value::String("{path}".to_string()),
                        ),
                    ]
                    .into_iter()
                    .collect(),
                ),
            },
        );

        goose_mappings.insert(
            "editFile".to_string(),
            ToolMapping {
                name: "developer__text_editor".to_string(),
                direct: false,
                args_map: [
                    ("path".to_string(), "path".to_string()),
                    ("file_path".to_string(), "path".to_string()),
                    ("old_string".to_string(), "old_string".to_string()),
                    ("new_string".to_string(), "new_string".to_string()),
                ]
                .into_iter()
                .collect(),
                template_args: Some(
                    [
                        (
                            "command".to_string(),
                            serde_yaml::Value::String("str_replace".to_string()),
                        ),
                        (
                            "path".to_string(),
                            serde_yaml::Value::String("{path}".to_string()),
                        ),
                        (
                            "old_str".to_string(),
                            serde_yaml::Value::String("{old_string}".to_string()),
                        ),
                        (
                            "new_str".to_string(),
                            serde_yaml::Value::String("{new_string}".to_string()),
                        ),
                    ]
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
    /// GitHub Copilot CLI uses OpenAI API format with snake_case tool names:
    /// `write_file`, `read_file`, `shell`.
    fn initialize_copilot_tools(&mut self) {
        let mut copilot_tools = std::collections::HashSet::new();
        copilot_tools.insert("write_file".to_string());
        copilot_tools.insert("read_file".to_string());
        copilot_tools.insert("shell".to_string());
        copilot_tools.insert("edit_file".to_string());

        self.valid_tools.insert(AgentSoftware::Copilot, copilot_tools);

        let mut copilot_mappings = HashMap::new();

        copilot_mappings.insert(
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

        copilot_mappings.insert(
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

        copilot_mappings.insert(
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

        copilot_mappings.insert(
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

        self.tool_mappings.insert(AgentSoftware::Copilot, copilot_mappings);
    }

    /// Initialize Cursor CLI tool mappings.
    ///
    /// Cursor CLI uses OpenAI API format with tool names like `file_editor`
    /// and `shell`.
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
    fn test_tool_profiles_goose_mapping() {
        let profiles = ToolProfiles::new();

        assert!(profiles.is_valid_tool(AgentSoftware::Goose, "developer__shell"));
        assert!(profiles.is_valid_tool(AgentSoftware::Goose, "developer__text_editor"));
        assert!(!profiles.is_valid_tool(AgentSoftware::Goose, "write_file"));

        let mut write_args = HashMap::new();
        write_args.insert("file_path".to_string(), string_arg("/workspace/test.txt"));
        write_args.insert("content".to_string(), string_arg("hello goose"));
        let write = profiles
            .map_tool_call(AgentSoftware::Goose, "writeFile", &write_args)
            .expect("writeFile should map for Goose");
        assert_eq!(write.name, "developer__text_editor");
        assert_eq!(write.args.get("command"), Some(&string_arg("write")));
        assert_eq!(
            write.args.get("path"),
            Some(&string_arg("/workspace/test.txt"))
        );
        assert_eq!(
            write.args.get("file_text"),
            Some(&string_arg("hello goose"))
        );
        assert!(!write.args.contains_key("content"));

        let mut read_args = HashMap::new();
        read_args.insert("path".to_string(), string_arg("/workspace/test.txt"));
        let read = profiles
            .map_tool_call(AgentSoftware::Goose, "readFile", &read_args)
            .expect("readFile should map for Goose");
        assert_eq!(read.name, "developer__text_editor");
        assert_eq!(read.args.get("command"), Some(&string_arg("view")));
        assert_eq!(
            read.args.get("path"),
            Some(&string_arg("/workspace/test.txt"))
        );

        let mut edit_args = HashMap::new();
        edit_args.insert("path".to_string(), string_arg("/workspace/test.txt"));
        edit_args.insert("old_string".to_string(), string_arg("hello"));
        edit_args.insert("new_string".to_string(), string_arg("hello goose"));
        let edit = profiles
            .map_tool_call(AgentSoftware::Goose, "editFile", &edit_args)
            .expect("editFile should map for Goose");
        assert_eq!(edit.name, "developer__text_editor");
        assert_eq!(edit.args.get("command"), Some(&string_arg("str_replace")));
        assert_eq!(edit.args.get("old_str"), Some(&string_arg("hello")));
        assert_eq!(edit.args.get("new_str"), Some(&string_arg("hello goose")));
        assert!(!edit.args.contains_key("old_string"));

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
}
