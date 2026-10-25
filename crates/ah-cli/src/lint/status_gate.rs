// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Evidence-derived milestone status gate (Durable-Execution-State-and-HA M8,
//! chunk M8d — the "CI status gate" deliverable).
//!
//! The milestone files use a hand-set `:status:` property, but the spec
//! requires that status be **evidence-derived, not a hand-set label**: a
//! milestone may only legitimately claim `:status: completed` (or its alias
//! `done`) when **every** linked verification test is `passing`. If any
//! verification entry under a `completed` milestone is `pending` or `failing`,
//! the milestone is making an unbacked claim and the build MUST fail.
//!
//! This is the backing check for the M8 verification test
//! `ci_rejects_completed_with_failing_tests`. It runs over the parsed
//! [`StatusFile`] tree (the same parser `ah lint` uses), so it understands the
//! exact milestone/verification vocabulary defined in
//! `ah-lib/specs/Milestones-Files.md`:
//!
//! - milestone `:status:` accepts `completed` and the alias `done`;
//! - verification `status:` accepts the leading verbs `passing`/`passed` and
//!   `completed`/`done` (all ≡ "passing"), `failing`/`failed`, and `pending`.
//!   Only the leading whitespace-delimited token is significant; a trailing
//!   human annotation (`passed 2026-05-23; 13397 passed, 0 failed`) is ignored.
//!
//! The gate is intentionally narrow: it does not re-run tests, it asserts the
//! *consistency* of the recorded evidence. Re-running the tests is the job of
//! the test suite itself; the gate guarantees a milestone cannot be flipped to
//! `completed` while its own evidence says otherwise.

use std::path::Path;

use super::parser::StatusFile;

/// One milestone whose `completed` claim is contradicted by its evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusGateViolation {
    /// The milestone heading title (e.g. `M8: Production database HA ...`).
    pub milestone_title: String,
    /// 1-based line of the milestone heading.
    pub milestone_line: usize,
    /// The offending verification entry's test name.
    pub test_name: String,
    /// The raw (un-normalized) verification status that is not passing.
    pub test_status: String,
    /// 1-based line of the verification entry.
    pub test_line: usize,
}

/// Normalize a milestone `:status:` value: `true` iff it claims completion.
/// `completed` is canonical; `done` is the accepted alias (see
/// `ah-lib/specs/Milestones-Files.md`). A trailing annotation after the verb
/// (e.g. `completed 2026-06-16`) is tolerated by taking the leading token.
fn milestone_is_completed(raw: &str) -> bool {
    let token = raw.split_whitespace().next().unwrap_or("");
    matches!(token, "completed" | "done")
}

/// The leading verb of a verification `status:`, with any trailing annotation
/// (date / "N passed, M failed" counts) stripped. Mirrors the lint rule's
/// `verification_status_token`.
fn verification_status_token(raw: &str) -> &str {
    raw.split_whitespace().next().unwrap_or("").trim_end_matches([',', ';', ':'])
}

/// `true` iff a verification status verb counts as "passing" for the gate.
/// The accepted passing vocabulary is `passing`/`passed` and the
/// `completed`/`done` aliases (all ≡ passing per the milestone spec). Anything
/// else — `pending`, `failing`, `failed`, or an unrecognized verb — is NOT
/// passing, so a `completed` milestone carrying it is a violation.
pub(crate) fn verification_is_passing(raw: &str) -> bool {
    matches!(
        verification_status_token(raw),
        "passing" | "passed" | "completed" | "done"
    )
}

/// Scan a single parsed milestone file and return every `completed`-milestone /
/// not-passing-test contradiction. An empty vec means the file is consistent.
pub fn check_file(file: &StatusFile) -> Vec<StatusGateViolation> {
    let parsed = check_file_parsed(file);
    if !parsed.is_empty() {
        return parsed;
    }

    check_file_lines(file)
}

fn check_file_parsed(file: &StatusFile) -> Vec<StatusGateViolation> {
    let mut violations = Vec::new();

    let milestones = match file
        .find_section("Milestones")
        .or_else(|| file.find_section("Milestone Content"))
    {
        Some(m) => m,
        None => return violations,
    };

    for milestone in &milestones.subsections {
        // Only milestones that CLAIM completion are gated. A milestone in any
        // other state (planned/in_progress/partially_completed/blocked) is
        // allowed to have non-passing verification entries.
        let claims_completed = milestone
            .properties
            .get("status")
            .map(|p| milestone_is_completed(&p.value))
            .unwrap_or(false);
        if !claims_completed {
            continue;
        }

        let verification = match milestone.subsections.iter().find(|s| s.title == "Verification") {
            Some(v) => v,
            // A completed milestone with NO Verification subsection is a
            // structural error caught by the ordinary linter; the gate only
            // judges recorded test evidence, so there is nothing to contradict.
            None => continue,
        };

        for entry in &verification.verification_entries {
            let test_name = entry.test_name.clone().unwrap_or_default();
            // An entry with no status is a structural error the ordinary linter
            // flags; treat a missing status as NOT passing so the gate never
            // green-lights a completed milestone on absent evidence.
            let raw_status = entry.status.clone().unwrap_or_default();
            if !verification_is_passing(&raw_status) {
                violations.push(StatusGateViolation {
                    milestone_title: milestone.title.clone(),
                    milestone_line: milestone.line,
                    test_name,
                    test_status: raw_status,
                    test_line: entry.start_line,
                });
            }
        }
    }

    violations
}

#[derive(Debug)]
struct RawMilestone {
    title: String,
    line: usize,
    status: String,
    verifications: Vec<RawVerification>,
}

#[derive(Debug)]
struct RawVerification {
    test_name: String,
    status: String,
    line: usize,
}

fn check_file_lines(file: &StatusFile) -> Vec<StatusGateViolation> {
    let mut milestones = Vec::new();
    let mut in_milestone_section = false;
    let mut milestone_section_level = 0;
    let mut current: Option<RawMilestone> = None;
    let mut current_level = 0;
    let mut in_verification = false;
    let mut current_entry: Option<(usize, Vec<String>)> = None;

    for (index, line) in file.lines.iter().enumerate() {
        let line_no = index + 1;
        let trimmed = line.trim();

        if let Some((level, title)) = heading(trimmed) {
            flush_raw_entry(&mut current, &mut current_entry);

            if in_milestone_section && level <= milestone_section_level {
                flush_raw_milestone(&mut milestones, &mut current);
                in_milestone_section = false;
                in_verification = false;
            }

            if level == 1 && matches!(title, "Milestones" | "Milestone Content") {
                flush_raw_milestone(&mut milestones, &mut current);
                in_milestone_section = true;
                milestone_section_level = level;
                in_verification = false;
                continue;
            }

            if in_milestone_section && level == milestone_section_level + 1 {
                flush_raw_milestone(&mut milestones, &mut current);
                current = Some(RawMilestone {
                    title: title.to_string(),
                    line: line_no,
                    status: String::new(),
                    verifications: Vec::new(),
                });
                current_level = level;
                in_verification = false;
                continue;
            }

            if current.is_some() && level == current_level + 1 && title == "Verification" {
                in_verification = true;
                continue;
            }

            if current.is_some() && level <= current_level + 1 {
                in_verification = false;
            }
            continue;
        }

        if let Some(milestone) = current.as_mut() {
            if let Some(status) = trimmed.strip_prefix(":status:") {
                milestone.status = status.trim().to_string();
                continue;
            }
        }

        if in_verification {
            if let Some(entry) = strip_list_marker_prefix(trimmed) {
                flush_raw_entry(&mut current, &mut current_entry);
                current_entry = Some((line_no, vec![entry.trim().to_string()]));
            } else if let Some((_, lines)) = current_entry.as_mut() {
                if !trimmed.is_empty() {
                    lines.push(trimmed.to_string());
                }
            }
        }
    }

    flush_raw_entry(&mut current, &mut current_entry);
    flush_raw_milestone(&mut milestones, &mut current);

    milestones
        .into_iter()
        .filter(|milestone| milestone_is_completed(&milestone.status))
        .flat_map(|milestone| {
            milestone.verifications.into_iter().filter_map(move |verification| {
                (!verification_is_passing(&verification.status)).then(|| StatusGateViolation {
                    milestone_title: milestone.title.clone(),
                    milestone_line: milestone.line,
                    test_name: verification.test_name,
                    test_status: verification.status,
                    test_line: verification.line,
                })
            })
        })
        .collect()
}

fn heading(trimmed: &str) -> Option<(usize, &str)> {
    let stars = trimmed.chars().take_while(|c| *c == '*').count();
    if stars == 0 || !trimmed[stars..].starts_with(' ') {
        return None;
    }
    Some((stars, trimmed[stars + 1..].trim()))
}

fn flush_raw_milestone(milestones: &mut Vec<RawMilestone>, current: &mut Option<RawMilestone>) {
    if let Some(milestone) = current.take() {
        milestones.push(milestone);
    }
}

fn flush_raw_entry(
    current: &mut Option<RawMilestone>,
    current_entry: &mut Option<(usize, Vec<String>)>,
) {
    let Some((line, lines)) = current_entry.take() else {
        return;
    };
    let mut test_name = String::new();
    let mut status = String::new();
    for line_text in lines {
        let Some((key, value)) = line_text.trim().split_once(':') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "test_name" => test_name = value.trim().to_string(),
            "status" => status = value.trim().to_string(),
            _ => {}
        }
    }
    if !test_name.is_empty() || !status.is_empty() {
        if let Some(milestone) = current.as_mut() {
            milestone.verifications.push(RawVerification {
                test_name,
                status,
                line,
            });
        }
    }
}

fn strip_list_marker_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("+ "))
        .or_else(|| trimmed.strip_prefix("* "))
    {
        return Some(rest);
    }

    let index = trimmed.find(['.', ')'])?;
    let (candidate, rest) = trimmed.split_at(index + 1);
    if candidate[..candidate.len() - 1].chars().all(|c| c.is_ascii_digit()) && rest.starts_with(' ')
    {
        Some(&rest[1..])
    } else {
        None
    }
}

/// Parse + gate the milestone file at `path`. Returns the violations (empty =
/// clean). Parse failures surface as an `Err` so a malformed file can't pass
/// the gate by being unreadable.
pub fn check_path(path: &Path) -> anyhow::Result<Vec<StatusGateViolation>> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", path.display(), e))?;
    let file = StatusFile::parse(&content, path)
        .map_err(|e| anyhow::anyhow!("Failed to parse {}: {}", path.display(), e))?;
    Ok(check_file(&file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn parse(content: &str) -> StatusFile {
        StatusFile::parse(content, &PathBuf::from("test.milestones.org")).unwrap()
    }

    const COMPLETED_BUT_FAILING: &str = r#"#+TITLE: Fixture Milestones

* Document
  :PROPERTIES:
  :next_steps: n/a
  :last_updated: 2026-06-16
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: fixture
  :related_specs: none
  :END:

* Milestones

** M0: Completed but failing
   :PROPERTIES:
   :status: completed
   :depends_on:
   :END:

*** Deliverables
    - [x] thing

*** Verification
    - test_name: test_green
      description: a passing test
      status: passing
    - test_name: test_red
      description: a not-yet-passing test
      status: pending
"#;

    const CLEAN: &str = r#"#+TITLE: Fixture Milestones

* Document
  :PROPERTIES:
  :next_steps: n/a
  :last_updated: 2026-06-16
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: fixture
  :related_specs: none
  :END:

* Milestones

** M0: Completed and consistent
   :PROPERTIES:
   :status: completed
   :depends_on:
   :END:

*** Deliverables
    - [x] thing

*** Verification
    - test_name: test_green
      description: a passing test
      status: passing
    - test_name: test_also_green
      description: a passing test recorded with an annotation
      status: passed 2026-06-16; 1 passed, 0 failed
"#;

    const IN_PROGRESS_WITH_PENDING: &str = r#"#+TITLE: Fixture Milestones

* Document
  :PROPERTIES:
  :next_steps: n/a
  :last_updated: 2026-06-16
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: fixture
  :related_specs: none
  :END:

* Milestones

** M0: In progress, pending tests allowed
   :PROPERTIES:
   :status: in_progress
   :depends_on:
   :END:

*** Deliverables
    - [ ] thing

*** Verification
    - test_name: test_pending
      description: not done yet
      status: pending
"#;

    #[test]
    #[serial_test::parallel(env)]
    fn gate_flags_completed_milestone_with_pending_test() {
        let v = check_file(&parse(COMPLETED_BUT_FAILING));
        assert_eq!(v.len(), 1, "exactly the pending test must be flagged");
        assert_eq!(v[0].test_name, "test_red");
        assert_eq!(v[0].test_status, "pending");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gate_passes_clean_completed_milestone() {
        assert!(
            check_file(&parse(CLEAN)).is_empty(),
            "a completed milestone whose tests are all passing must pass the gate"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gate_ignores_non_completed_milestones() {
        assert!(
            check_file(&parse(IN_PROGRESS_WITH_PENDING)).is_empty(),
            "a non-completed milestone may carry pending/failing tests"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gate_flags_failing_token() {
        let content = COMPLETED_BUT_FAILING.replace("status: pending", "status: failing");
        let v = check_file(&parse(&content));
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].test_status, "failing");
    }
}
