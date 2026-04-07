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
//! - `** M0: Title` → milestone heading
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

    for line in content.lines() {
        let trimmed = line.trim();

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

        // Milestone heading: `** M0: Title` or `** M0: Title`
        if let Some((id, ms_title)) = parse_milestone_heading(trimmed) {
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
                    match status_val {
                        "passing" => ms.verif_passing += 1,
                        "failing" => ms.verif_failing += 1,
                        "pending" => ms.verif_pending += 1,
                        _ => {}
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
fn parse_milestone_heading(line: &str) -> Option<(String, String)> {
    // Must start with exactly `** ` (2-star Org heading)
    let rest = line.strip_prefix("** ")?;
    let rest = rest.trim();

    // Look for `M<digits>:` pattern
    if !rest.starts_with('M') {
        return None;
    }

    let colon_pos = rest.find(':')?;
    let id = &rest[..colon_pos];

    // Verify the part after 'M' is digits
    if !id[1..].chars().all(|c| c.is_ascii_digit()) {
        return None;
    }

    let title = rest[colon_pos + 1..].trim().to_string();
    Some((id.to_string(), title))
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

    #[test]
    fn test_empty_file() {
        let result = parse_milestone_file("empty.milestones.org", "");
        assert_eq!(result.milestones.len(), 0);
        assert_eq!(result.summary.total_milestones, 0);
        assert_eq!(result.summary.progress_percent, 0);
    }

    #[test]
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
    }
}
