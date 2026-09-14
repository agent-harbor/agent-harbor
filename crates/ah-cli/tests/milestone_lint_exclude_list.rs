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

/// The `files:` and `exclude:` patterns of the `milestone-lint` hook.
fn hook_patterns(root: &Path) -> (Regex, Regex) {
    let config_path = root.join(".pre-commit-config.yaml");
    let raw = fs::read_to_string(&config_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", config_path.display()));
    let config: serde_yaml::Value =
        serde_yaml::from_str(&raw).expect(".pre-commit-config.yaml is valid YAML");

    let hook = config
        .get("repos")
        .and_then(|repos| repos.as_sequence())
        .expect("`repos:` is a sequence")
        .iter()
        .filter_map(|repo| repo.get("hooks").and_then(|hooks| hooks.as_sequence()))
        .flatten()
        .find(|hook| hook.get("id").and_then(|id| id.as_str()) == Some(HOOK_ID))
        .unwrap_or_else(|| {
            panic!("`.pre-commit-config.yaml` no longer defines a `{HOOK_ID}` hook")
        });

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

/// Every tracked path the hook's `files:` pattern selects, before `exclude:`.
///
/// Enumerated from the index rather than from a directory walk because that is
/// the set prek draws from: an untracked scratch file is not a gate hole.
fn candidate_files(root: &Path, files: &Regex) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .arg("ls-files")
        .output()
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
