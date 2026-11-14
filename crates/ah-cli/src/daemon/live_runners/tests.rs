// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Issue `2026-11-05-a-daemon-started-while-any-runner-lives-never-stops-the-sessions-its-predecessor-left-so-the-hub-keeps-them-running`:
//! a live runner spares its own session at a daemon's start, never the
//! others.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use ah_activation_store::{ActivationStore, ImmutableLiveReferenceRecord, LiveReferenceKind};

use super::{LiveRunners, startup_stale_session_reconciliation};

/// A `Runner` live reference as `ah agent record` writes it
/// (`pin_runner_runtime_root_if_configured`): `runner-<session>-<pid>`, with
/// the session in its metadata when the runner has one.
fn record_runner(store: &ActivationStore, root: &Path, session_id: Option<&str>, pid: u32) {
    let mut metadata = BTreeMap::new();
    if let Some(session_id) = session_id {
        metadata.insert("session_id".to_string(), session_id.to_string());
    }
    store
        .record_immutable_live_reference(ImmutableLiveReferenceRecord {
            reference_id: format!("runner-{}-{pid}", session_id.unwrap_or("unknown-session")),
            kind: LiveReferenceKind::Runner,
            pid,
            channel: "package".to_string(),
            root: root.to_path_buf(),
            gc_root: None,
            metadata,
        })
        .expect("record a runner live reference");
}

/// The pid of a process that has exited and been reaped.
fn dead_pid() -> u32 {
    let mut child = std::process::Command::new("true").spawn().expect("spawn true");
    let pid = child.id();
    child.wait().expect("reap true");
    pid
}

/// The case the issue observed: runners of new sessions live (B), and the
/// runner of a session the crash took (A) left its reference behind with a
/// dead pid. The start reconciles, and spares B only.
#[test]
fn a_live_runner_spares_only_its_own_session() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store_path = tmp.path().join("activation-store");
    let root = tmp.path().join("runner-root");
    std::fs::create_dir_all(&root).expect("create the runner root");
    let store = ActivationStore::open(&store_path).expect("open the activation store");
    record_runner(&store, &root, Some("sess-b"), std::process::id());
    record_runner(&store, &root, Some("sess-a"), dead_pid());

    let live_runners = startup_stale_session_reconciliation(None, Some(&store_path))
        .expect("a start that is not a hand-over reconciles the sessions it was left");
    assert_eq!(
        live_runners.sessions(),
        HashSet::from(["sess-b".to_string()]),
        "only the session whose runner lives is spared"
    );
    assert!(live_runners.lives("sess-b"));
    assert!(
        !live_runners.lives("sess-a"),
        "a dead runner spares nothing"
    );
    assert!(
        !live_runners.lives("sess-without-runner"),
        "a session without a runner is not spared"
    );
}

/// A runner that names no session cannot be mapped to one: it spares none,
/// and the start still reconciles.
#[test]
fn a_live_runner_without_a_session_spares_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store_path = tmp.path().join("activation-store");
    let root = tmp.path().join("runner-root");
    std::fs::create_dir_all(&root).expect("create the runner root");
    let store = ActivationStore::open(&store_path).expect("open the activation store");
    record_runner(&store, &root, None, std::process::id());

    let live_runners = startup_stale_session_reconciliation(None, Some(&store_path))
        .expect("a start that is not a hand-over reconciles the sessions it was left");
    assert_eq!(live_runners, LiveRunners::default());
}

/// A hot-upgrade successor runs neither startup pass, live runners or not.
#[test]
fn a_hand_over_successor_reconciles_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store_path = tmp.path().join("activation-store");
    ActivationStore::open(&store_path).expect("open the activation store");
    assert_eq!(
        startup_stale_session_reconciliation(
            Some(Path::new("/nonexistent/predecessor.pid")),
            Some(&store_path)
        ),
        None
    );
    assert_eq!(
        startup_stale_session_reconciliation(Some(Path::new("/nonexistent/predecessor.pid")), None),
        None
    );
}

/// Without an activation store there is no runner to spare.
#[test]
fn without_an_activation_store_every_session_is_reconciled() {
    assert_eq!(
        startup_stale_session_reconciliation(None, None),
        Some(LiveRunners::default())
    );
}

/// A reference left by a runner that died, whose pid now belongs to another
/// process (a crash's stale references meet reused pids), spares nothing:
/// the start time it records differs from the process's
/// (`specs/Live-Upgrades.md` § Defects, "Stale runner references").
#[cfg(target_os = "linux")]
#[test]
fn a_reused_runner_pid_spares_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store_path = tmp.path().join("activation-store");
    let root = tmp.path().join("runner-root");
    std::fs::create_dir_all(&root).expect("create the runner root");
    let store = ActivationStore::open(&store_path).expect("open the activation store");
    record_runner(&store, &root, Some("sess-reused"), std::process::id());
    let mut references = store.live_references().expect("read the live references");
    let start_ticks = ah_server::session_adoption::RecorderProcess::of(std::process::id())
        .start_ticks
        .expect("this process's start time");
    let key = ah_server::session_adoption::RUNNER_PROCESS_START_TICKS.to_string();

    for reference in &mut references {
        reference.metadata.insert(key.clone(), start_ticks.to_string());
    }
    assert!(
        LiveRunners::from_references(&references).lives("sess-reused"),
        "the runner that wrote the reference lives"
    );

    // The runner the reference names started at another time.
    for reference in &mut references {
        reference.metadata.insert(key.clone(), (start_ticks + 1).to_string());
    }
    let live_runners = LiveRunners::from_references(&references);
    assert!(
        !live_runners.lives("sess-reused"),
        "a pid whose process started at another time than the reference records is not that runner"
    );
    assert!(live_runners.sessions().is_empty());
}
