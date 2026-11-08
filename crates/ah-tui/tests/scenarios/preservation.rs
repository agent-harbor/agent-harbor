// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Information-preservation checklists for paired native/activity captures.
//!
//! AFID-AREQ5 ([`specs/Activity-View-Fidelity.md`]): a golden test for an
//! activity view must assert facts derived from the native screen, not just
//! "matches the last accepted output". A checklist is a YAML file naming those
//! facts. For each item the harness checks, in this order:
//!
//! 1. `native` (a regex) really occurs on the native screen. This keeps a
//!    checklist honest: a stale or misspelled item fails instead of vacuously
//!    passing, and it proves the fact existed at that moment.
//! 2. `activity` (a regex) occurs in the activity render, and `activity_absent`
//!    (optional regex) does not.
//!
//! An item may carry `known_gap: "<milestone>"`. That records a defect the
//! activity view has today (milestone `AF-M*` in
//! `milestones/Activity-View-Fidelity.milestones.org` will fix it). The item is
//! then expected to FAIL; the test fails if it unexpectedly passes, so the
//! marker has to be deleted in the same change that fixes the view. Known gaps
//! are logged by the checklist tests (`tracing`) and are visible in the YAML.
//!
//! Regexes run with `(?s)` off against the framed ASCII renders; use `[\s\S]`
//! to span lines.

use crate::scenario_runner::DualSnapshot;
use regex::Regex;
use serde::Deserialize;
use std::path::Path;

/// One fact the native screen shows and the activity view must carry.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChecklistItem {
    /// Stable id, `<state>.<fact>` (see the Native States table in the spec).
    pub id: String,
    /// Regex that must match the native screen at this moment.
    pub native: String,
    /// Regex that must match the activity render.
    pub activity: String,
    /// Regex that must NOT match the activity render (misattribution checks).
    #[serde(default)]
    pub activity_absent: Option<String>,
    /// Milestone that will fix this item; the item is expected to fail until then.
    #[serde(default)]
    pub known_gap: Option<String>,
}

/// A checklist for one moment of one recording.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checklist {
    /// Native state (`tool_call`, `header`, ...), informational.
    pub state: String,
    /// Free-text name of the moment.
    pub moment: String,
    pub items: Vec<ChecklistItem>,
}

/// Verdict for one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Native fact found, activity carries it.
    Preserved,
    /// The activity view lost it, and the item declares that as a known gap.
    KnownGap(String),
    /// The activity view lost it and nothing declares that.
    Lost,
    /// The item is marked as a known gap but now passes: delete the marker.
    FixedButStillMarked(String),
    /// The native pattern is not on the native screen: the checklist is wrong.
    StaleNative,
    /// `activity_absent` matched: the activity view shows something it must not.
    Misattributed,
}

impl Verdict {
    /// Whether this verdict makes the checklist test fail.
    pub fn is_failure(&self) -> bool {
        !matches!(self, Verdict::Preserved | Verdict::KnownGap(_))
    }
}

/// Result of evaluating a checklist at one moment.
#[derive(Debug)]
pub struct Report {
    pub rows: Vec<(String, Verdict)>,
}

impl Report {
    pub fn failures(&self) -> Vec<&(String, Verdict)> {
        self.rows.iter().filter(|(_, v)| v.is_failure()).collect()
    }

    /// Human-readable summary, one line per item.
    pub fn render(&self) -> String {
        self.rows.iter().map(|(id, v)| format!("  {id}: {v:?}\n")).collect()
    }
}

/// Loads a checklist file, panicking with the path on any error (test helper).
pub fn load(path: &Path) -> Checklist {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read checklist {}: {e}", path.display()));
    serde_yaml::from_str(&text)
        .unwrap_or_else(|e| panic!("parse checklist {}: {e}", path.display()))
}

fn re(item: &str, what: &str, pattern: &str) -> Regex {
    Regex::new(pattern)
        .unwrap_or_else(|e| panic!("checklist item {item}: bad {what} regex {pattern:?}: {e}"))
}

/// Evaluates every item of `checklist` against `snap`.
pub fn evaluate(checklist: &Checklist, snap: &DualSnapshot) -> Report {
    let rows = checklist
        .items
        .iter()
        .map(|item| {
            let verdict = if !re(&item.id, "native", &item.native).is_match(&snap.native) {
                Verdict::StaleNative
            } else {
                let has = re(&item.id, "activity", &item.activity).is_match(&snap.activity);
                let forbidden = item
                    .activity_absent
                    .as_deref()
                    .is_some_and(|p| re(&item.id, "activity_absent", p).is_match(&snap.activity));
                match (&item.known_gap, has && !forbidden, forbidden) {
                    (None, true, _) => Verdict::Preserved,
                    (None, false, true) => Verdict::Misattributed,
                    (None, false, false) => Verdict::Lost,
                    (Some(m), true, _) => Verdict::FixedButStillMarked(m.clone()),
                    (Some(m), false, _) => Verdict::KnownGap(m.clone()),
                }
            };
            (item.id.clone(), verdict)
        })
        .collect();
    Report { rows }
}

/// Panics, with the full table and both screens, unless every item is
/// `Preserved` or an acknowledged `KnownGap`.
pub fn assert_preserved(ctx: &str, checklist: &Checklist, snap: &DualSnapshot) {
    let report = evaluate(checklist, snap);
    if !report.failures().is_empty() {
        panic!(
            "{ctx}: activity view fails its preservation checklist ({} / {})\n{}\n--- native\n{}\n--- activity\n{}",
            checklist.state,
            checklist.moment,
            report.render(),
            snap.native,
            snap.activity
        );
    }
}

#[cfg(test)]
mod self_tests {
    use super::*;

    fn snap(native: &str, activity: &str) -> DualSnapshot {
        DualSnapshot {
            native: native.into(),
            activity: activity.into(),
        }
    }

    fn one(item: ChecklistItem) -> Checklist {
        Checklist {
            state: "t".into(),
            moment: "m".into(),
            items: vec![item],
        }
    }

    fn item(native: &str, activity: &str) -> ChecklistItem {
        ChecklistItem {
            id: "t.fact".into(),
            native: native.into(),
            activity: activity.into(),
            activity_absent: None,
            known_gap: None,
        }
    }

    /// AF-M1 harness self-test: dropping a fact from the activity render fails.
    #[test]
    fn checklist_rejects_dropped_item() {
        let c = one(item("Opus 4", "Opus 4"));
        let ok = evaluate(&c, &snap("Opus 4.8 header", "Opus 4.8 header"));
        assert_eq!(ok.rows[0].1, Verdict::Preserved);
        let dropped = evaluate(&c, &snap("Opus 4.8 header", "no header here"));
        assert_eq!(dropped.rows[0].1, Verdict::Lost);
        assert!(dropped.rows[0].1.is_failure());
    }

    /// AF-M1 harness self-test: a pattern absent from the native screen fails.
    #[test]
    fn checklist_rejects_stale_native_pattern() {
        let c = one(item("Opus 9", "anything"));
        let r = evaluate(&c, &snap("Opus 4.8", "anything"));
        assert_eq!(r.rows[0].1, Verdict::StaleNative);
        assert!(r.rows[0].1.is_failure());
    }

    #[test]
    fn known_gap_is_expected_to_fail_and_unmarked_when_fixed() {
        let mut i = item("Bash", "Bash");
        i.known_gap = Some("AF-M5".into());
        let c = one(i);
        let gap = evaluate(&c, &snap("Bash", "nothing"));
        assert_eq!(gap.rows[0].1, Verdict::KnownGap("AF-M5".into()));
        assert!(!gap.rows[0].1.is_failure());
        let fixed = evaluate(&c, &snap("Bash", "Bash"));
        assert_eq!(
            fixed.rows[0].1,
            Verdict::FixedButStillMarked("AF-M5".into())
        );
        assert!(
            fixed.rows[0].1.is_failure(),
            "a fixed gap must lose its marker"
        );
    }

    #[test]
    fn activity_absent_catches_misattribution() {
        let mut i = item("I executed", "I executed");
        i.activity_absent = Some("THOUGHT[\\s\\S]*I executed".into());
        let c = one(i);
        let r = evaluate(&c, &snap("I executed", "THOUGHT\n I executed"));
        assert_eq!(r.rows[0].1, Verdict::Misattributed);
    }

    #[test]
    fn checklist_yaml_rejects_unknown_fields() {
        let bad =
            "state: s\nmoment: m\nitems:\n  - id: a\n    native: x\n    activity: y\n    typo: 1\n";
        assert!(serde_yaml::from_str::<Checklist>(bad).is_err());
    }
}
