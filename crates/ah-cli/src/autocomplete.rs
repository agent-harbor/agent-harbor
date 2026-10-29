// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah autocomplete` — prompt-text completion for thin editor clients.
//!
//! The TUI dashboard's prompt textarea opens an inline completion menu on `/`,
//! `~` and `@` (see
//! `crates/ah-tui/src/view_model/autocomplete/mod.rs::Trigger`). The Emacs and
//! Vim task-prompt modes must offer the *same* vocabulary, which means they
//! cannot carry their own idea of where a token starts or what `/` means.
//!
//! This command is that shared surface. It answers two questions in one call:
//!
//! 1. **Is a completion active, and what text would it replace?** Given the
//!    prompt line and a cursor byte offset, it reproduces the dashboard's token
//!    rules — triggers are recognized only at a token start, where a token
//!    boundary is whitespace, `"` or `'`.
//! 2. **What are the candidates?** `/` and `~` complete filesystem paths
//!    through [`ah_core::autocomplete::complete_filesystem_paths`], the same
//!    function the REST autocomplete endpoint uses. `@` fuzzy-matches
//!    VCS-tracked workspace files with the dashboard's nucleo configuration and
//!    basename bonus.
//!
//! `replacement` always re-includes the trigger character, because a client
//! replaces the whole token (trigger included) — exactly what the dashboard's
//! `commit_selection` does.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use std::path::{Path, PathBuf};

use ah_repo::VcsRepo;
use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use futures_util::StreamExt;
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{AtomKind, CaseMatching, Normalization, Pattern},
};
use serde::Serialize;

/// Default number of candidates returned, matching the dashboard's
/// `FILE_LOOKUP_RESULTS`.
const DEFAULT_LIMIT: usize = 25;

/// Bonus added to a basename match, matching the dashboard's
/// `FILE_LOOKUP_BASENAME_BONUS`.
const BASENAME_BONUS: u32 = 32;

/// A completion trigger symbol.
///
/// These mirror `ah_tui::view_model::autocomplete::Trigger`, minus the backtick
/// command palette: that is a dashboard-only surface and is deliberately not
/// offered to editor prompt modes.
#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
pub enum Trigger {
    /// `/` — absolute filesystem paths.
    Slash,
    /// `~` — paths under the user's home directory.
    Tilde,
    /// `@` — VCS-tracked workspace files.
    At,
}

impl Trigger {
    /// The trigger's literal character.
    ///
    /// Part of the contract: a client replaces the token starting at this
    /// character, and every `replacement` begins with it.
    pub fn as_char(self) -> char {
        match self {
            Trigger::Slash => '/',
            Trigger::Tilde => '~',
            Trigger::At => '@',
        }
    }

    fn from_char(ch: char) -> Option<Self> {
        match ch {
            '/' => Some(Trigger::Slash),
            '~' => Some(Trigger::Tilde),
            '@' => Some(Trigger::At),
            _ => None,
        }
    }

    fn wire_name(self) -> &'static str {
        match self {
            Trigger::Slash => "slash",
            Trigger::Tilde => "tilde",
            Trigger::At => "at",
        }
    }

    /// Whether this trigger offers candidates for an empty needle.
    ///
    /// The dashboard shows path suggestions as soon as `/` or `~` is typed, but
    /// requires at least one character after `@`.
    fn allows_empty_needle(self) -> bool {
        matches!(self, Trigger::Slash | Trigger::Tilde)
    }
}

#[derive(Debug, Clone, Args)]
pub struct AutocompleteArgs {
    /// Prompt line to tokenize. The trigger and needle are derived from the
    /// text before `--cursor`, using the dashboard's token rules.
    #[arg(long, conflicts_with_all = ["trigger", "needle"])]
    pub line: Option<String>,

    /// Cursor position within `--line`, as a byte offset. Defaults to the end
    /// of the line.
    #[arg(long, requires = "line")]
    pub cursor: Option<usize>,

    /// Trigger symbol, when the client has already tokenized the line itself.
    #[arg(long, value_enum, requires = "needle")]
    pub trigger: Option<Trigger>,

    /// Text typed after the trigger symbol, excluding the symbol itself.
    #[arg(long, requires = "trigger")]
    pub needle: Option<String>,

    /// Directory to resolve workspace files against. Defaults to the current
    /// directory; editor integrations pass `$AH_PROMPT_WORKSPACE`, because the
    /// prompt scratch file itself lives in the temp directory.
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Maximum number of candidates to return.
    #[arg(long, default_value_t = DEFAULT_LIMIT)]
    pub limit: usize,
}

/// One completion candidate.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Candidate {
    /// What a menu shows.
    pub label: String,
    /// What replaces the whole token, trigger character included.
    pub replacement: String,
    /// `file`, `directory`, or `workspace-file`.
    pub kind: String,
    /// Ordering score; higher sorts first.
    pub score: u32,
}

/// The full answer to one completion request.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Completion {
    /// Active trigger, or `null` when no completion applies at the cursor.
    pub trigger: Option<&'static str>,
    /// Text typed after the trigger.
    pub needle: String,
    /// Byte offset of the trigger character within `--line`, or `null` when the
    /// request was made in `--trigger`/`--needle` form.
    pub token_start: Option<usize>,
    /// Byte offset just past the needle (the cursor), or `null` as above.
    pub token_end: Option<usize>,
    /// Candidates, best first.
    pub items: Vec<Candidate>,
}

impl Completion {
    fn inactive() -> Self {
        Self {
            trigger: None,
            needle: String::new(),
            token_start: None,
            token_end: None,
            items: Vec::new(),
        }
    }
}

/// A trigger plus the span of line text it governs.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub trigger: Trigger,
    pub needle: String,
    /// Byte offset of the trigger character.
    pub start: usize,
    /// Byte offset just past the needle.
    pub end: usize,
}

/// A token boundary.
///
/// Mirrors `ah_tui::view_model::autocomplete::is_token_boundary`: quotes count
/// as boundaries so that `"/usr` and `'~/x` still complete.
fn is_token_boundary(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '"' | '\'')
}

/// Find the active trigger token in `line` at byte offset `cursor`.
///
/// Returns `None` unless the token containing the cursor *begins* with a
/// trigger character and that character is itself at a token boundary. This is
/// what keeps `src/lib.rs` and `user@example.com` literal: the dashboard does
/// not switch providers mid-token, and neither do we.
pub fn extract_token(line: &str, cursor: usize) -> Option<Token> {
    let cursor = cursor.min(line.len());
    if !line.is_char_boundary(cursor) {
        return None;
    }
    // Only the cursor's own row matters; a client that sends a whole buffer
    // would otherwise match a trigger from an earlier line.
    let row_start = line[..cursor].rfind('\n').map_or(0, |idx| idx + 1);
    let prefix = &line[row_start..cursor];

    let mut token_start = prefix.len();
    let mut preceding = None;
    for (idx, ch) in prefix.char_indices().rev() {
        if is_token_boundary(ch) {
            preceding = Some(ch);
            break;
        }
        token_start = idx;
    }

    // `token_start == prefix.len()` means the cursor sits on a boundary, so
    // there is no token to complete.
    let token = &prefix[token_start..];
    let mut chars = token.chars();
    let trigger = Trigger::from_char(chars.next()?)?;
    if preceding.is_some_and(|ch| !is_token_boundary(ch)) {
        return None;
    }

    let needle = chars.as_str().to_string();
    Some(Token {
        trigger,
        needle,
        start: row_start + token_start,
        end: cursor,
    })
}

/// Produce candidates for `trigger` and `needle`.
pub async fn candidates(
    trigger: Trigger,
    needle: &str,
    workspace: &Path,
    limit: usize,
) -> Result<Vec<Candidate>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    if needle.is_empty() && !trigger.allows_empty_needle() {
        return Ok(Vec::new());
    }

    match trigger {
        Trigger::Slash | Trigger::Tilde => Ok(path_candidates(trigger, needle, limit)),
        Trigger::At => workspace_file_candidates(needle, workspace, limit).await,
    }
}

fn path_candidates(trigger: Trigger, needle: &str, limit: usize) -> Vec<Candidate> {
    // `//` is an invalid token in the dashboard's UX, and completing it as the
    // filesystem root would be a different answer from the one the dashboard
    // gives. Keep the two surfaces identical.
    if trigger == Trigger::Slash && needle.starts_with('/') {
        return Vec::new();
    }

    let query = match trigger {
        Trigger::Tilde => format!("~{needle}"),
        _ => needle.to_string(),
    };

    let home = std::env::var_os("HOME").map(PathBuf::from);
    ah_core::autocomplete::complete_filesystem_paths(&query, None, false, limit)
        .into_iter()
        .filter_map(|entry| {
            // `complete_filesystem_paths` always returns an expanded absolute
            // path. For `~` the dashboard shows and inserts the tilde form, so
            // fold the home prefix back in.
            let replacement = if trigger == Trigger::Tilde {
                let home = home.as_deref()?.to_string_lossy().replace('\\', "/");
                let rest = entry.path.strip_prefix(home.trim_end_matches('/'))?;
                format!("~{rest}")
            } else {
                entry.path.clone()
            };
            Some(Candidate {
                label: replacement.clone(),
                kind: entry.entry_type.clone(),
                score: (entry.relevance_score * 100.0) as u32,
                replacement,
            })
        })
        .collect()
}

/// Normalize a path or query the way the dashboard's file index does.
fn normalize(value: &str) -> String {
    value.replace('\\', "/").to_lowercase()
}

async fn workspace_file_candidates(
    needle: &str,
    workspace: &Path,
    limit: usize,
) -> Result<Vec<Candidate>> {
    let repo = match VcsRepo::new(workspace) {
        Ok(repo) => repo,
        // Outside a repository there is nothing to offer, which is also what
        // the dashboard does (`EmptyWorkspaceFilesEnumerator`).
        Err(_) => return Ok(Vec::new()),
    };

    let mut stream = repo
        .stream_tracked_files()
        .await
        .with_context(|| format!("failed to list tracked files in {}", repo.root().display()))?;
    let mut paths = Vec::new();
    while let Some(entry) = stream.next().await {
        if let Ok(path) = entry {
            paths.push(path);
        }
    }

    let query = normalize(needle);
    let pattern = Pattern::new(
        &query,
        CaseMatching::Ignore,
        Normalization::Smart,
        AtomKind::Fuzzy,
    );
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buf = Vec::new();

    let mut scored: Vec<Candidate> = paths
        .into_iter()
        .filter_map(|path| {
            let normalized = normalize(&path);
            let full = pattern.score(Utf32Str::new(&normalized, &mut buf), &mut matcher)?;
            let basename = normalized.rsplit('/').next().unwrap_or(&normalized).to_string();
            let base = pattern
                .score(Utf32Str::new(&basename, &mut buf), &mut matcher)
                .map(|score| score + BASENAME_BONUS)
                .unwrap_or(0);
            Some(Candidate {
                replacement: format!("@{path}"),
                label: path,
                kind: "workspace-file".to_string(),
                score: full.max(base),
            })
        })
        .collect();

    scored.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.label.len().cmp(&b.label.len()))
            .then_with(|| a.label.cmp(&b.label))
    });
    scored.truncate(limit);
    Ok(scored)
}

/// Resolve the request into a [`Completion`].
pub async fn resolve(args: &AutocompleteArgs) -> Result<Completion> {
    let workspace = match &args.cwd {
        Some(cwd) => cwd.clone(),
        None => std::env::current_dir().context("failed to resolve the current directory")?,
    };

    if let (Some(trigger), Some(needle)) = (args.trigger, args.needle.as_deref()) {
        return Ok(Completion {
            trigger: Some(trigger.wire_name()),
            needle: needle.to_string(),
            token_start: None,
            token_end: None,
            items: candidates(trigger, needle, &workspace, args.limit).await?,
        });
    }

    let Some(line) = args.line.as_deref() else {
        bail!("one of --line or --trigger with --needle is required");
    };
    let cursor = args.cursor.unwrap_or(line.len());
    let Some(token) = extract_token(line, cursor) else {
        return Ok(Completion::inactive());
    };

    Ok(Completion {
        trigger: Some(token.trigger.wire_name()),
        needle: token.needle.clone(),
        token_start: Some(token.start),
        token_end: Some(token.end),
        items: candidates(token.trigger, &token.needle, &workspace, args.limit).await?,
    })
}

/// Entry point for `ah autocomplete`.
///
/// `json` comes from the global `--json` flag. The plain-text form prints one
/// `replacement` per line so that a client without a JSON parser (notably a
/// Vim 9 `omnifunc`) can still consume it.
pub async fn run(args: &AutocompleteArgs, json: bool) -> Result<()> {
    let completion = resolve(args).await?;
    if json {
        println!("{}", serde_json::to_string(&completion)?);
    } else {
        for item in &completion.items {
            println!("{}", item.replacement);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(line: &str) -> Option<Token> {
        extract_token(line, line.len())
    }

    /// Triggers are recognized at a token start, which is the start of the row
    /// or just after whitespace or a quote.
    #[test]
    #[serial_test::parallel(env)]
    fn triggers_are_recognized_at_token_starts() {
        for (line, trigger, needle, start) in [
            ("@edi", Trigger::At, "edi", 0),
            ("fix @src/lib", Trigger::At, "src/lib", 4),
            ("/usr/lo", Trigger::Slash, "usr/lo", 0),
            ("see \"/etc/ho", Trigger::Slash, "etc/ho", 5),
            ("see '~/bin", Trigger::Tilde, "/bin", 5),
            ("read\n@src", Trigger::At, "src", 5),
            ("@", Trigger::At, "", 0),
        ] {
            let found = token(line).unwrap_or_else(|| panic!("no token in {line:?}"));
            assert_eq!(found.trigger, trigger, "trigger for {line:?}");
            assert_eq!(found.needle, needle, "needle for {line:?}");
            assert_eq!(found.start, start, "start for {line:?}");
            assert_eq!(found.end, line.len(), "end for {line:?}");
            assert_eq!(
                line[found.start..].chars().next(),
                Some(trigger.as_char()),
                "token must begin at the trigger char for {line:?}"
            );
        }
    }

    /// A trigger character in the middle of a token stays literal — the
    /// dashboard does not switch providers mid-token, so neither may we.
    #[test]
    #[serial_test::parallel(env)]
    fn triggers_mid_token_stay_literal() {
        for line in [
            "src/lib.rs",
            "user@example.com",
            "a~b",
            "@src/foo/bar", // `/` inside an `@` query is query text
            "",
            "plain text ",
            "trailing space @ ",
        ] {
            let found = token(line);
            match line {
                // `@src/foo/bar` IS an active `@` token whose needle contains slashes.
                "@src/foo/bar" => {
                    let found = found.expect("@ token");
                    assert_eq!(found.trigger, Trigger::At);
                    assert_eq!(found.needle, "src/foo/bar");
                }
                _ => assert!(found.is_none(), "{line:?} should not open a menu"),
            }
        }
    }

    /// The cursor, not the end of the line, bounds the needle.
    #[test]
    #[serial_test::parallel(env)]
    fn needle_stops_at_the_cursor() {
        let line = "@editor more text";
        let found = extract_token(line, 4).expect("token");
        assert_eq!(found.needle, "edi");
        assert_eq!(found.end, 4);
    }

    /// `@` needs at least one character; `/` and `~` do not.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn empty_needle_rules_match_the_dashboard() {
        #[cfg(unix)]
        let cwd = std::env::current_dir().expect("cwd");
        let repo = tracked_files_repo();
        assert!(
            candidates(Trigger::At, "", repo.path(), 5).await.expect("at").is_empty(),
            "@ with an empty needle must stay quiet"
        );
        // A bare `/` is the filesystem root only on Unix: Windows has a root
        // per drive, and `ah_core::autocomplete::completion_prefix` completes
        // only an absolute (drive-qualified) needle there.
        #[cfg(unix)]
        assert!(
            !candidates(Trigger::Slash, "", &cwd, 5).await.expect("slash").is_empty(),
            "/ with an empty needle must list the filesystem root"
        );
    }

    /// `//` is invalid in the dashboard's UX and must not silently complete to
    /// the filesystem root here.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn double_slash_yields_nothing() {
        let cwd = std::env::current_dir().expect("cwd");
        assert!(candidates(Trigger::Slash, "/", &cwd, 5).await.expect("slash").is_empty());
    }

    /// Path candidates insert the absolute path, with a trailing `/` marking a
    /// directory so a client can keep the menu open and descend.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn path_candidates_are_absolute_and_mark_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let nested = dir.path().join("nested-dir");
        std::fs::create_dir(&nested).expect("nested dir");
        std::fs::write(dir.path().join("nested-file.txt"), b"x").expect("nested file");

        let needle = dir.path().to_string_lossy().trim_start_matches('/').to_string();
        let items = candidates(Trigger::Slash, &format!("{needle}/nested-"), dir.path(), 10)
            .await
            .expect("candidates");

        let directory =
            items.iter().find(|item| item.kind == "directory").expect("directory candidate");
        // Absolute on the platform the test runs on: `/…` on Unix, `C:/…` on
        // Windows (the separators are always `/`).
        assert!(
            Path::new(&directory.replacement).is_absolute() && directory.replacement.ends_with('/'),
            "directory replacement should be absolute and end with `/`: {directory:?}"
        );
        let file = items.iter().find(|item| item.kind == "file").expect("file candidate");
        assert!(file.replacement.ends_with("nested-file.txt"), "{file:?}");
        assert!(!file.replacement.ends_with('/'), "{file:?}");
    }

    /// A Git repository of its own for the `@` tests, so they do not depend
    /// on the source tree they run from being a checkout (an exported tree
    /// has no `.git`). Two `editor.rs` files, and paths that hold every
    /// letter of `editor.rs` in order without being named that.
    fn tracked_files_repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().expect("tempdir");
        for path in [
            "crates/ah-core/src/editor.rs",
            "crates/ah-cli/src/editor.rs",
            "editors/notes.rs",
            "docs/editing/order_notes.rs",
            "src/edit/torrents.rs",
            "README.md",
        ] {
            let file = repo.path().join(path);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("create dirs");
            std::fs::write(&file, path).expect("write tracked file");
        }
        for args in [&["init", "-q"][..], &["add", "-A"][..]] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .expect("run git");
            assert!(status.success(), "git {args:?} failed");
        }
        repo
    }

    /// `@` replacements re-include the sigil, because a client replaces the
    /// whole token — the same contract the dashboard's `commit_selection` has.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn workspace_file_replacements_carry_the_at_sigil() {
        let fixture = tracked_files_repo();
        let repo = fixture.path().to_path_buf();
        let items = candidates(Trigger::At, "editor.rs", &repo, 25).await.expect("candidates");
        assert!(!items.is_empty(), "expected tracked-file matches");
        for item in &items {
            assert!(
                item.replacement.starts_with('@'),
                "replacement must start with `@`: {item:?}"
            );
            assert_eq!(item.replacement, format!("@{}", item.label));
            assert_eq!(item.kind, "workspace-file");
        }
        assert!(
            items.iter().any(|item| item.label.ends_with("/editor.rs")),
            "expected an editor.rs hit among {:?}",
            items.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
    }

    /// The basename bonus must actually bias ranking towards basename matches,
    /// which is what makes `@editor` find `crates/ah-core/src/editor.rs`
    /// instead of some long path that merely contains those letters.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn basename_matches_outrank_incidental_path_matches() {
        let fixture = tracked_files_repo();
        let items = candidates(Trigger::At, "editor.rs", fixture.path(), 5)
            .await
            .expect("candidates");
        assert!(
            items.iter().any(|item| !item.label.ends_with("editor.rs")),
            "the fixture's incidental paths must match too, or ranking is untested: {items:?}"
        );
        for top in &items[..2] {
            assert!(
                top.label.ends_with("/editor.rs"),
                "the top hits should be the basename matches, got {items:?}"
            );
        }
    }

    /// Outside a repository `@` yields nothing rather than failing.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn at_completion_outside_a_repository_is_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let items = candidates(Trigger::At, "anything", dir.path(), 10).await.expect("candidates");
        assert!(items.is_empty(), "{items:?}");
    }

    /// The `--line`/`--cursor` form reports the span a client must replace.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn resolve_reports_the_replaceable_span() {
        let fixture = tracked_files_repo();
        let args = AutocompleteArgs {
            line: Some("please read @editor.rs".to_string()),
            cursor: None,
            trigger: None,
            needle: None,
            cwd: Some(fixture.path().to_path_buf()),
            limit: 5,
        };
        let completion = resolve(&args).await.expect("resolve");
        assert_eq!(completion.trigger, Some("at"));
        assert_eq!(completion.needle, "editor.rs");
        assert_eq!(completion.token_start, Some(12));
        assert_eq!(completion.token_end, Some(22));
        assert!(!completion.items.is_empty());
    }

    /// With no active trigger the command reports an inactive completion
    /// rather than an error, so a client can call it on every keystroke.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn resolve_is_inactive_without_a_trigger() {
        let args = AutocompleteArgs {
            line: Some("just some prose".to_string()),
            cursor: None,
            trigger: None,
            needle: None,
            cwd: Some(std::env::current_dir().expect("cwd")),
            limit: 5,
        };
        let completion = resolve(&args).await.expect("resolve");
        assert_eq!(completion, Completion::inactive());
    }

    /// The JSON wire shape is a contract with the editor integrations.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn json_shape_is_camel_case() {
        let completion = Completion {
            trigger: Some("at"),
            needle: "edi".to_string(),
            token_start: Some(4),
            token_end: Some(8),
            items: vec![Candidate {
                label: "src/editor.rs".to_string(),
                replacement: "@src/editor.rs".to_string(),
                kind: "workspace-file".to_string(),
                score: 170,
            }],
        };
        let json = serde_json::to_string(&completion).expect("json");
        assert_eq!(
            json,
            r#"{"trigger":"at","needle":"edi","tokenStart":4,"tokenEnd":8,"items":[{"label":"src/editor.rs","replacement":"@src/editor.rs","kind":"workspace-file","score":170}]}"#
        );
    }
}
