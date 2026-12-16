// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The milestone ID grammar, judged by the real `ah` binary.
//!
//! `ah-lib/specs/Milestones-Files.md` § "Milestone ID Format" accepts
//! `PREFIX-<digits>[suffix]` ids (`DEL-9`, `CS-5`, `CXP-EVM-6`, `YH-3a`,
//! `M-S0L-12`) next to the phase-letter ids (`M0`, `M0b`, `F.13`, `IP-M1`).
//! Before that decision (2026-12-16) the schema's `document.current-milestone`
//! rule required an uppercase letter after the optional prefix, so every
//! `PREFIX-N` value failed `ah lint` with `Invalid milestone format`, and the
//! `ah milestone` parser did not see `PREFIX-N` headings at all, so
//! `ah milestone complete DEL-4` could not close the milestone even once the
//! lint passed (codetracer-pm
//! `issues/2026-12-10-ah-lint-rejects-every-prefix-n-current-milestone-id.md`).
//!
//! The tests run the compiled CLI over files on disk — the schema the binary
//! loads, `oq`'s regex engine and the milestone parser are all the production
//! ones. Falsifying mutation: restoring the old expression
//! `^([A-Z]+-)?[A-Z][A-Za-z0-9_.]*[0-9][A-Za-z0-9_.]*$` in
//! `ah-lib/specs/milestones-file.schema.toml` turns
//! [`prefix_numeric_and_phase_letter_ids_pass_ah_lint`] red on every
//! `PREFIX-N` case; restoring the single all-alphabetic prefix in
//! `is_milestone_id` (`crates/ah-cli/src/milestone.rs`) turns
//! [`ah_milestone_complete_closes_a_prefix_numeric_milestone`] red with
//! "Milestone DEL-4 not found".

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// A per-test log file under `target/test-logs/ah-cli/`, reported (path and
/// size) only when the test fails, so passing runs stay quiet.
struct TestLog {
    path: PathBuf,
    body: String,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-cli");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let path = dir.join(format!("{test_name}-{}-{nonce}.log", std::process::id()));
        Self {
            path,
            body: String::new(),
        }
    }

    fn record(&mut self, label: &str, out: &Output) {
        let _ = writeln!(
            self.body,
            "=== {label}: {}\n--- stdout\n{}\n--- stderr\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::write(&self.path, &self.body).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A lint-clean plan whose `:current_milestone:` is `current` and whose two
/// milestones are headed `first` and `second`. `first` is ready to close.
fn plan(current: &str, first: &str, second: &str) -> String {
    format!(
        r#"#+TITLE: Milestone ID Grammar Fixture

* Document
  :PROPERTIES:
  :next_steps: close {first}
  :last_updated: 2026-12-16
  :current_milestone: {current}
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: exercise the milestone ID grammar
  :related_specs:
  :END:

  Fixture for Milestones-Files.md "Milestone ID Format".

* Milestones

** {first}: Ready to close
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [x] The work is done

*** Verification
    - test_name: test_first
      description: The work is verified
      status: passing

** {second}: Not started
   :PROPERTIES:
   :status: planned
   :depends_on: {first}
   :END:

*** Deliverables
    - [ ] Future work

*** Verification
    - test_name: test_second
      description: Not implemented yet
      status: pending
"#
    )
}

fn run_ah(dir: &Path, args: &[&str]) -> Output {
    Command::new(ah_bin())
        .args(args)
        .current_dir(dir)
        .reliable_output()
        .expect("run ah")
}

fn combined(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The accepted forms named by the spec, each used both as the
/// `:current_milestone:` value and as a heading id.
const VALID_IDS: &[&str] = &[
    // PREFIX-<digits>[suffix]
    "DEL-9",
    "CS-5",
    "ID-1",
    "CXP-EVM-6",
    "M-S0L-12",
    "YH-3a",
    "LI0-2",
    // phase-letter ids, with and without a prefix
    "IP-M1",
    "P0-M1",
    "M0",
    "M0b",
    "F.13",
];

#[test]
fn prefix_numeric_and_phase_letter_ids_pass_ah_lint() {
    let mut log = TestLog::new("prefix_numeric_and_phase_letter_ids_pass_ah_lint");
    let tmp = tempfile::tempdir().unwrap();
    for (n, id) in VALID_IDS.iter().enumerate() {
        let file = tmp.path().join(format!("valid-{n}.milestones.org"));
        // The second heading must be a distinct valid id of the same family.
        let second = format!("{id}x");
        std::fs::write(&file, plan(id, id, &second)).unwrap();
        // Annotated `:current_milestone:` values are judged by their first token.
        let annotated = tmp.path().join(format!("annotated-{n}.milestones.org"));
        std::fs::write(
            &annotated,
            plan(&format!("{id} (in progress)"), id, &second),
        )
        .unwrap();

        for path in [&file, &annotated] {
            let out = run_ah(tmp.path(), &["lint", path.to_str().unwrap()]);
            log.record(&format!("ah lint {id} ({})", path.display()), &out);
            let text = combined(&out);
            assert!(out.status.success(), "`ah lint` must accept {id}:\n{text}");
            // Vacuity guard: the lint really judged the file. Neither the
            // error nor the heading warning may mention the id.
            assert!(
                !text.contains("Invalid milestone format"),
                "{id} reported as an invalid :current_milestone::\n{text}"
            );
            assert!(
                !text.contains("should match an ID like"),
                "{id} heading reported as non-conforming:\n{text}"
            );
        }
    }
}

#[test]
fn non_id_current_milestone_values_still_fail_ah_lint() {
    let mut log = TestLog::new("non_id_current_milestone_values_still_fail_ah_lint");
    let tmp = tempfile::tempdir().unwrap();
    // A bare number, a name, completion words, a sentinel and a dated note:
    // values seen in real plans that are not milestone ids.
    for (n, value) in [
        "9",
        "Solana",
        "COMPLETE",
        "CS-Complete",
        "none",
        "[2026-07-16:",
        "M4-perf",
        "DEL-",
    ]
    .iter()
    .enumerate()
    {
        let file = tmp.path().join(format!("invalid-{n}.milestones.org"));
        // Headings stay valid, so the only error is the property under test.
        std::fs::write(&file, plan(value, "DEL-4", "DEL-5")).unwrap();
        let out = run_ah(tmp.path(), &["lint", file.to_str().unwrap()]);
        log.record(&format!("ah lint {value}"), &out);
        let text = combined(&out);
        assert!(
            !out.status.success(),
            "`ah lint` must reject {value:?}:\n{text}"
        );
        assert!(
            text.contains(&format!("Invalid milestone format '{value}'")),
            "`ah lint` must name {value:?} as an invalid :current_milestone::\n{text}"
        );
    }
}

#[test]
fn ah_milestone_complete_closes_a_prefix_numeric_milestone() {
    let mut log = TestLog::new("ah_milestone_complete_closes_a_prefix_numeric_milestone");
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("Chain-Delivery.milestones.org");
    std::fs::write(&file, plan("DEL-9", "DEL-4", "DEL-9")).unwrap();

    let out = run_ah(
        tmp.path(),
        &["milestone", "complete", "DEL-4", file.to_str().unwrap()],
    );
    log.record("ah milestone complete DEL-4", &out);
    let text = combined(&out);
    assert!(
        out.status.success(),
        "`ah milestone complete DEL-4` must close it:\n{text}"
    );

    let content = std::fs::read_to_string(&file).unwrap();
    let after = |heading: &str| {
        let start = content.find(heading).expect("heading present");
        content[start..]
            .lines()
            .find_map(|line| line.trim().strip_prefix(":status:").map(str::trim))
            .expect("status line")
            .to_string()
    };
    assert_eq!(
        after("** DEL-4:"),
        "completed",
        "DEL-4 must be closed:\n{text}"
    );
    // Negative control: the gate closes only the milestone it was asked to.
    assert_eq!(
        after("** DEL-9:"),
        "planned",
        "DEL-9 must be untouched:\n{text}"
    );
}
