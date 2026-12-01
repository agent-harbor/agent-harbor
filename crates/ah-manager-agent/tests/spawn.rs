// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What every Manager mechanism is handed for one spawn, read from a real
//! workspace root repository (`specs/Manager-Agent.md` § The seed: fixed
//! order, append-only, "how a mechanism gets its seed").
//!
//! Every test builds a git repository in a temporary directory and commits
//! to it with the `git` binary, as an operator's workspace would; nothing is
//! mocked. The properties under test: the seed is the journal's seed as
//! the seed builder renders it; after it come the standing state, the
//! uncommitted work and the event, in that order; and the event leaves out
//! the shared role prompt, which the seed already holds.

use std::path::Path;
use std::process::Command;

use ah_config_types::manager::ManagerContextConfig;
use ah_lib_loader::AhLib;
use ah_manager_agent::seed::{
    FocusedScope, InvalidJournalWindow, JournalWindow, SeedScope, build_seed, render_uncommitted,
};
use ah_manager_agent::seed_source::read_seed_source;
use ah_manager_agent::spawn::{JOURNAL_DUTY, ManagerContextSource, render_event_part};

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

const J: &str = ".ah/manager-journal";
const ROLE: &str = "You are the Manager.";

/// A workspace with Behavior Files, an index, a standing state and one
/// committed entry, and one entry not yet committed.
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "latest"]);
    write(root, "AGENTS.md", "rules\n");
    write(root, ".ah/workspace-index.md", "index\n");
    write(root, &format!("{J}/standing-state.org"), "* state\n");
    write(
        root,
        &format!("{J}/2026/11/2026-11-14T08-00-00Z-a.org"),
        "* a\n",
    );
    commit(root, "base");
    write(
        root,
        &format!("{J}/2026/11/2026-11-14T09-00-00Z-b.org"),
        "* b\n",
    );
    dir
}

fn source(root: &Path, window: JournalWindow) -> ManagerContextSource {
    ManagerContextSource {
        root: root.to_path_buf(),
        context: ManagerContextConfig::default(),
        role_prompt: ROLE.into(),
        window,
    }
}

#[test]
fn a_spawn_carries_the_seed_then_the_standing_state_the_uncommitted_work_and_the_event() {
    let dir = workspace();
    let root = dir.path();
    let window = JournalWindow::default();

    let spawn = source(root, window).spawn(&format!("{ROLE}\n\nDecide.")).unwrap();

    let read = read_seed_source(root, &ManagerContextConfig::default(), ROLE.into()).unwrap();
    assert_eq!(
        spawn.seed,
        build_seed(&read, window),
        "the seed builder's seed"
    );
    assert_eq!(
        spawn.event_part,
        render_event_part(Some("* state\n"), &render_uncommitted(&read), "Decide."),
        "the standing state, the uncommitted work, then the event"
    );
    assert_eq!(
        spawn.prompt(),
        format!("{}{}", spawn.seed.text, spawn.event_part)
    );

    let state = spawn.event_part.find("* state").expect("the standing state");
    let pending = spawn.event_part.find("* b").expect("the uncommitted entry");
    let event = spawn.event_part.find("Decide.").expect("the event");
    assert!(state < pending && pending < event, "{}", spawn.event_part);
    assert!(
        !spawn.seed.text.contains("* b"),
        "uncommitted work stays out of the seed"
    );
    assert!(
        !spawn.event_part.contains(ROLE),
        "the role prompt is in the seed, not again after it: {}",
        spawn.event_part
    );
}

#[test]
fn an_event_that_does_not_start_with_the_role_prompt_is_kept_whole() {
    let dir = workspace();
    // The role prompt elsewhere than at the start, and a start that only
    // looks like it: neither is the assembled prompt's shared prefix.
    for event in [format!("Decide. {ROLE}"), format!("{ROLE} Decide.")] {
        let spawn = source(dir.path(), JournalWindow::default()).spawn(&event).unwrap();
        assert!(
            spawn.event_part.ends_with(&format!("{event}{JOURNAL_DUTY}")),
            "{}",
            spawn.event_part
        );
    }
}

#[test]
fn the_window_reaches_the_seed() {
    let dir = workspace();
    let root = dir.path();
    for n in 0..8 {
        write(
            root,
            &format!("{J}/2026/11/2026-11-14T10-00-0{n}Z-c.org"),
            &format!("* c{n}\n{}\n", "x".repeat(200)),
        );
        commit(root, "c");
    }
    let window = JournalWindow {
        window_tokens: 200,
        retain_tokens: 100,
    };

    let spawn = source(root, window).spawn("Decide.").unwrap();

    assert!(spawn.seed.plan.restarts > 0, "{:?}", spawn.seed.plan);
    let read = read_seed_source(root, &ManagerContextConfig::default(), ROLE.into()).unwrap();
    assert_eq!(spawn.seed, build_seed(&read, window));
}

#[test]
fn without_a_standing_state_there_is_no_standing_state_heading() {
    let dir = workspace();
    let root = dir.path();
    std::fs::remove_file(root.join(format!("{J}/standing-state.org"))).unwrap();

    let spawn = source(root, JournalWindow::default()).spawn("Decide.").unwrap();

    assert_eq!(
        spawn.event_part,
        render_event_part(
            None,
            &render_uncommitted(
                &read_seed_source(root, &ManagerContextConfig::default(), ROLE.into()).unwrap()
            ),
            "Decide."
        )
    );
    assert!(
        !spawn.event_part.contains("# Standing state"),
        "{}",
        spawn.event_part
    );
}

#[test]
fn the_event_part_is_laid_out_in_order() {
    assert_eq!(
        render_event_part(
            Some("* state"),
            "# Uncommitted Manager context\n\nx\n\n",
            "Decide."
        ),
        format!(
            "# Standing state\n\n* state\n\n# Uncommitted Manager context\n\nx\n\nDecide.{JOURNAL_DUTY}"
        )
    );
    assert_eq!(
        render_event_part(None, "", "Decide."),
        format!("Decide.{JOURNAL_DUTY}")
    );
}

#[test]
fn a_standing_state_that_is_not_utf8_does_not_stop_the_spawn() {
    let dir = workspace();
    let root = dir.path();
    std::fs::write(
        root.join(format!("{J}/standing-state.org")),
        b"* state \xff\n",
    )
    .unwrap();

    let spawn = source(root, JournalWindow::default()).spawn("Decide.").unwrap();

    assert!(
        spawn.event_part.starts_with("# Standing state\n\n* state \u{fffd}\n\n"),
        "{}",
        spawn.event_part
    );
}

#[test]
fn a_retain_budget_at_or_above_the_window_is_refused() {
    for retain in [200, 300] {
        assert_eq!(
            JournalWindow::new(200, retain),
            Err(InvalidJournalWindow {
                window_tokens: 200,
                retain_tokens: retain
            })
        );
    }
    assert_eq!(
        JournalWindow::new(200, 199),
        Ok(JournalWindow {
            window_tokens: 200,
            retain_tokens: 199
        })
    );
}

/// A spawn lists the journal entries it holds, committed and uncommitted,
/// and [`ManagerContextSource::entries`] reads the same set from the
/// workspace, so an entry written after the spawn is the one it lacks
/// (`specs/Manager-Agent.md` § Event forks and their lifetime).
#[test]
fn a_spawn_lists_the_entries_it_holds_and_a_later_entry_is_not_among_them() {
    let dir = workspace();
    let root = dir.path();
    let source = source(root, JournalWindow::default());
    let spawn = source.spawn("Decide.").unwrap();
    let held = [
        format!("{J}/2026/11/2026-11-14T08-00-00Z-a.org"),
        format!("{J}/2026/11/2026-11-14T09-00-00Z-b.org"),
    ];
    assert_eq!(
        spawn.entries.iter().cloned().collect::<Vec<_>>(),
        held,
        "the committed entry and the uncommitted one; the standing state is not an entry"
    );
    assert_eq!(source.entries().unwrap(), spawn.entries);

    let later = format!("{J}/2026/11/2026-11-14T10-00-00Z-c.org");
    write(root, &later, "* c\n");
    let now = source.entries().unwrap();
    assert_eq!(
        now.difference(&spawn.entries).cloned().collect::<Vec<_>>(),
        [later]
    );
}

/// A further event for a session that holds the seed is the event's own
/// prompt, without the role prompt, then the journal duty, as the first
/// event's part ends (FM-AREQ25: "Every event's prompt, the first and each
/// later one ...").
#[test]
fn a_later_event_carries_the_journal_duty_and_not_the_role_prompt() {
    let dir = workspace();
    let source = source(dir.path(), JournalWindow::default());
    assert_eq!(
        source.later_event(&format!("{ROLE}\n\nDecide again.")),
        format!("Decide again.{JOURNAL_DUTY}")
    );
    let first = source.spawn(&format!("{ROLE}\n\nDecide.")).unwrap();
    assert!(
        first.event_part.ends_with(JOURNAL_DUTY),
        "{}",
        first.event_part
    );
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

/// § The seed, "What a focused scope admits" (FM2 Spec Changes record 1,
/// approved 2026-11-27): "The same filter applies to the uncommitted entries
/// of part 7". A focused spawn's event part holds its own scope's
/// uncommitted entries and the uncommitted edits, and not another
/// campaign's entry; the spawn still lists every entry it read, so
/// `FM-AREQ25`'s retirement of a fork whose journal moved on is unchanged.
#[test]
fn a_scoped_seed_filters_its_uncommitted_entries_too() {
    let dir = workspace();
    let root = dir.path();
    let auth = format!("{J}/2026/11/2026-11-27T10-00-00Z-auth.org");
    let billing = format!("{J}/2026/11/2026-11-27T10-00-01Z-billing.org");
    write(
        root,
        &auth,
        &entry_text("auth wip", ":SCOPE: campaign\n:CAMPAIGN: auth"),
    );
    write(
        root,
        &billing,
        &entry_text("billing wip", ":SCOPE: campaign\n:CAMPAIGN: billing"),
    );
    write(root, "AGENTS.md", "rules\nwip rule\n");
    let scope = SeedScope::Focused(
        FocusedScope::new("auth", ["api"], &AhLib::embedded())
            .expect("the shipped entry schema resolves and compiles"),
    );
    let source = source(root, JournalWindow::default());

    let spawn = source.spawn_scoped("Decide.", &scope).unwrap();

    let part = &spawn.event_part;
    assert!(part.contains("# Uncommitted Manager context\n\n"), "{part}");
    assert!(
        part.contains(&format!("## {auth}\n\n* auth wip\n")),
        "{part}"
    );
    assert!(
        part.contains("The auth wip entry's second line.\n"),
        "{part}"
    );
    assert!(part.contains("+wip rule"), "the uncommitted edit: {part}");
    // Negative control: another campaign's uncommitted entry is not there.
    assert!(!part.contains("billing"), "{part}");
    // `* b` (workspace()) has no drawer, so the schema refuses it, and an
    // entry the schema refuses is kept in every scope.
    assert!(part.contains("* b\n"), "{part}");
    assert!(spawn.entries.contains(&billing) && spawn.entries.contains(&auth));

    // Vacuity guard: the fleet spawn of the same workspace does hold it.
    let fleet = source.spawn("Decide.").unwrap();
    assert!(
        fleet.event_part.contains("* billing wip\n"),
        "{}",
        fleet.event_part
    );
    assert_eq!(fleet.entries, spawn.entries);
}
