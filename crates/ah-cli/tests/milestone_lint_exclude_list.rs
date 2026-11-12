// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `milestone-lint` exclude list may only hold files that actually fail.
//!
//! `.pre-commit-config.yaml`'s `milestone-lint` hook carries an `exclude:`
//! list. Every entry on it is a file the hook does not check, so every entry is
//! a hole in the gate. The list has no self-correcting pressure: quarantining a
//! file is a one-line edit that makes a red hook green, and nothing ever
//! notices when the underlying problem is fixed. Left to itself it only grows —
//! it reached thirty-four entries that way, and by the time commit `ace997b49`
//! normalized sixty-two milestone files, thirty-three of those thirty-four
//! passed plain `ah lint` with zero errors.
//!
//! Measured against `ace997b49^` with the plain predicate the hook actually
//! runs, those sixty-two files carried 225 errors, 209 of them in the
//! thirty-three quarantined files — and every one of those 209 was protecting
//! nothing, because the hook skipped the files that contained them. Quote the
//! plain-lint figure and not the much larger `--check-tests` one when
//! describing this gate: conflating the two modes is the precise mistake this
//! test exists to prevent.
//!
//! These tests supply the missing pressure, in both directions:
//!
//!   * [`milestone_lint_exclude_list_holds_only_genuinely_failing_files`] —
//!     nothing is quarantined that would pass. Re-quarantining a file that has
//!     been fixed now fails the build.
//!   * [`every_milestone_file_the_hook_checks_passes_plain_ah_lint`] — the list
//!     is also COMPLETE. Without this, the hook could be green merely because
//!     something failing had been left off the list and never matched.
//!
//! # What "plain `ah lint`" means here
//!
//! The hook runs `ah lint <files>` with neither `--check-tests` nor
//! `--check-paths`, and gates on the exit code, which is non-zero on errors
//! only (warnings are informational). [`ah_cli::lint::plain_lint_errors`] is
//! that exact predicate, evaluated in-process so these tests do not need a
//! built `ah` binary.
//!
//! This also means a `:status: pending` verification entry cannot buy a file a
//! passing lint: the "`file:` is required for non-pending test pointers" rule
//! and the test-existence checks both sit behind `--check-tests`. Rewriting
//! every `pending` back to `passing` in the quarantined plans leaves their
//! plain-lint verdict unchanged.
//!
//! # Two kinds of exclusion
//!
//! [`CATEGORY_EXCLUSION_PREFIXES`] lists path prefixes the milestone-file spec
//! does not govern at all — e2e scenario inputs, which must stay free to take
//! malformed shapes on purpose. Those are exempt from the
//! "must genuinely fail" rule, so the set of them is pinned here instead:
//! widening it is a deliberate edit to this file, not a quiet edit to a regex.
//! Everything else on the exclude list is debt and must earn its place.

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;

/// Path prefixes that are excluded on category grounds rather than as debt.
///
/// Files under these prefixes are inputs to end-to-end scenarios, not plans
/// anybody executes. A scenario legitimately needs fixtures the linter would
/// reject — that is how error paths get exercised — so holding them to the
/// milestone-file spec would couple unrelated suites to it.
///
/// The exemption is forward-looking rather than currently load-bearing: as of
/// this writing all five tracked fixtures happen to pass plain `ah lint`. It is
/// kept because the fixtures' conformance is incidental — a scenario is free to
/// need a malformed one tomorrow — not because any of them needs it today.
///
/// Keep this list as short as it is. Every prefix here is an area the gate does
/// not cover, and the whole point of the surrounding tests is that such areas
/// are enumerated rather than accumulated.
const CATEGORY_EXCLUSION_PREFIXES: &[&str] = &["tests/unified-e2e/fixtures/"];

/// The id of the hook under test, as it appears in `.pre-commit-config.yaml`.
const HOOK_ID: &str = "milestone-lint";

/// prek applies this top-level `exclude:` to every hook, so the file set these
/// tests reason about has to honour it too.
const GLOBAL_EXCLUDE: &str = "^vendor/";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/ah-cli has a workspace root two levels up")
        .to_path_buf()
}

/// The `milestone-lint` hook's own entry in `.pre-commit-config.yaml`.
fn milestone_lint_hook(root: &Path) -> serde_yaml::Value {
    let config_path = root.join(".pre-commit-config.yaml");
    let raw = fs::read_to_string(&config_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", config_path.display()));
    let config: serde_yaml::Value =
        serde_yaml::from_str(&raw).expect(".pre-commit-config.yaml is valid YAML");

    config
        .get("repos")
        .and_then(|repos| repos.as_sequence())
        .expect("`repos:` is a sequence")
        .iter()
        .filter_map(|repo| repo.get("hooks").and_then(|hooks| hooks.as_sequence()))
        .flatten()
        .find(|hook| hook.get("id").and_then(|id| id.as_str()) == Some(HOOK_ID))
        .unwrap_or_else(|| panic!("`.pre-commit-config.yaml` no longer defines a `{HOOK_ID}` hook"))
        .clone()
}

/// The `files:` and `exclude:` patterns of the `milestone-lint` hook.
fn hook_patterns(root: &Path) -> (Regex, Regex) {
    let hook = milestone_lint_hook(root);

    let files = hook
        .get("files")
        .and_then(|f| f.as_str())
        .unwrap_or_else(|| panic!("the `{HOOK_ID}` hook must keep a `files:` pattern"));
    // A hook with no `exclude:` matches everything `files:` selects. That is
    // the goal state, not an error, so model it as a pattern that never
    // matches rather than demanding the key exist.
    let exclude = hook.get("exclude").and_then(|e| e.as_str()).unwrap_or("$^");

    (
        Regex::new(files).expect("the hook's `files:` pattern compiles"),
        Regex::new(exclude).expect("the hook's `exclude:` pattern compiles"),
    )
}

/// The hook's `exclude:` pattern exactly as written, or `None` when the hook
/// carries no `exclude:` key at all.
///
/// [`hook_patterns`] substitutes a never-matching regex for the missing key,
/// which is the right thing for the two coverage tests but erases the very
/// distinction [`every_exclude_alternative_still_matches_a_tracked_file`] needs:
/// "no exclusions" is the goal state, whereas "an exclusion that matches
/// nothing" is the rot being hunted.
fn hook_exclude_source(root: &Path) -> Option<String> {
    milestone_lint_hook(root)
        .get("exclude")
        .and_then(|e| e.as_str())
        .map(str::to_owned)
}

/// Every tracked path the hook's `files:` pattern selects, before `exclude:`.
///
/// Enumerated from the index rather than from a directory walk because that is
/// the set prek draws from: an untracked scratch file is not a gate hole.
fn candidate_files(root: &Path, files: &Regex) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .arg("ls-files")
        .reliable_output()
        .expect("run `git ls-files`; git is a prerequisite of this repository");
    assert!(
        output.status.success(),
        "`git ls-files` failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let global_exclude = Regex::new(GLOBAL_EXCLUDE).expect("the global exclude compiles");
    let mut paths: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .filter(|path| files.is_match(path) && !global_exclude.is_match(path))
        .collect();
    paths.sort();
    paths
}

fn is_category_exclusion(path: &str) -> bool {
    CATEGORY_EXCLUSION_PREFIXES.iter().any(|prefix| path.starts_with(prefix))
}

/// Write the long-form detail somewhere a reader can open it, and return a
/// pointer to it for the assertion message.
///
/// Per the repository's test guidelines the console stays short on failure;
/// the full per-file diagnostics go to a file.
fn log_detail(name: &str, detail: &str) -> String {
    let dir = std::env::var_os("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let log = dir.join(format!("{name}.log"));
    match fs::write(&log, detail) {
        Ok(()) => format!("full detail: {} ({} bytes)", log.display(), detail.len()),
        // A failure to write the log must not mask the failure being reported.
        Err(e) => format!("(could not write {}: {e})\n{detail}", log.display()),
    }
}

// ---------------------------------------------------------------------------
// Decomposing the `exclude:` pattern into the entries a reviewer sees
// ---------------------------------------------------------------------------
//
// The two coverage tests above reason only about files, so an entry naming a
// path that no longer exists is invisible to them: no candidate matches it, so
// nothing is ever linted on its behalf and nothing complains. That is not a
// hypothetical — the `AgentFS` -> `AgentHarborFS` rename moved 278 files, and
// re-adding the (now nonexistent)
// `specs/AgentFS/Windows-Interpose-Parity.milestones.org` to the list
// leaves all of them green.
//
// Catching it needs the list read as a *list* rather than as a predicate, so
// the helpers below take the pattern apart into its alternation branches. This
// is deliberately not a regex parser: it is a bracket-depth scanner that knows
// about escapes, character classes and groups, and it refuses (rather than
// guesses) on anything richer. Whatever it produces is then checked back
// against the real compiled regex in
// [`every_exclude_alternative_still_matches_a_tracked_file`], so a shape it
// mishandles fails loudly asking to be taught, instead of quietly under- or
// over-reporting.

/// Ceiling on the paths one branch may expand to.
///
/// A literal branch of `n` nested two-arm groups expands to `2^n` paths. Real
/// entries expand to one or two; anything past this is a pattern being used as
/// a generator, which is handled as an opaque [`Alternative::Pattern`] instead.
const MAX_EXPANSIONS: usize = 512;

/// Backslash escapes that still denote a literal character. `\d`, `\w`, `\b`
/// and friends are deliberately absent: they make a branch non-literal.
const ESCAPABLE_LITERALS: &str = r".^$|?*+()[]{}/-\";

/// One line-item of the `exclude:` list, as a reviewer of the YAML sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Alternative {
    /// A branch spelled out entirely in literals: a DEBT entry, naming exactly
    /// one path. Only produced for a fully anchored pattern, where "the branch
    /// matches" and "the path is exactly this" coincide.
    Literal(String),
    /// A branch carrying wildcards: a CATEGORY entry, selecting a subtree.
    /// Kept as regex source and re-anchored the way the original was.
    Pattern(String),
}

impl std::fmt::Display for Alternative {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Literal(path) => write!(f, "{path} (debt entry, names one file)"),
            Self::Pattern(src) => write!(f, "{src} (category entry, selects a subtree)"),
        }
    }
}

/// The `exclude:` pattern taken apart, with the anchoring it was written with.
struct ExcludeDecomposition {
    alternatives: Vec<Alternative>,
    /// `"^"` when the source pattern was start-anchored, else `""`.
    prefix_anchor: &'static str,
    /// `"$"` when the source pattern was end-anchored, else `""`.
    suffix_anchor: &'static str,
}

impl ExcludeDecomposition {
    /// Does `alternative` — and nothing else on the list — cover `path`?
    fn matches(&self, alternative: &Alternative, path: &str) -> bool {
        match alternative {
            // Exactness is sound only because `Literal` is produced solely for
            // a `^...$` pattern; see [`decompose_exclude`].
            Alternative::Literal(literal) => literal == path,
            Alternative::Pattern(src) => {
                let anchored = format!("{}(?:{src}){}", self.prefix_anchor, self.suffix_anchor);
                Regex::new(&anchored)
                    .unwrap_or_else(|e| panic!("re-anchoring the branch `{src}` compiles: {e}"))
                    .is_match(path)
            }
        }
    }
}

/// Index of the `)` that closes the `(` at `open`, honouring escapes, nested
/// groups and character classes. `None` when the group is unbalanced.
fn matching_paren(chars: &[char], open: usize) -> Option<usize> {
    debug_assert_eq!(chars.get(open), Some(&'('));
    let mut depth = 0usize;
    let mut in_class = false;
    let mut i = open;
    while i < chars.len() {
        match chars[i] {
            // Skip whatever the backslash escapes; it is never structural.
            '\\' => i += 1,
            '[' if !in_class => {
                in_class = true;
                // A `]` immediately after `[` or `[^` is a literal, not the
                // class terminator.
                if chars.get(i + 1) == Some(&'^') {
                    i += 1;
                }
                if chars.get(i + 1) == Some(&']') {
                    i += 1;
                }
            }
            ']' if in_class => in_class = false,
            '(' if !in_class => depth += 1,
            ')' if !in_class => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Split on the `|` characters sitting at group depth zero.
///
/// `\|` and a `|` inside `[...]` or inside a group do not delimit — the last of
/// those is the nested-group shape the live pattern uses, where
/// `(milestones|plan)` is a filename suffix rather than two list entries.
fn split_top_level_alternation(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut in_class = false;
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '[' if !in_class => {
                in_class = true;
                if chars.get(i + 1) == Some(&'^') {
                    i += 1;
                }
                if chars.get(i + 1) == Some(&']') {
                    i += 1;
                }
            }
            ']' if in_class => in_class = false,
            '(' if !in_class => depth += 1,
            ')' if !in_class => depth = depth.saturating_sub(1),
            '|' if !in_class && depth == 0 => {
                parts.push(chars[start..i].iter().collect());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(chars[start..].iter().collect());
    parts
}

/// Does `s` end in an odd number of backslashes (so a following metacharacter
/// is escaped rather than structural)?
fn ends_with_escape(s: &str) -> bool {
    s.chars().rev().take_while(|c| *c == '\\').count() % 2 == 1
}

/// Strip an outer group that wraps the *whole* pattern, repeatedly.
///
/// The live pattern is `(<branch>|<branch>)`, so without this the split below
/// would see one branch and learn nothing. `(a)(b)` is left alone: the first
/// group does not reach the end.
fn peel_outer_group(s: &str) -> String {
    let mut cur = s.to_owned();
    loop {
        let chars: Vec<char> = cur.chars().collect();
        if chars.first() != Some(&'(') {
            return cur;
        }
        let Some(close) = matching_paren(&chars, 0) else {
            return cur;
        };
        if close + 1 != chars.len() {
            return cur;
        }
        let inner: String = chars[1..close].iter().collect();
        cur = match inner.strip_prefix("?:") {
            Some(rest) => rest.to_owned(),
            // `(?i)`, `(?=...)`, `(?<name>...)`: not a plain group, leave it.
            None if inner.starts_with('?') => return cur,
            None => inner,
        };
    }
}

/// Expand a branch into every concrete path it can match.
///
/// `None` means the branch is not purely literal — it holds a wildcard, a
/// quantifier or a character class — and must be treated as an opaque pattern.
fn expand_literal_branch(branch: &str) -> Option<Vec<String>> {
    // Every path prefix built so far. A group multiplies this set by its arms,
    // which is what turns `specs/(A|B)` into two entries.
    let mut prefixes = vec![String::new()];
    let chars: Vec<char> = branch.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                let escaped = *chars.get(i + 1)?;
                if !ESCAPABLE_LITERALS.contains(escaped) {
                    return None;
                }
                for prefix in &mut prefixes {
                    prefix.push(escaped);
                }
                i += 2;
            }
            '(' => {
                let close = matching_paren(&chars, i)?;
                // A quantified group (`(a|b)?`) matches more than its arms.
                if matches!(chars.get(close + 1), Some('*' | '+' | '?' | '{')) {
                    return None;
                }
                let inner: String = chars[i + 1..close].iter().collect();
                let inner = match inner.strip_prefix("?:") {
                    Some(rest) => rest.to_owned(),
                    None if inner.starts_with('?') => return None,
                    None => inner,
                };
                let mut arms = Vec::new();
                for arm in split_top_level_alternation(&inner) {
                    arms.extend(expand_literal_branch(&arm)?);
                }
                if prefixes.len().checked_mul(arms.len())? > MAX_EXPANSIONS {
                    return None;
                }
                prefixes = prefixes
                    .iter()
                    .flat_map(|prefix| arms.iter().map(move |arm| format!("{prefix}{arm}")))
                    .collect();
                i = close + 1;
            }
            // Anything that can match more than itself, including a quantifier
            // applied to the literal just pushed.
            '.' | '*' | '+' | '?' | '[' | ']' | '{' | '}' | ')' | '|' | '^' | '$' => return None,
            c => {
                for prefix in &mut prefixes {
                    prefix.push(c);
                }
                i += 1;
            }
        }
    }
    Some(prefixes)
}

/// Take the `exclude:` pattern apart into the entries it is a list of.
fn decompose_exclude(pattern: &str) -> ExcludeDecomposition {
    let body = pattern.strip_prefix('^');
    let prefix_anchor = if body.is_some() { "^" } else { "" };
    let body = body.unwrap_or(pattern);

    let (body, suffix_anchor) = match body.strip_suffix('$') {
        Some(head) if !ends_with_escape(head) => (head, "$"),
        _ => (body, ""),
    };

    // Exact-path comparison is only equivalent to "this branch matches" when
    // both ends are pinned; otherwise the pattern searches, and every branch
    // has to stay a regex.
    let fully_anchored = prefix_anchor == "^" && suffix_anchor == "$";

    let alternatives = split_top_level_alternation(&peel_outer_group(body))
        .into_iter()
        .flat_map(|branch| match expand_literal_branch(&branch) {
            Some(paths) if fully_anchored => {
                paths.into_iter().map(Alternative::Literal).collect::<Vec<_>>()
            }
            _ => vec![Alternative::Pattern(branch)],
        })
        .collect();

    ExcludeDecomposition {
        alternatives,
        prefix_anchor,
        suffix_anchor,
    }
}

/// Nothing may sit on the exclude list that plain `ah lint` would accept.
///
/// A file that has been normalized must come off the list in the same change
/// that normalizes it, or the work protects nothing.
#[test]
fn milestone_lint_exclude_list_holds_only_genuinely_failing_files() {
    let root = repo_root();
    let (files, exclude) = hook_patterns(&root);
    let candidates = candidate_files(&root, &files);
    assert!(
        candidates.len() > 100,
        "expected the repository's milestone/plan files, found {} — has the hook's \
         `files:` pattern changed?",
        candidates.len()
    );

    let mut wrongly_excluded = Vec::new();
    let mut debt_entries = 0usize;

    for path in candidates.iter().filter(|path| exclude.is_match(path)) {
        if is_category_exclusion(path) {
            continue;
        }
        debt_entries += 1;
        let errors = ah_cli::lint::plain_lint_errors(&root.join(path))
            .unwrap_or_else(|e| panic!("lint {path}: {e}"));
        if errors.is_empty() {
            wrongly_excluded.push(path.clone());
        }
    }

    assert!(
        wrongly_excluded.is_empty(),
        "{} of the {} debt entries on the `{}` exclude list pass plain `ah lint` and \
         must be removed from `.pre-commit-config.yaml`:\n  {}",
        wrongly_excluded.len(),
        debt_entries,
        HOOK_ID,
        wrongly_excluded.join("\n  "),
    );
}

/// The exclude list is complete: everything the hook does check, passes.
///
/// Guards the other direction. A green hook proves nothing if a failing file
/// simply never reached it.
#[test]
fn every_milestone_file_the_hook_checks_passes_plain_ah_lint() {
    let root = repo_root();
    let (files, exclude) = hook_patterns(&root);
    let candidates = candidate_files(&root, &files);

    let mut failures = Vec::new();
    let mut checked = 0usize;

    for path in candidates.iter().filter(|path| !exclude.is_match(path)) {
        checked += 1;
        let errors = ah_cli::lint::plain_lint_errors(&root.join(path))
            .unwrap_or_else(|e| panic!("lint {path}: {e}"));
        if !errors.is_empty() {
            failures.push(format!("{path}\n    {}", errors.join("\n    ")));
        }
    }

    assert!(
        checked > 100,
        "the `{HOOK_ID}` hook should be checking the bulk of this repository's \
         milestone files; it checks only {checked} of {}",
        candidates.len()
    );

    let detail = log_detail("milestone_lint_exclude_list_failures", &failures.join("\n"));
    assert!(
        failures.is_empty(),
        "{} of the {} milestone/plan files the `{}` hook checks fail plain `ah lint`. \
         Fix them, or quarantine them on the exclude list with a comment naming the \
         errors. {}",
        failures.len(),
        checked,
        HOOK_ID,
        detail,
    );
}

/// The pattern decomposition splits where a reviewer would, and nowhere else.
///
/// [`every_exclude_alternative_still_matches_a_tracked_file`] is only as honest
/// as this split. Two ways to get it wrong, and both are silent against the
/// live list:
///
///   * Split too little — miss the nested `specs/(A|B)` shape and a dead
///     `B` hides behind a live `A`, which is the bug the whole test exists for.
///   * Split too much — expand the `(milestones|plan)` filename suffix and the
///     `.plan.org` half is reported dead, because this repository happens to
///     track only `.milestones.org` fixtures. That is a false positive on the
///     live list, which blocks every commit.
///
/// The difference between those two groups is not where they sit but what they
/// are: a branch containing `.*` is a subtree pattern whose inner alternation
/// is part of one filename, whereas a branch of pure literals is a list of
/// paths. So a branch expands into separate entries exactly when it is literal.
/// These cases pin that, plus the scanning the shape demands — escaped
/// delimiters, character classes, quantifiers and anchoring.
#[test]
fn exclude_decomposition_splits_entries_but_not_filenames() {
    let alternatives = |pattern: &str| decompose_exclude(pattern).alternatives;
    let literal = |path: &str| Alternative::Literal(path.to_owned());
    let pattern = |src: &str| Alternative::Pattern(src.to_owned());

    // The live shape: one category branch (kept whole, `(milestones|plan)` is
    // one filename) and one debt branch behind a shared `milestones/` prefix.
    assert_eq!(
        alternatives(
            r"^(tests/unified-e2e/fixtures/.*\.(milestones|plan)\.org|milestones/(Managed-Agent-Sandbox-Executor\.plan\.org))$"
        ),
        vec![
            pattern(r"tests/unified-e2e/fixtures/.*\.(milestones|plan)\.org"),
            literal("milestones/Managed-Agent-Sandbox-Executor.plan.org"),
        ],
    );

    // A second debt entry added the way the shared prefix invites: inside the
    // nested group, where a naive top-level `split('|')` would never see it.
    assert_eq!(
        alternatives(r"^(specs/(A\.plan\.org|B/C\.milestones\.org))$"),
        vec![
            literal("specs/A.plan.org"),
            literal("specs/B/C.milestones.org")
        ],
    );

    // Two literal groups in one branch multiply out; each result is a real path
    // somebody could have renamed, so each is checked separately.
    assert_eq!(
        alternatives(r"^(a|b)/(c|d)\.plan\.org$"),
        vec![
            literal("a/c.plan.org"),
            literal("a/d.plan.org"),
            literal("b/c.plan.org"),
            literal("b/d.plan.org"),
        ],
    );

    // Non-literal branches stay whole, whatever makes them non-literal.
    for src in [
        r"docs/.*\.plan\.org",          // wildcard
        r"docs/(a|b)?\.plan\.org",      // quantified group
        r"docs/[ab]/x\.plan\.org",      // character class
        r"docs/\d+/x\.plan\.org",       // class escape
        r"docs/(?:a|b)x*/y\.plan\.org", // quantified literal
    ] {
        assert_eq!(
            alternatives(&format!("^({src})$")),
            vec![pattern(src)],
            "branch `{src}`"
        );
    }

    // `(?:...)` is still a plain group when nothing quantifies it.
    assert_eq!(
        alternatives(r"^(?:specs/(?:a|b)\.plan\.org)$"),
        vec![literal("specs/a.plan.org"), literal("specs/b.plan.org")],
    );

    // An escaped `|` is a filename character, and a `|` inside a character
    // class is an alternation of one character — neither delimits entries.
    assert_eq!(
        alternatives(r"^(a\|b\.plan\.org|[c|d]/e\.plan\.org)$"),
        vec![literal("a|b.plan.org"), pattern(r"[c|d]/e\.plan\.org")],
    );

    // Without both anchors the pattern searches rather than matches, so "the
    // branch is these exact characters" no longer means "the path is this".
    // Every branch has to stay a regex, and the anchoring is carried along.
    let unanchored = decompose_exclude(r"^specs/(a|b)\.plan\.org");
    assert_eq!(
        unanchored.alternatives,
        vec![pattern(r"specs/(a|b)\.plan\.org")]
    );
    assert_eq!(
        (unanchored.prefix_anchor, unanchored.suffix_anchor),
        ("^", "")
    );
    assert!(unanchored.matches(&unanchored.alternatives[0], "specs/a.plan.org.bak"));

    // A `$` the pattern means literally is not the anchor.
    assert_eq!(alternatives(r"^a\$$"), vec![literal("a$")]);

    // Only a group wrapping the whole body is peeled; `(a)(b)` is one branch.
    assert_eq!(
        alternatives(r"^(a)(b)\.plan\.org$"),
        vec![literal("ab.plan.org")]
    );
}

/// Every entry on the exclude list still selects a real file.
///
/// The third direction, and the one the other two structurally cannot see.
/// Both of them reach the exclude list only through a tracked path: one lints
/// what `exclude.is_match` accepted, the other lints what it rejected. An entry
/// naming a file that no longer exists is matched by neither, so it sits there
/// unexamined — the `AgentFS` -> `AgentHarborFS` rename of 278 files is exactly
/// how that happens, and re-adding
/// `specs/AgentFS/Windows-Interpose-Parity.milestones.org` leaves all
/// three of the other assertions green.
///
/// A dead entry gates nothing today, which is precisely why it survives review
/// and why the list rots back toward the thirty-four it started at. An
/// over-broad entry at least names a file somebody might recognise.
///
/// Both kinds of entry are covered: a category prefix that has stopped
/// selecting anything is as dead as a debt entry whose file was renamed.
#[test]
fn every_exclude_alternative_still_matches_a_tracked_file() {
    let root = repo_root();
    let Some(source) = hook_exclude_source(&root) else {
        // No `exclude:` key is the goal state — an empty list has no dead
        // entries. (`hook_patterns` models it as a never-matching regex, which
        // would otherwise look like one big dead entry here.)
        return;
    };

    let (files, exclude) = hook_patterns(&root);
    let candidates = candidate_files(&root, &files);
    assert!(
        candidates.len() > 100,
        "expected the repository's milestone/plan files, found {} — has the hook's \
         `files:` pattern changed?",
        candidates.len()
    );

    let decomposition = decompose_exclude(&source);
    assert!(
        !decomposition.alternatives.is_empty(),
        "the `{HOOK_ID}` hook has an `exclude:` pattern (`{source}`) that decomposes to \
         no entries at all — `decompose_exclude` has lost track of the pattern's shape"
    );

    // Check the decomposition against the regex it came from before trusting
    // it. The scanner is not a regex parser; if a future pattern uses a shape
    // it mishandles, the two views of "which files are excluded" diverge and
    // this fires, asking to be taught — rather than silently inventing dead
    // entries or silently missing them.
    let by_regex: Vec<&String> = candidates.iter().filter(|path| exclude.is_match(path)).collect();
    let by_decomposition: Vec<&String> = candidates
        .iter()
        .filter(|path| {
            decomposition
                .alternatives
                .iter()
                .any(|alternative| decomposition.matches(alternative, path))
        })
        .collect();
    assert_eq!(
        by_regex, by_decomposition,
        "decomposing the `{HOOK_ID}` hook's `exclude:` pattern into entries no longer \
         reproduces the pattern itself, so this test cannot judge its entries. Extend \
         `decompose_exclude` to cover the new pattern shape:\n  {source}"
    );

    // With the decomposition trusted, a dead entry is one no tracked candidate
    // matches. Dropping it would leave the excluded set unchanged.
    let dead: Vec<&Alternative> = decomposition
        .alternatives
        .iter()
        .filter(|alternative| {
            !candidates.iter().any(|path| decomposition.matches(alternative, path))
        })
        .collect();

    let detail = format!(
        "exclude pattern:\n  {source}\n\nentries:\n{}\n\ndead entries:\n{}\n",
        decomposition
            .alternatives
            .iter()
            .map(|alternative| format!("  {alternative}"))
            .collect::<Vec<_>>()
            .join("\n"),
        dead.iter()
            .map(|alternative| format!("  {alternative}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let detail = log_detail("milestone_lint_exclude_list_dead_entries", &detail);

    assert!(
        dead.is_empty(),
        "{} of the {} entries on the `{}` exclude list match no tracked milestone/plan \
         file. A quarantine for a path that does not exist gates nothing and hides the \
         rename that killed it — delete it from `.pre-commit-config.yaml`, or fix the \
         path if the file merely moved:\n  {}\n{}",
        dead.len(),
        decomposition.alternatives.len(),
        HOOK_ID,
        dead.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n  "),
        detail,
    );
}

/// Category exclusions are enumerated, not accumulated.
///
/// The "must genuinely fail" rule above exempts anything under
/// [`CATEGORY_EXCLUSION_PREFIXES`], so an unchecked prefix there would reopen
/// exactly the hole these tests close. Pinning the list means widening it is a
/// deliberate edit here, reviewed on its merits, rather than a quiet extension
/// of a regex in a YAML file.
#[test]
fn category_exclusions_are_pinned() {
    assert_eq!(
        CATEGORY_EXCLUSION_PREFIXES,
        ["tests/unified-e2e/fixtures/"],
        "a category exclusion exempts a whole subtree from the milestone-file gate. \
         Adding one is a policy decision: justify it in this test and in the \
         `{HOOK_ID}` hook's comment, or express it as a debt entry instead."
    );

    // A category prefix that matches nothing is dead weight that outlives the
    // reason it was added, so require each to still select real files.
    let root = repo_root();
    let (files, exclude) = hook_patterns(&root);
    let candidates = candidate_files(&root, &files);
    for prefix in CATEGORY_EXCLUSION_PREFIXES {
        let matched: Vec<&String> = candidates
            .iter()
            .filter(|path| path.starts_with(prefix) && exclude.is_match(path))
            .collect();
        assert!(
            !matched.is_empty(),
            "no tracked milestone/plan file lives under the category exclusion \
             `{prefix}`, or the hook's `exclude:` pattern no longer covers it — \
             drop the prefix from CATEGORY_EXCLUSION_PREFIXES"
        );
    }
}
