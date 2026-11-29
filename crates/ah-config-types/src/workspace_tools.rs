// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[workspace-tools]`: the tools the session TUI opens in a task's workspace
//! (`specs/Configuration.md` § `[workspace-tools]` Section; `specs/TUI-PRD.md`
//! § Task Window and Workspace Tools, TWT-AREQ2).
//!
//! ```toml
//! [workspace-tools]
//! terminal = "zsh -l"           # default: the login shell
//! changes = "lazygit"           # default: none (the tool is not configured)
//! editor = "{editor} ."         # the default
//! placement = "new-window"      # the default; or "split"
//! ```
//!
//! Each tool is a **command template**: `{workspace}`, `{branch}`, `{session}`
//! and `{editor}` are replaced when the tool is opened
//! ([`expand_template`]). The command runs through `ah session run
//! <SESSION_ID> -- <command>`, in the session's workspace and runtime, with the
//! user's own rights.
//!
//! `tui-user-shell` (a root key) is the deprecated alias of
//! `workspace-tools.terminal`: it supplies the terminal when
//! `workspace-tools.terminal` is unset, and an explicit
//! `workspace-tools.terminal` wins over it ([`WorkspaceToolsKeys::resolve`]).
//!
//! # Self-contained on purpose
//!
//! `config-core`'s build script renders `specs/config.schema.expected.json`
//! from a mirror of `SchemaRoot` and cannot depend on this crate; it includes
//! **this file** by path, as it does `status_bar_gutter.rs`, so the checked-in
//! schema is generated from the same declaration as the runtime type. Keep it
//! dependent on `std`, `serde` and `schemars` only, and free of `crate::`
//! paths.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The `editor` template used when `workspace-tools.editor` is unset.
pub const DEFAULT_EDITOR_TEMPLATE: &str = "{editor} .";

/// `[workspace-tools]`: the tools the session TUI opens in a task's
/// workspace. Every key is optional; an unset key takes its default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct WorkspaceToolsConfig {
    /// The terminal's command template (`keys:open-workspace-terminal`,
    /// leader `t`). Default: the login shell. `tui-user-shell` is its
    /// deprecated alias.
    pub terminal: Option<String>,
    /// The VCS changes viewer's command template, e.g. `lazygit`
    /// (`keys:open-workspace-changes`, leader `g`). Default: none, and the
    /// tool is not configured.
    pub changes: Option<String>,
    /// The editor's command template (`keys:open-workspace-editor`, leader
    /// `e`). Default: `{editor} .`.
    pub editor: Option<String>,
    /// Where a tool opens: `new-window` (default) or `split` (the viewer's one
    /// split routine, `specs/Clickable-Identifiers.md` § Split routine).
    pub placement: Option<WorkspaceToolPlacement>,
}

/// `workspace-tools.placement`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum WorkspaceToolPlacement {
    /// A new multiplexer window named after the session and the tool (or a
    /// full-screen view with no external multiplexer).
    #[default]
    NewWindow,
    /// Beside the session, through the viewer's one split routine.
    Split,
}

/// The three workspace tools, in the order the spec lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkspaceTool {
    /// An interactive shell in the task's workspace.
    Terminal,
    /// The configured VCS changes viewer on the task's branch.
    Changes,
    /// The configured editor on the workspace.
    Editor,
}

impl WorkspaceTool {
    /// Every tool, in spec order (terminal, changes, editor).
    pub const ALL: [WorkspaceTool; 3] = [Self::Terminal, Self::Changes, Self::Editor];

    /// The configuration key that sets the tool's command, as a "not
    /// configured" report names it.
    pub fn config_key(self) -> &'static str {
        match self {
            Self::Terminal => "workspace-tools.terminal",
            Self::Changes => "workspace-tools.changes",
            Self::Editor => "workspace-tools.editor",
        }
    }
}

/// The keys `[workspace-tools]` resolution reads from the merged
/// configuration: the section and its deprecated alias. Deserialize it from
/// the resolved configuration JSON (`config_core::extract::get`); unknown root
/// keys are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct WorkspaceToolsKeys {
    /// `[workspace-tools]`.
    #[serde(default, rename = "workspace-tools")]
    pub workspace_tools: Option<WorkspaceToolsConfig>,
    /// `tui-user-shell`, the deprecated alias of `workspace-tools.terminal`.
    #[serde(default, rename = "tui-user-shell")]
    pub tui_user_shell: Option<String>,
}

/// `[workspace-tools]` with its defaults applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceTools {
    /// The terminal's command template; the login shell by default.
    pub terminal: String,
    /// The changes viewer's command template; `None` when not configured.
    pub changes: Option<String>,
    /// The editor's command template; `{editor} .` by default.
    pub editor: String,
    /// Where a tool opens.
    pub placement: WorkspaceToolPlacement,
}

impl WorkspaceTools {
    /// The command template of `tool`, or `None` when the tool is not
    /// configured (only the changes viewer has no default).
    pub fn command(&self, tool: WorkspaceTool) -> Option<&str> {
        match tool {
            WorkspaceTool::Terminal => Some(self.terminal.as_str()),
            WorkspaceTool::Changes => self.changes.as_deref(),
            WorkspaceTool::Editor => Some(self.editor.as_str()),
        }
    }
}

impl WorkspaceToolsKeys {
    /// Apply the defaults (`specs/Configuration.md` § `[workspace-tools]`):
    ///
    /// - `terminal`: `workspace-tools.terminal`, else `tui-user-shell` (its
    ///   deprecated alias), else `login_shell`;
    /// - `changes`: `workspace-tools.changes`, else none;
    /// - `editor`: `workspace-tools.editor`, else `{editor} .`;
    /// - `placement`: `workspace-tools.placement`, else `new-window`.
    ///
    /// A value that is empty or only whitespace counts as unset, so an empty
    /// string cannot configure a tool that runs nothing.
    ///
    /// `login_shell` is the caller's: it is a property of the machine the
    /// tool runs on, not of the configuration ([`login_shell_from_env`] is
    /// this process's).
    pub fn resolve(&self, login_shell: &str) -> WorkspaceTools {
        let section = self.workspace_tools.clone().unwrap_or_default();
        WorkspaceTools {
            terminal: non_blank(section.terminal)
                .or_else(|| non_blank(self.tui_user_shell.clone()))
                .unwrap_or_else(|| login_shell.to_string()),
            changes: non_blank(section.changes),
            editor: non_blank(section.editor)
                .unwrap_or_else(|| DEFAULT_EDITOR_TEMPLATE.to_string()),
            placement: section.placement.unwrap_or_default(),
        }
    }
}

fn non_blank(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

/// This process's login shell: `$SHELL` when set and not blank, else
/// `/bin/sh` (on Windows, `%COMSPEC%`, else `cmd.exe`).
pub fn login_shell_from_env() -> String {
    let (variable, fallback) = if cfg!(windows) {
        ("COMSPEC", "cmd.exe")
    } else {
        ("SHELL", "/bin/sh")
    };
    std::env::var(variable)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// The values a tool's command template is expanded with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TemplateValues<'a> {
    /// `{workspace}`: the session's workspace path.
    pub workspace: &'a str,
    /// `{branch}`: the session's branch.
    pub branch: &'a str,
    /// `{session}`: the session id.
    pub session: &'a str,
    /// `{editor}`: the editor program (the `editor` key), itself a command.
    pub editor: &'a str,
}

/// Expand `{workspace}`, `{branch}`, `{session}` and `{editor}` in `template`.
///
/// The result is a command line for the user's shell (`ah session run`'s
/// `COMMAND`). `{workspace}`, `{branch}` and `{session}` are values, so each
/// is inserted as one shell word, quoted for a POSIX shell when it holds a
/// character the shell would interpret (a path with a space stays one
/// argument, and a branch name cannot inject a command). `{editor}` is itself
/// a command (`code --wait`), so it is inserted as written. Any other text,
/// including an unknown `{name}`, is kept verbatim.
pub fn expand_template(template: &str, values: &TemplateValues<'_>) -> String {
    let mut expanded = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        expanded.push_str(&rest[..open]);
        let after = &rest[open..];
        let replacement = [
            ("{workspace}", Some(values.workspace)),
            ("{branch}", Some(values.branch)),
            ("{session}", Some(values.session)),
            ("{editor}", None),
        ]
        .into_iter()
        .find(|(placeholder, _)| after.starts_with(placeholder));
        match replacement {
            Some((placeholder, Some(value))) => {
                expanded.push_str(&posix_shell_word(value));
                rest = &after[placeholder.len()..];
            }
            Some((placeholder, None)) => {
                expanded.push_str(values.editor);
                rest = &after[placeholder.len()..];
            }
            None => {
                expanded.push('{');
                rest = &after[1..];
            }
        }
    }
    expanded.push_str(rest);
    expanded
}

/// `value` as one POSIX shell word: unchanged when it holds only characters
/// no shell interprets, else single-quoted with each `'` written as `'\''`
/// (POSIX.1-2017 XCU §2.2.2 "Single-Quotes",
/// <https://pubs.opengroup.org/onlinepubs/9699919799/utilities/V3_chap02.html#tag_18_02_02>).
fn posix_shell_word(value: &str) -> String {
    let safe = !value.is_empty()
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '/' | '.' | '_' | '-' | ':' | '@' | '+' | ',' | '=')
        });
    if safe {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(section: Option<WorkspaceToolsConfig>, alias: Option<&str>) -> WorkspaceToolsKeys {
        WorkspaceToolsKeys {
            workspace_tools: section,
            tui_user_shell: alias.map(str::to_string),
        }
    }

    #[test]
    fn defaults_apply_with_nothing_configured() {
        let tools = keys(None, None).resolve("/bin/zsh");
        assert_eq!(
            tools,
            WorkspaceTools {
                terminal: "/bin/zsh".to_string(),
                changes: None,
                editor: "{editor} .".to_string(),
                placement: WorkspaceToolPlacement::NewWindow,
            }
        );
        assert_eq!(tools.command(WorkspaceTool::Changes), None);
        assert_eq!(
            WorkspaceTool::Changes.config_key(),
            "workspace-tools.changes"
        );
    }

    #[test]
    fn the_alias_supplies_the_terminal_and_an_explicit_terminal_wins() {
        assert_eq!(keys(None, Some("fish")).resolve("/bin/sh").terminal, "fish");
        let explicit = WorkspaceToolsConfig {
            terminal: Some("zsh -l".to_string()),
            ..WorkspaceToolsConfig::default()
        };
        assert_eq!(
            keys(Some(explicit), Some("fish")).resolve("/bin/sh").terminal,
            "zsh -l"
        );
    }

    #[test]
    fn a_blank_value_counts_as_unset() {
        let blank = WorkspaceToolsConfig {
            terminal: Some("  ".to_string()),
            changes: Some(String::new()),
            editor: Some(" ".to_string()),
            placement: None,
        };
        let tools = keys(Some(blank), Some("")).resolve("/bin/sh");
        assert_eq!(tools.terminal, "/bin/sh");
        assert_eq!(tools.changes, None);
        assert_eq!(tools.editor, DEFAULT_EDITOR_TEMPLATE);
    }

    #[test]
    fn templates_expand_values_as_one_shell_word_and_the_editor_as_a_command() {
        let values = TemplateValues {
            workspace: "/work/my repo",
            branch: "feature/x;rm",
            session: "ses-1",
            editor: "code --wait",
        };
        assert_eq!(expand_template("{editor} .", &values), "code --wait .");
        assert_eq!(
            expand_template(
                "lazygit -p {workspace} # {branch} {session} {unknown} {",
                &values
            ),
            "lazygit -p '/work/my repo' # 'feature/x;rm' ses-1 {unknown} {"
        );
        let quote = TemplateValues {
            workspace: "it's",
            ..TemplateValues::default()
        };
        assert_eq!(expand_template("{workspace}", &quote), r"'it'\''s'");
        assert_eq!(
            expand_template("{branch}", &TemplateValues::default()),
            "''"
        );
    }

    #[test]
    fn placement_spellings_parse() {
        let parsed: WorkspaceToolsConfig =
            serde_json::from_str(r#"{"placement": "split"}"#).expect("split");
        assert_eq!(parsed.placement, Some(WorkspaceToolPlacement::Split));
        let parsed: WorkspaceToolsConfig =
            serde_json::from_str(r#"{"placement": "new-window"}"#).expect("new-window");
        assert_eq!(parsed.placement, Some(WorkspaceToolPlacement::NewWindow));
        assert!(serde_json::from_str::<WorkspaceToolsConfig>(r#"{"placement": "pane"}"#).is_err());
        assert!(serde_json::from_str::<WorkspaceToolsConfig>(r#"{"shell": "sh"}"#).is_err());
    }
}
