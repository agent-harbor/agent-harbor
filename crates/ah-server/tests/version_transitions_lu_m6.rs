// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the daemon does with a runner's upgrade frames: the epoch advance at
//! the fence and the `SessionExecutionProfileChanged` event at the adoption
//! (`specs/Live-Upgrades.md` § Stop and resume, "What the daemon does with the
//! runner's frames"; § Version transitions are a light profile transition;
//! `milestones/Live-Upgrades.milestones.org` LU-M6).
//!
//! Every scenario runs the real [`RecordingAggregator`] on a real socket over
//! a real (in-memory SQLite) daemon database and a real recordings directory,
//! and reads the result from the places a consumer reads it: the durable
//! epoch store and the session's `events.ahr`.
//!
//! The one stand-in is the runner. The test writes the frames a runner sends
//! (`RunnerReplacing`, `UpgradePrepared`, the `session.upgrade.*`
//! observations) by hand on a connection it registers as the old or the new
//! runner would, because those frames are the wire contract under test; the
//! runner's side of them has its own end-to-end tests
//! (`ah-cli/tests/runner_upgrade_resume_lu_m6.rs`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_core::task_manager_wire::{
    RegisterSessionPayload, RunnerReplacingPayload, SessionEventSeqPayload, TaskManagerMessage,
    UpgradePreparedPayload,
};
use ah_domain_types::{SESSION_EXECUTION_PROFILE_CHANGED_EVENT, SessionExecutionProfileChanged};
use ah_ipc::{BoxedIpcStream, IpcListener};
use ah_local_db::{
    Database, EffectKind, FenceDecision, SessionEpoch, SessionEpochStore, SessionEventStore,
};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_rest_server::ahr_events::{events_ahr_path, reconstruct_session_events};
use ah_server::recorder::RecordingAggregator;
use ah_server::version_transitions::TransitionRequest;

const SESSION: &str = "ah-lu-m6-s1";

/// A daemon: the aggregator, its database and recordings directory, and the
/// socket the runners connect to.
struct Daemon {
    dir: tempfile::TempDir,
    db: Database,
    aggregator: RecordingAggregator,
    socket: PathBuf,
    accept: tokio::task::JoinHandle<()>,
}

impl Daemon {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_in_memory().await.unwrap();
        Self::start_over(dir, db, "agg.sock").await
    }

    /// A daemon over the recordings directory and database a previous one left.
    async fn start_over(dir: tempfile::TempDir, db: Database, socket_name: &str) -> Self {
        let aggregator = RecordingAggregator::with_recordings_index_and_graces_for_tests(
            dir.path().to_path_buf(),
            Some(db.pool().clone()),
            Duration::from_secs(3600),
            Duration::from_secs(3600),
        );
        let socket = dir.path().join(socket_name);
        let mut listener = IpcListener::bind(&socket).unwrap();
        let served = aggregator.clone();
        let accept = tokio::spawn(async move {
            while let Ok((stream, peer)) = listener.accept_with_peer().await {
                let served = served.clone();
                tokio::spawn(async move {
                    let _ = served.handle_connection_from(stream, peer).await;
                });
            }
        });
        Self {
            dir,
            db,
            aggregator,
            socket,
            accept,
        }
    }

    /// The daemon going away: its connections close, its database and
    /// recordings stay.
    fn stop(self) -> (tempfile::TempDir, Database) {
        self.accept.abort();
        (self.dir, self.db)
    }

    /// A runner's event connection: registered for the session, as a recorder
    /// registers its event producer.
    async fn runner(&self) -> BoxedIpcStream {
        let mut stream = ah_ipc::connect(&self.socket).await.unwrap();
        TaskManagerMessage::RegisterSession(RegisterSessionPayload {
            session_id: SESSION.as_bytes().to_vec(),
            last_event_seq: 0,
        })
        .write_to(&mut stream)
        .await
        .unwrap();
        stream
    }

    fn epochs(&self) -> SessionEpochStore<'_> {
        SessionEpochStore::new(self.db.pool())
    }

    async fn epoch(&self) -> i64 {
        self.epochs().current(SESSION).await.unwrap().value()
    }

    /// Wait until the durable epoch is `expected`.
    async fn wait_epoch(&self, expected: i64) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let epoch = self.epoch().await;
            if epoch == expected {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the epoch is {epoch}, expected {expected}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn events(&self) -> Vec<SessionEvent> {
        events_of(self.dir.path())
    }

    /// The payloads of the observations named `name`, in order.
    fn observations(&self, name: &str) -> Vec<serde_json::Value> {
        observations_in(&self.events(), name)
    }

    /// Wait until the recording holds `count` observations named `name`.
    async fn wait_observations(&self, name: &str, count: usize) -> Vec<serde_json::Value> {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let found = self.observations(name);
            if found.len() >= count {
                return found;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{name}: found {} of {count}",
                found.len()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Let what is in flight on the aggregator settle: the profile change is
    /// not there when it is not coming.
    async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

fn events_of(dir: &Path) -> Vec<SessionEvent> {
    let path = events_ahr_path(dir, SESSION);
    if !path.exists() {
        return Vec::new();
    }
    reconstruct_session_events(&path).unwrap_or_default()
}

fn observations_in(events: &[SessionEvent], name: &str) -> Vec<serde_json::Value> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::SessionActivityObservation(o) if o.name == name.as_bytes() => {
                Some(serde_json::from_slice(&o.payload).unwrap())
            }
            _ => None,
        })
        .collect()
}

async fn send(stream: &mut BoxedIpcStream, message: TaskManagerMessage) {
    message.write_to(stream).await.unwrap();
}

fn observation(name: &str, payload: serde_json::Value) -> TaskManagerMessage {
    TaskManagerMessage::SessionEvent(SessionEvent::session_activity_observation(
        name,
        payload.to_string(),
        1,
    ))
}

fn replacing(generation: u64) -> TaskManagerMessage {
    TaskManagerMessage::RunnerReplacing(RunnerReplacingPayload::upgrade(generation, "2.1.312", "?"))
}

fn completed() -> TaskManagerMessage {
    observation(
        "session.upgrade.completed",
        serde_json::json!({ "from": "2.1.312", "to": "2.1.320" }),
    )
}

fn request() -> TransitionRequest {
    TransitionRequest {
        target_agent: "/new/claude".to_string(),
        target_runner: "/new-ah/bin/ah".to_string(),
        from_agent_executable: Some("/old/claude".to_string()),
        from_runner: Some("/old-ah".to_string()),
        to_runner: Some("/new-ah".to_string()),
    }
}

/// The profile changes the recording holds.
fn profile_changes(daemon: &Daemon) -> Vec<SessionExecutionProfileChanged> {
    daemon
        .observations(SESSION_EXECUTION_PROFILE_CHANGED_EVENT)
        .into_iter()
        .map(|payload| serde_json::from_value(payload).unwrap())
        .collect()
}

/// A transition appends one profile change per part that moved (the agent, and
/// the runner when its build moved too), under the epoch of its fence, at the
/// adoption and not before; and the epoch advances once, at the fence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn version_transition_appends_profile_change_and_new_epoch() {
    let daemon = Daemon::start().await;
    daemon.aggregator.version_transitions().note_requested(SESSION, request());
    let mut old_runner = daemon.runner().await;
    send(
        &mut old_runner,
        TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1)),
    )
    .await;
    assert_eq!(
        daemon.epoch().await,
        0,
        "a session that never fenced is at the initial epoch"
    );

    // The fence is the epoch advance.
    send(&mut old_runner, replacing(1)).await;
    daemon.wait_epoch(1).await;
    let fenced = daemon.wait_observations("session.upgrade.fenced", 1).await;
    // The record carries what a daemon that restarts needs to adopt later.
    let mut record = fenced[0].clone();
    assert_eq!(record["request"]["target_agent"], "/new/claude");
    record.as_object_mut().unwrap().remove("request");
    assert_eq!(
        record,
        serde_json::json!({ "generation": 1, "epoch": 1, "from": "2.1.312", "to": "?" })
    );
    assert!(
        profile_changes(&daemon).is_empty(),
        "the profile change is the adoption's, not the fence's"
    );

    // The successor confirms its resume: the daemon adopts it.
    let mut new_runner = daemon.runner().await;
    send(&mut new_runner, completed()).await;
    daemon.wait_observations(SESSION_EXECUTION_PROFILE_CHANGED_EVENT, 2).await;
    let changes = profile_changes(&daemon);
    assert_eq!(
        changes.len(),
        2,
        "one for the agent and one for the runner: {changes:?}"
    );
    let agent = &changes[0];
    assert_eq!(
        serde_json::to_value(agent).unwrap(),
        serde_json::json!({
            "kind": "version",
            "subject": "agent",
            "from": { "version": "2.1.312", "executable": "/old/claude" },
            "to": { "version": "2.1.320", "executable": "/new/claude" },
            "epoch": 1,
        })
    );
    assert_eq!(
        serde_json::to_value(&changes[1]).unwrap(),
        serde_json::json!({
            "kind": "version",
            "subject": "runner",
            "from": { "version": "/old-ah", "executable": null },
            "to": { "version": "/new-ah", "executable": "/new-ah/bin/ah" },
            "epoch": 1,
        })
    );
    assert_eq!(
        daemon.epoch().await,
        1,
        "the transition advanced the epoch exactly once"
    );

    // The adoption is not repeated by a second `completed` (a frame sent twice).
    send(&mut new_runner, completed()).await;
    daemon.settle().await;
    assert_eq!(profile_changes(&daemon).len(), 2);
    assert_eq!(daemon.epoch().await, 1);
}

/// A transition that moves no runner build appends the agent's change only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transition_that_keeps_the_runner_build_appends_the_agent_change_only() {
    let daemon = Daemon::start().await;
    let mut same_build = request();
    same_build.to_runner = same_build.from_runner.clone();
    daemon.aggregator.version_transitions().note_requested(SESSION, same_build);
    let mut old_runner = daemon.runner().await;
    send(&mut old_runner, replacing(1)).await;
    daemon.wait_epoch(1).await;
    let mut new_runner = daemon.runner().await;
    send(&mut new_runner, completed()).await;
    daemon.wait_observations(SESSION_EXECUTION_PROFILE_CHANGED_EVENT, 1).await;
    daemon.settle().await;
    let changes = profile_changes(&daemon);
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(
        serde_json::to_value(&changes[0]).unwrap()["subject"],
        "agent"
    );
}

/// A `RunnerReplacing` that arrives twice for one open fence (a frame
/// delivered twice) advances the epoch once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_fence_advances_the_epoch_once() {
    let daemon = Daemon::start().await;
    let mut runner = daemon.runner().await;
    send(&mut runner, replacing(1)).await;
    send(&mut runner, replacing(1)).await;
    daemon.wait_epoch(1).await;
    daemon.settle().await;
    assert_eq!(daemon.epoch().await, 1);
    assert_eq!(daemon.observations("session.upgrade.fenced").len(), 1);
}

/// After the fence the old runner's epoch is stale at the authoritative sink:
/// the durable store rejects it, and a durable append under it writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_epoch_write_after_the_fence_is_rejected() {
    let daemon = Daemon::start().await;
    let before = SessionEpoch::new(daemon.epoch().await);
    let mut runner = daemon.runner().await;
    send(&mut runner, replacing(1)).await;
    daemon.wait_epoch(1).await;

    assert!(
        matches!(
            daemon.epochs().admit(SESSION, before).await.unwrap(),
            FenceDecision::RejectedStale { .. }
        ),
        "the epoch the old runner ran under is below the fence's"
    );
    let events = SessionEventStore::new(daemon.db.pool());
    let appended = events
        .append_session_fenced(
            &daemon.epochs(),
            SESSION,
            before,
            EffectKind::DurableSessionOutput,
            "stale",
            Some("{}"),
        )
        .await
        .unwrap();
    assert_eq!(appended, None, "a stale write is a no-op");
    assert!(events.read_after(SESSION, 0).await.unwrap().is_empty());
    let current = events
        .append_session_fenced(
            &daemon.epochs(),
            SESSION,
            SessionEpoch::new(1),
            EffectKind::DurableSessionOutput,
            "current",
            Some("{}"),
        )
        .await
        .unwrap();
    assert!(current.is_some(), "the fence's epoch is admitted");
}

/// A successor that was rolled back cannot adopt itself later: the rollback is
/// yet another epoch, so a `completed` under the fence's epoch appends no
/// profile change, and the rollback appends its own (`rollback: true`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rolled_back_transition_adds_an_epoch_and_a_rollback_event_and_a_late_adoption_is_rejected()
 {
    let daemon = Daemon::start().await;
    daemon.aggregator.version_transitions().note_requested(SESSION, request());
    let mut old_runner = daemon.runner().await;
    send(&mut old_runner, replacing(1)).await;
    daemon.wait_epoch(1).await;

    send(
        &mut old_runner,
        observation(
            "session.upgrade.rolled_back",
            serde_json::json!({ "reason": "resume-not-confirmed" }),
        ),
    )
    .await;
    daemon.wait_epoch(2).await;
    daemon.wait_observations(SESSION_EXECUTION_PROFILE_CHANGED_EVENT, 1).await;
    // The session shows the failed upgrade (`failed (<reason>)`) once the
    // rollback is accepted, until a new request or fence clears it.
    assert_eq!(
        daemon.aggregator.upgrade_frames().failure(SESSION).as_deref(),
        Some("resume-not-confirmed"),
        "a rolled-back session reads as a failed upgrade"
    );
    let changes = profile_changes(&daemon);
    let rollback = changes.iter().find(|c| c.rollback).expect("a rollback event");
    assert_eq!(rollback.epoch, 2);
    assert_eq!(rollback.reason.as_deref(), Some("resume-not-confirmed"));
    assert_eq!(
        rollback.from.executable.as_deref(),
        Some("/new/claude"),
        "from what failed"
    );
    assert_eq!(
        rollback.to.executable.as_deref(),
        Some("/old/claude"),
        "to the restored source"
    );

    // The failed successor's `completed` arrives late.
    let mut zombie = daemon.runner().await;
    send(&mut zombie, completed()).await;
    daemon.settle().await;
    let after = profile_changes(&daemon);
    assert!(
        after.iter().all(|c| c.rollback),
        "a superseded successor appended a transition: {after:?}"
    );
    assert_eq!(
        daemon.epoch().await,
        2,
        "the late adoption advanced nothing"
    );
}

/// An adoption under an epoch that was superseded while the fence stood (a
/// recovery advanced the epoch, `RestartCoordinator`'s bump) appends nothing:
/// the admission is against the durable epoch, not the daemon's memory of the
/// fence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_adoption_under_a_superseded_epoch_is_rejected() {
    let daemon = Daemon::start().await;
    let mut old_runner = daemon.runner().await;
    send(&mut old_runner, replacing(1)).await;
    daemon.wait_epoch(1).await;
    assert_eq!(daemon.epochs().bump(SESSION).await.unwrap().value(), 2);
    let mut new_runner = daemon.runner().await;
    send(&mut new_runner, completed()).await;
    daemon.settle().await;
    assert!(
        profile_changes(&daemon).is_empty(),
        "a stale adoption appended a change"
    );
    assert_eq!(daemon.epoch().await, 2);
}

/// An abort after the fence withdraws it: the epoch the fence granted stays,
/// no profile change is appended, the reason is kept for the session, and the
/// retry's fence is a new one (one more epoch) whose completion appends the
/// transition's one event. Epochs count fences; events count transitions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_abort_after_the_fence_withdraws_it_and_a_retry_does_not_double_count() {
    let daemon = Daemon::start().await;
    daemon.aggregator.version_transitions().note_requested(SESSION, request());
    let frames = daemon.aggregator.upgrade_frames();
    let mut runner = daemon.runner().await;

    send(&mut runner, replacing(1)).await;
    daemon.wait_epoch(1).await;
    send(
        &mut runner,
        TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::aborted(
            "composer-not-cleared",
        )),
    )
    .await;
    wait_for(|| frames.failure(SESSION).is_some()).await;
    assert_eq!(
        frames.failure(SESSION).as_deref(),
        Some("composer-not-cleared")
    );
    daemon.settle().await;
    assert_eq!(
        daemon.epoch().await,
        1,
        "the abort advanced nothing a second time"
    );
    assert!(profile_changes(&daemon).is_empty(), "no version changed");

    // The same fence announced again after the abort is the retry's: a new
    // fence, one more epoch.
    send(&mut runner, replacing(1)).await;
    daemon.wait_epoch(2).await;
    assert_eq!(frames.failure(SESSION), None, "a fence clears the failure");
    let mut new_runner = daemon.runner().await;
    send(&mut new_runner, completed()).await;
    daemon.wait_observations(SESSION_EXECUTION_PROFILE_CHANGED_EVENT, 1).await;
    daemon.settle().await;
    let changes = profile_changes(&daemon);
    assert_eq!(
        changes
            .iter()
            .filter(|c| c.subject == ah_domain_types::ProfileSubject::Agent)
            .count(),
        1,
        "one transition, one agent event: {changes:?}"
    );
    assert!(changes.iter().all(|c| c.epoch == 2));
    assert_eq!(daemon.epoch().await, 2);
}

/// An abort for input is the runner's own retry, not a failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_abort_for_input_is_not_a_failure() {
    let daemon = Daemon::start().await;
    let frames = daemon.aggregator.upgrade_frames();
    let mut runner = daemon.runner().await;
    send(
        &mut runner,
        TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::aborted("input")),
    )
    .await;
    wait_for(|| frames.get(SESSION).and_then(|f| f.prepared).is_some()).await;
    assert_eq!(frames.failure(SESSION), None);
}

/// A new request for the session (another pending change, or `ah upgrade`)
/// clears the failure the last one left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_request_clears_the_failure_of_the_last_one() {
    let daemon = Daemon::start().await;
    let frames = daemon.aggregator.upgrade_frames();
    let mut runner = daemon.runner().await;
    send(
        &mut runner,
        TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::aborted("quit-unknown")),
    )
    .await;
    wait_for(|| frames.failure(SESSION).is_some()).await;
    daemon.aggregator.version_transitions().note_requested(SESSION, request());
    assert_eq!(frames.failure(SESSION), None);
}

/// A daemon that restarts between the fence and `resumed` adopts the successor
/// under the epoch the first daemon granted, from the recording's record of the
/// fence: no second advance, one event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_restart_between_the_fence_and_resumed_loses_neither_the_epoch_nor_the_event() {
    let first = Daemon::start().await;
    first.aggregator.version_transitions().note_requested(SESSION, request());
    let mut old_runner = first.runner().await;
    send(&mut old_runner, replacing(1)).await;
    first.wait_epoch(1).await;
    first.wait_observations("session.upgrade.fenced", 1).await;
    drop(old_runner);
    let (dir, db) = first.stop();

    let second = Daemon::start_over(dir, db, "agg2.sock").await;
    assert_eq!(second.epoch().await, 1, "the epoch is durable");
    let mut new_runner = second.runner().await;
    send(&mut new_runner, completed()).await;
    second.wait_observations(SESSION_EXECUTION_PROFILE_CHANGED_EVENT, 1).await;
    second.settle().await;
    let changes = profile_changes(&second);
    assert!(!changes.is_empty());
    assert!(changes.iter().all(|c| c.epoch == 1), "{changes:?}");
    assert_eq!(
        changes
            .iter()
            .filter(|c| c.subject == ah_domain_types::ProfileSubject::Agent)
            .count(),
        1
    );
    assert_eq!(second.epoch().await, 1, "no second advance");
    // What the first daemon asked for travelled in the recording's record of
    // the fence, with the versions the frames carried.
    let agent = changes
        .iter()
        .find(|c| c.subject == ah_domain_types::ProfileSubject::Agent)
        .unwrap();
    assert_eq!(agent.from.version.as_deref(), Some("2.1.312"));
    assert_eq!(agent.to.version.as_deref(), Some("2.1.320"));
    assert_eq!(agent.to.executable.as_deref(), Some("/new/claude"));
    assert_eq!(agent.from.executable.as_deref(), Some("/old/claude"));
}

/// A `RunnerReplacing` frame that went while no daemon was there is not
/// resent: the `completed` then fences and adopts at once, one advance and one
/// event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_adoption_without_a_seen_fence_fences_and_adopts_once() {
    let daemon = Daemon::start().await;
    let mut new_runner = daemon.runner().await;
    send(&mut new_runner, completed()).await;
    daemon.wait_observations(SESSION_EXECUTION_PROFILE_CHANGED_EVENT, 1).await;
    daemon.settle().await;
    let changes = profile_changes(&daemon);
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].epoch, 1);
    assert_eq!(daemon.epoch().await, 1);
}

/// A resume that is not confirmed closes the fence and appends no profile
/// change: the version did not change, and the closed fence cannot be adopted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_resume_closes_the_fence_without_a_profile_change() {
    let daemon = Daemon::start().await;
    let mut old_runner = daemon.runner().await;
    send(&mut old_runner, replacing(1)).await;
    daemon.wait_epoch(1).await;
    send(
        &mut old_runner,
        observation(
            "session.upgrade.failed",
            serde_json::json!({ "reason": "resume-not-confirmed" }),
        ),
    )
    .await;
    daemon.settle().await;
    assert!(profile_changes(&daemon).is_empty());
    assert_eq!(daemon.epoch().await, 1);
}

/// The rollback follows a resume that was not confirmed (`session.upgrade.failed`
/// first, `session.upgrade.rolled_back` after it): it is accepted, once, with its
/// epoch and event, and a late `completed` of the failed successor adopts nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rollback_after_a_failed_resume_is_accepted_once() {
    let daemon = Daemon::start().await;
    daemon.aggregator.version_transitions().note_requested(SESSION, request());
    let mut old_runner = daemon.runner().await;
    send(&mut old_runner, replacing(1)).await;
    daemon.wait_epoch(1).await;
    send(
        &mut old_runner,
        observation(
            "session.upgrade.failed",
            serde_json::json!({ "reason": "resume-not-confirmed" }),
        ),
    )
    .await;
    let rolled_back = || {
        observation(
            "session.upgrade.rolled_back",
            serde_json::json!({ "reason": "resume-not-confirmed" }),
        )
    };
    send(&mut old_runner, rolled_back()).await;
    daemon.wait_epoch(2).await;
    daemon.wait_observations(SESSION_EXECUTION_PROFILE_CHANGED_EVENT, 1).await;
    // The same rollback again, and the failed successor's adoption.
    send(&mut old_runner, rolled_back()).await;
    let mut zombie = daemon.runner().await;
    send(&mut zombie, completed()).await;
    daemon.settle().await;
    let changes = profile_changes(&daemon);
    assert!(
        !changes.is_empty() && changes.iter().all(|c| c.rollback),
        "{changes:?}"
    );
    assert_eq!(
        changes
            .iter()
            .filter(|c| c.subject == ah_domain_types::ProfileSubject::Agent)
            .count(),
        1
    );
    assert!(changes.iter().all(|c| c.epoch == 2));
    assert_eq!(daemon.epoch().await, 2, "one rollback, one advance");
}

/// A daemon that went away between recording the fence and advancing the epoch
/// (the record is written first) finds the record at the adoption and brings the
/// epoch up to it: one advance in all, not a second for a fence it did not see.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_recorded_before_the_epoch_advanced_is_recovered_without_a_second_advance() {
    let first = Daemon::start().await;
    let mut old_runner = first.runner().await;
    // What the crash window leaves: the record, and no advance.
    send(
        &mut old_runner,
        observation(
            "session.upgrade.fenced",
            serde_json::json!({ "generation": 1, "epoch": 1, "from": "2.1.312", "to": "?" }),
        ),
    )
    .await;
    first.wait_observations("session.upgrade.fenced", 1).await;
    assert_eq!(first.epoch().await, 0, "the advance did not happen");
    drop(old_runner);
    let (dir, db) = first.stop();

    let second = Daemon::start_over(dir, db, "agg2.sock").await;
    let mut new_runner = second.runner().await;
    send(&mut new_runner, completed()).await;
    second.wait_observations(SESSION_EXECUTION_PROFILE_CHANGED_EVENT, 1).await;
    second.settle().await;
    let changes = profile_changes(&second);
    assert!(changes.iter().all(|c| c.epoch == 1), "{changes:?}");
    assert_eq!(
        second.epoch().await,
        1,
        "brought up to the record, not past it"
    );
}

/// A recording the daemon cannot read leaves a session's fence unknown, not
/// "never fenced": the adoption decides nothing (it would fence again and
/// advance the epoch a second time), and decides once the recording reads.
// Unix-only: the recording is made unreadable with mode 0o000, which has no Windows equivalent.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_recording_does_not_read_as_never_fenced() {
    use std::os::unix::fs::PermissionsExt;
    let first = Daemon::start().await;
    let mut old_runner = first.runner().await;
    send(&mut old_runner, replacing(1)).await;
    first.wait_epoch(1).await;
    first.wait_observations("session.upgrade.fenced", 1).await;
    drop(old_runner);
    let (dir, db) = first.stop();
    let recording = events_ahr_path(dir.path(), SESSION);
    std::fs::set_permissions(&recording, std::fs::Permissions::from_mode(0o000)).unwrap();

    let second = Daemon::start_over(dir, db, "agg2.sock").await;
    let mut new_runner = second.runner().await;
    send(&mut new_runner, completed()).await;
    second.settle().await;
    assert_eq!(
        second.epoch().await,
        1,
        "an unreadable recording advanced the epoch"
    );

    std::fs::set_permissions(&recording, std::fs::Permissions::from_mode(0o644)).unwrap();
    send(&mut new_runner, completed()).await;
    second.wait_observations(SESSION_EXECUTION_PROFILE_CHANGED_EVENT, 1).await;
    assert!(profile_changes(&second).iter().all(|c| c.epoch == 1));
    assert_eq!(second.epoch().await, 1);
}

/// The events of a session continue across runner generations: the new
/// runner's sequence starts after the old one's last emitted frame sequence
/// (the final manifest's `last_emitted_frame_seq`), so the daemon, which drops
/// a sequence it has seen, keeps every event of both and none twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_continue_across_runner_generations() {
    let daemon = Daemon::start().await;
    let log = |n: u64| {
        SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            format!("event {n}"),
            None,
            n,
        )
    };
    let numbered = |seq: u64, event: &SessionEvent| {
        TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(seq, event))
    };

    // The old runner: events 1..=5, then its final manifest says 5.
    let mut old_runner = daemon.runner().await;
    for n in 1..=5 {
        send(&mut old_runner, numbered(n, &log(n))).await;
    }
    let last_emitted_frame_seq = 5;
    wait_for(|| messages_of(&daemon.events()).len() >= 5).await;
    // The old runner closes its connection before the new one starts, as the
    // hand-over does: the daemon closes a session's writer when a connection
    // ends, and a connection that closes while the next one writes is not what
    // this test is about.
    drop(old_runner);
    daemon.settle().await;

    // The new runner continues from the manifest: its events are 6..=8.
    let mut new_runner = daemon.runner().await;
    for n in 1..=3 {
        let seq = last_emitted_frame_seq + n;
        send(&mut new_runner, numbered(seq, &log(5 + n))).await;
    }
    wait_for(|| messages_of(&daemon.events()).len() >= 8).await;
    daemon.settle().await;
    assert_eq!(
        messages_of(&daemon.events()),
        (1..=8).map(|n| format!("event {n}")).collect::<Vec<_>>(),
        "none dropped, none duplicated, in order"
    );
}

/// What the continuation is for: a new runner that numbered from 1 again would
/// have its first events dropped as duplicates.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_runner_that_restarts_its_numbering_loses_events() {
    let daemon = Daemon::start().await;
    let log = |n: u64| {
        SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            format!("event {n}"),
            None,
            n,
        )
    };
    let mut old_runner = daemon.runner().await;
    for n in 1..=3 {
        send(
            &mut old_runner,
            TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(n, &log(n))),
        )
        .await;
    }
    let mut new_runner = daemon.runner().await;
    for n in 1..=3 {
        send(
            &mut new_runner,
            TaskManagerMessage::SessionEventSeq(SessionEventSeqPayload::new(n, &log(3 + n))),
        )
        .await;
    }
    daemon.settle().await;
    assert_eq!(
        messages_of(&daemon.events()).len(),
        3,
        "the new runner's events were dropped"
    );
}

fn messages_of(events: &[SessionEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Log(log) => Some(String::from_utf8_lossy(&log.message).into_owned()),
            _ => None,
        })
        .collect()
}

async fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(
            std::time::Instant::now() < deadline,
            "the condition never held"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
