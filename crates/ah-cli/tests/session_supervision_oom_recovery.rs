// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision milestone M5a (OOM recovery of a supervised
//! native session on Linux), against the real daemon, launcher, runner and
//! user manager.
//!
//! `test_session_supervision_native_launch_records_native_session_id`
//! (SS-17, §3, SS-4; M5a deliverable 2, operator decision Q2): a supervised
//! native launch of Claude Code chooses its native session id, records it in
//! the obligation before the one-shot launch fence is consumed, and passes it
//! to the agent as `--session-id <uuid>`; the recorded id is write-once.
//!
//! The daemon is the real `ah server start` of this build in a transient
//! user service with `Delegate=yes`, and the launch is the real
//! `ah claude --supervised --detach`, which asks that daemon
//! (`LaunchSupervisedSession`). The test reads the daemon's real SQLite ledger
//! throughout the launch, from a thread that polls the obligation row, so it
//! sees the row as it was *before* the launch fence was consumed: the id must
//! already be there then (a launch that recorded it only after the spawn
//! fails), and the test refuses to conclude anything if it never saw that
//! window.
//!
//! Stand-in, and why it is allowed: the **agent** is a `sh` script behind
//! the production `AH_CLAUDE_BINARY` seam, because no provider is reachable
//! from the test (no credentials, no network). It answers the capability
//! probe with the version the registry's Claude Code entry tests
//! (`2.1.312`), so the entry is selected exactly as a real installation of
//! that version is, records the arguments it was started with, and waits for
//! the test's stop file. Everything else is the real binary. The test fails
//! with the remedy when no systemd user manager answers, and stops only the
//! units it started, by their exact names.

#![cfg(target_os = "linux")]

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/history_db.rs"]
mod history_db;
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;
#[path = "common/supervised_daemon_world.rs"]
mod supervised_daemon_world;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_process_output::ReliableOutput as _;
use failure_log::FailureLog;
use supervised_daemon_world::{PATIENCE, World, require_user_manager};

const SUITE: &str = "session-supervision-oom-recovery";

/// The Claude Code version the registry's native CLI entry tests
/// (`ah_recovery_capability::registry`, `claude_native`): the probe of a
/// stand-in that reports it selects that entry, whose identity declares the
/// fixed-id launch option `--session-id`.
const TESTED_CLAUDE_VERSION: &str = "2.1.312";

/// One reading of a session's obligation row, taken while the launch ran.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RowSnapshot {
    session_id: String,
    native_session_id: Option<String>,
    launch_fence_consumed_at: Option<String>,
}

/// Write the stand-in agent: it answers the probe with the tested version,
/// records its session id and pid (as the world's default agent does), writes
/// its arguments one per line to `argv`, and waits for the stop file.
fn write_recording_agent(world: &World, argv: &Path) {
    let _ = std::fs::remove_file(&world.agent);
    ah_test_process_tree::write_executable(
        &world.agent,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo '{TESTED_CLAUDE_VERSION} (Claude Code)'; exit 0 ;; esac\n\
             printf '%s\\n' \"$@\" > '{argv}.tmp' && mv '{argv}.tmp' '{argv}'\n\
             printf '%s %s\\n' \"$AH_SESSION_ID\" \"$$\" >> '{started}'\n\
             i=0\n\
             while [ ! -e '{stop}' ] && [ $i -lt 1500 ]; do sleep 0.2; i=$((i+1)); done\n\
             exit 0\n",
            argv = argv.display(),
            started = world.started.display(),
            stop = world.stop.display(),
        ),
    )
    .expect("write the stand-in agent");
}

/// Read every obligation row of the ledger until `done`, as fast as the
/// ledger answers, and return each distinct reading in order.
fn poll_obligations(world: &World, done: &AtomicBool) -> Vec<RowSnapshot> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let db = world.open_sqlite_ledger().await;
        let mut seen: Vec<RowSnapshot> = Vec::new();
        while !done.load(Ordering::SeqCst) {
            let rows = sqlx::query(
                "SELECT session_id, native_session_id, launch_fence_consumed_at \
                 FROM session_obligations",
            )
            .fetch_all(db.pool())
            .await;
            if let Ok(rows) = rows {
                use sqlx::Row as _;
                for row in rows {
                    let snapshot = RowSnapshot {
                        session_id: row.try_get("session_id").unwrap_or_default(),
                        native_session_id: row.try_get("native_session_id").unwrap_or(None),
                        launch_fence_consumed_at: row
                            .try_get("launch_fence_consumed_at")
                            .unwrap_or(None),
                    };
                    if seen.last() != Some(&snapshot) && !seen.contains(&snapshot) {
                        seen.push(snapshot);
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        seen
    })
}

#[test]
fn test_session_supervision_native_launch_records_native_session_id() {
    const NAME: &str = "test_session_supervision_native_launch_records_native_session_id";
    let mut log = FailureLog::new(SUITE, NAME);
    require_user_manager();
    let mut world = World::new("ahni");
    let argv_file = world.world.path().join("agent-argv");
    write_recording_agent(&world, &argv_file);
    world.start_daemon(&mut log);

    // The real supervised launch, through the daemon this world runs, while
    // a second thread reads the obligation row as the launch commits it.
    let done = AtomicBool::new(false);
    let (output, snapshots) = std::thread::scope(|scope| {
        let poller = scope.spawn(|| poll_obligations(&world, &done));
        let output = world
            .ah()
            .args(["claude", "--supervised", "--detach", "--no-sandbox"])
            .args(["--working-copy", "in-place", "--cwd"])
            .arg(&world.repo)
            .arg("say something")
            .reliable_output();
        if output.as_ref().is_ok_and(|output| output.status.success()) {
            // The launch answers once the agent's identity is published; the
            // agent itself starts a little later.
            let deadline = std::time::Instant::now() + PATIENCE;
            while world.started_agent().is_none() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        done.store(true, Ordering::SeqCst);
        (output, poller.join().expect("the ledger poller"))
    });
    let output = output.expect("run ah claude --supervised --detach");
    log.output("ah claude --supervised --detach", &output);
    log.note(&format!("ledger readings: {snapshots:#?}"));
    assert!(
        output.status.success(),
        "the supervised launch failed; log: {}",
        log.path().display()
    );
    let session = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if world.started_agent().is_none() {
        world.note_diagnostics(&mut log);
    }
    let (started_session, agent_pid) = world
        .started_agent()
        .unwrap_or_else(|| panic!("the agent never started; log: {}", log.path().display()));
    log.note(&format!("session {session}, agent pid {agent_pid}"));
    assert_eq!(
        started_session, session,
        "the agent runs the launched session"
    );
    world.units.0.push(format!("ah-runner-{session}-1"));

    // 1. The obligation records a native session id, a UUID in its
    //    canonical spelling, and the launch fence was consumed.
    let recorded = world.obligation_column("native_session_id", &session);
    let parsed = uuid::Uuid::parse_str(&recorded).unwrap_or_else(|error| {
        panic!(
            "the obligation's native session id {recorded:?} is not a UUID ({error}); log: {}",
            log.path().display()
        )
    });
    assert_eq!(parsed.hyphenated().to_string(), recorded, "canonical UUID");
    assert_ne!(
        world.obligation_column("launch_fence_consumed_at", &session),
        "NULL",
        "the launch fence of a started launch is consumed"
    );

    // 2. It was recorded before the launch fence was consumed (SS-17,
    //    "Recorded before the spawn"). Vacuity guard: the poller must have
    //    read the row before its fence was consumed, or nothing is shown.
    let mine: Vec<&RowSnapshot> =
        snapshots.iter().filter(|snapshot| snapshot.session_id == session).collect();
    let before_fence: Vec<&&RowSnapshot> = mine
        .iter()
        .filter(|snapshot| snapshot.launch_fence_consumed_at.is_none())
        .collect();
    assert!(
        !before_fence.is_empty(),
        "the ledger was never read between the obligation's commit and its launch fence, so \
         the order of the two writes is not shown (readings: {mine:?}); log: {}",
        log.path().display()
    );
    assert!(
        before_fence
            .iter()
            .any(|snapshot| snapshot.native_session_id.as_deref() == Some(recorded.as_str())),
        "no reading taken before the launch fence was consumed names the native session id \
         {recorded} (readings: {mine:?}): it was recorded after the spawn; log: {}",
        log.path().display()
    );
    for snapshot in &mine {
        assert!(
            snapshot.native_session_id.is_none()
                || snapshot.native_session_id.as_deref() == Some(recorded.as_str()),
            "the obligation named another native session id at some point: {snapshot:?}"
        );
        assert!(
            snapshot.launch_fence_consumed_at.is_none()
                || snapshot.native_session_id.as_deref() == Some(recorded.as_str()),
            "a reading with the fence consumed names no native session id: {snapshot:?}"
        );
    }

    // 3. The agent was started with exactly that id, once, with the entry's
    //    option.
    let argv: Vec<String> = std::fs::read_to_string(&argv_file)
        .unwrap_or_else(|error| panic!("read the agent's arguments: {error}"))
        .lines()
        .map(str::to_string)
        .collect();
    log.note(&format!("agent argv: {argv:?}"));
    let options: Vec<usize> = argv
        .iter()
        .enumerate()
        .filter_map(|(index, argument)| (argument == "--session-id").then_some(index))
        .collect();
    assert_eq!(
        options.len(),
        1,
        "the agent must receive --session-id exactly once: {argv:?}"
    );
    assert_eq!(
        argv.get(options[0] + 1).map(String::as_str),
        Some(recorded.as_str()),
        "the agent's --session-id is the recorded native session id: {argv:?}"
    );

    // The capsule's arguments are the arguments passed: they name the same id.
    let capsule: serde_json::Value =
        serde_json::from_str(&world.obligation_column("launch_capsule_json", &session))
            .expect("the launch capsule is JSON");
    let arguments: Vec<String> = capsule["arguments"]
        .as_array()
        .expect("the capsule's arguments")
        .iter()
        .map(|argument| argument.as_str().unwrap_or_default().to_string())
        .collect();
    assert!(
        arguments
            .windows(2)
            .any(|pair| pair[0] == "--session-id" && pair[1] == recorded),
        "the capsule's arguments do not pass --session-id {recorded}: {arguments:?}"
    );

    // 4. Write-once: the same id again is accepted and changes nothing; a
    //    different id is refused, and the recorded one stays.
    let org_id = world.obligation_column("org_id", &session);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let db = world.open_sqlite_ledger().await;
        let tenant = ah_local_db::TenantContext::new(
            ah_local_db::TenantId::new(org_id.clone()).expect("the obligation's tenant"),
        );
        let store = ah_local_db::SessionObligationStore::for_database(&db, &tenant);
        let again = store.record_native_session_id(&session, &recorded).await;
        assert!(
            matches!(
                again,
                Ok(ah_local_db::NativeSessionIdRecording::AlreadyRecorded)
            ),
            "the recorded id offered again must be accepted unchanged: {again:?}"
        );
        let other = uuid::Uuid::new_v4().hyphenated().to_string();
        let refused = store.record_native_session_id(&session, &other).await;
        assert!(
            matches!(refused, Err(ah_local_db::Error::Conflict(_))),
            "a second, different native session id must be refused: {refused:?}"
        );
    });
    assert_eq!(
        world.obligation_column("native_session_id", &session),
        recorded,
        "the recorded native session id was replaced"
    );

    std::fs::write(&world.stop, "").expect("write the stop file");
}
