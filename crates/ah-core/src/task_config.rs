// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task/execution configuration types

use serde::{Deserialize, Serialize};

/// Task/execution configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskConfig {
    /// Enable OS notifications on task completion.
    ///
    /// `TaskConfig` is flattened into the root configuration, so this is the
    /// root `notifications` key, which the `[notifications]` table (the agent
    /// notification channel's settings, `specs/Configuration.md`
    /// § "`[notifications]` Section") also names. A table there is that
    /// section, not this toggle, and reads as unset here, so a configuration
    /// that sets the section still loads.
    #[serde(default, deserialize_with = "toggle_unless_table")]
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

/// [`TaskConfig::notifications`]: a boolean, or `None` when the key is absent,
/// null or holds the `[notifications]` table. Any other value is an error, as
/// it was before the table shared the key.
fn toggle_unless_table<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error as _;
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Null | serde_json::Value::Object(_) => Ok(None),
        serde_json::Value::Bool(enabled) => Ok(Some(enabled)),
        other => Err(D::Error::custom(format!(
            "invalid type: {}, expected a boolean",
            match other {
                serde_json::Value::String(_) => "string",
                serde_json::Value::Number(_) => "number",
                _ => "array",
            }
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn notifications(value: serde_json::Value) -> Result<Option<bool>, serde_json::Error> {
        serde_json::from_value::<TaskConfig>(json!({ "notifications": value }))
            .map(|config| config.notifications)
    }

    /// The toggle reads as before; the `[notifications]` table that shares its
    /// key reads as unset instead of failing the whole configuration.
    #[test]
    fn the_notifications_toggle_ignores_the_notifications_table() {
        assert_eq!(notifications(json!(true)).expect("bool"), Some(true));
        assert_eq!(notifications(json!(false)).expect("bool"), Some(false));
        assert_eq!(notifications(json!(null)).expect("null"), None);
        assert_eq!(
            serde_json::from_value::<TaskConfig>(json!({})).expect("absent").notifications,
            None
        );
        assert_eq!(
            notifications(json!({"slow-threshold": "1h", "monitor-rearm-max": 3}))
                .expect("the [notifications] table"),
            None
        );
        let error = notifications(json!(3)).expect_err("a number is not a toggle");
        assert!(error.to_string().contains("expected a boolean"), "{error}");
    }
}
