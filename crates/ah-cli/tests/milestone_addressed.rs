// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deliverable rows addressed without being implemented
//! (`ah-lib/specs/Milestones-Files.md` § "Deliverable Rows" and § "Closing a
//! Milestone"), through the real compiled `ah`: `ah lint`, `ah milestone
//! check|complete|list|status`, the real file loader, Org parser, shipped
//! schema and surgical writer, on real files in a temporary repository. One
//! test per row of the amendment's checker-behaviour table.
//!
//! No mocks. Gate 2's own refusal of a malformed `addressed:` line is
//! reachable only when gate 1 (`ah lint`) does not refuse it first; the
//! `refused_by_both_gates` cases reach it the way a deployment can, by
//! pointing the real ah-lib base (`AH_LIB_DIR`) at a copy of the shipped
//! library whose schema lacks the `deliverables.addressed` rule, as an old or
//! customised packaged ah-lib would. Each test owns a unique log of every
//! command and its complete output; a failure names that log and its size.

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A valid plan: completed M1 with an implemented row and a decided
/// `not-applicable` row; in-progress M2 with a ticked parent whose children
/// are one implemented row and one `finding`.
const PLAN: &str = "#+TITLE: Addressed Rows Milestones

* Document
  :PROPERTIES:
  :next_steps: Close M2
  :last_updated: 2026-11-18
  :current_milestone: M2
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Exercise deliverable rows addressed without being implemented
  :related_specs: ah-lib/specs/Milestones-Files.md
  :END:

* Milestones

** M1: Closed with a decided row
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] Implemented row
    - [x] If no key is provided, close the milestone as skipped.
      addressed: not-applicable (decided 2026-11-18 by Zahary Karadjov) the key was provided and the bench ran

*** Verification
    - test_name: test_m1
      description: M1 behaviour
      status: passing

** M2: Nested rows
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [x] Drive every provider
      - [x] driven against OpenAI
      - [x] driven against Gemini: not drivable from the page.
        addressed: finding (decided 2026-11-17 by Zahary Karadjov) the page offers no voice control

*** Verification
    - test_name: test_m2
      description: M2 behaviour
      status: passing
";

const NOT_APPLICABLE: &str = "addressed: not-applicable (decided 2026-11-18 by Zahary Karadjov) the key was provided and the bench ran";
const M1_ROW: &str = "If no key is provided, close the milestone as skipped.";
const M1_LIST: &str = "    M1 addressed, not implemented: 1
      not-applicable (decided 2026-11-18 by Zahary Karadjov): If no key is provided, close the milestone as skipped.
        reason: the key was provided and the bench ran
";
const M2_LIST: &str = "    M2 addressed, not implemented: 1
      finding (decided 2026-11-17 by Zahary Karadjov): driven against Gemini: not drivable from the page.
        reason: the page offers no voice control
";

struct Harness {
    _scratch: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    plan: PathBuf,
    config: PathBuf,
    /// An ah-lib base whose schema lacks `deliverables.addressed`.
    old_ah_lib: PathBuf,
    log: std::fs::File,
    log_path: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().join("home");
        let repo = scratch.path().join("repo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(repo.join(".agents")).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/addressed-tests");
        std::fs::create_dir_all(&root).unwrap();
        let (log, log_path) = tempfile::Builder::new()
            .prefix("milestone-addressed-")
            .suffix(".log")
            .tempfile_in(root)
            .unwrap()
            .keep()
            .unwrap();
        let config = scratch.path().join("explicit.toml");
        std::fs::write(&config, "").unwrap();
        // The shipped schema with the rule cut out: it is the last rule, so
        // everything from its `[[rules]]` header on goes.
        let shipped = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../ah-lib/specs/milestones-file.schema.toml"),
        )
        .unwrap();
        let (kept, rule) = shipped.split_once("[[rules]]\n# Deliverable rows'").unwrap();
        assert!(rule.contains("id = \"deliverables.addressed\""));
        assert!(
            !rule.contains("[[rules]]"),
            "the rule is no longer the last one"
        );
        let old_ah_lib = scratch.path().join("old-ah-lib");
        std::fs::create_dir_all(old_ah_lib.join("specs")).unwrap();
        std::fs::write(old_ah_lib.join("specs/milestones-file.schema.toml"), kept).unwrap();
        let mut harness = Self {
            plan: repo.join("addressed.milestones.org"),
            config,
            home,
            repo,
            old_ah_lib,
            _scratch: scratch,
            log,
            log_path,
        };
        let output = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&harness.repo)
            .reliable_output()
            .unwrap();
        harness.record(&output);
        assert!(output.status.success());
        harness
    }

    fn record(&mut self, output: &Output) {
        writeln!(
            self.log,
            "status: {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .unwrap();
    }

    /// Run `ah <arguments>` on the plan, with the shipped ah-lib or, when
    /// `old_ah_lib`, with the base that lacks the rule. Returns
    /// `(success, stdout + stderr)`.
    fn run(&mut self, arguments: &[&str], old_ah_lib: bool) -> (bool, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        for (key, _) in
            std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("AH_"))
        {
            command.env_remove(key);
        }
        if old_ah_lib {
            command.env("AH_LIB_DIR", &self.old_ah_lib);
        }
        command
            .current_dir(&self.repo)
            .env("AH_HOME", &self.home)
            .env("AH_LOG_LEVEL", "error")
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join("xdg"))
            .env("ProgramData", self.home.join("program-data"))
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .args(["--config", self.config.to_str().unwrap()])
            .args(arguments)
            .arg(&self.plan);
        writeln!(self.log, "command: {command:?}").unwrap();
        let output = command.reliable_output().unwrap();
        self.record(&output);
        let report = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        (output.status.success(), report)
    }

    fn write(&mut self, source: &str) {
        writeln!(self.log, "fixture:\n{source}").unwrap();
        std::fs::write(&self.plan, source).unwrap();
    }

    fn assert_unchanged(&self, source: &str) {
        assert_eq!(
            std::fs::read_to_string(&self.plan).unwrap(),
            source,
            "the plan was rewritten"
        );
    }

    /// A malformed `addressed:` line in completed M1: `ah lint` reports it
    /// as an error; `check` refuses at gate 1; and, with the schema rule
    /// absent, gate 2 refuses it itself, with the same message, and still
    /// lists M1's other addressed rows after the failure. `complete` of
    /// M1, already completed, refuses the same way. Nothing is rewritten.
    fn refused_by_both_gates(&mut self, source: &str, message: &str) {
        self.write(source);
        let (ok, report) = self.run(&["lint"], false);
        assert!(!ok, "{report}");
        assert!(
            report.contains(message),
            "lint: missing {message:?}: {report}"
        );
        // Gate 1 refuses first, with the same message, and gate 2 never runs.
        let (ok, report) = self.run(&["milestone", "check"], false);
        assert!(!ok, "{report}");
        assert!(report.contains(message), "{report}");
        assert!(report.contains("Linting failed"), "{report}");
        assert!(!report.contains("[2/4]"), "{report}");
        // Without the schema rule, gate 1 passes and gate 2 refuses.
        let (ok, report) = self.run(&["milestone", "check"], true);
        assert!(!ok, "{report}");
        let failed = "  [2/4] Deliverable completeness... FAIL\n";
        let at = report.find(failed).unwrap_or_else(|| panic!("{report}"));
        let after = &report[at + failed.len()..];
        let message_at =
            after.find(&format!("    {message}\n")).unwrap_or_else(|| panic!("{report}"));
        assert!(
            after[..message_at]
                .lines()
                .all(|line| line.contains("has unchecked deliverable")),
            "{report}"
        );
        let (ok, report) = self.run(&["milestone", "complete", "M1"], true);
        assert!(!ok, "{report}");
        assert!(report.contains(&format!("    {message}\n")), "{report}");
        assert!(report.contains("malformed addressed: line(s)"), "{report}");
        self.assert_unchanged(source);
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = writeln!(
                std::io::stderr(),
                "Milestone addressed CLI log: {} ({} bytes)",
                self.log_path.display(),
                self.log.metadata().map(|m| m.len()).unwrap_or(0)
            );
        }
    }
}

/// The message both gates print for a malformed line on M1's decided row.
fn m1_problem(problem: &str) -> String {
    format!("milestone M1 deliverable '{M1_ROW}': {problem}")
}

/// Table row: `[x]` with no `addressed:` line is implemented; nothing listed.
#[test]
fn test_ticked_row_without_addressed_line_counts_as_implemented() {
    let mut h = Harness::new();
    let source = PLAN.replacen(&format!("\n      {NOT_APPLICABLE}"), "", 1).replacen(
        "\n        addressed: finding (decided 2026-11-17 by Zahary Karadjov) the page offers no voice control",
        "",
        1,
    );
    assert!(!source.contains("addressed:"));
    h.write(&source);
    let (ok, report) = h.run(&["milestone", "check"], false);
    assert!(ok, "{report}");
    assert!(
        report.contains("  [2/4] Deliverable completeness... PASS\n  [3/4]"),
        "{report}"
    );
    assert!(!report.contains("addressed, not implemented"), "{report}");
    let (ok, report) = h.run(&["milestone", "complete", "M2"], false);
    assert!(ok, "{report}");
    assert!(
        report.contains("All gates passed. Milestone M2 status set to `completed`.\n"),
        "{report}"
    );
}

/// Table row: `[x]` with a valid line counts as addressed and is listed, by
/// `check` on PASS, by `complete` with the count in its closing line, and by
/// `list` and `status`.
#[test]
fn test_valid_addressed_line_counts_as_addressed_and_is_listed() {
    let mut h = Harness::new();
    h.write(PLAN);
    let (ok, report) = h.run(&["lint"], false);
    assert!(ok, "{report}");
    let (ok, report) = h.run(&["milestone", "check"], false);
    assert!(ok, "{report}");
    // M1 is the only completed milestone, so only it is judged and listed.
    assert!(
        report.contains(&format!(
            "  [2/4] Deliverable completeness... PASS\n{M1_LIST}  [3/4]"
        )),
        "{report}"
    );
    assert!(!report.contains("M2 addressed"), "{report}");
    let (ok, report) = h.run(&["milestone", "list"], false);
    assert!(ok, "{report}");
    assert!(report.contains("2/2 (1 addressed)"), "{report}");
    let (ok, report) = h.run(&["milestone", "status"], false);
    assert!(ok, "{report}");
    assert!(
        report.contains("  [x] (finding) driven against Gemini: not drivable from the page.\n"),
        "{report}"
    );
    let (ok, report) = h.run(&["milestone", "complete", "M2"], false);
    assert!(ok, "{report}");
    assert!(
        report.contains(&format!(
            "  [2/4] Deliverable completeness... PASS\n{M2_LIST}  [3/4]"
        )),
        "{report}"
    );
    assert!(
        report.contains(
            "All gates passed. Milestone M2 status set to `completed` (1 deliverable addressed, not implemented).\n"
        ),
        "{report}"
    );
    h.assert_unchanged(&PLAN.replacen(":status: in_progress", ":status: completed", 1));
}

/// Table row: an unticked row fails gate 2 as before, and the addressed
/// rows are still listed after the failure (the list prints on FAIL).
#[test]
fn test_unticked_row_fails_and_the_addressed_list_still_prints() {
    let mut h = Harness::new();
    let source = PLAN.replacen("- [x] Implemented row", "- [ ] Implemented row", 1);
    h.write(&source);
    let (ok, report) = h.run(&["milestone", "check"], false);
    assert!(!ok, "{report}");
    assert!(
        report.contains(&format!(
            "  [2/4] Deliverable completeness... FAIL\n    M1 has unchecked deliverable: Implemented row\n{M1_LIST}  [3/4]"
        )),
        "{report}"
    );
    // `[-]` is not addressed either.
    let partial = PLAN.replacen(
        "- [x] Drive every provider",
        "- [-] Drive every provider",
        1,
    );
    h.write(&partial);
    let (ok, report) = h.run(&["milestone", "complete", "M2"], false);
    assert!(!ok, "{report}");
    assert!(
        report.contains(&format!(
            "  [2/4] Deliverable completeness... FAIL\n    M2 has unchecked deliverable: Drive every provider\n{M2_LIST}"
        )),
        "{report}"
    );
    assert!(
        report.contains("1 deliverable(s) still unchecked"),
        "{report}"
    );
    h.assert_unchanged(&partial);
}

/// Table row: an `addressed:` line on a `[ ]` or `[-]` row.
#[test]
fn test_addressed_line_on_an_unticked_row_is_refused() {
    let mut h = Harness::new();
    for unticked in ["[ ]", "[-]"] {
        let source = PLAN.replacen(
            &format!("- [x] {M1_ROW}"),
            &format!("- {unticked} {M1_ROW}"),
            1,
        );
        h.refused_by_both_gates(&source, &m1_problem("addressed: line on an unticked row"));
    }
}

/// Table row: an unknown status, named with the closed set.
#[test]
fn test_unknown_addressed_status_is_refused() {
    let mut h = Harness::new();
    for status in ["skipped", "implemented", "n/a"] {
        let source = PLAN.replacen(
            "addressed: not-applicable (",
            &format!("addressed: {status} ("),
            1,
        );
        h.refused_by_both_gates(
            &source,
            &m1_problem(&format!(
                "unknown addressed status '{status}', expected one of: finding, not-applicable"
            )),
        );
    }
}

/// Table row: a decider that is missing, an agent alias or the bare word
/// `operator`, and a bad date.
#[test]
fn test_bad_decision_is_refused() {
    let mut h = Harness::new();
    let decision = "(decided 2026-11-18 by Zahary Karadjov)";
    for (replacement, problem) in [
        (
            "(decided 2026-11-18 by @vmp-mgr)",
            "decider '@vmp-mgr' is not a named human (an agent alias or the bare word operator)",
        ),
        (
            "(decided 2026-11-18 by operator)",
            "decider 'operator' is not a named human (an agent alias or the bare word operator)",
        ),
        ("(decided 2026-11-18 by )", "empty decider"),
        (
            "(decided 2026-02-30 by Zahary Karadjov)",
            "decision date '2026-02-30' is not a real day in YYYY-MM-DD form",
        ),
        (
            "(decided 2026-11-8 by Zahary Karadjov)",
            "decision date '2026-11-8' is not a real day in YYYY-MM-DD form",
        ),
        (
            "",
            "missing or malformed (decided <YYYY-MM-DD> by <decider>)",
        ),
        (
            "(by Zahary Karadjov)",
            "missing or malformed (decided <YYYY-MM-DD> by <decider>)",
        ),
    ] {
        let source = PLAN.replacen(decision, replacement, 1);
        h.refused_by_both_gates(&source, &m1_problem(problem));
    }
}

/// Table row: an empty reason, and two `addressed:` lines in one row.
#[test]
fn test_empty_reason_and_second_line_are_refused() {
    let mut h = Harness::new();
    let no_reason = PLAN.replacen(
        NOT_APPLICABLE,
        "addressed: not-applicable (decided 2026-11-18 by Zahary Karadjov)",
        1,
    );
    h.refused_by_both_gates(&no_reason, &m1_problem("empty reason"));
    let twice = PLAN.replacen(
        NOT_APPLICABLE,
        &format!("{NOT_APPLICABLE}\n      {NOT_APPLICABLE}"),
        1,
    );
    h.refused_by_both_gates(&twice, &m1_problem("more than one addressed: line"));
}

/// Table row: a ticked parent whose child is a `finding` is implemented;
/// the child is listed on its own. A malformed line in a nested row names
/// that row, not its parent.
#[test]
fn test_ticked_parent_with_finding_child() {
    let mut h = Harness::new();
    let completed = PLAN.replacen(":status: in_progress", ":status: completed", 1);
    h.write(&completed);
    let (ok, report) = h.run(&["milestone", "check"], false);
    assert!(ok, "{report}");
    assert!(
        report.contains(&format!(
            "  [2/4] Deliverable completeness... PASS\n{M1_LIST}{M2_LIST}  [3/4]"
        )),
        "{report}"
    );
    assert!(
        !report.contains("Drive every provider"),
        "the parent is implemented: {report}"
    );
    let bad_child = completed.replacen("by Zahary Karadjov) the page", "by @vmp-mgr) the page", 1);
    h.write(&bad_child);
    let (ok, report) = h.run(&["milestone", "check"], true);
    assert!(!ok, "{report}");
    assert!(
        report.contains(&format!(
            "  [2/4] Deliverable completeness... FAIL\n    milestone M2 deliverable 'driven against Gemini: not drivable from the page.': decider '@vmp-mgr' is not a named human (an agent alias or the bare word operator)\n{M1_LIST}  [3/4]"
        )),
        "{report}"
    );
    h.assert_unchanged(&bad_child);
}
