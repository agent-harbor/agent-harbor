// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah lint` recognizes an issue file by the directory it is in, however the
//! caller spells the path.
//!
//! ## The property
//!
//! `specs/CLI/lint.md` § "ah lint": "When FILE arguments are provided, each
//! file is routed to the appropriate linter by its name AND its directory."
//! `ah-lib/specs/Issue-Files.md` § "File Naming and Location": the directory
//! is `issues/`, "and it is what makes a file an issue". The directory a file
//! is in does not depend on where the caller stands or on how the path is
//! written. So a record in `issues/` is linted with the issue rules when the
//! command runs from inside that directory and names the record by its bare
//! name, with a leading `./`, or through the directory itself as `.`, exactly
//! as it is when named `issues/<name>` from the repository root.
//!
//! ## What is asserted
//!
//! Every test runs the real `ah` binary twice over a temporary repository
//! whose only record carries one violation, a `:status:` outside the closed
//! vocabulary. The control names the record as `issues/<name>` from the
//! repository root and must fail with that finding: the fixture carries it
//! and the linter reports it. The second run starts in `issues/` and must end
//! the same way, with a non-zero exit status and the finding on standard
//! output. A run that does not recognize the record lints nothing and exits
//! zero whatever the record holds, which is the outcome these tests refuse.
//!
//! # Mocks
//!
//! None.

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::{Command, Output};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/user_profile.rs"]
mod user_profile;

/// The directory of this suite's logs under `target/test-logs/`.
const SUITE: &str = "issue_lint_path_spelling";

/// The fixture record's file name. It leads with the date of `:recorded:`
/// (`ah-lib/specs/Issue-Files.md` § "File Naming and Location").
const RECORD: &str = "2026-10-07-a-defect.org";

/// The one finding the issue rules have about [`RECORD_TEXT`].
const FINDING: &str = "Invalid :status: 'fixed'";

/// An issue record (`ah-lib/specs/Issue-Files.md`) that is conformant except
/// for its `:status:`: `fixed` is outside the closed vocabulary, an error.
const RECORD_TEXT: &str = r#"#+TITLE: A command reports success while erroring

* Issue
  :PROPERTIES:
  :status: fixed
  :recorded: 2026-10-07
  :observed_in: some-upstream @ abc1234
  :area: crates/ah-cli/src/lint.rs
  :END:

* Observed

  It printed `ok` and exited 1.

* Expected

  `specs/Thing.md` says the two agree.

* Evidence

  `ah thing --probe` printed the output quoted above.

* Related

  None.
"#;

/// Run the real `ah lint [ARGUMENTS]` with `directory` as its working
/// directory and `home` as its Agent Harbor home.
///
/// `AH_HOME` and the per-user log, state, cache and data locations point into
/// the test's own directory, so the command leaves nothing in the developer's
/// profile. The backtrace variables are removed so that a failing run's
/// standard error holds its messages and no stack trace.
fn lint(home: &Path, directory: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ah"))
        .arg("lint")
        .args(arguments)
        .current_dir(directory)
        .env("AH_HOME", home)
        .envs(user_profile::user_profile_env(&home.join("profile")))
        .env("NO_COLOR", "1")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .reliable_output()
        .expect("ah lint runs")
}

/// Record `output` in `log` as `run`, and assert that it is a run that linted
/// the record with the issue rules: it exited non-zero and reported
/// [`FINDING`] on standard output.
#[track_caller]
fn assert_the_record_was_linted(run: &str, output: &Output, log: &mut FailureLog) {
    log.output(run, output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success() && stdout.contains(FINDING),
        "{run} must lint the record with the issue rules: exit non-zero and report {FINDING:?} \
         on standard output\n  {}\n  stdout: {stdout:?}\n  stderr: {:?}\n  log: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
        log.path().display()
    );
}

/// The two runs of every test, over a temporary repository whose `issues/`
/// holds [`RECORD`]: the control from the repository root, then
/// `ah lint [ARGUMENTS]` from inside `issues/`, held to the same result.
///
/// `.git` is a real directory because the issue rules walk up for one to find
/// the repository a record is stored in.
#[track_caller]
fn assert_linted_from_inside_issues(case: &str, arguments: &[&str]) {
    let mut log = FailureLog::new(SUITE, case);
    let scratch = tempfile::tempdir().expect("a temporary directory");
    let root = scratch.path().join("repository");
    let home = scratch.path().join("home");
    let issues = root.join("issues");
    for directory in [root.join(".git"), issues.clone()] {
        std::fs::create_dir_all(&directory).expect("create a fixture directory");
    }
    std::fs::write(issues.join(RECORD), RECORD_TEXT).expect("write the record");

    let named_from_root = format!("issues/{RECORD}");
    let run = format!("control: `ah lint {named_from_root}` from the repository root");
    let control = lint(&home, &root, &[&named_from_root]);
    assert_the_record_was_linted(&run, &control, &mut log);

    let command = ["ah lint"].iter().chain(arguments).copied().collect::<Vec<_>>().join(" ");
    let run = format!("`{command}` from inside `issues/`");
    let output = lint(&home, &issues, arguments);
    assert_the_record_was_linted(&run, &output, &mut log);
}

/// A record named by its bare file name from inside `issues/` is an issue
/// file: the name has no directory part, and the file is in `issues/` all the
/// same.
///
/// @tag ah-cli
/// @tag issues
/// @spec specs/CLI/lint.md
#[test]
fn test_ah_lint_recognizes_an_issue_file_named_by_its_bare_name_from_inside_issues() {
    assert_linted_from_inside_issues("bare_name", &[RECORD]);
}

/// A record named with a leading `./` from inside `issues/` is an issue file:
/// `.` there is `issues/`.
///
/// @tag ah-cli
/// @tag issues
/// @spec specs/CLI/lint.md
#[test]
fn test_ah_lint_recognizes_an_issue_file_named_with_a_leading_dot_slash_from_inside_issues() {
    assert_linted_from_inside_issues("dot_slash", &[&format!("./{RECORD}")]);
}

/// A directory argument is expanded to the lint files beneath it, and `.` from
/// inside `issues/` names the directory that `issues/` names from the
/// repository root: its records are issue files.
///
/// @tag ah-cli
/// @tag issues
/// @spec specs/CLI/lint.md
#[test]
fn test_ah_lint_recognizes_the_issue_files_of_issues_named_as_dot_from_inside_it() {
    assert_linted_from_inside_issues("dot", &["."]);
}

/// With no argument the command discovers the lint files from the working
/// directory, and inside `issues/` those are its records. It is the question
/// `ah lint .` asks in the same directory, and it has the same answer.
///
/// @tag ah-cli
/// @tag issues
/// @spec specs/CLI/lint.md
#[test]
fn test_ah_lint_with_no_argument_recognizes_the_issue_files_from_inside_issues() {
    assert_linted_from_inside_issues("no_argument", &[]);
}
