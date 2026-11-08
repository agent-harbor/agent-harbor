// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Review record behind the Task Details Review Sidebar (FM5).
//!
//! Derives, from a session's changed paths and the before/after text of its
//! spec files, the structure the sidebar and `ah review` print:
//!
//! - **Spec Changes**, whose pinned first block lists every `<NS>-AREQ<n>`
//!   requirement card added, modified or removed (`FM-AREQ29`);
//! - **Wide-Blast-Radius Changes**: edits to `AGENTS.md`, Manager behavior
//!   files, `.ah/autonomy.md` and workspace settings;
//! - the changed files grouped as spec, test, implementation and other.
//!
//! This module runs no git commands and calls no model. The caller supplies
//! the `git diff --name-status` output and the spec file contents, so the
//! derivation stays a pure function that tests can drive directly.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// How a path changed between the session's start and end trees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeStatus {
    Added,
    Modified,
    Deleted,
}

/// Which review tab a changed path belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileCategory {
    Spec,
    Test,
    Implementation,
    Other,
}

/// One path from `git diff --name-status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    pub status: ChangeStatus,
}

/// A changed path with its review category and wide-blast-radius flag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub status: ChangeStatus,
    pub category: FileCategory,
    pub wide_blast_radius: bool,
}

/// Before and after text of one spec file. `None` means the file did not
/// exist on that side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecSnapshot {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Whether an `AREQ` card was added, modified or removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AreqChangeKind {
    Added,
    Modified,
    Removed,
}

/// One `<NS>-AREQ<n>` requirement card that changed, with the file that holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AreqChange {
    pub id: String,
    pub path: String,
    pub change: AreqChangeKind,
}

/// Structured review record for one session or task.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRecord {
    /// Pinned at the top of the Spec Changes tab.
    pub areq_changes: Vec<AreqChange>,
    /// Shown directly below the AREQ changes. Each entry also appears in its
    /// category list below, so the complete record stays whole.
    pub wide_blast_radius: Vec<FileChange>,
    pub spec_files: Vec<FileChange>,
    pub test_files: Vec<FileChange>,
    pub implementation_files: Vec<FileChange>,
    pub other_files: Vec<FileChange>,
}

/// Classify a repository-relative path into its review category.
///
/// Spec files live under a `specs` or `milestones` directory and are
/// Markdown or Org. Test files sit under a test directory or carry a test
/// suffix. Implementation files are source files in a known language.
/// Everything else is `Other`.
pub fn classify(path: &str) -> FileCategory {
    const SPEC_DIRS: &[&str] = &["specs", "milestones"];
    const SPEC_EXTENSIONS: &[&str] = &["md", "org"];
    const TEST_DIRS: &[&str] = &["tests", "test", "__tests__", "e2e-tests"];
    // Matched inside the file name, so `latest_test.rs` and `Card.test.tsx` count.
    const TEST_SUFFIXES: &[&str] = &["_test.", ".test.", ".spec."];
    const CODE_EXTENSIONS: &[&str] = &[
        "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "nim", "py", "go", "java", "kt", "swift",
        "c", "h", "cc", "cpp", "hpp", "sh",
    ];

    let parts = components(path);
    let Some((name, dirs)) = parts.split_last() else {
        return FileCategory::Other;
    };
    let extension = extension(name);

    if dirs.iter().any(|d| SPEC_DIRS.contains(d))
        && extension.is_some_and(|e| SPEC_EXTENSIONS.contains(&e))
    {
        return FileCategory::Spec;
    }
    if dirs.iter().any(|d| TEST_DIRS.contains(d)) || TEST_SUFFIXES.iter().any(|s| name.contains(s))
    {
        return FileCategory::Test;
    }
    if extension.is_some_and(|e| CODE_EXTENSIONS.contains(&e)) {
        return FileCategory::Implementation;
    }
    FileCategory::Other
}

/// Whether a path is a wide-blast-radius behavior file: `AGENTS.md` or
/// `CLAUDE.md` at any depth, `.ah/manager/**`, `.ah/autonomy.md`, or
/// `repro-workspace.toml` (the workspace role definitions).
pub fn is_wide_blast_radius(path: &str) -> bool {
    let parts = components(path);
    let Some((name, dirs)) = parts.split_last() else {
        return false;
    };
    if matches!(*name, "AGENTS.md" | "CLAUDE.md" | "repro-workspace.toml") {
        return true;
    }
    if *name == "autonomy.md" && dirs.last() == Some(&".ah") {
        return true;
    }
    dirs.windows(2).any(|pair| pair[0] == ".ah" && pair[1] == "manager")
}

/// Split a repository-relative path into its non-empty segments.
fn components(path: &str) -> Vec<&str> {
    path.split('/').filter(|part| !part.is_empty() && *part != ".").collect()
}

/// The text after the last dot of a file name, if any.
fn extension(name: &str) -> Option<&str> {
    name.rsplit_once('.').map(|(_, extension)| extension)
}

/// Parse `git diff --name-status` output (tab-separated, one path per field).
///
/// A rename (`R<score>\told\tnew`) becomes a deletion of `old` and an
/// addition of `new`. Blank lines are skipped. A malformed line is an error,
/// not a silent drop.
pub fn parse_name_status(output: &str) -> Result<Vec<ChangedFile>> {
    let mut files = Vec::new();
    for line in output.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let (code, paths) = (fields[0], &fields[1..]);
        if paths.iter().any(|path| path.is_empty()) {
            bail!("malformed name-status line: {line:?}");
        }
        match (code.as_bytes().first(), paths) {
            (Some(b'A'), [path]) => files.push(file(path, ChangeStatus::Added)),
            (Some(b'M' | b'T'), [path]) => files.push(file(path, ChangeStatus::Modified)),
            (Some(b'D'), [path]) => files.push(file(path, ChangeStatus::Deleted)),
            (Some(b'R'), [old, new]) => {
                files.push(file(old, ChangeStatus::Deleted));
                files.push(file(new, ChangeStatus::Added));
            }
            (Some(b'C'), [_, new]) => files.push(file(new, ChangeStatus::Added)),
            _ => bail!("malformed name-status line: {line:?}"),
        }
    }
    Ok(files)
}

fn file(path: &str, status: ChangeStatus) -> ChangedFile {
    ChangedFile {
        path: path.to_string(),
        status,
    }
}

/// Collect the `<NS>-AREQ<n>` requirement cards in a spec file, keyed by id.
///
/// A card starts at a `### <NS>-AREQ<n>` heading and runs to the next
/// heading of any level. Its body is every line in between, joined with `\n`.
/// Headings that are not AREQ cards end the previous card without starting one.
/// If an id appears twice, the first card wins.
pub fn extract_areqs(content: &str) -> BTreeMap<String, String> {
    let mut cards = BTreeMap::new();
    let mut open: Option<(String, Vec<&str>)> = None;
    for line in content.lines() {
        if line.starts_with('#') {
            if let Some((id, body)) = open.take() {
                cards.entry(id).or_insert_with(|| body.join("\n"));
            }
            open = areq_heading_id(line).map(|id| (id, vec![line]));
        } else if let Some((_, body)) = open.as_mut() {
            body.push(line);
        }
    }
    if let Some((id, body)) = open {
        cards.entry(id).or_insert_with(|| body.join("\n"));
    }
    cards
}

/// The AREQ id named by a `### <id>` heading, if the heading names one.
fn areq_heading_id(line: &str) -> Option<String> {
    let rest = line.strip_prefix("### ")?;
    let token = rest.split(|c: char| c == ':' || c.is_whitespace()).next()?;
    is_areq_id(token).then(|| token.to_string())
}

/// `<NS>-AREQ<n>`: an uppercase or digit namespace, the literal `-AREQ`, then digits.
fn is_areq_id(token: &str) -> bool {
    let Some((namespace, number)) = token.split_once("-AREQ") else {
        return false;
    };
    !namespace.is_empty()
        && namespace.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit())
}

/// Diff the AREQ cards of each spec snapshot. A card present only after is
/// `Added`, only before is `Removed`, and on both sides with a different body
/// is `Modified`. Output is ordered by path, then id.
pub fn areq_changes(snapshots: &[SpecSnapshot]) -> Vec<AreqChange> {
    let mut ordered: Vec<&SpecSnapshot> = snapshots.iter().collect();
    ordered.sort_by(|a, b| a.path.cmp(&b.path));

    let mut changes = Vec::new();
    for snapshot in ordered {
        let before = snapshot.before.as_deref().map(extract_areqs).unwrap_or_default();
        let after = snapshot.after.as_deref().map(extract_areqs).unwrap_or_default();
        let ids: BTreeSet<&str> = before.keys().chain(after.keys()).map(String::as_str).collect();
        for id in ids {
            let change = match (before.get(id), after.get(id)) {
                (Some(_), None) => AreqChangeKind::Removed,
                (None, Some(_)) => AreqChangeKind::Added,
                (Some(old), Some(new)) if old != new => AreqChangeKind::Modified,
                _ => continue,
            };
            changes.push(AreqChange {
                id: id.to_string(),
                path: snapshot.path.clone(),
                change,
            });
        }
    }
    changes
}

/// Build the full review record from the changed paths and spec snapshots.
pub fn build_review_record(changed: &[ChangedFile], snapshots: &[SpecSnapshot]) -> ReviewRecord {
    let mut record = ReviewRecord {
        areq_changes: areq_changes(snapshots),
        ..ReviewRecord::default()
    };
    // Sorting first makes every list path-ordered without a sort per list.
    let mut ordered: Vec<&ChangedFile> = changed.iter().collect();
    ordered.sort_by(|a, b| a.path.cmp(&b.path));
    for item in ordered {
        let change = FileChange {
            path: item.path.clone(),
            status: item.status,
            category: classify(&item.path),
            wide_blast_radius: is_wide_blast_radius(&item.path),
        };
        if change.wide_blast_radius {
            record.wide_blast_radius.push(change.clone());
        }
        match change.category {
            FileCategory::Spec => record.spec_files.push(change),
            FileCategory::Test => record.test_files.push(change),
            FileCategory::Implementation => record.implementation_files.push(change),
            FileCategory::Other => record.other_files.push(change),
        }
    }
    record
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, status: ChangeStatus) -> ChangedFile {
        ChangedFile {
            path: path.to_string(),
            status,
        }
    }

    fn snapshot(path: &str, before: Option<&str>, after: Option<&str>) -> SpecSnapshot {
        SpecSnapshot {
            path: path.to_string(),
            before: before.map(str::to_string),
            after: after.map(str::to_string),
        }
    }

    #[test]
    fn classify_routes_specs_tests_implementation_and_other() {
        assert_eq!(classify("specs/Manager-Agent.md"), FileCategory::Spec);
        assert_eq!(
            classify("ah-lib/specs/Milestones-Files.md"),
            FileCategory::Spec
        );
        assert_eq!(
            classify("milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org"),
            FileCategory::Spec
        );
        assert_eq!(
            classify("crates/ah-rest-server/tests/badge_session_git_attribution.rs"),
            FileCategory::Test
        );
        assert_eq!(
            classify("webui/shared/src/components/Thing.test.tsx"),
            FileCategory::Test
        );
        assert_eq!(
            classify("webui/e2e-tests/tests/review-sidebar.spec.ts"),
            FileCategory::Test
        );
        assert_eq!(
            classify("crates/ah-rest-server/src/review_record.rs"),
            FileCategory::Implementation
        );
        assert_eq!(
            classify("webui/shared/src/App.tsx"),
            FileCategory::Implementation
        );
        assert_eq!(classify("README.md"), FileCategory::Other);
        assert_eq!(
            classify("ah-lib/agents/Manager-Agent.md"),
            FileCategory::Other
        );
        assert_eq!(classify("Cargo.lock"), FileCategory::Other);
    }

    #[test]
    fn wide_blast_radius_covers_behavior_files_only() {
        assert!(is_wide_blast_radius("AGENTS.md"));
        assert!(is_wide_blast_radius("agent-harbor/AGENTS.md"));
        assert!(is_wide_blast_radius("webui/CLAUDE.md"));
        assert!(is_wide_blast_radius(".ah/autonomy.md"));
        assert!(is_wide_blast_radius(".ah/manager/Heartbeat-Decision.md"));
        assert!(is_wide_blast_radius("repro-workspace.toml"));
        assert!(!is_wide_blast_radius("specs/Manager-Agent.md"));
        assert!(!is_wide_blast_radius(".ah/host-memory/box.md"));
        assert!(!is_wide_blast_radius("crates/ah/src/AGENTS_notes.rs"));
    }

    #[test]
    fn parse_name_status_reads_each_status_and_renames() {
        let output = "M\tspecs/a.md\nA\tcrates/x.rs\nD\told.rs\nR090\tb.md\tc.md\n\n";
        assert_eq!(
            parse_name_status(output).unwrap(),
            vec![
                file("specs/a.md", ChangeStatus::Modified),
                file("crates/x.rs", ChangeStatus::Added),
                file("old.rs", ChangeStatus::Deleted),
                file("b.md", ChangeStatus::Deleted),
                file("c.md", ChangeStatus::Added),
            ]
        );
    }

    #[test]
    fn parse_name_status_rejects_malformed_lines() {
        assert!(parse_name_status("X\tfoo.md\n").is_err());
        assert!(parse_name_status("M\n").is_err());
        assert!(parse_name_status("R090\tonly-old.md\n").is_err());
    }

    #[test]
    fn extract_areqs_keys_cards_by_id_and_ignores_other_headings() {
        let content = "# Spec\n\
            ### FM-AREQ1: First requirement\n\
            The first body.\n\
            ## Section\n\
            Prose that belongs to no card.\n\
            ### FM-AREQ2: Second\n\
            Second body.\n\
            ### Not a requirement\n\
            Also no card.\n";
        let cards = extract_areqs(content);
        assert_eq!(cards.len(), 2);
        assert_eq!(
            cards["FM-AREQ1"],
            "### FM-AREQ1: First requirement\nThe first body."
        );
        assert_eq!(cards["FM-AREQ2"], "### FM-AREQ2: Second\nSecond body.");
        assert!(extract_areqs("### Plain heading\nbody\n").is_empty());
    }

    #[test]
    fn extract_areqs_rejects_malformed_ids() {
        // An id needs an uppercase namespace, `-AREQ`, and digits.
        let content = "### fm-AREQ1: lower\nx\n### FM-AREQ: no number\ny\n### FM-AREQx: text\nz\n";
        assert!(extract_areqs(content).is_empty());
    }

    #[test]
    fn areq_changes_report_added_modified_and_removed_cards() {
        let before =
            "### FM-AREQ1: Keep\nsame\n### FM-AREQ2: Edit\nold\n### FM-AREQ3: Drop\ngone\n";
        let after = "### FM-AREQ1: Keep\nsame\n### FM-AREQ2: Edit\nnew\n### FM-AREQ4: New\nfresh\n";
        let changes = areq_changes(&[snapshot(
            "specs/Manager-Agent.md",
            Some(before),
            Some(after),
        )]);
        assert_eq!(
            changes,
            vec![
                AreqChange {
                    id: "FM-AREQ2".into(),
                    path: "specs/Manager-Agent.md".into(),
                    change: AreqChangeKind::Modified,
                },
                AreqChange {
                    id: "FM-AREQ3".into(),
                    path: "specs/Manager-Agent.md".into(),
                    change: AreqChangeKind::Removed,
                },
                AreqChange {
                    id: "FM-AREQ4".into(),
                    path: "specs/Manager-Agent.md".into(),
                    change: AreqChangeKind::Added,
                },
            ]
        );
    }

    #[test]
    fn prose_edits_outside_areq_cards_are_not_areq_changes() {
        // Negative control: rewording prose must not appear in the AREQ block.
        // The card ends at the `## Intro` heading, so the prose below it is outside.
        let before = "### FM-AREQ1: Keep\nbody\n## Intro\nIntro old.\n";
        let after = "### FM-AREQ1: Keep\nbody\n## Intro\nIntro new.\n";
        let snapshots = [snapshot(
            "specs/Manager-Agent.md",
            Some(before),
            Some(after),
        )];
        assert!(areq_changes(&snapshots).is_empty());
    }

    #[test]
    fn new_and_deleted_spec_files_change_every_card_they_hold() {
        let card = "### FM-AREQ9: Only\nbody\n";
        let snapshots = [
            snapshot("specs/New.md", None, Some(card)),
            snapshot("specs/Gone.md", Some(card), None),
        ];
        let changes = areq_changes(&snapshots);
        assert_eq!(
            changes,
            vec![
                AreqChange {
                    id: "FM-AREQ9".into(),
                    path: "specs/Gone.md".into(),
                    change: AreqChangeKind::Removed,
                },
                AreqChange {
                    id: "FM-AREQ9".into(),
                    path: "specs/New.md".into(),
                    change: AreqChangeKind::Added,
                },
            ]
        );
    }

    #[test]
    fn build_review_record_groups_files_and_lists_wide_changes_too() {
        let changed = [
            file("specs/Manager-Agent.md", ChangeStatus::Modified),
            file(
                "crates/ah-rest-server/tests/review_record.rs",
                ChangeStatus::Added,
            ),
            file(
                "crates/ah-rest-server/src/review_record.rs",
                ChangeStatus::Added,
            ),
            file("AGENTS.md", ChangeStatus::Modified),
            file("README.md", ChangeStatus::Modified),
        ];
        let before = "### FM-AREQ1: Card\nold\n";
        let after = "### FM-AREQ1: Card\nnew\n";
        let record = build_review_record(
            &changed,
            &[snapshot(
                "specs/Manager-Agent.md",
                Some(before),
                Some(after),
            )],
        );

        assert_eq!(record.areq_changes.len(), 1);
        assert_eq!(record.areq_changes[0].change, AreqChangeKind::Modified);
        assert_eq!(
            record.wide_blast_radius,
            vec![FileChange {
                path: "AGENTS.md".into(),
                status: ChangeStatus::Modified,
                category: FileCategory::Other,
                wide_blast_radius: true,
            }]
        );
        assert_eq!(record.spec_files.len(), 1);
        assert_eq!(record.test_files.len(), 1);
        assert_eq!(record.implementation_files.len(), 1);
        assert_eq!(record.other_files.len(), 2);
        assert!(record.other_files.iter().any(|f| f.path == "AGENTS.md" && f.wide_blast_radius));
    }

    #[test]
    fn build_review_record_is_empty_for_no_changes() {
        assert_eq!(build_review_record(&[], &[]), ReviewRecord::default());
    }
}
