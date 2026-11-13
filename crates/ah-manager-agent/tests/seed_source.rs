// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The seed read from a real workspace root repository
//! (`specs/Manager-Agent.md` § The seed: fixed order, append-only).
//!
//! Every test builds a git repository in a temporary directory and commits
//! to it with the `git` binary, as an operator's workspace would; nothing is
//! mocked. The properties under test are the ones the cached prefix rests
//! on: the journal follows the history's order, not the file names'; an
//! entry is copied as it was added; and as the repository grows, each seed
//! starts with the one before.

use std::path::Path;
use std::process::Command;

use ah_config_types::manager::ManagerContextConfig;
use ah_manager_agent::seed::{DeltaKind, JournalItem, JournalWindow, SeedSource, build_seed};
use ah_manager_agent::seed_source::read_seed_source;

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "user.name=Manager Test",
            "-c",
            "user.email=manager@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn commit(root: &Path, message: &str) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "latest"]);
    dir
}

fn read(root: &Path) -> SeedSource {
    read_seed_source(root, &ManagerContextConfig::default(), "role".into()).unwrap()
}

/// The journal's items as `kind path`, for comparing orders.
fn shape(source: &SeedSource) -> Vec<String> {
    source
        .journal
        .iter()
        .map(|item| match item {
            JournalItem::Entry(file) => format!("entry {}", file.path),
            JournalItem::Delta(delta) => format!("{:?} {}", delta.kind, delta.path),
        })
        .collect()
}

const J: &str = ".ah/manager-journal";

#[test]
fn the_journal_follows_the_history_then_uncommitted_entries_by_name() {
    let dir = repo();
    let root = dir.path();
    write(root, "AGENTS.md", "rules\n");
    write(root, ".ah/workspace-index.md", "index v1\n");
    write(root, &format!("{J}/standing-state.org"), "* state\n");
    write(root, "README.md", "not part of the Manager context\n");
    commit(root, "base");

    // Committed later, though its name sorts first: history order wins.
    write(
        root,
        &format!("{J}/2026/11/2026-11-13T10-00-00Z-b.org"),
        "* b\n",
    );
    write(root, ".ah/workspace-index.md", "index v2\n");
    commit(root, "b, index v2");
    write(
        root,
        &format!("{J}/2026/10/2026-10-01T00-00-00Z-a.org"),
        "* a\n",
    );
    write(root, &format!("{J}/standing-state.org"), "* state v2\n");
    commit(root, "a, pulled late");

    // Uncommitted: two new entries, and edits to a Behavior File (tracked)
    // and a new one (untracked).
    write(
        root,
        &format!("{J}/2026/11/2026-11-13T12-00-00Z-d.org"),
        "* d\n",
    );
    write(
        root,
        &format!("{J}/2026/11/2026-11-13T11-00-00Z-c.org"),
        "* c\n",
    );
    write(root, "AGENTS.md", "rules v2\n");
    write(root, ".ah/manager/new.md", "a new guide\n");

    let source = read(root);
    assert_eq!(
        shape(&source),
        [
            "WorkspaceIndex .ah/workspace-index.md".to_string(),
            "Behavior AGENTS.md".to_string(),
            format!("entry {J}/2026/11/2026-11-13T10-00-00Z-b.org"),
            "WorkspaceIndex .ah/workspace-index.md".to_string(),
            format!("entry {J}/2026/10/2026-10-01T00-00-00Z-a.org"),
            format!("entry {J}/2026/11/2026-11-13T11-00-00Z-c.org"),
            format!("entry {J}/2026/11/2026-11-13T12-00-00Z-d.org"),
            "Behavior AGENTS.md".to_string(),
            "Behavior .ah/manager/new.md".to_string(),
        ],
    );
    // The base is the context before its first edit: here, before it existed.
    assert_eq!(source.base_index, None);
    assert!(
        source.base_behavior.is_empty(),
        "{:?}",
        source.base_behavior
    );
    // The deltas carry their diffs and what a restart folds in.
    let JournalItem::Delta(edit) = &source.journal[3] else {
        panic!("not a delta: {:?}", source.journal[3]);
    };
    assert_eq!(edit.kind, DeltaKind::WorkspaceIndex);
    assert!(
        edit.diff.contains("-index v1") && edit.diff.contains("+index v2"),
        "{}",
        edit.diff
    );
    assert_eq!(edit.after.as_deref(), Some("index v2\n"));
    let JournalItem::Delta(new_file) = &source.journal[8] else {
        panic!("not a delta: {:?}", source.journal[8]);
    };
    assert!(new_file.diff.contains("+a new guide"), "{}", new_file.diff);
    // The standing state and files outside the context are not in the seed.
    let seed = build_seed(&source, JournalWindow::default()).text;
    assert!(
        !seed.contains("state") && !seed.contains("README"),
        "{seed}"
    );
}

#[test]
fn an_entry_is_copied_as_it_was_added() {
    let dir = repo();
    let root = dir.path();
    let entry = format!("{J}/2026/11/2026-11-13T10-00-00Z-a.org");
    write(root, &entry, "* as written\n");
    commit(root, "a");
    // The append-only rule forbids this; it must not rewrite the prefix.
    write(root, &entry, "* edited later\n");
    commit(root, "edit a");
    write(root, &entry, "* edited, uncommitted\n");

    let source = read(root);
    assert_eq!(source.journal.len(), 1, "{:?}", shape(&source));
    let JournalItem::Entry(file) = &source.journal[0] else {
        panic!("not an entry");
    };
    assert_eq!(file.text, "* as written\n");
}

#[test]
fn the_base_is_each_file_as_it_was_before_its_first_edit() {
    let dir = repo();
    let root = dir.path();
    write(root, "AGENTS.md", "rules v1\n");
    write(root, ".ah/manager/a.md", "guide\n");
    write(root, ".ah/workspace-index.md", "index v1\n");
    commit(root, "base");
    // The journal starts with the first commit that touches the context,
    // so the base is what came before it: nothing.
    write(root, "AGENTS.md", "rules v2\n");
    commit(root, "rules v2");

    let source = read(root);
    // Every file's first edit is its creation, so the files reach the seed
    // as deltas until a restart folds them.
    assert_eq!(source.base_index, None);
    assert!(source.base_behavior.is_empty());
    let JournalItem::Delta(second) = source.journal.last().unwrap() else {
        panic!("not a delta");
    };
    assert_eq!(
        (second.path.as_str(), second.after.as_deref()),
        ("AGENTS.md", Some("rules v2\n"))
    );

    // A file no commit has yet is an edit at the end, not part of the base.
    write(root, ".ah/manager/untracked.md", "local guide\n");
    let source = read(root);
    assert_eq!(source.journal.len(), 5, "{:?}", shape(&source));
    assert!(source.base_behavior.is_empty());
    let JournalItem::Delta(new_file) = source.journal.last().unwrap() else {
        panic!("not a delta");
    };
    assert_eq!(new_file.path, ".ah/manager/untracked.md");
}

#[test]
fn as_the_repository_grows_each_seed_starts_with_the_one_before() {
    let dir = repo();
    let root = dir.path();
    write(root, "AGENTS.md", "rules\n");
    write(root, ".ah/workspace-index.md", "index\n");
    commit(root, "base");
    let mut previous = build_seed(&read(root), JournalWindow::default()).text;
    for n in 0..6 {
        let entry = format!("{J}/2026/11/2026-11-13T10-00-0{n}Z-e.org");
        // Written uncommitted first, then committed: the seed only grows.
        write(root, &entry, &format!("* entry {n}\n"));
        let uncommitted = build_seed(&read(root), JournalWindow::default()).text;
        assert!(
            uncommitted.starts_with(&previous),
            "an uncommitted entry broke the prefix"
        );
        commit(root, &format!("entry {n}"));
        let committed = build_seed(&read(root), JournalWindow::default()).text;
        assert_eq!(
            committed, uncommitted,
            "committing an entry changed the seed"
        );
        if n % 2 == 1 {
            write(root, ".ah/workspace-index.md", &format!("index {n}\n"));
            commit(root, &format!("index {n}"));
        }
        let next = build_seed(&read(root), JournalWindow::default()).text;
        assert!(next.starts_with(&previous) && next.len() > previous.len());
        previous = next;
    }
}

#[test]
fn a_repository_without_commits_reads_its_working_tree() {
    let dir = repo();
    let root = dir.path();
    write(root, "AGENTS.md", "rules\n");
    write(
        root,
        &format!("{J}/2026/11/2026-11-13T10-00-00Z-a.org"),
        "* a\n",
    );
    let source = read(root);
    assert_eq!(
        shape(&source),
        [
            format!("entry {J}/2026/11/2026-11-13T10-00-00Z-a.org"),
            "Behavior AGENTS.md".to_string(),
        ]
    );
}
