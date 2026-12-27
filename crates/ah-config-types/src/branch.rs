// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[branch]` section — lifecycle hooks that
//! bracket the creation of an isolated branch/workspace by `ah branch create`
//! (and `ah agent branch create`).
//!
//! See `specs/Configuration.md` §"[branch] Section" and
//! `specs/CLI.md` §"ah branch".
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

    /// The one text of this command, for the consent, its question, reports and
    /// messages: the form and the JSON of the value, `shell:"make bootstrap"`
    /// or `argv:["make","bootstrap"]`, on one line ([`visible`]). Two commands
    /// that differ have different texts.
    pub fn audit_repr(&self) -> String {
        let (form, value) = match self {
            CommandHook::Shell(s) => ("shell", serde_json::json!(s)),
            CommandHook::Argv(v) => ("argv", serde_json::json!(v)),
        };
        visible(&format!("{form}:{value}"))
    }

    /// [`Self::audit_repr`] of the command as it runs under `interpreter`, the
    /// argument list before the script: `["sh","-c"] shell:"make bootstrap"`. A
    /// list of arguments runs without one, so its text has none.
    pub fn audit_repr_under(&self, interpreter: &[String]) -> String {
        match self {
            CommandHook::Shell(_) => format!(
                "{} {}",
                visible(&serde_json::json!(interpreter).to_string()),
                self.audit_repr()
            ),
            CommandHook::Argv(_) => self.audit_repr(),
        }
    }
}

/// `text` with every character that a terminal acts on or shows as nothing
/// written as a JSON escape: control characters, line and paragraph
/// separators, bidirectional marks and overrides, zero-width and other format
/// characters, variation selectors, blank fillers and tag characters.
///
/// In JSON text the escapes keep the value, because JSON doubles a backslash
/// of the value itself.
pub fn visible(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if is_shown(ch) {
            out.push(ch);
        } else {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                // Writing to a `String` does not fail.
                let _ = write!(out, "\\u{unit:04x}");
            }
        }
    }
    out
}

/// Whether a terminal shows `ch` in its place. A space other than the ordinary
/// one is not: it looks like a word's end and is none for an interpreter.
fn is_shown(ch: char) -> bool {
    !ch.is_control()
        && (ch == ' ' || !ch.is_whitespace())
        && !matches!(
            ch,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{17B4}'
                | '\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF0}'..='\u{FFFB}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{16FE4}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D159}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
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

    /// The form is part of the text, and no two values share one.
    #[test]
    fn audit_repr_names_the_form_and_the_value() {
        let shell = |text: &str| CommandHook::Shell(text.to_string()).audit_repr();
        let argv = |items: &[&str]| {
            CommandHook::Argv(items.iter().map(ToString::to_string).collect()).audit_repr()
        };
        assert_eq!(shell("make bootstrap"), r#"shell:"make bootstrap""#);
        assert_eq!(argv(&["make", "bootstrap"]), r#"argv:["make","bootstrap"]"#);
        for (one, other) in [
            (argv(&["echo", "x; y"]), shell("echo\u{1f}x; y")),
            (argv(&["echo", "x; y"]), argv(&["echo\u{1f}x; y"])),
            (argv(&["a b"]), shell("a b")),
            (argv(&["a", "b"]), argv(&["a\",\"b"])),
            (shell(r#"["a"]"#), argv(&["a"])),
            (shell("\u{200b}"), shell("\\u200b")),
        ] {
            assert_ne!(one, other);
        }
    }

    /// The interpreter is part of a string's text, and of no list's.
    #[test]
    fn audit_repr_under_names_the_interpreter() {
        let interpreter = ["sh".to_string(), "-c\u{200b}".to_string()];
        assert_eq!(
            CommandHook::Shell("make".to_string()).audit_repr_under(&interpreter),
            r#"["sh","-c\u200b"] shell:"make""#
        );
        assert_eq!(
            CommandHook::Argv(vec!["make".to_string()]).audit_repr_under(&interpreter),
            r#"argv:["make"]"#
        );
    }

    /// The text is one line of characters that are shown in their place.
    #[test]
    fn audit_repr_hides_no_character() {
        let command = "a\rb\u{1b}[2Kc\nd\u{9b}e\u{202e}f\u{200b}g\u{e0041}h\u{7f}\u{436}";
        assert_eq!(
            CommandHook::Shell(command.to_string()).audit_repr(),
            "shell:\"a\\rb\\u001b[2Kc\\nd\\u009be\\u202ef\\u200bg\\udb40\\udc41h\\u007f\u{436}\""
        );
    }

    /// A blank that is not the ordinary space is escaped.
    #[test]
    fn visible_leaves_no_space_but_the_ordinary_one() {
        let blanks = [
            '\u{a0}',
            '\u{1680}',
            '\u{2000}',
            '\u{200a}',
            '\u{202f}',
            '\u{205f}',
            '\u{3000}',
            '\u{13430}',
            '\u{16fe4}',
            '\u{1d159}',
        ];
        for blank in blanks {
            assert!(
                !visible(&format!("a{blank}b")).contains(blank),
                "{:x}",
                u32::from(blank)
            );
        }
        assert_eq!(visible("a b\u{a0}c"), "a b\\u00a0c");
    }
}
