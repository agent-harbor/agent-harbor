// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the runner's upgrade preparation. They use the real filesystem,
//! the real recorded-native-sessions ledger and the real input gate; nothing
//! is mocked. Each test writes its own log file and prints its path when it
//! fails (`docs/contributors/Designing-Automated-Tests.md`).

use std::io::Write as _;

use ah_agent_activity::{
    ActivityItem, ActivityRecord, ActivityTracker, Observability, Observed, QUIET_PERIOD_MS,
};
use ah_agents::recorded_native_sessions::{LEDGER_FILE_NAME, RecordedNativeSessionsLedger};
use ah_core::task_manager_wire::{
    PrepareUpgradePayload, UpgradePrepareOutcome, UpgradePreparedPayload,
};

use super::*;

struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-tui-runner-upgrade-{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let file = fs::File::create(&path).expect("create the test log");
        Self { file, path }
    }

    fn record(&mut self, line: impl std::fmt::Display) {
        writeln!(self.file, "{line}").expect("write the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {}",
                self.path.display()
            );
        }
    }
}

fn request() -> PrepareRequest {
    PrepareRequest {
        target_agent: "/new/claude".into(),
        target_runner: "/new/ah".into(),
    }
}

fn running_background() -> ActivityRecord {
    let mut record = ActivityRecord::idle();
    record.background = Observed::Known(vec![ActivityItem {
        source: "relay-keeper".into(),
        ..Default::default()
    }]);
    record
}

/// The request is acted on only after the checkpoint has held for the quiet
/// period; a record that stops being a checkpoint starts the period over; and
/// once acted on, further observations fire nothing.
#[test]
fn the_driver_waits_for_a_checkpoint_that_has_held_for_the_quiet_period() {
    let mut log = TestLog::new("quiet-period");
    let mut driver = PrepareDriver::default();
    assert_eq!(
        driver.observe(0, &ActivityRecord::idle(), 0),
        None,
        "nothing asked yet"
    );
    assert_eq!(driver.request(request()), Admission::Started);
    assert_eq!(driver.request(request()), Admission::AlreadyPending);

    let mut busy = ActivityRecord::idle();
    busy.turn = ah_agent_activity::Turn::Running;
    let idle = ActivityRecord::idle();
    assert_eq!(driver.observe(0, &busy, 0), None);
    assert_eq!(driver.observe(1_000, &idle, 0), None);
    assert_eq!(driver.observe(1_000 + QUIET_PERIOD_MS - 1, &idle, 0), None);
    // A new turn in the middle of the wait starts the period over.
    assert_eq!(driver.observe(1_000 + QUIET_PERIOD_MS, &busy, 0), None);
    assert_eq!(driver.observe(10_000, &idle, 0), None);
    log.record("period restarted at 10_000");
    assert_eq!(
        driver.observe(10_000 + QUIET_PERIOD_MS, &idle, 0),
        Some(request())
    );
    assert_eq!(driver.observe(10_000 + QUIET_PERIOD_MS + 1, &idle, 0), None);
    driver.fenced();
    assert!(driver.is_fenced());
    assert_eq!(driver.request(request()), Admission::AlreadyFenced);
    driver.release();
    assert_eq!(driver.request(request()), Admission::Started);
}

/// `upgrades.wait-for-background`: with work running the request waits the
/// bound after the quiet period, and acts at once when the work ends first.
#[test]
fn the_driver_waits_the_background_bound_and_no_longer() {
    let mut log = TestLog::new("background-bound");
    let bound = 60_000;
    let mut driver = PrepareDriver::default();
    driver.request(request());
    let running = running_background();
    let idle = ActivityRecord::idle();
    assert_eq!(driver.observe(0, &running, bound), None);
    assert_eq!(
        driver.observe(QUIET_PERIOD_MS, &running, bound),
        None,
        "the bound starts here"
    );
    assert_eq!(
        driver.observe(QUIET_PERIOD_MS + bound - 1, &running, bound),
        None
    );
    assert_eq!(
        driver.observe(QUIET_PERIOD_MS + bound, &running, bound),
        Some(request())
    );
    log.record("acted at the bound");

    // The work ends inside the bound: act at once.
    let mut driver = PrepareDriver::default();
    driver.request(request());
    assert_eq!(driver.observe(0, &running, bound), None);
    assert_eq!(driver.observe(QUIET_PERIOD_MS, &running, bound), None);
    assert_eq!(
        driver.observe(QUIET_PERIOD_MS + 1_000, &idle, bound),
        Some(request())
    );

    // No bound (the default): background work never holds it up.
    let mut driver = PrepareDriver::default();
    driver.request(request());
    assert_eq!(driver.observe(0, &running, 0), None);
    assert_eq!(
        driver.observe(QUIET_PERIOD_MS, &running, 0),
        Some(request())
    );
}

/// An abort for input puts the request back to waiting for the next
/// checkpoint; any other abort ends it.
#[test]
fn an_abort_for_input_waits_for_the_next_checkpoint_and_another_ends_the_request() {
    let idle = ActivityRecord::idle();
    let mut driver = PrepareDriver::default();
    driver.request(request());
    driver.observe(0, &idle, 0);
    assert!(driver.observe(QUIET_PERIOD_MS, &idle, 0).is_some());
    driver.aborted(true);
    assert!(driver.is_waiting());
    assert_eq!(
        driver.observe(QUIET_PERIOD_MS + 1, &idle, 0),
        None,
        "a fresh quiet period"
    );
    assert_eq!(
        driver.observe(2 * QUIET_PERIOD_MS + 1, &idle, 0),
        Some(request())
    );
    driver.aborted(false);
    assert!(!driver.is_waiting() && !driver.is_fenced());
    assert_eq!(
        driver.request(request()),
        Admission::Started,
        "the daemon may ask again"
    );
}

/// An executable file to stand for the new build's launcher.
fn usable_runner() -> String {
    std::env::current_exe().expect("this test binary").display().to_string()
}

struct World {
    dir: tempfile::TempDir,
    ledger: PathBuf,
    transcript: PathBuf,
}

/// A Claude Code store with one transcript and the directory it keeps beside
/// it, and the ledger line naming it for session `ah-1`.
fn world() -> World {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("claude/projects/-work");
    fs::create_dir_all(project.join("native-1/subagents")).unwrap();
    let transcript = project.join("native-1.jsonl");
    fs::write(&transcript, "{\"type\":\"user\"}\n").unwrap();
    fs::write(project.join("native-1/subagents/agent-a.jsonl"), "{}\n").unwrap();
    // A link in the store names nothing the copy trusts.
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc/hostname", project.join("native-1/link")).unwrap();
    let ledger = dir.path().join(LEDGER_FILE_NAME);
    RecordedNativeSessionsLedger::new(ledger.clone(), "ah-1")
        .record(&ah_core::AgentType::ClaudeCode, "native-1", &transcript)
        .unwrap();
    World {
        dir,
        ledger,
        transcript,
    }
}

fn context(world: &World) -> PrepareContext {
    PrepareContext {
        session_id: "ah-1".into(),
        state_dir: upgrade_state_dir(&world.dir.path().join("runners"), "ah-1", 1),
        ledger_path: Some(world.ledger.clone()),
        ledger_agent: Some("claude-code".into()),
        software: "claude".into(),
        agent_version: Some("2.1.312".into()),
        runner_generation: 1,
        target_runner: usable_runner(),
        stop_refusal: None,
        now_ms: 1_000,
        now_rfc3339: "2026-11-10T10:00:00Z".into(),
    }
}

fn tracker() -> ActivityTracker {
    ActivityTracker::new(Observability::all())
}

/// With no input since the checkpoint the preparation saves the capture and
/// the native session files (including the directory beside the transcript,
/// but not a link in it), raises the fence, and hands back the events to record
/// (the capture, then `session.upgrade.started`), the `RunnerReplacing` frame
/// for the followers and the daemon's answer.
#[test]
fn a_preparation_without_input_saves_the_files_and_fences() {
    let mut log = TestLog::new("fence");
    let world = world();
    let gate = InputGate::new();
    gate.note_input(); // before the checkpoint: not input after it
    let preparation = begin(context(&world), &tracker(), &gate).expect("a native session is known");
    assert_eq!(preparation.native_session_id(), "native-1");
    let prepared = preparation.copy().expect("the files are saved");
    let PrepareOutcome::Fenced(fenced) = prepared.fence(&gate) else {
        panic!("no input arrived: the fence must rise");
    };
    log.record(format!("fenced: {:?}", fenced.native_session));
    assert!(gate.is_fenced());

    let state = &fenced.state_dir;
    assert!(state.ends_with("ah-1.1.upgrade"), "{state:?}");
    let copied = fs::read_to_string(state.join("native/native-1.jsonl")).unwrap();
    assert_eq!(copied, "{\"type\":\"user\"}\n");
    assert!(state.join("native/native-1/subagents/agent-a.jsonl").is_file());
    assert!(
        !state.join("native/native-1/link").exists(),
        "links are not followed"
    );
    let capture: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(state.join(CAPTURE_FILE)).unwrap()).unwrap();
    assert_eq!(capture["kind"], "session.restart.capture");
    assert_eq!(capture["cause"], "upgrade");
    assert_eq!(capture["agent"]["version"], "2.1.312");
    let listed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(state.join(NATIVE_COPY_MANIFEST)).unwrap())
            .unwrap();
    assert_eq!(listed["native_session_id"], "native-1");
    assert_eq!(listed["files"].as_array().unwrap().len(), 2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(state), 0o700);
        assert_eq!(mode(&state.join(CAPTURE_FILE)), 0o600);
        assert_eq!(mode(&state.join("native/native-1.jsonl")), 0o600);
    }

    let names: Vec<String> = fenced
        .events
        .iter()
        .map(|event| match event {
            SessionEvent::SessionActivityObservation(observation) => {
                String::from_utf8(observation.name.clone()).unwrap()
            }
            other => panic!("unexpected event {other:?}"),
        })
        .collect();
    assert_eq!(names, [CAPTURE_EVENT, UPGRADE_STARTED_EVENT]);
    match &fenced.replacing {
        TaskManagerMessage::RunnerReplacing(frame) => {
            assert_eq!(frame.generation, 1);
            assert_eq!(frame.reason_text(), "upgrade");
            assert_eq!(
                (frame.from_text(), frame.to_text()),
                ("2.1.312".into(), "?".into())
            );
        }
        other => panic!("{other:?}"),
    }
    let TaskManagerMessage::UpgradePrepared(reply) = &fenced.reply else {
        panic!()
    };
    assert_eq!(reply.outcome(), UpgradePrepareOutcome::Fenced);
    assert_eq!(
        fenced.reply,
        TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::fenced())
    );

    // Input after the fence is late, never an abort of this transition.
    gate.note_input();
    assert_eq!(gate.late_writes(), 1);
    let _ = &world.transcript;
}

/// Input that reaches the agent between the checkpoint and the fence aborts
/// the transition with reason `input` (the spec's rule), records the abort,
/// answers the daemon with it, leaves the fence down, and asks to wait for the
/// next checkpoint.
#[test]
fn input_between_the_checkpoint_and_the_fence_aborts_the_transition() {
    let mut log = TestLog::new("input-aborts");
    let world = world();
    let gate = InputGate::new();
    let preparation = begin(context(&world), &tracker(), &gate).unwrap();
    let prepared = preparation.copy().unwrap();
    gate.note_input(); // a keystroke while the files were being saved
    let PrepareOutcome::Aborted(aborted) = prepared.fence(&gate) else {
        panic!("input before the fence must abort");
    };
    let AbortedUpgrade {
        abort,
        events,
        reply,
    } = *aborted;
    log.record(format!("{abort:?}"));
    assert_eq!(abort.reason, ABORT_INPUT);
    assert!(abort.retry, "the runner waits for the next checkpoint");
    assert!(!gate.is_fenced());
    assert_eq!(events.len(), 1);
    let SessionEvent::SessionActivityObservation(event) = &events[0] else {
        panic!()
    };
    assert_eq!(event.name, UPGRADE_ABORTED_EVENT.as_bytes());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&event.payload).unwrap()["reason"],
        "input"
    );
    assert_eq!(
        reply,
        TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::aborted("input"))
    );
}

/// A recording whose ledger lists no native session cannot be prepared: there
/// is nothing to resume and nothing for a rollback to restore, so the runner
/// aborts without retrying and writes nothing.
#[test]
fn a_recording_with_no_known_native_session_is_not_prepared() {
    let mut log = TestLog::new("unknown-native-session");
    let world = world();
    let gate = InputGate::new();
    let mut other_session = context(&world);
    other_session.session_id = "ah-other".into();
    let abort = begin(other_session, &tracker(), &gate).unwrap_err();
    log.record(format!("{abort:?}"));
    assert_eq!(abort.reason, ABORT_NATIVE_SESSION_UNKNOWN);
    assert!(!abort.retry);

    let mut no_ledger = context(&world);
    no_ledger.ledger_path = None;
    assert_eq!(
        begin(no_ledger, &tracker(), &gate).unwrap_err().reason,
        ABORT_NATIVE_SESSION_UNKNOWN
    );
    assert!(
        !world.dir.path().join("runners").exists(),
        "nothing was written"
    );
}

/// A native session file that cannot be saved (it vanished) aborts with
/// `copy-failed`, without a fence.
#[test]
fn a_native_session_that_cannot_be_copied_aborts() {
    let mut log = TestLog::new("copy-failed");
    let world = world();
    let gate = InputGate::new();
    let preparation = begin(context(&world), &tracker(), &gate).unwrap();
    fs::remove_file(&world.transcript).unwrap();
    let abort = preparation.copy().unwrap_err();
    log.record(format!("{abort:?}"));
    assert_eq!(abort.reason, ABORT_COPY_FAILED);
    assert!(!abort.retry);
    assert!(!gate.is_fenced());
}

#[test]
fn the_state_directory_is_named_after_the_encoded_session_id() {
    let dir = Path::new("/run/ah/runners");
    assert_eq!(
        upgrade_state_dir(dir, "ah-1", 1),
        dir.join("ah-1.1.upgrade")
    );
    assert_eq!(
        upgrade_state_dir(dir, "a/b.c", 3),
        dir.join("a%2Fb%2Ec.3.upgrade")
    );
    // The runner of the next generation prepares in a directory of its own, so
    // the one the old runner deletes once it is confirmed is never its own.
    assert_ne!(
        upgrade_state_dir(dir, "ah-1", 1),
        upgrade_state_dir(dir, "ah-1", 2)
    );
}

fn identity(world: &World) -> RunnerIdentity {
    let ctx = context(world);
    RunnerIdentity {
        session_id: ctx.session_id,
        state_dir: ctx.state_dir,
        ledger_path: ctx.ledger_path,
        ledger_agent: ctx.ledger_agent,
        software: ctx.software,
        agent_version: ctx.agent_version,
        runner_generation: 1,
        stop_refusal: None,
    }
}

/// A tracker that shows a checkpoint: the turn ended, at the idle prompt.
fn checkpoint_tracker() -> ActivityTracker {
    let mut tracker = tracker();
    tracker.apply(ah_agent_activity::Signal::ParkedAt {
        kind: ah_agent_activity::ParkKind::TurnEnded,
        at_ms: 0,
    });
    tracker.apply(ah_agent_activity::Signal::Screen(
        ah_agent_activity::Ui::IdlePrompt,
    ));
    assert!(ah_agent_activity::is_safe_checkpoint(tracker.record()));
    tracker
}

fn prepare_payload() -> PrepareUpgradePayload {
    PrepareUpgradePayload::new("/new/claude", &usable_runner())
}

/// The runner end to end, as a recorder drives it: nothing happens until the
/// request, nothing before the quiet period, then the files are saved off the
/// loop and the fence rises; the effects carry the events, the follower frame
/// and the daemon's frames (fence first, then the answer); a repeat of the
/// request is answered `fenced`.
#[tokio::test]
async fn the_runner_fences_after_the_quiet_period_and_tells_everyone() {
    let mut log = TestLog::new("runner-fences");
    let world = world();
    let mut runner = UpgradeRunner::new(identity(&world), InputGate::new(), 0);
    let tracker = checkpoint_tracker();
    assert!(!runner.is_active());
    let silent = runner.tick(&tracker, 1_000);
    assert!(
        silent.events.is_empty() && silent.daemon.is_empty(),
        "no request yet"
    );

    let none = runner.request(&prepare_payload());
    assert!(none.daemon.is_empty());
    assert!(runner.is_active());
    let early = runner.tick(&tracker, 2_000);
    assert!(early.events.is_empty() && early.daemon.is_empty());
    assert!(
        runner.tick(&tracker, 2_000 + QUIET_PERIOD_MS).events.is_empty(),
        "files saved off the loop"
    );
    let effects = runner.completed().await;
    log.record(format!("{effects:?}"));
    assert_eq!(effects.events.len(), 2);
    assert!(matches!(
        effects.followers,
        Some(TaskManagerMessage::RunnerReplacing(_))
    ));
    assert!(matches!(
        effects.daemon[0],
        TaskManagerMessage::RunnerReplacing(_)
    ));
    assert_eq!(
        effects.daemon[1],
        TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::fenced())
    );
    assert!(runner.gate().is_fenced());
    assert!(!runner.is_active());

    let again = runner.request(&prepare_payload());
    assert_eq!(
        again.daemon,
        [TaskManagerMessage::UpgradePrepared(
            UpgradePreparedPayload::fenced()
        )]
    );
    let fenced = runner.take_fenced().expect("the seam for the step after the fence");
    assert_eq!(fenced.generation, 1);
}

/// Input that reaches the agent while the files are saved aborts the
/// transition: the daemon is told `aborted input`, nothing is announced to the
/// followers, and the runner fences at the next checkpoint instead.
#[tokio::test]
async fn input_during_the_preparation_aborts_it_and_the_next_checkpoint_fences() {
    let mut log = TestLog::new("runner-input-abort");
    let world = world();
    let mut runner = UpgradeRunner::new(identity(&world), InputGate::new(), 0);
    let tracker = checkpoint_tracker();
    runner.request(&prepare_payload());
    runner.tick(&tracker, 0);
    runner.tick(&tracker, QUIET_PERIOD_MS);
    runner.gate().note_input(); // a keystroke while the files are being saved
    let aborted = runner.completed().await;
    log.record(format!("{aborted:?}"));
    assert!(aborted.followers.is_none(), "nothing is fenced");
    assert_eq!(
        aborted.daemon,
        [TaskManagerMessage::UpgradePrepared(
            UpgradePreparedPayload::aborted("input")
        )]
    );
    assert!(!runner.gate().is_fenced());
    assert!(runner.is_active(), "it waits for the next checkpoint");

    let base = 10 * QUIET_PERIOD_MS;
    runner.tick(&tracker, base);
    runner.tick(&tracker, base + QUIET_PERIOD_MS);
    let fenced = runner.completed().await;
    assert!(fenced.followers.is_some());
    assert_eq!(
        fenced.daemon[1],
        TaskManagerMessage::UpgradePrepared(UpgradePreparedPayload::fenced())
    );
}

/// A recording with no known native session is answered `aborted` at once and
/// is not retried by the runner.
#[tokio::test]
async fn a_request_the_runner_cannot_prepare_is_answered_aborted_without_retry() {
    let world = world();
    let mut identity = identity(&world);
    identity.session_id = "ah-unlisted".into();
    let mut runner = UpgradeRunner::new(identity, InputGate::new(), 0);
    let tracker = checkpoint_tracker();
    runner.request(&prepare_payload());
    runner.tick(&tracker, 0);
    let effects = runner.tick(&tracker, QUIET_PERIOD_MS);
    assert_eq!(
        effects.daemon,
        [TaskManagerMessage::UpgradePrepared(
            UpgradePreparedPayload::aborted(ABORT_NATIVE_SESSION_UNKNOWN)
        )]
    );
    assert!(!runner.is_active());
}

/// A runner that cannot be stopped for an upgrade refuses at the checkpoint,
/// before the fence: the daemon is told why, no viewer is fenced, nothing is
/// saved, and the runner does not retry (LU-M6 step 3 amendment).
#[tokio::test]
async fn a_runner_that_cannot_be_replaced_aborts_before_it_fences() {
    let world = world();
    for reason in [
        ABORT_QUIT_UNKNOWN,
        ABORT_RESUME_UNSUPPORTED,
        ABORT_EMBEDDED_VIEWER,
        ABORT_PRIVATE_SOCKET,
        ABORT_UNIT_HOSTED,
    ] {
        let mut identity = identity(&world);
        identity.stop_refusal = Some(StopRefusal {
            reason,
            detail: "for the log".into(),
        });
        let state_dir = identity.state_dir.clone();
        let gate = InputGate::new();
        let mut runner = UpgradeRunner::new(identity, gate.clone(), 0);
        let tracker = checkpoint_tracker();
        runner.request(&prepare_payload());
        runner.tick(&tracker, 0);
        let effects = runner.tick(&tracker, QUIET_PERIOD_MS);
        assert_eq!(
            effects.daemon,
            [TaskManagerMessage::UpgradePrepared(
                UpgradePreparedPayload::aborted(reason)
            )],
            "{reason}"
        );
        assert!(effects.followers.is_none(), "{reason}: no viewer is fenced");
        assert!(!gate.is_fenced(), "{reason}");
        assert!(!state_dir.exists(), "{reason}: nothing is saved");
        assert!(!runner.is_active(), "{reason}: and nothing is retried");
        assert!(runner.take_fenced().is_none());
    }
}

/// The request's target runner travels to the stop step.
#[tokio::test]
async fn the_fenced_upgrade_names_the_requested_runner() {
    let world = world();
    let mut runner = UpgradeRunner::new(identity(&world), InputGate::new(), 0);
    let tracker = checkpoint_tracker();
    runner.request(&prepare_payload());
    runner.tick(&tracker, 0);
    runner.tick(&tracker, QUIET_PERIOD_MS);
    runner.completed().await;
    let fenced = runner.take_fenced().expect("the fence stands");
    assert_eq!(fenced.target_runner, usable_runner());
}

/// The input line at the checkpoint is kept for the new runner, privately,
/// when the screen showed it whole; an empty or unreadable line keeps nothing.
#[test]
fn the_draft_at_the_checkpoint_is_kept_for_the_resume() {
    let world = world();
    for (draft, kept) in [
        (
            ah_agent_activity::Draft::Text("half a sentence".into()),
            true,
        ),
        (ah_agent_activity::Draft::Empty, false),
        (ah_agent_activity::Draft::Unreadable, false),
    ] {
        let mut tracker = checkpoint_tracker();
        tracker.apply(ah_agent_activity::Signal::Draft(draft.clone()));
        let gate = InputGate::new();
        let prepared = begin(context(&world), &tracker, &gate).unwrap().copy().unwrap();
        let PrepareOutcome::Fenced(fenced) = prepared.fence(&gate) else {
            panic!("the fence must rise");
        };
        assert_eq!(fenced.draft_saved, kept, "{draft:?}");
        let store = ah_agent_activity::DraftStore::new(fenced.state_dir.join(DRAFT_DIR));
        match (kept, store.read("ah-1")) {
            (true, Ok(text)) => assert_eq!(text, "half a sentence"),
            (false, Err(_)) => {}
            (kept, other) => panic!("{draft:?}: kept={kept} but read {other:?}"),
        }
        #[cfg(unix)]
        if kept {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(fenced.state_dir.join(DRAFT_DIR).join("ah-1.draft"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        // The next case starts clean.
        let _ = fs::remove_dir_all(&fenced.state_dir);
    }
}

/// A `target_runner` that is a directory (the runtime root the daemon used to
/// send) or a missing file aborts before the fence, with a reason, instead of
/// failing to spawn after the agent has been quit.
#[test]
fn a_target_runner_that_is_not_an_executable_file_aborts_before_the_fence() {
    let mut log = TestLog::new("target-runner-unusable");
    let world = world();
    let root = world.dir.path().join("runtime-root");
    fs::create_dir_all(root.join("bin")).unwrap();
    for target in [
        root.display().to_string(),
        root.join("bin/ah").display().to_string(),
    ] {
        let mut ctx = context(&world);
        ctx.target_runner = target.clone();
        let abort = begin(ctx, &tracker(), &InputGate::new()).expect_err("must abort");
        log.record(format!("{target}: {abort:?}"));
        assert_eq!(abort.reason, ABORT_TARGET_RUNNER_UNUSABLE);
        assert!(!abort.retry);
    }
    // No target at all is the old runner's own executable: not refused.
    let mut ctx = context(&world);
    ctx.target_runner = String::new();
    assert!(begin(ctx, &tracker(), &InputGate::new()).is_ok());
}

/// A draft left by an earlier preparation of the session is not the draft of
/// this one: when the line is empty (or unreadable) at the checkpoint, the
/// stale file goes, so the new runner does not type back an old line.
#[test]
fn a_stale_draft_is_removed_when_the_line_is_empty_at_the_next_checkpoint() {
    let world = world();
    let gate = InputGate::new();
    let mut with_draft = checkpoint_tracker();
    with_draft.apply(ah_agent_activity::Signal::Draft(
        ah_agent_activity::Draft::Text("an old line".into()),
    ));
    let prepared = begin(context(&world), &with_draft, &gate).unwrap().copy().unwrap();
    let draft_file = context(&world).state_dir.join(DRAFT_DIR).join("ah-1.draft");
    assert!(draft_file.exists(), "the first preparation kept the line");
    drop(prepared);

    for draft in [
        ah_agent_activity::Draft::Empty,
        ah_agent_activity::Draft::Unreadable,
    ] {
        let mut tracker = checkpoint_tracker();
        tracker.apply(ah_agent_activity::Signal::Draft(draft.clone()));
        fs::create_dir_all(draft_file.parent().unwrap()).unwrap();
        fs::write(&draft_file, "an old line").unwrap();
        let prepared = begin(context(&world), &tracker, &gate).unwrap().copy().unwrap();
        assert!(!prepared.draft_saved);
        assert!(
            !draft_file.exists(),
            "{draft:?}: the stale draft of an earlier preparation is still there"
        );
    }
}

/// A session directory deeper than the copy follows is an error and not a
/// silent partial copy that a rollback would later restore from.
#[test]
fn a_native_session_tree_deeper_than_the_copy_follows_aborts_the_preparation() {
    let world = world();
    let mut deep = world.transcript.with_file_name("native-1");
    for level in 0..(MAX_COPY_DEPTH + 2) {
        deep = deep.join(format!("level-{level}"));
    }
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("tool-result.txt"), "x").unwrap();
    let abort = begin(context(&world), &tracker(), &InputGate::new())
        .unwrap()
        .copy()
        .expect_err("a tree that cannot be copied whole must not be copied in part");
    assert_eq!(abort.reason, ABORT_COPY_FAILED);
    assert!(abort.detail.contains("deeper"), "{abort:?}");
}

/// A failure after the fence releases it: the daemon is told the transition
/// aborted (it was told `fenced`), the abort is recorded with its reason code,
/// the input gate is lifted, and a later request runs the whole preparation
/// again.
#[tokio::test]
async fn an_abort_after_the_fence_releases_it_and_a_later_request_runs() {
    let world = world();
    let gate = InputGate::new();
    let mut runner = UpgradeRunner::new(identity(&world), gate.clone(), 0);
    let tracker = checkpoint_tracker();
    runner.request(&prepare_payload());
    runner.tick(&tracker, 0);
    runner.tick(&tracker, QUIET_PERIOD_MS);
    runner.completed().await;
    let _fenced = runner.take_fenced().expect("the fence stands");
    assert!(gate.is_fenced());

    let effects = runner.abort_fenced(ABORT_HANDOFF_WRITE_FAILED, "disk full", 9);
    assert!(!gate.is_fenced(), "the input gate's fence is lifted");
    // The followers were sent `RunnerReplacing` at the fence: they are told it
    // is off, for the generation they were told about, with the reason.
    let Some(TaskManagerMessage::RunnerReplacingAborted(lifted)) = &effects.followers else {
        panic!(
            "followers are told the fence is lifted: {:?}",
            effects.followers
        );
    };
    assert_eq!(lifted.generation, 1);
    assert_eq!(lifted.reason_text(), ABORT_HANDOFF_WRITE_FAILED);
    assert_eq!(effects.events.len(), 1);
    let ah_rest_api_contract::SessionEvent::SessionActivityObservation(event) = &effects.events[0]
    else {
        panic!("an activity observation");
    };
    assert_eq!(event.name, UPGRADE_ABORTED_EVENT.as_bytes());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&event.payload).unwrap(),
        serde_json::json!({ "reason": "handoff-write-failed" })
    );
    let [TaskManagerMessage::UpgradePrepared(reply)] = effects.daemon.as_slice() else {
        panic!("one answer for the daemon: {:?}", effects.daemon);
    };
    assert_eq!(reply.outcome(), UpgradePrepareOutcome::Aborted);
    assert_eq!(reply.detail_text(), "handoff-write-failed");

    // Not fenced any more: the next request is taken up and fences again.
    assert!(runner.request(&prepare_payload()).daemon.is_empty());
    runner.tick(&tracker, 100_000);
    runner.tick(&tracker, 100_000 + QUIET_PERIOD_MS);
    let again = runner.completed().await;
    assert!(
        again.daemon.iter().any(
            |frame| matches!(frame, TaskManagerMessage::UpgradePrepared(r)
            if r.outcome() == UpgradePrepareOutcome::Fenced)
        ),
        "{again:?}"
    );
}

// ---- Restoring the saved native session files (the rollback) ------------------

/// A state directory holding the copy of `original`, listed as the checkpoint
/// lists it.
fn saved_state(dir: &Path, original: &Path, copy_text: &str) -> PathBuf {
    let state = dir.join("state");
    fs::create_dir_all(state.join("native")).unwrap();
    let copy = state.join("native").join(original.file_name().unwrap());
    fs::write(&copy, copy_text).unwrap();
    fs::write(
        state.join(NATIVE_COPY_MANIFEST),
        serde_json::to_vec(&SavedNativeSession {
            agent: "claude-code".into(),
            native_session_id: "n1".into(),
            files: vec![SavedFile {
                original: original.to_path_buf(),
                copy,
            }],
        })
        .unwrap(),
    )
    .unwrap();
    state
}

/// The copy made at the checkpoint overwrites what the new executable did to
/// the original, through a rename, with the original's permissions kept, and
/// puts back a file the new executable removed.
#[test]
fn the_saved_native_session_files_overwrite_what_the_new_executable_did() {
    // Mode bits exist, and the restore keeps them, only on Unix.
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("store/n1.jsonl");
    fs::create_dir_all(original.parent().unwrap()).unwrap();
    fs::write(&original, "migrated").unwrap();
    #[cfg(unix)]
    fs::set_permissions(&original, fs::Permissions::from_mode(0o640)).unwrap();
    let state = saved_state(dir.path(), &original, "as it was");

    assert_eq!(restore_native_session(&state).unwrap(), 1);
    assert_eq!(fs::read_to_string(&original).unwrap(), "as it was");
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&original).unwrap().permissions().mode() & 0o777,
        0o640
    );
    let leftovers: Vec<_> = fs::read_dir(original.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(
        leftovers.len(),
        1,
        "no temporary file is left: {leftovers:?}"
    );

    // The new executable removed the file (and its directory).
    fs::remove_dir_all(original.parent().unwrap()).unwrap();
    assert_eq!(restore_native_session(&state).unwrap(), 1);
    assert_eq!(fs::read_to_string(&original).unwrap(), "as it was");
}

/// What the store holds in the original's place is not followed: a link planted
/// there is refused and its target is untouched; a listing that names a copy
/// outside the state directory, or a relative original, is refused; and a
/// state directory with no listing fails.
#[test]
fn a_restore_refuses_links_and_listings_that_name_other_files() {
    let dir = tempfile::tempdir().unwrap();
    // Creating a link needs a privilege on Windows; the listing cases below
    // are portable.
    #[cfg(unix)]
    {
        let target = dir.path().join("precious");
        fs::write(&target, "mine").unwrap();
        let original = dir.path().join("n1.jsonl");
        std::os::unix::fs::symlink(&target, &original).unwrap();
        let state = saved_state(dir.path(), &original, "as it was");
        assert!(restore_native_session(&state).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
    }

    // A copy outside the state directory.
    let elsewhere = dir.path().join("elsewhere");
    fs::write(&elsewhere, "not saved by the checkpoint").unwrap();
    let state = dir.path().join("state2");
    fs::create_dir_all(&state).unwrap();
    fs::write(
        state.join(NATIVE_COPY_MANIFEST),
        serde_json::to_vec(&SavedNativeSession {
            agent: "claude-code".into(),
            native_session_id: "n1".into(),
            files: vec![SavedFile {
                original: dir.path().join("o.jsonl"),
                copy: elsewhere,
            }],
        })
        .unwrap(),
    )
    .unwrap();
    assert!(restore_native_session(&state).is_err());
    assert!(!dir.path().join("o.jsonl").exists());

    assert!(restore_native_session(&dir.path().join("none")).is_err());
}

/// A session file reached through a link (a Stow or Nix-linked store) is saved
/// by what the link leads to, and a rollback restores that file and leaves the
/// link a link: the save and the restore agree on the file, where the save used
/// to refuse the link and the restore never wrote through one.
#[cfg(unix)] // Creating a link needs a privilege on Windows.
#[test]
fn a_session_file_behind_a_link_is_saved_and_restored_by_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real/n1.jsonl");
    fs::create_dir_all(real.parent().unwrap()).unwrap();
    fs::write(&real, "at the checkpoint").unwrap();
    let link = dir.path().join("linked-n1.jsonl");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    // The directory beside it, under the linked name's stem.
    let state = dir.path().join("state");
    let saved = copy_native_session(
        &RecordedNativeSessionEntry {
            agent: "claude-code".into(),
            native_session_id: "n1".into(),
            native_path: link.clone(),
            session_id: "s".into(),
            recorded_at: chrono::Utc::now(),
        },
        &state,
    )
    .expect("a linked session file is saved");
    assert_eq!(saved.files.len(), 1);
    assert_eq!(
        saved.files[0].original,
        real.canonicalize().unwrap(),
        "by its target"
    );
    fs::write(
        state.join(NATIVE_COPY_MANIFEST),
        serde_json::to_vec(&saved).unwrap(),
    )
    .unwrap();

    fs::write(&real, "migrated").unwrap();
    assert_eq!(restore_native_session(&state).unwrap(), 1);
    assert_eq!(fs::read_to_string(&real).unwrap(), "at the checkpoint");
    assert!(
        fs::symlink_metadata(&link).unwrap().file_type().is_symlink(),
        "the link stays"
    );
}

/// The temporary file is created exclusively: a link planted at its name is
/// replaced, never written through.
#[cfg(unix)] // Creating a link needs a privilege on Windows.
#[test]
fn a_link_planted_at_the_restore_temporary_name_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("n1.jsonl");
    fs::write(&original, "migrated").unwrap();
    let state = saved_state(dir.path(), &original, "as it was");
    let victim = dir.path().join("victim");
    fs::write(&victim, "precious").unwrap();
    let temporary = dir.path().join(format!("n1.jsonl.ah-restore-{}", std::process::id()));
    std::os::unix::fs::symlink(&victim, &temporary).unwrap();
    assert_eq!(restore_native_session(&state).unwrap(), 1);
    assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
    assert_eq!(fs::read_to_string(&original).unwrap(), "as it was");
}
