// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! This repository's issue records pass the issue rule set, and a gate keeps
//! them passing.
//!
//! `ah-lib/specs/Issue-Files.md` § "Posture" rests each rule's conformance on a
//! failing lint: "A rule at **zero violations** has no backlog, so it fails,
//! and failing is what keeps it at zero." That holds only while two things are
//! true of the repository, and each test below holds one of them:
//!
//!   * the corpus is at zero: every record under `issues/` passes plain
//!     `ah lint <file>`, the command a pre-commit hook runs;
//!   * something runs that command: a hook in `.pre-commit-config.yaml` hands a
//!     changed issue record to `ah lint`.
//!
//! Without the second, nothing blocks the next record that breaks a rule.
//! `milestone_lint_exclude_list.rs` holds the milestone rules to the same two.

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;

/// The directory that makes a file an issue (`Issue-Files.md` § "File Naming
/// and Location").
const ISSUES_DIR: &str = "issues";

/// A path of the shape every new issue record has.
const NEW_ISSUE_RECORD: &str = "issues/2026-01-01-a-defect.org";

/// What a hook's `entry:` contains when it runs the linter's rule sets: the
/// `lint` mode of `scripts/hooks/ah_lint_gate.py`, or the command itself. A
/// hook that reaches the linter another way must be added here.
const AH_LINT_ENTRY_MARKERS: &[&str] = &["ah_lint_gate.py lint", "ah lint", "--bin ah -- lint"];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/ah-cli has a workspace root two levels up")
        .to_path_buf()
}

/// Every tracked issue record, as a repository-relative path: the `.org` and
/// (during the migration) `.md` files directly under `issues/`.
///
/// Enumerated from the index, the set a hook draws from: an untracked scratch
/// file is not a hole in a gate.
fn issue_records(root: &Path) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--", ISSUES_DIR])
        .reliable_output()
        .expect("run `git ls-files`; git is a prerequisite of this repository");
    assert!(output.status.success(), "`git ls-files`: {output:?}");
    let mut records: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|path| path.matches('/').count() == 1)
        .filter(|path| path.ends_with(".org") || path.ends_with(".md"))
        .map(str::to_owned)
        .collect();
    records.sort();
    records
}

/// The part of an error message that names the broken rule: without the
/// `line N: ` prefix and without the explanation after the first `;`.
fn error_kind(message: &str) -> String {
    let text = message
        .strip_prefix("line ")
        .and_then(|rest| rest.split_once(": "))
        .filter(|(line, _)| line.parse::<usize>().is_ok())
        .map_or(message, |(_, text)| text);
    text.split(';').next().unwrap_or(text).trim().to_owned()
}

/// Write the long-form detail to a file and return a pointer to it, so the
/// console stays short on failure.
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

/// The corpus is at zero: no record under `issues/` has a lint error.
#[test]
fn every_issue_record_in_this_repository_passes_plain_ah_lint() {
    let root = repo_root();
    let records = issue_records(&root);
    assert!(!records.is_empty(), "no record under `{ISSUES_DIR}/`");

    let mut failing = Vec::new();
    let mut failures = Vec::new();
    let mut total_errors = 0usize;
    let mut records_per_error: BTreeMap<String, usize> = BTreeMap::new();
    for path in &records {
        // `ah lint` also exits non-zero on a file it cannot read or parse.
        let errors = ah_cli::lint::plain_lint_errors(&root.join(path))
            .unwrap_or_else(|e| vec![format!("could not be linted: {e}")]);
        if errors.is_empty() {
            continue;
        }
        total_errors += errors.len();
        for kind in errors.iter().map(|error| error_kind(error)).collect::<BTreeSet<_>>() {
            *records_per_error.entry(kind).or_default() += 1;
        }
        failing.push(path);
        failures.push(format!("{path}\n    {}", errors.join("\n    ")));
    }

    let of_format = |extension: &str| {
        let failed = failing.iter().filter(|path| path.ends_with(extension)).count();
        let all = records.iter().filter(|path| path.ends_with(extension)).count();
        format!("{failed} of {all} `{extension}`")
    };
    let mut histogram: Vec<(String, usize)> = records_per_error.into_iter().collect();
    // A stable sort: errors that tie stay in alphabetical order.
    histogram.sort_by_key(|(_, count)| Reverse(*count));
    let histogram: Vec<String> =
        histogram.iter().map(|(kind, count)| format!("{count:>5}  {kind}")).collect();
    let detail = log_detail(
        "issue_corpus_lint_failures",
        &format!(
            "records per error:\n{}\n\nerrors per record:\n{}\n",
            histogram.join("\n"),
            failures.join("\n")
        ),
    );
    assert!(
        failures.is_empty(),
        "{} of the {} issue records under `{ISSUES_DIR}/` fail plain `ah lint` ({}, {}), with {} \
         errors in all. Records per error, the 12 most frequent of {}:\n{}\n{}",
        failures.len(),
        records.len(),
        of_format(".org"),
        of_format(".md"),
        total_errors,
        histogram.len(),
        histogram.iter().take(12).cloned().collect::<Vec<_>>().join("\n"),
        detail,
    );
}

/// Something keeps it at zero: a hook whose entry runs `ah lint` selects a
/// changed issue record.
#[test]
fn a_pre_commit_hook_hands_a_changed_issue_record_to_ah_lint() {
    let config_path = repo_root().join(".pre-commit-config.yaml");
    let raw = fs::read_to_string(&config_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", config_path.display()));
    let config: serde_yaml::Value =
        serde_yaml::from_str(&raw).expect(".pre-commit-config.yaml is valid YAML");
    let text = |value: &serde_yaml::Value, key: &str| -> Option<String> {
        value.get(key).and_then(|v| v.as_str()).map(str::to_owned)
    };
    let matches_record = |pattern: &str| -> bool {
        let pattern = Regex::new(pattern).unwrap_or_else(|e| panic!("compile `{pattern}`: {e}"));
        pattern.is_match(NEW_ISSUE_RECORD)
    };
    // prek applies the top-level `exclude:` to every hook.
    let excluded_globally = text(&config, "exclude").is_some_and(|p| matches_record(&p));

    let mut linting_hooks = Vec::new();
    let mut gates = Vec::new();
    let repos = config["repos"].as_sequence().expect("`repos:` is a sequence");
    for hook in repos.iter().filter_map(|repo| repo.get("hooks")?.as_sequence()).flatten() {
        let entry = text(hook, "entry").unwrap_or_default();
        // `--status-gate` judges milestone status only; it runs no rule set.
        if entry.contains("status-gate") || !AH_LINT_ENTRY_MARKERS.iter().any(|m| entry.contains(m))
        {
            continue;
        }
        let id = text(hook, "id").unwrap_or_default();
        let files = text(hook, "files");
        let selection = files.as_deref().unwrap_or("<every file>");
        linting_hooks.push(format!("{id}: files `{selection}`"));
        // A hook that does not pass filenames lints only what its entry names.
        let passes_filenames = hook.get("pass_filenames").and_then(|v| v.as_bool()) != Some(false);
        if files.as_deref().is_none_or(matches_record)
            && !text(hook, "exclude").is_some_and(|p| matches_record(&p))
            && !excluded_globally
            && (passes_filenames || entry.contains(ISSUES_DIR))
        {
            gates.push(id);
        }
    }

    assert!(
        !gates.is_empty(),
        "no hook in `.pre-commit-config.yaml` hands `{NEW_ISSUE_RECORD}` to `ah lint`, so nothing \
         refuses an issue record that breaks the issue rule set. Hooks whose entry runs \
         `ah lint`, and what they select ({}):\n  {}",
        linting_hooks.len(),
        linting_hooks.join("\n  "),
    );
}
