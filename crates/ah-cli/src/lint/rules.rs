// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lint rules for milestone files.
//!
//! This module implements the validation rules specified in
//! `specs/Milestones-Files.md` (also applied to legacy `.status.org`
//! and `.plan.org` files).

use super::parser::{StatusFile, VerificationEntry};
use regex::Regex;
use std::collections::HashSet;
use std::path::Path;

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
}

/// A lint warning (informational, doesn't cause failure).
#[derive(Debug)]
pub struct LintWarning {
    pub message: String,
    pub line: Option<usize>,
}

impl LintResult {
    fn error(&mut self, message: impl Into<String>, line: Option<usize>) {
        self.errors.push(LintError {
            message: message.into(),
            line,
        });
    }

    fn warning(&mut self, message: impl Into<String>, line: Option<usize>) {
        self.warnings.push(LintWarning {
            message: message.into(),
            line,
        });
    }
}

/// Run all lint rules on a status file.
pub fn lint(
    file: &StatusFile,
    file_path: &Path,
    check_tests: bool,
    check_paths: bool,
) -> LintResult {
    let mut result = LintResult::default();

    // Get repository root (parent of the file's directory structure)
    let repo_root = find_repo_root(file_path);

    // Rule: Must have #+TITLE
    check_title(file, &mut result);

    // Rule: No #+PROPERTY: syntax allowed (must use :PROPERTIES: blocks)
    check_no_inline_properties(file, &mut result);

    // Rule: Required top-level sections
    check_required_sections(file, &mut result);

    // Rule: Document section has required properties
    check_document_properties(file, &mut result);

    // Rule: Introduction section has required properties
    check_introduction_properties(file, &mut result);

    // Rule: Milestone structure
    check_milestones(file, &mut result);

    // Rule: No prohibited sections
    check_no_prohibited_sections(file, &mut result);

    // Rule: Verification entries
    check_verification_entries(file, &mut result, check_tests, repo_root.as_deref());

    // Rule: File paths exist (if check enabled)
    if check_paths {
        check_file_paths(file, &mut result, repo_root.as_deref());
    }

    result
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

fn check_title(file: &StatusFile, result: &mut LintResult) {
    if file.title.is_none() {
        result.error("Missing #+TITLE", Some(1));
    } else if let Some(ref title) = file.title {
        // `.milestones.org` titles end with "Milestones", `.plan.org` with
        // "Plan", legacy `.status.org` with "Status". Split wiki detail
        // pages use the milestone heading itself as the title.
        let ok = ["Milestones", "Plan", "Status"].iter().any(|s| title.ends_with(s))
            || is_split_detail_page(file);
        if !ok {
            result.warning(
                format!(
                    "Title '{}' should end with 'Milestones', 'Plan', or 'Status'",
                    title
                ),
                file.title_line,
            );
        }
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

fn check_required_sections(file: &StatusFile, result: &mut LintResult) {
    if is_split_detail_page(file) {
        if !has_any_section(
            file,
            &["Split Milestone Page", "Milestone Page", "Document"],
        ) {
            result.error(
                "Missing required split-page metadata section: * Split Milestone Page",
                None,
            );
        }
        if file.find_section("Milestone Content").is_none() {
            result.error("Missing required section: * Milestone Content", None);
        }
        return;
    }

    let required = ["Document", "Introduction"];

    for section_name in required {
        if file.find_section(section_name).is_none() {
            result.error(
                format!("Missing required section: * {}", section_name),
                None,
            );
        }
    }

    if !has_any_section(file, &["Milestones", "Milestone Index", "Milestone Groups"]) {
        result.error(
            "Missing required section: * Milestones, * Milestone Index, or * Milestone Groups",
            None,
        );
    }
}

fn check_document_properties(file: &StatusFile, result: &mut LintResult) {
    if is_split_detail_page(file) && file.find_section("Document").is_none() {
        return;
    }

    if let Some(doc) = file.find_section("Document") {
        let required_props = ["next_steps", "last_updated", "current_milestone"];

        for prop in required_props {
            if !doc.properties.contains_key(prop) {
                result.error(
                    format!("Document section missing required property: :{}: ", prop),
                    Some(doc.line),
                );
            }
        }

        // Validate last_updated format
        if let Some(prop) = doc.properties.get("last_updated") {
            let date_re = Regex::new(r"^\d{4}-\d{2}-\d{2}$").unwrap();
            if !date_re.is_match(&prop.value) {
                result.error(
                    format!("Invalid date format '{}', expected YYYY-MM-DD", prop.value),
                    Some(prop.line),
                );
            }
        }

        // Validate current_milestone format. Accepts phase-letter milestone
        // IDs (M0, F.13, S.2, A.1, E.4, M0b) with an optional workflow prefix
        // such as `IP-M1`.
        if let Some(prop) = doc.properties.get("current_milestone") {
            // Only the leading token is significant; a trailing annotation
            // such as "M7 (completed)" is allowed.
            let token = prop.value.split_whitespace().next().unwrap_or("");
            let milestone_re =
                Regex::new(r"^([A-Z]+-)?[A-Z][A-Za-z0-9_.]*\d[A-Za-z0-9_.]*$").unwrap();
            if !milestone_re.is_match(token) {
                result.error(
                    format!(
                        "Invalid milestone format '{}', expected an ID like M0, F.13, S.2, or IP-M1",
                        prop.value
                    ),
                    Some(prop.line),
                );
            }
        }
    }
}

fn check_introduction_properties(file: &StatusFile, result: &mut LintResult) {
    if is_split_detail_page(file) && file.find_section("Introduction").is_none() {
        return;
    }

    if let Some(intro) = file.find_section("Introduction") {
        let required_props = ["initiative_goals", "related_specs"];

        for prop in required_props {
            if !intro.properties.contains_key(prop) {
                result.error(
                    format!(
                        "Introduction section missing required property: :{}: ",
                        prop
                    ),
                    Some(intro.line),
                );
            }
        }
    }
}

fn check_milestones(file: &StatusFile, result: &mut LintResult) {
    let milestones = match executable_milestone_section(file) {
        Some(m) => m,
        None => return,
    };

    // Accepts phase-letter milestone IDs with an optional workflow prefix:
    // `M0:`, `M8B:`, `F.13:`, `S.2:`, `A.1:`, `E.4:`, `M0.a1:`,
    // `M0b:`, `IP-M1:`, etc.
    let milestone_re =
        Regex::new(r"^([A-Z]+-)?[A-Z][A-Za-z0-9_.]*\d[A-Za-z0-9_.]*:\s*.+$").unwrap();

    for milestone in &milestones.subsections {
        // Check milestone title format
        if !milestone_re.is_match(&milestone.title) {
            result.warning(
                format!(
                    "Milestone title '{}' should match an ID like 'M0: <Name>' or 'F.13: <Name>'",
                    milestone.title
                ),
                Some(milestone.line),
            );
        }

        // Check required :status: property
        if !milestone.properties.contains_key("status") {
            result.error(
                format!("Milestone '{}' missing :status: property", milestone.title),
                Some(milestone.line),
            );
        } else if let Some(prop) = milestone.properties.get("status") {
            // Canonical milestone statuses plus the accepted `done` alias
            // (≡ completed). Truly ad-hoc values are rejected so files get
            // normalized to the canonical vocabulary.
            //
            // `superseded` is terminal like `completed`/`blocked` — see
            // `ah-lib/specs/Milestones-Files.md` §"Terminal statuses". It is
            // absent from every INCOMPLETE_MILESTONE_STATUSES list in the
            // toolchain, so it is excluded from default work selection without
            // any further change: a retired product path must never be handed
            // back to `ah implement`.
            let valid_statuses = [
                "planned",
                "in_progress",
                "partially_completed",
                "completed",
                "blocked",
                "superseded",
                "done",
            ];
            if !valid_statuses.contains(&prop.value.as_str()) {
                result.error(
                    format!(
                        "Invalid milestone status '{}', must be one of: {}",
                        prop.value,
                        valid_statuses.join(", ")
                    ),
                    Some(prop.line),
                );
            }
        }

        if is_wiki_stub(milestone) {
            continue;
        }

        // Check required subsections
        let subsection_titles: HashSet<_> =
            milestone.subsections.iter().map(|s| s.title.as_str()).collect();

        let required_subsections = ["Deliverables", "Verification"];
        for subsection in required_subsections {
            if !subsection_titles.contains(subsection) {
                result.error(
                    format!(
                        "Milestone '{}' missing required subsection: *** {}",
                        milestone.title, subsection
                    ),
                    Some(milestone.line),
                );
            }
        }

        // Check for disallowed subsections. The spec's core set plus the
        // additional sections in established use across milestone files
        // (Goal/Current Reality framing, scope notes, references, etc.).
        // Matched by prefix so parenthetical qualifiers are accepted
        // (e.g. "Verification (E.3)", "Out of scope (later milestones)",
        // "Deferred work (closed by S.4 follow-on)").
        let allowed_subsection_prefixes = [
            "Deliverables",
            "Verification",
            "Implementation Details",
            "Implementation Notes",
            "Key Source Files",
            "Modules to Study",
            "Outstanding Tasks",
            "Goal",
            "Current Reality",
            "Out of scope",
            "References",
            "Notes",
            "Follow-up Tasks",
            "Deferred work",
            "Deferred",
            "Deviations",
            "Manual steps required",
            "Required Test Roots",
            "Supplementary verification",
        ];
        for subsection in &milestone.subsections {
            let title = subsection.title.as_str();
            if !allowed_subsection_prefixes.iter().any(|p| title.starts_with(p)) {
                result.warning(
                    format!(
                        "Unexpected subsection '{}' in milestone '{}'",
                        subsection.title, milestone.title
                    ),
                    Some(subsection.line),
                );
            }
        }
    }
}

fn check_no_prohibited_sections(file: &StatusFile, result: &mut LintResult) {
    let prohibited = [
        "Overview",
        "Approach",
        "Timeline",
        "Dependencies",
        "Future Work",
    ];

    for section in &file.sections {
        for prohibited_name in prohibited {
            if section.title.starts_with(prohibited_name) {
                result.error(
                    format!(
                        "Prohibited section '{}' found - see Status-Files.md for allowed sections",
                        section.title
                    ),
                    Some(section.line),
                );
            }
        }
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
fn is_valid_verification_status(token: &str) -> bool {
    matches!(
        token,
        "pending" | "passing" | "passed" | "failing" | "failed" | "completed" | "done"
    )
}

fn check_verification_entries(
    file: &StatusFile,
    result: &mut LintResult,
    check_tests: bool,
    repo_root: Option<&Path>,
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
) {
    // Must have test_name
    let raw_test_name = match &entry.test_name {
        Some(name) => name,
        None => {
            result.error(
                "Verification entry missing test_name",
                Some(entry.start_line),
            );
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

    // Must have description
    if entry.description.is_none() {
        result.error(
            format!("Verification entry '{}' missing description", test_name),
            Some(entry.start_line),
        );
    }

    // Must have status
    let status = match &entry.status {
        Some(s) => s,
        None => {
            result.error(
                format!("Verification entry '{}' missing status", test_name),
                Some(entry.start_line),
            );
            return;
        }
    };

    // Validate status value. Only the leading whitespace-delimited token is
    // significant; trailing text (a date, "; N passed, M failed" counts) is
    // an allowed human annotation captured alongside the verb.
    let status_token = verification_status_token(status);
    if !is_valid_verification_status(status_token) {
        result.error(
            format!(
                "Invalid status '{}' for test '{}', leading verb must be one of: \
                 pending, passing/passed, failing/failed, completed, done",
                status, test_name,
            ),
            Some(entry.start_line),
        );
    }

    // Validate optional high-assurance properties if present
    if let Some(guard) = &entry.vacuity_guard {
        if guard.trim().is_empty() {
            result.error(
                format!(
                    "Verification entry '{}' has empty vacuity_guard property",
                    test_name
                ),
                Some(entry.start_line),
            );
        }
    }
    if let Some(control) = &entry.negative_control {
        if control.trim().is_empty() {
            result.error(
                format!(
                    "Verification entry '{}' has empty negative_control property",
                    test_name
                ),
                Some(entry.start_line),
            );
        }
    }
    if let Some(mutation) = &entry.falsifying_mutation {
        if mutation.trim().is_empty() {
            result.error(
                format!(
                    "Verification entry '{}' has empty falsifying_mutation property",
                    test_name
                ),
                Some(entry.start_line),
            );
        }
    }
    if let Some(mocks) = &entry.allowed_mocks {
        if mocks.trim().is_empty() {
            result.error(
                format!(
                    "Verification entry '{}' has empty allowed_mocks property",
                    test_name
                ),
                Some(entry.start_line),
            );
        }
    }

    // For test pointers (spec forms 2-4) a `file` is required so the test can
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
/// Forms", forms 2-4) always do: the pointer's whole purpose is to locate one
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
/// target, TypeScript/JavaScript block title, or Rust function name.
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

    // Form 4: Rust function name. A `::`-qualified path (`spec::tests::foo`)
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

fn is_split_detail_page(file: &StatusFile) -> bool {
    file.find_section("Milestone Content").is_some()
}

fn has_any_section(file: &StatusFile, names: &[&str]) -> bool {
    names.iter().any(|name| file.find_section(name).is_some())
}

fn executable_milestone_section(file: &StatusFile) -> Option<&super::parser::Section> {
    file.find_section("Milestones")
        .or_else(|| file.find_section("Milestone Content"))
}

fn is_wiki_stub(section: &super::parser::Section) -> bool {
    section.properties.contains_key("milestone_file")
}

#[cfg(test)]
mod tests {
    use super::super::parser::StatusFile;
    use super::*;
    use std::path::PathBuf;

    fn lint_content(content: &str) -> LintResult {
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        lint(&file, &PathBuf::from("test.status.org"), false, false)
    }

    fn lint_content_with_tests(content: &str) -> LintResult {
        let file = StatusFile::parse(content, &PathBuf::from("test.status.org")).unwrap();
        lint(&file, &PathBuf::from("test.status.org"), true, false)
    }

    /// Verifies that linter reports missing #+TITLE error.
    #[test]
    fn test_missing_title() {
        let result = lint_content("* Document\n");
        assert!(result.errors.iter().any(|e| e.message.contains("TITLE")));
    }

    /// Verifies that linter reports error for inline #+PROPERTY usage.
    #[test]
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

    /// Verifies that linter rejects invalid milestone status values.
    #[test]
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

    /// Verifies that passing unit tests require file property.
    #[test]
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
        // Test pointers (forms 2-4) are always resolved.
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
            lint(&file, &path, true, false)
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
            lint(&file, &path, true, false)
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

    /// A `::`-qualified Rust pointer names the same function.
    #[test]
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
}
