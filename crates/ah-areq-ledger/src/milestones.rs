// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The milestones that plan AREQs (`specs/Manager-Agent.md` `FM-AREQ42`:
//! "a milestone whose `*** Spec Changes` or requirement list cites the id").
//!
//! A milestone is a `** <ID>: <Title>` heading under `* Milestones` (the
//! whole file when it has no such section, as `ah-lib/specs/Milestones-Files.md`
//! § Parsing allows for older files), its `:status:` property, and the AREQ
//! ids cited in its introduction (the text before its first `***` section)
//! and in its `*** Spec Changes` section. Ids cited only in Deliverables or
//! Verification are not counted: those sections mention neighbouring
//! requirements in passing.

use std::collections::BTreeSet;

use crate::card::cited_ids;

/// The `:status:` value of a completed milestone.
pub const COMPLETED_STATUS: &str = "completed";

/// The milestone sections whose citations count as planning an AREQ.
const PLANNING_SECTIONS: &[&str] = &["Spec Changes", "Requirements"];

/// One milestone of a milestones file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Milestone {
    pub id: String,
    pub title: String,
    /// `:status:` as written, `unknown` when absent.
    pub status: String,
    /// The AREQ ids it plans.
    pub cites: BTreeSet<String>,
    /// Its review passed: `:review: passed <date> by <who>`, which
    /// `ah review milestone` writes into its properties (operator,
    /// 2026-11-24; `specs/Manager-Agent.md` `FM-AREQ42`), separately from
    /// `:status: completed`.
    pub review_passed: bool,
    /// The checkboxes of its `*** Deliverables` section that are ticked
    /// (`- [x]`), and all of them (the home tree's progress pies, operator
    /// 2026-11-24: "We can count the deliverables for the circles").
    pub deliverables_done: u32,
    pub deliverables_total: u32,
    /// The ids of the milestones of the same file it depends on: its
    /// `:depends_on:` property (`ah-lib/specs/Milestones-Files.md`), empty when
    /// absent or `none`. Prerequisites in other files are written in
    /// `:external_prereqs:`, which is not read here.
    pub depends_on: Vec<String>,
    /// The executor features its work needs: its `:requires:` property, in the
    /// vocabulary executors advertise (`os.macos`, `gpu.metal`), empty when
    /// absent or `none`.
    pub requires: Vec<String>,
}

/// The first word of a passed review's `:review:` value.
const REVIEW_PASSED: &str = "passed";

impl Milestone {
    pub fn is_completed(&self) -> bool {
        self.status == COMPLETED_STATUS
    }
}

/// A milestones file's document-level facts: what the home tree shows of a
/// campaign (`specs/WebUI-PRD.md` `WHOME-AREQ2`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanDoc {
    /// `#+TITLE:` without a trailing ` Milestones`.
    pub title: String,
    /// The `* Document` `:status:`, when written.
    pub status: Option<String>,
    pub current_milestone: Option<String>,
    /// The `* Document` `:landing_branch:`: the active branch the plan's
    /// work lands on (`specs/Milestones-Files.md` § `* Document`
    /// properties); absent, it lands on its repository's agentic mainline.
    pub landing_branch: Option<String>,
    /// The `* Document` `:manager:` (the campaign manager's alias).
    pub manager: Option<String>,
}

/// Parse the title and the `* Document` properties of a milestones file.
pub fn parse_plan_doc(content: &str) -> PlanDoc {
    let mut doc = PlanDoc::default();
    let mut in_document = false;
    for line in content.lines() {
        if let Some(title) = line.strip_prefix("#+TITLE:") {
            let title = title.trim();
            doc.title = title.strip_suffix(" Milestones").unwrap_or(title).trim().to_string();
            continue;
        }
        if let Some(section) = line.strip_prefix("* ") {
            if in_document {
                break;
            }
            in_document = section.trim() == "Document";
            continue;
        }
        if !in_document {
            continue;
        }
        let Some((name, value)) = line.trim().strip_prefix(':').and_then(|r| r.split_once(':'))
        else {
            continue;
        };
        let value = Some(value.trim().to_string()).filter(|v| !v.is_empty());
        match name {
            "status" => doc.status = value,
            "current_milestone" => doc.current_milestone = value,
            "landing_branch" => doc.landing_branch = value,
            "manager" => doc.manager = value,
            _ => {}
        }
    }
    doc
}

/// Where in a milestone the parser is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Intro,
    Planning,
    Deliverables,
    Other,
}

/// The milestones of a `.milestones.org` file, in file order.
pub fn parse_milestones(content: &str) -> Vec<Milestone> {
    let has_section = content.lines().any(|l| l.trim_end() == "* Milestones");
    let mut in_section = !has_section;
    let mut milestones = Vec::new();
    let mut open: Option<(Milestone, String)> = None;
    let mut part = Part::Other;

    let close = |open: &mut Option<(Milestone, String)>, out: &mut Vec<Milestone>| {
        if let Some((mut milestone, cited)) = open.take() {
            milestone.cites = cited_ids(&cited);
            out.push(milestone);
        }
    };

    for line in content.lines() {
        if let Some(section) = line.strip_prefix("* ") {
            close(&mut open, &mut milestones);
            if has_section {
                in_section = section.trim() == "Milestones";
            }
            continue;
        }
        if let Some(heading) = line.strip_prefix("** ") {
            close(&mut open, &mut milestones);
            if let Some((id, title)) = heading.split_once(':').filter(|_| in_section) {
                let id = id.trim();
                if is_milestone_id(id) {
                    open = Some((
                        Milestone {
                            id: id.to_string(),
                            title: title.trim().to_string(),
                            status: "unknown".to_string(),
                            cites: BTreeSet::new(),
                            review_passed: false,
                            deliverables_done: 0,
                            deliverables_total: 0,
                            depends_on: Vec::new(),
                            requires: Vec::new(),
                        },
                        String::new(),
                    ));
                    part = Part::Intro;
                }
            }
            continue;
        }
        let Some((milestone, cited)) = open.as_mut() else {
            continue;
        };
        if let Some(sub) = line.strip_prefix("*** ") {
            part = if PLANNING_SECTIONS.contains(&sub.trim()) {
                Part::Planning
            } else if sub.trim().eq_ignore_ascii_case("Deliverables") {
                Part::Deliverables
            } else {
                Part::Other
            };
            continue;
        }
        let trimmed = line.trim();
        if part == Part::Deliverables {
            // `- [x]`/`- [X]` is done; `- [ ]` and `- [-]` (in progress) are not.
            if let Some(rest) = trimmed.strip_prefix("- [").or_else(|| trimmed.strip_prefix("+ ["))
            {
                let mark = rest.chars().next();
                if rest.chars().nth(1) == Some(']') {
                    milestone.deliverables_total += 1;
                    if matches!(mark, Some('x' | 'X')) {
                        milestone.deliverables_done += 1;
                    }
                }
            }
            continue;
        }
        if part == Part::Intro {
            if let Some(value) = trimmed.strip_prefix(":depends_on:") {
                milestone.depends_on = property_list(value);
                continue;
            }
            if let Some(value) = trimmed.strip_prefix(":requires:") {
                milestone.requires = property_list(value);
                continue;
            }
        }
        if let Some(status) = trimmed.strip_prefix(":status:") {
            if part == Part::Intro && milestone.status == "unknown" {
                milestone.status = status.trim().to_string();
            }
            continue;
        }
        if let Some(review) = trimmed.strip_prefix(":review:") {
            if part == Part::Intro {
                milestone.review_passed = review.split_whitespace().next() == Some(REVIEW_PASSED);
            }
            continue;
        }
        if matches!(part, Part::Intro | Part::Planning) {
            cited.push_str(line);
            cited.push('\n');
        }
    }
    close(&mut open, &mut milestones);
    milestones
}

/// A list-valued milestone property (`:depends_on:`, `:requires:`), split as
/// `ah-cli`'s milestone parser splits them (`normalized_dependency_list` and
/// `milestone_required_features` in `crates/ah-cli/src/milestone.rs`): on
/// commas and whitespace, each entry's trailing `.` trimmed (a property
/// written as a sentence), and `none` (any case) or an empty value giving no
/// entry.
fn property_list(value: &str) -> Vec<String> {
    value
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(|entry| entry.trim().trim_end_matches('.'))
        .filter(|entry| !entry.is_empty() && !entry.eq_ignore_ascii_case("none"))
        .map(str::to_string)
        .collect()
}

/// A milestone id: a letter, then letters, digits, `.` or `-` (`M3`, `FM15`, `RS2b`, `M4.1`).
fn is_milestone_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = "\
#+TITLE: Plan
* Document
  :PROPERTIES:
  :status: active
  :END:
  Mentions FM-AREQ1 in the document intro.
* Milestones
** FM15: The AREQ Ledger
   :PROPERTIES:
   :status: planned
   :END:

   Ledger of =FM-AREQ39=..=FM-AREQ41=.

*** Spec Changes
    - =specs/CLI/manager.md= (`CLI-AREQ2`)
*** Deliverables
    - [ ] mentions FM-AREQ99 in passing
*** Verification
    - status: pending
** FM16: Done one
   :PROPERTIES:
   :status: completed
   :END:
*** Spec Changes
    - RS-AREQ9
* Appendix
** NOTE: not a milestone FM-AREQ5
";

    #[test]
    fn deliverables_count_ticked_and_all_checkboxes_of_the_section() {
        let plan = "\
* Milestones
** M1: One
   :PROPERTIES:
   :status: active
   :END:
   - [x] not a deliverable (the intro)
*** Deliverables
    - [x] done
    - [X] done too
    - [ ] open
    - [-] in progress
    - plain line, no box
*** Verification
    - [x] not a deliverable either
** M2: Two
*** Deliverables
    - [ ] open
";
        let milestones = parse_milestones(plan);
        assert_eq!(
            (
                milestones[0].deliverables_done,
                milestones[0].deliverables_total
            ),
            (2, 4)
        );
        assert_eq!(
            (
                milestones[1].deliverables_done,
                milestones[1].deliverables_total
            ),
            (0, 1)
        );
        // The fixture above: one open deliverable in FM15, none in FM16.
        let fixture = parse_milestones(PLAN);
        assert_eq!(
            (fixture[0].deliverables_done, fixture[0].deliverables_total),
            (0, 1)
        );
        assert_eq!(fixture[1].deliverables_total, 0);
    }

    #[test]
    fn milestones_cite_from_intro_and_spec_changes_only() {
        let milestones = parse_milestones(PLAN);
        assert_eq!(milestones.len(), 2);
        let fm15 = &milestones[0];
        assert_eq!(fm15.id, "FM15");
        assert_eq!(fm15.title, "The AREQ Ledger");
        assert_eq!(fm15.status, "planned");
        let cites: Vec<_> = fm15.cites.iter().map(String::as_str).collect();
        assert_eq!(
            cites,
            vec!["CLI-AREQ2", "FM-AREQ39", "FM-AREQ40", "FM-AREQ41"]
        );
        assert!(milestones[1].is_completed());
        assert_eq!(milestones[1].cites.len(), 1);
    }

    #[test]
    fn a_passed_review_in_the_milestone_properties_is_read() {
        let plan = "* Milestones\n** M1: A\n   :PROPERTIES:\n   :status: completed\n   :review: passed 2026-11-24 by zahary\n   :END:\n** M2: B\n   :PROPERTIES:\n   :status: completed\n   :review: changes-requested 2026-11-24 by zahary\n   :END:\n** M3: C\n   :PROPERTIES:\n   :status: completed\n   :END:\n*** Verification\n    :review: passed 2026-11-24 by someone\n";
        let milestones = parse_milestones(plan);
        let passed: Vec<bool> = milestones.iter().map(|m| m.review_passed).collect();
        assert_eq!(passed, vec![true, false, false]);
    }

    #[test]
    fn verification_status_lines_do_not_override_the_milestone_status() {
        let milestones = parse_milestones(PLAN);
        assert_eq!(milestones[0].status, "planned");
    }

    #[test]
    fn plan_documents_give_title_status_current_landing_branch_and_manager() {
        let doc = parse_plan_doc(
            "#+TITLE: Fleet Manager Milestones\n* Document\n  :PROPERTIES:\n  :current_milestone: FM1\n  :landing_branch: manager-ux\n  :manager: @fm-mgr\n  :END:\n* Milestones\n** M1: x\n   :status: completed\n",
        );
        assert_eq!(doc.title, "Fleet Manager");
        assert_eq!(doc.status, None);
        assert_eq!(doc.current_milestone.as_deref(), Some("FM1"));
        assert_eq!(doc.landing_branch.as_deref(), Some("manager-ux"));
        assert_eq!(doc.manager.as_deref(), Some("@fm-mgr"));
    }

    /// `:depends_on:` and `:requires:` split as `ah-cli`'s milestone parser
    /// splits them (`normalized_dependency_list`,
    /// `milestone_required_features`): commas or whitespace, a trailing `.`
    /// trimmed, `none` or empty giving no entry.
    #[test]
    fn depends_on_and_requires_are_split_on_commas_and_whitespace() {
        let plan = "\
* Milestones
** M1: First
   :PROPERTIES:
   :status: completed
   :depends_on: none
   :END:
** M2: Second
   :PROPERTIES:
   :status: planned
   :depends_on: M1, M1.5 FM-2.
   :requires: os.macos,gpu.metal
   :external_prereqs: other.milestones.org:M9
   :END:
** M3: Third
   :PROPERTIES:
   :status: planned
   :depends_on: None.
   :requires:
   :END:
*** Verification
    :depends_on: M99
** M4: Fourth
   :PROPERTIES:
   :status: planned
   :END:
";
        let milestones = parse_milestones(plan);
        let lists: Vec<(Vec<&str>, Vec<&str>)> = milestones
            .iter()
            .map(|m| {
                (
                    m.depends_on.iter().map(String::as_str).collect(),
                    m.requires.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            lists,
            vec![
                (vec![], vec![]),
                (vec!["M1", "M1.5", "FM-2"], vec!["os.macos", "gpu.metal"]),
                // A `:depends_on:` outside the properties is not the milestone's.
                (vec![], vec![]),
                (vec![], vec![]),
            ]
        );
    }

    /// The lists are read only from the milestone's own properties: neither an
    /// `:external_prereqs:` value nor a cross-file reference enters them.
    #[test]
    fn external_prereqs_are_not_dependencies() {
        let milestones = parse_milestones(
            "** M1: A\n   :PROPERTIES:\n   :status: planned\n   \
             :external_prereqs: x.milestones.org:M2\n   :END:\n",
        );
        assert!(milestones[0].depends_on.is_empty());
        assert!(milestones[0].requires.is_empty());
    }

    #[test]
    fn a_file_without_a_milestones_section_is_scanned_whole() {
        let milestones = parse_milestones("** M1: One\n   :status: in_progress\n   X-AREQ1\n");
        assert_eq!(milestones.len(), 1);
        assert_eq!(milestones[0].status, "in_progress");
        assert!(milestones[0].cites.contains("X-AREQ1"));
    }
}
