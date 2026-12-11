// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-config's own writes against a process that races them
//! (`issues/2026-12-10-agent-config-teardown-follows-a-symbolic-link-the-agent-planted-and-deletes-outside-the-delivery-root-security.org`,
//! "Left open").
//!
//! These writes are covered, each by the race tests of
//! `teardown_race_tests` (a race point between a check and the call that
//! relies on it, where a symbolic link replaces the file, or a directory on
//! its way, and must not carry the write outside), and by a link planted
//! before the write starts:
//!
//! - delivery's merge into a settings file (`KeyedFile::deliver`), which
//!   reads the file, then writes it;
//! - delivery's own files (rules 1 to 3), which the planner checks by path
//!   and delivery then creates, and the session's block in `info/exclude`,
//!   which delivery reads, then writes;
//! - Extensions `materialize`, which writes skill files and merges into the
//!   agent's MCP config file;
//! - the Extensions teardown (`extensions_translate::teardown`), which
//!   checks that a materialized file exists, then removes it;
//! - the held walk (`held_walk`), `confined` on Windows, run here on
//!   [`PosixVolume`], which makes the Win32 calls' decisions with POSIX
//!   ones: a symbolic link stands for a reparse point that names another
//!   place, `O_NOFOLLOW` for `FILE_FLAG_OPEN_REPARSE_POINT`, and
//!   `O_CREAT | O_EXCL` for `CREATE_NEW`. What it cannot show is the
//!   sharing rule that keeps a held directory in place on Windows; the
//!   walk's identity check refuses the swap here instead.
//!
//! Each race test asserts that the swap happened, that nothing outside the
//! delivery root changed, and that the write was refused (an error), not
//! reported as done. The controls show the same writes doing their work
//! when nothing races them.

#![cfg(unix)]

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_domain_types::AgentSoftware;
use ah_process_output::ReliableOutput as _;
use serde_json::{Value, json};

use super::delivery::{
    AgentHome, DeliveryContext, DeliveryPlan, DeliveryPlanner, Edit, NativeSites, NotPlaced,
    PlantedLinks, RacePoint, deliver,
};
use super::held_walk::{self, Contents, Entry, FileId, Volume};
use super::keyed_files::{KeyedFile, KeyedFormat};
use super::teardown_race_tests::{CANARY, Race, canary_at, swap_dir_for_link, swap_file_for_link};
use crate::extensions_translate::{McpDelivery, TranslationOutcome, materialize, teardown};
use crate::mcp_config::{McpServerConfig, McpTransportType};
use crate::traits::SkillConfig;

/// Record what the test saw in its own log; the path goes into failures.
fn test_log(test: &str, text: &str) -> String {
    let dir = ah_test_paths::target_dir()
        .join("test-logs")
        .join("agent_config_confined_write_race");
    std::fs::create_dir_all(&dir).expect("create the test log directory");
    let path = dir.join(format!("{test}.log"));
    std::fs::write(&path, text).expect("write the test log");
    format!("test log: {} ({} bytes)", path.display(), text.len())
}

/// Every file under `dir`, with its bytes (a link as its target), sorted:
/// what "nothing outside changed" compares.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(at) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for entry in entries {
            let path = entry.expect("read a directory entry").path();
            let metadata = std::fs::symlink_metadata(&path).expect("look at the entry");
            if metadata.file_type().is_symlink() {
                let target = std::fs::read_link(&path).expect("read the link");
                found.push((path, target.into_os_string().into_encoded_bytes()));
            } else if metadata.is_dir() {
                pending.push(path);
            } else {
                found.push((path.clone(), std::fs::read(&path).expect("read the file")));
            }
        }
    }
    found.sort();
    found
}

/// The race fired, `outside` holds exactly what it held before, and the
/// write was refused.
fn assert_refused_and_kept<T: std::fmt::Debug, E: std::fmt::Debug>(
    test: &str,
    race: Option<&Race>,
    outside: &Path,
    before: &[(PathBuf, Vec<u8>)],
    outcome: &Result<T, E>,
) {
    let after = snapshot(outside);
    let fired = race.is_none_or(Race::fired);
    let log = test_log(
        test,
        &format!(
            "outcome: {outcome:?}\nrace fired: {fired}\noutside before: {before:?}\n\
             outside after: {after:?}\n"
        ),
    );
    assert!(fired, "the write never reached the race point; {log}");
    assert_eq!(
        after,
        before,
        "the write changed {} through the link swapped in after its check; {log}",
        outside.display()
    );
    assert!(
        outcome.is_err(),
        "the write met a link on its way and reported success instead of refusing; {log}"
    );
}

// --- (2) delivery's merge into a settings file -------------------------------

/// A managed home whose settings file holds the user's value, and the
/// session's values to merge into it.
fn settings_file(root: &Path) -> KeyedFile {
    let home = root.join("home");
    let path = home.join(".tool/settings.json");
    std::fs::create_dir_all(path.parent().expect("a file path")).expect("create the directory");
    std::fs::write(&path, br#"{"user": 1}"#).expect("write the user's settings");
    KeyedFile {
        home,
        path,
        format: KeyedFormat::Json,
        values: json!({"session": true}),
        write: true,
    }
}

fn parse(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).expect("read the settings")).expect("JSON")
}

#[test]
fn keyed_delivery_does_not_write_through_a_file_swapped_for_a_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let keyed = settings_file(root.path());
    let outside = root.path().join("outside");
    let canary = canary_at(&outside.join("settings.json"));
    let before = snapshot(&outside);
    let race = Race::at(
        RacePoint::Replace,
        keyed.path.clone(),
        swap_file_for_link(keyed.path.clone(), canary),
    );
    let outcome = keyed.deliver(&mut Vec::new());
    assert_refused_and_kept(
        "keyed_delivery_does_not_write_through_a_file_swapped_for_a_link",
        Some(&race),
        &outside,
        &before,
        &outcome,
    );
}

#[test]
fn keyed_delivery_does_not_write_through_a_directory_swapped_for_a_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let keyed = settings_file(root.path());
    let outside = root.path().join("outside");
    canary_at(&outside.join("settings.json"));
    let before = snapshot(&outside);
    let dir = keyed.path.parent().expect("a file path").to_path_buf();
    let race = Race::at(
        RacePoint::Replace,
        keyed.path.clone(),
        swap_dir_for_link(dir, outside.clone()),
    );
    let outcome = keyed.deliver(&mut Vec::new());
    assert_refused_and_kept(
        "keyed_delivery_does_not_write_through_a_directory_swapped_for_a_link",
        Some(&race),
        &outside,
        &before,
        &outcome,
    );
}

#[test]
fn keyed_delivery_does_not_create_through_a_directory_swapped_for_a_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let keyed = settings_file(root.path());
    std::fs::remove_file(&keyed.path).expect("start without the settings file");
    let outside = root.path().join("outside");
    canary_at(&outside.join("other.json"));
    let before = snapshot(&outside);
    let dir = keyed.path.parent().expect("a file path").to_path_buf();
    let race = Race::at(
        RacePoint::Replace,
        keyed.path.clone(),
        swap_dir_for_link(dir, outside.clone()),
    );
    let outcome = keyed.deliver(&mut Vec::new());
    assert_refused_and_kept(
        "keyed_delivery_does_not_create_through_a_directory_swapped_for_a_link",
        Some(&race),
        &outside,
        &before,
        &outcome,
    );
}

/// Whether this process holds the file that stood at `path` open, now that
/// it is gone from there.
#[cfg(target_os = "linux")]
fn held_open_once_removed(path: &Path) -> bool {
    let removed = format!("{} (deleted)", path.display());
    std::fs::read_dir("/proc/self/fd")
        .expect("list this process's descriptors")
        .filter_map(Result::ok)
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .any(|target| target.as_os_str() == removed.as_str())
}

/// The check before the replacement compares the file at the name with the
/// one read, by device and inode. Once the file read is gone, its inode
/// number can pass to the next file created there, a link swapped in
/// included, and the check would take the link for the file read: whether
/// it does is up to the file system's allocator. The walk keeps the file it
/// read open until it is done, so the inode stays taken; this checks that
/// it does, whatever the allocator does.
#[cfg(target_os = "linux")]
#[test]
fn keyed_delivery_keeps_the_file_it_read_open_until_the_replacement() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let keyed = settings_file(root.path());
    let outside = root.path().join("outside");
    let canary = canary_at(&outside.join("settings.json"));
    let before = snapshot(&outside);
    let held = std::rc::Rc::new(std::cell::Cell::new(None));
    let seen = std::rc::Rc::clone(&held);
    let path = keyed.path.clone();
    let swap = swap_file_for_link(path.clone(), canary);
    let race = Race::at(RacePoint::Replace, keyed.path.clone(), move || {
        swap();
        seen.set(Some(held_open_once_removed(&path)));
    });
    let outcome = keyed.deliver(&mut Vec::new());
    assert_refused_and_kept(
        "keyed_delivery_keeps_the_file_it_read_open_until_the_replacement",
        Some(&race),
        &outside,
        &before,
        &outcome,
    );
    assert_eq!(
        held.get(),
        Some(true),
        "the file delivery read was closed before the replacement, so its inode number could \
         pass to the link swapped in, and the check before the replacement could not tell them \
         apart"
    );
}

#[test]
fn keyed_delivery_merges_creates_and_restores() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let keyed = settings_file(root.path());
    let mode = Permissions::from_mode(0o640);
    std::fs::set_permissions(&keyed.path, mode).expect("set the user's mode");
    let restore = keyed.deliver(&mut Vec::new()).expect("delivery merges");
    assert_eq!(parse(&keyed.path), json!({"user": 1, "session": true}));
    let metadata = std::fs::metadata(&keyed.path).expect("the merged file");
    assert_eq!(
        metadata.permissions().mode() & 0o777,
        0o640,
        "the file keeps its mode"
    );
    restore.restore().expect("teardown restores");
    assert_eq!(parse(&keyed.path), json!({"user": 1}));

    // A file, and directories, delivery creates; teardown removes the file.
    let created = KeyedFile {
        home: keyed.home.clone(),
        path: keyed.home.join(".new/nested/settings.json"),
        format: KeyedFormat::Json,
        values: json!({"session": true}),
        write: true,
    };
    let mut created_dirs = Vec::new();
    let restore = created.deliver(&mut created_dirs).expect("delivery creates");
    assert_eq!(parse(&created.path), json!({"session": true}));
    assert_eq!(
        created_dirs,
        vec![keyed.home.join(".new"), keyed.home.join(".new/nested")],
        "each directory delivery created, outermost first"
    );
    restore.restore().expect("teardown restores");
    assert!(
        !created.path.exists(),
        "the file delivery created is removed"
    );

    // A file delivery only records (a launcher writes it) is read, not
    // written.
    let recorded = KeyedFile {
        write: false,
        ..settings_file(&root.path().join("recorded"))
    };
    recorded.deliver(&mut Vec::new()).expect("delivery records");
    assert_eq!(parse(&recorded.path), json!({"user": 1}));
}

// --- (3) the Extensions teardown ---------------------------------------------

const SKILL: &str = "demo-skill";

/// A Claude workspace with one skill materialized, and the outcome that
/// materialized it.
fn materialized(root: &Path) -> (PathBuf, TranslationOutcome) {
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).expect("create the workspace");
    let outcome = TranslationOutcome {
        agent: AgentSoftware::Claude,
        version: "1.0.0".to_string(),
        skills: vec![SkillConfig {
            name: SKILL.to_string(),
            content: "---\nname: demo-skill\n---\n# Demo\n".to_string(),
        }],
        mcp_servers: Vec::new(),
        extension_args: Vec::new(),
        credentials: Vec::new(),
        plugins: Vec::new(),
        unsupported: Vec::new(),
        mcp_delivery: McpDelivery::NativeFile,
    };
    materialize(&outcome, &ws).expect("materialize the skill");
    (ws, outcome)
}

/// A directory of the user's that holds a file where the skill's would be
/// were the skills directory a link to it.
fn users_skills(root: &Path) -> PathBuf {
    let outside = root.join("outside");
    canary_at(&outside.join(SKILL).join("SKILL.md"));
    outside
}

#[test]
fn extensions_teardown_does_not_follow_a_directory_swapped_for_a_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let (ws, outcome) = materialized(root.path());
    let outside = users_skills(root.path());
    let before = snapshot(&outside);
    let skills = ws.join(".claude/skills");
    let race = Race::at(
        RacePoint::Unlink,
        skills.join(SKILL).join("SKILL.md"),
        swap_dir_for_link(skills, outside.clone()),
    );
    let outcome = teardown(&outcome, &ws);
    assert_refused_and_kept(
        "extensions_teardown_does_not_follow_a_directory_swapped_for_a_link",
        Some(&race),
        &outside,
        &before,
        &outcome,
    );
    // What teardown removes is what stands at the artifact's path: the
    // skill moved away with its directory no longer does.
    let moved = ws.join(".claude/skills-moved").join(SKILL).join("SKILL.md");
    assert!(
        moved.is_file(),
        "teardown removed {}, which no longer stood at the artifact's path",
        moved.display()
    );
}

#[test]
fn extensions_teardown_does_not_follow_a_planted_directory_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let (ws, outcome) = materialized(root.path());
    let outside = users_skills(root.path());
    let before = snapshot(&outside);
    let skills = ws.join(".claude/skills");
    swap_dir_for_link(skills, outside.clone())();
    let outcome = teardown(&outcome, &ws);
    assert_refused_and_kept(
        "extensions_teardown_does_not_follow_a_planted_directory_link",
        None,
        &outside,
        &before,
        &outcome,
    );
}

#[test]
fn extensions_teardown_removes_what_materialize_wrote() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let (ws, outcome) = materialized(root.path());
    let skill_file = ws.join(".claude/skills").join(SKILL).join("SKILL.md");
    assert!(skill_file.is_file(), "materialize wrote the skill");
    let removed = teardown(&outcome, &ws).expect("teardown removes the skill");
    assert_eq!(removed, vec![skill_file.clone()]);
    assert!(!skill_file.exists(), "the skill file is gone");
    assert!(
        !skill_file.parent().expect("a file path").exists(),
        "the skill's own directory is gone"
    );
    assert_eq!(
        teardown(&outcome, &ws).expect("a second teardown"),
        Vec::<PathBuf>::new(),
        "a second teardown finds nothing to remove"
    );

    // A link the agent put at the skill's own name is removed itself; what
    // it names is kept.
    materialize(&outcome, &ws).expect("materialize again");
    let outside = root.path().join("elsewhere");
    let canary = canary_at(&outside.join("SKILL.md"));
    swap_file_for_link(skill_file.clone(), canary.clone())();
    let removed = teardown(&outcome, &ws).expect("teardown removes the link");
    assert_eq!(removed, vec![skill_file.clone()]);
    assert!(
        std::fs::symlink_metadata(&skill_file).is_err(),
        "the link is gone"
    );
    assert_eq!(std::fs::read(&canary).expect("the canary"), CANARY);
}

// --- (4) delivery's own files and its `info/exclude` block -------------------

/// Rule 2's site: a commands directory in the managed home.
const HOME_TOOL: NativeSites = NativeSites {
    launch: None,
    home: Some(".tool/commands"),
    workspace: None,
};

/// Rule 3's site: a commands directory in the workspace.
const WORKSPACE_TOOL: NativeSites = NativeSites {
    launch: None,
    home: None,
    workspace: Some(".tool/commands"),
};

fn git_init(dir: &Path) {
    std::fs::create_dir_all(dir).expect("create the repository");
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["init", "-q"])
        .reliable_output()
        .expect("run git");
    assert!(output.status.success(), "git init: {output:?}");
}

/// A launch with a managed home at `root/home` (not made) and a git
/// workspace at `root/ws` whose `info/exclude` holds a line of the user's.
fn launch(root: &Path) -> DeliveryContext {
    let ws = root.join("ws");
    git_init(&ws);
    std::fs::write(ws.join(".git/info/exclude"), b"# the user's line\n")
        .expect("write the user's info/exclude");
    DeliveryContext {
        session_dir: root.join("state/agent-config/sessions/s1"),
        home: AgentHome::Managed(root.join("home")),
        workspace: ws,
        first_turn: false,
    }
}

/// The plan that puts one file, `a.md`, at `sites`.
fn plan_one(context: &DeliveryContext, sites: &NativeSites) -> (PathBuf, DeliveryPlan) {
    let mut planner = DeliveryPlanner::new(context);
    let placement = planner
        .place(sites, Path::new("a.md"), b"delivered".to_vec())
        .expect("the planner places the file");
    (placement.path, planner.finish())
}

#[test]
fn delivery_does_not_create_a_file_through_a_directory_planted_after_planning() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let context = launch(root.path());
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).expect("make the managed home");
    let (_, plan) = plan_one(&context, &HOME_TOOL);
    let outside = root.path().join("outside");
    canary_at(&outside.join("other.md"));
    let before = snapshot(&outside);
    // The planner found `.tool` missing; the agent links it to a directory
    // of the user's before delivery writes.
    std::os::unix::fs::symlink(&outside, home.join(".tool")).expect("plant the link");
    let outcome = deliver(&plan);
    assert_refused_and_kept(
        "delivery_does_not_create_a_file_through_a_directory_planted_after_planning",
        None,
        &outside,
        &before,
        &outcome,
    );
}

#[test]
fn delivery_does_not_create_a_file_through_a_directory_swapped_for_a_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let context = launch(root.path());
    let commands = context.workspace.join(".tool/commands");
    std::fs::create_dir_all(&commands).expect("make the commands directory");
    let (path, plan) = plan_one(&context, &WORKSPACE_TOOL);
    let outside = root.path().join("outside");
    canary_at(&outside.join("other.md"));
    let before = snapshot(&outside);
    let race = Race::at(
        RacePoint::Replace,
        path,
        swap_dir_for_link(commands, outside.clone()),
    );
    let outcome = deliver(&plan);
    assert_refused_and_kept(
        "delivery_does_not_create_a_file_through_a_directory_swapped_for_a_link",
        Some(&race),
        &outside,
        &before,
        &outcome,
    );
}

#[test]
fn delivery_does_not_append_through_an_exclude_file_swapped_for_a_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let context = launch(root.path());
    let (_, plan) = plan_one(&context, &WORKSPACE_TOOL);
    let exclude = context.workspace.join(".git/info/exclude");
    assert_eq!(plan.exclude_file.as_deref(), Some(exclude.as_path()));
    let outside = root.path().join("outside");
    let canary = canary_at(&outside.join("exclude"));
    let before = snapshot(&outside);
    let race = Race::at(
        RacePoint::Replace,
        exclude.clone(),
        swap_file_for_link(exclude, canary),
    );
    let outcome = deliver(&plan);
    assert_refused_and_kept(
        "delivery_does_not_append_through_an_exclude_file_swapped_for_a_link",
        Some(&race),
        &outside,
        &before,
        &outcome,
    );
}

#[test]
fn delivery_does_not_append_through_a_planted_exclude_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let context = launch(root.path());
    let (path, plan) = plan_one(&context, &WORKSPACE_TOOL);
    let exclude = context.workspace.join(".git/info/exclude");
    let outside = root.path().join("outside");
    let canary = canary_at(&outside.join("exclude"));
    let before = snapshot(&outside);
    swap_file_for_link(exclude, canary)();
    let outcome = deliver(&plan);
    assert_refused_and_kept(
        "delivery_does_not_append_through_a_planted_exclude_link",
        None,
        &outside,
        &before,
        &outcome,
    );
    assert!(
        std::fs::symlink_metadata(&path).is_err(),
        "the failed delivery removed the file it had written"
    );
}

/// Delivery refuses a link on the way to `info/exclude`, so a link there
/// when the launch is planned (the user's own, or the agent's) rules rule 3
/// out, as a link on the file's own path does, rather than failing the
/// delivery.
#[test]
fn a_link_on_the_way_to_info_exclude_rules_rule_three_out() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let context = launch(root.path());
    let info = context.workspace.join(".git/info");
    let elsewhere = root.path().join("elsewhere-info");
    std::fs::rename(&info, &elsewhere).expect("move info/ aside");
    std::os::unix::fs::symlink(&elsewhere, &info).expect("link info/ to it");
    let mut planner = DeliveryPlanner::new(&context);
    let placed = planner.place(&WORKSPACE_TOOL, Path::new("a.md"), b"delivered".to_vec());
    assert_eq!(placed, Err(NotPlaced::Unsafe(info)));
}

#[test]
fn a_rewrite_does_not_pass_on_set_user_or_group_id() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let keyed = settings_file(root.path());
    std::fs::set_permissions(&keyed.path, Permissions::from_mode(0o6755))
        .expect("set the agent's mode");
    let mode = |path: &Path| std::fs::metadata(path).expect("the settings file").mode();
    assert_ne!(
        mode(&keyed.path) & 0o6000,
        0,
        "this file system kept neither bit, so the test cannot show they are dropped"
    );
    let restore = keyed.deliver(&mut Vec::new()).expect("delivery merges");
    assert_eq!(
        mode(&keyed.path) & 0o7777,
        0o755,
        "the merged file keeps the permission bits and nothing else"
    );
    std::fs::set_permissions(&keyed.path, Permissions::from_mode(0o6755))
        .expect("the agent sets them again");
    restore.restore().expect("teardown restores");
    assert_eq!(
        mode(&keyed.path) & 0o7777,
        0o755,
        "the restored file keeps the permission bits and nothing else"
    );
}

#[test]
fn delivery_makes_a_managed_home_that_does_not_exist_yet() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let context = launch(root.path());
    let home = root.path().join("home");
    let mut planner = DeliveryPlanner::new(&context);
    let settings = home.join(".tool/settings.json");
    planner
        .merge_into_managed_file(
            &home,
            KeyedFile {
                home: home.clone(),
                path: settings.clone(),
                format: KeyedFormat::Json,
                values: json!({"session": true}),
                write: true,
            },
        )
        .expect("the merge is planned");
    let placed = planner
        .place(&HOME_TOOL, Path::new("a.md"), b"delivered".to_vec())
        .expect("rule 2 places the file");
    let mut delivered = deliver(&planner.finish()).expect("delivery makes the home");
    assert_eq!(parse(&settings), json!({"session": true}));
    assert_eq!(std::fs::read(&placed.path).expect("the file"), b"delivered");
    delivered.teardown();
    assert!(
        !home.exists(),
        "teardown removes the home delivery made, with what it put there"
    );
}

#[test]
fn an_exclude_block_below_the_top_level_is_added_and_removed() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let repo = root.path().join("repo");
    git_init(&repo);
    let exclude = repo.join(".git/info/exclude");
    std::fs::write(&exclude, b"# the user's line\n").expect("write the user's info/exclude");
    let context = DeliveryContext {
        session_dir: root.path().join("state/agent-config/sessions/s1"),
        home: AgentHome::Host(root.path().join("home")),
        workspace: repo.join("sub"),
        first_turn: false,
    };
    std::fs::create_dir_all(&context.workspace).expect("make the workspace");
    let (path, plan) = plan_one(&context, &WORKSPACE_TOOL);
    let mut delivered = deliver(&plan).expect("delivery writes the plan");
    let text = std::fs::read_to_string(&exclude).expect("info/exclude");
    assert!(
        text.starts_with("# the user's line\n") && text.contains("/sub/.tool/commands/a.md"),
        "the session's block follows the user's line: {text}"
    );
    delivered.teardown();
    assert!(!path.exists(), "teardown removes the file");
    assert_eq!(
        std::fs::read_to_string(&exclude).expect("info/exclude"),
        "# the user's line\n",
        "teardown takes the session's block out again"
    );
}

// --- (5) Extensions `materialize` -------------------------------------------

/// The outcome that puts the demo skill and an MCP server in a Claude
/// workspace.
fn skill_and_server() -> TranslationOutcome {
    TranslationOutcome {
        mcp_servers: vec![McpServerConfig {
            name: "figma".to_string(),
            transport_type: McpTransportType::Http,
            command: None,
            args: None,
            url: Some("http://127.0.0.1:3845/mcp".to_string()),
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        }],
        ..skill_only()
    }
}

/// The outcome that puts the demo skill in a Claude workspace.
fn skill_only() -> TranslationOutcome {
    TranslationOutcome {
        agent: AgentSoftware::Claude,
        version: "1.0.0".to_string(),
        skills: vec![SkillConfig {
            name: SKILL.to_string(),
            content: "---\nname: demo-skill\n---\n# Demo\n".to_string(),
        }],
        mcp_servers: Vec::new(),
        extension_args: Vec::new(),
        credentials: Vec::new(),
        plugins: Vec::new(),
        unsupported: Vec::new(),
        mcp_delivery: McpDelivery::NativeFile,
    }
}

#[test]
fn extensions_materialize_does_not_write_through_a_planted_directory_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let ws = root.path().join("ws");
    std::fs::create_dir_all(ws.join(".claude")).expect("make the workspace");
    let outside = users_skills(root.path());
    let before = snapshot(&outside);
    std::os::unix::fs::symlink(&outside, ws.join(".claude/skills")).expect("plant the link");
    let outcome = materialize(&skill_only(), &ws);
    assert_refused_and_kept(
        "extensions_materialize_does_not_write_through_a_planted_directory_link",
        None,
        &outside,
        &before,
        &outcome,
    );
}

#[test]
fn extensions_materialize_does_not_write_through_a_directory_swapped_for_a_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let (ws, outcome) = materialized(root.path());
    let outside = users_skills(root.path());
    let before = snapshot(&outside);
    let skills = ws.join(".claude/skills");
    let race = Race::at(
        RacePoint::Replace,
        skills.join(SKILL).join("SKILL.md"),
        swap_dir_for_link(skills, outside.clone()),
    );
    let outcome = materialize(&outcome, &ws);
    assert_refused_and_kept(
        "extensions_materialize_does_not_write_through_a_directory_swapped_for_a_link",
        Some(&race),
        &outside,
        &before,
        &outcome,
    );
}

#[test]
fn extensions_materialize_does_not_merge_through_a_planted_mcp_file_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let ws = root.path().join("ws");
    std::fs::create_dir_all(&ws).expect("make the workspace");
    let outside = root.path().join("outside");
    let canary = canary_at(&outside.join("mcp.json"));
    let before = snapshot(&outside);
    std::os::unix::fs::symlink(&canary, ws.join(".mcp.json")).expect("plant the link");
    let outcome = materialize(&skill_and_server(), &ws);
    assert_refused_and_kept(
        "extensions_materialize_does_not_merge_through_a_planted_mcp_file_link",
        None,
        &outside,
        &before,
        &outcome,
    );
}

#[test]
fn extensions_materialize_merges_into_the_mcp_file_and_keeps_its_other_keys() {
    let root = tempfile::tempdir().expect("a temporary directory");
    // A role's root, with an MCP file of the user's in it.
    let ws = root.path().join("ws/.ah/roles/reviewer");
    std::fs::create_dir_all(&ws).expect("make the role root");
    let mcp = ws.join(".mcp.json");
    std::fs::write(
        &mcp,
        br#"{"keep": {"a": 1}, "mcpServers": {"users": {"type": "http", "url": "http://127.0.0.1:1/mcp"}}}"#,
    )
    .expect("write the user's MCP file");
    let outcome = skill_and_server();
    materialize(&outcome, &ws).expect("materialize merges");
    let merged = parse(&mcp);
    assert_eq!(merged["keep"], json!({"a": 1}), "{merged}");
    assert_eq!(
        merged["mcpServers"]["users"]["url"],
        json!("http://127.0.0.1:1/mcp"),
        "{merged}"
    );
    assert_eq!(
        merged["mcpServers"]["figma"]["url"],
        json!("http://127.0.0.1:3845/mcp"),
        "{merged}"
    );
    let first = std::fs::read(&mcp).expect("the merged file");
    materialize(&outcome, &ws).expect("materialize again");
    assert_eq!(
        std::fs::read(&mcp).expect("the file"),
        first,
        "materialize is idempotent"
    );

    // A root that does not exist yet is made.
    let missing = root.path().join("ws/.ah/roles/other");
    materialize(&outcome, &missing).expect("materialize makes the root");
    assert!(missing.join(".claude/skills").join(SKILL).join("SKILL.md").is_file());
    assert!(missing.join(".mcp.json").is_file());
}

// --- (1) the held walk (`confined` on Windows) ------------------------------

/// The held walk's calls made with POSIX ones (see the module). The name
/// [`Volume::temporary_name`] gives is fixed here, so a test can plant a
/// link at it; on Windows it is unpredictable.
///
/// A POSIX inode number can pass to another file as soon as the file is
/// gone, where NTFS's file index does not ([`Volume::identity`]): each file
/// read is kept open while the volume lives, which keeps its number from
/// being reused.
#[derive(Default)]
struct PosixVolume {
    read: std::cell::RefCell<Vec<File>>,
}

impl PosixVolume {
    /// The name the walk writes the new contents of `target` at.
    fn temporary(target: &Path) -> PathBuf {
        let name = target.file_name().expect("a file name");
        target.with_file_name(Self::default().temporary_name(name))
    }
}

/// `symlink_metadata`, with `None` when nothing stands at `path`.
fn look_at(path: &Path) -> io::Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn entry_of(metadata: Option<&std::fs::Metadata>) -> Entry<(), ()> {
    match metadata {
        None => Entry::Missing,
        Some(metadata) if metadata.file_type().is_symlink() => Entry::Link,
        Some(metadata) if metadata.is_dir() => Entry::Directory(()),
        Some(_) => Entry::File(()),
    }
}

impl Volume for PosixVolume {
    type Held = File;

    fn hold_root(&self, root: &Path) -> io::Result<File> {
        let dir = File::open(root)?;
        if dir.metadata()?.is_dir() {
            Ok(dir)
        } else {
            Err(io::Error::from(io::ErrorKind::NotADirectory))
        }
    }

    fn hold(&self, path: &Path) -> io::Result<Entry<File, ()>> {
        Ok(match entry_of(look_at(path)?.as_ref()) {
            Entry::Directory(()) => Entry::Directory(
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
                    .open(path)?,
            ),
            Entry::Missing => Entry::Missing,
            Entry::Link => Entry::Link,
            Entry::File(()) => Entry::File(()),
        })
    }

    fn look(&self, path: &Path) -> io::Result<Entry<(), ()>> {
        Ok(entry_of(look_at(path)?.as_ref()))
    }

    fn read(&self, path: &Path) -> io::Result<Entry<(), Contents>> {
        let mut file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Entry::Missing),
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Ok(Entry::Link),
            Err(error) => return Err(error),
        };
        let metadata = file.metadata()?;
        if metadata.is_dir() {
            return Ok(Entry::Directory(()));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        self.read.borrow_mut().push(file);
        Ok(Entry::File(Contents {
            bytes,
            id: (metadata.dev(), metadata.ino()),
            // Windows' permissions are its read-only attribute alone: no
            // set-user-ID, set-group-ID or sticky bit reaches a replacement.
            permissions: Permissions::from_mode(metadata.permissions().mode() & 0o777),
        }))
    }

    fn identity(&self, path: &Path) -> io::Result<Option<FileId>> {
        Ok(look_at(path)?.map(|metadata| (metadata.dev(), metadata.ino())))
    }

    fn create_new(
        &self,
        path: &Path,
        contents: &[u8],
        permissions: Option<&Permissions>,
    ) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let written = (|| {
            file.write_all(contents)?;
            file.sync_all()?;
            match permissions {
                Some(permissions) => file.set_permissions(permissions.clone()),
                None => Ok(()),
            }
        })();
        drop(file);
        if written.is_err() {
            let _ = std::fs::remove_file(path);
        }
        written
    }

    fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn make_dir(&self, path: &Path) -> io::Result<()> {
        std::fs::create_dir(path)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    fn remove_link(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_dir(path)
    }

    fn remove_tree(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_dir_all(path)
    }

    fn temporary_name(&self, name: &OsStr) -> OsString {
        let mut temporary = name.to_os_string();
        temporary.push(format!(".ah-agent-config-{}", std::process::id()));
        temporary
    }
}

/// A delivery root holding `.tool/settings.json`.
fn held_settings(root: &Path) -> (PathBuf, PathBuf) {
    let home = root.join("home");
    let path = home.join(".tool/settings.json");
    std::fs::create_dir_all(path.parent().expect("a file path")).expect("create the directory");
    std::fs::write(&path, b"delivered\n").expect("write the file");
    (home, path)
}

/// The held walk's `update`, replacing the file's bytes with `new`.
fn held_update(home: &Path, path: &Path, new: &[u8]) -> io::Result<()> {
    let mut links = PlantedLinks::default();
    held_walk::update(
        &PosixVolume::default(),
        home,
        path,
        &mut links,
        &mut Vec::new(),
        |_| Ok(Edit::Replace(new.to_vec())),
    )
}

#[test]
fn held_walk_refuses_a_directory_swapped_for_a_reparse_point() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let (home, path) = held_settings(root.path());
    let outside = root.path().join("outside");
    canary_at(&outside.join("settings.json"));
    let before = snapshot(&outside);
    let dir = path.parent().expect("a file path").to_path_buf();
    let race = Race::at(
        RacePoint::Replace,
        path.clone(),
        swap_dir_for_link(dir, outside.clone()),
    );
    let outcome = held_update(&home, &path, b"rewritten\n");
    assert_refused_and_kept(
        "held_walk_refuses_a_directory_swapped_for_a_reparse_point",
        Some(&race),
        &outside,
        &before,
        &outcome,
    );
}

#[test]
fn held_walk_refuses_a_file_swapped_for_a_reparse_point() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let (home, path) = held_settings(root.path());
    let outside = root.path().join("outside");
    let canary = canary_at(&outside.join("settings.json"));
    let before = snapshot(&outside);
    let race = Race::at(
        RacePoint::Replace,
        path.clone(),
        swap_file_for_link(path.clone(), canary.clone()),
    );
    let outcome = held_update(&home, &path, b"rewritten\n");
    assert_refused_and_kept(
        "held_walk_refuses_a_file_swapped_for_a_reparse_point",
        Some(&race),
        &outside,
        &before,
        &outcome,
    );
    assert_eq!(
        std::fs::read_link(&path).ok(),
        Some(canary),
        "the link the agent put there is neither followed nor replaced"
    );
}

#[test]
fn held_walk_refuses_an_existing_temporary_file() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let (home, path) = held_settings(root.path());
    let outside = root.path().join("outside");
    let canary = canary_at(&outside.join("settings.json"));
    let before = snapshot(&outside);
    let temporary = PosixVolume::temporary(&path);
    std::os::unix::fs::symlink(&canary, &temporary).expect("plant a link at the temporary name");
    let outcome = held_update(&home, &path, b"rewritten\n");
    assert_refused_and_kept(
        "held_walk_refuses_an_existing_temporary_file",
        None,
        &outside,
        &before,
        &outcome,
    );
    assert_eq!(
        std::fs::read(&path).expect("the delivered file"),
        b"delivered\n",
        "the file is left as it was"
    );
    assert_eq!(
        std::fs::read_link(&temporary).ok(),
        Some(canary),
        "the link at the temporary name is neither followed nor replaced"
    );
}

#[test]
fn held_walk_replaces_creates_and_removes() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let (home, path) = held_settings(root.path());
    std::fs::set_permissions(&path, Permissions::from_mode(0o640)).expect("set the mode");
    let volume = PosixVolume::default();
    let mut links = PlantedLinks::default();
    let mut seen = Vec::new();
    held_walk::update(
        &volume,
        &home,
        &path,
        &mut links,
        &mut Vec::new(),
        |bytes| {
            seen.push(bytes.map(<[u8]>::to_vec));
            Ok(Edit::Replace(b"rewritten\n".to_vec()))
        },
    )
    .expect("the walk replaces the file");
    assert_eq!(seen, vec![Some(b"delivered\n".to_vec())]);
    assert_eq!(std::fs::read(&path).expect("the file"), b"rewritten\n");
    let mode = std::fs::metadata(&path).expect("the file").permissions().mode();
    assert_eq!(mode & 0o777, 0o640, "the replacement keeps the file's mode");
    assert!(
        !PosixVolume::temporary(&path).exists(),
        "no temporary file is left"
    );

    // A file, and the directories to it, the walk creates.
    let new = home.join(".new/nested/settings.json");
    let mut created = Vec::new();
    let mut seen = Vec::new();
    held_walk::update(&volume, &home, &new, &mut links, &mut created, |bytes| {
        seen.push(bytes.map(<[u8]>::to_vec));
        Ok(Edit::Replace(b"created\n".to_vec()))
    })
    .expect("the walk creates the file");
    assert_eq!(seen, vec![None], "a missing file reaches the edit as None");
    assert_eq!(std::fs::read(&new).expect("the new file"), b"created\n");
    assert_eq!(created, vec![home.join(".new"), home.join(".new/nested")]);

    // Removal, and a removal of a missing file.
    held_walk::update(&volume, &home, &new, &mut links, &mut Vec::new(), |_| {
        Ok(Edit::Remove)
    })
    .expect("the walk removes the file");
    assert!(!new.exists(), "the file is gone");
    held_walk::update(&volume, &home, &new, &mut links, &mut Vec::new(), |_| {
        Ok(Edit::Remove)
    })
    .expect("removing a missing file leaves it missing");

    // Teardown's removals.
    let removed = held_walk::remove(
        &volume,
        &home,
        &path,
        super::delivery::Removal::File,
        &mut links,
    )
    .expect("the walk removes a file");
    assert!(removed && !path.exists(), "the file is gone");
    let nested = home.join(".new/nested");
    let removed = held_walk::remove(
        &volume,
        &home,
        &nested,
        super::delivery::Removal::EmptyDirectory,
        &mut links,
    )
    .expect("the walk removes an empty directory");
    assert!(removed && !nested.exists(), "the directory is gone");
}
