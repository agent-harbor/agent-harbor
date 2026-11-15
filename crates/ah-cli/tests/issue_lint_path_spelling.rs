// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah lint` routes a file by the directory it is in, however the caller
//! spells the path.
//!
//! `specs/CLI/lint.md` says each FILE is routed "by its name AND its
//! directory", and `ah-lib/specs/Issue-Files.md` says a file's kind is its
//! location. So an issue file is linted with the issue rules whether the
//! caller names it `issues/<name>` from the repository root, or `<name>`,
//! `./<name>` or `.` from inside `issues/`. A spelling that drops the file and
//! exits zero is the silent no-op the dispatch is written to avoid.
//!
//! The cells run the real `ah` binary over a real temporary repository and
//! assert the two things a caller sees: the exit status and the diagnostic.

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;

const NAME: &str = "2026-10-07-a-defect.org";

/// A record whose only violation is the forbidden `:status: fixed`.
const VIOLATING_ISSUE: &str = r#"#+TITLE: A command reports success while erroring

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

/// Run the real `ah lint <args>` in `cwd`; return (exit code, stdout, stderr).
fn ah_lint(cwd: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let output = Command::new(PathBuf::from(env!("CARGO_BIN_EXE_ah")))
        .arg("lint")
        .args(args)
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .reliable_output()
        .expect("ah lint runs");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Control: from the repository root the file is linted and fails. Then the
/// same file, named from inside `issues/` three ways, must fail the same way.
///
/// @tag issues
/// @tag ah-cli
#[test]
fn test_ah_lint_routes_an_issue_file_by_its_directory_whatever_the_path_spelling() {
    let repo = tempfile::tempdir().expect("a temporary directory");
    std::fs::create_dir_all(repo.path().join(".git")).expect("mkdir .git");
    let issues = repo.path().join("issues");
    std::fs::create_dir_all(&issues).expect("mkdir issues");
    std::fs::write(issues.join(NAME), VIOLATING_ISSUE).expect("write the issue");

    let control_arg = format!("issues/{NAME}");
    let (code, stdout, stderr) = ah_lint(repo.path(), &[control_arg.as_str()]);
    assert_eq!(
        code,
        Some(1),
        "control: linting {control_arg} from the repository root must fail the lint; \
         stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("Invalid :status:"),
        "control: the issue rules must run on the file; stdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let dotted = format!("./{NAME}");
    let mut failures = Vec::new();
    for arg in [NAME, dotted.as_str(), "."] {
        let (code, stdout, stderr) = ah_lint(&issues, &[arg]);
        if code != Some(1) || !stdout.contains("Invalid :status:") {
            failures.push(format!(
                "`ah lint {arg}` run inside issues/ did not lint the issue file: \
                 exit {code:?}, stdout:\n{stdout}\nstderr:\n{stderr}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "an issue file is an issue file by its directory, however the path is spelled; \
         the same violation must fail every spelling.\n{}",
        failures.join("\n---\n")
    );
}
