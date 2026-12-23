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

/// Split `<NS>-REQ<n>` or `<NS>-AREQ<n>` into `(namespace, number)`.
fn split_req_key(token: &str) -> Option<(&str, u64)> {
    let (namespace, number) = token.split_once("-REQ").or_else(|| token.split_once("-AREQ"))?;
    let valid_ns = !namespace.is_empty()
        && namespace.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    let valid_num = !number.is_empty() && number.chars().all(|c| c.is_ascii_digit());
    (valid_ns && valid_num)
        .then(|| number.parse().ok())
        .flatten()
        .map(|n| (namespace, n))
}

fn is_areq_id(token: &str) -> bool {
    split_req_key(token).is_some()
}

fn normalize_heading_id(card_text: &str, id: &str, canonical_id: &str) -> String {
    if id == canonical_id {
        return card_text.to_string();
    }
    match card_text.strip_prefix("### ") {
        Some(rest) if rest.starts_with(id) => format!("### {canonical_id}{}", &rest[id.len()..]),
        _ => card_text.to_string(),
    }
}

#[derive(Default)]
struct CardSnapshots<'a> {
    before: Option<(&'a str, &'a str)>,
    after: Option<(&'a str, &'a str)>,
}

/// Diff the requirement cards of each spec snapshot, reconciling `(namespace, number)`
/// across `-AREQ` -> `-REQ` identifier renames. Output is ordered by path, then id.
pub fn areq_changes(snapshots: &[SpecSnapshot]) -> Vec<AreqChange> {
    let mut ordered: Vec<&SpecSnapshot> = snapshots.iter().collect();
    ordered.sort_by(|a, b| a.path.cmp(&b.path));

    let mut changes = Vec::new();
    for snapshot in ordered {
        let before = snapshot.before.as_deref().map(extract_areqs).unwrap_or_default();
        let after = snapshot.after.as_deref().map(extract_areqs).unwrap_or_default();

        let mut by_key: BTreeMap<(String, u64), CardSnapshots<'_>> = BTreeMap::new();
        for (id, body) in &before {
            if let Some((ns, num)) = split_req_key(id) {
                by_key.entry((ns.to_string(), num)).or_default().before =
                    Some((id.as_str(), body.as_str()));
            }
        }
        for (id, body) in &after {
            if let Some((ns, num)) = split_req_key(id) {
                by_key.entry((ns.to_string(), num)).or_default().after =
                    Some((id.as_str(), body.as_str()));
            }
        }

        let mut file_changes: Vec<AreqChange> = Vec::new();
        for (_, pair) in by_key {
            match (pair.before, pair.after) {
                (Some((b_id, _)), None) => file_changes.push(AreqChange {
                    id: b_id.to_string(),
                    path: snapshot.path.clone(),
                    change: AreqChangeKind::Removed,
                }),
                (None, Some((a_id, _))) => file_changes.push(AreqChange {
                    id: a_id.to_string(),
                    path: snapshot.path.clone(),
                    change: AreqChangeKind::Added,
                }),
                (Some((b_id, b_body)), Some((a_id, a_body))) => {
                    if normalize_heading_id(b_body, b_id, a_id) != a_body {
                        file_changes.push(AreqChange {
                            id: a_id.to_string(),
                            path: snapshot.path.clone(),
                            change: AreqChangeKind::Modified,
                        });
                    }
                }
                (None, None) => {}
            }
        }
        file_changes.sort_by(|x, y| x.id.cmp(&y.id));
        changes.extend(file_changes);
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

// ---------------------------------------------------------------------------
// Scopes of the changes sidebar (Task-Details-Review-Sidebar.md RS-AREQ10,
// RS-AREQ14). The record above is unchanged and keeps its snake_case fields;
// the fields these types add at the top level are camelCase
// (`~/ah/ux-ledger-api.md`: agent-upgrades, 2026-11-18).
// ---------------------------------------------------------------------------

/// Key of the "Unattributed" milestone group: commits whose subject cites no known milestone.
pub const UNATTRIBUTED_KEY: &str = "unattributed";

/// One commit of a branch with the paths (and spec before/after text) it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitChange {
    pub sha: String,
    pub subject: String,
    pub changed: Vec<ChangedFile>,
    pub snapshots: Vec<SpecSnapshot>,
}

/// A milestone of the milestones files the branch changes (`FM16`, its title).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MilestoneRef {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchStage {
    Working,
    WaitingForReview,
    Landing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupKind {
    Milestone,
    Commit,
}

/// One milestone or commit with the record restricted to its files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeGroup {
    /// Milestone id (`FM16`), commit sha, or [`UNATTRIBUTED_KEY`].
    pub key: String,
    /// Milestone title or commit subject.
    pub label: String,
    pub kind: GroupKind,
    pub record: ReviewRecord,
}

/// What the session registry knows about a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchMeta {
    pub repo: String,
    pub branch: String,
    pub session_id: Option<String>,
    pub session_alias: Option<String>,
    pub stage: BranchStage,
}

/// One branch's changes, grouped both ways (the client picks one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchChanges {
    pub repo: String,
    pub branch: String,
    pub session_id: Option<String>,
    pub session_alias: Option<String>,
    pub stage: BranchStage,
    /// The net change of the branch.
    pub record: ReviewRecord,
    pub by_milestone: Vec<ChangeGroup>,
    pub by_commit: Vec<ChangeGroup>,
}

/// `GET /api/v1/manager/changes`: every active branch the Manager created.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagerChanges {
    pub branches: Vec<BranchChanges>,
}

/// An open feedback or approval request of a scope (RS-AREQ12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NeedsYouItem {
    pub id: String,
    pub kind: String,
    pub session_id: String,
    pub session_alias: Option<String>,
    pub title: String,
    pub question: Option<String>,
    pub since: String,
}

/// `GET /api/v1/changes/needs-you`: empty until Inbox Prioritization M16
/// (`session_wait_state`) is on `agents`; the strip is never a list of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeedsYouResponse {
    pub items: Vec<NeedsYouItem>,
}

/// The net status of a path changed first as `first` and last as `last` across commits
/// (`None`: it was created and removed again, so nothing changed).
fn net_status(first: ChangeStatus, last: ChangeStatus) -> Option<ChangeStatus> {
    use ChangeStatus::{Added, Deleted, Modified};
    match (first, last) {
        (Added, Deleted) => None,
        (Added, _) => Some(Added),
        (Deleted, Added) => Some(Modified),
        (_, Deleted) => Some(Deleted),
        _ => Some(Modified),
    }
}

/// The distinct changed paths of several commits (oldest first), each with its net status.
pub fn build_changed_union(commits: &[CommitChange]) -> Vec<ChangedFile> {
    let mut by_path: BTreeMap<&str, (ChangeStatus, ChangeStatus)> = BTreeMap::new();
    for commit in commits {
        for item in &commit.changed {
            by_path
                .entry(item.path.as_str())
                .and_modify(|(_, last)| *last = item.status)
                .or_insert((item.status, item.status));
        }
    }
    by_path
        .into_iter()
        .filter_map(|(path, (first, last))| {
            net_status(first, last).map(|status| ChangedFile {
                path: path.to_string(),
                status,
            })
        })
        .collect()
}

/// Spec snapshots across commits (oldest first): the first `before` and the last `after` of
/// each path. For a milestone group whose commits are not adjacent this also folds in edits
/// of the commits between them; the per-commit groups are exact.
fn merge_snapshots(commits: &[&CommitChange]) -> Vec<SpecSnapshot> {
    let mut merged: BTreeMap<&str, SpecSnapshot> = BTreeMap::new();
    for commit in commits {
        for snap in &commit.snapshots {
            merged
                .entry(snap.path.as_str())
                .and_modify(|m| m.after = snap.after.clone())
                .or_insert_with(|| snap.clone());
        }
    }
    merged.into_values().collect()
}

fn record_of(commits: &[&CommitChange]) -> ReviewRecord {
    let owned: Vec<CommitChange> = commits.iter().map(|c| (*c).clone()).collect();
    build_review_record(&build_changed_union(&owned), &merge_snapshots(commits))
}

/// Whether `subject` cites the milestone `id` as a whole token (`FM16:`, `(FM16)`,
/// `FM15 and FM16`), so `FM1` never matches `FM16`.
fn cites_milestone(subject: &str, id: &str) -> bool {
    // Ids may carry a workflow prefix and a dot (`RS-M2`, `FM.16`), so only characters
    // outside `[A-Za-z0-9.-]` separate tokens; a sentence-ending `.` or `-` is trimmed.
    subject
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
        .any(|token| token.trim_end_matches(['.', '-']) == id)
}

/// Group one branch's changes per commit and per milestone (RS-AREQ10).
///
/// `net_changed`/`net_snapshots` are the branch's net change against its base. A
/// commit belongs to every known milestone its subject cites; commits citing none go
/// to a last [`UNATTRIBUTED_KEY`] group. Milestone order follows `milestones` (the
/// milestones file's order). No git command runs here.
pub fn group_branch_changes(
    meta: BranchMeta,
    net_changed: &[ChangedFile],
    net_snapshots: &[SpecSnapshot],
    commits: &[CommitChange],
    milestones: &[MilestoneRef],
) -> BranchChanges {
    let by_commit = commits
        .iter()
        .map(|c| ChangeGroup {
            key: c.sha.clone(),
            label: c.subject.clone(),
            kind: GroupKind::Commit,
            record: record_of(&[c]),
        })
        .collect();

    // Ids are unique within one milestones file only; the first of a duplicate wins.
    let mut seen_ids = BTreeSet::new();
    let milestones: Vec<&MilestoneRef> =
        milestones.iter().filter(|m| seen_ids.insert(m.id.as_str())).collect();
    let mut by_milestone = Vec::new();
    for milestone in &milestones {
        let cited: Vec<&CommitChange> =
            commits.iter().filter(|c| cites_milestone(&c.subject, &milestone.id)).collect();
        if !cited.is_empty() {
            by_milestone.push(ChangeGroup {
                key: milestone.id.clone(),
                label: milestone.title.clone(),
                kind: GroupKind::Milestone,
                record: record_of(&cited),
            });
        }
    }
    let unassigned: Vec<&CommitChange> = commits
        .iter()
        .filter(|c| !milestones.iter().any(|m| cites_milestone(&c.subject, &m.id)))
        .collect();
    if !unassigned.is_empty() {
        by_milestone.push(ChangeGroup {
            key: UNATTRIBUTED_KEY.to_string(),
            label: "Unattributed".to_string(),
            kind: GroupKind::Milestone,
            record: record_of(&unassigned),
        });
    }

    BranchChanges {
        repo: meta.repo,
        branch: meta.branch,
        session_id: meta.session_id,
        session_alias: meta.session_alias,
        stage: meta.stage,
        record: build_review_record(net_changed, net_snapshots),
        by_milestone,
        by_commit,
    }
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

    fn commit(sha: &str, subject: &str, paths: &[(&str, ChangeStatus)]) -> CommitChange {
        CommitChange {
            sha: sha.to_string(),
            subject: subject.to_string(),
            changed: paths.iter().map(|(p, s)| file(p, *s)).collect(),
            snapshots: Vec::new(),
        }
    }

    fn branch_meta() -> BranchMeta {
        BranchMeta {
            repo: "agent-harbor".to_string(),
            branch: "ux-changes".to_string(),
            session_id: Some("s-1".to_string()),
            session_alias: Some("ux-changes".to_string()),
            stage: BranchStage::Working,
        }
    }

    fn milestones() -> Vec<MilestoneRef> {
        vec![
            MilestoneRef {
                id: "FM16".to_string(),
                title: "The changes sidebar".to_string(),
            },
            MilestoneRef {
                id: "FM15".to_string(),
                title: "The AREQ ledger".to_string(),
            },
        ]
    }

    #[test]
    fn branch_changes_group_per_commit_in_order() {
        let commits = vec![
            commit(
                "aaa1111",
                "feat: tabs",
                &[("webui/a.tsx", ChangeStatus::Added)],
            ),
            commit(
                "bbb2222",
                "docs: spec",
                &[("specs/X.md", ChangeStatus::Modified)],
            ),
        ];
        let net = build_changed_union(&commits);
        let branch = group_branch_changes(branch_meta(), &net, &[], &commits, &milestones());
        let keys: Vec<&str> = branch.by_commit.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(keys, ["aaa1111", "bbb2222"]);
        assert_eq!(branch.by_commit[0].label, "feat: tabs");
        assert_eq!(branch.by_commit[0].kind, GroupKind::Commit);
        assert_eq!(branch.by_commit[1].record.spec_files.len(), 1);
        // the branch record is the net change
        assert_eq!(branch.record.spec_files.len(), 1);
        assert_eq!(
            branch.record.other_files.len() + branch.record.implementation_files.len(),
            1
        );
    }

    #[test]
    fn branch_changes_group_per_milestone_from_commit_subjects() {
        let commits = vec![
            commit("a1", "FM16: tabs", &[("webui/a.tsx", ChangeStatus::Added)]),
            commit(
                "b2",
                "fix(FM16): grouping",
                &[("webui/a.tsx", ChangeStatus::Modified)],
            ),
            commit(
                "c3",
                "FM15 and FM16: shared types",
                &[("webui/t.ts", ChangeStatus::Added)],
            ),
            commit(
                "d4",
                "chore: tidy",
                &[("README.md", ChangeStatus::Modified)],
            ),
        ];
        let net = build_changed_union(&commits);
        let branch = group_branch_changes(branch_meta(), &net, &[], &commits, &milestones());
        let by: Vec<(&str, usize)> = branch
            .by_milestone
            .iter()
            .map(|g| {
                let r = &g.record;
                (
                    g.key.as_str(),
                    r.spec_files.len()
                        + r.test_files.len()
                        + r.implementation_files.len()
                        + r.other_files.len(),
                )
            })
            .collect();
        // milestone order follows the milestones file; a path changed twice counts once; the
        // commit tied to no milestone sits last
        assert_eq!(by, [("FM16", 2), ("FM15", 1), (UNATTRIBUTED_KEY, 1)]);
        assert_eq!(branch.by_milestone[0].label, "The changes sidebar");
        assert!(branch.by_milestone.iter().all(|g| g.kind != GroupKind::Commit));
    }

    #[test]
    fn a_branch_with_no_milestone_citations_has_one_unassigned_group_and_none_when_empty() {
        let commits = vec![commit("a1", "chore", &[("x.rs", ChangeStatus::Added)])];
        let net = build_changed_union(&commits);
        let branch = group_branch_changes(branch_meta(), &net, &[], &commits, &milestones());
        assert_eq!(branch.by_milestone.len(), 1);
        assert_eq!(branch.by_milestone[0].key, UNATTRIBUTED_KEY);
        let empty = group_branch_changes(branch_meta(), &[], &[], &[], &milestones());
        assert!(empty.by_milestone.is_empty() && empty.by_commit.is_empty());
    }

    #[test]
    fn new_top_level_fields_are_camel_case_and_shipped_record_fields_stay_snake_case() {
        let commits = vec![commit(
            "a1",
            "FM16: x",
            &[("specs/X.md", ChangeStatus::Added)],
        )];
        let net = build_changed_union(&commits);
        let mut meta = branch_meta();
        meta.stage = BranchStage::WaitingForReview;
        let json = serde_json::to_value(group_branch_changes(
            meta,
            &net,
            &[],
            &commits,
            &milestones(),
        ))
        .unwrap();
        assert_eq!(json["sessionId"], "s-1");
        assert_eq!(json["sessionAlias"], "ux-changes");
        assert_eq!(json["stage"], "waiting_for_review");
        assert!(json["byMilestone"].is_array() && json["byCommit"].is_array());
        assert!(json["record"]["spec_files"].is_array());
        assert!(json["record"]["wide_blast_radius"].is_array());
        assert_eq!(json["byMilestone"][0]["kind"], "milestone");
    }

    #[test]
    fn needs_you_is_an_empty_list_until_the_wait_state_lands() {
        let json = serde_json::to_value(NeedsYouResponse::default()).unwrap();
        assert_eq!(json, serde_json::json!({ "items": [] }));
    }

    #[test]
    fn milestone_ids_with_prefixes_and_dots_match_whole_tokens_only() {
        assert!(cites_milestone("RS-M2: wire parser", "RS-M2"));
        assert!(cites_milestone("fix (FM.16): x", "FM.16"));
        assert!(cites_milestone("FM16.", "FM16"), "a sentence-ending dot");
        assert!(
            !cites_milestone("RS-M2: wire parser", "M2"),
            "a prefix is not the id"
        );
        assert!(!cites_milestone("FM16: x", "FM1"));
        assert!(!cites_milestone("FM16-ish", "FM16"), "a longer id");
    }

    #[test]
    fn duplicate_milestone_ids_make_one_group() {
        let commits = vec![commit("a1", "FM5: x", &[("a.rs", ChangeStatus::Added)])];
        let dup = vec![
            MilestoneRef {
                id: "FM5".into(),
                title: "first".into(),
            },
            MilestoneRef {
                id: "FM5".into(),
                title: "second".into(),
            },
        ];
        let net = build_changed_union(&commits);
        let branch = group_branch_changes(branch_meta(), &net, &[], &commits, &dup);
        assert_eq!(branch.by_milestone.len(), 1);
        assert_eq!(branch.by_milestone[0].label, "first");
    }

    #[test]
    fn a_group_shows_the_net_status_of_a_path_changed_by_several_commits() {
        let status_of = |steps: &[ChangeStatus]| {
            let commits: Vec<CommitChange> = steps
                .iter()
                .enumerate()
                .map(|(n, st)| commit(&format!("c{n}"), "x", &[("f.rs", *st)]))
                .collect();
            build_changed_union(&commits).first().map(|f| f.status)
        };
        use ChangeStatus::{Added, Deleted, Modified};
        assert_eq!(status_of(&[Added, Modified]), Some(Added));
        assert_eq!(
            status_of(&[Added, Deleted]),
            None,
            "created then removed: no net change"
        );
        assert_eq!(status_of(&[Deleted, Added]), Some(Modified));
        assert_eq!(status_of(&[Modified, Modified]), Some(Modified));
        assert_eq!(status_of(&[Modified, Deleted]), Some(Deleted));
    }

    #[test]
    fn cross_form_rename_reconciles_by_namespace_and_number_without_collision() {
        let snaps = vec![SpecSnapshot {
            path: "specs/Auth.md".into(),
            before: Some(
                "### AUTH-AREQ1: Same card\n\nUnchanged.\n\n### AUTH-AREQ2: Edited card\n\nOld.\n\n### AUTH-AREQ3: Removed\n\nGone.\n"
                    .into(),
            ),
            after: Some(
                "### AUTH-REQ1: Same card\n\nUnchanged.\n\n### AUTH-REQ2: Edited card\n\nNew.\n\n### AUTH-REQ4: Added\n\nFresh.\n"
                    .into(),
            ),
        }];
        let diff = areq_changes(&snaps);
        assert_eq!(
            diff,
            vec![
                AreqChange {
                    id: "AUTH-AREQ3".into(),
                    path: "specs/Auth.md".into(),
                    change: AreqChangeKind::Removed,
                },
                AreqChange {
                    id: "AUTH-REQ2".into(),
                    path: "specs/Auth.md".into(),
                    change: AreqChangeKind::Modified,
                },
                AreqChange {
                    id: "AUTH-REQ4".into(),
                    path: "specs/Auth.md".into(),
                    change: AreqChangeKind::Added,
                },
            ]
        );
    }
}
