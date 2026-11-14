// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah lint --format json` writes its results to standard output as a JSON
//! document.
//!
//! ## The property
//!
//! `specs/CLI/lint.md` § "ah lint" lists `json` as a value of `--format`,
//! "Output format (default: text)". A format is another rendering of the same
//! results. So what the text format reports about a file (which file it is,
//! and the message of each error and of each warning) reaches a caller that
//! asked for JSON as a JSON document on standard output, on a failing run and
//! on a passing one alike. A script that pipes the command into a JSON parser
//! is never handed an empty stream.
//!
//! ## What is asserted
//!
//! Every test runs the real `ah` binary twice over one temporary repository.
//! The first run uses the default text format and is the control: it shows
//! that the linter read the file and made the finding the test is about, so a
//! failure of the second run cannot come from the fixture. The second run
//! adds `--format json`. It must end as the control did, write one JSON
//! document to standard output and, where there is a finding, name the file
//! and carry the finding's message in that document.
//!
//! The specification names the format and gives it no structure, so these
//! tests depend on none: the file name and the message are searched for among
//! all the strings of the document, object keys included.
//!
//! # Mocks
//!
//! None.

use ah_process_output::ReliableOutput;
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/user_profile.rs"]
mod user_profile;

/// The directory of this suite's logs under `target/test-logs/`.
const SUITE: &str = "lint_json_output";

/// The date the fixture records carry in `:recorded:`, which their file names
/// must lead with (`ah-lib/specs/Issue-Files.md` § "File Naming and Location").
const RECORDED: &str = "2026-10-07";

/// A conformant issue record (`ah-lib/specs/Issue-Files.md`). Each test derives
/// its fixture from this one by a single replacement, so the finding it is
/// about is the only one in the file.
fn conformant_record() -> String {
    RECORD_TEMPLATE.replace("{recorded}", RECORDED)
}

/// [`conformant_record`], with `{recorded}` as its only substitution.
const RECORD_TEMPLATE: &str = r#"#+TITLE: A command reports success while erroring

* Issue
  :PROPERTIES:
  :status: open
  :recorded: {recorded}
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

/// How a run ends. `ah lint`'s exit status follows the errors only: a warning
/// does not fail the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Passes,
    Fails,
}

impl Verdict {
    fn of(output: &Output) -> Self {
        if output.status.success() {
            Self::Passes
        } else {
            Self::Fails
        }
    }
}

/// A temporary repository with an `issues/` directory and, beside it, an
/// Agent Harbor home of the test's own for the `ah` it runs.
///
/// `.git` is a real directory because the issue rules walk up for one to find
/// the repository a record is stored in.
struct Corpus {
    scratch: tempfile::TempDir,
}

impl Corpus {
    fn new() -> Self {
        let corpus = Self {
            scratch: tempfile::tempdir().expect("a temporary directory"),
        };
        for directory in [corpus.root().join(".git"), corpus.issues(), corpus.home()] {
            std::fs::create_dir_all(&directory).expect("create a fixture directory");
        }
        corpus
    }

    fn root(&self) -> PathBuf {
        self.scratch.path().join("repository")
    }

    fn issues(&self) -> PathBuf {
        self.root().join("issues")
    }

    fn home(&self) -> PathBuf {
        self.scratch.path().join("home")
    }

    /// A second repository nested inside this one, with an `issues/` of its
    /// own. A record stored here that names it in `:observed_in:` belongs
    /// there instead, and that is the one finding the issue rules report as a
    /// warning rather than as an error.
    fn nest_repository(&self, name: &str) {
        let nested = self.root().join(name);
        for directory in [nested.join(".git"), nested.join("issues")] {
            std::fs::create_dir_all(&directory).expect("create a nested repository");
        }
    }

    /// Store `content` as the issue record `<RECORDED>-<slug>.org`, and return
    /// the file's name.
    fn write(&self, slug: &str, content: &str) -> String {
        let name = format!("{RECORDED}-{slug}.org");
        std::fs::write(self.issues().join(&name), content).expect("write an issue record");
        name
    }

    /// Run the real `ah lint [OPTIONS] <root>/issues` from the repository
    /// root, and record the run in `log`.
    ///
    /// `AH_HOME` and the per-user log, state, cache and data locations point
    /// into the test's own directory, so the command runs on a home of its own
    /// and leaves nothing in the developer's profile. The backtrace variables
    /// are removed because a failing run would otherwise follow its one-line
    /// error on standard error with a stack trace, which a failure message
    /// that quotes the stream has no use for.
    fn lint(&self, options: &[&str], log: &mut FailureLog) -> Output {
        let home = self.home();
        let output = Command::new(env!("CARGO_BIN_EXE_ah"))
            .arg("lint")
            .args(options)
            .arg(self.issues())
            .current_dir(self.root())
            .env("AH_HOME", &home)
            .envs(user_profile::user_profile_env(&home.join("profile")))
            .env("NO_COLOR", "1")
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE")
            .reliable_output()
            .expect("ah lint runs");
        let label = ["ah", "lint"]
            .iter()
            .chain(options)
            .copied()
            .chain(std::iter::once("<root>/issues"))
            .collect::<Vec<_>>()
            .join(" ");
        log.output(&label, &output);
        output
    }
}

/// The start of a stream, for a failure message. It is enough to show what the
/// stream holds; the log file has all of it.
fn excerpt(stream: &[u8]) -> String {
    const LIMIT: usize = 400;
    let text = String::from_utf8_lossy(stream);
    if text.chars().count() <= LIMIT {
        return text.into_owned();
    }
    let start: String = text.chars().take(LIMIT).collect();
    format!("{start} [truncated]")
}

/// What a caller of the command saw, for a failure message: how the run
/// ended, the size and the start of both streams, and where the log is.
fn seen(output: &Output, log: &FailureLog) -> String {
    format!(
        "  {}\n  stdout, {} bytes: {:?}\n  stderr, {} bytes: {:?}\n  log: {}",
        output.status,
        output.stdout.len(),
        excerpt(&output.stdout),
        output.stderr.len(),
        excerpt(&output.stderr),
        log.path().display()
    )
}

/// The control arm of every test: in the default text format the run over
/// `corpus` ends as `verdict` and its standard output contains each of
/// `reports`.
///
/// It passes whatever `--format json` does. Its job is to show that the
/// fixture carries the finding the test is about and that the linter read the
/// file, so the JSON run that follows is judged on a result the command has.
#[track_caller]
fn assert_text_format_reports(
    corpus: &Corpus,
    verdict: Verdict,
    reports: &[&str],
    log: &mut FailureLog,
) {
    let output = corpus.lint(&[], log);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        Verdict::of(&output) == verdict && reports.iter().all(|text| stdout.contains(text)),
        "control: in the text format the run must end as {verdict:?} and report {reports:?} on \
         standard output\n{}",
        seen(&output, log)
    );
}

/// Run `ah lint --format json` over `corpus` and return the JSON document it
/// wrote to standard output.
///
/// The run must end as `verdict`, which is how the text format's run over the
/// same corpus ends: the format changes the rendering and not the result.
#[track_caller]
fn json_format_document(corpus: &Corpus, verdict: Verdict, log: &mut FailureLog) -> Value {
    let output = corpus.lint(&["--format", "json"], log);
    assert!(
        Verdict::of(&output) == verdict,
        "`ah lint --format json` must end as {verdict:?}, as the text format does: the exit \
         status follows the errors in every format\n{}",
        seen(&output, log)
    );
    match serde_json::from_slice(&output.stdout) {
        Ok(document) => document,
        Err(error) => panic!(
            "`ah lint --format json` must write its results to standard output as one JSON \
             document, and standard output is not one: {error}\n{}",
            seen(&output, log)
        ),
    }
}

/// Collect every string of `document` into `found`, object keys included: a
/// document may as well key its per-file results by path as list them.
fn collect_strings(document: &Value, found: &mut Vec<String>) {
    match document {
        Value::String(text) => found.push(text.clone()),
        Value::Array(items) => {
            for item in items {
                collect_strings(item, found);
            }
        }
        Value::Object(members) => {
            for (key, value) in members {
                found.push(key.clone());
                collect_strings(value, found);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Assert that some string of `document` contains `expected`, whatever the
/// document's structure is.
#[track_caller]
fn assert_document_carries(document: &Value, expected: &str, what: &str, log: &FailureLog) {
    let mut found = Vec::new();
    collect_strings(document, &mut found);
    assert!(
        found.iter().any(|text| text.contains(expected)),
        "the JSON document must carry {what}, and none of its {} strings contains {expected:?}\n  \
         log: {}",
        found.len(),
        log.path().display()
    );
}

/// An error reaches a caller that asked for JSON: the run fails as it does in
/// the text format, and standard output is a JSON document that names the
/// file and carries the message the text format prints.
///
/// @tag ah-cli
/// @tag lint
/// @tag integration
/// @spec specs/CLI/lint.md
#[test]
fn test_ah_lint_format_json_reports_an_error_as_a_json_document_on_stdout() {
    let mut log = FailureLog::new(SUITE, "error");
    let corpus = Corpus::new();
    // `fixed` is outside the closed `:status:` vocabulary, which is an error.
    let name = corpus.write(
        "a-record-with-a-refused-status",
        &conformant_record().replace(":status: open", ":status: fixed"),
    );
    let message = "Invalid :status: 'fixed'";

    assert_text_format_reports(
        &corpus,
        Verdict::Fails,
        &[&name, message, "[ERROR]"],
        &mut log,
    );

    let document = json_format_document(&corpus, Verdict::Fails, &mut log);
    assert_document_carries(
        &document,
        &name,
        "the name of the file the error is in",
        &log,
    );
    assert_document_carries(
        &document,
        message,
        "the error's message, as the text format prints it",
        &log,
    );
}

/// A warning reaches a caller that asked for JSON. A warning does not fail
/// the run, so the document on standard output is the only place it can be
/// reported: the run exits zero as it does in the text format, and the
/// document names the file and carries the message the text format prints.
///
/// @tag ah-cli
/// @tag lint
/// @tag integration
/// @spec specs/CLI/lint.md
#[test]
fn test_ah_lint_format_json_reports_a_warning_as_a_json_document_on_stdout() {
    let mut log = FailureLog::new(SUITE, "warning");
    let corpus = Corpus::new();
    corpus.nest_repository("nested");
    // The record names a repository whose own `issues/` is reachable from
    // here, which is a warning and nothing else.
    let name = corpus.write(
        "a-record-that-belongs-to-a-nested-repository",
        &conformant_record().replace(":observed_in: some-upstream", ":observed_in: nested"),
    );
    let message = ":observed_in: names 'nested'";

    assert_text_format_reports(
        &corpus,
        Verdict::Passes,
        &[&name, message, "[WARN]"],
        &mut log,
    );

    let document = json_format_document(&corpus, Verdict::Passes, &mut log);
    assert_document_carries(
        &document,
        &name,
        "the name of the file the warning is in",
        &log,
    );
    assert_document_carries(
        &document,
        message,
        "the warning's message, as the text format prints it",
        &log,
    );
}

/// A run with no finding to report still writes a JSON document to standard
/// output and exits zero, so a caller parses the output of a passing run the
/// same way as that of a failing one.
///
/// @tag ah-cli
/// @tag lint
/// @tag integration
/// @spec specs/CLI/lint.md
#[test]
fn test_ah_lint_format_json_writes_a_json_document_when_it_has_no_finding_to_report() {
    let mut log = FailureLog::new(SUITE, "no_finding");
    let corpus = Corpus::new();
    let name = corpus.write("a-conformant-record", &conformant_record());

    assert_text_format_reports(
        &corpus,
        Verdict::Passes,
        &[&name, "1 file(s) checked, no issues found"],
        &mut log,
    );

    // That standard output is a JSON document is the whole property here: what
    // the document says about a file with no finding is not specified.
    json_format_document(&corpus, Verdict::Passes, &mut log);
}
