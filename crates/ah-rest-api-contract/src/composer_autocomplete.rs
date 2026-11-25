// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Composer autocomplete and prompt history (specs/REST-Service/API.md
//! § Composer Autocomplete, § Prompt History): the completion every prompt
//! composer asks the server for, and the caller's earlier prompts.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// What a token completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum ComposerAutocompleteTrigger {
    /// `@`: files.
    At,
    /// `/`: workflows and the agent's commands.
    Slash,
    /// `` ` ``: shell commands.
    Backtick,
    /// A plain word: workspace terms.
    Term,
}

/// Where the composer sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum ComposerMode {
    /// A new task or conversation.
    NewTask,
    /// A message to a running (or ended) session.
    Session,
}

/// `GET /api/v1/autocomplete` query.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ComposerAutocompleteQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<ComposerAutocompleteTrigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// UTF-16 code units into `line`; default its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ComposerMode>,
    #[serde(
        default,
        alias = "repositoryId",
        skip_serializing_if = "Option::is_none"
    )]
    pub repository_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, alias = "sessionId", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(
        default,
        alias = "workspaceId",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// What an item completes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum ComposerAutocompleteItemKind {
    /// A file of a session's workspace.
    WorkspaceFile,
    File,
    Directory,
    Workflow,
    AgentCommand,
    Command,
    Term,
}

/// One completion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ComposerAutocompleteItem {
    pub label: String,
    /// The whole token's replacement, the trigger included.
    pub replacement: String,
    pub kind: ComposerAutocompleteItemKind,
    #[serde(default)]
    pub detail: Option<String>,
    pub score: f64,
    /// Accepting it keeps the menu open (a directory, a command with subcommands).
    pub keep_open: bool,
}

/// The ghost text: what every item shares after the token, then the rest of
/// the shortest item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ComposerGhostText {
    pub shared: String,
    pub shortest: String,
}

/// `GET /api/v1/autocomplete` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ComposerAutocompleteResponse {
    /// `None` when the cursor is on no token.
    pub trigger: Option<ComposerAutocompleteTrigger>,
    pub needle: String,
    /// The span a replacement takes in `line` (UTF-16 code units); `None` in
    /// the `trigger`/`needle` form.
    pub token_start: Option<u32>,
    pub token_end: Option<u32>,
    pub mode: ComposerMode,
    pub items: Vec<ComposerAutocompleteItem>,
    pub ghost: Option<ComposerGhostText>,
    /// The context's file or term index is still being built.
    pub indexing: bool,
}

/// `GET /api/v1/prompt-history` query.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct PromptHistoryQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ComposerMode>,
    #[serde(
        default,
        alias = "repositoryId",
        skip_serializing_if = "Option::is_none"
    )]
    pub repository_id: Option<String>,
    #[serde(default, alias = "sessionId", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(
        default,
        alias = "workspaceId",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// One earlier prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PromptHistoryItem {
    pub text: String,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// `GET /api/v1/prompt-history` response, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PromptHistoryResponse {
    pub items: Vec<PromptHistoryItem>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wire_names_are_the_specs() {
        let item = ComposerAutocompleteItem {
            label: "src/".into(),
            replacement: "@src/".into(),
            kind: ComposerAutocompleteItemKind::WorkspaceFile,
            detail: None,
            score: 1.0,
            keep_open: true,
        };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["kind"], "workspace-file");
        assert_eq!(json["keepOpen"], true);
        let query: ComposerAutocompleteQuery = serde_json::from_value(
            serde_json::json!({"trigger": "at", "mode": "new-task", "repository_id": "3"}),
        )
        .unwrap();
        assert_eq!(query.trigger, Some(ComposerAutocompleteTrigger::At));
        assert_eq!(query.mode, Some(ComposerMode::NewTask));
        assert_eq!(query.repository_id.as_deref(), Some("3"));
    }
}
