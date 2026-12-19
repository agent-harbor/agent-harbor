// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lightweight parser for `.milestones.org` files.
//!
//! Extracts the structured data the WebUI needs for progress bars and milestone
//! detail views.  This is intentionally NOT a full Org-mode parser — it handles
//! only the subset of syntax used by milestone files:
//!
//! - `#+TITLE:` → document title
//! - `:current_milestone:` → current milestone ID
//! - `:status:` → document / milestone status
//! - `:last_updated:` → date
//! - `** M0: Title` (any milestone ID, under `* Milestones`) → milestone heading
//! - `:executive_summary:` → the document summary ([`plan_facts`])
//! - `- [x]` / `- [ ]` → deliverable checkboxes
//! - `status: passing|failing|pending` → verification counts

use ah_rest_api_contract::{
    DeliverableCounts, MilestoneFileProgress, MilestoneProgress, MilestoneProgressSummary,
    VerificationCounts,
};

/// Parse the contents of a `.milestones.org` file into structured progress data.
///
/// `path` is the relative path used in the response (e.g., `"Feature.milestones.org"`).
pub fn parse_milestone_file(path: &str, content: &str) -> MilestoneFileProgress {
    let mut title = String::new();
    let mut current_milestone: Option<String> = None;
    let mut doc_status = String::from("unknown");
    let mut last_updated: Option<String> = None;
    let mut milestones: Vec<MilestoneProgress> = Vec::new();

    // State machine: track which section we're in.
    let mut current_ms: Option<MilestoneBuilder> = None;
    let mut in_verification_section = false;
    let mut in_deliverables_section = false;
    // `ah-lib/specs/Milestones-Files.md` § "Parsing": an inline plan's
    // milestones are the `** <ID>: <Title>` headings directly under
    // `* Milestones`, never `**` headings of explanatory sections. A file
    // without that section (older fixtures) keeps the whole-file scan.
    let has_milestones_section = content.lines().any(|line| line.trim_end() == "* Milestones");
    let mut in_milestones_section = !has_milestones_section;

    for line in content.lines() {
        let trimmed = line.trim();

        // A top-level heading opens a section and closes any milestone.
        if let Some(section) = line.strip_prefix("* ") {
            if has_milestones_section {
                in_milestones_section = section.trim() == "Milestones";
            }
            if let Some(builder) = current_ms.take() {
                milestones.push(builder.build());
            }
            in_verification_section = false;
            in_deliverables_section = false;
            continue;
        }

        // #+TITLE: ...
        if let Some(rest) = trimmed.strip_prefix("#+TITLE:") {
            title = rest.trim().to_string();
            continue;
        }

        // Document-level properties (inside `* Document` heading)
        if let Some(val) = extract_property(trimmed, "current_milestone") {
            current_milestone = Some(val.to_string());
            continue;
        }
        if let Some(val) = extract_property(trimmed, "last_updated") {
            last_updated = Some(val.to_string());
            continue;
        }

        // Milestone heading: `** M0: Title`, `** EP17: Title`, `** IP-M1: Title`
        if let Some((id, ms_title)) =
            parse_milestone_heading(trimmed).filter(|_| in_milestones_section)
        {
            // Push any in-progress milestone
            if let Some(builder) = current_ms.take() {
                milestones.push(builder.build());
            }
            current_ms = Some(MilestoneBuilder {
                id,
                title: ms_title,
                status: "planned".to_string(),
                deliverables_done: 0,
                deliverables_total: 0,
                verif_passing: 0,
                verif_failing: 0,
                verif_pending: 0,
            });
            in_verification_section = false;
            in_deliverables_section = false;
            continue;
        }

        // Within a milestone, detect sub-sections
        if trimmed.starts_with("***") {
            let heading = trimmed.trim_start_matches('*').trim();
            in_deliverables_section = heading.eq_ignore_ascii_case("Deliverables");
            in_verification_section = heading.eq_ignore_ascii_case("Verification");
            continue;
        }

        // Milestone-level :status: property
        if let Some(val) = extract_property(trimmed, "status") {
            if let Some(ref mut ms) = current_ms {
                ms.status = val.to_string();
            } else {
                // Document-level status
                doc_status = val.to_string();
            }
            continue;
        }

        // Deliverable checkboxes: `- [x]` or `- [X]` or `- [ ]`
        if in_deliverables_section {
            if let Some(ref mut ms) = current_ms {
                if is_checked_checkbox(trimmed) {
                    ms.deliverables_done += 1;
                    ms.deliverables_total += 1;
                } else if is_unchecked_checkbox(trimmed) {
                    ms.deliverables_total += 1;
                }
            }
        }

        // Verification status lines: `status: passing` etc.
        if in_verification_section {
            if let Some(ref mut ms) = current_ms {
                if let Some(status_val) = extract_yaml_value(trimmed, "status") {
                    match verification_outcome(status_val) {
                        Some(VerificationOutcome::Passing) => ms.verif_passing += 1,
                        Some(VerificationOutcome::Failing) => ms.verif_failing += 1,
                        Some(VerificationOutcome::Pending) => ms.verif_pending += 1,
                        None => {}
                    }
                }
            }
        }
    }

    // Push the final milestone
    if let Some(builder) = current_ms.take() {
        milestones.push(builder.build());
    }

    // Compute summary
    let total_milestones = milestones.len();
    let completed_milestones = milestones.iter().filter(|m| m.status == "completed").count();
    let progress_percent = if total_milestones > 0 {
        ((completed_milestones as f64 / total_milestones as f64) * 100.0).round() as u8
    } else {
        0
    };
    let current_milestone_title = current_milestone
        .as_ref()
        .and_then(|cm| milestones.iter().find(|m| m.id == *cm).map(|m| m.title.clone()));

    MilestoneFileProgress {
        path: path.to_string(),
        title,
        current_milestone,
        status: doc_status,
        last_updated,
        milestones,
        summary: MilestoneProgressSummary {
            total_milestones,
            completed_milestones,
            progress_percent,
            current_milestone_title,
        },
    }
}

// =============================================================================
// Internal helpers
// =============================================================================

struct MilestoneBuilder {
    id: String,
    title: String,
    status: String,
    deliverables_done: usize,
    deliverables_total: usize,
    verif_passing: usize,
    verif_failing: usize,
    verif_pending: usize,
}

impl MilestoneBuilder {
    fn build(self) -> MilestoneProgress {
        MilestoneProgress {
            id: self.id,
            title: self.title,
            status: self.status,
            deliverables: DeliverableCounts {
                done: self.deliverables_done,
                total: self.deliverables_total,
            },
            verifications: VerificationCounts {
                passing: self.verif_passing,
                failing: self.verif_failing,
                pending: self.verif_pending,
            },
        }
    }
}

/// What a Verification entry's `status:` says of its test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerificationOutcome {
    Passing,
    Failing,
    Pending,
}

/// The leading verb of a Verification `status:`, with what follows it (a
/// date, a host, a commit, "N passed, M failed" counts) and a trailing `,`,
/// `;` or `:` dropped.
pub fn verification_status_token(raw: &str) -> &str {
    raw.split_whitespace().next().unwrap_or("").trim_end_matches([',', ';', ':'])
}

/// How a Verification `status:` counts, by its leading token
/// ([`verification_status_token`]): `passing`, `passed` and the aliases
/// `completed` and `done` are passing; `failing` and `failed` are failing;
/// `pending` is pending; anything else counts in none of them
/// (`ah-lib/specs/Milestones-Files.md`). The one rule a served plan's counts
/// and the CLI's milestone status gate share
/// (`ah_cli::lint::status_gate::verification_is_passing`), so the two never
/// differ.
pub fn verification_outcome(raw: &str) -> Option<VerificationOutcome> {
    match verification_status_token(raw) {
        "passing" | "passed" | "completed" | "done" => Some(VerificationOutcome::Passing),
        "failing" | "failed" => Some(VerificationOutcome::Failing),
        "pending" => Some(VerificationOutcome::Pending),
        _ => None,
    }
}

/// Extract a value from an Org property line like `:key: value`.
fn extract_property<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let pattern = format!(":{}:", key);
    if let Some(rest) = line.strip_prefix(&pattern) {
        let val = rest.trim();
        if !val.is_empty() {
            return Some(val);
        }
    }
    None
}

/// Extract a YAML-style value from a line like `status: passing`.
fn extract_yaml_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let pattern = format!("{}:", key);
    // Handle lines like "      status: passing" with leading whitespace and
    // optional list marker "- status: ..."
    let stripped = line.trim().trim_start_matches("- ");
    if let Some(rest) = stripped.strip_prefix(&pattern) {
        let val = rest.trim();
        if !val.is_empty() {
            return Some(val);
        }
    }
    None
}

/// Parse a milestone heading like `** M0: Greeting Module`.
///
/// Returns `(id, title)` e.g. `("M0", "Greeting Module")`.
///
/// A milestone ID (`ah-lib/specs/Milestones-Files.md` § "Milestone ID
/// Format") is zero or more uppercase prefixes ending in `-` (`IP-`, `CXP-EVM-`,
/// `M-S0L-`), then either one or more uppercase letters, an optional `.`,
/// digits and an optional letter suffix (`M0`, `M0b`, `F.13`, `EP17`, `WA2b`,
/// `M17B`, `IP-M1`), or, after at least one prefix, digits and an optional
/// letter suffix (`DEL-9`, `CXP-EVM-6`, `YH-3a`). Prose headings such as
/// `** Notes: …` or `** Step 1: …` are not IDs.
fn parse_milestone_heading(line: &str) -> Option<(String, String)> {
    // Must start with exactly `** ` (2-star Org heading)
    let rest = line.strip_prefix("** ")?;
    let rest = rest.trim();

    let colon_pos = rest.find(':')?;
    let id = &rest[..colon_pos];
    if !is_milestone_id(id) {
        return None;
    }

    let title = rest[colon_pos + 1..].trim().to_string();
    Some((id.to_string(), title))
}

fn is_milestone_id(id: &str) -> bool {
    // `-` cannot occur in the core, so every `-`-separated segment but the
    // last is a prefix: an uppercase letter, then uppercase letters and digits.
    let mut segments = id.split('-');
    let core = segments.next_back().unwrap_or_default();
    let mut prefixes = 0usize;
    for prefix in segments {
        let mut bytes = prefix.bytes();
        if !(bytes.next().is_some_and(|b| b.is_ascii_uppercase())
            && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
        {
            return false;
        }
        prefixes += 1;
    }
    let letters = core.chars().take_while(|c| c.is_ascii_uppercase()).count();
    let rest = if letters > 0 {
        core[letters..].strip_prefix('.').unwrap_or(&core[letters..])
    } else if prefixes > 0 {
        // A numeric core (`DEL-9`) is valid only after a prefix.
        core
    } else {
        return false;
    };
    let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    digits > 0 && rest[digits..].chars().all(|c| c.is_ascii_alphabetic())
}

/// The facts of one revision of a milestone file that the workspace feed's
/// plan class compares between a commit and its parent
/// (`specs/Coordinator-Agent.md` § "What it is fed": milestone status
/// transitions and `:executive_summary:` changes).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanFacts {
    /// The document's `:executive_summary:`, when it has one.
    pub executive_summary: Option<String>,
    /// Each milestone's `:status:`, by milestone ID, in document order.
    pub statuses: Vec<(String, String)>,
}

/// Extract the [`PlanFacts`] of a milestone file's content.
///
/// The executive summary is a `* Document` property, so only the property
/// lines before the first milestone section count; the statuses come from
/// [`parse_milestone_file`].
pub fn plan_facts(content: &str) -> PlanFacts {
    let mut executive_summary = None;
    for line in content.lines() {
        if line.trim_end() == "* Milestones" {
            break;
        }
        if let Some(value) = extract_property(line.trim(), "executive_summary") {
            executive_summary = Some(value.to_string());
            break;
        }
    }
    let statuses = parse_milestone_file("", content)
        .milestones
        .into_iter()
        .map(|milestone| (milestone.id, milestone.status))
        .collect();
    PlanFacts {
        executive_summary,
        statuses,
    }
}

fn is_checked_checkbox(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("- [x]") || trimmed.starts_with("- [X]")
}

fn is_unchecked_checkbox(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("- [ ]")
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_fixture_milestone_file() {
        let content = include_str!(
            "../../../tests/unified-e2e/fixtures/seeded-workspace/Feature.milestones.org"
        );
        let result = parse_milestone_file("Feature.milestones.org", content);

        assert_eq!(result.title, "Greeting and Farewell Feature Milestones");
        assert_eq!(result.current_milestone.as_deref(), Some("M0"));
        assert_eq!(result.status, "active");
        assert_eq!(result.last_updated.as_deref(), Some("2026-04-07"));

        // Two milestones: M0 and M1
        assert_eq!(result.milestones.len(), 2);

        let m0 = &result.milestones[0];
        assert_eq!(m0.id, "M0");
        assert_eq!(m0.title, "Greeting Module");
        assert_eq!(m0.status, "planned");
        assert_eq!(m0.deliverables.done, 0);
        assert_eq!(m0.deliverables.total, 3);
        assert_eq!(m0.verifications.pending, 1);
        assert_eq!(m0.verifications.passing, 0);

        let m1 = &result.milestones[1];
        assert_eq!(m1.id, "M1");
        assert_eq!(m1.title, "Farewell Module");
        assert_eq!(m1.status, "planned");
        assert_eq!(m1.deliverables.done, 0);
        assert_eq!(m1.deliverables.total, 3);
        assert_eq!(m1.verifications.pending, 1);

        // Summary
        assert_eq!(result.summary.total_milestones, 2);
        assert_eq!(result.summary.completed_milestones, 0);
        assert_eq!(result.summary.progress_percent, 0);
        assert_eq!(
            result.summary.current_milestone_title.as_deref(),
            Some("Greeting Module")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_completed_and_planned_milestones() {
        let content = r#"#+TITLE: Test Milestones

* Document
  :PROPERTIES:
  :current_milestone: M1
  :status: active
  :last_updated: 2026-04-07
  :END:

* Milestones

** M0: Foundation
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] Create project structure
    - [x] Add CI config
    - [X] Write initial tests

*** Verification
    - test_name: test_ci_passes
      status: passing

** M1: Core Features
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [x] Implement feature A
    - [ ] Implement feature B
    - [ ] Write integration tests

*** Verification
    - test_name: test_feature_a
      status: passing
    - test_name: test_feature_b
      status: pending

** M2: Polish
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Add documentation
    - [ ] Performance tuning

*** Verification
    - test_name: test_perf
      status: pending
"#;
        let result = parse_milestone_file("Test.milestones.org", content);

        assert_eq!(result.title, "Test Milestones");
        assert_eq!(result.current_milestone.as_deref(), Some("M1"));
        assert_eq!(result.milestones.len(), 3);

        // M0: completed, all done
        let m0 = &result.milestones[0];
        assert_eq!(m0.id, "M0");
        assert_eq!(m0.status, "completed");
        assert_eq!(m0.deliverables.done, 3);
        assert_eq!(m0.deliverables.total, 3);
        assert_eq!(m0.verifications.passing, 1);
        assert_eq!(m0.verifications.failing, 0);
        assert_eq!(m0.verifications.pending, 0);

        // M1: planned, partially done
        let m1 = &result.milestones[1];
        assert_eq!(m1.id, "M1");
        assert_eq!(m1.status, "planned");
        assert_eq!(m1.deliverables.done, 1);
        assert_eq!(m1.deliverables.total, 3);
        assert_eq!(m1.verifications.passing, 1);
        assert_eq!(m1.verifications.pending, 1);

        // M2: planned, nothing done
        let m2 = &result.milestones[2];
        assert_eq!(m2.id, "M2");
        assert_eq!(m2.deliverables.done, 0);
        assert_eq!(m2.deliverables.total, 2);

        // Summary
        assert_eq!(result.summary.total_milestones, 3);
        assert_eq!(result.summary.completed_milestones, 1);
        assert_eq!(result.summary.progress_percent, 33);
        assert_eq!(
            result.summary.current_milestone_title.as_deref(),
            Some("Core Features")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_deliverable_counting() {
        let content = r#"#+TITLE: Counting Test

* Document
  :PROPERTIES:
  :status: active
  :END:

* Milestones

** M0: First
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [x] Done item 1
    - [X] Done item 2
    - [ ] Pending item 1
    - [ ] Pending item 2
    - [ ] Pending item 3
"#;
        let result = parse_milestone_file("test.milestones.org", content);

        assert_eq!(result.milestones.len(), 1);
        let m0 = &result.milestones[0];
        assert_eq!(m0.deliverables.done, 2);
        assert_eq!(m0.deliverables.total, 5);
    }

    /// Issue `issues/2026-11-28-the-servers-plan-parser-drops-annotated-verification-statuses-so-served-plans-undercount-passing-tests.org`:
    /// a Verification entry's status counts by its leading token, as the
    /// CLI's milestone status gate reads it, so an annotation (a date, a
    /// host, a commit, counts) and the aliases `passed`, `completed`,
    /// `done` and `failed` count. Control: an unknown verb counts in none of
    /// the three, and a plain `pending` still counts as pending.
    ///
    /// @tag ah-rest-server milestones
    /// @spec ah-lib/specs/Milestones-Files.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_annotated_and_aliased_verification_statuses_count() {
        let content = r#"#+TITLE: Status Test

* Milestones

** M0: Annotated
   :PROPERTIES:
   :status: active
   :END:

*** Verification
    - test: a
      status: passing 2026-11-28 (high-mem-server, targeted nextest)
    - test: b
      status: passing 2026-11-04 at 9b81d02
    - test: c
      status: passed
    - test: d
      status: completed
    - test: e
      status: done, 3 passed
    - test: f
      status: failing 2026-11-28 (1 failed)
    - test: g
      status: failed
    - test: h
      status: pending
    - test: i
      status: pending until FES-M3
    - test: j
      status: unknown-verb
"#;
        let result = parse_milestone_file("test.milestones.org", content);
        let counts = &result.milestones[0].verifications;
        assert_eq!(
            (counts.passing, counts.failing, counts.pending),
            (5, 2, 2),
            "passing, failing, pending"
        );
        for (raw, expected) in [
            ("passing 2026-11-28 (x)", Some(VerificationOutcome::Passing)),
            ("done, 3 passed", Some(VerificationOutcome::Passing)),
            ("failed;", Some(VerificationOutcome::Failing)),
            ("pending", Some(VerificationOutcome::Pending)),
            ("delivered", None),
            ("", None),
        ] {
            assert_eq!(verification_outcome(raw), expected, "{raw:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_empty_file() {
        let result = parse_milestone_file("empty.milestones.org", "");
        assert_eq!(result.milestones.len(), 0);
        assert_eq!(result.summary.total_milestones, 0);
        assert_eq!(result.summary.progress_percent, 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_milestone_heading() {
        assert_eq!(
            parse_milestone_heading("** M0: Setup"),
            Some(("M0".to_string(), "Setup".to_string()))
        );
        assert_eq!(
            parse_milestone_heading("** M12: Long Name With Spaces"),
            Some(("M12".to_string(), "Long Name With Spaces".to_string()))
        );
        // Not a milestone heading
        assert_eq!(parse_milestone_heading("** Introduction"), None);
        assert_eq!(parse_milestone_heading("*** M0: Sub-heading"), None);
        assert_eq!(parse_milestone_heading("* M0: Top level"), None);
        // Campaign and namespaced IDs (Milestones-Files.md).
        for id in [
            "EP17",
            "WA2b",
            "IP-M1",
            "M17B",
            "F.13",
            "M0b",
            "DEL-9",
            "CXP-EVM-6",
            "YH-3a",
            "M-S0L-12",
            "P0-M1",
        ] {
            assert_eq!(
                parse_milestone_heading(&format!("** {id}: Title")),
                Some((id.to_string(), "Title".to_string()))
            );
        }
        // Prose headings with a colon are not milestones.
        assert_eq!(parse_milestone_heading("** Notes: on scope"), None);
        assert_eq!(parse_milestone_heading("** Step 1: first"), None);
        // A bare number, a dangling prefix and a word suffix are not IDs.
        for id in [
            "9",
            "DEL-",
            "-9",
            "DEL-.9",
            "M4-perf",
            "CS-Complete",
            "Del-9",
        ] {
            assert_eq!(
                parse_milestone_heading(&format!("** {id}: Title")),
                None,
                "{id}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn milestones_are_read_only_from_the_milestones_section() {
        let content = "* Document\n  :PROPERTIES:\n  :status: active\n  :END:\n\
                       * Introduction\n** M9: An example in prose\n   :status: completed\n\
                       * Milestones\n** EP1: First\n   :PROPERTIES:\n   :status: planned\n   :END:\n\
                       ** EP2: Second\n   :PROPERTIES:\n   :status: completed\n   :END:\n\
                       * References\n** R1: Not a milestone\n   :status: planned\n";
        let parsed = parse_milestone_file("p.org", content);
        let ids: Vec<_> =
            parsed.milestones.iter().map(|m| (m.id.as_str(), m.status.as_str())).collect();
        assert_eq!(ids, vec![("EP1", "planned"), ("EP2", "completed")]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn plan_facts_reads_the_document_summary_and_each_status() {
        let content = "* Document\n  :PROPERTIES:\n  :executive_summary: Half done.\n  :END:\n\
                       * Milestones\n** EP1: First\n   :PROPERTIES:\n   :status: completed\n   :END:\n\
                       ** EP2: Second\n   :PROPERTIES:\n   :status: planned\n   \
                       :executive_summary: not the document's\n   :END:\n";
        let facts = plan_facts(content);
        assert_eq!(facts.executive_summary.as_deref(), Some("Half done."));
        assert_eq!(
            facts.statuses,
            vec![
                ("EP1".to_string(), "completed".to_string()),
                ("EP2".to_string(), "planned".to_string())
            ]
        );
        assert_eq!(plan_facts("").executive_summary, None);
    }
}
