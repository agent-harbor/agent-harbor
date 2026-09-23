// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every path a Computer-Use milestone cites as a Key Source File must exist.
//!
//! # Why this test exists
//!
//! `specs/Public/Milestones-Files.md` §"Path Validation" already names the
//! mechanism — `ah lint --check-paths` — and the CLI already wires the flag.
//! Two milestones nevertheless cited files that do not exist, and one of them
//! (`crates/ah-cli/src/use_cmd/desktop/remote_view_cmd.rs`, under M2.e) was the
//! sole evidence for a `[X]` deliverable whose subject commit `d8f2a5e82`
//! deleted on 2026-07-16. M3.d, written later, recorded the same surface as
//! missing. The milestone file therefore asserted a thing and its negation, and
//! nothing noticed.
//!
//! Nothing noticed because the check was *noise*, not because it was absent.
//! Its extractor kept the Org `=verbatim=` delimiters and split the description
//! on a bare `-`, so `=crates/ah-cli/src/…=` was read as the path `=crates/ah`.
//! On `Computer-Use.milestones.org` that yielded **123 errors, none of them
//! true**, and the two genuinely deleted files sat inside that noise
//! indistinguishable from the 121 false alarms — a truncated fragment "does not
//! exist" in exactly the same words as a deleted file. The extractor is fixed
//! in `crates/ah-cli/src/lint/parser.rs`; the same command on the same file now
//! reports 2 errors, both real, and after the corrections, none.
//!
//! # What this test is, and what it deliberately is not
//!
//! It is a gate over the Computer-Use milestone files only. It is *not* a
//! repo-wide gate. The corrected extractor still reports findings in twenty
//! other plans, and those are a *mix*: some are genuinely dangling paths, but
//! several are citation forms this extractor does not yet resolve — an Org
//! `[[file:../../foo.ts][foo.ts]]` link, or `*` / `{a,b}` shorthand standing
//! for a set of real files. Triaging that, and conscripting those plans' owners
//! into this change, both belong elsewhere. [`TRACKED_MILESTONE_FILES`] is the
//! enumerated scope; widening it is a deliberate edit here, and should be
//! preceded by teaching the extractor those forms. Computer-Use itself uses
//! none of them — every one of its entries is a single plain path.
//!
//! # The failure mode this test guards against in itself
//!
//! A gate that only ever asserts "no errors were reported" passes just as
//! happily when nothing was read at all — which is precisely how the broken
//! extractor hid. So [`tracked_files_are_actually_audited`] asserts the audit
//! parsed a substantial number of entries and that they resolve to real repo
//! paths, and [`the_audit_reports_a_path_that_does_not_exist`] drives the
//! predicate over a fixture that cites a deleted file and requires it to go
//! red. Together those two mean this file cannot pass vacuously.

#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};

/// The milestone files this gate covers, relative to the repository root.
///
/// Scope is enumerated rather than globbed on purpose: a glob would silently
/// enrol every plan in the repository the first time someone adds one, and this
/// gate is only funded for Computer-Use. Add a file here when its owner is
/// ready to keep it clean.
const TRACKED_MILESTONE_FILES: &[&str] = &["milestones/Computer-Use/Computer-Use.milestones.org"];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/ah-cli has a workspace root two levels up")
        .to_path_buf()
}

/// No tracked milestone file may cite a Key Source File that does not exist.
///
/// A dangling citation is not cosmetic. A Key Source Files entry is the
/// evidence a reader follows to check a deliverable, so a path that resolves to
/// nothing turns an unverifiable claim into one that merely *looks* cited.
#[test]
fn tracked_milestone_files_have_no_dangling_key_source_paths() {
    let root = repo_root();
    let mut violations: Vec<String> = Vec::new();

    for relative in TRACKED_MILESTONE_FILES {
        let path = root.join(relative);
        assert!(
            path.exists(),
            "tracked milestone file {relative} does not exist; \
             fix the entry in TRACKED_MILESTONE_FILES rather than deleting the gate"
        );

        let errors = ah_cli::lint::key_source_path_errors(&path)
            .unwrap_or_else(|e| panic!("auditing {relative}: {e}"));
        violations.extend(errors.into_iter().map(|error| format!("{relative}: {error}")));
    }

    assert!(
        violations.is_empty(),
        "Key Source Files must cite paths that exist. Either the file moved — in \
         which case correct the citation — or the code it pointed at was deleted, \
         in which case the deliverable it was evidence for needs re-assessing, not \
         a re-pointed path. Dangling citations:\n{}",
        violations.join("\n")
    );
}

/// The audit must actually read the entries it claims to have checked.
///
/// Without this, [`tracked_milestone_files_have_no_dangling_key_source_paths`]
/// would be green if the extractor regressed to returning nothing — the exact
/// shape of the bug that let the two dangling citations survive.
#[test]
fn tracked_files_are_actually_audited() {
    let root = repo_root();

    for relative in TRACKED_MILESTONE_FILES {
        let path = root.join(relative);
        let cited = ah_cli::lint::key_source_paths(&path)
            .unwrap_or_else(|e| panic!("reading Key Source Files of {relative}: {e}"));

        // The Computer-Use plan carried 141 entries when this gate was written.
        // The floor is well under that so ordinary editing does not trip it,
        // but far enough above zero that an extractor returning nothing — or
        // one that drops every quoted entry, as the previous one effectively
        // did — cannot pass.
        assert!(
            cited.len() >= 100,
            "{relative} yielded only {} Key Source Files entries; the extractor \
             is dropping entries, so the dangling-path gate is not auditing what \
             it appears to audit",
            cited.len()
        );

        // A path is only evidence if it is a repository path. The previous
        // extractor emitted `=crates/ah`-shaped fragments, which satisfy
        // "non-empty" while naming nothing.
        for cited_path in &cited {
            assert!(
                !cited_path.is_empty(),
                "{relative} yielded an empty Key Source Files path"
            );
            assert!(
                !cited_path.starts_with('=')
                    && !cited_path.ends_with('=')
                    && !cited_path.starts_with('~')
                    && !cited_path.starts_with('`'),
                "{relative} yielded `{cited_path}`, which still carries Org emphasis \
                 delimiters; the extractor is not stripping them and every such entry \
                 is a false positive"
            );
        }
    }
}

/// The audit goes red on a path that does not exist.
///
/// The positive leg above proves nothing on its own: a predicate that returns
/// an empty vector unconditionally satisfies it. This drives the same predicate
/// over a milestone file citing the file M2.e's `[X]` used to rest on — deleted
/// by commit `d8f2a5e82` — and requires the audit to name it.
#[test]
fn the_audit_reports_a_path_that_does_not_exist() {
    let deleted = "crates/ah-cli/src/use_cmd/desktop/remote_view_cmd.rs";
    assert!(
        !repo_root().join(deleted).exists(),
        "{deleted} exists again; this control needs a different absent path, and \
         M2.e's downgraded deliverable needs re-assessing"
    );

    // The rule resolves cited paths against the repository root it finds by
    // walking up for a `.git`, so the fixture has to live inside the repo for
    // "this path exists / this one does not" to mean anything. It is *not*
    // named `*.milestones.org`: that suffix is the `milestone-lint` hook's
    // `files:` pattern, and an ephemeral file must not look like a plan to
    // anything that enumerates them.
    let scratch = tempfile::tempdir_in(repo_root()).expect("create fixture dir inside the repo");
    let fixture = scratch.path().join("key-source-paths-fixture.org");
    std::fs::write(
        &fixture,
        format!(
            "#+TITLE: Fixture Milestones\n\n\
             * Milestones\n\n\
             ** M0: Fixture\n   :PROPERTIES:\n   :status: completed\n   :END:\n\n\
             *** Key Source Files\n\
             \x20   - =crates/ah-cli/src/lint/parser.rs= — a file that does exist\n\
             \x20   - ={deleted}= — a file that does not\n"
        ),
    )
    .expect("write fixture");

    let errors = ah_cli::lint::key_source_path_errors(&fixture).expect("audit fixture");

    assert_eq!(
        errors.len(),
        1,
        "the audit must report exactly the one absent path and not the present \
         one; got {errors:?}"
    );
    assert!(
        errors[0].contains(deleted),
        "the audit must name the absent path in full, not a truncated fragment \
         of it — a fragment is indistinguishable from a false positive. Got: {}",
        errors[0]
    );
}
