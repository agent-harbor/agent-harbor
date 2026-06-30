// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lint rules for milestone files.
//!
//! This module implements the validation rules specified in
//! `specs/Public/Milestones-Files.md` (also applied to legacy `.status.org`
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
            let valid_statuses = [
                "planned",
                "in_progress",
                "partially_completed",
                "completed",
                "blocked",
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

/// Determine if a test name looks like a shell command rather than a unit test name.
///
/// Command-style tests (like `cargo build -p foo` or `just test-agentfs-fuse`) don't require
/// a `file` property since they're invoked directly. Unit test names (like `test_something`)
/// require a `file` property to locate the test.
///
/// Commands are detected by:
/// - Containing spaces (e.g., "cargo build -p agentfs")
/// - Starting with common command prefixes (cargo, just, npm, yarn, make, etc.)
fn is_command_style_test(test_name: &str) -> bool {
    // Commands with arguments contain spaces
    if test_name.contains(' ') {
        return true;
    }

    // Common command prefixes (without spaces, like single-word commands)
    let command_prefixes = [
        "cargo", "just", "npm", "yarn", "make", "cmake", "gradle", "mvn", "go", "python", "pytest",
        "node", "deno", "bun", "pnpm",
    ];

    for prefix in command_prefixes {
        if test_name == prefix || test_name.starts_with(&format!("{}-", prefix)) {
            return true;
        }
    }

    false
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
    let test_name = match &entry.test_name {
        Some(name) => name,
        None => {
            result.error(
                "Verification entry missing test_name",
                Some(entry.start_line),
            );
            return;
        }
    };

    let is_command = is_command_style_test(test_name);

    // Check for duplicate test names
    // - Unit test names must be globally unique (they represent actual test functions)
    // - Command-style tests must be unique within a milestone (same command can verify
    //   different milestones)
    if is_command {
        if !seen_commands_this_milestone.insert(test_name.clone()) {
            result.error(
                format!("Duplicate command '{}' within same milestone", test_name),
                Some(entry.start_line),
            );
        }
    } else if !seen_unit_test_names.insert(test_name.clone()) {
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

    // For non-pending tests with unit test names, a `file` is required so the
    // test can be located. This is only enforced when test existence is being
    // checked (`ah lint` without --skip-test-check); the fast pre-commit hook
    // runs with --skip-test-check and validates structure/vocabulary only.
    // Command-style tests don't need a file property since they're invoked
    // directly.
    let is_pending = status_token == "pending";
    if check_tests
        && !is_pending
        && is_valid_verification_status(status_token)
        && entry.file.is_none()
        && !is_command
    {
        result.error(
            format!(
                "Test '{}' has status '{}' but no 'file' property - file is required for non-pending unit tests",
                test_name, status_token
            ),
            Some(entry.start_line),
        );
    }

    // If check_tests is enabled and file is provided, verify test exists
    if check_tests {
        if let (Some(file_path), Some(root)) = (&entry.file, repo_root) {
            let full_path = root.join(file_path);
            if !full_path.exists() {
                result.error(
                    format!("File '{}' does not exist", file_path),
                    Some(entry.start_line),
                );
            } else if !is_pending {
                // Only check test existence for non-pending tests
                // For pending tests, the test may not exist yet
                if let Err(e) = verify_test_exists(&full_path, test_name) {
                    result.error(e, Some(entry.start_line));
                }
            }
        }
    }
}

/// Verify that a test function exists in a file.
fn verify_test_exists(file_path: &Path, test_name: &str) -> Result<(), String> {
    let content = std::fs::read_to_string(file_path)
        .map_err(|e| format!("Cannot read '{}': {}", file_path.display(), e))?;

    // Handle Justfile targets specially
    if file_path.file_name().is_some_and(|n| n == "Justfile") {
        // Look for target definition like "test-name:" at start of line
        let target_name = test_name.strip_prefix("just ").unwrap_or(test_name);
        let pattern = format!("{}:", target_name);
        if content.lines().any(|line| line.starts_with(&pattern)) {
            return Ok(());
        }
        return Err(format!(
            "Justfile target '{}' not found in '{}'",
            target_name,
            file_path.display()
        ));
    }

    // For Rust files, look for fn test_name or async fn test_name
    let patterns = [
        format!("fn {}(", test_name),
        format!("fn {} (", test_name),
        format!("async fn {}(", test_name),
        format!("async fn {} (", test_name),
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
                .any(|e| e.message.contains("file is required for non-pending unit tests"))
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
    - test_name: cargo build -p agentfs
      description: Build the crate
      status: passing
    - test_name: just test-agentfs-fuse
      description: Run FUSE tests
      status: passing
"#;
        let result = lint_content(content);
        // Commands don't need file property
        assert!(!result.errors.iter().any(|e| e.message.contains("file is required")));
    }

    /// Verifies that is_command_style_test distinguishes commands from tests.
    #[test]
    fn test_command_style_detection() {
        // Commands with spaces
        assert!(is_command_style_test("cargo build -p foo"));
        assert!(is_command_style_test("just test-agentfs-fuse"));
        assert!(is_command_style_test("npm run test"));

        // Commands without spaces but with known prefixes
        assert!(is_command_style_test("cargo-fmt"));
        assert!(is_command_style_test("just-something"));

        // Unit test names (should not be detected as commands)
        assert!(!is_command_style_test("test_something"));
        assert!(!is_command_style_test("m0_test_foo_bar"));
        assert!(!is_command_style_test("my_test_function"));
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
}
