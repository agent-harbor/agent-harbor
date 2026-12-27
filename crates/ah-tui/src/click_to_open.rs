// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Click-to-open-file editor launch + placement logic
//! (Session-Viewer-UI-Extensions M5).
//!
//! This module holds the **pure**, terminal-agnostic pieces of the terminal
//! SessionViewer's click-to-open feature (see
//! `specs/Click-To-Open-File.md` §"Editor launching and placement"):
//!
//! - [`EditorPlacement`] — the `editor.placement` config value.
//! - [`default_open_command`] / [`build_open_command`] — assemble the editor
//!   command from the `editor.open-command` template (with `{file}` / `{line}` /
//!   `{col}` substitution), deriving a default from the `editor` program.
//! - [`resolve_open`] — decide, for a resolved [`LinkSpan`], whether the target
//!   opens through an **external multiplexer** (new pane / window / split), as an
//!   **in-viewer** view (`ah-mux-ah`, laid out by `session-viewer.file-open-split-mode`),
//!   or via a **disambiguation** popup (more than one candidate).
//!
//! The decision is consumed by [`crate::switchable::SwitchableSession`] on click
//! and reused by `ah-cli`'s `editor_mux` dispatch, so the command assembly lives
//! in one place.

use ah_domain_types::SplitMode;
use ah_mux_core::SplitDirection;
use ah_rest_api_contract::{LinkSpan, LinkTarget};

/// Where the editor opens (the `editor.placement` config value).
///
/// Applies **under an external multiplexer**; the in-viewer path is governed by
/// `session-viewer.file-open-split-mode` instead (see [`resolve_open`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorPlacement {
    /// Hand the file to an already-running editor (via the remote form of the
    /// open command).
    Existing,
    /// Open the editor in a new multiplexer pane. Default under a multiplexer
    /// (spec §Configuration).
    #[default]
    NewPane,
    /// Open the editor in a new multiplexer window.
    NewWindow,
    /// Split the current pane horizontally (side by side).
    SplitHorizontal,
    /// Split the current pane vertically (top/bottom).
    SplitVertical,
}

impl EditorPlacement {
    /// Parse the kebab-case `editor.placement` config value.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "existing" => Some(EditorPlacement::Existing),
            "new-pane" => Some(EditorPlacement::NewPane),
            "new-window" => Some(EditorPlacement::NewWindow),
            "split-horizontal" => Some(EditorPlacement::SplitHorizontal),
            "split-vertical" => Some(EditorPlacement::SplitVertical),
            _ => None,
        }
    }

    /// The split direction this placement implies when dispatched to a
    /// multiplexer as a pane split (new-pane defaults to auto).
    pub fn split_direction(self) -> Option<SplitDirection> {
        match self {
            EditorPlacement::SplitHorizontal => Some(SplitDirection::Horizontal),
            EditorPlacement::SplitVertical => Some(SplitDirection::Vertical),
            EditorPlacement::NewPane => Some(SplitDirection::Auto),
            EditorPlacement::NewWindow | EditorPlacement::Existing => None,
        }
    }

    /// Whether this placement opens a new top-level window rather than a split.
    pub fn is_new_window(self) -> bool {
        matches!(self, EditorPlacement::NewWindow)
    }
}

/// Derive a default `editor.open-command` template from the `editor` program
/// name, honoring each editor's line/column syntax (spec §Command template).
pub fn default_open_command(editor: &str) -> String {
    let prog = editor.trim();
    let base = prog.rsplit(['/', '\\']).next().unwrap_or(prog);
    match base {
        "" => "{file}".to_string(),
        "code" | "code-insiders" | "codium" | "cursor" => {
            format!("{prog} -g {{file}}:{{line}}:{{col}}")
        }
        "emacs" | "emacsclient" => format!("{prog} +{{line}}:{{col}} {{file}}"),
        "hx" | "helix" => format!("{prog} {{file}}:{{line}}:{{col}}"),
        // Vim and Neovim document `--` as "only file names after this".
        "vim" | "nvim" => format!("{prog} +{{line}} -- {{file}}"),
        // vi / nano and other `+line file` style editors.
        _ => format!("{prog} +{{line}} {{file}}"),
    }
}

/// Substitute `{file}`, `{line}`, `{col}` into a command template and split it
/// into argv.
///
/// When `line` / `col` are absent, any argument that *only* carries the missing
/// location (e.g. a bare `+{line}` word, or a trailing `:{line}:{col}` on the
/// file argument) is trimmed so the resulting command stays well-formed:
///
/// - `nvim +{line} {file}` with no line  → `["nvim", "./src/foo.rs"]`
/// - `code -g {file}:{line}:{col}` line 3 → `["code", "-g", "./src/foo.rs:3"]`
///   (col dropped when absent).
///
/// `{file}` always expands to a file operand: a relative path is
/// passed as `./<path>` (see [`file_operand`]), so no file name can be read by
/// the editor as an option or a `+command`, whatever the template. The path is
/// inserted after the location placeholders are expanded and trimmed, so it is
/// passed through unchanged.
pub fn build_open_command(
    template: &str,
    file: &str,
    line: Option<u32>,
    col: Option<u32>,
) -> Vec<String> {
    let Ok(words) = shell_words::split(template) else {
        return Vec::new();
    };
    let file = file_operand(file);
    let mut argv = Vec::new();
    for word in &words {
        if let Some(rendered) = render_word(word, &file, line, col) {
            if !rendered.is_empty() {
                argv.push(rendered);
            }
        }
    }
    argv
}

/// The editor operand for a workspace path: an absolute path, or one already
/// starting with `./` or `../`, unchanged; any other path prefixed with `./`.
pub fn file_operand(file: &str) -> String {
    let path = std::path::Path::new(file);
    let explicit = ["./", "../", ".\\", "..\\"].iter().any(|prefix| file.starts_with(prefix));
    let drive = matches!(
        path.components().next(),
        Some(std::path::Component::Prefix(_))
    );
    if file.is_empty() || path.is_absolute() || path.has_root() || drive || explicit {
        file.to_string()
    } else {
        format!("./{file}")
    }
}

/// Render a single template word. Returns `None` when the word should be dropped
/// entirely (it carried only an absent location).
fn render_word(word: &str, file: &str, line: Option<u32>, col: Option<u32>) -> Option<String> {
    let has_file = word.contains("{file}");
    let has_line = word.contains("{line}");
    let has_col = word.contains("{col}");

    // A word that is purely a location placeholder (e.g. `+{line}`) is dropped
    // when its location is absent.
    if !has_file {
        if has_line && line.is_none() {
            return None;
        }
        if has_col && col.is_none() {
            return None;
        }
    }

    let mut out = word.to_string();

    // For a combined `{file}:{line}:{col}` form, trim trailing location segments
    // that are absent rather than leaving a dangling `:`.
    match (line, col) {
        (Some(l), Some(c)) => {
            out = out.replace("{line}", &l.to_string());
            out = out.replace("{col}", &c.to_string());
        }
        (Some(l), None) => {
            out = out.replace("{line}", &l.to_string());
            // Drop a trailing ":{col}" (and any bare "{col}").
            out = out.replace(":{col}", "");
            out = out.replace("{col}", "");
        }
        (None, _) => {
            // No line ⇒ drop ":{line}:{col}" / "+{line}" style suffixes.
            out = out.replace(":{line}:{col}", "");
            out = out.replace(":{line}", "");
            out = out.replace(":{col}", "");
            out = out.replace("{line}", "");
            out = out.replace("{col}", "");
        }
    }
    // Clean up any dangling trailing separators left by dropped locations, then
    // insert the file, so a name ending in `:` or `+`, or containing `{line}`,
    // reaches the editor as it is.
    let trimmed = out.trim_end_matches([':', '+']);
    Some(trimmed.replace("{file}", file))
}

/// Whether `backend` names an **external** multiplexer (anything other than the
/// built-in `ah` / empty). Under an external mux the editor opens through it
/// (spec §Editor launching); otherwise the file opens in-viewer.
pub fn is_external_backend(backend: &str) -> bool {
    let b = backend.trim();
    !b.is_empty() && !b.eq_ignore_ascii_case("ah")
}

/// The concrete open decision for a resolved link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenAction {
    /// Open through an external multiplexer (new pane / window / split).
    ExternalMux {
        /// The multiplexer backend name (`tmux`, `zellij`, …).
        backend: String,
        /// Requested placement.
        placement: EditorPlacement,
        /// The assembled editor command (argv).
        command: Vec<String>,
        /// Target workspace-relative path.
        path: String,
    },
    /// Open as an in-viewer `ah-mux-ah` view laid out by
    /// `session-viewer.file-open-split-mode`.
    InViewer {
        /// Target workspace-relative path.
        path: String,
        /// Optional 1-based line.
        line: Option<u32>,
        /// Optional 1-based column.
        col: Option<u32>,
        /// Layout (`none` = full-screen, else split).
        split_mode: SplitMode,
    },
    /// More than one candidate — the client shows a disambiguation popup.
    Disambiguate {
        /// The ranked candidate targets.
        targets: Vec<LinkTarget>,
    },
}

/// Parameters shared by the open decision, gathered from config + session state.
#[derive(Debug, Clone)]
pub struct OpenContext {
    /// Outer/new-pane multiplexer backend (`ah_mux::select_backend`).
    pub backend: String,
    /// `editor.placement`.
    pub placement: EditorPlacement,
    /// `session-viewer.file-open-split-mode`.
    pub split_mode: SplitMode,
    /// `editor.open-command` template (empty ⇒ derive from `editor`).
    pub open_command: String,
    /// `editor` program name.
    pub editor: String,
}

impl OpenContext {
    /// The effective open-command template (explicit override or derived).
    pub fn effective_template(&self) -> String {
        if self.open_command.trim().is_empty() {
            default_open_command(&self.editor)
        } else {
            self.open_command.clone()
        }
    }
}

/// Decide how to open a resolved [`LinkSpan`] under the given context.
///
/// Zero-target spans never reach here (they are not links). A span with more
/// than one target yields [`OpenAction::Disambiguate`]; a single-target span
/// opens through the external mux or in-viewer per the context.
pub fn resolve_open(ctx: &OpenContext, span: &LinkSpan) -> OpenAction {
    if span.targets.len() > 1 {
        return OpenAction::Disambiguate {
            targets: span.targets.clone(),
        };
    }
    match span.targets.first() {
        Some(target) => open_action_for_target(ctx, target),
        None => OpenAction::Disambiguate {
            targets: Vec::new(),
        },
    }
}

/// The single-target open decision (used directly after a disambiguation
/// selection, and by [`resolve_open`] for unique spans).
pub fn open_action_for_target(ctx: &OpenContext, target: &LinkTarget) -> OpenAction {
    let path = target.path_str();
    let line = target.line_opt();
    let col = target.col_opt();
    if is_external_backend(&ctx.backend) {
        let command = build_open_command(&ctx.effective_template(), &path, line, col);
        OpenAction::ExternalMux {
            backend: ctx.backend.clone(),
            placement: ctx.placement,
            command,
            path,
        }
    } else {
        OpenAction::InViewer {
            path,
            line,
            col,
            split_mode: ctx.split_mode,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_parses_kebab() {
        assert_eq!(
            EditorPlacement::parse("new-pane"),
            Some(EditorPlacement::NewPane)
        );
        assert_eq!(
            EditorPlacement::parse("split-vertical"),
            Some(EditorPlacement::SplitVertical)
        );
        assert_eq!(EditorPlacement::parse("bogus"), None);
    }

    #[test]
    fn default_command_per_editor() {
        assert_eq!(default_open_command("nvim"), "nvim +{line} -- {file}");
        assert_eq!(
            default_open_command("/usr/bin/vim"),
            "/usr/bin/vim +{line} -- {file}"
        );
        assert_eq!(default_open_command("nano"), "nano +{line} {file}");
        assert_eq!(default_open_command("code"), "code -g {file}:{line}:{col}");
        assert_eq!(
            default_open_command("emacsclient"),
            "emacsclient +{line}:{col} {file}"
        );
    }

    #[test]
    fn build_substitutes_and_trims_absent_locations() {
        assert_eq!(
            build_open_command("nvim +{line} {file}", "src/foo.rs", Some(12), None),
            vec!["nvim", "+12", "./src/foo.rs"]
        );
        assert_eq!(
            build_open_command("nvim +{line} {file}", "src/foo.rs", None, None),
            vec!["nvim", "./src/foo.rs"]
        );
        assert_eq!(
            build_open_command("code -g {file}:{line}:{col}", "a/b.rs", Some(3), Some(7)),
            vec!["code", "-g", "./a/b.rs:3:7"]
        );
        assert_eq!(
            build_open_command("code -g {file}:{line}:{col}", "a/b.rs", Some(3), None),
            vec!["code", "-g", "./a/b.rs:3"]
        );
        assert_eq!(
            build_open_command("code -g {file}:{line}:{col}", "a/b.rs", None, None),
            vec!["code", "-g", "./a/b.rs"]
        );
    }

    #[test]
    fn build_preserves_quoted_argv_and_rejects_malformed_templates() {
        assert_eq!(
            build_open_command(
                "sh -c 'cat \"$1\"; cat' sh {file}",
                "notes with spaces.txt",
                None,
                None,
            ),
            vec![
                "sh",
                "-c",
                "cat \"$1\"; cat",
                "sh",
                "./notes with spaces.txt",
            ]
        );
        assert!(build_open_command("editor '{file}", "notes.txt", None, None).is_empty());
    }

    /// Editor paths are always passed as file operands.
    #[test]
    fn file_operand_prefixes_relative_paths_only() {
        assert_eq!(file_operand("-x"), "./-x");
        assert_eq!(file_operand("+!touch X"), "./+!touch X");
        assert_eq!(file_operand("src/foo.rs"), "./src/foo.rs");
        assert_eq!(file_operand(".hidden"), "./.hidden");
        assert_eq!(file_operand("./a.rs"), "./a.rs");
        assert_eq!(file_operand("../a.rs"), "../a.rs");
        #[cfg(unix)]
        assert_eq!(file_operand("/abs/-x"), "/abs/-x");
        #[cfg(windows)]
        assert_eq!(file_operand("C:\\w\\-x"), "C:\\w\\-x");
    }

    /// Every template, default or configured, receives the file as an
    /// operand, and the file name is inserted unchanged.
    #[test]
    fn build_passes_file_names_as_operands() {
        assert_eq!(
            build_open_command(&default_open_command("nvim"), "+!touch X", Some(7), None),
            vec!["nvim", "+7", "--", "./+!touch X"]
        );
        assert_eq!(
            build_open_command(&default_open_command("vim"), "-x", None, None),
            vec!["vim", "--", "./-x"]
        );
        assert_eq!(
            build_open_command("myedit {file}", "-x", None, None),
            vec!["myedit", "./-x"]
        );
        assert_eq!(
            build_open_command(
                &default_open_command("emacsclient"),
                "+!touch X",
                Some(2),
                Some(5)
            ),
            vec!["emacsclient", "+2:5", "./+!touch X"]
        );
        assert_eq!(
            build_open_command(&default_open_command("hx"), "-x", None, None),
            vec!["hx", "./-x"]
        );
        // A trailing `:` or `+`, or a placeholder spelled in the name, is kept.
        assert_eq!(
            build_open_command("nvim +{line} {file}", "foo:", None, None),
            vec!["nvim", "./foo:"]
        );
        assert_eq!(
            build_open_command("code -g {file}:{line}:{col}", "c++", None, None),
            vec!["code", "-g", "./c++"]
        );
        assert_eq!(
            build_open_command("nvim +{line} {file}", "{line}.rs", Some(9), None),
            vec!["nvim", "+9", "./{line}.rs"]
        );
    }
}
