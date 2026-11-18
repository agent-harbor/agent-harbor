// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lint rules for milestone files.
//!
//! This module implements the validation rules specified in
//! `specs/Milestones-Files.md` (also applied to legacy `.status.org`
//! and `.plan.org` files).
//!
//! Document structure — title, top-level sections, the `* Document` and
//! `* Introduction` drawers, milestone status and subsections, prohibited
//! sections — is not Rust code: it is declared in
//! `ah-lib/specs/milestones-file.schema.toml` and evaluated by the oq engine
//! (`oq_core`), so an `--ah-lib-overlay` can change it without a rebuild. The
//! rules here are the Agent Harbor policy the schema does not express: the
//! `#+PROPERTY:` prohibition with its literal-example exemption, Verification
//! pointer classification, uniqueness and `--check-tests` resolution, Key
//! Source Files paths (`--check-paths`) and the issue-file rule set. The
//! fields of each Verification entry are the schema's `verification.entry`
//! rule; its diagnostics are printed in their entry's place among the Rust
//! Verification rules, as they were before the rule moved to the schema.

use super::parser::{StatusFile, VerificationEntry};
use anyhow::Context;
use regex::Regex;
use std::collections::HashSet;
use std::path::Path;

/// The ah-lib asset that declares the milestone-file structure.
pub const MILESTONES_SCHEMA_ASSET: &str = "specs/milestones-file.schema.toml";

/// The schema rule that checks the fields of each `*** Verification` entry.
/// `ah lint` interleaves its diagnostics with the Rust Verification rules
/// (`ah-lib/specs/Milestones-Files.md` § "Declarative Org-Document Schema &
/// oq"), so the rule ID is part of that contract.
pub const VERIFICATION_ENTRY_RULE: &str = "verification.entry";

/// The schema rule that checks `*** Spec Changes` review records. It is a
/// warning in `ah lint`; `ah milestone check|complete` suppress it because
/// their per-entry approval gate reports the same defects as failures.
pub const SPEC_CHANGES_RECORD_RULE: &str = "spec-changes.record";

/// The schema rule that checks deliverable rows' `addressed:` lines
/// (`ah-lib/specs/Milestones-Files.md` § "Deliverable Rows"). An error in
/// `ah lint`; gate 2 of `ah milestone check|complete` refuses on the same
/// conditions with the same messages.
pub const DELIVERABLES_ADDRESSED_RULE: &str = "deliverables.addressed";

/// Result of linting a status file.
#[derive(Debug, Default)]
pub struct LintResult {
    pub errors: Vec<LintError>,
    pub warnings: Vec<LintWarning>,
}

/// A lint error (causes non-zero exit code).
#[derive(Debug)]
pub struct LintError {
    pub message: String,
    pub line: Option<usize>,
    /// The declarative schema rule that reported it; `None` for rules
    /// implemented in this module.
    pub rule_id: Option<String>,
}

/// A lint warning (informational, doesn't cause failure).
#[derive(Debug)]
pub struct LintWarning {
    pub message: String,
    pub line: Option<usize>,
    /// The declarative schema rule that reported it; `None` for rules
    /// implemented in this module.
    pub rule_id: Option<String>,
}

impl LintResult {
    fn error(&mut self, message: impl Into<String>, line: Option<usize>) {
        self.errors.push(LintError {
            message: message.into(),
            line,
            rule_id: None,
        });
    }

    fn warning(&mut self, message: impl Into<String>, line: Option<usize>) {
        self.warnings.push(LintWarning {
            message: message.into(),
            line,
            rule_id: None,
        });
    }

    /// Record one diagnostic of a declarative (oq) schema under its severity.
    pub(crate) fn push_schema_diagnostic(&mut self, diagnostic: oq_core::Diagnostic) {
        let oq_core::Diagnostic {
            rule_id,
            severity,
            line,
            message,
        } = diagnostic;
        match severity {
            oq_core::Severity::Error => self.errors.push(LintError {
                message,
                line,
                rule_id: Some(rule_id),
            }),
            oq_core::Severity::Warning => self.warnings.push(LintWarning {
                message,
                line,
                rule_id: Some(rule_id),
            }),
        }
    }
}

/// Compile the milestone-file schema (the text of [`MILESTONES_SCHEMA_ASSET`]
/// as resolved through ah-lib). A malformed schema is a configuration error.
pub fn load_milestones_schema(schema_toml: &str) -> anyhow::Result<oq_core::Schema> {
    oq_core::Schema::from_toml(schema_toml)
        .with_context(|| format!("invalid ah-lib {MILESTONES_SCHEMA_ASSET}"))
}

/// Run all lint rules on a status file.
///
/// `Err` means the schema could not be evaluated (a configuration fault in an
/// overlay), never that the document was judged.
pub fn lint(
    file: &StatusFile,
    file_path: &Path,
    check_tests: bool,
    check_paths: bool,
    schema: &oq_core::Schema,
) -> anyhow::Result<LintResult> {
    let mut result = LintResult::default();

    // Get repository root (parent of the file's directory structure)
    let repo_root = find_repo_root(file_path);

    // Rules: title, required sections, Document/Introduction properties,
    // milestone structure, list-entry records and prohibited sections
    // (declarative schema), with the `#+PROPERTY:` prohibition reported after
    // the title rules. The Verification entry diagnostics are held back ...
    let mut entry_diagnostics = check_structure(file, schema, &mut result)?;

    // ... and reported here, entry by entry, with the Rust Verification rules.
    check_verification_entries(
        file,
        &mut result,
        check_tests,
        repo_root.as_deref(),
        &mut entry_diagnostics,
    );
    // An entry the schema judged that the Rust reader did not see keeps its
    // diagnostics; they follow the Rust Verification rules.
    entry_diagnostics.emit_rest(&mut result);

    // Rule: File paths exist (if check enabled)
    if check_paths {
        check_file_paths(file, &mut result, repo_root.as_deref());
    }

    Ok(result)
}

/// Evaluate the declarative milestone-file schema and the `#+PROPERTY:` rule.
///
/// Diagnostics keep the order `ah lint` has always printed: the title rules,
/// then the `#+PROPERTY:` prohibition, then the schema's remaining rules in
/// declaration order (`ah-lib/specs/Milestones-Files.md` § "Declarative
/// Org-Document Schema & oq"). The title rules are recognised by their
/// `title.` rule-ID prefix, which is part of that section's contract.
///
/// The [`VERIFICATION_ENTRY_RULE`] diagnostics are returned instead of
/// recorded: [`check_verification_entries`] prints them at their entries.
fn check_structure(
    file: &StatusFile,
    schema: &oq_core::Schema,
    result: &mut LintResult,
) -> anyhow::Result<EntryDiagnostics> {
    let validation = schema
        .validate(&file.source)
        .with_context(|| format!("evaluating ah-lib {MILESTONES_SCHEMA_ASSET}"))?;
    let (entries, structure): (Vec<_>, Vec<_>) = validation
        .diagnostics
        .into_iter()
        .partition(|diagnostic| diagnostic.rule_id == VERIFICATION_ENTRY_RULE);
    let (title, rest): (Vec<_>, Vec<_>) = structure
        .into_iter()
        .partition(|diagnostic| diagnostic.rule_id.starts_with("title."));
    title
        .into_iter()
        .for_each(|diagnostic| result.push_schema_diagnostic(diagnostic));
    check_no_inline_properties(file, result);
    rest.into_iter()
        .for_each(|diagnostic| result.push_schema_diagnostic(diagnostic));
    Ok(EntryDiagnostics(entries))
}

/// The schema's [`VERIFICATION_ENTRY_RULE`] diagnostics not yet printed, in
/// schema order. Each names its entry by the entry's first line.
struct EntryDiagnostics(Vec<oq_core::Diagnostic>);

impl EntryDiagnostics {
    /// Record, in schema order, every diagnostic of the entry at `line`.
    fn emit_at(&mut self, line: usize, result: &mut LintResult) {
        let (at, rest): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.0).into_iter().partition(|d| d.line == Some(line));
        self.0 = rest;
        at.into_iter().for_each(|diagnostic| result.push_schema_diagnostic(diagnostic));
    }

    /// Record every diagnostic no Rust-read entry claimed.
    fn emit_rest(self, result: &mut LintResult) {
        self.0
            .into_iter()
            .for_each(|diagnostic| result.push_schema_diagnostic(diagnostic));
    }
}

/// Run *only* the Key Source Files path-existence rule.
///
/// `lint(.., check_paths = true)` returns structural errors mixed in with path
/// errors. A caller that wants to gate on dangling citations specifically must
/// not be made to fail on unrelated structural debt, nor to pass because it
/// filtered the message text with a brittle prefix match — so the rule is
/// exposed on its own. See [`crate::lint::key_source_path_errors`].
pub fn key_source_paths_only(file: &StatusFile, file_path: &Path) -> LintResult {
    let mut result = LintResult::default();
    check_file_paths(file, &mut result, find_repo_root(file_path).as_deref());
    result
}

/// Find the repository root by looking for .git directory.
fn find_repo_root(file_path: &Path) -> Option<std::path::PathBuf> {
    let mut current = file_path.parent()?;
    loop {
        if current.join(".git").exists() {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
}

fn check_no_inline_properties(file: &StatusFile, result: &mut LintResult) {
    for prop in &file.inline_properties {
        result.error(
            format!(
                "Found '#+PROPERTY: {}' - must use :PROPERTIES: block syntax instead",
                prop.name
            ),
            Some(prop.line),
        );
    }
}

/// The closed vocabulary of runner commands that may open a **command
/// pointer**, per `specs/Milestones-Files.md` §"Verification Pointer
/// Forms" form 1. This list is normative: it is the *only* thing that makes a
/// `test_name` a command. In particular, whitespace anywhere in a `test_name`
/// carries no meaning — a TypeScript pointer is an `it()` title and titles are
/// prose.
///
/// The vocabulary is "commands a milestone may legitimately ask you to run",
/// not "test runners": `bash`, `sh`, `prek`, `nix` and `git` are all in it
/// because a milestone verifies things with them. `git diff --check` in
/// particular is a real check that legitimately verifies several milestones,
/// which is exactly what the per-milestone (rather than document-wide)
/// uniqueness rule for command pointers exists to allow.
const RUNNER_COMMANDS: &[&str] = &[
    "just",
    "cargo",
    "npm",
    "npx",
    "yarn",
    "pnpm",
    "make",
    "cmake",
    "gradle",
    "mvn",
    "go",
    "python",
    "python3",
    "pytest",
    "node",
    "deno",
    "bun",
    "bash",
    "sh",
    "prek",
    "nix",
    "nix-instantiate",
    "git",
    // `emacs --quick --batch … -f ert-run-tests-batch-and-exit` (or
    // `-f batch-byte-compile`) is how this repository's Emacs extension suite
    // and byte-compile gate are run headlessly. It belongs here for the same
    // reason the shells and `git` do: the vocabulary is "commands a milestone
    // may legitimately ask you to run", not "test runners".
    "emacs",
];

/// File extensions whose test pointers are vitest/jest block titles rather
/// than function names (spec form 3).
const JS_TEST_EXTENSIONS: &[&str] = &["ts", "tsx", "js", "jsx", "mjs", "cjs"];

/// File extensions whose test pointers are shell function names (spec form 5).
const SHELL_TEST_EXTENSIONS: &[&str] = &["sh", "bash"];

/// Determine whether a `test_name` is a **command pointer** (spec form 1):
/// its first whitespace-delimited token is one of [`RUNNER_COMMANDS`] and is
/// followed by at least one argument.
///
/// A command pointer is the only form for which `file` is optional, because
/// the pointer itself says how to run the check. Everything else is a *test
/// pointer* and must name a location the linter can look inside.
///
/// This deliberately does NOT classify by "contains a space": that older
/// heuristic waived the spec-mandatory `file` property for any prose-shaped
/// name, which silently disabled both the file requirement and the existence
/// check for every TypeScript `it()` title in the repository.
fn is_command_pointer(test_name: &str) -> bool {
    let mut tokens = test_name.split_whitespace();
    let Some(first) = tokens.next() else {
        return false;
    };
    // A bare runner with no argument (`just`, `cargo`) is not a runnable check;
    // it is far more likely to be a malformed pointer, so do not exempt it.
    if tokens.next().is_none() {
        return false;
    }
    RUNNER_COMMANDS.contains(&first)
}

/// Strip ONE matched pair of surrounding ASCII quotes from a `test_name` value.
///
/// A `test_name` is parsed raw to end-of-line (the property name is split off at
/// the first `": "`, everything after it is the value, trimmed). That is
/// deliberate — it is what lets a TypeScript `it()` title containing a colon be
/// pointed at verbatim, per `specs/Milestones-Files.md` §"Verification
/// Pointer Forms" form 3.
///
/// The trap is the reverse of the one authors expect: seeing a colon inside the
/// title, an author reflexively quotes the whole value as they would in YAML.
/// The quotes are not YAML here, so they survive into the value and are compared
/// literally, producing the baffling doubled-quote diagnostic
/// `No it()/test()/describe() title ''EG1: WebUI domain approval dialog''`.
/// Accepting and stripping one surrounding pair turns that into a pass.
///
/// Only a MATCHED leading+trailing pair of the SAME quote character is removed,
/// and only one pair, so quoting stays a formatting convenience and never
/// rewrites a title:
/// - internal apostrophes are untouched (`the agent can't stop` is unchanged);
/// - a value that merely ENDS in a quote is untouched, because the leading
///   character is not one (`renders 'dancing'` keeps its trailing quote);
/// - a one-character value (`'`) is untouched: one character cannot be a pair;
/// - mismatched quotes (`'title"`) are untouched.
///
/// The residual ambiguity — a title that both starts and ends with the same
/// quote character and means it literally — is accepted as vanishingly unlikely
/// and, unlike the doubled-quote error, trivially diagnosable from the message.
fn strip_surrounding_quotes(value: &str) -> &str {
    let mut chars = value.chars();
    // `next` then `next_back` on the SAME iterator: for a one-character value
    // the first call consumes it and `next_back` yields None, so a lone quote
    // can never be treated as a pair with itself.
    let (Some(first), Some(last)) = (chars.next(), chars.next_back()) else {
        return value;
    };
    if (first == '\'' || first == '"') && first == last {
        // Both quote characters are single-byte ASCII, so these indices are
        // guaranteed to be char boundaries even for a multi-byte title.
        return &value[1..value.len() - 1];
    }
    value
}

/// Extract the significant leading token from a verification `status:`
/// value, stripping a trailing annotation (e.g. `passed 2026-05-23; 13397
/// passed, 0 failed` → `passed`).
fn verification_status_token(raw: &str) -> &str {
    raw.split_whitespace().next().unwrap_or("").trim_end_matches([',', ';', ':'])
}

/// Accepted verification status verbs (hybrid vocabulary): the spec's
/// canonical `pending`/`passing`/`failing` plus the past-tense aliases
/// `passed`≡passing and `failed`≡failing, and `completed`/`done`≡passing
/// which appear throughout the existing milestone files.
///
/// `delivered`≡passing, in both spellings, is the TPWI M29 ledger's verb. It
/// carries strictly more than `passing` does: the campaign's rule is to name
/// the commit a measurement was taken at in the same sentence as the
/// measurement, so these rows read `DELIVERED <date> at <repo> <sha>` and the
/// trailing annotation -- which this check already allows, since only the
/// leading token is significant -- is the provenance. Rejecting the verb
/// pushed authors toward the weaker `passing`, which is why it is accepted
/// rather than normalised away.
///
/// The uppercase spelling is listed literally rather than by lowercasing the
/// token, so this stays a closed vocabulary: case-folding every verb would
/// also admit `PASSING` and `Done`, a loosening nothing asked for.
///
/// The schema's `verification.entry` rule reports a verb outside this list;
/// here the list only keeps `--check-tests` from adding a second error to an
/// entry whose status is already invalid. The two lists must stay equal.
fn is_valid_verification_status(token: &str) -> bool {
    matches!(
        token,
        "pending"
            | "passing"
            | "passed"
            | "failing"
            | "failed"
            | "completed"
            | "done"
            | "delivered"
            | "DELIVERED"
    )
}

fn check_verification_entries(
    file: &StatusFile,
    result: &mut LintResult,
    check_tests: bool,
    repo_root: Option<&Path>,
    entry_diagnostics: &mut EntryDiagnostics,
) {
    let milestones = match executable_milestone_section(file) {
        Some(m) => m,
        None => return,
    };

    // Track unit test names globally (they must be unique across all milestones)
    let mut seen_unit_test_names: HashSet<String> = HashSet::new();

    for milestone in &milestones.subsections {
        let verification = match milestone.subsections.iter().find(|s| s.title == "Verification") {
            Some(v) => v,
            None => continue,
        };

        // Track command-style tests per milestone (they can repeat across milestones)
        let mut seen_commands_this_milestone: HashSet<String> = HashSet::new();

        for entry in &verification.verification_entries {
            check_verification_entry(
                entry,
                result,
                check_tests,
                repo_root,
                &mut seen_unit_test_names,
                &mut seen_commands_this_milestone,
                entry_diagnostics,
            );
        }
    }
}

fn check_verification_entry(
    entry: &VerificationEntry,
    result: &mut LintResult,
    check_tests: bool,
    repo_root: Option<&Path>,
    seen_unit_test_names: &mut HashSet<String>,
    seen_commands_this_milestone: &mut HashSet<String>,
    entry_diagnostics: &mut EntryDiagnostics,
) {
    // The entry's fields — `test_name`, `description`, the `status` verb and
    // the non-empty high-assurance properties — are the schema's
    // `verification.entry` rule. Its diagnostics are printed where these
    // checks used to print them: a missing `test_name` alone, otherwise after
    // the uniqueness check below.
    let raw_test_name = match &entry.test_name {
        Some(name) => name,
        None => {
            entry_diagnostics.emit_at(entry.start_line, result);
            return;
        }
    };

    // Accept an author-supplied quoting of the value. Done once, here, so that
    // classification, uniqueness, the existence check AND the diagnostics all
    // see the same unquoted title — stripping later would leave the error
    // messages still printing the quotes that confused the author.
    let test_name = strip_surrounding_quotes(raw_test_name);

    let is_command = is_command_pointer(test_name);

    // Check for duplicate test names
    // - Test-pointer names must be globally unique (they represent actual test functions)
    // - Command pointers must be unique within a milestone (same command can verify
    //   different milestones)
    if is_command {
        if !seen_commands_this_milestone.insert(test_name.to_string()) {
            result.error(
                format!("Duplicate command '{}' within same milestone", test_name),
                Some(entry.start_line),
            );
        }
    } else if !seen_unit_test_names.insert(test_name.to_string()) {
        result.error(
            format!("Duplicate test name: {}", test_name),
            Some(entry.start_line),
        );
    }

    entry_diagnostics.emit_at(entry.start_line, result);

    // Without a status there is nothing to resolve (the schema reported it).
    let Some(status) = &entry.status else {
        return;
    };
    // Only the leading whitespace-delimited token is significant; trailing
    // text (a date, "; N passed, M failed" counts) is an allowed annotation.
    let status_token = verification_status_token(status);

    // For test pointers (spec forms 2-6) a `file` is required so the test can
    // be located. This is only enforced when test existence is being checked
    // (`ah lint --check-tests`); the fast pre-commit hook runs plain `ah lint`
    // and validates structure/vocabulary only. Only a command pointer (form 1)
    // is exempt, because the pointer itself says how to run the check.
    let is_pending = status_token == "pending";
    if check_tests
        && !is_pending
        && is_valid_verification_status(status_token)
        && entry.file.is_none()
        && !is_command
    {
        result.error(
            format!(
                "Test '{}' has status '{}' but no 'file' property - file is required for non-pending test pointers",
                test_name, status_token
            ),
            Some(entry.start_line),
        );
    }

    // If check_tests is enabled and file is provided, verify test exists
    if check_tests {
        // `file` names exactly one path. A comma-separated list is not a valid
        // value: `root.join(<whole string>)` would produce a nonsensical path,
        // and the pointer would not identify one test. This is a property of
        // the value itself, so it is checked whether or not a repo root is
        // available to resolve the path against.
        if let Some(file_path) = &entry.file {
            if file_path.contains(',') {
                result.error(
                    format!(
                        "Test '{}' has a 'file' property naming multiple paths ('{}'); \
                         'file' must name exactly one path - split the entry instead",
                        test_name, file_path
                    ),
                    Some(entry.start_line),
                );
                return;
            }
        }
        if let (Some(file_path), Some(root)) = (&entry.file, repo_root) {
            let full_path = root.join(file_path);
            if !full_path.exists() {
                result.error(
                    format!("File '{}' does not exist", file_path),
                    Some(entry.start_line),
                );
            } else if !is_pending && resolves_inside_file(test_name, is_command, &full_path) {
                // Only check test existence for non-pending tests
                // For pending tests, the test may not exist yet
                if let Err(e) = verify_test_exists(&full_path, test_name) {
                    result.error(e, Some(entry.start_line));
                }
            }
        }
    }
}

/// Whether a `test_name` names something the linter should look for INSIDE
/// `full_path`.
///
/// Test pointers (`specs/Milestones-Files.md` §"Verification Pointer
/// Forms", forms 2-6) always do: the pointer's whole purpose is to locate one
/// test in one file. A COMMAND pointer (form 1) does NOT — it names a command
/// to run, and its `file` is a human-useful association, not the command's
/// home. Searching a file for the literal string `just test-rust-single
/// some_test` can only ever fail, so running that search turned every command
/// pointer that carried a `file` into a permanent `--check-tests` error.
///
/// The one exception the spec carves out is its own sentence: "a `just
/// <target>` pointer whose `file` is a Justfile must name a target that
/// Justfile defines". That check is meaningful, so it is kept.
fn resolves_inside_file(test_name: &str, is_command: bool, full_path: &Path) -> bool {
    if !is_command {
        return true;
    }
    test_name.split_whitespace().next() == Some("just") && is_justfile(full_path)
}

/// Whether `path` is a Justfile under any spelling `just` itself accepts.
///
/// See <https://just.systems/man/en/justfile-search.html> — `just` looks for
/// `justfile`, `Justfile`, `.justfile` and `.Justfile`, so gating on the exact
/// string `Justfile` silently routes the others into the Rust arm.
fn is_justfile(path: &Path) -> bool {
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    file_name.eq_ignore_ascii_case("justfile") || file_name.eq_ignore_ascii_case(".justfile")
}

/// The Justfile TARGET a pointer names.
///
/// Strips the optional leading `just` word, then truncates at the first
/// argument: `just test-rust-single some_test` targets `test-rust-single`, and
/// `some_test` is an argument to that target rather than part of its name.
/// Without the truncation the whole string was searched for as a target and no
/// parameterised `just` recipe could ever be pointed at.
fn justfile_target_name(test_name: &str) -> &str {
    let without_runner = test_name.strip_prefix("just ").unwrap_or(test_name).trim_start();
    without_runner.split_whitespace().next().unwrap_or(without_runner)
}

/// Whether `content` (a Justfile) defines a recipe called `target`.
///
/// A recipe line is `<name>[ <parameters>]:[ <dependencies>]`, so matching
/// `"<name>:"` at the start of a line — the previous rule — saw only the
/// parameterless recipes and reported every parameterised one (`test-rust-single
/// *args:`) as missing. The name must therefore end at the recipe colon OR at
/// whitespace, which also keeps `test-rust-single-extra:` from matching
/// `test-rust-single`.
///
/// A `name := value` variable assignment is deliberately excluded: it is not a
/// recipe and `just name` cannot run it. See
/// <https://just.systems/man/en/recipes.html> for the grammar.
fn justfile_defines_target(content: &str, target: &str) -> bool {
    if target.is_empty() {
        return false;
    }
    content.lines().any(|line| {
        let Some(rest) = line.strip_prefix(target) else {
            return false;
        };
        match rest.chars().next() {
            // `target:` / `target: dep` — but not the `:=` of an assignment.
            Some(':') => !rest.starts_with(":="),
            // `target *args:` / `target OUT="x":` — parameters, then the colon.
            Some(c) if c.is_whitespace() => {
                !rest.trim_start().starts_with(":=") && rest.contains(':')
            }
            _ => false,
        }
    })
}

/// Verify that the test a verification pointer names really exists in `file`.
///
/// Dispatches on the pointer form defined in
/// `specs/Milestones-Files.md` §"Verification Pointer Forms": Justfile
/// target, TypeScript/JavaScript block title, C# test method, shell function,
/// or Rust function name.
///
/// Call this only when [`resolves_inside_file`] agrees: a command pointer's
/// `file` is validated for existence, not searched for the command string.
fn verify_test_exists(file_path: &Path, test_name: &str) -> Result<(), String> {
    let content = std::fs::read_to_string(file_path)
        .map_err(|e| format!("Cannot read '{}': {}", file_path.display(), e))?;

    let extension =
        file_path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();

    // Form 2: Justfile target (and the `just <target>` command pointers that
    // form 1 routes here). Match the filename case-insensitively — see
    // `is_justfile`.
    if is_justfile(file_path) {
        let target_name = justfile_target_name(test_name);
        if justfile_defines_target(&content, target_name) {
            return Ok(());
        }
        return Err(format!(
            "Justfile target '{}' not found in '{}'",
            target_name,
            file_path.display()
        ));
    }

    // Form 3: TypeScript/JavaScript — the pointer is a vitest/jest block title.
    if JS_TEST_EXTENSIONS.contains(&extension.as_str()) {
        if js_test_titles(&content).iter().any(|t| t == test_name) {
            return Ok(());
        }
        return Err(format!(
            "No it()/test()/describe() title '{}' in '{}' - a TypeScript verification \
             pointer must be the block title verbatim",
            test_name,
            file_path.display()
        ));
    }

    // Form 4: C# — the pointer is a test method's name.
    if extension == "cs" {
        if csharp_declares_method(&content, test_name) {
            return Ok(());
        }
        return Err(format!(
            "No C# test method '{}' declared in '{}' - a C# verification pointer must \
             name a method returning void, Task or ValueTask",
            test_name,
            file_path.display()
        ));
    }

    // Form 5: shell — the pointer is a function the script defines.
    if SHELL_TEST_EXTENSIONS.contains(&extension.as_str()) {
        if shell_defines_function(&content, test_name) {
            return Ok(());
        }
        return Err(format!(
            "No shell function '{}' defined in '{}' - a shell verification pointer must \
             name a function (`name()` or `function name`); point at a script that is \
             itself one test with a command pointer such as `bash <script>`",
            test_name,
            file_path.display()
        ));
    }

    // Form 6: Rust function name. A `::`-qualified path (`spec::tests::foo`)
    // names the same function; only the final segment is a `fn` definition.
    let fn_name = test_name.rsplit("::").next().unwrap_or(test_name).trim();
    let patterns = [
        format!("fn {}(", fn_name),
        format!("fn {} (", fn_name),
        format!("async fn {}(", fn_name),
        format!("async fn {} (", fn_name),
    ];

    for pattern in &patterns {
        if content.contains(pattern) {
            return Ok(());
        }
    }

    Err(format!(
        "Test '{}' not found in '{}'",
        test_name,
        file_path.display()
    ))
}

/// Whether `content` (a C# source file) declares a method named by `test_name`
/// (spec form 4).
///
/// NUnit (`[Test]`, `[TestCase]`), xUnit (`[Fact]`, `[Theory]`) and MSTest
/// (`[TestMethod]`) tests are all ordinary methods returning `void`, `Task` or
/// `ValueTask` (optionally generic, e.g. `Task<int>`), so the declaration
/// `<return type> <name>(` is what identifies one; a call site `<name>(` is
/// not preceded by a return type and does not match. The attribute itself is
/// not required, for the same reason the Rust arm does not require `#[test]`:
/// the pointer locates the test, and `status:` records whether it runs.
///
/// A `.`-qualified pointer (`Namespace.Class.Method`, as
/// `dotnet test --filter FullyQualifiedName=…` spells it) names the same
/// method; only its last segment is matched.
///
/// Like the TypeScript scan this is lexical: a declaration inside a comment
/// still matches. See the test frameworks' attribute references:
/// <https://docs.nunit.org/articles/nunit/writing-tests/attributes/test.html>,
/// <https://xunit.net/docs/getting-started/v3/getting-started>,
/// <https://learn.microsoft.com/dotnet/core/testing/unit-testing-mstest-writing-tests-attributes>.
fn csharp_declares_method(content: &str, test_name: &str) -> bool {
    let method = test_name.rsplit('.').next().unwrap_or(test_name).trim();
    if method.is_empty() {
        return false;
    }
    let pattern = format!(
        r"\b(?:void|Task|ValueTask)(?:\s*<[^;{{}}()]*>)?\s+{}\s*(?:<[^;{{}}()]*>)?\s*\(",
        regex::escape(method)
    );
    regex::Regex::new(&pattern).is_ok_and(|re| re.is_match(content))
}

/// Whether `content` (a shell script) defines a function named `test_name`
/// (spec form 5), in either syntax bash accepts:
/// `name()` / `name ()`, or `function name` with or without `()`. The
/// definition must start its line (after indentation), so a name that only
/// appears in a comment or as a command is not a definition.
///
/// See the bash manual, "Shell Functions":
/// <https://www.gnu.org/software/bash/manual/html_node/Shell-Functions.html>.
fn shell_defines_function(content: &str, test_name: &str) -> bool {
    let name = test_name.trim();
    if name.is_empty() {
        return false;
    }
    let name = regex::escape(name);
    let pattern =
        format!(r"(?m)^[ \t]*(?:function[ \t]+{name}(?:[ \t]*\(\)|[ \t{{]|$)|{name}[ \t]*\(\))");
    regex::Regex::new(&pattern).is_ok_and(|re| re.is_match(content))
}

/// Extract every `it(…)` / `test(…)` / `describe(…)` title literal from a
/// vitest/jest source file, with JavaScript string escapes decoded so that the
/// result compares equal to the title a human reads.
///
/// Recognises the three JS quotings and the vitest/jest modifier suffixes
/// (`.only`, `.skip`, `.each`, `.concurrent`, `.todo`, `.fails`, `.sequential`,
/// `.for`). A template literal containing `${…}` interpolation is skipped: its
/// runtime title is not knowable from the source, so it cannot be pointed at
/// verbatim and must not be allowed to match by accident.
///
/// KNOWN LIMITATION — this is a lexical scan, not a JavaScript parse. It has no
/// notion of comments or of nesting inside another string, so an `it('…')` that
/// appears only inside a line comment, a block comment, or another string
/// literal IS collected as a title and will satisfy a pointer. The practical
/// consequence is that commenting a test out does not make its milestone
/// pointer go red. That is a deliberate trade: a parse-free scan cannot be
/// wrong about a title that is really there, and the alternative in place
/// before this function existed was to verify TypeScript pointers not at all.
/// Tighten this by parsing (e.g. with a real JS/TS grammar) if the
/// commented-out-test case ever bites.
///
/// See the vitest API reference for the block forms:
/// <https://vitest.dev/api/>
fn js_test_titles(content: &str) -> Vec<String> {
    const BLOCKS: &[&str] = &["it", "test", "describe", "suite", "bench"];
    const MODIFIERS: &[&str] = &[
        "only",
        "skip",
        "skipIf",
        "runIf",
        "each",
        "for",
        "concurrent",
        "sequential",
        "todo",
        "fails",
        "extend",
        "scoped",
    ];

    let bytes = content.as_bytes();
    let mut titles = Vec::new();
    let mut idx = 0usize;

    while idx < bytes.len() {
        // Find the next identifier start that could open a block call.
        let Some(block) = BLOCKS.iter().find(|b| {
            content[idx..].starts_with(**b) && !is_js_ident_char(prev_char(content, idx)) && {
                // The identifier must end here (next char is not an ident char).
                let after = idx + b.len();
                !content[after..].chars().next().is_some_and(is_js_ident_char)
            }
        }) else {
            idx += next_char_len(content, idx);
            continue;
        };

        let mut cursor = idx + block.len();
        // Consume any chain of `.modifier` segments.
        let mut saw_modifier = false;
        loop {
            let rest = &content[cursor..];
            let Some(after_dot) = rest.strip_prefix('.') else {
                break;
            };
            let modifier = MODIFIERS.iter().find(|m| {
                after_dot.starts_with(**m) && !after_dot[m.len()..].starts_with(is_js_ident_char)
            });
            match modifier {
                Some(m) => {
                    cursor += 1 + m.len();
                    saw_modifier = true;
                }
                None => break,
            }
        }
        // `it.each(table)(title, fn)` puts the table call between the modifier
        // chain and the title, so step over it — but only when a modifier was
        // actually present, to avoid scanning every plain `it(...)` body.
        if saw_modifier && content[cursor..].starts_with('(') {
            if let Some(end) = matching_paren(content, cursor) {
                let after = &content[end + 1..];
                let trimmed = after.trim_start();
                if trimmed.starts_with('(') {
                    cursor = end + 1 + (after.len() - trimmed.len());
                }
            }
        }
        let rest = content[cursor..].trim_start();
        if let Some(inner) = rest.strip_prefix('(') {
            if let Some(title) = read_js_string_literal(inner.trim_start()) {
                titles.push(title);
            }
        }

        idx += block.len();
    }

    titles
}

fn is_js_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn prev_char(content: &str, idx: usize) -> char {
    content[..idx].chars().next_back().unwrap_or(' ')
}

fn next_char_len(content: &str, idx: usize) -> usize {
    content[idx..].chars().next().map_or(1, |c| c.len_utf8())
}

/// Index of the `)` matching the `(` at `open`, ignoring parentheses inside
/// string literals. Returns `None` if unbalanced.
fn matching_paren(content: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut chars = content[open..].char_indices();
    while let Some((offset, c)) = chars.next() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + offset);
                }
            }
            '\'' | '"' | '`' => {
                // Skip the literal wholesale so its parens do not count.
                let quote = c;
                while let Some((_, inner)) = chars.next() {
                    if inner == '\\' {
                        chars.next();
                        continue;
                    }
                    if inner == quote {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Read a single JavaScript string literal from the start of `s`, decoding the
/// standard escapes. Returns `None` if `s` does not start with a quote, or if
/// the literal is a template containing `${…}` interpolation (whose runtime
/// value is not knowable from the source).
fn read_js_string_literal(s: &str) -> Option<String> {
    let mut chars = s.chars();
    let quote = chars.next()?;
    if quote != '\'' && quote != '"' && quote != '`' {
        return None;
    }
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let escaped = chars.next()?;
                out.push(match escaped {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    '0' => '\0',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'v' => '\u{b}',
                    // \', \", \`, \\, \/ and any other escape stand for the
                    // character itself.
                    other => other,
                });
            }
            '$' if quote == '`' => {
                // Interpolation makes the title unknowable at lint time.
                if chars.clone().next() == Some('{') {
                    return None;
                }
                out.push('$');
            }
            c if c == quote => return Some(out),
            c => out.push(c),
        }
    }
    None
}

fn check_file_paths(file: &StatusFile, result: &mut LintResult, repo_root: Option<&Path>) {
    let repo_root = match repo_root {
        Some(r) => r,
        None => return,
    };

    let milestones = match executable_milestone_section(file) {
        Some(m) => m,
        None => return,
    };

    for milestone in &milestones.subsections {
        let key_files = match milestone.subsections.iter().find(|s| s.title == "Key Source Files") {
            Some(k) => k,
            None => continue,
        };

        for file_entry in &key_files.file_paths {
            let full_path = repo_root.join(&file_entry.path);
            if !full_path.exists() {
                result.error(
                    format!("Path '{}' does not exist", file_entry.path),
                    Some(file_entry.line),
                );
            }
        }
    }
}

fn executable_milestone_section(file: &StatusFile) -> Option<&super::parser::Section> {
    file.find_section("Milestones")
        .or_else(|| file.find_section("Milestone Content"))
}

// ---------------------------------------------------------------------------
// Issue files (`ah-lib/specs/Issue-Files.md`)
// ---------------------------------------------------------------------------
//
// An issue file is the same kind of document as a milestone file — an org tree
// with a property drawer — so it runs through the parser above unchanged. What
// differs is the rule set, and it is grouped into the four families
// `ah-lib/specs/Milestones-Files.md` § "Validation Rules" uses, because the two
// artifacts now share a property syntax and a reader who knows one should not
// have to learn a second taxonomy:
//
//   * property-syntax validation — drawers, never `#+PROPERTY:`
//   * structure validation       — title, `* Issue`, the required sections
//   * property validation        — the vocabulary, the qualifier, the date
//   * naming validation          — `YYYY-MM-DD-<kebab-case-slug>.org`
//
// POSTURE. `Issue-Files.md` § "Posture" is explicit: advisory where the corpus
// already has a backlog, failing where it does not — a rule at zero violations
// fails, "and failing is what keeps them at zero". The posture is a function of
// the MEASURED corpus, so it has to be re-read whenever the corpus moves, and
// the corpus moved: `3b69f3f651` converted `issues/` and cleared two of the
// three backlogs the specification was written against. Re-measured over the 42
// live `.org` files:
//
//   * missing `* Evidence` sections        — 8 of 52 → **0 of 42**, so FAILING
//   * copied `(optional)` parentheticals   — 18 of 52 → **0 of 42**, so FAILING
//   * misfiled `:observed_in:` repository  — 5 of 52 → **3 of 42**, so advisory
//
// `:observed_in:` ownership is the only rule left with a live backlog, and so
// the only one this module reports as a warning. Closing its three means moving
// files into the `platform` submodule, which is why the backlog is real rather
// than a number the implementation chose. The `deprecated-format` marker on a
// `.md` is advisory too, but it is a marker on the format rather than a rule
// about the record.

/// The closed `:status:` vocabulary, in lifecycle order.
///
/// There is no terminal value, and that is not an oversight: closing an issue
/// is deleting its file (`Issue-Files.md` § "Closure Is Deletion"), so `fixed`,
/// `invalid`, `wont_fix`, `duplicate` and `closed` describe a condition in which
/// the record has no file.
const ISSUE_STATUS_VALUES: [&str; 3] = ["filed", "open", "in_progress"];

/// The four required properties, in the order the drawer must list them.
const ISSUE_REQUIRED_PROPERTIES: [&str; 4] = ["status", "recorded", "observed_in", "area"];

/// The word bound on a `:status:` qualifier.
///
/// `Issue-Files.md` § "The qualifier": a qualifier longer than this "is a body
/// section wearing a property".
const ISSUE_QUALIFIER_WORD_BOUND: usize = 30;

/// Section headings an issue file may carry before `* Related`, in order.
///
/// `* Suggested direction` is the only optional one. Anything else belongs
/// after `* Related` (`Issue-Files.md` § "Required sections").
const ISSUE_SECTIONS_IN_ORDER: [&str; 6] = [
    "Issue",
    "Observed",
    "Expected",
    "Evidence",
    "Suggested direction",
    "Related",
];

/// Sections that must be present and non-empty.
const ISSUE_REQUIRED_SECTIONS: [&str; 4] = ["Observed", "Expected", "Evidence", "Related"];

/// Run every issue-file rule on a parsed `.org` issue.
///
/// `check_paths` turns on `:area:` path existence, opt-in for the reason the
/// sibling spec makes the equivalent check opt-in: the pre-commit hook must stay
/// fast and must not fail on a path a record legitimately names ahead of time.
pub fn lint_issue(file: &StatusFile, file_path: &Path, check_paths: bool) -> LintResult {
    let mut result = LintResult::default();
    let repo_root = find_repo_root(file_path);

    // Naming validation.
    let filename_date = check_issue_name(file_path, &mut result);

    // Property-syntax validation.
    check_no_inline_properties(file, &mut result);
    let issue_section = check_issue_drawer(file, &mut result);

    // Structure validation.
    check_issue_title(file, &mut result);
    check_issue_sections(file, &mut result);

    // Property validation.
    if let Some(section) = issue_section {
        check_issue_properties(section, filename_date.as_deref(), &mut result);
        check_issue_ownership(section, repo_root.as_deref(), &mut result);
        if check_paths {
            check_issue_area_paths(section, repo_root.as_deref(), &mut result);
        }
    }

    result
}

/// Naming validation: `YYYY-MM-DD-<kebab-case-slug>.org`.
///
/// Returns the filename's date when the name carries one, so the
/// date-agreement rule has something to compare `:recorded:` against even when
/// the slug is malformed.
fn check_issue_name(file_path: &Path, result: &mut LintResult) -> Option<String> {
    let name = file_path.file_name().unwrap_or_default().to_string_lossy().to_string();
    let pattern = Regex::new(r"^(\d{4}-\d{2}-\d{2})-([a-z0-9]+(-[a-z0-9]+)*)\.(org|md)$").unwrap();
    match pattern.captures(&name) {
        Some(captures) => {
            let date = captures.get(1).map(|m| m.as_str().to_string());
            if let Some(ref date) = date {
                if parse_iso_date(date).is_none() {
                    result.error(
                        format!(
                            "Issue file name '{name}' carries '{date}', which is not a calendar \
                             date; the name is YYYY-MM-DD-<kebab-case-slug>"
                        ),
                        Some(1),
                    );
                }
            }
            date
        }
        None => {
            result.error(
                format!(
                    "Issue file name '{name}' does not match YYYY-MM-DD-<kebab-case-slug> over \
                     [a-z0-9-]"
                ),
                Some(1),
            );
            Regex::new(r"^(\d{4}-\d{2}-\d{2})-")
                .unwrap()
                .captures(&name)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().to_string())
        }
    }
}

/// Property-syntax validation: exactly one `* Issue` section, carrying a
/// `:PROPERTIES:` drawer whose every line is a `:key: value` pair.
fn check_issue_drawer<'a>(
    file: &'a StatusFile,
    result: &mut LintResult,
) -> Option<&'a super::parser::Section> {
    let sections: Vec<&super::parser::Section> =
        file.sections.iter().filter(|s| s.level == 1 && s.title == "Issue").collect();
    match sections.len() {
        0 => {
            result.error("Missing required section: * Issue", None);
            return None;
        }
        1 => {}
        count => {
            result.error(
                format!("Found {count} '* Issue' sections; an issue file carries exactly one"),
                sections.get(1).map(|s| s.line),
            );
        }
    }

    let section = sections[0];
    if section.properties.is_empty() {
        result.error(
            "The '* Issue' section carries no :PROPERTIES: drawer",
            Some(section.line),
        );
    }
    for stray in &section.drawer_stray_lines {
        result.error(
            format!(
                "The '* Issue' property drawer holds '{}', which is not a ':key: value' pair; a \
                 drawer is one line per property, so a value cannot span a line",
                stray.text
            ),
            Some(stray.line),
        );
    }
    Some(section)
}

/// Structure validation: the first non-blank line is a `#+TITLE:` with a
/// non-empty value.
fn check_issue_title(file: &StatusFile, result: &mut LintResult) {
    match file.title.as_deref().map(str::trim) {
        None | Some("") => {
            result.error(
                "Missing #+TITLE: a one-line statement of the defect",
                Some(1),
            );
            return;
        }
        Some(_) => {}
    }

    let first_non_blank = file.lines.iter().position(|line| !line.trim().is_empty());
    match (first_non_blank, file.title_line) {
        (Some(index), Some(title_line)) if index + 1 != title_line => result.error(
            format!(
                "The first non-blank line is '{}', not the #+TITLE line",
                file.lines[index].trim()
            ),
            Some(index + 1),
        ),
        _ => {}
    }
}

/// Structure validation: the required sections, their order, their content,
/// and the `(optional)` parenthetical the guide's template taught authors to
/// copy.
fn check_issue_sections(file: &StatusFile, result: &mut LintResult) {
    let top_level: Vec<&super::parser::Section> =
        file.sections.iter().filter(|s| s.level == 1).collect();

    for section in &top_level {
        if section.title != "Suggested direction"
            && section.title.to_lowercase().starts_with("suggested direction")
        {
            // FAILING, not advisory. 18 of 52 live Markdown files copied
            // `(optional)` out of `Recording-Issues.md`'s template, which is
            // why `Issue-Files.md` § "Posture" chose advisory for this rule —
            // but the conversion at `3b69f3f651` cleared that backlog to **0
            // of 42**, and the posture's own rule is that a rule with no
            // backlog fails, "and failing is what keeps them at zero". Left
            // advisory it regresses silently on the next record written from a
            // stale template, which is the whole failure class this rule
            // exists to close. Matched by equality and not by prefix on
            // purpose — a prefix match accepts the exact defect.
            result.error(
                format!(
                    "Section heading '* {}' carries a parenthetical: the heading is exactly \
                     '* Suggested direction'; '(optional)' is an instruction to the author, not \
                     part of the name",
                    section.title
                ),
                Some(section.line),
            );
        }
    }

    let canonical = |title: &str| -> String {
        if title.to_lowercase().starts_with("suggested direction") {
            "Suggested direction".to_string()
        } else {
            title.to_string()
        }
    };

    for required in ISSUE_REQUIRED_SECTIONS {
        let found = top_level.iter().find(|s| canonical(&s.title) == required);
        match found {
            // `* Evidence` used to be advisory here, for the backlog
            // `Issue-Files.md` § "Posture" measured: 8 of 52 live files had no
            // `## Evidence` section. The conversion cleared it to **0 of 42**,
            // so by the posture's own rule the clause fails — a record filed
            // without the command that produced the observation is a record
            // nobody else can reproduce, and an advisory posture over an empty
            // backlog is how that comes back.
            None => result.error(format!("Missing required section: * {required}"), None),
            Some(section) if issue_section_is_empty(section) => result.error(
                format!("Required section '* {required}' is empty"),
                Some(section.line),
            ),
            Some(_) => {}
        }
    }

    if let Some(section) = top_level.iter().find(|s| canonical(&s.title) == "Suggested direction") {
        if issue_section_is_empty(section) {
            result.error(
                "Section '* Suggested direction' is empty: an absent optional section is absent, \
                 not stubbed",
                Some(section.line),
            );
        }
    }

    // Order: the listed sections appear in the table's order, and anything
    // unlisted appears after `* Related`.
    let mut last_rank: Option<usize> = None;
    let mut related_seen = false;
    for section in &top_level {
        let title = canonical(&section.title);
        let rank = ISSUE_SECTIONS_IN_ORDER.iter().position(|known| *known == title);
        match rank {
            Some(rank) => {
                if let Some(last) = last_rank {
                    if rank < last {
                        result.error(
                            format!(
                                "Section '* {}' is out of order: the order is {}",
                                section.title,
                                ISSUE_SECTIONS_IN_ORDER.join(", ")
                            ),
                            Some(section.line),
                        );
                    }
                }
                last_rank = Some(rank.max(last_rank.unwrap_or(0)));
                if title == "Related" {
                    related_seen = true;
                }
            }
            None if !related_seen => result.error(
                format!(
                    "Section '* {}' is not one of the issue sections and appears before \
                     '* Related'; unlisted sections are permitted only after it",
                    section.title
                ),
                Some(section.line),
            ),
            None => {}
        }
    }
}

/// Whether a section carries nothing: no prose of its own and no subsections.
///
/// A section whose body is entirely subsections is not empty — the corpus does
/// that (`* Observed` split into `** 1.` / `** 2.`), and treating it as empty
/// would make the rule fire on a conformant file.
fn issue_section_is_empty(section: &super::parser::Section) -> bool {
    if !section.subsections.is_empty() {
        return false;
    }
    let mut in_drawer = false;
    for line in &section.content {
        let trimmed = line.text.trim();
        if trimmed.eq_ignore_ascii_case(":PROPERTIES:") {
            in_drawer = true;
            continue;
        }
        if in_drawer {
            if trimmed.eq_ignore_ascii_case(":END:") {
                in_drawer = false;
            }
            continue;
        }
        if !trimmed.is_empty() {
            return false;
        }
    }
    true
}

/// Property validation: the four required properties present, in order, each
/// non-empty; the `:status:` vocabulary and its qualifier bound; and
/// `:recorded:` parsing as a date equal to the filename's.
fn check_issue_properties(
    section: &super::parser::Section,
    filename_date: Option<&str>,
    result: &mut LintResult,
) {
    for required in ISSUE_REQUIRED_PROPERTIES {
        match section.properties.get(required) {
            None => result.error(
                format!("Missing required property ':{required}:' in the '* Issue' drawer"),
                Some(section.line),
            ),
            Some(property) if property.value.trim().is_empty() => result.error(
                format!("Property ':{required}:' is empty"),
                Some(property.line),
            ),
            Some(_) => {}
        }
    }

    // Order. Only the required four are ordered; anything else is permitted
    // after them, and the drawer stays extensible.
    let present: Vec<&String> = section
        .property_order
        .iter()
        .filter(|key| ISSUE_REQUIRED_PROPERTIES.contains(&key.as_str()))
        .collect();
    let expected: Vec<&str> = ISSUE_REQUIRED_PROPERTIES
        .iter()
        .copied()
        .filter(|required| present.iter().any(|key| key.as_str() == *required))
        .collect();
    if present.iter().map(|key| key.as_str()).collect::<Vec<_>>() != expected {
        result.error(
            format!(
                "The required properties are out of order: found {}, expected {}",
                present.iter().map(|key| format!(":{key}:")).collect::<Vec<_>>().join(" "),
                expected.iter().map(|key| format!(":{key}:")).collect::<Vec<_>>().join(" "),
            ),
            Some(section.line),
        );
    }
    let first_extra = section
        .property_order
        .iter()
        .position(|key| !ISSUE_REQUIRED_PROPERTIES.contains(&key.as_str()));
    let last_required = section
        .property_order
        .iter()
        .rposition(|key| ISSUE_REQUIRED_PROPERTIES.contains(&key.as_str()));
    if let (Some(extra), Some(required)) = (first_extra, last_required) {
        if extra < required {
            result.error(
                format!(
                    "Additional property ':{}:' appears before the four required properties; \
                     extras are permitted only after them",
                    section.property_order[extra]
                ),
                Some(section.line),
            );
        }
    }

    if let Some(status) = section.properties.get("status") {
        let value = status.value.trim();
        let mut tokens = value.split_whitespace();
        let token = tokens.next().unwrap_or_default();
        if !ISSUE_STATUS_VALUES.contains(&token) {
            result.error(
                format!(
                    "Invalid :status: '{token}'; the closed vocabulary is {}. Closure is \
                     deletion, so there is no terminal value",
                    ISSUE_STATUS_VALUES.join(", ")
                ),
                Some(status.line),
            );
        }
        let qualifier_words = value.split_whitespace().skip(1).count();
        if qualifier_words > ISSUE_QUALIFIER_WORD_BOUND {
            result.error(
                format!(
                    "The :status: qualifier runs {qualifier_words} words, over the bound of \
                     {ISSUE_QUALIFIER_WORD_BOUND}; a longer one is a body section wearing a \
                     property"
                ),
                Some(status.line),
            );
        }
    }

    if let Some(recorded) = section.properties.get("recorded") {
        let value = recorded.value.trim();
        match parse_iso_date(value) {
            None => result.error(
                format!(":recorded: '{value}' does not parse as a YYYY-MM-DD date"),
                Some(recorded.line),
            ),
            Some(_) => {
                if let Some(filename_date) = filename_date {
                    if value != filename_date {
                        result.error(
                            format!(
                                ":recorded: '{value}' does not equal the filename's date \
                                 '{filename_date}'"
                            ),
                            Some(recorded.line),
                        );
                    }
                }
            }
        }
    }
}

/// Property validation: `:observed_in:` names the repository whose `issues/`
/// holds the file (`Issue-Files.md` § "Repository Ownership", rule 2).
///
/// Advisory, because the rule lands with a backlog: 5 of 52 live files were
/// measured mis-filed, the destination exists, and nothing resolved it for the
/// agent.
///
/// The comparison is deliberately NOT against the repository the linter was
/// invoked in. A record legitimately names a repository it is not stored in
/// whenever that repository has no `issues/` reachable from this workspace —
/// which is most of them — so an invocation-root comparison would pass every
/// mis-filing and fail every legitimate record.
fn check_issue_ownership(
    section: &super::parser::Section,
    repo_root: Option<&Path>,
    result: &mut LintResult,
) {
    let Some(observed_in) = section.properties.get("observed_in") else {
        return;
    };
    let Some(named) = observed_in_repository(&observed_in.value) else {
        return;
    };
    let Some(repo_root) = repo_root else {
        return;
    };

    // The file's own repository is the one whose `.git` the walk up from it
    // found first, and its name is that directory's name.
    let own_repository = repo_root.file_name().map(|name| name.to_string_lossy().to_string());
    if own_repository.as_deref() == Some(named.as_str()) {
        // The record names the repository it is stored in. Nothing to resolve.
        return;
    }

    let candidate = repo_root.join(&named);
    let is_nested_repository = candidate.join(".git").exists();
    let has_own_issues = candidate.join("issues").is_dir();
    if !is_nested_repository || !has_own_issues {
        // Nothing in this workspace resolves the named repository to a
        // destination, so the file is where it has to be. This is the clause
        // that makes the rule decidable rather than a judgement call, and it is
        // why the comparison is not against the invoking repository: a record
        // legitimately names a repository it is not stored in whenever that
        // repository has no `issues/` reachable from here.
        return;
    }

    result.warning(
        format!(
            ":observed_in: names '{named}', whose own issues/ is reachable at {}; the owning \
             repository's issues/ is where the file belongs",
            candidate.join("issues").display()
        ),
        Some(observed_in.line),
    );
}

/// The repository name `:observed_in:` leads with.
///
/// The first whitespace-delimited token, with the decoration the corpus
/// actually carries removed: backticks, and the trailing comma a record uses
/// when the cell continues into a campaign name rather than a sha.
fn observed_in_repository(value: &str) -> Option<String> {
    let token = value.split_whitespace().next()?;
    let token = token.trim_matches(|c: char| c == '`' || c == ',' || c == ';' || c == '"');
    if token.is_empty() || token.contains('/') || token.contains('\\') || token.contains("..") {
        return None;
    }
    Some(token.to_string())
}

/// `:area:` path existence, opt-in under `--check-paths`.
///
/// Only entries that look like repository paths are checked: `:area:` is
/// specified as "one or more paths or subsystem names", and a subsystem name is
/// not a path that can be made to exist.
fn check_issue_area_paths(
    section: &super::parser::Section,
    repo_root: Option<&Path>,
    result: &mut LintResult,
) {
    let (Some(area), Some(repo_root)) = (section.properties.get("area"), repo_root) else {
        return;
    };
    for candidate in area_path_candidates(&area.value) {
        if !repo_root.join(&candidate).exists() {
            result.error(
                format!(
                    ":area: names '{candidate}', which does not exist in the owning repository"
                ),
                Some(area.line),
            );
        }
    }
}

/// The path-shaped entries of an `:area:` value.
fn area_path_candidates(value: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    for token in value.split([',', ';']) {
        for word in token.split_whitespace() {
            let word = word.trim_matches(|c: char| {
                c == '`' || c == '.' || c == ',' || c == ';' || c == '(' || c == ')'
            });
            if word.contains('/') && !word.contains("://") {
                candidates.push(word.to_string());
            }
        }
    }
    candidates
}

/// Parse a `YYYY-MM-DD` value as a calendar date.
fn parse_iso_date(value: &str) -> Option<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d").ok()
}

/// Run every Markdown-era issue rule on a `.md` file under `issues/`.
///
/// `Issue-Files.md` § "Planned changes" § "Whether `.md` is accepted during the
/// migration": accepted and marked. Rejecting outright "would make every
/// unconverted file unconfirmable the moment the structural bar lands, which
/// turns a format change into 52 silent losses of `issue.confirmed`".
///
/// WHAT DRIVES THE SWITCH. `Issue-Files.md` § "Planned changes" carries the
/// table this function implements, under "What \"after the migration\" means,
/// stated so the rule is decidable". It says so because an earlier wording —
/// a `.md` is rejected "when `issues/` holds no `.md`" — is vacuous: counted
/// with the file under test included, a `.md` is always evidence that its own
/// directory holds one, so every `.md` would supply its own exemption and the
/// rejection could never fire. The specification now names the three states of
/// the surrounding directory rather than leaving this function to interpret
/// it, which matters because an interpretation living only in code is one the
/// next reader of the specification will not find. Through
/// [`markdown_window_is_open`]:
///
///  * a directory that holds another unconverted `.md` is mid-migration, and
///    this file is accepted;
///  * a directory that holds no `.org` issue at all has not been converted, and
///    this file is accepted — which is what keeps a repository whose whole
///    corpus is still Markdown (`platform/issues/` holds exactly one file)
///    advisory rather than red;
///  * a lone `.md` in a directory whose corpus is already `.org` is the
///    post-migration regression the rule exists to catch, and it is rejected.
///
/// All three are the state of the directory, and none is a flag somebody can
/// forget to flip.
pub fn lint_markdown_issue(content: &str, file_path: &Path, check_paths: bool) -> LintResult {
    let mut result = LintResult::default();
    let repo_root = find_repo_root(file_path);
    let filename_date = check_issue_name(file_path, &mut result);

    if !markdown_window_is_open(file_path) {
        result.error(
            format!(
                "{} is Markdown and every other issue beside it has been converted: an issue is \
                 a bare YYYY-MM-DD-<slug>.org under issues/ (ah-lib/specs/Issue-Files.md). A \
                 format with two spellings is two formats",
                file_path.file_name().unwrap_or_default().to_string_lossy()
            ),
            Some(1),
        );
    } else {
        result.warning(
            "deprecated-format: this issue is still Markdown. Convert it to a bare \
             YYYY-MM-DD-<slug>.org with a '* Issue' property drawer \
             (ah-lib/specs/Issue-Files.md § \"Planned changes\")",
            Some(1),
        );
    }

    let lines: Vec<&str> = content.lines().collect();

    // Title: the first non-blank line is an `# ` heading with a value.
    match lines.iter().find(|line| !line.trim().is_empty()) {
        Some(line) if line.trim_start().starts_with("# ") && line.trim().len() > 2 => {}
        Some(line) => result.error(
            format!(
                "The first non-blank line is '{}', not a '# <defect>' title",
                line.trim()
            ),
            Some(1),
        ),
        None => result.error("Missing '# <defect>' title", Some(1)),
    }

    // The four header rows, in order, each with a value.
    let rows = markdown_header_rows(&lines);
    let order: Vec<&str> = rows.iter().map(|(name, _, _)| name.as_str()).collect();
    for (index, required) in ["Status", "Recorded", "Observed in", "Area"].iter().enumerate() {
        match rows.iter().find(|(name, _, _)| name == required) {
            None => result.error(
                format!("Missing required header row '| {required} |'"),
                Some(1),
            ),
            Some((_, value, line)) if value.trim().is_empty() => {
                result.error(format!("Header row '{required}' is empty"), Some(*line))
            }
            Some((_, _, line)) => {
                if order.iter().position(|name| name == required) != Some(index) && order.len() == 4
                {
                    result.error(
                        format!(
                            "Header row '{required}' is out of order: the order is Status, \
                             Recorded, Observed in, Area"
                        ),
                        Some(*line),
                    );
                }
            }
        }
    }

    if let Some((_, value, line)) = rows.iter().find(|(name, _, _)| name == "Status") {
        let token = value.split_whitespace().next().unwrap_or_default();
        let token = token.replace('-', "_");
        if !ISSUE_STATUS_VALUES.contains(&token.as_str()) {
            result.error(
                format!(
                    "Invalid Status '{token}'; the closed vocabulary is {}. Closure is deletion, \
                     so there is no terminal value",
                    ISSUE_STATUS_VALUES.join(", ")
                ),
                Some(*line),
            );
        }
        let qualifier_words = value.split_whitespace().skip(1).count();
        if qualifier_words > ISSUE_QUALIFIER_WORD_BOUND {
            result.error(
                format!(
                    "The Status qualifier runs {qualifier_words} words, over the bound of \
                     {ISSUE_QUALIFIER_WORD_BOUND}"
                ),
                Some(*line),
            );
        }
    }

    if let Some((_, value, line)) = rows.iter().find(|(name, _, _)| name == "Recorded") {
        let value = value.trim();
        match parse_iso_date(value) {
            None => result.error(
                format!("Recorded '{value}' does not parse as a YYYY-MM-DD date"),
                Some(*line),
            ),
            Some(_) => {
                if let Some(ref filename_date) = filename_date {
                    if value != filename_date {
                        result.error(
                            format!(
                                "Recorded '{value}' does not equal the filename's date \
                                 '{filename_date}'"
                            ),
                            Some(*line),
                        );
                    }
                }
            }
        }
    }

    if let (Some((_, value, line)), Some(repo_root)) = (
        rows.iter().find(|(name, _, _)| name == "Observed in"),
        repo_root.as_deref(),
    ) {
        if let Some(named) = observed_in_repository(value) {
            let own = repo_root.file_name().map(|name| name.to_string_lossy().to_string());
            let candidate = repo_root.join(&named);
            if own.as_deref() != Some(named.as_str())
                && candidate.join(".git").exists()
                && candidate.join("issues").is_dir()
            {
                result.warning(
                    format!(
                        "Observed in names '{named}', whose own issues/ is reachable at {}",
                        candidate.join("issues").display()
                    ),
                    Some(*line),
                );
            }
        }
    }

    // The same required sections, as `##` headings.
    let headings: Vec<(String, usize)> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            line.trim_start()
                .strip_prefix("## ")
                .map(|title| (title.trim().to_string(), index + 1))
        })
        .collect();
    for (title, line) in &headings {
        if title != "Suggested direction" && title.to_lowercase().starts_with("suggested direction")
        {
            // Failing, for the same reason the org arm's is: the posture is one
            // answer per RULE, not one per spelling of the format. The
            // deprecated-format marker below is the advisory part of reading a
            // `.md`; the rules themselves are the rules.
            result.error(
                format!(
                    "Section heading '## {title}' carries a parenthetical: the heading is exactly \
                     '## Suggested direction'"
                ),
                Some(*line),
            );
        }
    }
    for required in ISSUE_REQUIRED_SECTIONS {
        if !headings.iter().any(|(title, _)| title == required) {
            result.error(format!("Missing required section: ## {required}"), None);
        }
    }

    let _ = check_paths; // `:area:` has no drawer to read in the Markdown era.
    result
}

/// Whether the migration window is still open for this Markdown issue.
///
/// Open while another `.md` sits beside it, or while the directory holds no
/// `.org` issue at all. Closed — so the file is rejected — only for a lone
/// `.md` in a directory whose corpus has already been converted. See
/// [`lint_markdown_issue`] for why the condition is read this way.
fn markdown_window_is_open(file_path: &Path) -> bool {
    let Some(dir) = file_path.parent() else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut other_markdown = 0_usize;
    let mut org_issues = 0_usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path == file_path || !path.is_file() {
            continue;
        }
        match path.extension().and_then(|e| e.to_str()) {
            Some("md") => other_markdown += 1,
            Some("org") => org_issues += 1,
            _ => {}
        }
    }
    other_markdown > 0 || org_issues == 0
}

/// The `| Name | Value |` rows of a Markdown issue's header table, in document
/// order.
///
/// The table is the rows before the first `##`, which is the measurement
/// `Issue-Files.md` records: read against the header table only, the corpus
/// carries exactly the four rows plus `Narrowed`, and the column headers of
/// evidence tables in the body are not header rows.
fn markdown_header_rows(lines: &[&str]) -> Vec<(String, String, usize)> {
    let mut rows = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") {
            break;
        }
        if !trimmed.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = trimmed.trim_matches('|').split('|').collect();
        if cells.len() < 2 {
            continue;
        }
        let name = cells[0].trim();
        if name.is_empty() || name.chars().all(|c| c == '-' || c == ':' || c == ' ') {
            continue;
        }
        rows.push((name.to_string(), cells[1].trim().to_string(), index + 1));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::super::parser::StatusFile;
    use super::*;
    use std::path::PathBuf;

    /// The shipped milestone-file schema, resolved the way `ah lint` resolves
    /// it without an overlay.
    fn shipped_schema() -> oq_core::Schema {
        let text = ah_lib_loader::AhLib::embedded()
            .load_path(MILESTONES_SCHEMA_ASSET)
            .expect("the shipped milestone-file schema resolves");
        load_milestones_schema(&text).expect("the shipped milestone-file schema compiles")
    }

    fn lint_content(content: &str) -> LintResult {
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        lint(
            &file,
            &PathBuf::from("test.status.org"),
            false,
            false,
            &shipped_schema(),
        )
        .unwrap()
    }

    fn lint_content_with_tests(content: &str) -> LintResult {
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        lint(
            &file,
            &PathBuf::from("test.status.org"),
            true,
            false,
            &shipped_schema(),
        )
        .unwrap()
    }

    /// FM1: the schema-backed lint reproduces the pre-oq lint suite exactly.
    ///
    /// `legacy-diagnostics.json` was written by the hand-written rule functions
    /// (`check_title` … `check_no_prohibited_sections`, plus the unchanged
    /// `#+PROPERTY:` and Verification rules) before they were removed, over
    /// inline, wiki-root, split-page and refinement-ledger fixtures, each in an
    /// LF and a CRLF variant. Every error and warning — rule ID, line and
    /// message — must come back in the same order from the declarative schema.
    /// The Verification field diagnostics now carry the `verification.entry`
    /// rule ID they moved to; `spec-changes.record`, added after the baseline,
    /// is left out of the comparison and counted on its own.
    ///
    /// @tag milestones-lint
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_milestone_lint_reproduces_the_legacy_baseline() {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/milestone-lint-parity");
        let baseline: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("legacy-diagnostics.json")).unwrap(),
        )
        .unwrap();
        let schema = shipped_schema();
        let as_json = |rule_id: &Option<String>, line: Option<usize>, message: &str| serde_json::json!({"rule_id": rule_id, "line": line, "message": message});
        let mut checked = 0;
        let mut diagnostics = 0;
        let mut spec_changes = 0;
        for (key, expected) in baseline.as_object().unwrap() {
            let (name, variant) = key.split_once('#').unwrap_or((key.as_str(), ""));
            let path = dir.join(name);
            let mut content = std::fs::read_to_string(&path).unwrap();
            if variant == "crlf" {
                content = content.replace('\n', "\r\n");
            }
            let file = StatusFile::parse(&content, &path).unwrap();
            let mut result = lint(&file, &path, false, false, &schema).unwrap();
            let before = result.warnings.len();
            result
                .warnings
                .retain(|w| w.rule_id.as_deref() != Some(SPEC_CHANGES_RECORD_RULE));
            if before != result.warnings.len() {
                assert!(name.starts_with("fleet-plan-snapshot"), "{key}");
                spec_changes += before - result.warnings.len();
            }
            let errors: Vec<_> =
                result.errors.iter().map(|e| as_json(&e.rule_id, e.line, &e.message)).collect();
            let warnings: Vec<_> = result
                .warnings
                .iter()
                .map(|w| as_json(&w.rule_id, w.line, &w.message))
                .collect();
            assert_eq!(
                serde_json::Value::from(errors),
                expected["errors"],
                "{key} errors"
            );
            assert_eq!(
                serde_json::Value::from(warnings),
                expected["warnings"],
                "{key} warnings"
            );
            diagnostics += result.errors.len() + result.warnings.len();
            checked += 1;
        }
        // Vacuity guard: twelve fixtures in two line-ending variants, with
        // diagnostics from every schema rule and the Rust-side rules.
        assert_eq!(checked, 24);
        assert_eq!(diagnostics, 104);
        // The snapshot's 40 unstructured or incomplete records, in both
        // line-ending variants.
        assert_eq!(spec_changes, 80);
    }

    /// Verifies that linter reports missing #+TITLE error.
    #[test]
    #[serial_test::parallel(env)]
    fn test_missing_title() {
        let result = lint_content("* Document\n");
        assert!(result.errors.iter().any(|e| e.message.contains("TITLE")));
    }

    /// Verifies that linter reports error for inline #+PROPERTY usage.
    #[test]
    #[serial_test::parallel(env)]
    fn test_inline_property_error() {
        let content = r#"#+TITLE: Test Status
#+PROPERTY: next_steps Do something

* Document
"#;
        let result = lint_content(content);
        assert!(result.errors.iter().any(|e| e.message.contains("#+PROPERTY")));
    }

    /// Verifies that linter reports missing "* Document" section.
    #[test]
    #[serial_test::parallel(env)]
    fn test_missing_document_section() {
        let content = r#"#+TITLE: Test Status

* Introduction
  :PROPERTIES:
  :initiative_goals: Test goals
  :related_specs: None
  :END:

* Milestones
"#;
        let result = lint_content(content);
        assert!(result.errors.iter().any(|e| e.message.contains("* Document")));
    }

    /// Verifies that linter accepts a valid minimal status file.
    #[test]
    #[serial_test::parallel(env)]
    fn test_valid_minimal_file() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Test goals
  :related_specs: None
  :END:

* Milestones

** M0: Initial
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Something

*** Verification
    - test_name: test_something
      description: Tests something
      status: pending
"#;
        let result = lint_content(content);
        assert!(
            result.errors.is_empty(),
            "Expected no errors, got: {:?}",
            result.errors
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_valid_wiki_root_with_milestone_index() {
        let content = r#"#+TITLE: Test Milestones

* Document
  :PROPERTIES:
  :next_steps: Implement M0
  :last_updated: 2026-06-29
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Test goals
  :related_specs: None
  :END:

** Specification References
   This is navigation, not an executable milestone.

* Milestone Index
  | Milestone | Title | Status | Depends on | Page |
  |---|---|---|---|---|
  | M0 | Bootstrap | planned | None | [[./milestones/M000-bootstrap.milestones.org][M0]] |
"#;
        let result = lint_content(content);
        assert!(
            result.errors.is_empty(),
            "Expected no errors, got: {:?}",
            result.errors
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_valid_wiki_root_with_milestone_groups() {
        let content = r#"#+TITLE: Test Milestones

* Document
  :PROPERTIES:
  :next_steps: Implement M0
  :last_updated: 2026-06-29
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Test goals
  :related_specs: None
  :END:

* Milestone Groups
** Foundation
  | Milestone | Status | Depends on | Page |
  |---|---|---|---|
  | M0 | planned | None | [[./milestones/M000-bootstrap.milestones.org][M0: Bootstrap]] |
"#;
        let result = lint_content(content);
        assert!(
            result.errors.is_empty(),
            "Expected no errors, got: {:?}",
            result.errors
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_valid_split_milestone_detail_page() {
        let content = r#"#+TITLE: M8B: Persistent Storage

* Split Milestone Page
  :PROPERTIES:
  :milestone_id: M8B
  :milestone_order: 9
  :milestone_index: ../../Implementation.milestones.org
  :END:

** Spec References
   Navigation only.

* Milestone Content
** M8B: Persistent Storage
   :PROPERTIES:
   :status: planned
   :depends_on: M8
   :END:

*** Deliverables
    - [ ] Persist storage

*** Verification
    - test_name: test_storage
      description: Tests storage
      status: pending

*** Required Test Roots
    - verification roots:
      - `test_storage`
"#;
        let result = lint_content(content);
        assert!(
            result.errors.is_empty(),
            "Expected no errors, got: {:?}",
            result.errors
        );
    }

    /// Verifies that linter rejects non-ISO date formats.
    #[test]
    #[serial_test::parallel(env)]
    fn test_invalid_date_format() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 12/15/2025
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones
"#;
        let result = lint_content(content);
        assert!(result.errors.iter().any(|e| e.message.contains("Invalid date format")));
    }

    /// The optional `* Document` `:manager:` property names the campaign
    /// manager as `@<alias>` (`ah-lib/specs/Milestones-Files.md` "Mandatory
    /// Properties"). One document, one mutated value per case: a well-formed
    /// alias, an empty value and an absent key are accepted; a bare name and
    /// a multi-token value are each rejected with exactly one
    /// `document.manager` diagnostic on the property's line.
    ///
    /// @tag milestones-lint
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_document_manager_alias_is_validated() {
        let with_manager = |line: &str| {
            format!(
                "#+TITLE: Test Milestones\n\n* Document\n  :PROPERTIES:\n  :next_steps: x\n  \
                 :last_updated: 2026-11-14\n  :current_milestone: M0\n{line}  :END:\n\n\
                 * Introduction\n  :PROPERTIES:\n  :initiative_goals: x\n  :related_specs: x\n  \
                 :END:\n\n* Milestones\n"
            )
        };
        for accepted in ["  :manager: @fm-mgr\n", "  :manager:\n", ""] {
            let result = lint_content(&with_manager(accepted));
            assert!(
                result.errors.is_empty() && result.warnings.is_empty(),
                "{accepted:?}: {:?} {:?}",
                result.errors,
                result.warnings
            );
        }
        for (value, line) in [("fm-mgr", 8), ("@fm-mgr @other", 8)] {
            let result = lint_content(&with_manager(&format!("  :manager: {value}\n")));
            let found: Vec<_> = result
                .errors
                .iter()
                .map(|e| (e.rule_id.as_deref(), e.line, e.message.as_str()))
                .collect();
            let message = format!(
                "Invalid :manager: alias '{value}', expected @<alias> such as @fleet-manager or @<plan-slug>"
            );
            assert_eq!(
                found,
                [(Some("document.manager"), Some(line), message.as_str())],
                "{value:?}"
            );
            assert!(
                result.warnings.is_empty(),
                "{value:?}: {:?}",
                result.warnings
            );
        }
    }

    /// Verifies that linter rejects invalid milestone status values.
    #[test]
    #[serial_test::parallel(env)]
    fn test_invalid_milestone_status() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones

** M0: Test
   :PROPERTIES:
   :status: bogus
   :END:

*** Deliverables
*** Verification
"#;
        let result = lint_content(content);
        assert!(result.errors.iter().any(|e| e.message.contains("Invalid milestone status")));
    }

    /// `superseded` is a canonical milestone status, not an ad-hoc one.
    ///
    /// It names a retired product path — work that will never be done because a
    /// later plan replaced it. None of `completed` / `blocked` / `planned` can
    /// say that truthfully, and rewriting it to `planned` would put the retired
    /// milestone back into `ah implement`'s default selection set. See
    /// `ah-lib/specs/Milestones-Files.md` §"Terminal statuses".
    #[test]
    #[serial_test::parallel(env)]
    fn test_superseded_is_a_valid_milestone_status() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones

** M0: Retired approach
   :PROPERTIES:
   :status: superseded
   :superseded_by: M1
   :END:

*** Deliverables
*** Verification
"#;
        let result = lint_content(content);
        assert!(
            !result.errors.iter().any(|e| e.message.contains("Invalid milestone status")),
            "superseded must be accepted, got: {:?}",
            result.errors
        );
    }

    /// `DELIVERED <date> at <repo> <sha>` is the TPWI M29 ledger's status verb.
    ///
    /// Both spellings are accepted and the trailing provenance is ignored, so a
    /// row that names the commit its measurement was taken at lints. The
    /// control is in the same test: an invented verb in the identical document
    /// is still refused, so a pass here cannot come from a check that stopped
    /// examining the verb at all.
    #[test]
    #[serial_test::parallel(env)]
    fn test_delivered_is_a_valid_verification_status() {
        let document = |status: &str| {
            format!(
                r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2026-11-06
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones

** M0: A delivered milestone
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
*** Verification
#+begin_src yaml
tests:
    - test_name: t_something
      unit: A1
      description: something
      status: {status}
#+end_src
"#
            )
        };

        for status in [
            "DELIVERED 2026-11-01 at platform 766bd2488a1f939c3bbb3e29b4fa92e05b56e932",
            "delivered 2026-11-01 at platform 766bd2488a1f939c3bbb3e29b4fa92e05b56e932",
        ] {
            let result = lint_content(&document(status));
            assert!(
                !result.errors.iter().any(|e| e.message.contains("Invalid status")),
                "{status:?} must be accepted, got: {:?}",
                result.errors
            );
        }

        let result = lint_content(&document("SHIPPED 2026-11-01 at platform 766bd24"));
        assert!(
            result.errors.iter().any(|e| e.message.contains("Invalid status")),
            "an invented verb must still be refused, or this test proves nothing; got: {:?}",
            result.errors
        );
    }

    /// Verifies that passing unit tests require file property.
    #[test]
    #[serial_test::parallel(env)]
    fn test_passing_unit_test_requires_file() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones

** M0: Test
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
*** Verification
    - test_name: test_something
      description: Tests something
      status: passing
"#;
        let result = lint_content_with_tests(content);
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.message.contains("file is required for non-pending test pointers"))
        );
    }

    /// Verifies that passing command-style tests do not require file property.
    #[test]
    #[serial_test::parallel(env)]
    fn test_passing_command_does_not_require_file() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones

** M0: Test
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
*** Verification
    - test_name: cargo build -p agentharborfs
      description: Build the crate
      status: passing
    - test_name: just test-agentharborfs-fuse
      description: Run FUSE tests
      status: passing
"#;
        let result = lint_content(content);
        // Commands don't need file property
        assert!(!result.errors.iter().any(|e| e.message.contains("file is required")));
    }

    /// A command pointer is decided by the spec's closed runner vocabulary
    /// (form 1), never by "the name contains a space".
    #[test]
    #[serial_test::parallel(env)]
    fn test_command_pointer_detection() {
        // Runner command plus at least one argument.
        assert!(is_command_pointer("cargo build -p foo"));
        assert!(is_command_pointer("just test-agentharborfs-fuse"));
        assert!(is_command_pointer("npm run test"));
        assert!(is_command_pointer("prek run --all-files"));

        // Rust / TypeScript pointers are not commands.
        assert!(!is_command_pointer("test_something"));
        assert!(!is_command_pointer("m0_test_foo_bar"));
        assert!(!is_command_pointer("my_test_function"));

        // THE REGRESSION THIS RULE EXISTS FOR: a vitest it() title contains
        // spaces but is a test pointer, and must NOT be waived out of the
        // `file` requirement and the existence check.
        assert!(!is_command_pointer(
            "refuses a roster that cannot reach the two-perspective floor at all"
        ));
        assert!(!is_command_pointer("renders the ledger status table"));

        // A hyphenated word that merely starts with a runner name is not a
        // command either - the old heuristic accepted these.
        assert!(!is_command_pointer("cargo-fmt"));
        assert!(!is_command_pointer("just-something"));

        // A bare runner with no argument is not a runnable check.
        assert!(!is_command_pointer("cargo"));
        assert!(!is_command_pointer("just"));

        // The vocabulary is "commands a milestone may ask you to run", not
        // "test runners" - it already contains shells (`bash`, `sh`) and
        // `prek`/`nix`. `git diff --check` is such a command, and treating it
        // as a test pointer wrongly subjected it to document-wide uniqueness.
        assert!(is_command_pointer("git diff --check"));
        assert!(is_command_pointer(
            "nix-instantiate --parse nix/home-manager-module.nix"
        ));
        // Same reasoning for `emacs`: the Emacs extension's ERT suite and
        // byte-compile gate are run as `emacs --quick --batch …`, so a
        // milestone citing that check must be able to say so as form 1 rather
        // than be classified, by elimination, as a Rust `fn` pointer.
        assert!(is_command_pointer(
            "emacs --quick --batch -L ide-plugins/emacs -f batch-byte-compile"
        ));
        assert!(!is_command_pointer("emacs"));
        assert!(!is_command_pointer("emacs_byte_compile"));
        assert!(!is_command_pointer("git"));
    }

    /// One command legitimately verifies several milestones - that is precisely
    /// why command pointers are unique per-milestone rather than document-wide.
    /// `git diff --check` appearing under two milestones must NOT be a
    /// duplicate; the same string appearing twice under ONE milestone must be.
    #[test]
    #[serial_test::parallel(env)]
    fn test_one_command_may_verify_two_milestones() {
        fn doc(second_milestone_entry: &str) -> String {
            format!(
                r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones

** M0: First
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
*** Verification
    - test_name: git diff --check
      description: The M0 diff has no whitespace errors
      status: passing

** M1: Second
   :PROPERTIES:
   :status: completed
   :depends_on: M0
   :END:

*** Deliverables
*** Verification
{second_milestone_entry}"#
            )
        }

        let across = lint_content_with_tests(&doc("    - test_name: git diff --check\n\
             \x20     description: The M1 diff has no whitespace errors\n\
             \x20     status: passing\n"));
        assert!(
            !across.errors.iter().any(|e| e.message.contains("Duplicate")),
            "the same command verifying two milestones is not a duplicate; got {:?}",
            across.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );

        let within = lint_content_with_tests(&doc("    - test_name: git diff --check\n\
             \x20     description: The M1 diff has no whitespace errors\n\
             \x20     status: passing\n\
             \x20   - test_name: git diff --check\n\
             \x20     description: Repeated inside the SAME milestone\n\
             \x20     status: passing\n"));
        assert!(
            within
                .errors
                .iter()
                .any(|e| e.message.contains("Duplicate command 'git diff --check'")),
            "repeating a command inside one milestone IS a duplicate; got {:?}",
            within.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    /// The TypeScript arm must find a title that exists...
    #[test]
    #[serial_test::parallel(env)]
    fn test_js_title_extraction_covers_the_real_shapes() {
        let source = r#"
import { describe, it, test } from 'vitest';

describe('the reviewer roster', () => {
  it('counts two models as two providers', () => {});
  it("warns loudly when the \"independent\" perspectives share one model", () => {});
  it(`is deliberately NOT the default ${'ah ask'} resolves`, () => {});
  it.skip('a skipped case still has a title', () => {});
  it.each([1, 2])('a table-driven case', (n) => {});
  test('a plain test() block', () => {});
  it('an apostrophe\'s title', () => {});
});
"#;
        let titles = js_test_titles(source);
        assert!(titles.contains(&"the reviewer roster".to_string()));
        assert!(titles.contains(&"counts two models as two providers".to_string()));
        assert!(titles.contains(
            &"warns loudly when the \"independent\" perspectives share one model".to_string()
        ));
        assert!(titles.contains(&"a skipped case still has a title".to_string()));
        assert!(titles.contains(&"a table-driven case".to_string()));
        assert!(titles.contains(&"a plain test() block".to_string()));
        assert!(titles.contains(&"an apostrophe's title".to_string()));

        // An interpolated template literal has no verbatim title, so it must
        // not be offered as matchable.
        assert!(
            !titles.iter().any(|t| t.contains("deliberately NOT")),
            "interpolated titles must be skipped, got {titles:?}"
        );
    }

    /// ...and must REJECT a title that does not. A matcher that cannot fail is
    /// worse than no matcher, so both directions are asserted against the same
    /// file.
    #[test]
    #[serial_test::parallel(env)]
    fn test_typescript_pointer_discriminates_present_from_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ts = dir.path().join("refinement.test.ts");
        std::fs::write(
            &ts,
            "describe('the gate', () => {\n  it('refuses a single reviewer', () => {});\n});\n",
        )
        .expect("write");

        assert!(
            verify_test_exists(&ts, "refuses a single reviewer").is_ok(),
            "a title that IS in the file must verify"
        );
        assert!(
            verify_test_exists(&ts, "the gate").is_ok(),
            "a describe() title must verify"
        );

        let err = verify_test_exists(&ts, "refuses a single reviewr")
            .expect_err("a title that is NOT in the file must ERROR");
        assert!(err.contains("refuses a single reviewr"), "{err}");
        assert!(err.contains("verbatim"), "{err}");

        // A snake_case slug of the title - the pre-fix convention - must also
        // fail, or the pointer is not actually verified.
        assert!(
            verify_test_exists(&ts, "refuses_a_single_reviewer").is_err(),
            "a slug is not the title and must not match"
        );
    }

    /// A `.tsx` pointer takes the TypeScript arm, not the Rust `fn name(` arm.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tsx_pointer_uses_the_typescript_arm() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tsx = dir.path().join("Card.test.tsx");
        std::fs::write(&tsx, "it('renders the approval card', () => {});\n").expect("write");
        assert!(verify_test_exists(&tsx, "renders the approval card").is_ok());
        assert!(verify_test_exists(&tsx, "renders the denial card").is_err());
    }

    /// A lowercase `justfile` must still take the Justfile arm; gating on the
    /// exact string "Justfile" routed it into the Rust arm, where every target
    /// failed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_lowercase_justfile_takes_the_justfile_arm() {
        let dir = tempfile::tempdir().expect("tempdir");
        let jf = dir.path().join("justfile");
        std::fs::write(&jf, "test-fuse-basic-ops:\n    echo hi\n").expect("write");
        assert!(verify_test_exists(&jf, "just test-fuse-basic-ops").is_ok());
        assert!(verify_test_exists(&jf, "just test-fuse-missing").is_err());
    }

    /// A `just` target that takes an argument is still pointed at by its TARGET
    /// name. Searching the Justfile for `test-rust-single some_test:` can never
    /// match, so without truncation no parameterised recipe was pointable.
    #[test]
    #[serial_test::parallel(env)]
    fn test_justfile_pointer_ignores_target_arguments() {
        let dir = tempfile::tempdir().expect("tempdir");
        let jf = dir.path().join("Justfile");
        std::fs::write(&jf, "test-rust-single *args:\n    echo hi\n").expect("write");
        assert!(verify_test_exists(&jf, "just test-rust-single some_test").is_ok());
        assert!(verify_test_exists(&jf, "just test-rust-absent some_test").is_err());
        assert_eq!(
            justfile_target_name("just test-rust-single some_test"),
            "test-rust-single"
        );
        assert_eq!(
            justfile_target_name("test-fuse-basic-ops"),
            "test-fuse-basic-ops"
        );
    }

    /// The recipe matcher must see a parameterised recipe, must not accept a
    /// longer name that merely starts with the target, and must not accept a
    /// variable assignment (which `just <name>` cannot run).
    #[test]
    #[serial_test::parallel(env)]
    fn test_justfile_target_matcher_boundaries() {
        let content = concat!(
            "CARGO_FLAGS := \"-p ah-cli\"\n",
            "test-plain:\n    echo hi\n",
            "test-params *args: test-plain\n    echo {{args}}\n",
            "generate-install-script OUTPUT_DIR=\"apps/docs\":\n    echo hi\n",
        );
        assert!(justfile_defines_target(content, "test-plain"));
        assert!(justfile_defines_target(content, "test-params"));
        assert!(justfile_defines_target(content, "generate-install-script"));
        // A prefix of a real recipe name is not that recipe.
        assert!(!justfile_defines_target(content, "test-para"));
        assert!(!justfile_defines_target(content, "test"));
        // A variable is not a recipe.
        assert!(!justfile_defines_target(content, "CARGO_FLAGS"));
        assert!(!justfile_defines_target(content, ""));
    }

    /// A COMMAND pointer's `file` is a file association, not the command's
    /// home, so the command string must never be searched for inside it. The
    /// one exception is the spec's own: a `just <target>` pointer aimed at a
    /// Justfile still has its target verified.
    #[test]
    #[serial_test::parallel(env)]
    fn test_command_pointer_does_not_resolve_its_command_inside_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rs = dir.path().join("egress_allowlist_e2e.rs");
        std::fs::write(
            &rs,
            "#[test]\nfn verify_agent_domain_request_grants_egress() {}\n",
        )
        .expect("write");
        let jf = dir.path().join("Justfile");
        std::fs::write(&jf, "test-rust-single *args:\n    echo hi\n").expect("write");

        // A command pointer aimed at a Rust file: existence only, no search.
        assert!(!resolves_inside_file(
            "just test-rust-single verify_agent_domain_request_grants_egress",
            true,
            &rs
        ));
        // ...and the same value aimed at a Justfile IS resolved, as a target.
        assert!(resolves_inside_file(
            "just test-rust-single verify_agent_domain_request_grants_egress",
            true,
            &jf
        ));
        // A non-`just` command pointer names no target, so nothing to resolve.
        assert!(!resolves_inside_file("cargo test -p ah-cli", true, &jf));
        // Test pointers (forms 2-6) are always resolved.
        assert!(resolves_inside_file(
            "verify_agent_domain_request_grants_egress",
            false,
            &rs
        ));
    }

    /// End-to-end through the linter: a command pointer that carries a valid
    /// `file:` passes `--check-tests`, and the same pointer with a nonexistent
    /// path still fails. Before the `is_command` gate the first case errored
    /// with "Test '...' not found", which made `file:` unusable on the one
    /// pointer form the spec says may repeat across milestones.
    #[test]
    #[serial_test::parallel(env)]
    fn test_command_pointer_with_file_passes_but_a_bad_path_still_fails() {
        let repo = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(repo.path().join(".git")).expect("git marker");
        std::fs::create_dir_all(repo.path().join("crates/sandbox-core/tests")).expect("mkdir");
        std::fs::write(
            repo.path().join("crates/sandbox-core/tests/egress_allowlist_e2e.rs"),
            "#[test]\nfn verify_agent_domain_request_grants_egress() {}\n",
        )
        .expect("write");

        let doc = |file_value: &str| {
            format!(
                r#"#+TITLE: Test Milestones

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones

** M0: Test
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
*** Verification
    - test_name: just test-rust-single verify_agent_domain_request_grants_egress
      file: {file_value}
      description: Re-runs EG0's end-to-end proof.
      status: passing
"#
            )
        };

        let lint_in_repo = |content: &str| {
            let path = repo.path().join("test.milestones.org");
            let file = StatusFile::parse(content, &path).unwrap();
            lint(&file, &path, true, false, &shipped_schema()).unwrap()
        };

        let good = lint_in_repo(&doc("crates/sandbox-core/tests/egress_allowlist_e2e.rs"));
        assert!(
            good.errors.is_empty(),
            "a command pointer with a valid file must not be searched for the command string: {:?}",
            good.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );

        let bad = lint_in_repo(&doc("crates/sandbox-core/tests/does_not_exist.rs"));
        assert!(
            bad.errors.iter().any(|e| e.message.contains("does not exist")),
            "a command pointer's file path is still validated: {:?}",
            bad.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    /// Unit-level contract of [`strip_surrounding_quotes`]: exactly one matched
    /// pair comes off, and nothing else about the value is disturbed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_strip_surrounding_quotes_removes_one_matched_pair_only() {
        // The case this exists for: a title containing a colon that the author
        // quoted out of YAML reflex.
        assert_eq!(
            strip_surrounding_quotes("'EG1: WebUI domain approval dialog'"),
            "EG1: WebUI domain approval dialog"
        );
        assert_eq!(
            strip_surrounding_quotes("\"EG1: WebUI domain approval dialog\""),
            "EG1: WebUI domain approval dialog"
        );

        // Unquoted values are returned byte-identical.
        assert_eq!(strip_surrounding_quotes("test_something"), "test_something");
        assert_eq!(
            strip_surrounding_quotes("EG1: WebUI domain approval dialog"),
            "EG1: WebUI domain approval dialog"
        );
        assert_eq!(
            strip_surrounding_quotes("cargo build -p foo"),
            "cargo build -p foo"
        );

        // An apostrophe INSIDE a title must survive - this is the common case
        // that a naive `trim_matches('\'')` would corrupt.
        assert_eq!(
            strip_surrounding_quotes("the agent can't stop mid-run"),
            "the agent can't stop mid-run"
        );
        assert_eq!(
            strip_surrounding_quotes("'the agent can't stop mid-run'"),
            "the agent can't stop mid-run"
        );

        // Only ONE pair: a doubly quoted value keeps its inner pair, which is
        // what the author literally wrote.
        assert_eq!(strip_surrounding_quotes("''inner''"), "'inner'");

        // Unbalanced or mismatched quoting is left exactly as written rather
        // than guessed at.
        assert_eq!(strip_surrounding_quotes("'only leading"), "'only leading");
        assert_eq!(strip_surrounding_quotes("only trailing'"), "only trailing'");
        assert_eq!(strip_surrounding_quotes("'mismatched\""), "'mismatched\"");
        assert_eq!(
            strip_surrounding_quotes("prevents UI 'dancing'"),
            "prevents UI 'dancing'"
        );

        // Degenerate inputs: one character cannot be a surrounding pair.
        assert_eq!(strip_surrounding_quotes("'"), "'");
        assert_eq!(strip_surrounding_quotes("\""), "\"");
        assert_eq!(strip_surrounding_quotes(""), "");
        // ...but two quote characters are an empty quoted value.
        assert_eq!(strip_surrounding_quotes("''"), "");

        // Multi-byte content: slicing must stay on char boundaries.
        assert_eq!(strip_surrounding_quotes("'héllo → wörld'"), "héllo → wörld");
    }

    /// End-to-end through the linter: a quoted TypeScript `it()` title resolves
    /// against the real title. The `test_name` value is parsed raw to
    /// end-of-line, so before quote stripping the quotes reached the comparison
    /// and produced the doubled-quote diagnostic
    /// `No it()/test()/describe() title ''EG1: ...''`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_quoted_test_name_resolves_against_the_unquoted_title() {
        let repo = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(repo.path().join(".git")).expect("git marker");
        std::fs::create_dir_all(repo.path().join("webui/tests")).expect("mkdir");
        std::fs::write(
            repo.path().join("webui/tests/egress.test.ts"),
            "it('EG1: WebUI domain approval dialog', () => {});\n",
        )
        .expect("write");

        let doc = |test_name: &str| {
            format!(
                r#"#+TITLE: Test Milestones

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones

** M0: Test
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
*** Verification
    - test_name: {test_name}
      file: webui/tests/egress.test.ts
      description: Approves a domain from the WebUI.
      status: passing
"#
            )
        };

        let lint_in_repo = |content: &str| {
            let path = repo.path().join("test.milestones.org");
            let file = StatusFile::parse(content, &path).unwrap();
            lint(&file, &path, true, false, &shipped_schema()).unwrap()
        };

        for pointer in [
            "EG1: WebUI domain approval dialog",
            "'EG1: WebUI domain approval dialog'",
            "\"EG1: WebUI domain approval dialog\"",
        ] {
            let result = lint_in_repo(&doc(pointer));
            assert!(
                result.errors.is_empty(),
                "pointer {pointer} must resolve: {:?}",
                result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
        }

        // Stripping must not make every quoted value pass: a quoted title that
        // is genuinely absent still fails, and the diagnostic now shows the
        // unquoted title rather than a doubled-quote string.
        let missing = lint_in_repo(&doc("'EG9: no such dialog'"));
        assert!(
            missing.errors.iter().any(|e| {
                e.message.contains("No it()/test()/describe() title 'EG9: no such dialog'")
                    && !e.message.contains("''")
            }),
            "an absent quoted title must still error, unquoted in the message: {:?}",
            missing.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    /// A C# (`.cs`) pointer names a test METHOD: NUnit `[Test]`, xUnit
    /// `[Fact]`/`[Theory]` and MSTest `[TestMethod]` methods are all ordinary
    /// `void`/`Task` methods, so the declaration is what is searched for.
    /// Before the C# arm existed, `.cs` fell into the Rust arm and looked for
    /// `fn <name>(`, which a C# file never contains: every C# pointer was a
    /// permanent `--check-tests` error.
    #[test]
    #[serial_test::parallel(env)]
    fn test_csharp_pointer_resolves_test_methods() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cs = dir.path().join("BoundaryIngestTests.cs");
        std::fs::write(
            &cs,
            "namespace Monolith.BoundaryIngest.Test.Unit;\n\
             public class BoundaryIngestTests\n{\n\
             \x20   [Test]\n    public async Task test_batch_from_second_origin_refused()\n    {\n\
             \x20       await Helper(test_called_not_declared());\n    }\n\n\
             \x20   [Fact]\n    public void Rejects_cookie_header() { }\n\n\
             \x20   [TestMethod]\n    public async ValueTask<int> Lock_is_per_session ( ) => 0;\n\n\
             \x20   [Test] public static async void FireAndForget() {}\n\n\
             \x20   [Theory]\n    [InlineData(1)]\n    [Trait(\"Category\", \"Slow\")]\n\
             \x20   protected internal static void Attributes_on_separate_lines(int n) { }\n\n\
             \x20   [Test]\n    public void Expression_bodied() => Assert.Pass();\n\n\
             \x20   [Test]\n    public async Task<List<Dictionary<string, int>>> Nested_generic_result() => new();\n\n\
             \x20   [Test]\n    public void Generic_method<T>(T value) { }\n\
             }\n",
        )
        .expect("write");

        for present in [
            "test_batch_from_second_origin_refused",
            "Rejects_cookie_header",
            "Lock_is_per_session",
            "FireAndForget",
            "Attributes_on_separate_lines",
            "Expression_bodied",
            "Nested_generic_result",
            "Generic_method",
            // A fully qualified name, as `dotnet test --filter` spells it,
            // names the same method.
            "Monolith.BoundaryIngest.Test.Unit.BoundaryIngestTests.Rejects_cookie_header",
        ] {
            assert!(
                verify_test_exists(&cs, present).is_ok(),
                "C# test method '{present}' IS declared and must verify"
            );
        }

        // A method that is only CALLED, never declared, is not a test there.
        let err = verify_test_exists(&cs, "test_called_not_declared")
            .expect_err("a call site is not a declaration");
        assert!(err.contains("test_called_not_declared"), "{err}");
        // A prefix of a declared name must not match.
        assert!(verify_test_exists(&cs, "Rejects_cookie").is_err());
        assert!(verify_test_exists(&cs, "Absent_method").is_err());
    }

    /// A shell (`.sh`/`.bash`) pointer names a shell FUNCTION, in either
    /// definition syntax bash accepts. Before the shell arm existed the Rust
    /// arm looked for `fn <name>(`, so no shell test was pointable.
    #[test]
    #[serial_test::parallel(env)]
    fn test_shell_pointer_resolves_function_definitions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sh = dir.path().join("verify.sh");
        std::fs::write(
            &sh,
            "#!/usr/bin/env bash\n\
             # verify_mentioned_in_a_comment is not a function\n\
             # verify_commented_out() { :; }  (a definition, but commented out)\n\
             verify_posix_style() {\n  :\n}\n\
             verify_spaced_posix () { :; }\n\
             \x20 function verify_keyword_style {\n  :\n}\n\
             function verify_keyword_parens() { :; }\n\
             function verify_brace_on_next_line\n{\n  :\n}\n\
             verify-with-hyphens() { :; }\n\
             function verify-keyword-hyphens { :; }\n\
             verify_posix_style\n\
             echo verify_only_called\n",
        )
        .expect("write");

        for present in [
            "verify_posix_style",
            "verify_spaced_posix",
            "verify_keyword_style",
            "verify_keyword_parens",
            "verify_brace_on_next_line",
            // bash accepts `-` in a function name; it is not a regex metachar
            // here, but the name must still match whole.
            "verify-with-hyphens",
            "verify-keyword-hyphens",
        ] {
            assert!(
                verify_test_exists(&sh, present).is_ok(),
                "shell function '{present}' IS defined and must verify"
            );
        }
        for absent in [
            "verify_mentioned_in_a_comment",
            "verify_commented_out",
            "verify_only_called",
            "verify_posix",
            "verify-with",
            "verify-keyword",
            "verify_absent",
        ] {
            let err = verify_test_exists(&sh, absent)
                .expect_err("a name that is not a defined function must ERROR");
            assert!(err.contains(absent), "{err}");
        }

        let bash = dir.path().join("suite.bash");
        std::fs::write(&bash, "test_suite_runs() { :; }\n").expect("write");
        assert!(verify_test_exists(&bash, "test_suite_runs").is_ok());
        assert!(verify_test_exists(&bash, "test_suite_walks").is_err());
    }

    /// A `::`-qualified Rust pointer names the same function.
    #[test]
    #[serial_test::parallel(env)]
    fn test_rust_pointer_accepts_a_module_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rs = dir.path().join("spec.rs");
        std::fs::write(&rs, "#[test]\nfn test_refine_apply(){}\n").expect("write");
        assert!(verify_test_exists(&rs, "spec::tests::test_refine_apply").is_ok());
        assert!(verify_test_exists(&rs, "spec::tests::test_refine_absent").is_err());
    }

    /// End-to-end through the linter: a spaced TypeScript title no longer buys
    /// an exemption from the spec-mandatory `file` property.
    #[test]
    #[serial_test::parallel(env)]
    fn test_spaced_title_without_file_is_now_an_error() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones

** M0: Test
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
*** Verification
    - test_name: refuses a single reviewer
      description: The gate refuses a single-reviewer convergence claim
      status: passing
"#;
        let result = lint_content_with_tests(content);
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.message.contains("file is required for non-pending test pointers")),
            "got {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    /// A `file:` naming several comma-separated paths is rejected explicitly,
    /// rather than being joined into one nonsense path.
    #[test]
    #[serial_test::parallel(env)]
    fn test_comma_joined_file_list_is_rejected() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones

** M0: Test
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
*** Verification
    - test_name: test_two_homes
      file: crates/a/src/lib.rs, crates/b/src/lib.rs
      description: Lives in two places
      status: passing
"#;
        let result = lint_content_with_tests(content);
        assert!(
            result.errors.iter().any(|e| e.message.contains("must name exactly one path")),
            "got {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    /// Verifies that linter reports error for prohibited sections like Timeline.
    #[test]
    #[serial_test::parallel(env)]
    fn test_prohibited_section() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Timeline
  This is prohibited!

* Milestones
"#;
        let result = lint_content(content);
        assert!(result.errors.iter().any(|e| e.message.contains("Prohibited section")));
    }

    /// Verifies that high-assurance verification fields are accepted without errors.
    #[test]
    #[serial_test::parallel(env)]
    fn test_extended_verification_properties_valid() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones

** M0: Test
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
*** Verification
    - test_name: cargo test -p ah-fs-snapshots-zfs
      description: Runs ZFS tests
      status: passing
      vacuity_guard: Asserts snapshot count > 0
      negative_control: Missing dataset fails cleanly
      falsifying_mutation: Inverting dataset check panics
      allowed_mocks: Memory-backed simulated zfs pool
"#;
        let result = lint_content(content);
        assert!(
            result.errors.is_empty(),
            "valid extended properties must not produce errors: {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    /// Verifies that empty high-assurance verification fields produce descriptive errors.
    #[test]
    #[serial_test::parallel(env)]
    fn test_extended_verification_properties_empty_rejected() {
        let content = r#"#+TITLE: Test Status

* Document
  :PROPERTIES:
  :next_steps: Do something
  :last_updated: 2025-12-15
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Goals
  :related_specs: None
  :END:

* Milestones

** M0: Test
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
*** Verification
    - test_name: cargo test -p ah-fs-snapshots-zfs
      description: Runs ZFS tests
      status: passing
      vacuity_guard:
      negative_control:   
      falsifying_mutation:
      allowed_mocks:
"#;
        let result = lint_content(content);
        assert!(
            result.errors.iter().any(|e| e.message.contains("empty vacuity_guard property")),
            "missing empty vacuity_guard error: {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.message.contains("empty negative_control property")),
            "missing empty negative_control error: {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.message.contains("empty falsifying_mutation property")),
            "missing empty falsifying_mutation error: {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
        assert!(
            result.errors.iter().any(|e| e.message.contains("empty allowed_mocks property")),
            "missing empty allowed_mocks error: {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    // -----------------------------------------------------------------------
    // Issue files (`ah-lib/specs/Issue-Files.md`)
    // -----------------------------------------------------------------------

    /// A conformant issue, as `Issue-Files.md` § "Document Structure" spells it.
    ///
    /// Every cell below mutates exactly one thing in this skeleton, so the
    /// skeleton itself is asserted clean first (see
    /// `test_a_rule_with_a_live_backlog_warns_and_a_rule_at_zero_violations_fails`)
    /// — a cell that mutated a file which was already failing would pass with
    /// the rule under test deleted.
    const ISSUE_SKELETON: &str = r#"#+TITLE: A command reports success while erroring

* Issue
  :PROPERTIES:
  :status: open
  :recorded: 2026-10-07
  :observed_in: agent-harbor @ d3e7c9e99c
  :area: crates/ah-cli/src/lint.rs
  :END:

* Observed

  It printed `ok` and exited 1.

* Expected

  `specs/Thing.md` § "Exit status" says the two agree.

* Evidence

  `ah thing --probe` printed the output quoted above.

* Related

  None.
"#;

    const ISSUE_NAME: &str = "2026-10-07-a-command-reports-success-while-erroring.org";

    fn lint_issue_content(content: &str) -> LintResult {
        lint_issue_named(content, ISSUE_NAME)
    }

    fn lint_issue_named(content: &str, name: &str) -> LintResult {
        let path = PathBuf::from(name);
        let file = StatusFile::parse(content, &path).expect("an issue file parses");
        lint_issue(&file, &path, false)
    }

    fn messages(result: &LintResult) -> Vec<String> {
        result
            .errors
            .iter()
            .map(|e| e.message.clone())
            .chain(result.warnings.iter().map(|w| w.message.clone()))
            .collect()
    }

    /// The `:status:` vocabulary is a closed set, not a non-empty-string check.
    ///
    /// The Markdown `Status` cell effectively was the latter: the guide forbade
    /// `fixed` in prose and two live files carried it anyway, plus the one file
    /// in `platform/issues/`. `fixed` is the value closure-is-deletion is
    /// supposed to make impossible — an issue in that condition has no file —
    /// so the vocabulary has no terminal value at all.
    ///
    /// @tag issues
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_status_token_outside_the_closed_vocabulary_is_refused() {
        for admitted in ["filed", "open", "in_progress"] {
            let content = ISSUE_SKELETON.replace(":status: open", &format!(":status: {admitted}"));
            let result = lint_issue_content(&content);
            assert!(
                result.errors.is_empty(),
                "{admitted} is in the vocabulary, got {:?}",
                messages(&result),
            );
        }
        for refused in ["fixed", "closed", "invalid", "wont_fix", "duplicate"] {
            let content = ISSUE_SKELETON.replace(":status: open", &format!(":status: {refused}"));
            let result = lint_issue_content(&content);
            assert!(
                result.errors.iter().any(|e| {
                    e.message.contains("Invalid :status:") && e.message.contains(refused)
                }),
                "{refused} must be refused, naming the token read; got {:?}",
                messages(&result),
            );
        }
        // The value is the FIRST whitespace-delimited token, so a qualifier
        // does not turn a valid value into an invalid one — a shape the live
        // corpus already contains.
        let qualified =
            ISSUE_SKELETON.replace(":status: open", ":status: open (narrowed 2026-10-06 by M7)");
        assert!(
            lint_issue_content(&qualified).errors.is_empty(),
            "a qualifier must not be read as part of the value",
        );
        // And a qualifier cannot smuggle a forbidden value in either.
        let smuggled = ISSUE_SKELETON.replace(":status: open", ":status: fixed open");
        assert!(
            lint_issue_content(&smuggled).errors.iter().any(|e| e.message.contains("fixed")),
            "the leading token decides",
        );
    }

    /// The qualifier is bounded at 30 words, and a value that wraps onto a
    /// second line is a drawer violation rather than a long value.
    ///
    /// Both halves matter and they are different failures. A property drawer is
    /// one line per property, so a multi-line qualifier is unparseable, not
    /// merely over the bound — the corpus's 43-word case was both, and a rule
    /// that only measured length would report the wrong thing about it.
    ///
    /// @tag issues
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_qualifier_is_bounded_at_thirty_words_and_cannot_span_a_line() {
        let qualifier =
            |words: usize| (0..words).map(|n| format!("w{n}")).collect::<Vec<_>>().join(" ");

        let at_bound =
            ISSUE_SKELETON.replace(":status: open", &format!(":status: open {}", qualifier(30)));
        let result = lint_issue_content(&at_bound);
        assert!(
            result.errors.is_empty(),
            "a 30-word qualifier is within the bound, got {:?}",
            messages(&result),
        );

        let over_bound =
            ISSUE_SKELETON.replace(":status: open", &format!(":status: open {}", qualifier(31)));
        let result = lint_issue_content(&over_bound);
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.message.contains("31 words") && e.message.contains("bound of 30")),
            "a 31-word qualifier is over the bound, got {:?}",
            messages(&result),
        );

        // A value carrying a newline: the drawer holds a line that is not a
        // `:key: value` pair, which is a structural failure of the drawer.
        let wrapped = ISSUE_SKELETON.replace(
            "  :status: open\n",
            "  :status: open because the behaviour\n  continues onto a second line\n",
        );
        let result = lint_issue_content(&wrapped);
        assert!(
            result.errors.iter().any(|e| e.message.contains("not a ':key: value' pair")),
            "a wrapped value is a drawer violation, got {:?}",
            messages(&result),
        );
        assert!(
            !result.errors.iter().any(|e| e.message.contains("bound of 30")),
            "a wrapped value must not be reported as merely long: {:?}",
            messages(&result),
        );
    }

    /// `* Suggested direction` carries no parenthetical, and the heading is
    /// matched by equality rather than by prefix.
    ///
    /// `(optional)` is an instruction to the author about the section, not part
    /// of its name. `Recording-Issues.md`'s Markdown template rendered the
    /// heading as `## Suggested direction (optional)` and 18 of 52 live files
    /// copied it into the artifact, so a prefix match would accept the exact
    /// defect this rule exists to catch.
    ///
    /// @tag issues
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_suggested_direction_heading_carrying_the_template_parenthetical_is_a_violation() {
        let with_section = ISSUE_SKELETON.replace(
            "* Related",
            "* Suggested direction\n\n  Make the two agree.\n\n* Related",
        );
        let result = lint_issue_named(&with_section, ISSUE_NAME);
        assert!(
            result.errors.is_empty() && result.warnings.is_empty(),
            "the exact heading is conformant, got {:?}",
            messages(&result),
        );

        let with_parenthetical = with_section.replace(
            "* Suggested direction\n",
            "* Suggested direction (optional)\n",
        );
        let result = lint_issue_named(&with_parenthetical, ISSUE_NAME);
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.message.contains("(optional)") && e.message.contains("parenthetical")),
            "the parenthetical must be named, and as an ERROR: the backlog it was advisory for \
             is 0 of 42, got {:?}",
            messages(&result),
        );
        assert!(
            result.warnings.is_empty(),
            "and it must not ALSO be reported advisorily: one defect, one diagnostic, {:?}",
            messages(&result),
        );
        // It is still recognised as the Suggested direction section, so it is
        // not ALSO reported as an unlisted section before `* Related` — one
        // defect, one diagnostic.
        assert!(
            !result
                .errors
                .iter()
                .any(|e| e.message.contains("is not one of the issue sections")),
            "the parenthetical must not also read as an unknown section: {:?}",
            messages(&result),
        );
    }

    /// `:recorded:` parses as a date and equals the filename's, and the two
    /// failures are distinguishable.
    ///
    /// The filing date is stored twice — in the name, because that is what
    /// makes a directory listing a timeline and is the only record of when an
    /// issue was filed once the file is gone, and in the drawer. Two
    /// independent copies of one fact drift with nothing noticing unless
    /// something compares them.
    ///
    /// @tag issues
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_recorded_must_parse_as_a_date_and_equal_the_filename_date() {
        // Premise: the skeleton's two copies agree.
        assert!(lint_issue_content(ISSUE_SKELETON).errors.is_empty());

        let off_by_one = ISSUE_SKELETON.replace(":recorded: 2026-10-07", ":recorded: 2026-10-06");
        let result = lint_issue_content(&off_by_one);
        assert!(
            result.errors.iter().any(|e| {
                e.message.contains("does not equal the filename's date")
                    && e.message.contains("2026-10-07")
            }),
            "one day of drift is a mismatch naming both dates, got {:?}",
            messages(&result),
        );

        let not_a_date = ISSUE_SKELETON.replace(":recorded: 2026-10-07", ":recorded: last Tuesday");
        let result = lint_issue_content(&not_a_date);
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.message.contains("does not parse as a YYYY-MM-DD date")),
            "a non-date must fail as unparseable, got {:?}",
            messages(&result),
        );
        assert!(
            !result
                .errors
                .iter()
                .any(|e| e.message.contains("does not equal the filename's")),
            "a non-date must not ALSO be reported as a mismatch: {:?}",
            messages(&result),
        );

        // A well-formed value that is not a calendar date is unparseable too,
        // which a `\d{4}-\d{2}-\d{2}` regex would admit.
        let not_a_day = ISSUE_SKELETON.replace(":recorded: 2026-10-07", ":recorded: 2026-02-30");
        assert!(
            lint_issue_content(&not_a_day)
                .errors
                .iter()
                .any(|e| e.message.contains("does not parse")),
            "2026-02-30 is not a date",
        );
    }

    /// Clause 2 resolves `:observed_in:` against the workspace's repository
    /// set, not against the repository the linter was invoked in.
    ///
    /// The invocation-root comparison is the tempting one and it is wrong in
    /// both directions: it passes every one of the 5 measured mis-filings
    /// (their `Observed in` names `platform`, whose `issues/` exists) and fails
    /// every record that legitimately names a repository this workspace cannot
    /// resolve — which is most of them.
    ///
    /// @tag issues
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_observed_in_must_name_the_repository_whose_issues_directory_holds_the_file() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let outer = root.path().join("outer");
        let nested = outer.join("nested");
        for dir in [
            outer.join(".git"),
            outer.join("issues"),
            nested.join(".git"),
            nested.join("issues"),
        ] {
            std::fs::create_dir_all(&dir).expect("mkdir");
        }
        // Premise: the destination the rule would name actually exists.
        assert!(nested.join("issues").is_dir());

        let lint_at = |dir: &Path, observed_in: &str| {
            let content =
                ISSUE_SKELETON.replace(":observed_in: agent-harbor @ d3e7c9e99c", observed_in);
            let path = dir.join(ISSUE_NAME);
            std::fs::write(&path, &content).expect("write");
            let file = StatusFile::parse(&content, &path).expect("parses");
            lint_issue(&file, &path, false)
        };

        // Mis-filed: the named repository is reachable and has its own
        // `issues/`, and this file is not in it.
        let result = lint_at(&outer.join("issues"), ":observed_in: nested @ abc1234");
        // The destination is a path, spelled with the platform's separator.
        let destination = Path::new("nested").join("issues").display().to_string();
        assert!(
            result.warnings.iter().any(|w| {
                w.message.contains("names 'nested'") && w.message.contains(&destination)
            }),
            "a resolvable destination must be named, got {:?}",
            messages(&result),
        );

        // Correctly filed: the same token, in the repository it names.
        let result = lint_at(&nested.join("issues"), ":observed_in: nested @ abc1234");
        assert!(
            result.warnings.is_empty(),
            "a record stored in the repository it names is not mis-filed, got {:?}",
            messages(&result),
        );

        // Legitimate: a repository this workspace cannot resolve. This is the
        // case an invocation-root comparison fails.
        let result = lint_at(
            &outer.join("issues"),
            ":observed_in: some-upstream @ abc1234",
        );
        assert!(
            result.warnings.is_empty(),
            "a record naming an unreachable repository is where it has to be, got {:?}",
            messages(&result),
        );

        // And a directory that is not a repository is not a destination, even
        // though it has an `issues/`.
        std::fs::create_dir_all(outer.join("not-a-repo/issues")).expect("mkdir");
        let result = lint_at(&outer.join("issues"), ":observed_in: not-a-repo @ abc1234");
        assert!(
            result.warnings.is_empty(),
            "a plain directory is not a repository, got {:?}",
            messages(&result),
        );
    }

    /// The posture is advisory where the corpus has a backlog and failing where
    /// it does not — and after the conversion exactly one rule has a backlog.
    ///
    /// `Issue-Files.md` § "Posture" is a rule about the MEASURED corpus: a rule
    /// with a backlog warns because "a cleanup is not a reason to block a
    /// commit about something else", and a rule at zero violations fails,
    /// because "failing is what keeps them at zero". Both directions are
    /// asserted, because each has its own failure: every-rule-an-error blocks
    /// every unrelated commit while a real backlog is open, and
    /// every-rule-a-warning lets a rule at zero regress silently.
    ///
    /// WHAT MOVED, and why this cell reads the way it does. The specification
    /// chose advisory for three rules against a 52-file Markdown corpus — 8
    /// missing `* Evidence` sections, 18 copied `(optional)` parentheticals and
    /// 5 misfiled `:observed_in:` repositories. `3b69f3f651` converted the
    /// corpus and cleared the first two to **0 of 42**, so by the posture's own
    /// argument they fail now, and this cell asserts they do. Only
    /// `:observed_in:` ownership still has a backlog — 3 of 42, whose
    /// destination is inside the `platform` submodule — so it is the only rule
    /// that may warn, and the cell asserts that too: every other fixture below
    /// is required to produce NO warning at all, which is what stops a future
    /// rule being quietly added on the advisory side.
    ///
    /// @tag issues
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_the_one_rule_with_a_live_backlog_warns_and_every_rule_at_zero_violations_fails() {
        // The premise every other cell rests on: the skeleton is clean.
        let clean = lint_issue_content(ISSUE_SKELETON);
        assert!(
            clean.errors.is_empty() && clean.warnings.is_empty(),
            "the skeleton must be conformant, got {:?}",
            messages(&clean),
        );

        // ADVISORY — and this is now the only one. `:observed_in:` ownership
        // has a live backlog of 3: the destination is `platform/issues/`, a
        // submodule, so closing them is not this campaign's to do. The fixture
        // is a nested repository carrying its own `issues/`, because that is
        // what makes the rule's destination resolvable at all.
        let workspace = tempfile::tempdir().expect("a temporary directory");
        let outer = workspace.path().join("outer");
        let nested = outer.join("nested");
        for dir in [
            outer.join(".git"),
            outer.join("issues"),
            nested.join(".git"),
            nested.join("issues"),
        ] {
            std::fs::create_dir_all(&dir).expect("mkdir");
        }
        let misfiled = ISSUE_SKELETON.replace(
            ":observed_in: agent-harbor @ d3e7c9e99c",
            ":observed_in: nested @ abc1234",
        );
        let misfiled_path = outer.join("issues").join(ISSUE_NAME);
        std::fs::write(&misfiled_path, &misfiled).expect("write");
        let result = lint_issue(
            &StatusFile::parse(&misfiled, &misfiled_path).expect("parses"),
            &misfiled_path,
            false,
        );
        assert!(
            result.errors.is_empty(),
            "a mis-filing whose destination is a submodule must not block a commit, got {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>(),
        );
        assert!(
            result.warnings.iter().any(|w| w.message.contains(":observed_in:")),
            "and it must still be reported, got {:?}",
            messages(&result),
        );

        // FAILING, because the conversion emptied their backlogs. These two
        // were advisory when the specification was written and are the reason
        // this cell was rewritten: a warning here exits zero, so a record that
        // omits `* Evidence` or copies the parenthetical would land unnoticed
        // and the measured zero would stop being zero.
        let no_evidence = ISSUE_SKELETON.replace(
            "* Evidence\n\n  `ah thing --probe` printed the output quoted above.\n\n",
            "",
        );
        let result = lint_issue_content(&no_evidence);
        assert!(
            result.errors.iter().any(|e| e.message.contains("* Evidence")),
            "a missing Evidence section is an ERROR at 0 of 42, got {:?}",
            messages(&result),
        );
        assert!(
            result.warnings.is_empty(),
            "and nothing about it is advisory any more, got {:?}",
            messages(&result),
        );

        // An `* Evidence` heading with nothing under it is the same failure:
        // the conversion was told to surface the 8 rather than stub them, and a
        // stub that only warned would have been the hiding place.
        let empty_evidence = ISSUE_SKELETON.replace(
            "  `ah thing --probe` printed the output quoted above.\n",
            "",
        );
        let result = lint_issue_content(&empty_evidence);
        assert!(
            result.errors.iter().any(|e| e.message.contains("is empty")),
            "an empty Evidence section is an error, got {:?}",
            messages(&result),
        );
        assert!(
            result.warnings.is_empty(),
            "and not a warning: {:?}",
            messages(&result)
        );

        let parenthetical = ISSUE_SKELETON.replace(
            "* Related",
            "* Suggested direction (optional)\n\n  Make them agree.\n\n* Related",
        );
        let result = lint_issue_content(&parenthetical);
        assert!(
            result.errors.iter().any(|e| e.message.contains("(optional)")),
            "a copied parenthetical is an ERROR at 0 of 42, got {:?}",
            messages(&result),
        );
        assert!(
            result.warnings.is_empty(),
            "and nothing about it is advisory any more, got {:?}",
            messages(&result),
        );

        // Failing: the rules measured at zero violations all along.
        let reordered = ISSUE_SKELETON.replace(
            "  :status: open\n  :recorded: 2026-10-07\n",
            "  :recorded: 2026-10-07\n  :status: open\n",
        );
        let result = lint_issue_content(&reordered);
        assert!(
            result.errors.iter().any(|e| e.message.contains("out of order")),
            "required-property order is an error, got {:?}",
            messages(&result),
        );

        // The `#+PROPERTY:` line goes AFTER the title on purpose. Put before
        // it, the title rule ALSO fires — its message quotes the offending
        // first line verbatim, so a `contains("#+PROPERTY")` assertion would
        // pass with the drawer-syntax rule deleted, which is how this cell was
        // vacuous when it was first written.
        let inline_property =
            ISSUE_SKELETON.replace("* Issue\n", "#+PROPERTY: status open\n\n* Issue\n");
        let result = lint_issue_content(&inline_property);
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.message.contains("must use :PROPERTIES: block syntax")),
            "drawer syntax is an error, got {:?}",
            messages(&result),
        );
        assert!(
            !result.errors.iter().any(|e| e.message.contains("not the #+TITLE line")),
            "and the title rule must not be what reported it: {:?}",
            messages(&result),
        );

        // The title: a non-empty `#+TITLE:` as the first non-blank line.
        let untitled =
            ISSUE_SKELETON.replace("#+TITLE: A command reports success while erroring\n", "");
        let result = lint_issue_content(&untitled);
        assert!(
            result.errors.iter().any(|e| e.message.contains("Missing #+TITLE")),
            "a missing title is an error, got {:?}",
            messages(&result),
        );
        let buried = ISSUE_SKELETON.replace(
            "#+TITLE:",
            "An introductory paragraph nobody asked for.\n\n#+TITLE:",
        );
        let result = lint_issue_content(&buried);
        assert!(
            result.errors.iter().any(|e| e.message.contains("not the #+TITLE line")),
            "a title that is not the first non-blank line is an error, got {:?}",
            messages(&result),
        );

        let drifted = ISSUE_SKELETON.replace(":recorded: 2026-10-07", ":recorded: 2026-09-30");
        let result = lint_issue_content(&drifted);
        assert!(
            result.errors.iter().any(|e| e.message.contains("filename's date")),
            "date agreement is an error, got {:?}",
            messages(&result),
        );

        // And the extra property stays permitted AFTER the required four, so
        // the drawer is still extensible.
        let extended = ISSUE_SKELETON.replace("  :END:", "  :narrowed: 2026-10-07\n  :END:");
        let result = lint_issue_content(&extended);
        assert!(
            result.errors.is_empty(),
            "an extra property after the four is permitted, got {:?}",
            messages(&result),
        );

        // THE CLOSING CLAUSE OF THE POSTURE, asserted as a set rather than per
        // rule: over a corpus with no repository to resolve, NOTHING warns.
        // `:observed_in:` ownership is the only advisory rule, and its
        // diagnostic needs a resolvable destination, so every defect reachable
        // from a bare path must land on the error side. A rule quietly added as
        // a warning later fails here, which is the regression the posture
        // principle exists to prevent and the reason this is a sweep and not a
        // list.
        for (what, content) in [
            ("no Evidence", &no_evidence),
            ("an empty Evidence", &empty_evidence),
            ("a copied parenthetical", &parenthetical),
            ("a reordered drawer", &reordered),
            ("an inline property", &inline_property),
            ("no title", &untitled),
            ("a buried title", &buried),
            ("a drifted date", &drifted),
        ] {
            let result = lint_issue_content(content);
            assert!(
                result.warnings.is_empty(),
                "{what} must be an error and nothing else; the only advisory rule is \
                 :observed_in: ownership, got {:?}",
                messages(&result),
            );
            assert!(
                !result.errors.is_empty(),
                "{what} must be reported at all, got {:?}",
                messages(&result),
            );
        }
    }

    /// Naming and structure validation reject what their families name.
    ///
    /// WHY THIS CELL EXISTS. `Issue-Files.md` § "Rule families, mirroring the
    /// sibling" names four families, and the cells beside this one pin the
    /// property-validation family almost entirely — the vocabulary, the
    /// qualifier, the date, the ownership rule. Mutation testing after M1
    /// landed found the other two largely unpinned: deleting the naming regex's
    /// refusal, accepting a second `* Issue` section, never firing the
    /// section-order rule, accepting an unlisted section before `* Related`,
    /// and accepting a stubbed `* Suggested direction` all left every cell
    /// green. Each is a clause of § "The structural bar" that M2 is specified
    /// to raise `issue.confirmed` to, so an unpinned clause here is a clause
    /// M2 inherits as already-working when it is not.
    ///
    /// @tag issues
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_naming_and_structure_validation_reject_what_their_families_name() {
        // Premise: the skeleton under its conformant name is clean, so each
        // arm below is attributable to the one thing it changed.
        assert!(lint_issue_content(ISSUE_SKELETON).errors.is_empty());

        // NAMING. The basename is `YYYY-MM-DD-<kebab-case-slug>.org`, and a
        // name that is not is refused rather than silently skipped — the date
        // in the name is the only record of when an issue was filed once the
        // file is deleted.
        let result = lint_issue_named(ISSUE_SKELETON, "not-an-issue.org");
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.message.contains("does not match YYYY-MM-DD-<kebab-case-slug>")),
            "a name outside the pattern is refused, got {:?}",
            messages(&result),
        );
        // A name whose date-shaped prefix is not a calendar date fails as that,
        // not as a pattern mismatch: `\d{4}-\d{2}-\d{2}` admits 2026-13-45.
        let result = lint_issue_named(
            &ISSUE_SKELETON.replace(":recorded: 2026-10-07", ":recorded: 2026-13-45"),
            "2026-13-45-a-defect.org",
        );
        assert!(
            result.errors.iter().any(|e| e.message.contains("not a calendar date")),
            "a date-shaped non-date fails as a date, got {:?}",
            messages(&result),
        );
        assert!(
            !result
                .errors
                .iter()
                .any(|e| e.message.contains("does not match YYYY-MM-DD-<kebab-case-slug>")),
            "and not as a pattern mismatch: {:?}",
            messages(&result),
        );
        // Upper case and underscores are outside `[a-z0-9-]`, which is the
        // charset the notification channel will accept the name under.
        for refused in [
            "2026-10-07-A-Defect.org",
            "2026-10-07-a_defect.org",
            "2026-10-07-.org",
        ] {
            assert!(
                lint_issue_named(ISSUE_SKELETON, refused)
                    .errors
                    .iter()
                    .any(|e| e.message.contains("does not match")),
                "{refused} is outside the pattern",
            );
        }

        // STRUCTURE: exactly one `* Issue` section. Two drawers is two answers
        // to "what is this record's status", and the rules read the first.
        let two_drawers = ISSUE_SKELETON.replace(
            "* Observed",
            "* Issue\n  :PROPERTIES:\n  :status: filed\n  :END:\n\n* Observed",
        );
        let result = lint_issue_content(&two_drawers);
        assert!(
            result.errors.iter().any(|e| e.message.contains("Found 2 '* Issue' sections")),
            "a second drawer is refused, got {:?}",
            messages(&result),
        );

        // STRUCTURE: an `* Issue` section with no drawer at all.
        let no_drawer = ISSUE_SKELETON.replace(
            "  :PROPERTIES:\n  :status: open\n  :recorded: 2026-10-07\n  \
             :observed_in: agent-harbor @ d3e7c9e99c\n  \
             :area: crates/ah-cli/src/lint.rs\n  :END:\n",
            "",
        );
        let result = lint_issue_content(&no_drawer);
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.message.contains("carries no :PROPERTIES: drawer")),
            "a drawerless '* Issue' is refused, got {:?}",
            messages(&result),
        );

        // STRUCTURE: section order is the table's order.
        let swapped = ISSUE_SKELETON
            .replace("* Observed\n\n  It printed `ok` and exited 1.\n\n", "")
            .replace(
                "* Evidence",
                "* Observed\n\n  It printed `ok` and exited 1.\n\n* Evidence",
            );
        let result = lint_issue_content(&swapped);
        assert!(
            result.errors.iter().any(|e| e.message.contains("is out of order")),
            "`* Observed` after `* Expected` is out of order, got {:?}",
            messages(&result),
        );

        // STRUCTURE: an unlisted section is permitted only after `* Related`.
        let before = ISSUE_SKELETON.replace("* Related", "* Notes\n\n  An aside.\n\n* Related");
        let result = lint_issue_content(&before);
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.message.contains("is not one of the issue sections")),
            "an unlisted section before `* Related` is refused, got {:?}",
            messages(&result),
        );
        // And the control: the same section after it is fine, which is what
        // keeps this a placement rule rather than a whitelist.
        let after = format!("{ISSUE_SKELETON}\n* Notes\n\n  An aside.\n");
        let result = lint_issue_content(&after);
        assert!(
            result.errors.is_empty(),
            "an unlisted section after `* Related` is permitted, got {:?}",
            messages(&result),
        );

        // STRUCTURE: an absent optional section is absent, not stubbed.
        let stubbed = ISSUE_SKELETON.replace("* Related", "* Suggested direction\n\n* Related");
        let result = lint_issue_content(&stubbed);
        assert!(
            result.errors.iter().any(|e| e.message.contains("is absent, not stubbed")),
            "an empty `* Suggested direction` is refused, got {:?}",
            messages(&result),
        );
    }

    /// Every required property carries a value, and an extra one comes after
    /// the four.
    ///
    /// Two clauses that look like the ordering rule beside them and are not.
    /// The order check compares only the required four against each other, so
    /// it says nothing about a drawer that leads with `:narrowed:`; and a
    /// present-but-empty `:observed_in:` satisfies "present, in that order"
    /// while answering nothing — § "The structural bar" clause 5 asks for both.
    /// Mutations that deleted each left every cell green.
    ///
    /// @tag issues
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_required_property_must_carry_a_value_and_extras_come_after_the_four() {
        for required in ["status", "recorded", "observed_in", "area"] {
            let emptied = match required {
                "status" => ISSUE_SKELETON.replace(":status: open", ":status:"),
                "recorded" => ISSUE_SKELETON.replace(":recorded: 2026-10-07", ":recorded:"),
                "observed_in" => ISSUE_SKELETON
                    .replace(":observed_in: agent-harbor @ d3e7c9e99c", ":observed_in:"),
                _ => ISSUE_SKELETON.replace(":area: crates/ah-cli/src/lint.rs", ":area:"),
            };
            let result = lint_issue_content(&emptied);
            assert!(
                result
                    .errors
                    .iter()
                    .any(|e| e.message == format!("Property ':{required}:' is empty")),
                "an empty :{required}: is refused as empty, got {:?}",
                messages(&result),
            );
        }

        // The drawer stays extensible — asserted in the posture cell — but the
        // extension goes AFTER the four, because the four are what a reader
        // and the confirmation bar look for first.
        let leading_extra = ISSUE_SKELETON.replace(
            "  :status: open",
            "  :narrowed: 2026-10-07\n  :status: open",
        );
        let result = lint_issue_content(&leading_extra);
        assert!(
            result.errors.iter().any(|e| {
                e.message.contains("Additional property ':narrowed:'")
                    && e.message.contains("before the four required properties")
            }),
            "an extra property before the four is refused, got {:?}",
            messages(&result),
        );
        // And it is NOT reported as the required four being out of order,
        // which they are not: one defect, one diagnostic.
        assert!(
            !result.errors.iter().any(|e| e.message.contains("out of order")),
            "the four are still in order: {:?}",
            messages(&result),
        );
    }

    /// `:area:` path existence is opt-in, and judges only the path-shaped
    /// entries.
    ///
    /// Opt-in for the reason the sibling spec makes the equivalent check
    /// opt-in: the pre-commit hook runs plain `ah lint` and must not fail on a
    /// path a record legitimately names ahead of time. And only the path-shaped
    /// entries, because `:area:` is specified as "one or more paths **or
    /// subsystem names**" and a subsystem name is not a path that can be made
    /// to exist — a rule that demanded existence of every token would make
    /// `--check-paths` unusable on the live corpus, every record of which mixes
    /// the two.
    ///
    /// The fixture is a real directory tree rather than a string, because the
    /// rule's whole content is a filesystem question asked relative to the
    /// repository root the walk up from the file found.
    ///
    /// @tag issues
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_check_paths_is_opt_in_and_judges_only_the_path_shaped_area_entries() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let repo = root.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
        std::fs::create_dir_all(repo.join("issues")).expect("mkdir issues");
        std::fs::create_dir_all(repo.join("crates/ah-cli/src")).expect("mkdir src");
        std::fs::write(repo.join("crates/ah-cli/src/lint.rs"), "// real\n").expect("write");

        let content = ISSUE_SKELETON.replace(
            ":area: crates/ah-cli/src/lint.rs",
            ":area: `crates/ah-cli/src/lint.rs` the dispatch, crates/ah-cli/src/gone.rs, \
             reviewer supervision",
        );
        let path = repo.join("issues").join(ISSUE_NAME);
        std::fs::write(&path, &content).expect("write the issue");
        let lint = |check_paths: bool| {
            let file = StatusFile::parse(&content, &path).expect("parses");
            lint_issue(&file, &path, check_paths)
        };

        // Premise: the real path exists and the dangling one does not, so the
        // difference below is the rule and not the fixture.
        assert!(repo.join("crates/ah-cli/src/lint.rs").exists());
        assert!(!repo.join("crates/ah-cli/src/gone.rs").exists());

        // OFF by default: the hook stays fast and does not fail on a path a
        // record names ahead of time.
        let result = lint(false);
        assert!(
            result.errors.is_empty(),
            "`:area:` existence must not be checked without --check-paths, got {:?}",
            messages(&result),
        );

        // ON: the dangling path is named, and only it.
        let result = lint(true);
        let named: Vec<&String> = result
            .errors
            .iter()
            .filter(|e| e.message.contains(":area: names"))
            .map(|e| &e.message)
            .collect();
        assert_eq!(
            named.len(),
            1,
            "exactly the dangling path is reported, got {:?}",
            messages(&result),
        );
        assert!(
            named[0].contains("crates/ah-cli/src/gone.rs"),
            "and it is the dangling one, got {:?}",
            named,
        );
        // The subsystem name is not a path and must not be demanded to exist,
        // which is the clause that keeps `--check-paths` usable at all.
        assert!(
            !messages(&result).iter().any(|m| m.contains("supervision")),
            "a subsystem name is not a path, got {:?}",
            messages(&result),
        );
    }

    /// A Markdown issue is advisory while the directory is mid-migration and
    /// rejected once the corpus around it has converted.
    ///
    /// The switch is the state of the directory and not a flag: a format with
    /// two spellings is two formats, and the dual-read path is the thing most
    /// likely to outlive its reason. See [`lint_markdown_issue`] for why the
    /// specification's "when `issues/` holds no `.md`" is read as the three
    /// states a directory can actually be in.
    ///
    /// @tag issues
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_markdown_issue_is_advisory_while_the_directory_holds_one_and_rejected_once_it_does_not()
     {
        const MARKDOWN: &str = r#"# A command reports success while erroring

|             |                              |
| ----------- | ---------------------------- |
| Status      | open                         |
| Recorded    | 2026-10-07                   |
| Observed in | agent-harbor @ d3e7c9e99c    |
| Area        | crates/ah-cli/src/lint.rs    |

## Observed

It printed `ok` and exited 1.

## Expected

`specs/Thing.md` § "Exit status" says the two agree.

## Evidence

`ah thing --probe` printed the output quoted above.

## Related

None.
"#;
        let name = "2026-10-07-a-command-reports-success-while-erroring.md";
        let root = tempfile::tempdir().expect("a temporary directory");

        // Mid-migration: another `.md` is still unconverted beside it.
        let mid = root.path().join("mid/issues");
        std::fs::create_dir_all(&mid).expect("mkdir");
        std::fs::write(mid.join(name), MARKDOWN).expect("write");
        std::fs::write(mid.join("2026-10-06-another.md"), MARKDOWN).expect("write");
        std::fs::write(mid.join("2026-10-05-converted.org"), ISSUE_SKELETON).expect("write");
        let result = lint_markdown_issue(MARKDOWN, &mid.join(name), false);
        assert!(
            result.errors.is_empty(),
            "a conformant Markdown issue is accepted during the migration, got {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>(),
        );
        assert!(
            result.warnings.iter().any(|w| w.message.contains("deprecated-format")),
            "and it is marked, got {:?}",
            messages(&result),
        );

        // Not yet started: the whole corpus is still Markdown, so the lone file
        // in a repository that has not converted stays advisory.
        let unstarted = root.path().join("unstarted/issues");
        std::fs::create_dir_all(&unstarted).expect("mkdir");
        std::fs::write(unstarted.join(name), MARKDOWN).expect("write");
        let result = lint_markdown_issue(MARKDOWN, &unstarted.join(name), false);
        assert!(
            result.errors.is_empty(),
            "an unconverted corpus is advisory, got {:?}",
            result.errors.iter().map(|e| &e.message).collect::<Vec<_>>(),
        );

        // Converted: the corpus around it is `.org` and this is the only `.md`.
        let done = root.path().join("done/issues");
        std::fs::create_dir_all(&done).expect("mkdir");
        std::fs::write(done.join(name), MARKDOWN).expect("write");
        std::fs::write(done.join("2026-10-05-converted.org"), ISSUE_SKELETON).expect("write");
        let result = lint_markdown_issue(MARKDOWN, &done.join(name), false);
        assert!(
            result.errors.iter().any(|e| e.message.contains("is Markdown")),
            "a .md in a converted directory is rejected, got {:?}",
            messages(&result),
        );

        // The Markdown-era rules are the same rules read off the header table,
        // not a non-emptiness check: `fixed` is refused there too.
        let fixed = MARKDOWN.replace("| Status      | open", "| Status      | fixed");
        let result = lint_markdown_issue(&fixed, &mid.join(name), false);
        assert!(
            result.errors.iter().any(|e| e.message.contains("Invalid Status 'fixed'")),
            "the vocabulary clause reads the Status cell, got {:?}",
            messages(&result),
        );
        // And `in-progress` is the Markdown spelling of `in_progress`.
        let hyphenated = MARKDOWN.replace("| Status      | open", "| Status      | in-progress");
        assert!(
            lint_markdown_issue(&hyphenated, &mid.join(name), false).errors.is_empty(),
            "in-progress is the Markdown-era spelling",
        );

        // The POSTURE is per rule, not per spelling of the format: the two
        // rules the conversion emptied fail on this side too. What stays
        // advisory about a `.md` is the deprecated-format marker — that the
        // file has not been converted — and not whether the record is
        // conformant.
        let no_evidence = MARKDOWN.replace(
            "## Evidence\n\n`ah thing --probe` printed the output quoted above.\n\n",
            "",
        );
        let result = lint_markdown_issue(&no_evidence, &mid.join(name), false);
        assert!(
            result.errors.iter().any(|e| e.message.contains("## Evidence")),
            "a missing Evidence section is an error in the Markdown era too, got {:?}",
            messages(&result),
        );
        let parenthetical = MARKDOWN.replace(
            "## Related",
            "## Suggested direction (optional)\n\nMake them agree.\n\n## Related",
        );
        let result = lint_markdown_issue(&parenthetical, &mid.join(name), false);
        assert!(
            result.errors.iter().any(|e| e.message.contains("parenthetical")),
            "the copied parenthetical is an error in the Markdown era too, got {:?}",
            messages(&result),
        );
        // And the marker itself is still the advisory part, so a conformant
        // unconverted record is reported without blocking anything.
        assert!(
            result.warnings.iter().any(|w| w.message.contains("deprecated-format")),
            "the deprecated-format marker stays advisory, got {:?}",
            messages(&result),
        );
    }

    /// A plan whose only milestone has the given `*** Verification` body.
    fn verification_plan(entries: &str) -> String {
        format!(
            "#+TITLE: Verification Records Plan\n\n* Document\n  :PROPERTIES:\n  :next_steps: Check the records\n  :last_updated: 2026-11-16\n  :current_milestone: M0\n  :END:\n\n* Introduction\n  :PROPERTIES:\n  :initiative_goals: Verification entry records\n  :related_specs: ah-lib/specs/Milestones-Files.md\n  :END:\n\n* Milestones\n\n** M0: Records\n   :PROPERTIES:\n   :status: in_progress\n   :END:\n\n*** Deliverables\n    - [ ] Records\n\n*** Verification\n{entries}"
        )
    }

    /// `(rule_id, line, message)` of every lint error, in output order.
    fn error_triples(result: &LintResult) -> Vec<(Option<String>, Option<usize>, String)> {
        result
            .errors
            .iter()
            .map(|e| (e.rule_id.clone(), e.line, e.message.clone()))
            .collect()
    }

    /// FM1: `verification.entry` (ah-lib/specs/milestones-file.schema.toml)
    /// reports each malformed Verification entry, and `ah lint` prints its
    /// diagnostics where the Rust rules it replaced printed them: after the
    /// entry's Rust uniqueness error, before the next entry's diagnostics.
    /// Rejection twin of
    /// `test_verification_entry_schema_rule_accepts_the_entries_ah_lint_reads`.
    ///
    /// @tag milestones-lint
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_verification_entry_schema_rule_reports_each_defect_in_entry_order() {
        let source = verification_plan(
            "    - test_name: test_twice\n      description: First\n      status: pending\n\
             \x20   - test_name: test_twice\n      description: Second\n      status: Shipped, 3 passed\n\
             \x20   - description: No name\n      status: pending\n\
             \x20   - test_name: 'test_quoted'\n      file: a.rs\n\
             \x20   - test_name: test_hollow\n      description: Empty high-assurance fields\n      status: passed\n      anti_vacuity:\n      control_arm:\n      falsifier:\n      allowed_mocks:\n",
        );
        let schema = shipped_schema();
        // The schema alone, as `oq validate` reports it: one rule ID, and a
        // diagnostic per defect in entry order.
        let entry_rule: Vec<_> = schema
            .validate(&source)
            .unwrap()
            .diagnostics
            .into_iter()
            .filter(|d| d.rule_id == VERIFICATION_ENTRY_RULE)
            .map(|d| (d.line, d.message, d.severity))
            .collect();
        let invalid = "Invalid status 'Shipped, 3 passed' for test 'test_twice', leading verb must be one of: pending, passing/passed, failing/failed, completed, done, delivered/DELIVERED";
        let empty = |property: &str| {
            format!("Verification entry 'test_hollow' has empty {property} property")
        };
        let expected = vec![
            (Some(30), invalid.to_string()),
            (Some(33), "Verification entry missing test_name".to_string()),
            (
                Some(35),
                "Verification entry 'test_quoted' missing description".to_string(),
            ),
            (
                Some(35),
                "Verification entry 'test_quoted' missing status".to_string(),
            ),
            (Some(37), empty("vacuity_guard")),
            (Some(37), empty("negative_control")),
            (Some(37), empty("falsifying_mutation")),
            (Some(37), empty("allowed_mocks")),
        ];
        assert_eq!(
            entry_rule.iter().map(|(l, m, _)| (*l, m.clone())).collect::<Vec<_>>(),
            expected
        );
        assert!(entry_rule.iter().all(|(_, _, s)| *s == oq_core::Severity::Error));

        // Through `ah lint`: the Rust duplicate error stays first at its entry.
        let rule = Some(VERIFICATION_ENTRY_RULE.to_string());
        let mut printed = vec![(
            None,
            Some(30),
            "Duplicate test name: test_twice".to_string(),
        )];
        printed.extend(expected.into_iter().map(|(l, m)| (rule.clone(), l, m)));
        assert_eq!(error_triples(&lint_content(&source)), printed);
    }

    /// FM1: positive twin. Entries `ah lint` has always accepted stay clean
    /// under `verification.entry`: aliases, a quoted name, an annotated status,
    /// a ` :: ` and a colon inside values, a field on a deeper-indented line,
    /// a nested list and a list inside a literal block (read as text).
    ///
    /// @tag milestones-lint
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_verification_entry_schema_rule_accepts_the_entries_ah_lint_reads() {
        let entries = "    - test_name: \"test_quoted: a title\"\n      description: Shows `A :: B` and std::io::Error\n      status: passed 2026-11-16; 3 passed, 0 failed\n      anti_vacuity: the control arm\n      control_arm: the twin\n      mutation: drop the check\n      allowed_mocks: none\n\
             \x20   - test_name: build-linux :: Verify the WebUI\n      description: A description-list tag on the first line\n      status: DELIVERED 2026-11-01 at platform 766bd24\n\
             \x20   - test_name: test_nested\n      description: Has notes\n         status: done\n      - a nested note: with a colon\n\
             \x20   - test_name: just test-rust-single some_test\n      Description: Upper-case field names count\n      Status: failing\n";
        let source = verification_plan(entries);
        let result = lint_content(&source);
        assert_eq!(error_triples(&result), vec![], "{source}");
        // Vacuity guard: the same entries with one verb broken are judged, so
        // the clean verdict above was reached by reading them.
        let broken = verification_plan(&entries.replace("Status: failing", "Status: flaky"));
        assert_eq!(
            error_triples(&lint_content(&broken)),
            vec![(
                Some(VERIFICATION_ENTRY_RULE.to_string()),
                Some(41),
                "Invalid status 'flaky' for test 'just test-rust-single some_test', leading verb must be one of: pending, passing/passed, failing/failed, completed, done, delivered/DELIVERED".to_string()
            )]
        );
        // A list Org does not parse (inside a literal block) is still read as
        // list text, as the Rust reader always read it.
        let block = verification_plan(
            "#+begin_src yaml\ntests:\n    - test_name: t_block\n      description: in a block\n      status: SHIPPED\n#+end_src\n",
        );
        assert_eq!(
            error_triples(&lint_content(&block))
                .into_iter()
                .map(|(r, l, _)| (r, l))
                .collect::<Vec<_>>(),
            vec![(Some(VERIFICATION_ENTRY_RULE.to_string()), Some(29))]
        );
    }

    /// The per-entry checks `check_verification_entry` made before they moved
    /// to the schema's `verification.entry` rule, kept verbatim as a frozen
    /// test oracle (messages, order and early returns), applied to the
    /// entries the Rust reader still parses.
    fn legacy_verification_entry_messages(file: &StatusFile) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        let Some(milestones) = executable_milestone_section(file) else {
            return out;
        };
        for milestone in &milestones.subsections {
            let Some(verification) =
                milestone.subsections.iter().find(|s| s.title == "Verification")
            else {
                continue;
            };
            for entry in &verification.verification_entries {
                let line = entry.start_line;
                let Some(raw_test_name) = &entry.test_name else {
                    out.push((line, "Verification entry missing test_name".to_string()));
                    continue;
                };
                let test_name = strip_surrounding_quotes(raw_test_name);
                if entry.description.is_none() {
                    out.push((
                        line,
                        format!("Verification entry '{}' missing description", test_name),
                    ));
                }
                let Some(status) = &entry.status else {
                    out.push((
                        line,
                        format!("Verification entry '{}' missing status", test_name),
                    ));
                    continue;
                };
                if !is_valid_verification_status(verification_status_token(status)) {
                    out.push((
                        line,
                        format!(
                            "Invalid status '{}' for test '{}', leading verb must be one of: \
                             pending, passing/passed, failing/failed, completed, done, \
                             delivered/DELIVERED",
                            status, test_name,
                        ),
                    ));
                }
                for (name, value) in [
                    ("vacuity_guard", &entry.vacuity_guard),
                    ("negative_control", &entry.negative_control),
                    ("falsifying_mutation", &entry.falsifying_mutation),
                    ("allowed_mocks", &entry.allowed_mocks),
                ] {
                    if value.as_ref().is_some_and(|v| v.trim().is_empty()) {
                        out.push((
                            line,
                            format!(
                                "Verification entry '{}' has empty {} property",
                                test_name, name
                            ),
                        ));
                    }
                }
            }
        }
        out
    }

    /// FM1 review: differential of `verification.entry` against the frozen
    /// oracle of the Rust checks it replaced, over layouts and characters the
    /// example tests do not reach: Unicode and tab whitespace in keys and
    /// verbs, empty and punctuated verbs, upper-case keys, every alias, last
    /// line wins across a nested item, checkboxes and ordered bullets, blank
    /// lines inside an item, entries under a child heading, a second
    /// milestone, the literal-block fallback (with a property drawer and an
    /// Org list without fields before it), and CRLF. No mocks: the real
    /// parser and the shipped schema.
    ///
    /// @tag milestones-lint
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_verification_entry_schema_rule_matches_the_removed_rust_checks() {
        let bodies = [
            "    - test_name: t1\n      description: d\n      status: passed\u{a0}2026-11-16\n",
            "    - test_name: t2\n      description: d\n      status: flaky\u{a0}x\n",
            "    - test_name: t3\n      description: d\n      status: \u{3000}\n",
            "    - test_name: t4\n      description: d\n      status:\n",
            "    - test_name: t5\n      description: d\n      status: passed;,:\n",
            "    - test_name: t6\n      description: d\n      status: passed:x\n",
            "    - test_name: t7\n      description: d\n      status: DONE\n",
            "    - test_name: t8\n      description: d\n      status: done\u{85}later\n",
            "    - test_name: t9\n      description: d\n      status: done\u{2028}later\n",
            "    - test_name: t10\n      description: d\n      status: done\u{b}later\n",
            "    - test_name: t11\n      description: d\n      status: done\u{1c}later\n",
            "    - test_name: t12\n      description: d\n      status: passed\u{200b}\n",
            "\t- test_name: t13\n\t  status: bogus\n",
            "    - test_name\u{a0}: t14\n      Description\t: d\n      STATUS: bogus\n",
            "    - test_name:\n      status: pending\n",
            "    - test_name: ''\n      status: pending\n",
            "    - test_name: \"t'\n      status: pending\n",
            "    - test_name: '\n      status: pending\n",
            "    - test_name: t15\n      description: d\n      status: passed\n      anti_vacuity:\n      vacuity_guard: set\n      control_arm: x\n      negative_control:\n      falsifier: \u{3000}\n      mutation: m\n      allowed_mocks: \t\n",
            "    - test_name: t16\n      description: d\n      status: passed\n      - test_name: t17\n        status: bogus\n        allowed_mocks:\n",
            "    - [x] test_name: t18\n      status: bogus\n    - [X] test_name: t19\n    - [-] test_name: t20\n    1. test_name: t21\n    2) test_name: t22\n    + test_name: t23\n",
            "    - test_name: t24\n      description: d\n\n      status: bogus\n",
            "    - test_name: t25\n      description: d\n\n\n      status: bogus\n",
            "    - test_name: t25b\n      description: d\n  \n\t\n      status: bogus\n    - test_name: t25c\n\n\n    - status: bogus\n",
            "    - test_name: t26\n  status: less indented\n    - test_name: t27\n",
            "    - description: only\n      file: f.rs\n    - plain note\n    - file: g.rs\n",
            "    - note without fields\n**** Child heading\n     - test_name: t28\n       status: bogus\n",
            "    - foo :: test_name: t29\n      status: pending\n    - status: done :: x\n",
            "    :PROPERTIES:\n    :x: y\n    :END:\n#+begin_src yaml\n- test_name: t30\n  status: bogus\n1. description: d\n#+end_src\n",
            "    - note\n#+begin_example\n- test_name: t31\n  status: bogus\n#+end_example\n",
            "#+begin_src yaml\n* test_name: t32\n- test_name: t33\n#+end_src\n",
        ];
        let mut checked = 0;
        for body in bodies {
            let mut source = verification_plan(body);
            source.push_str(
                "\n** M1: Second\n   :PROPERTIES:\n   :status: planned\n   :END:\n\n*** Deliverables\n    - [ ] More\n\n*** Verification\n    - test_name: t1\n      status: maybe\n",
            );
            for source in [source.clone(), source.replace('\n', "\r\n")] {
                let file = StatusFile::parse(&source, Path::new("test.status.org")).unwrap();
                let expected = legacy_verification_entry_messages(&file);
                let actual: Vec<_> = shipped_schema()
                    .validate(&source)
                    .unwrap()
                    .diagnostics
                    .into_iter()
                    .filter(|d| d.rule_id == VERIFICATION_ENTRY_RULE)
                    .map(|d| (d.line.unwrap(), d.message))
                    .collect();
                assert_eq!(actual, expected, "{source:?}");
                checked += expected.len();
            }
        }
        // Vacuity guard: the oracle reported something for most bodies.
        assert!(checked > 60, "{checked}");
    }
}
