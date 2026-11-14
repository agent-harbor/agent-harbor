// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah lint` validates an issue file, and says which rule it failed.
//!
//! WHY THIS SUITE EXISTS BESIDE THE RULE-MODULE CELLS. The rules can be
//! perfectly correct in `crates/ah-cli/src/lint/rules.rs` and reach nothing,
//! because `ah lint`'s dispatch is a separate decision: before this milestone
//! `is_ah_lint_file` required the name to contain `.status.`, `.milestones.` or
//! `.plan.`, and `collect_files` printed "is not a .milestones.org / .plan.org
//! / .status.org file" for everything else. A converted `issues/` corpus
//! therefore had no mechanical conformance statement at all, and that gap is
//! invisible to every test that calls the rule module directly.
//!
//! It has happened once already, in the other direction: the milestone rename
//! added `.milestones.org` to the pre-commit hook and not to the predicate, and
//! the linter silently validated nothing while exiting zero. So these cells run
//! the REAL `ah` binary over real directories, and the thing they assert is the
//! exit status and the printed diagnostic — the two things a caller sees.
//!
//! AND IT IS MEASURED, not assumed. Reverting each of the three dispatch sites
//! to its own inline copy of the suffix list, one at a time:
//!
//! | Site reverted                       | Unit cells | This suite |
//! | ----------------------------------- | ---------- | ---------- |
//! | `is_ah_lint_file`                   | killed     | killed     |
//! | `collect_files`'s inline accept     | **survive**| killed     |
//! | `discover_recursive`'s suffix list  | killed     | killed     |
//! | all three at once                   | killed     | killed     |
//!
//! `collect_files` is the asymmetric one, and the asymmetry is structural
//! rather than an oversight: the unit cell compares `discover_lintable_files`
//! against `is_ah_lint_file` directly, and nothing in the rule module or the
//! dispatch module ever calls `collect_files`. It sits between discovery and
//! `lint_file` on the command's path and nowhere else. So the middle row is the
//! argument for this file: without it, a dispatch site that drops every issue
//! file after discovery has offered it is a change no test objects to.
//!
//! Specifications: `ah-lib/specs/Issue-Files.md` (the format and § "Linting"'s
//! initial rule set and posture) and `ah-lib/guides/Recording-Issues.md` (the
//! template the second cell holds to the gate it is the source of).

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/ah-cli has a workspace root two levels up")
        .to_path_buf()
}

/// A temporary repository with an `issues/` directory.
///
/// `.git` is a real directory because the ownership rule walks up for one, and
/// a fixture whose repository root resolved to the developer's own checkout
/// would be reading this repository's `platform/` while claiming to read its
/// own.
struct Corpus {
    root: tempfile::TempDir,
}

impl Corpus {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("a temporary directory");
        std::fs::create_dir_all(root.path().join(".git")).expect("mkdir .git");
        std::fs::create_dir_all(root.path().join("issues")).expect("mkdir issues");
        Self { root }
    }

    fn issues(&self) -> PathBuf {
        self.root.path().join("issues")
    }

    /// A second repository nested inside this one, carrying its own `issues/`.
    ///
    /// This is what makes `:observed_in:`'s ownership rule — the only advisory
    /// rule left — produce a diagnostic at all: the rule warns when the named
    /// repository is reachable AND has somewhere for the record to live, and
    /// stays silent otherwise. Without it the advisory posture cannot be
    /// observed through the command, only reasoned about.
    fn nest_repository(&self, name: &str) {
        let nested = self.root.path().join(name);
        std::fs::create_dir_all(nested.join(".git")).expect("mkdir nested .git");
        std::fs::create_dir_all(nested.join("issues")).expect("mkdir nested issues");
    }

    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.issues().join(name), content).expect("write an issue");
    }

    /// Run the real `ah lint` over the issues directory, from inside the
    /// temporary repository so the command's own repo-root resolution lands
    /// there.
    fn lint(&self) -> Output {
        Command::new(ah_bin())
            .arg("lint")
            .arg(self.issues())
            .current_dir(self.root.path())
            .env("NO_COLOR", "1")
            .reliable_output()
            .expect("ah lint runs")
    }
}

/// A conformant issue, used as the control arm.
fn conformant(date: &str) -> String {
    ISSUE_TEMPLATE.replace("{date}", date)
}

/// The control artifact, with `{date}` as its only substitution.
const ISSUE_TEMPLATE: &str = r#"#+TITLE: A command reports success while erroring

* Issue
  :PROPERTIES:
  :status: open
  :recorded: {date}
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

/// The same record with six deliberate violations, one per rule under test:
/// a forbidden `:status:`, a `:recorded:` that disagrees with the filename,
/// the required properties out of order, no `* Evidence` section, the template
/// parenthetical on `* Suggested direction`, and an `:observed_in:` naming a
/// repository whose own `issues/` is reachable.
///
/// The last one is deliberately the ONLY advisory violation here, so the cell
/// can assert that the two postures are distinguishable in one run. Five of the
/// six are errors; `:observed_in:` ownership is the one rule with a live
/// backlog (3 of 42, destined for a submodule) and is the one warning.
const MALFORMED_ISSUE: &str = r#"#+TITLE: A command reports success while erroring

* Issue
  :PROPERTIES:
  :recorded: 2026-09-30
  :status: fixed
  :observed_in: nested @ abc1234
  :area: crates/ah-cli/src/lint.rs
  :END:

* Observed

  It printed `ok` and exited 1.

* Expected

  `specs/Thing.md` says the two agree.

* Suggested direction (optional)

  Make the two agree.

* Related

  None.
"#;

/// The real command reports one diagnostic per violated rule, naming the file
/// and the rule, and its exit status follows the errors only.
///
/// THE CONTROL ARM IS THE POINT. A cell that only linted malformed files would
/// pass just as happily if `ah lint` rejected everything under `issues/`,
/// including conformant records — and a cell that only linted conformant files
/// would pass with the dispatch removed entirely, because a linter that reads
/// nothing reports nothing and exits zero. Both arms run here, over the same
/// binary and the same directory shape.
///
/// @tag issues
/// @tag ah-cli
#[test]
fn test_ah_lint_over_the_issues_directory_names_the_file_and_the_clause_it_failed() {
    // Control arm: a conformant corpus exits zero and says it checked the
    // files, so the malformed arm below cannot be passing because nothing was
    // read.
    let clean = Corpus::new();
    clean.write(
        "2026-10-07-a-conformant-record.org",
        &conformant("2026-10-07"),
    );
    clean.write(
        "2026-10-06-another-conformant-record.org",
        &conformant("2026-10-06"),
    );
    let output = clean.lint();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "a conformant corpus must exit zero; stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        stdout.contains("2 file(s) checked, no issues found"),
        "the command must say it read both files, so a silent no-op is not a pass; got:\n{stdout}",
    );

    // Malformed arm: one file, six deliberate violations, one diagnostic each.
    let broken = Corpus::new();
    broken.nest_repository("nested");
    let name = "2026-10-07-a-malformed-record.org";
    broken.write(name, MALFORMED_ISSUE);
    let output = broken.lint();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        !output.status.success(),
        "a malformed corpus must exit non-zero; stdout:\n{stdout}",
    );
    assert!(
        stdout.contains(name),
        "the diagnostic must name the file it is about; got:\n{stdout}",
    );
    // Every failing rule, including the two the conversion promoted from
    // advisory: the backlog `Issue-Files.md` § "Posture" chose advisory for is
    // 0 of 42 for both, and a rule at zero fails, because "failing is what
    // keeps them at zero".
    for rule in [
        "Invalid :status: 'fixed'",
        "does not equal the filename's date",
        "out of order",
        "Missing required section: * Evidence",
        "(optional)",
    ] {
        assert!(
            stdout.contains(rule),
            "the {rule:?} rule must reach the command's output; got:\n{stdout}",
        );
    }
    // The one rule with a live backlog reaches the output as a warning, so both
    // postures are distinguishable in a single run and neither assertion below
    // can be satisfied by the other posture's diagnostics.
    assert!(
        stdout.contains(":observed_in: names 'nested'"),
        "the advisory ownership rule must still be reported; got:\n{stdout}",
    );
    assert!(
        stdout.contains("[WARN]") && stdout.contains("[ERROR]"),
        "both postures must be distinguishable in the output; got:\n{stdout}",
    );

    // ADVISORY-ONLY ARM: the posture is load-bearing on the exit status, and
    // after the conversion `:observed_in:` ownership is the only rule that may
    // reach it. A corpus whose only finding is a mis-filing whose destination
    // is a submodule must not block an unrelated commit.
    let advisory = Corpus::new();
    advisory.nest_repository("nested");
    advisory.write(
        "2026-10-07-an-advisory-record.org",
        &conformant("2026-10-07").replace(":observed_in: some-upstream", ":observed_in: nested"),
    );
    let output = advisory.lint();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        stdout.contains(":observed_in: names 'nested'"),
        "the advisory finding must be reported; got:\n{stdout}",
    );
    assert!(
        output.status.success(),
        "the exit status follows the errors only; got:\n{stdout}",
    );

    // AND THE OTHER DIRECTION, through the command, because this is the clause
    // the posture argument turns on: a record missing only `* Evidence` —
    // nothing else wrong with it — must now block. While that rule was
    // advisory this very corpus exited zero, so a new record could omit the
    // one section that lets somebody else reproduce the finding and the
    // measured zero would silently stop being zero.
    let regression = Corpus::new();
    regression.write(
        "2026-10-07-a-record-with-no-evidence.org",
        &conformant("2026-10-07").replace(
            "* Evidence\n\n  `ah thing --probe` printed the output quoted above.\n\n",
            "",
        ),
    );
    let output = regression.lint();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        stdout.contains("Missing required section: * Evidence"),
        "the finding must be reported; got:\n{stdout}",
    );
    assert!(
        !stdout.contains("[WARN]"),
        "and reported as an error alone — nothing about it is advisory any more; got:\n{stdout}",
    );
    assert!(
        !output.status.success(),
        "a record with no * Evidence must block, which is what keeps the rule at zero; \
         got:\n{stdout}",
    );

    // The parenthetical is the other promoted rule, and it gets its own arm for
    // the same reason: in the malformed corpus above its diagnostic rides along
    // with five other errors, so an assertion that the text appears there says
    // nothing about whether IT is what blocked. Alone in a corpus, it has to be.
    let copied = Corpus::new();
    copied.write(
        "2026-10-07-a-record-with-the-template-parenthetical.org",
        &conformant("2026-10-07").replace(
            "* Related",
            "* Suggested direction (optional)\n\n  Make the two agree.\n\n* Related",
        ),
    );
    let output = copied.lint();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        stdout.contains("(optional)"),
        "the finding must be reported; got:\n{stdout}",
    );
    assert!(
        !stdout.contains("[WARN]"),
        "and as an error alone; got:\n{stdout}",
    );
    assert!(
        !output.status.success(),
        "a record carrying the template's parenthetical must block; got:\n{stdout}",
    );
}

/// The org skeleton `Recording-Issues.md` publishes passes the rules it is the
/// source of.
///
/// This is the shape `plan_skeleton_the_template_publishes_passes_the_gate`
/// (`crates/ah-cli/tests/generated_artifact_conformance.rs`) uses, and it is
/// here for the same reason: the guide is the document agents actually read
/// before filing, so a defect in its template becomes a defect in every record
/// written from it. That is not hypothetical — the Markdown template rendered
/// the heading as `## Suggested direction (optional)` and 18 of 52 live files
/// copied the parenthetical into the artifact.
///
/// The only thing substituted is the template's own placeholders, and the
/// substitution set is asserted to be exactly those: a cell that rewrote the
/// skeleton into something conformant would be grading its own homework.
///
/// @tag issues
/// @tag ah-cli
#[test]
fn test_the_recording_issues_template_passes_the_issue_rules_it_is_the_source_of() {
    let guide = repo_root().join("ah-lib/guides/Recording-Issues.md");
    let text = std::fs::read_to_string(&guide)
        .unwrap_or_else(|error| panic!("{} must be readable: {error}", guide.display()));

    let skeleton = text
        .split_once("```org\n")
        .and_then(|(_, rest)| rest.split_once("\n```"))
        .map(|(block, _)| block.to_string())
        .unwrap_or_else(|| {
            panic!(
                "{} must publish an ```org skeleton; after the migration the Markdown template is \
                 the defect, not the artifact",
                guide.display()
            )
        });

    // Vacuity guards: the extraction found the issue template and not some
    // other fenced block, and the template is the org format rather than the
    // Markdown one it replaced.
    for required in [
        "#+TITLE:",
        "* Issue",
        ":PROPERTIES:",
        ":status:",
        ":recorded:",
        ":observed_in:",
        ":area:",
        "* Observed",
        "* Expected",
        "* Evidence",
        "* Related",
    ] {
        assert!(
            skeleton.contains(required),
            "the extracted skeleton is not the issue template: {required} is missing from\n{skeleton}",
        );
    }
    assert!(
        !skeleton.contains("(optional)"),
        "the template must not carry the parenthetical it taught 18 authors to copy:\n{skeleton}",
    );
    assert!(
        !skeleton.contains("| Status"),
        "the template must be org, not the Markdown header table:\n{skeleton}",
    );

    // The template's placeholders, and nothing else. `<...>` is the template's
    // own notation for "the author writes this here".
    let date = "2026-10-07";
    let substituted = skeleton
        .replace(":recorded: YYYY-MM-DD", &format!(":recorded: {date}"))
        .replace(
            ":observed_in: <repo> @ <short sha>",
            ":observed_in: some-upstream @ abc1234",
        )
        .replace(
            ":area: <path or subsystem>[, <path or subsystem>...]",
            ":area: crates/ah-cli/src/lint.rs",
        );
    assert!(
        !substituted.contains("YYYY-MM-DD"),
        "the :recorded: placeholder was not the shape this cell substitutes:\n{skeleton}",
    );
    for leftover in ["<repo>", "<short sha>", "<path or subsystem>"] {
        assert!(
            !substituted.contains(leftover),
            "the {leftover} placeholder was not the shape this cell substitutes:\n{skeleton}",
        );
    }
    // Everything the template leaves as prose stays as prose: the title's
    // `<One-line statement of the defect>` is a non-empty title, which is all
    // the rule asks for, and it is deliberately NOT substituted.
    assert!(
        substituted.contains("#+TITLE: <One-line statement of the defect>"),
        "the title line is linted as the template publishes it:\n{substituted}",
    );

    let corpus = Corpus::new();
    corpus.write(&format!("{date}-the-published-template.org"), &substituted);
    let output = corpus.lint();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "the guide's own template must pass the gate it is the source of; got:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        stdout.contains("1 file(s) checked, no issues found"),
        "the template must pass with no warnings either — a warning in the published template is \
         a warning in every record written from it; got:\n{stdout}",
    );
}
