// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The seed's order, its append-only growth and the rolling restart
//! (`specs/Manager-Agent.md` § The seed, § Zero-Compaction Rolling Session
//! Restart). Pure functions over in-memory inputs; reading them from a
//! repository is tested in `tests/seed_source.rs`.

use super::*;

fn file(path: &str, text: &str) -> SeedFile {
    SeedFile {
        path: path.to_string(),
        text: text.to_string(),
    }
}

fn entry(n: usize, bytes: usize) -> JournalItem {
    JournalItem::Entry(file(
        &format!(".ah/manager-journal/2026/11/entry-{n:03}.org"),
        &"x".repeat(bytes),
    ))
}

fn delta(kind: DeltaKind, path: &str, diff: &str, after: Option<&str>) -> JournalItem {
    JournalItem::Delta(Delta {
        kind,
        path: path.to_string(),
        diff: diff.to_string(),
        after: after.map(str::to_string),
    })
}

fn source(journal: Vec<JournalItem>) -> SeedSource {
    SeedSource {
        role_prompt: "role".into(),
        behavior_paths: vec!["AGENTS.md".into(), ".ah/manager".into()],
        workspace_index_path: ".ah/workspace-index.md".into(),
        base_index: Some("index v1".into()),
        base_behavior: vec![
            file(".ah/manager/a.md", "guide"),
            file("AGENTS.md", "rules"),
        ],
        journal,
        uncommitted: Vec::new(),
    }
}

fn window(window_tokens: usize, retain_tokens: usize) -> JournalWindow {
    JournalWindow {
        window_tokens,
        retain_tokens,
    }
}

/// Every part in `order` occurs in `seed`, each after the one before.
fn assert_in_order(seed: &str, order: &[&str]) {
    let mut from = 0;
    for part in order {
        let at = seed[from..]
            .find(part)
            .unwrap_or_else(|| panic!("{part:?} after byte {from} in:\n{seed}"));
        from += at + part.len();
    }
}

#[test]
fn the_seed_is_in_the_fixed_order() {
    let seed = build_seed(
        &source(vec![
            entry(1, 4),
            delta(
                DeltaKind::WorkspaceIndex,
                ".ah/workspace-index.md",
                "+line",
                Some("index v2"),
            ),
            delta(DeltaKind::Behavior, "AGENTS.md", "+rule", Some("rules v2")),
            entry(2, 4),
        ]),
        JournalWindow::default(),
    );
    assert_in_order(
        &seed.text,
        &[
            "# Manager role",
            "role",
            "# Manager behavior files",
            // By manager-behavior-paths, not by path.
            "## AGENTS.md\n\nrules\n",
            "## .ah/manager/a.md",
            "# Workspace index",
            "## .ah/workspace-index.md\n\nindex v1\n",
            "# Manager journal",
            "## .ah/manager-journal/2026/11/entry-001.org",
            "## [WORKSPACE-INDEX-DELTA] .ah/workspace-index.md\n\n+line\n",
            "## [MANAGER-BEHAVIOR-DELTA] AGENTS.md\n\n+rule\n",
            "## .ah/manager-journal/2026/11/entry-002.org",
        ],
    );
    // Not folded yet: the edits are only in the journal part.
    assert!(!seed.text.contains("index v2") && !seed.text.contains("rules v2"));
}

#[test]
fn appending_an_item_changes_no_byte_before_it() {
    let mut journal: Vec<JournalItem> = Vec::new();
    let mut previous = build_seed(&source(journal.clone()), JournalWindow::default()).text;
    for n in 0..5 {
        journal.push(entry(n, 10 + n));
        // A file without a trailing newline must not let the next item
        // join its last line.
        journal.push(delta(
            DeltaKind::Behavior,
            "AGENTS.md",
            "+no newline",
            Some("x"),
        ));
        let next = build_seed(&source(journal.clone()), JournalWindow::default()).text;
        assert!(
            next.starts_with(&previous) && next.len() > previous.len(),
            "the seed after {n} appends is not an extension of the one before"
        );
        previous = next;
    }
}

#[test]
fn rendering_is_deterministic() {
    let journal = vec![entry(1, 7), entry(2, 9)];
    assert_eq!(
        build_seed(&source(journal.clone()), JournalWindow::default()),
        build_seed(&source(journal), JournalWindow::default())
    );
}

#[test]
fn within_the_window_nothing_moves() {
    let journal: Vec<JournalItem> = (0..5).map(|n| entry(n, 400)).collect();
    assert_eq!(
        plan_journal(&journal, window(1_000, 500)),
        JournalPlan::default()
    );
}

#[test]
fn crossing_the_window_restarts_from_what_the_retain_budget_holds() {
    let window = window(1_000, 500);
    let journal: Vec<JournalItem> = (0..40).map(|n| entry(n, 400)).collect();
    let sizes: Vec<usize> = journal.iter().map(item_bytes).collect();
    let per = sizes[0];
    let mut last = JournalPlan::default();
    for len in 1..=journal.len() {
        let plan = plan_journal(&journal[..len], window);
        let held_bytes: usize = sizes[plan.baseline..len].iter().sum();
        let held = bytes_to_tokens(held_bytes);
        assert!(
            held <= window.window_tokens,
            "{held} tokens held past the window"
        );
        assert!(
            plan.baseline >= last.baseline,
            "the baseline moved back at {len}"
        );
        if plan.restarts != last.restarts {
            assert_eq!(plan.restarts, last.restarts + 1, "two restarts in one item");
            assert_eq!(plan.fold_point, len, "a restart folds through its item");
            assert!(held <= window.retain_tokens, "a restart kept {held} tokens");
            assert!(
                bytes_to_tokens(held_bytes + per) > window.retain_tokens,
                "a restart dropped an entry the retain budget had room for"
            );
        } else {
            assert_eq!(plan, last, "the plan moved without a restart at {len}");
        }
        last = plan;
    }
    assert!(
        last.restarts > 1,
        "40 entries of {per} tokens restart more than once"
    );
}

#[test]
fn between_restarts_each_seed_extends_the_previous_one() {
    let window = window(1_000, 500);
    let journal: Vec<JournalItem> = (0..30)
        .flat_map(|n| {
            [
                entry(n, 300),
                delta(
                    DeltaKind::WorkspaceIndex,
                    ".ah/workspace-index.md",
                    "+l",
                    Some("i"),
                ),
            ]
        })
        .collect();
    let mut previous: Option<Seed> = None;
    let (mut extensions, mut restarts) = (0, 0);
    for len in 1..=journal.len() {
        let seed = build_seed(&source(journal[..len].to_vec()), window);
        if let Some(last) = &previous {
            if last.plan.restarts == seed.plan.restarts {
                assert!(
                    seed.text.starts_with(&last.text),
                    "no restart, yet the prefix broke"
                );
                extensions += 1;
            } else {
                assert!(
                    !seed.text.starts_with(&last.text),
                    "a restart kept the old prefix"
                );
                restarts += 1;
            }
        }
        previous = Some(seed);
    }
    assert!(extensions > 0 && restarts > 0);
}

#[test]
fn a_restart_folds_the_deltas_and_keeps_only_entries_before_its_item() {
    // Each entry renders to 13 tokens or so; the window holds three items.
    let journal = vec![
        entry(0, 20),
        delta(
            DeltaKind::WorkspaceIndex,
            ".ah/workspace-index.md",
            "+v2",
            Some("index v2"),
        ),
        entry(1, 20),
        delta(
            DeltaKind::Behavior,
            ".ah/manager/b.md",
            "+new",
            Some("new guide"),
        ),
        entry(2, 20),
        delta(DeltaKind::Behavior, "AGENTS.md", "+after", Some("rules v3")),
    ];
    let sizes: Vec<usize> = journal.iter().map(item_bytes).collect();
    let window = window(
        bytes_to_tokens(sizes[..4].iter().sum()),
        bytes_to_tokens(sizes[2] + sizes[4]),
    );
    let seed = build_seed(&source(journal), window);
    assert_eq!(
        seed.plan,
        JournalPlan {
            fold_point: 5,
            baseline: 2,
            restarts: 1
        }
    );
    // The folded parts are as they were at the fold point.
    assert_in_order(
        &seed.text,
        &[
            "## AGENTS.md\n\nrules\n",
            "## .ah/manager/a.md\n\nguide\n",
            "## .ah/manager/b.md\n\nnew guide\n",
            "## .ah/workspace-index.md\n\nindex v2\n",
            "# Manager journal\n\n## .ah/manager-journal/2026/11/entry-001.org",
            "## .ah/manager-journal/2026/11/entry-002.org",
            // After the fold point, deltas are items again.
            "## [MANAGER-BEHAVIOR-DELTA] AGENTS.md\n\n+after\n",
        ],
    );
    assert!(
        !seed.text.contains("entry-000"),
        "an entry before the baseline stayed"
    );
    assert!(
        !seed.text.contains("+v2") && !seed.text.contains("+new"),
        "a folded delta stayed"
    );
}

#[test]
fn a_deleted_behavior_file_leaves_the_seed_at_the_fold() {
    let journal = vec![
        delta(DeltaKind::Behavior, ".ah/manager/a.md", "-guide", None),
        entry(0, 4_000),
    ];
    let seed = build_seed(&source(journal), window(100, 50));
    assert_eq!(seed.plan.fold_point, 2);
    assert!(!seed.text.contains(".ah/manager/a.md"), "{}", seed.text);
}

#[test]
fn an_entry_larger_than_the_retain_budget_leaves_with_the_restart() {
    let journal = vec![entry(0, 40), entry(1, 40), entry(2, 1_000)];
    let plan = plan_journal(&journal, window(100, 50));
    assert_eq!(
        plan,
        JournalPlan {
            fold_point: 3,
            baseline: 3,
            restarts: 1
        }
    );
    assert!(plan.journal_part(&journal).is_empty());
}

#[test]
fn edits_before_the_first_entry_are_folded_from_the_start() {
    let journal = vec![
        delta(
            DeltaKind::WorkspaceIndex,
            ".ah/workspace-index.md",
            "+created",
            Some("index v2"),
        ),
        delta(
            DeltaKind::Behavior,
            ".ah/manager/b.md",
            "+created",
            Some("new guide"),
        ),
        entry(0, 4),
        delta(DeltaKind::Behavior, "AGENTS.md", "+later", Some("rules v2")),
    ];
    let seed = build_seed(&source(journal), JournalWindow::default());
    assert_eq!(
        seed.plan,
        JournalPlan {
            fold_point: 2,
            baseline: 2,
            restarts: 0
        }
    );
    assert_in_order(
        &seed.text,
        &[
            "## AGENTS.md\n\nrules\n",
            "## .ah/manager/b.md\n\nnew guide\n",
            "## .ah/workspace-index.md\n\nindex v2\n",
            "# Manager journal\n\n## .ah/manager-journal/2026/11/entry-000.org",
            "## [MANAGER-BEHAVIOR-DELTA] AGENTS.md\n\n+later\n",
        ],
    );
    assert!(!seed.text.contains("+created"), "{}", seed.text);
    // With no entry at all, every edit is folded and the journal part is
    // empty.
    let only_edits = vec![delta(
        DeltaKind::Behavior,
        "AGENTS.md",
        "+x",
        Some("rules v2"),
    )];
    let plan = plan_journal(&only_edits, JournalWindow::default());
    assert_eq!((plan.fold_point, plan.baseline), (1, 1));
}

#[test]
fn an_empty_journal_has_its_baseline_at_the_start() {
    assert_eq!(
        plan_journal(&[], JournalWindow::default()),
        JournalPlan::default()
    );
}

#[test]
fn behavior_files_rank_by_the_configured_path_that_covers_them() {
    let paths = vec!["AGENTS.md".to_string(), ".ah/manager/".to_string()];
    assert_eq!(behavior_rank(&paths, "AGENTS.md"), 0);
    assert_eq!(behavior_rank(&paths, ".ah/manager/x/y.md"), 1);
    // A sibling whose name only starts with a configured directory's.
    assert_eq!(behavior_rank(&paths, ".ah/manager-old/z.md"), 2);
}

#[test]
fn the_window_is_measured_over_the_part_not_per_item() {
    // Four items of 4k+1 rendered bytes each: 16k+4 bytes, 4k+1 tokens.
    // Rounding each item up first would count 4k+4 and restart.
    let journal: Vec<JournalItem> = (0..4)
        .map(|n| {
            let pad = (5 - item_bytes(&entry(n, 0)) % 4) % 4;
            entry(n, pad)
        })
        .collect();
    assert!(journal.iter().all(|item| item_bytes(item) % 4 == 1));
    let total: usize = journal.iter().map(item_bytes).sum();
    let plan = plan_journal(&journal, window(bytes_to_tokens(total), 1));
    assert_eq!(plan.restarts, 0, "{total} bytes in {} items", journal.len());
}

#[test]
fn uncommitted_work_is_rendered_apart_from_the_seed() {
    let mut with = source(vec![entry(1, 4)]);
    with.uncommitted = vec![
        entry(2, 4),
        delta(DeltaKind::Behavior, "AGENTS.md", "+wip", Some("rules v2")),
    ];
    let without = source(vec![entry(1, 4)]);
    assert_eq!(
        build_seed(&with, JournalWindow::default()),
        build_seed(&without, JournalWindow::default())
    );
    assert_in_order(
        &render_uncommitted(&with),
        &[
            "# Uncommitted Manager context\n\n",
            "## .ah/manager-journal/2026/11/entry-002.org",
            "## [MANAGER-BEHAVIOR-DELTA] AGENTS.md\n\n+wip\n",
        ],
    );
    assert_eq!(render_uncommitted(&without), "");
}

#[test]
fn tokens_are_estimated_from_bytes() {
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("abcde"), 2);
}

/// A mechanism that feeds a baseline item by item (the proxy-fed baseline)
/// sends the start and then each item: together they must be the seed, byte
/// for byte, and each item exactly what the seed renders for it, across a
/// restart that keeps entries and folds deltas.
#[test]
fn the_start_and_the_journal_items_are_the_seed() {
    let journal = vec![
        entry(0, 20),
        delta(
            DeltaKind::WorkspaceIndex,
            ".ah/workspace-index.md",
            "+v2",
            Some("index v2"),
        ),
        entry(1, 20),
        delta(
            DeltaKind::Behavior,
            ".ah/manager/b.md",
            "+new",
            Some("new guide"),
        ),
        entry(2, 20),
        delta(DeltaKind::Behavior, "AGENTS.md", "+after", Some("rules v3")),
    ];
    let sizes: Vec<usize> = journal.iter().map(item_bytes).collect();
    let window = window(
        bytes_to_tokens(sizes[..4].iter().sum()),
        bytes_to_tokens(sizes[2] + sizes[4]),
    );
    let source = source(journal);
    let seed = build_seed(&source, window);
    assert!(seed.start().ends_with("# Manager journal\n\n"));
    assert!(!seed.start().contains("entry-"));
    let items: Vec<&str> = seed.journal_items().collect();
    let expected: Vec<String> = seed
        .plan
        .journal_part(&source.journal)
        .into_iter()
        .map(|item| {
            let mut rendered = String::new();
            render_item(&mut rendered, item);
            rendered
        })
        .collect();
    assert_eq!(items, expected);
    assert_eq!(
        items.len(),
        3,
        "entry 1, entry 2 and the delta after the fold"
    );
    assert_eq!(format!("{}{}", seed.start(), items.concat()), seed.text);
}

#[test]
fn an_empty_journal_part_is_all_start() {
    let seed = build_seed(&source(Vec::new()), JournalWindow::default());
    assert_eq!(seed.start(), seed.text);
    assert_eq!(seed.journal_items().count(), 0);
}
