// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task/execution configuration types

use serde::{Deserialize, Serialize};

/// Task/execution configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskConfig {
    /// Enable OS notifications on task completion
    pub notifications: Option<bool>,
    /// Use VCS comment strings in editor
    #[serde(rename = "task-editor.use-vcs-comment-string")]
    pub task_editor_use_vcs_comment_string: Option<bool>,
    /// Path to task template file
    #[serde(rename = "task-template")]
    pub task_template: Option<String>,
    /// Output format for agent execution (text, basic-text, json, stream-json)
    #[serde(rename = "output-format")]
    pub output_format: Option<String>,
    /// Agent UI style for agent execution (native, ah/agent-harbor)
    #[serde(rename = "agent-ui-style", alias = "output-flavor")]
    pub agent_ui_style: Option<String>,
    /// Record agent session output (default: false)
    #[serde(rename = "record-output")]
    pub record_output: Option<bool>,
    /// Task execution engine selection (native, agent-harbor)
    ///
    /// Controls how agent tasks are executed:
    /// - native: Direct agent execution (default for CLI/TUI)
    /// - agent-harbor: Orchestrated execution via long-horizon loop driver
    #[serde(rename = "task-executor")]
    pub task_executor: Option<String>,
    /// Node.js interpreter for the TypeScript loop driver (auto, electron, or path)
    ///
    /// When using the agent-harbor task executor, this controls which Node.js
    /// interpreter is used to run the loop driver:
    /// - auto: Automatically detect (prefers Electron, falls back to node)
    /// - electron: Use the Electron binary from the GUI application
    /// - <path>: Use a specific Node.js executable
    #[serde(rename = "nodejs-interpreter")]
    pub nodejs_interpreter: Option<String>,
}
