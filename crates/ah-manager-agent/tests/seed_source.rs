// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The seed read from a real workspace root repository
//! (`specs/Manager-Agent.md` § The seed: fixed order, append-only).
//!
//! Every test builds a git repository in a temporary directory and commits
//! to it with the `git` binary, as an operator's workspace would; nothing is
//! mocked. The properties under test are the ones the cached prefix rests
//! on: the journal follows the first-parent history's order, not the file
//! names'; an entry is copied as it was added; uncommitted work stays out of
//! the seed; nothing the host's git settings change reaches it; and as the
//! repository grows, each seed starts with the one before.

use std::path::Path;
use std::process::Command;

use ah_config_types::manager::ManagerContextConfig;
use ah_lib_loader::AhLib;
use ah_manager_agent::seed::{
    DeltaKind, FocusedScope, JournalItem, JournalWindow, SeedScope, SeedSource, build_scoped_seed,
    build_seed, render_uncommitted,
};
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
    shape_of(&source.journal)
}

/// `items` as `kind path`.
fn shape_of(items: &[JournalItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| match item {
            JournalItem::Entry(file) => format!("entry {}", file.path),
            JournalItem::Delta(delta) => format!("{:?} {}", delta.kind, delta.path),
        })
        .collect()
}

const J: &str = ".ah/manager-journal";

#[test]
fn the_journal_follows_the_history_and_uncommitted_work_stays_apart() {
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
        ],
    );
    assert_eq!(
        shape_of(&source.uncommitted),
        [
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
    let JournalItem::Delta(new_file) = &source.uncommitted[3] else {
        panic!("not a delta: {:?}", source.uncommitted[3]);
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

    // A file no commit has yet is uncommitted work, not part of the base.
    write(root, ".ah/manager/untracked.md", "local guide\n");
    let source = read(root);
    assert_eq!(source.journal.len(), 4, "{:?}", shape(&source));
    assert!(source.base_behavior.is_empty());
    assert_eq!(
        shape_of(&source.uncommitted),
        ["Behavior .ah/manager/untracked.md"]
    );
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
        // Written uncommitted first, with an index edit beside it: the seed
        // does not move until they are committed, then it only grows.
        write(root, &entry, &format!("* entry {n}\n"));
        if n % 2 == 1 {
            write(root, ".ah/workspace-index.md", &format!("index {n}\n"));
        }
        let source = read(root);
        assert_eq!(
            build_seed(&source, JournalWindow::default()).text,
            previous,
            "uncommitted work moved the seed"
        );
        assert!(render_uncommitted(&source).contains(&format!("* entry {n}")));
        if n % 2 == 1 {
            // The index edited again before the commit: still outside.
            write(
                root,
                ".ah/workspace-index.md",
                &format!("index {n} again\n"),
            );
            assert_eq!(
                build_seed(&read(root), JournalWindow::default()).text,
                previous
            );
        }
        commit(root, &format!("entry {n}"));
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
    assert!(source.journal.is_empty());
    assert_eq!(
        shape_of(&source.uncommitted),
        [
            format!("entry {J}/2026/11/2026-11-13T10-00-00Z-a.org"),
            "Behavior AGENTS.md".to_string(),
        ]
    );
}

#[test]
fn a_merge_is_one_change_against_its_first_parent() {
    let dir = repo();
    let root = dir.path();
    write(
        root,
        ".ah/workspace-index.md",
        "one\ntwo\nthree\nfour\nfive\nsix\n",
    );
    write(
        root,
        &format!("{J}/2026/11/2026-11-13T09-00-00Z-base.org"),
        "* base\n",
    );
    commit(root, "base");
    git(root, &["checkout", "-q", "-b", "side"]);
    write(
        root,
        ".ah/workspace-index.md",
        "one\ntwo\nthree\nfour\nfive\nSIX\n",
    );
    write(
        root,
        &format!("{J}/2026/11/2026-11-13T10-00-00Z-side.org"),
        "* side\n",
    );
    commit(root, "side");
    git(root, &["checkout", "-q", "latest"]);
    write(
        root,
        ".ah/workspace-index.md",
        "ONE\ntwo\nthree\nfour\nfive\nsix\n",
    );
    write(
        root,
        &format!("{J}/2026/11/2026-11-13T11-00-00Z-main.org"),
        "* main\n",
    );
    commit(root, "main");
    git(root, &["merge", "-q", "--no-edit", "side"]);

    let source = read(root);
    // The side branch's commit is not walked; the merge brings its entry
    // and its index edit, after the first parent's own.
    assert_eq!(
        shape(&source),
        [
            format!("entry {J}/2026/11/2026-11-13T09-00-00Z-base.org"),
            "WorkspaceIndex .ah/workspace-index.md".to_string(),
            format!("entry {J}/2026/11/2026-11-13T11-00-00Z-main.org"),
            "WorkspaceIndex .ah/workspace-index.md".to_string(),
            format!("entry {J}/2026/11/2026-11-13T10-00-00Z-side.org"),
            "WorkspaceIndex .ah/workspace-index.md".to_string(),
        ],
    );
    let JournalItem::Delta(merge) = source.journal.last().unwrap() else {
        panic!("not a delta");
    };
    assert_eq!(
        merge.after.as_deref(),
        Some("ONE\ntwo\nthree\nfour\nfive\nSIX\n"),
        "the merged index"
    );
    assert!(
        merge.diff.contains("-six") && merge.diff.contains("+SIX") && !merge.diff.contains("+ONE"),
        "{}",
        merge.diff
    );
}

#[test]
fn the_hosts_diff_settings_do_not_reach_the_seed() {
    let read_with = |settings: &[(&str, &str)]| {
        let dir = repo();
        let root = dir.path();
        for (key, value) in settings {
            git(root, &["config", key, value]);
        }
        write(root, "AGENTS.md", "rules\n");
        commit(root, "base");
        write(root, "AGENTS.md", "rules v2\n");
        commit(root, "rules v2");
        write(root, "AGENTS.md", "rules v3\n");
        write(root, ".ah/manager/new.md", "a new guide\n");
        let source = read(root);
        (
            build_seed(&source, JournalWindow::default()).text,
            render_uncommitted(&source),
        )
    };
    let plain = read_with(&[]);
    let configured = read_with(&[
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("color.ui", "always"),
        ("diff.context", "0"),
        ("diff.external", "false"),
    ]);
    assert_eq!(plain, configured);
    assert!(plain.1.contains("+++ b/AGENTS.md"), "{}", plain.1);
}

#[test]
fn configured_paths_are_literal() {
    let dir = repo();
    let root = dir.path();
    write(root, "g[u]ide.md", "bracketed\n");
    write(root, "guide.md", "plain\n");
    commit(root, "base");
    let config = ManagerContextConfig {
        manager_behavior_paths: vec!["g[u]ide.md".into()],
        ..ManagerContextConfig::default()
    };
    let source = read_seed_source(root, &config, "role".into()).unwrap();
    assert_eq!(shape(&source), ["Behavior g[u]ide.md"]);
    let JournalItem::Delta(delta) = &source.journal[0] else {
        panic!("not a delta");
    };
    assert!(!delta.diff.contains("plain"), "{}", delta.diff);
}

#[test]
fn nothing_under_the_journal_directory_is_a_behavior_file() {
    let dir = repo();
    let root = dir.path();
    write(root, ".ah/notes.md", "a guide\n");
    write(root, &format!("{J}/standing-state.org"), "* state\n");
    write(
        root,
        &format!("{J}/2026/11/2026-11-13T10-00-00Z-a.org"),
        "* a\n",
    );
    commit(root, "base");
    write(root, &format!("{J}/standing-state.org"), "* state v2\n");
    let config = ManagerContextConfig {
        manager_behavior_paths: vec![".ah".into()],
        ..ManagerContextConfig::default()
    };
    let source = read_seed_source(root, &config, "role".into()).unwrap();
    assert_eq!(
        shape(&source),
        [
            format!("entry {J}/2026/11/2026-11-13T10-00-00Z-a.org"),
            "Behavior .ah/notes.md".to_string(),
        ]
    );
    assert!(source.uncommitted.is_empty(), "{:?}", source.uncommitted);
}

#[test]
fn a_new_file_staged_then_deleted_is_not_uncommitted_work() {
    let dir = repo();
    let root = dir.path();
    write(root, "AGENTS.md", "rules\n");
    commit(root, "base");
    write(root, ".ah/manager/gone.md", "briefly\n");
    git(root, &["add", ".ah/manager/gone.md"]);
    std::fs::remove_file(root.join(".ah/manager/gone.md")).unwrap();
    assert!(read(root).uncommitted.is_empty());
}

/// A journal entry the shipped schema accepts, with `drawer` as its drawer's
/// lines before `:REFS:`.
fn entry_text(name: &str, drawer: &str) -> String {
    format!(
        "* {name}\n:PROPERTIES:\n{drawer}\n:REFS: specs/Manager-Agent.md#fm-areq23\n:END:\n\
         The {name} entry's first line, at agent-harbor@0123456.\n\
         The {name} entry's second line.\n"
    )
}

/// `FM-AREQ23`, § The seed, "Scoped seeds": as the repository grows, a
/// focused scope's seed read from its history starts with the one before,
/// and an entry of another campaign leaves it as it was. The scope classifies
/// entries with the shipped entry schema, through the real `ah-lib-loader`.
#[test]
fn a_scoped_seed_from_history_grows_only_with_its_own_entries() {
    let dir = repo();
    let root = dir.path();
    write(root, "AGENTS.md", "rules\n");
    write(root, ".ah/workspace-index.md", "index\n");
    commit(root, "base");

    let auth = SeedScope::Focused(
        FocusedScope::new("auth", ["api"], &AhLib::embedded())
            .expect("the shipped entry schema resolves and compiles"),
    );
    let seeds = |scope: &SeedScope| {
        build_scoped_seed(&read(root), JournalWindow::default(), scope)
            .expect("the scope classifies")
            .text
    };
    let mut previous_auth = seeds(&auth);
    let mut previous_fleet = seeds(&SeedScope::Fleet);
    let commits = [
        ("fleet", ":SCOPE: fleet"),
        ("auth", ":SCOPE: campaign\n:CAMPAIGN: auth"),
        ("billing", ":SCOPE: campaign\n:CAMPAIGN: billing"),
        ("auth", ":SCOPE: campaign\n:CAMPAIGN: auth"),
        ("billing", ":SCOPE: campaign\n:CAMPAIGN: billing"),
        ("fleet", ":SCOPE: fleet"),
    ];
    let mut unchanged = 0;
    for (n, (name, drawer)) in commits.into_iter().enumerate() {
        write(
            root,
            &format!("{J}/2026/11/2026-11-27T10-00-0{n}Z-{name}.org"),
            &entry_text(&format!("{name} {n}"), drawer),
        );
        commit(root, &format!("{name} {n}"));

        let auth_seed = seeds(&auth);
        if name == "billing" {
            assert_eq!(
                auth_seed, previous_auth,
                "the billing commit {n} moved the auth seed"
            );
            unchanged += 1;
        } else {
            assert!(
                auth_seed.starts_with(&previous_auth) && auth_seed.len() > previous_auth.len(),
                "the auth seed after commit {n} ({name}) does not extend the one before"
            );
            assert!(auth_seed.contains(&format!("* {name} {n}\n")));
        }
        assert!(!auth_seed.contains("billing"), "{auth_seed}");
        previous_auth = auth_seed;

        // Negative control: the fleet scope's seed grows at every commit,
        // billing's included.
        let fleet_seed = seeds(&SeedScope::Fleet);
        assert!(
            fleet_seed.starts_with(&previous_fleet) && fleet_seed.len() > previous_fleet.len(),
            "the fleet seed after commit {n} ({name}) does not extend the one before"
        );
        assert_eq!(
            fleet_seed,
            build_seed(&read(root), JournalWindow::default()).text
        );
        previous_fleet = fleet_seed;
    }
    assert_eq!(unchanged, 2, "both billing commits were checked");
}

/// `git` lists a commit's paths, and `git status` its changes, by name:
/// `.ah/manager/a.md`, `.ah/workspace-index.md`, `AGENTS.md`. The seed does
/// not take that order: a commit's edits reach it as the index's, then the
/// Behavior Files' by `manager-behavior-paths` (`AGENTS.md` before
/// `.ah/manager`) and path, and uncommitted edits in the same order.
#[test]
fn edits_follow_the_seed_order_not_the_file_names() {
    let dir = repo();
    let root = dir.path();
    write(root, ".ah/manager/b.md", "guide b\n");
    write(root, ".ah/manager/a.md", "guide a\n");
    write(root, ".ah/workspace-index.md", "index v1\n");
    write(root, "AGENTS.md", "rules v1\n");
    commit(root, "base");
    write(root, ".ah/manager/a.md", "guide a v2\n");
    write(root, ".ah/workspace-index.md", "index v2\n");
    write(root, "AGENTS.md", "rules v2\n");

    let source = read(root);
    assert_eq!(
        shape(&source),
        [
            "WorkspaceIndex .ah/workspace-index.md",
            "Behavior AGENTS.md",
            "Behavior .ah/manager/a.md",
            "Behavior .ah/manager/b.md",
        ],
    );
    assert_eq!(
        shape_of(&source.uncommitted),
        [
            "WorkspaceIndex .ah/workspace-index.md",
            "Behavior AGENTS.md",
            "Behavior .ah/manager/a.md",
        ],
    );
}
