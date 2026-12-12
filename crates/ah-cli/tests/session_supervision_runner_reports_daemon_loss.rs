// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision M4, deliverable 6, end to end: a real runner's
//! reports through the loss and restart of its daemon (§3.3, operator
//! decisions 2026-11-25 and 2026-11-26; the settings are the `[supervision]`
//! keys of `specs/Configuration.md`).
//!
//! The launch is the real `ah claude --supervised --detach` through the
//! daemon (§3.2), with `supervision.report-spool = true` and
//! `supervision.heartbeat-interval = "10s"` in the host configuration the
//! daemon reads when it starts and hands the runner as its flags. Its runner
//! is the main process of its own transient unit `ah-runner-<id>-1.service`.
//!
//! `test_session_supervision_runner_reports_replay_after_daemon_loss`:
//!
//! 1. the first daemon stores the runner's heartbeat of the obligation's
//!    epoch (`session_obligations.latest_heartbeat_json`);
//! 2. after the daemon's `SIGKILL` the runner and its agent keep running, and
//!    the runner spools the reports it makes (`{session}.reports.jsonl`
//!    beside its manifest, owner-only) while nothing stores them;
//! 3. the restarted daemon adopts the runner, and the first report it stores
//!    is the one the runner kept, and spooled, while no daemon ran: the
//!    runner's replay after its re-registration, not a fresh heartbeat; the
//!    spool is emptied once it is written;
//! 4. the agent ends; the end record of the epoch is stored (the one the
//!    runner wrote to its manifest), and stays the stored report once the
//!    runner is gone; the delivered spool is gone with the runner.
//!
//! `test_session_supervision_end_record_spooled_while_daemon_absent`: the
//! agent ends while no daemon runs (§3.3 "What the spool is for", operator
//! decision 2026-12-09). The end record of the runner, which is then gone,
//! is the `ExecutionEndRecord` in its manifest (`containment.end`, §3.4),
//! where recovery (M5) reads it: the test asserts the manifest holds it,
//! before and after the daemon's restart, and that it is the end record the
//! runner reported. The runner also spools its `ended` report while no
//! daemon runs (§3.3 "Spool"); that spool is evidence only. No daemon has
//! to deliver it, and nothing the restarted daemon stores is asserted. It
//! stays while the session's obligation is open (§3.3 "Spool cleanup").
//!
//! What these tests cannot do with real processes, and where it is covered:
//! a second delivery of the same end record (the runner exits once it is
//! delivered, so it is never resent) and a heartbeat after the end record of
//! its epoch (the runner keeps its `ended` report and sends no heartbeat
//! after it) are driven against the real aggregator and ledger by
//! `ah-server`'s `test_session_supervision_completion_spool_replays_once`
//! and `ah-local-db`'s
//! `test_session_supervision_runner_report_is_stored_for_the_current_epoch`.
//!
//! The world (`common/supervised_daemon_world.rs`) is the real daemon,
//! launcher, runner and user manager. Stand-in, and why it is allowed: the
//! **agent** is a `sh` script behind the production `AH_CLAUDE_BINARY` seam,
//! because no provider is reachable from the test (no credentials, no
//! network). The only process the test signals is the daemon it started, by
//! the PID of its own unit's main process.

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

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_domain_types::session_supervision::{RunnerReport, RunnerReportKind};
use ah_process_output::ReliableOutput as _;
use ah_session_supervision::runner_reports::RunnerReportSpool;
use ah_session_supervision::session_oom::ExecutionEndRecord;
use failure_log::FailureLog;
use supervised_daemon_world::{
    PATIENCE, World, require_user_manager, start_ticks, unit_active, unit_main_pid,
};

const SUITE: &str = "session-supervision-runner-reports";

/// The heartbeat interval the host configuration sets. Long enough that the
/// report a restarted daemon stores first is the runner's replay and not a
/// fresh heartbeat: a fresh one comes only an interval later.
const HEARTBEAT: Duration = Duration::from_secs(10);

/// The host configuration: the spool on, the heartbeat every [`HEARTBEAT`].
const CONFIG: &str = "[supervision]\nreport-spool = true\nheartbeat-interval = \"10s\"\n";

fn now_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_millis())
        .expect("milliseconds fit u64")
}

/// One column of the session's obligation, as text (`NULL` when unset).
fn column(world: &World, column: &str, session: &str) -> String {
    world.obligation_column(column, session)
}

/// The report the daemon stored last for `session`, if any.
fn stored_report(world: &World, session: &str) -> Option<RunnerReport> {
    parse_stored(&column(world, "latest_heartbeat_json", session))
}

/// The report a `latest_heartbeat_json` text holds, if any (`NULL` holds none).
fn parse_stored(text: &str) -> Option<RunnerReport> {
    (text != "NULL").then(|| {
        RunnerReport::from_json(text.as_bytes())
            .unwrap_or_else(|error| panic!("the stored report {text} is not a report: {error}"))
    })
}

/// The latest report of the spool at `path`, if the file holds one.
fn spooled(path: &Path) -> Option<RunnerReport> {
    RunnerReportSpool::new(path.to_path_buf(), u64::MAX).latest().ok().flatten()
}

/// A supervised session the first daemon launched and stored a report of.
struct Launched {
    session: String,
    unit: String,
    runner_pid: u32,
    runner_start: u64,
    agent_pid: u32,
    agent_start: u64,
    epoch: u64,
    manifest: PathBuf,
    spool: PathBuf,
}

/// Start the daemon with [`CONFIG`], launch a supervised session, and wait
/// until the daemon stored the runner's first heartbeat (step 1).
fn launch(world: &mut World, log: &mut FailureLog) -> Launched {
    std::fs::write(world.world.ah_home().join("config.toml"), CONFIG)
        .expect("write the host configuration");
    world.start_daemon(log);
    let output = world
        .ah()
        .args(["claude", "--supervised", "--detach", "--no-sandbox"])
        .args(["--working-copy", "in-place", "--cwd"])
        .arg(&world.repo)
        .arg("say something")
        .reliable_output()
        .expect("run ah claude --supervised --detach");
    log.output("ah claude --supervised --detach", &output);
    assert!(
        output.status.success(),
        "the supervised launch failed; log: {}",
        log.path().display()
    );
    world.wait("the agent to start", PATIENCE, log, || {
        world.started_agent().is_some()
    });
    let (session, agent_pid) = world.started_agent().expect("the agent started");
    let unit = format!("ah-runner-{session}-1");
    world.units.0.push(unit.clone());
    let runner_pid = unit_main_pid(&unit).unwrap_or_else(|| {
        panic!(
            "no unit {unit}.service has a main process; log: {}",
            log.path().display()
        )
    });
    let mut obligation = None;
    world.wait("the obligation to be live", PATIENCE, log, || {
        obligation = world.obligation(&session);
        obligation.as_ref().is_some_and(|row| row.observed_execution == "live")
    });
    let obligation = obligation.expect("the obligation");
    log.note(&format!("obligation: {obligation:?}"));
    let epoch = u64::try_from(obligation.execution_epoch).expect("a positive epoch");
    let manifest = PathBuf::from(column(world, "runner_manifest_id", &session));
    let spool = RunnerReportSpool::path_for(
        manifest.parent().expect("the manifest's directory"),
        &session,
    );
    log.note(&format!(
        "session {session}, runner {runner_pid}, agent {agent_pid}, epoch {epoch}, manifest {}, \
         spool {}",
        manifest.display(),
        spool.display()
    ));

    // 1. The first daemon stores the runner's heartbeat of the epoch.
    world.wait("the first daemon to store a report", PATIENCE, log, || {
        stored_report(world, &session).is_some()
    });
    let first = stored_report(world, &session).expect("a stored report");
    log.note(&format!("first stored report: {first:?}"));
    assert_eq!(
        (
            first.kind,
            first.execution_epoch,
            first.runner_pid,
            first.session_id.as_str()
        ),
        (
            RunnerReportKind::Heartbeat,
            Some(epoch),
            runner_pid,
            session.as_str()
        ),
        "the first stored report is not the runner's heartbeat of the epoch; log: {}",
        log.path().display()
    );
    Launched {
        runner_start: start_ticks(runner_pid).expect("the runner's start time"),
        agent_start: start_ticks(agent_pid).expect("the agent's start time"),
        session,
        unit,
        runner_pid,
        agent_pid,
        epoch,
        manifest,
        spool,
    }
}

/// The end record the runner wrote to its manifest (`containment.end`).
fn manifest_end(manifest: &Path, log: &FailureLog) -> serde_json::Value {
    let text = std::fs::read(manifest).unwrap_or_else(|error| {
        panic!(
            "no runner manifest at {} ({error}); log: {}",
            manifest.display(),
            log.path().display()
        )
    });
    let manifest: serde_json::Value = serde_json::from_slice(&text).expect("the manifest is JSON");
    manifest["containment"]["end"].clone()
}

/// `value` read as the `ExecutionEndRecord` a runner writes (§3.4).
fn parse_end_record(value: &serde_json::Value, log: &FailureLog) -> ExecutionEndRecord {
    serde_json::from_value(value.clone()).unwrap_or_else(|error| {
        panic!(
            "{value} is not an execution end record ({error}); log: {}",
            log.path().display()
        )
    })
}

#[test]
fn test_session_supervision_runner_reports_replay_after_daemon_loss() {
    const NAME: &str = "test_session_supervision_runner_reports_replay_after_daemon_loss";
    let mut log = FailureLog::new(SUITE, NAME);
    require_user_manager();
    let mut world = World::new("ahrr");
    let launched = launch(&mut world, &mut log);
    let session = launched.session.clone();

    // 2. The daemon goes; the runner keeps running and spools its reports.
    let at_loss = column(&world, "latest_heartbeat_json", &session);
    let killed_at = world.kill_daemon(&mut log);
    world.wait(
        "the runner to spool a report made while no daemon runs",
        PATIENCE,
        &mut log,
        || {
            spooled(&launched.spool).is_some_and(|report| {
                report.kind == RunnerReportKind::Heartbeat && report.sent_at_ms >= killed_at
            })
        },
    );
    let in_spool = spooled(&launched.spool).expect("a spooled report");
    let mode = std::fs::metadata(&launched.spool)
        .expect("the spool's metadata")
        .permissions()
        .mode();
    log.note(&format!(
        "spooled while the daemon is absent: {in_spool:?}, mode {mode:o}"
    ));
    assert_eq!(
        (in_spool.execution_epoch, in_spool.runner_pid),
        (Some(launched.epoch), launched.runner_pid),
        "the spooled report is not the runner's of the epoch; log: {}",
        log.path().display()
    );
    assert_eq!(
        mode & 0o077,
        0,
        "the spool is readable by others; log: {}",
        log.path().display()
    );
    assert_eq!(
        (
            start_ticks(launched.runner_pid),
            start_ticks(launched.agent_pid),
            unit_active(&launched.unit)
        ),
        (
            Some(launched.runner_start),
            Some(launched.agent_start),
            true
        ),
        "the runner or its agent died with the daemon; log: {}",
        log.path().display()
    );
    assert_eq!(
        column(&world, "latest_heartbeat_json", &session),
        at_loss,
        "a report was stored while no daemon ran; log: {}",
        log.path().display()
    );

    // 3. The daemon starts again; the first report it stores is the runner's
    //    replay: the report its spool held last when the replay emptied it.
    //    A watcher reads the spool until it first finds it gone (the spool is
    //    emptied only once a report was written to a daemon); a fresh
    //    heartbeat is appended and emptied again within the same write, so
    //    the last report the watcher saw is the one the runner kept while no
    //    daemon ran.
    let watching = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let watcher = {
        let spool = launched.spool.clone();
        let watching = std::sync::Arc::clone(&watching);
        std::thread::spawn(move || {
            let mut last = None;
            while watching.load(std::sync::atomic::Ordering::SeqCst) {
                match spooled(&spool) {
                    Some(report) => last = Some(report),
                    None if !spool.exists() && last.is_some() => return (last, true),
                    None => {}
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            (last, false)
        })
    };
    let restarted_at = now_ms();
    world.start_daemon(&mut log);
    let deadline = std::time::Instant::now() + PATIENCE;
    let replayed = loop {
        // One read: the report compared with the one at the loss is the
        // report returned. Reading the column again to compare would race a
        // store between the two reads and return the report from before it.
        let text = column(&world, "latest_heartbeat_json", &session);
        if text != at_loss {
            if let Some(report) = parse_stored(&text) {
                break report;
            }
        }
        if std::time::Instant::now() >= deadline {
            world.note_diagnostics(&mut log);
            panic!(
                "the restarted daemon stored no report of the runner; log: {}",
                log.path().display()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    log.note(&format!(
        "first report the restarted daemon stored (restarted at {restarted_at}): {replayed:?}"
    ));
    assert_eq!(
        (replayed.kind, replayed.execution_epoch, replayed.runner_pid),
        (
            RunnerReportKind::Heartbeat,
            Some(launched.epoch),
            launched.runner_pid
        ),
        "the restarted daemon stored another runner's or epoch's report; log: {}",
        log.path().display()
    );
    world.wait(
        "the delivered spool to be emptied",
        HEARTBEAT * 3,
        &mut log,
        || watcher.is_finished(),
    );
    watching.store(false, std::sync::atomic::Ordering::SeqCst);
    let (last_spooled, emptied) = watcher.join().expect("the spool watcher");
    log.note(&format!(
        "last report in the spool before it was emptied: {last_spooled:?}"
    ));
    assert!(
        emptied,
        "the spool was not emptied once a report was delivered; log: {}",
        log.path().display()
    );
    assert!(
        replayed.sent_at_ms >= killed_at,
        "the first report the restarted daemon stored was made at {}, before the daemon's loss \
         at {killed_at}; log: {}",
        replayed.sent_at_ms,
        log.path().display()
    );
    assert_eq!(
        Some(&replayed),
        last_spooled.as_ref(),
        "the first report the restarted daemon stored is not the one the runner kept while no \
         daemon ran: it is not the runner's replay; log: {}",
        log.path().display()
    );

    // 4. The agent ends: the end record of the epoch is stored and stays.
    std::fs::write(&world.stop, b"").expect("write the stop file");
    world.wait("the end record to be stored", PATIENCE, &mut log, || {
        stored_report(&world, &session).is_some_and(|report| report.kind == RunnerReportKind::Ended)
    });
    world.wait("the runner unit to end", PATIENCE, &mut log, || {
        !unit_active(&launched.unit)
    });
    let ended = stored_report(&world, &session).expect("the stored end record");
    let ended_at = column(&world, "latest_heartbeat_at", &session);
    let end = manifest_end(&launched.manifest, &log);
    log.note(&format!(
        "stored end record at {ended_at}: {ended:?}; manifest end {end}"
    ));
    assert_eq!(
        (ended.execution_epoch, ended.runner_pid, ended.end.as_ref()),
        (Some(launched.epoch), launched.runner_pid, Some(&end)),
        "the stored end record is not the runner's end record of the epoch; log: {}",
        log.path().display()
    );
    assert!(
        !end.is_null(),
        "the runner wrote no end record to its manifest; log: {}",
        log.path().display()
    );
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        (
            stored_report(&world, &session),
            column(&world, "latest_heartbeat_at", &session)
        ),
        (Some(ended), ended_at),
        "the end record was replaced or stored again; log: {}",
        log.path().display()
    );
    assert!(
        !launched.spool.exists(),
        "the delivered spool outlived its runner; log: {}",
        log.path().display()
    );
    log.note(&format!(
        "obligation at the end: {:?}",
        world.obligation(&session)
    ));
}

#[test]
fn test_session_supervision_end_record_spooled_while_daemon_absent() {
    const NAME: &str = "test_session_supervision_end_record_spooled_while_daemon_absent";
    let mut log = FailureLog::new(SUITE, NAME);
    require_user_manager();
    let mut world = World::new("ahre");
    let launched = launch(&mut world, &mut log);
    let session = launched.session.clone();
    let at_loss = column(&world, "latest_heartbeat_json", &session);
    world.kill_daemon(&mut log);

    // The agent ends while no daemon runs: the runner spools its end record
    // and exits.
    std::fs::write(&world.stop, b"").expect("write the stop file");
    world.wait("the runner unit to end", PATIENCE, &mut log, || {
        !unit_active(&launched.unit)
    });
    let end = manifest_end(&launched.manifest, &log);
    let in_spool = spooled(&launched.spool);
    log.note(&format!(
        "spool after the runner exited: {in_spool:?}; manifest end {end}"
    ));
    let in_spool = in_spool.unwrap_or_else(|| {
        panic!(
            "the runner left no spooled report at {}; log: {}",
            launched.spool.display(),
            log.path().display()
        )
    });
    assert!(
        !end.is_null(),
        "the runner wrote no end record to its manifest; log: {}",
        log.path().display()
    );
    assert_eq!(
        (
            in_spool.kind,
            in_spool.execution_epoch,
            in_spool.runner_pid,
            in_spool.end.as_ref()
        ),
        (
            RunnerReportKind::Ended,
            Some(launched.epoch),
            launched.runner_pid,
            Some(&end)
        ),
        "the spool does not hold the runner's end record of the epoch; log: {}",
        log.path().display()
    );
    assert_eq!(
        column(&world, "latest_heartbeat_json", &session),
        at_loss,
        "a report was stored while no daemon ran; log: {}",
        log.path().display()
    );

    // The manifest holds the end record of the gone runner: an
    // `ExecutionEndRecord`, the one the runner reported (§3.3 "What the
    // spool is for", §3.4). Recovery reads it from there.
    let end_record = parse_end_record(&end, &log);
    let reported = in_spool.end.as_ref().map(|reported| parse_end_record(reported, &log));
    assert_eq!(
        reported.as_ref(),
        Some(&end_record),
        "the manifest's end record is not the one the runner reported; log: {}",
        log.path().display()
    );

    // The daemon starts again. The spool is evidence only: whether the
    // daemon stores anything of it is not asserted. The end record stays in
    // the manifest, and the undelivered spool of an open obligation stays
    // (§3.3 "Spool cleanup").
    world.start_daemon(&mut log);
    std::thread::sleep(HEARTBEAT * 2);
    log.note(&format!(
        "after the restart (not asserted): stored {:?}; obligation {:?}",
        stored_report(&world, &session),
        world.obligation(&session)
    ));
    let after_restart = manifest_end(&launched.manifest, &log);
    assert_eq!(
        parse_end_record(&after_restart, &log),
        end_record,
        "the manifest's end record changed after the daemon's restart; log: {}",
        log.path().display()
    );
    assert_eq!(
        spooled(&launched.spool).as_ref(),
        Some(&in_spool),
        "the undelivered spool of an open obligation was not kept as evidence; log: {}",
        log.path().display()
    );
}
