// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-entry approval through the real compiled CLI, file loader, Org parser,
//! semantic completion gate and surgical writer. No model, process adapter or
//! gate is mocked. Each test owns a unique log of every command and its complete
//! stdout/stderr; failures name that log and its size.

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const APPROVED: &str = include_str!("fixtures/per-entry-spec-approval.milestones.org");
const APPROVAL: &str = "approval: approved 2026-11-04 by operator (relayed by fm-mgr)";

struct Harness {
    _scratch: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    plan: PathBuf,
    config: PathBuf,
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
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/fm1-tests");
        std::fs::create_dir_all(&root).unwrap();
        let (log, log_path) = tempfile::Builder::new()
            .prefix("spec-approval-cli-")
            .suffix(".log")
            .tempfile_in(root)
            .unwrap()
            .keep()
            .unwrap();
        let config = scratch.path().join("explicit.toml");
        std::fs::write(&config, "").unwrap();
        let mut harness = Self {
            plan: repo.join("approval.milestones.org"),
            config,
            home,
            repo,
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

    fn run(&mut self, arguments: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        for (key, _) in
            std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("AH_"))
        {
            command.env_remove(key);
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
            .args(arguments);
        writeln!(self.log, "command: {command:?}").unwrap();
        let output = command.reliable_output().unwrap();
        self.record(&output);
        output
    }

    fn write(&mut self, source: &str) {
        writeln!(self.log, "fixture:\n{source}").unwrap();
        std::fs::write(&self.plan, source).unwrap();
    }

    fn gate(&mut self, source: &str, review: bool, expected: bool, diagnostic: &str) {
        self.write(source);
        let file = self.plan.to_str().unwrap().to_string();
        let args = if review {
            vec!["review", "milestone", "M1", &file]
        } else {
            vec!["milestone", "complete", "M1", &file]
        };
        let output = self.run(&args);
        let report = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.status.success(), expected, "{report}");
        assert!(
            report.contains(diagnostic),
            "missing {diagnostic:?}: {report}"
        );
        let bytes = std::fs::read(&self.plan).unwrap();
        if expected {
            // Exact surgical output proves other milestones, checkboxes and
            // all approval records survived, as well as the target transition.
            assert_eq!(
                bytes,
                source.replacen(":status: in_progress", ":status: completed", 1).as_bytes()
            );
        } else {
            assert_eq!(
                bytes,
                source.as_bytes(),
                "refusal changed the milestone file"
            );
        }
    }

    fn check(&mut self, source: &str, expected: bool, diagnostic: &str) {
        self.write(source);
        let file = self.plan.to_str().unwrap().to_string();
        let output = self.run(&["milestone", "check", &file]);
        let report = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.status.success(), expected, "{report}");
        assert!(
            report.contains(diagnostic),
            "missing {diagnostic:?}: {report}"
        );
        assert_eq!(std::fs::read(&self.plan).unwrap(), source.as_bytes());
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = writeln!(
                std::io::stderr(),
                "Spec approval CLI log: {} ({} bytes)",
                self.log_path.display(),
                self.log.metadata().map(|m| m.len()).unwrap_or(0)
            );
        }
    }
}

#[test]
fn test_milestone_per_entry_spec_approval_real_cli() {
    let mut h = Harness::new();
    let pending = APPROVED.replacen(APPROVAL, "approval: pending", 1);
    // An absent section and an absent mode both mean required. M0 is planned
    // and unchecked, and M1 has no dependency: no graduation gate is involved.
    h.gate(&pending, false, false, "specification approval required");
    h.gate(&pending, true, false, "specification approval required");
    std::fs::write(&h.config, "[milestones]\n").unwrap();
    h.gate(&pending, false, false, "specification approval required");
    h.gate(APPROVED, false, true, "All gates passed");
    h.gate(APPROVED, true, true, "Review passed");
    // Checking a plan permits future pending records. Checking a completion
    // claim or completing an already-completed target cannot bypass approval.
    h.check(&pending, true, "All gates passed");
    let completed_pending = pending.replacen(":status: in_progress", ":status: completed", 1);
    h.check(&completed_pending, false, "approval pending");
    h.gate(
        &completed_pending,
        false,
        false,
        "specification approval required",
    );
    h.gate(
        &completed_pending,
        true,
        false,
        "specification approval required",
    );
    let m0_checked = pending
        .replacen(
            "[ ] Specification planning",
            "[x] Specification planning",
            1,
        )
        .replacen("- [ ] M0:", "- [x] M0:", 1);
    h.gate(&m0_checked, false, false, "specification approval required");
    let renamed = APPROVED.replacen("*** Spec Changes", "*** Spec Changes — Details", 1);
    h.gate(&renamed, false, true, "All gates passed");
    h.gate(
        &renamed.replacen(APPROVAL, "approval: pending", 1),
        false,
        false,
        "specification approval required",
    );
    let extra = "*** Spec Changes — More
    - spec: specs/More.md
      summary: More behavior.
      commits: pending
      approval: pending

";
    let second = APPROVED.replacen(
        "*** Verification
    - test_name: test_per_entry_fixture",
        &format!(
            "{extra}*** Verification
    - test_name: test_per_entry_fixture"
        ),
        1,
    );
    h.gate(&second, false, false, "specs/More.md");
    let second_approved = second.replacen("approval: pending", APPROVAL, 1);
    h.gate(&second_approved, false, true, "All gates passed");
    for (outer, diagnostic) in [
        ("", "missing approval"),
        ("approval: pending", "specification approval required"),
    ] {
        let embedded = APPROVED.replacen(
            APPROVAL,
            &format!(
                "{outer}
      #+begin_src text
      approval: approved 2026-11-04 by operator (feedback fb-1)
      #+end_src"
            ),
            1,
        );
        h.gate(&embedded, false, false, diagnostic);
    }
    // ALL records must pass; the approved first entry cannot hide the last.
    let last_pending = APPROVED.replacen("approval: 'editorial'", "approval: pending", 1);
    h.gate(&last_pending, false, false, "specs/Editorial.md");
    for value in [
        "approved",
        "approved 2026-02-30 by operator (feedback abc)",
        "approved +10000-11-04 by operator (feedback abc)",
        "approved -0001-11-04 by operator (feedback abc)",
        "approved +2026-11-04 by operator (feedback abc)",
        "approved -2026-11-04 by operator (feedback abc)",
        "approved 20261-11-04 by operator (feedback abc)",
        "approved 2026-11-4 by operator (feedback abc)",
        "approved 2025-02-29 by operator (feedback abc)",
        "unknown",
    ] {
        let malformed = APPROVED.replacen(APPROVAL, &format!("approval: {value}"), 1);
        h.gate(&malformed, false, false, "malformed spec approval");
    }
    let missing = APPROVED.replacen(APPROVAL, "", 1);
    h.gate(&missing, false, false, "missing approval");
    // Explicit CLI files override ordinary repo policy for both command paths.
    std::fs::write(
        h.repo.join(".agents/config.toml"),
        "[milestones]\nspec-approval = \"required\"\n",
    )
    .unwrap();
    std::fs::write(&h.config, "[milestones]\nspec-approval = \"advisory\"\n").unwrap();
    h.gate(&pending, false, true, "Advisory:");
    h.gate(&pending, true, true, "Advisory:");
    h.check(&completed_pending, true, "Advisory:");
    let malformed = APPROVED.replacen(APPROVAL, "approval: unknown", 1);
    h.gate(&malformed, false, false, "malformed spec approval");
    // Reverse precedence too: a private reload of only repo config must fail
    // this pair, proving the already-layered Config reaches the gate unchanged.
    std::fs::write(
        h.repo.join(".agents/config.toml"),
        "[milestones]\nspec-approval = \"advisory\"\n",
    )
    .unwrap();
    std::fs::write(&h.config, "[milestones]\nspec-approval = \"required\"\n").unwrap();
    h.gate(&pending, true, false, "specification approval required");
    h.gate(&pending, false, false, "specification approval required");
    for config in [
        "spec-approval = \"unknown\"",
        "spec-approval = false",
        "spec-approvals = \"required\"",
    ] {
        std::fs::write(&h.config, format!("[milestones]\n{config}\n")).unwrap();
        h.gate(APPROVED, false, false, "milestones");
    }
    std::fs::write(&h.config, "[milestones]\nspec-approval = \"required\"\n").unwrap();
    // The pre-existing structural, deliverable and verification gates still
    // refuse and preserve bytes even when every approval is satisfactory.
    h.gate(
        &APPROVED.replace(":next_steps:", ":unknown_next_steps:"),
        false,
        false,
        "structural lint",
    );
    h.gate(
        &APPROVED.replacen("[x] Implement", "[ ] Implement", 1),
        false,
        false,
        "unchecked",
    );
    h.gate(
        &APPROVED.replacen("status: passed", "status: pending", 1),
        false,
        false,
        "verification",
    );
}

/// Operator ruling 2026-12-12: `approved <date> by <who>` may be followed by a
/// parenthesised note of free text that is never checked, and no approver name
/// is required. The real `ah milestone complete` accepts every such record and
/// still refuses a bad date, a blank or bracketed `<who>` and an unclosed note.
#[test]
fn test_milestone_spec_approval_note_is_free_text_real_cli() {
    let mut h = Harness::new();
    for value in [
        "approved 2026-12-12 by ZK",
        "approved 2026-12-12 by Ana Ruiz (RM-1)",
        "approved 2026-12-12 by operator (relayed by the operator's manager)",
        "approved 2026-12-12 by operator (feedback fb-1)",
        "approved 2026-12-12 by x (anything: at all, even (nested))",
        "'approved 2026-12-12 by Ana Ruiz (RM-1)'",
        "\"approved 2026-12-12 by ZK\"",
    ] {
        let source = APPROVED.replacen(APPROVAL, &format!("approval: {value}"), 1);
        h.gate(&source, false, true, "All gates passed");
    }
    for value in [
        "approved 2026-02-30 by ZK (RM-1)",
        "approved +2026-11-04 by ZK (RM-1)",
        "approved 2026-12-12 by  (RM-1)",
        "approved 2026-12-12 by ZK)",
        "approved 2026-12-12 by ZK (RM-1",
        "approvedx 2026-12-12 by ZK",
        "approved 2026-12-12",
    ] {
        let source = APPROVED.replacen(APPROVAL, &format!("approval: {value}"), 1);
        h.gate(&source, false, false, "malformed spec approval");
    }
}

#[test]
fn test_milestone_per_entry_spec_approval_wiki_cli() {
    let mut h = Harness::new();
    let milestone = APPROVED.split_once("** M1:").unwrap().1.split_once("** M2:").unwrap().0;
    let detail = format!(
        "#+TITLE: M1: Ready for review\n\n* Document\n  :PROPERTIES:\n  :milestone_id: M1\n  :milestone_order: 1\n  :last_updated: 2026-11-05\n  :END:\n\n* Milestone Content\n\n** M1:{milestone}"
    );
    let detail_path = h.repo.join("detail.milestones.org");
    let header = "#+TITLE: Approval Wiki Milestones\n\n* Document\n  :PROPERTIES:\n  :next_steps: Review M1\n  :last_updated: 2026-11-05\n  :current_milestone: M1\n  :executive_summary: M1 has a specification review record on its detail page.\n  :END:\n\n* Introduction\n  :PROPERTIES:\n  :initiative_goals: Verify approval through detail resolution\n  :related_specs: ah-lib/specs/Milestones-Files.md\n  :END:\n\n";
    for index in [
        "* Milestones\n\n** M1: Ready for review\n   :PROPERTIES:\n   :status: in_progress\n   :milestone_file: ./detail.milestones.org\n   :END:\n",
        "* Milestone Index\n  | Milestone | Title | Status | Page |\n  |---+---+---+---|\n  | M1 | Ready for review | in_progress | [[file:./detail.milestones.org][M1]] |\n",
    ] {
        let root = format!("{header}{index}");
        h.write(&root);
        let file = h.plan.to_str().unwrap().to_string();
        for (source, expected) in [
            (detail.replacen(APPROVAL, "approval: pending", 1), false),
            (detail.clone(), true),
        ] {
            writeln!(h.log, "detail fixture:\n{source}").unwrap();
            std::fs::write(&detail_path, &source).unwrap();
            let output = h.run(&["milestone", "complete", "M1", &file]);
            let report = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(output.status.success(), expected, "{report}");
            assert_eq!(
                std::fs::read(&h.plan).unwrap(),
                root.as_bytes(),
                "index was rewritten"
            );
            if expected {
                assert!(report.contains("All gates passed"), "{report}");
                assert_eq!(
                    std::fs::read(&detail_path).unwrap(),
                    source.replacen(":status: in_progress", ":status: completed", 1).as_bytes()
                );
            } else {
                assert!(
                    report.contains("specification approval required"),
                    "{report}"
                );
                assert_eq!(
                    std::fs::read(&detail_path).unwrap(),
                    source.as_bytes(),
                    "rejection rewrote detail"
                );
            }
        }
    }
}

/// FM1: `ah lint` reports a malformed Spec Changes record through the
/// schema's `spec-changes.record` rule as a warning (exit 0), and the
/// completion gates report the same defect exactly once: `ah milestone check`
/// and `ah milestone complete` leave the record to their per-entry gate
/// instead of repeating the lint warning.
#[test]
fn test_spec_changes_record_is_a_lint_warning_reported_once_by_the_gate() {
    let mut h = Harness::new();
    let file = h.plan.to_str().unwrap().to_string();
    let message =
        "milestone M1 Spec Changes entry 1 (specs/Fixture.md): malformed spec approval \"unknown\"";
    let report = |output: &Output| {
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    };
    // Control arm: the approved plan lints with no Spec Changes diagnostic.
    h.write(APPROVED);
    let output = h.run(&["lint", &file]);
    assert!(output.status.success(), "{}", report(&output));
    assert!(
        !report(&output).contains("spec-changes.record"),
        "{}",
        report(&output)
    );

    let malformed = APPROVED.replacen(APPROVAL, "approval: unknown", 1);
    h.write(&malformed);
    let output = h.run(&["lint", &file]);
    let text = report(&output);
    assert!(
        output.status.success(),
        "a warning must not fail ah lint: {text}"
    );
    assert!(
        text.contains(message) && text.contains("[spec-changes.record]"),
        "{text}"
    );
    assert!(text.contains("[WARN]"), "{text}");

    // Each gate run names the defect once, from gate 4.
    let completed = malformed.replacen(":status: in_progress", ":status: completed", 1);
    h.write(&completed);
    let output = h.run(&["milestone", "check", &file]);
    let text = report(&output);
    assert!(!output.status.success(), "{text}");
    assert_eq!(text.matches(message).count(), 1, "{text}");
    assert!(!text.contains("[spec-changes.record]"), "{text}");
    h.write(&malformed);
    let output = h.run(&["milestone", "complete", "M1", &file]);
    let text = report(&output);
    assert!(!output.status.success(), "{text}");
    assert_eq!(text.matches(message).count(), 1, "{text}");
    assert_eq!(std::fs::read(&h.plan).unwrap(), malformed.as_bytes());
}

/// Gate 1 of `ah milestone check`, `ah milestone complete` and `ah review
/// milestone` lints through the invocation's ah-lib chain, as `ah lint` does
/// (`ah-lib/specs/Milestones-Files.md` § "Closing a Milestone": the command
/// runs `ah lint`). An `--ah-lib-overlay` milestones schema that adds one rule
/// rejecting the otherwise valid plan must refuse all three, leaving the file
/// unchanged; without the overlay the same plan passes and closes. Before, the
/// gates linted with the default ah-lib and ignored the overlay.
#[test]
fn test_milestone_gates_lint_with_the_invocations_ah_lib_overlay() {
    let mut h = Harness::new();
    let file = h.plan.to_str().unwrap().to_string();
    let report = |output: &Output| {
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    };
    // The shipped schema plus one rule that this plan's title fails.
    let shipped = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ah-lib/specs/milestones-file.schema.toml"),
    )
    .unwrap();
    let rule = "\n[[rules]]\nid = \"overlay.title-names-the-team\"\n\
                assert = 'any(.keywords[]; .key == \"title\" and (.value | startswith(\"Team \")))'\n\
                message = \"Overlay: the title must start with the team name\"\n\
                line = \"1\"\n";
    let overlay = h.repo.parent().unwrap().join("overlay");
    std::fs::create_dir_all(overlay.join("specs")).unwrap();
    std::fs::write(
        overlay.join("specs/milestones-file.schema.toml"),
        shipped + rule,
    )
    .unwrap();
    let overlay = overlay.to_str().unwrap().to_string();
    let diagnostic =
        "Overlay: the title must start with the team name [overlay.title-names-the-team]";

    // Control arm: ah lint itself applies the overlay, and nothing else does.
    h.write(APPROVED);
    let output = h.run(&["lint", &file]);
    assert!(output.status.success(), "{}", report(&output));
    let output = h.run(&["--ah-lib-overlay", &overlay, "lint", &file]);
    assert!(!output.status.success(), "{}", report(&output));
    assert!(report(&output).contains(diagnostic), "{}", report(&output));

    for arguments in [
        vec!["milestone", "check", file.as_str()],
        vec!["milestone", "complete", "M1", file.as_str()],
        vec!["review", "milestone", "M1", file.as_str()],
    ] {
        let mut with_overlay = vec!["--ah-lib-overlay", overlay.as_str()];
        with_overlay.extend(arguments.iter().copied());
        let output = h.run(&with_overlay);
        let text = report(&output);
        assert!(!output.status.success(), "{arguments:?}: {text}");
        // Refused by gate 1, so no later gate ran.
        assert!(
            text.contains("[1/4] Structural lint..."),
            "{arguments:?}: {text}"
        );
        assert!(!text.contains("[2/4]"), "{arguments:?}: {text}");
        assert!(text.contains(diagnostic), "{arguments:?}: {text}");
        assert_eq!(
            std::fs::read(&h.plan).unwrap(),
            APPROVED.as_bytes(),
            "{arguments:?} changed the plan"
        );
    }

    // Without the overlay the same plan passes gate 1 and closes.
    let output = h.run(&["milestone", "check", &file]);
    assert!(output.status.success(), "{}", report(&output));
    let output = h.run(&["milestone", "complete", "M1", &file]);
    assert!(output.status.success(), "{}", report(&output));
    assert_eq!(
        std::fs::read(&h.plan).unwrap(),
        APPROVED.replacen(":status: in_progress", ":status: completed", 1).as_bytes()
    );
}
