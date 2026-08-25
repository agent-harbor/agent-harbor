// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[branch]` section — lifecycle hooks that
//! bracket the creation of an isolated branch/workspace by `ah branch create`
//! (and `ah agent branch create`).
//!
//! See `specs/Public/Configuration.md` §"[branch] Section" and
//! `specs/Public/CLI.md` §"ah branch".
//!
//! ```toml
//! [branch]
//! pre-create  = "scripts/stage-inputs.sh"           # host, before allocation
//! post-create = ["direnv", "allow"]                  # inside branch, after allocation
//! ```
//!
//! **Security.** `branch.pre-create` / `branch.post-create` run arbitrary code.
//! They are security-critical keys: hooks introduced or changed by repo /
//! repo-user scope are untrusted and consent-gated (see the enforcement in
//! `ah-cli`'s `rest_branch_cmd`). This crate only models the value shape;
//! trust-tiering lives at the call site where config provenance is available.

use serde::{Deserialize, Serialize};

/// A lifecycle-hook command: either a single shell string (run via the shell)
/// or an argv vector (run without shell interpretation).
///
/// The `untagged` representation lets TOML/JSON authors write either
/// `pre-create = "make bootstrap"` or `pre-create = ["make", "bootstrap"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum CommandHook {
    /// Single string form: interpreted by the platform's native command
    /// interpreter — `sh -c` on Unix, `%ComSpec% /C` (i.e. `cmd /C`) on
    /// Windows.
    ///
    /// The interpreter is **not** the user's login shell (`$SHELL`): a hook
    /// lives in shared configuration, so its meaning must not depend on the
    /// personal shell of whoever happens to run it. Override it explicitly with
    /// the [`crate::command_execution`] `command-execution-shell` /
    /// `command-execution-shell-<os>` keys, which apply to every configured
    /// command string uniformly.
    Shell(String),
    /// Argv form: executed directly with no shell interpretation.
    Argv(Vec<String>),
}

impl CommandHook {
    /// Whether this hook carries any command to run (an empty string or empty
    /// argv vector is treated as "no hook").
    pub fn is_effectively_empty(&self) -> bool {
        match self {
            CommandHook::Shell(s) => s.trim().is_empty(),
            CommandHook::Argv(v) => v.iter().all(|a| a.trim().is_empty()) || v.is_empty(),
        }
    }

    /// A stable textual representation used for provenance/consent audit and for
    /// detecting when the command text changes across config layers.
    pub fn audit_repr(&self) -> String {
        match self {
            CommandHook::Shell(s) => s.clone(),
            CommandHook::Argv(v) => v.join("\u{1f}"),
        }
    }
}

/// The `[branch]` configuration section: optional pre/post-create lifecycle
/// hooks. Both fields are optional so the section can be partially specified and
/// merged across config layers; a fully-absent `[branch]` section installs no
/// hooks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct BranchConfig {
    /// Command run on the HOST, in the source workspace, BEFORE the branch is
    /// allocated. A non-zero exit aborts creation with nothing allocated.
    ///
    /// CLI: `--branch-pre-create <CMD>` · Env: `AH_BRANCH_PRE_CREATE`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_create: Option<CommandHook>,

    /// Command run INSIDE the new branch (cwd = `exec_path`), AFTER allocation.
    /// A non-zero exit fails creation and triggers cleanup of the branch.
    ///
    /// CLI: `--branch-post-create <CMD>` · Env: `AH_BRANCH_POST_CREATE`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_create: Option<CommandHook>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_string_and_argv_forms() {
        let s: BranchConfig = toml::from_str("pre-create = \"make bootstrap\"\n").unwrap();
        assert_eq!(
            s.pre_create,
            Some(CommandHook::Shell("make bootstrap".to_string()))
        );

        let a: BranchConfig = toml::from_str("post-create = [\"direnv\", \"allow\"]\n").unwrap();
        assert_eq!(
            a.post_create,
            Some(CommandHook::Argv(vec![
                "direnv".to_string(),
                "allow".to_string()
            ]))
        );
    }

    #[test]
    fn empty_detection() {
        assert!(CommandHook::Shell("   ".to_string()).is_effectively_empty());
        assert!(CommandHook::Argv(vec![]).is_effectively_empty());
        assert!(!CommandHook::Shell("x".to_string()).is_effectively_empty());
    }

    #[test]
    fn audit_repr_distinguishes_text() {
        assert_ne!(
            CommandHook::Shell("a b".to_string()).audit_repr(),
            CommandHook::Argv(vec!["a".to_string(), "b".to_string()]).audit_repr()
        );
    }
}
