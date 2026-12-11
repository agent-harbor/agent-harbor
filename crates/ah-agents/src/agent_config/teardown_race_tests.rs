// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-config teardown against a process that races it
//! (`issues/2026-12-10-agent-config-teardown-follows-a-symbolic-link-the-agent-planted-and-deletes-outside-the-delivery-root-security.org`).
//!
//! The agent, a process it left behind, or another session's agent in a
//! shared managed home can change a delivered path while teardown runs.
//! Each test stops teardown at a race point (`delivery::race`), the moment
//! between a check teardown makes and the call that relies on it. There it
//! replaces the delivered file, or a directory holding it, with a symbolic
//! link to a canary outside every delivery root, and lets teardown finish.
//! The canary must keep its bytes.
//!
//! Covered: the settings-file restore and the `info/exclude` restore (each
//! with the file, and its directory, swapped), and a removal (a directory on
//! the way swapped).

#![cfg(unix)]

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use ah_process_output::ReliableOutput as _;
use serde_json::json;

use super::delivery::{
    AgentHome, DeliveryContext, DeliveryPlanner, NativeSites, RacePoint, deliver, race,
};
use super::keyed_files::{KeyedFile, KeyedFormat};

pub(super) const CANARY: &[u8] = b"the user's own file, outside every delivery root\n";

const HOME_SITES: NativeSites = NativeSites {
    launch: None,
    home: Some(".agent/commands"),
    workspace: None,
};

const WORKSPACE_SITES: NativeSites = NativeSites {
    launch: None,
    home: None,
    workspace: Some(".agent/commands"),
};

/// The race hook of one test: it runs a swap once, the first time teardown
/// reaches the point at the path, and is removed when this is dropped.
pub(super) struct Race {
    fired: Rc<Cell<bool>>,
}

impl Race {
    pub(super) fn at(point: RacePoint, at: PathBuf, swap: impl FnOnce() + 'static) -> Self {
        let fired = Rc::new(Cell::new(false));
        let seen = Rc::clone(&fired);
        let mut swap = Some(swap);
        race::set(move |reached, path| {
            if reached == point && path == at {
                if let Some(swap) = swap.take() {
                    swap();
                    seen.set(true);
                }
            }
        });
        Self { fired }
    }

    pub(super) fn fired(&self) -> bool {
        self.fired.get()
    }
}

impl Drop for Race {
    fn drop(&mut self) {
        race::clear();
    }
}

/// Write the canary at `path`.
pub(super) fn canary_at(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path.parent().expect("a file path")).expect("create its directory");
    std::fs::write(path, CANARY).expect("write the canary");
    path.to_path_buf()
}

/// Replace the file at `path` with a link to `target`.
pub(super) fn swap_file_for_link(path: PathBuf, target: PathBuf) -> impl FnOnce() {
    move || {
        std::fs::remove_file(&path).expect("remove the delivered file");
        std::os::unix::fs::symlink(&target, &path).expect("plant the link");
    }
}

/// Move the directory at `dir` aside and link its name to `target`.
pub(super) fn swap_dir_for_link(dir: PathBuf, target: PathBuf) -> impl FnOnce() {
    move || {
        let mut aside = dir.clone().into_os_string();
        aside.push("-moved");
        std::fs::rename(&dir, aside).expect("move the directory aside");
        std::os::unix::fs::symlink(&target, &dir).expect("plant the link");
    }
}

/// Record what the test saw in its own log; the path goes into failures.
fn test_log(test: &str, text: &str) -> String {
    let dir = ah_test_paths::target_dir().join("test-logs").join("agent_config_teardown_race");
    std::fs::create_dir_all(&dir).expect("create the test log directory");
    let path = dir.join(format!("{test}.log"));
    std::fs::write(&path, text).expect("write the test log");
    format!("test log: {} ({} bytes)", path.display(), text.len())
}

fn assert_canary_kept(test: &str, race: &Race, canary: &Path, outcome: &str) {
    let now = std::fs::read(canary).ok();
    let log = test_log(
        test,
        &format!(
            "outcome: {outcome}\nrace fired: {}\ncanary now: {now:?}\n",
            race.fired()
        ),
    );
    assert!(race.fired(), "teardown never reached the race point; {log}");
    assert_eq!(
        now.as_deref(),
        Some(CANARY),
        "teardown wrote or removed {} through the link swapped in after its check; {log}",
        canary.display()
    );
}

/// A managed home whose settings file holds the user's value, with the
/// session's value merged in.
fn delivered_settings(root: &Path) -> (PathBuf, super::keyed_files::KeyedRestore) {
    let home = root.join("home");
    let path = home.join(".tool/settings.json");
    std::fs::create_dir_all(path.parent().expect("a file path")).expect("create the directory");
    std::fs::write(&path, br#"{"user": 1}"#).expect("write the user's settings");
    let keyed = KeyedFile {
        home,
        path: path.clone(),
        format: KeyedFormat::Json,
        values: json!({"session": true}),
        write: true,
    };
    let restore = keyed.deliver(&mut Vec::new()).expect("delivery merges the session's value");
    (path, restore)
}

/// A git workspace with one file delivered under rule 3, so `info/exclude`
/// holds the session's block.
fn delivered_workspace(root: &Path) -> (PathBuf, super::delivery::DeliveredAgentConfig) {
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).expect("create the workspace");
    let output = Command::new("git")
        .arg("-C")
        .arg(&ws)
        .args(["init", "-q"])
        .reliable_output()
        .expect("run git");
    assert!(output.status.success(), "git init: {output:?}");
    let context = DeliveryContext {
        session_dir: root.join("state/agent-config/sessions/s1"),
        home: AgentHome::Host(root.join("home")),
        workspace: ws.clone(),
        first_turn: false,
    };
    let mut planner = DeliveryPlanner::new(&context);
    planner
        .place(&WORKSPACE_SITES, Path::new("a.md"), b"delivered".to_vec())
        .expect("rule 3 places the file");
    let delivered = deliver(&planner.finish()).expect("delivery writes the plan");
    let exclude = ws.join(".git/info/exclude");
    let text = std::fs::read_to_string(&exclude).expect("delivery wrote info/exclude");
    assert!(
        text.contains("agent-harbor agent-config"),
        "the session's block: {text}"
    );
    (exclude, delivered)
}

#[test]
fn keyed_restore_does_not_write_through_a_file_swapped_for_a_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let (path, restore) = delivered_settings(root.path());
    let canary = canary_at(&root.path().join("outside/settings.json"));
    let race = Race::at(
        RacePoint::Replace,
        path.clone(),
        swap_file_for_link(path, canary.clone()),
    );
    let outcome = format!("{:?}", restore.restore());
    assert_canary_kept(
        "keyed_restore_does_not_write_through_a_file_swapped_for_a_link",
        &race,
        &canary,
        &outcome,
    );
}

#[test]
fn keyed_restore_does_not_write_through_a_directory_swapped_for_a_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let (path, restore) = delivered_settings(root.path());
    let outside = root.path().join("outside");
    let canary = canary_at(&outside.join("settings.json"));
    let dir = path.parent().expect("a file path").to_path_buf();
    let race = Race::at(RacePoint::Replace, path, swap_dir_for_link(dir, outside));
    let outcome = format!("{:?}", restore.restore());
    assert_canary_kept(
        "keyed_restore_does_not_write_through_a_directory_swapped_for_a_link",
        &race,
        &canary,
        &outcome,
    );
}

#[test]
fn exclude_restore_does_not_write_through_a_file_swapped_for_a_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let (exclude, mut delivered) = delivered_workspace(root.path());
    let canary = canary_at(&root.path().join("outside/exclude"));
    let race = Race::at(
        RacePoint::Replace,
        exclude.clone(),
        swap_file_for_link(exclude, canary.clone()),
    );
    delivered.teardown();
    assert_canary_kept(
        "exclude_restore_does_not_write_through_a_file_swapped_for_a_link",
        &race,
        &canary,
        "teardown ran",
    );
}

#[test]
fn exclude_restore_does_not_write_through_a_directory_swapped_for_a_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let (exclude, mut delivered) = delivered_workspace(root.path());
    let outside = root.path().join("outside");
    let canary = canary_at(&outside.join("exclude"));
    let info = exclude.parent().expect("a file path").to_path_buf();
    let race = Race::at(
        RacePoint::Replace,
        exclude,
        swap_dir_for_link(info, outside),
    );
    delivered.teardown();
    assert_canary_kept(
        "exclude_restore_does_not_write_through_a_directory_swapped_for_a_link",
        &race,
        &canary,
        "teardown ran",
    );
}

#[test]
fn removal_does_not_follow_a_directory_swapped_for_a_link() {
    let root = tempfile::tempdir().expect("a temporary directory");
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).expect("create the managed home");
    let context = DeliveryContext {
        session_dir: root.path().join("state/agent-config/sessions/s1"),
        home: AgentHome::Managed(home.clone()),
        workspace: root.path().join("ws"),
        first_turn: false,
    };
    let mut planner = DeliveryPlanner::new(&context);
    planner
        .place(&HOME_SITES, Path::new("a.md"), b"delivered".to_vec())
        .expect("rule 2 places the file");
    let mut delivered = deliver(&planner.finish()).expect("delivery writes the plan");
    let outside = root.path().join("outside");
    let canary = canary_at(&outside.join("commands/a.md"));
    let dir = home.join(".agent");
    let race = Race::at(
        RacePoint::Descend,
        dir.clone(),
        swap_dir_for_link(dir, outside),
    );
    delivered.teardown();
    assert_canary_kept(
        "removal_does_not_follow_a_directory_swapped_for_a_link",
        &race,
        &canary,
        "teardown ran",
    );
}
