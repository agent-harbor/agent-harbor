// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the hand-over steps. They use the real filesystem and the real
//! hand-off, manifest and draft files; the only stand-ins are the two
//! functions the host hands in (the resume derivation, which lives above this
//! crate and has its own tests, and the spawn of the new runner, whose argv is
//! what is asserted), and each is named where it is used.

use std::sync::atomic::{AtomicUsize, Ordering};

use ah_agent_activity::{ActivityRecord, Turn, Ui};
use ah_agents::runner_handoff::{Handoff, MANIFEST_STATE_FINAL, handoff_file_name, manifest_state};
use clap::Parser as _;

use super::*;
use crate::runner_upgrade::{
    ABORT_EMBEDDED_VIEWER, ABORT_HANDOFF_WRITE_FAILED, ABORT_PRIVATE_SOCKET, ABORT_QUIT_UNKNOWN,
    ABORT_RESUME_UNSUPPORTED, ABORT_UNIT_HOSTED, SavedNativeSession,
};

/// The host's resume derivation, reduced to its contract: the prompt is the
/// word after the flags, and the resume option follows `--`.
fn fake_resume(args: &[String], id: &str) -> Result<Vec<String>, String> {
    if args.first().map(String::as_str) != Some("claude") {
        return Err("not a launch".into());
    }
    let mut kept: Vec<String> = args.iter().filter(|a| !a.starts_with("task:")).cloned().collect();
    kept.extend(["--".into(), "--resume".into(), id.into()]);
    Ok(kept)
}

fn context(dir: &Path) -> HandoverContext {
    HandoverContext {
        session_id: "s1".into(),
        generation: 1,
        manifest_path: dir.join("s1.json"),
        environment: vec![
            ("SECRET".into(), "hunter2".into()),
            ("A".into(), "b".into()),
        ],
        session_socket: dir.join("s1.sock"),
        recording: Some(dir.join("s1.ahr")),
        pty: (132, 43),
        workspace: Some(dir.join("ws")),
        command: "/old/ah".into(),
        args: vec!["claude".into(), "--no-record".into(), "task:fix it".into()],
        software: "claude".into(),
        recorder: RecorderLaunch {
            passthrough: true,
            headless: true,
            task_manager_socket: Some("/run/tm.sock".into()),
            ..RecorderLaunch::default()
        },
        resume_launch: Some(fake_resume),
        own_exe: Some(PathBuf::from("/old/ah")),
    }
}

fn fenced(dir: &Path, target_runner: &str) -> FencedUpgrade {
    FencedUpgrade {
        events: Vec::new(),
        replacing: ah_core::task_manager_wire::TaskManagerMessage::PtyExit(0),
        reply: ah_core::task_manager_wire::TaskManagerMessage::PtyExit(0),
        native_session: SavedNativeSession {
            agent: "claude-code".into(),
            native_session_id: "native-1".into(),
            files: Vec::new(),
        },
        state_dir: dir.join("s1.upgrade"),
        capture_json: "{}".into(),
        generation: 1,
        from: "2.1.312".into(),
        to: "?".into(),
        target_runner: target_runner.into(),
        draft_saved: false,
    }
}

fn write_manifest(dir: &Path) {
    std::fs::write(
        dir.join("s1.json"),
        serde_json::json!({
            "pid": std::process::id(), "state": "running", "session_id": "s1",
            "session_socket": dir.join("s1.sock"), "runner_generation": 1,
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn a_runner_that_can_be_replaced_has_no_refusal() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(context(dir.path()).refusal(&HostFacts::default()), None);
}

/// Each reason a runner cannot be replaced is found before anything is
/// fenced, and named as the daemon is told it.
#[test]
fn every_reason_a_runner_cannot_be_replaced_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let reason = |context: &HandoverContext, host: HostFacts| {
        context.refusal(&host).map(|refusal| refusal.reason)
    };

    let mut codex = context(dir.path());
    codex.software = "codex".into();
    assert_eq!(
        reason(&codex, HostFacts::default()),
        Some(ABORT_QUIT_UNKNOWN)
    );

    let mut unknown = context(dir.path());
    unknown.software = "not-an-agent".into();
    assert_eq!(
        reason(&unknown, HostFacts::default()),
        Some(ABORT_QUIT_UNKNOWN)
    );

    let mut no_deriver = context(dir.path());
    no_deriver.resume_launch = None;
    assert_eq!(
        reason(&no_deriver, HostFacts::default()),
        Some(ABORT_RESUME_UNSUPPORTED)
    );

    let mut not_a_launch = context(dir.path());
    not_a_launch.args = vec!["session".into(), "list".into()];
    assert_eq!(
        reason(&not_a_launch, HostFacts::default()),
        Some(ABORT_RESUME_UNSUPPORTED)
    );

    let ok = context(dir.path());
    assert_eq!(
        reason(
            &ok,
            HostFacts {
                embedded_viewer: true,
                ..HostFacts::default()
            }
        ),
        Some(ABORT_EMBEDDED_VIEWER)
    );
    assert_eq!(
        reason(
            &ok,
            HostFacts {
                private_session_socket: true,
                ..HostFacts::default()
            }
        ),
        Some(ABORT_PRIVATE_SOCKET)
    );
    assert_eq!(
        reason(
            &ok,
            HostFacts {
                unit_hosted: true,
                ..HostFacts::default()
            }
        ),
        Some(ABORT_UNIT_HOSTED)
    );
}

/// The plan: a hand-off file for the next generation, owner-only, carrying
/// what the new runner must inherit, and the quit the declaration names.
#[test]
fn the_plan_writes_the_hand_off_for_the_next_generation_and_names_the_quit() {
    let dir = tempfile::tempdir().unwrap();
    let context = context(dir.path());
    let plan = context.plan_stop(&fenced(dir.path(), "/new/ah")).unwrap();

    assert_eq!(plan.handoff_file, dir.path().join(handoff_file_name("s1")));
    assert_eq!(plan.quit, b"/exit\r".to_vec());
    assert_eq!(plan.program, "/new/ah");
    assert_eq!(plan.native_session_id, "native-1");

    // `Handoff::read` itself refuses a file anyone else can read.
    let handoff = Handoff::read(&plan.handoff_file).expect("owner-only, and valid");
    assert_eq!(handoff.session_id, "s1");
    assert_eq!(handoff.runner_generation, 2);
    assert_eq!(handoff.predecessor_manifest, dir.path().join("s1.json"));
    assert_eq!(handoff.session_socket, dir.path().join("s1.sock"));
    assert_eq!(handoff.recording, Some(dir.path().join("s1.ahr")));
    assert_eq!((handoff.pty_cols, handoff.pty_rows), (132, 43));
    assert_eq!(handoff.adopted.workspace, Some(dir.path().join("ws")));
    assert_eq!(
        handoff.environment,
        vec![
            ("SECRET".to_string(), "hunter2".to_string()),
            ("A".into(), "b".into())
        ]
    );
    assert_eq!(
        handoff.recorder.task_manager_socket.as_deref(),
        Some("/run/tm.sock")
    );
    // The new runner writes its manifest where the old runner will look.
    assert_eq!(handoff.runner_manifest, Some(dir.path().join("s1.2.json")));
    // The resume command: the new build's program, the launch without its
    // prompt, and the resume option with the native id.
    assert_eq!(handoff.command, "/new/ah");
    assert_eq!(
        handoff.args,
        ["claude", "--no-record", "--", "--resume", "native-1"].map(String::from)
    );
}

/// A request that names no target runner resumes with this runner's own
/// executable.
#[test]
fn without_a_target_runner_the_plan_uses_this_executable() {
    let dir = tempfile::tempdir().unwrap();
    let plan = context(dir.path()).plan_stop(&fenced(dir.path(), "")).unwrap();
    assert_eq!(plan.program, "/old/ah");
    assert_eq!(
        Handoff::read(&plan.handoff_file).unwrap().command,
        "/old/ah"
    );
}

#[test]
fn a_plan_for_a_runner_that_cannot_be_replaced_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut context = context(dir.path());
    context.software = "codex".into();
    assert!(context.plan_stop(&fenced(dir.path(), "/new/ah")).is_err());
    assert!(!dir.path().join(handoff_file_name("s1")).exists());
}

/// The final manifest is written before the new runner starts (the new runner
/// refuses to start while it is not final), the new runner is started with
/// `ah agent record --adopt <file>` from the planned program, and the
/// successor's manifest is the next generation's.
#[test]
fn the_final_manifest_is_written_before_the_new_runner_starts() {
    let dir = tempfile::tempdir().unwrap();
    write_manifest(dir.path());
    let context = context(dir.path());
    let plan = context.plan_stop(&fenced(dir.path(), "/new/ah")).unwrap();
    let spawned = AtomicUsize::new(0);

    let successor = context
        .finish_with(&plan, Some(41), |argv| {
            spawned.fetch_add(1, Ordering::SeqCst);
            assert_eq!(
                manifest_state(&dir.path().join("s1.json")).as_deref(),
                Some(MANIFEST_STATE_FINAL),
                "the manifest is final when the new runner starts"
            );
            let value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(dir.path().join("s1.json")).unwrap())
                    .unwrap();
            assert_eq!(value["last_emitted_frame_seq"], 41);
            assert_eq!(
                argv,
                [
                    OsString::from("/new/ah"),
                    "agent".into(),
                    "record".into(),
                    "--adopt".into(),
                    plan.handoff_file.clone().into_os_string(),
                ]
            );
            Ok(4242)
        })
        .unwrap();

    assert_eq!(spawned.load(Ordering::SeqCst), 1);
    assert_eq!(successor.pid, 4242);
    assert_eq!(successor.manifest, dir.path().join("s1.2.json"));
}

/// A new runner that cannot be started is an error, not a silent hand-over to
/// nobody; the manifest stays final (the old runner has stopped writing).
#[test]
fn a_new_runner_that_cannot_be_started_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    write_manifest(dir.path());
    let context = context(dir.path());
    let plan = context.plan_stop(&fenced(dir.path(), "/new/ah")).unwrap();
    let error = context
        .finish_with(&plan, None, |_| Err(io::Error::other("no such program")))
        .unwrap_err();
    assert!(error.to_string().contains("no such program"), "{error}");
    assert_eq!(
        manifest_state(&dir.path().join("s1.json")).as_deref(),
        Some(MANIFEST_STATE_FINAL)
    );
}

/// The new runner as the tests start it: this process stands in for its pid.
fn expected() -> ExpectedSuccessor {
    ExpectedSuccessor {
        session_id: "s1".into(),
        generation: 2,
        pid: std::process::id(),
    }
}

fn running_manifest(path: &Path, extra: serde_json::Value) {
    let mut value = serde_json::json!({
        "pid": std::process::id(), "state": "running", "session_id": "s1",
        "runner_generation": 2,
    });
    for (key, field) in extra.as_object().cloned().unwrap_or_default() {
        value[key] = field;
    }
    std::fs::write(path, value.to_string()).unwrap();
}

#[tokio::test]
async fn the_wait_ends_when_the_new_runners_manifest_says_resumed() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("s1.2.json");
    running_manifest(&manifest, serde_json::json!({}));
    let flip = manifest.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        ah_agents::runner_handoff::mark_manifest_resumed(&flip, 1).unwrap();
    });
    let outcome = wait_resumed(
        &manifest,
        &expected(),
        Duration::from_secs(20),
        Duration::from_millis(20),
        || true,
    )
    .await;
    assert_eq!(outcome, ResumeWait::Resumed);
}

#[tokio::test]
async fn the_wait_gives_up_at_the_deadline_and_when_the_new_runner_ends() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("s1.2.json");
    running_manifest(&manifest, serde_json::json!({}));
    assert_eq!(
        wait_resumed(
            &manifest,
            &expected(),
            Duration::from_millis(200),
            Duration::from_millis(20),
            || true
        )
        .await,
        ResumeWait::Deadline
    );
    assert_eq!(
        wait_resumed(
            &manifest,
            &expected(),
            Duration::from_secs(20),
            Duration::from_millis(20),
            || false
        )
        .await,
        ResumeWait::SuccessorExited
    );
    // A manifest that is not there yet is waited for, not an error.
    let missing = dir.path().join("none.json");
    assert_eq!(
        wait_resumed(
            &missing,
            &expected(),
            Duration::from_millis(100),
            Duration::from_millis(20),
            || true
        )
        .await,
        ResumeWait::Deadline
    );
    // `resumed` wins over a process that has just ended: it said so first.
    ah_agents::runner_handoff::mark_manifest_resumed(&manifest, 1).unwrap();
    assert_eq!(
        wait_resumed(
            &manifest,
            &expected(),
            Duration::from_secs(20),
            Duration::from_millis(20),
            || false
        )
        .await,
        ResumeWait::Resumed
    );
}

/// `resumed` is believed only from the manifest of the runner that was started
/// for this session and generation, and from a file this user owns: another
/// session's, another generation's, another process's, and a link to a file
/// elsewhere are not the new runner's word.
#[test]
fn only_the_expected_new_runners_resumed_manifest_counts() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("s1.2.json");
    let resumed = |extra: serde_json::Value| {
        running_manifest(&manifest, serde_json::json!({"state": "resumed"}));
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        for (key, field) in extra.as_object().cloned().unwrap_or_default() {
            value[key] = field;
        }
        std::fs::write(&manifest, value.to_string()).unwrap();
        successor_has_resumed(&manifest, &expected())
    };
    assert!(resumed(serde_json::json!({})));
    assert!(!resumed(serde_json::json!({"state": "running"})));
    assert!(!resumed(serde_json::json!({"session_id": "s2"})));
    assert!(!resumed(serde_json::json!({"runner_generation": 3})));
    assert!(!resumed(serde_json::json!({"pid": 1})), "another process");
    assert!(!resumed(serde_json::json!({"pid": "x"})));

    // A launcher that does not exec the runner leaves the manifest's pid a
    // descendant of the pid that was started.
    #[cfg(target_os = "linux")]
    {
        let mut parent = std::process::Command::new("sh")
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(parent.stdout.take().unwrap()),
            &mut line,
        )
        .unwrap();
        let child: u64 = line.trim().parse().unwrap();
        let wrapper = ExpectedSuccessor {
            pid: parent.id(),
            ..expected()
        };
        running_manifest(
            &manifest,
            serde_json::json!({"state": "resumed", "pid": child}),
        );
        assert!(successor_has_resumed(&manifest, &wrapper));
        let mut unrelated = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let stranger = ExpectedSuccessor {
            pid: unrelated.id(),
            ..expected()
        };
        assert!(
            !successor_has_resumed(&manifest, &stranger),
            "a process that is not the started one's descendant"
        );
        let _ = unrelated.kill();
        let _ = unrelated.wait();
        let _ = parent.kill();
        let _ = parent.wait();
        // SAFETY: ends the background sleep this test started.
        unsafe { libc::kill(child as i32, libc::SIGKILL) };
    }

    // A link to a manifest elsewhere is not the file the new runner wrote.
    let elsewhere = dir.path().join("elsewhere.json");
    running_manifest(&elsewhere, serde_json::json!({"state": "resumed"}));
    let linked = dir.path().join("linked.json");
    std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
    assert!(!successor_has_resumed(&linked, &expected()));
}

/// The new runner that did not confirm in time is stopped, with its process
/// group: `SIGTERM` first, and `SIGKILL` for one that ignores it.
#[cfg(unix)]
#[tokio::test]
async fn an_unconfirmed_new_runner_is_stopped_with_its_group() {
    use std::os::unix::process::CommandExt as _;
    for (script, name) in [
        ("sleep 60 & wait", "obeys SIGTERM"),
        ("trap '' TERM; sleep 60 & wait", "ignores SIGTERM"),
    ] {
        let mut child = std::process::Command::new("sh")
            .args(["-c", script])
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let started = std::time::Instant::now();
        stop_successor(pid, Duration::from_millis(500), || {
            matches!(child.try_wait(), Ok(Some(_)))
        })
        .await;
        assert!(
            child.try_wait().unwrap().is_some() || child.wait().is_ok(),
            "{name}: the new runner is gone"
        );
        assert!(started.elapsed() < Duration::from_secs(10), "{name}");
    }
}

/// The composer is emptied before the quit: an empty line must read empty on
/// two samples a short interval apart (a redraw in progress is not an empty
/// line); the keystrokes are written once for a line with text; and a line
/// that still reads text after the wait is a failure (the transition then
/// aborts and the quit is never typed).
#[test]
fn the_input_line_is_emptied_before_the_quit_or_the_transition_aborts() {
    use ah_agent_activity::Draft;
    let t0 = std::time::Instant::now();
    let ms = Duration::from_millis;
    let mut empty = ComposerClear::new(b"\x05\x15");
    assert_eq!(
        empty.step(t0, &Draft::Empty),
        ClearStep::Wait,
        "one sample is not stable"
    );
    assert_eq!(
        empty.step(t0 + ms(50), &Draft::Empty),
        ClearStep::Wait,
        "too soon after the first"
    );
    assert_eq!(
        empty.step(t0 + COMPOSER_STABLE_FOR, &Draft::Empty),
        ClearStep::Cleared
    );

    // An empty reading between two readings of text does not count.
    let mut flicker = ComposerClear::new(b"\x05\x15");
    assert_eq!(flicker.step(t0, &Draft::Empty), ClearStep::Wait);
    assert!(matches!(
        flicker.step(t0 + ms(100), &Draft::Text("x".into())),
        ClearStep::Write(_)
    ));
    assert_eq!(flicker.step(t0 + ms(300), &Draft::Empty), ClearStep::Wait);
    assert_eq!(
        flicker.step(t0 + ms(300) + COMPOSER_STABLE_FOR, &Draft::Empty),
        ClearStep::Cleared
    );

    let mut clear = ComposerClear::new(b"\x05\x15");
    assert_eq!(
        clear.step(t0, &Draft::Text("typed".into())),
        ClearStep::Write(b"\x05\x15".to_vec())
    );
    assert_eq!(
        clear.step(t0 + Duration::from_secs(1), &Draft::Text("typed".into())),
        ClearStep::Wait,
        "the keys are written once"
    );
    assert_eq!(
        clear.step(t0 + Duration::from_secs(2), &Draft::Empty),
        ClearStep::Wait
    );
    assert_eq!(
        clear.step(t0 + Duration::from_secs(3), &Draft::Empty),
        ClearStep::Cleared
    );

    // A line that cannot be read whole is never cleared blind; one that turns
    // unreadable after the keys were written is waited for (a redraw).
    let mut blind = ComposerClear::new(b"\x05\x15");
    assert!(matches!(
        blind.step(t0, &Draft::Unreadable),
        ClearStep::Failed(_)
    ));
    let mut stuck = ComposerClear::new(b"\x05\x15");
    stuck.step(t0, &Draft::Text("x".into()));
    assert_eq!(
        stuck.step(t0 + ms(500), &Draft::Unreadable),
        ClearStep::Wait
    );
    assert!(matches!(
        stuck.step(t0 + COMPOSER_CLEAR_WAIT, &Draft::Unreadable),
        ClearStep::Failed(_)
    ));

    let mut keyless = ComposerClear::new(b"");
    assert!(matches!(
        keyless.step(t0, &Draft::Text("typed".into())),
        ClearStep::Failed(_)
    ));
}

/// The plan carries the keys that empty the line, from the declaration.
#[test]
fn the_plan_names_the_keys_that_empty_the_input_line() {
    let dir = tempfile::tempdir().unwrap();
    let plan = context(dir.path()).plan_stop(&fenced(dir.path(), "/new/ah")).unwrap();
    assert!(!plan.clear_input.is_empty());
}

/// A hand-off that cannot be written is the abort reason the daemon is told,
/// and the transition's files are deleted by `discard_transition`.
#[test]
fn a_handoff_write_failure_names_its_abort_reason_and_a_discard_deletes_the_files() {
    let dir = tempfile::tempdir().unwrap();
    let context = context(dir.path());
    // A directory where the file goes.
    std::fs::create_dir(dir.path().join(handoff_file_name("s1"))).unwrap();
    let error = context.plan_stop(&fenced(dir.path(), "/new/ah")).unwrap_err();
    assert_eq!(error.abort_reason(), ABORT_HANDOFF_WRITE_FAILED);
    std::fs::remove_dir(dir.path().join(handoff_file_name("s1"))).unwrap();

    let plan = context.plan_stop(&fenced(dir.path(), "/new/ah")).unwrap();
    let state = context.upgrade_state_dir();
    std::fs::create_dir_all(state.join("native")).unwrap();
    std::fs::write(state.join("native/t.jsonl"), "{}").unwrap();
    context.discard_transition();
    assert!(!plan.handoff_file.exists() && !state.exists());
}

/// Once the new runner is confirmed the old one deletes what only a failed
/// hand-over needs: the hand-off, the upgrade state, and the files of its own
/// generation the successor does not read. Its final manifest stays.
#[test]
fn after_the_resume_only_what_the_successor_needs_stays() {
    let dir = tempfile::tempdir().unwrap();
    let context = context(dir.path());
    write_manifest(dir.path());
    let plan = context.plan_stop(&fenced(dir.path(), "/new/ah")).unwrap();
    let state = context.upgrade_state_dir();
    std::fs::create_dir_all(state.join("draft")).unwrap();
    std::fs::write(state.join("draft/s1.draft"), "kept").unwrap();
    let claim = dir.path().join("s1.1.claim");
    let previous = dir.path().join("s1.0.json");
    std::fs::write(&claim, "7").unwrap();
    std::fs::write(&previous, "{}").unwrap();

    context.cleanup_after_resume(&plan, &[claim.clone(), previous.clone()]);

    for gone in [&plan.handoff_file, &state, &claim, &previous] {
        assert!(!gone.exists(), "{} should be deleted", gone.display());
    }
    assert!(
        dir.path().join("s1.json").exists(),
        "the final manifest stays"
    );
}

/// The reason codes of a failed hand-over, and the event that carries one.
#[test]
fn a_failed_handover_is_recorded_with_a_code_and_not_a_sentence() {
    for (failure, code) in [
        (
            HandoverFailure::SpawnFailed("no such file".into()),
            "successor-spawn-failed",
        ),
        (HandoverFailure::SuccessorExited, "successor-exited"),
        (HandoverFailure::ResumeNotConfirmed, "resume-not-confirmed"),
    ] {
        assert_eq!(failure.code(), code);
        let ah_rest_api_contract::SessionEvent::SessionActivityObservation(event) =
            failure.event(5)
        else {
            panic!("an activity observation");
        };
        assert_eq!(event.name, b"session.upgrade.failed");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&event.payload).unwrap(),
            serde_json::json!({ "reason": code })
        );
    }
}

#[test]
fn a_runner_in_its_own_user_service_is_unit_hosted_and_a_session_scope_is_not() {
    let unit =
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/ah-runner-sess-9.service\n";
    let generation =
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/ah-runner-sess-9-2.service\n";
    let scope = "0::/user.slice/user-1000.slice/session-3.scope\n";
    let other = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/ah-daemon.service\n";
    assert!(unit_hosted_from_cgroup(unit));
    assert!(unit_hosted_from_cgroup(generation));
    assert!(!unit_hosted_from_cgroup(scope));
    assert!(!unit_hosted_from_cgroup(other));
    assert!(!unit_hosted_from_cgroup(""));
}

fn confirmed_record() -> ActivityRecord {
    let mut record = ActivityRecord::idle();
    record.turn = Turn::Unobservable;
    record
}

/// The resume is confirmed once the idle prompt has held for the quiet
/// period, and not before; anything in between starts the period over.
#[test]
fn the_resume_is_confirmed_after_the_quiet_period() {
    let mut confirmer = ResumeConfirmer::new(false);
    let record = confirmed_record();
    assert!(!confirmer.observe(1_000, &record));
    assert!(!confirmer.observe(1_000 + ah_agent_activity::QUIET_PERIOD_MS - 1, &record));
    assert!(confirmer.observe(1_000 + ah_agent_activity::QUIET_PERIOD_MS, &record));

    let mut menu = confirmed_record();
    menu.ui = Ui::Menu("rate limit".into());
    let mut confirmer = ResumeConfirmer::new(false);
    assert!(!confirmer.observe(0, &record));
    assert!(
        !confirmer.observe(4_000, &menu),
        "a menu restarts the period"
    );
    assert!(!confirmer.observe(8_000, &record));
    assert!(confirmer.observe(8_000 + ah_agent_activity::QUIET_PERIOD_MS, &record));
}

#[test]
fn an_agent_that_starts_its_own_turn_is_confirmed_by_the_turn() {
    let mut running = ActivityRecord::idle();
    running.turn = Turn::Running;
    running.ui = Ui::Unknown;
    let mut confirmer = ResumeConfirmer::new(true);
    assert!(!confirmer.observe(0, &running));
    assert!(confirmer.observe(ah_agent_activity::QUIET_PERIOD_MS, &running));
}

/// The draft comes back as one bracketed paste, not submitted, and its file
/// goes; with none kept there is nothing to type; a failed write keeps the
/// file.
#[test]
fn the_draft_is_typed_back_as_a_paste_and_its_file_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("s1.upgrade");
    let store = ah_agent_activity::DraftStore::new(state.join(crate::runner_upgrade::DRAFT_DIR));

    let mut written = Vec::new();
    assert_eq!(
        restore_draft(&state, "s1", |bytes| {
            written.push(bytes.to_vec());
            true
        }),
        DraftRestore::NothingKept
    );
    assert!(written.is_empty());

    store.write("s1", "half a sentence").unwrap();
    let mut written = Vec::new();
    assert_eq!(
        restore_draft(&state, "s1", |bytes| {
            written.push(bytes.to_vec());
            true
        }),
        DraftRestore::Restored
    );
    assert_eq!(
        written,
        [ah_agent_activity::bracketed_paste("half a sentence")]
    );
    assert!(
        store.read("s1").is_err(),
        "the file is deleted after the restore"
    );

    store.write("s1", "kept").unwrap();
    assert!(matches!(
        restore_draft(&state, "s1", |_| false),
        DraftRestore::Failed(_)
    ));
    assert_eq!(
        store.read("s1").unwrap(),
        "kept",
        "a failed restore keeps the draft"
    );
}

fn record_args(words: &[&str]) -> RecordArgs {
    let mut argv = vec!["record"];
    argv.extend_from_slice(words);
    RecordArgs::parse_from(argv)
}

/// The context is built from the recorder's own arguments: the launch
/// environment without the variable the next runner settles again, the
/// recorder settings the successor repeats, and nothing for a recording that
/// is no session's runner.
#[test]
fn the_context_is_built_from_the_recorders_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("s1.json");
    let socket = dir.path().join("s1.sock");
    let recording = dir.path().join("s1.ahr");
    let mut args = record_args(&[
        "--passthrough",
        "--headless",
        "--session-id",
        "s1",
        "--agent-software",
        "claude",
        "--task-manager-socket",
        "/run/tm.sock",
        "--no-monitoring",
        "--runner-manifest",
        manifest.to_str().unwrap(),
        "--session-socket",
        socket.to_str().unwrap(),
        "--out-file",
        recording.to_str().unwrap(),
        "--env",
        "TOKEN=a=b",
        "--env",
        &format!("{}=/x/agent.json", ah_agents::agent_record::AGENT_FILE_ENV),
        "--repo",
        dir.path().to_str().unwrap(),
        "--",
        "/bin/ah",
        "claude",
        "--no-record",
    ]);
    args.resume_launch = Some(fake_resume);
    let context = HandoverContext::from_args(&args, (100, 30)).expect("a session's runner");
    assert_eq!(context.session_id, "s1");
    assert_eq!(context.generation, 1);
    assert_eq!(context.manifest_path, manifest);
    assert_eq!(
        context.environment,
        vec![("TOKEN".to_string(), "a=b".to_string())]
    );
    assert_eq!(context.session_socket, socket);
    assert_eq!(context.recording, Some(recording));
    assert_eq!(context.pty, (100, 30));
    assert_eq!(context.command, "/bin/ah");
    assert_eq!(context.args, ["claude", "--no-record"].map(String::from));
    assert_eq!(context.software, "claude");
    assert!(context.recorder.passthrough && context.recorder.headless);
    assert!(context.recorder.no_monitoring);
    assert_eq!(
        context.recorder.task_manager_socket.as_deref(),
        Some("/run/tm.sock")
    );
    assert_eq!(context.recorder.agent_software.as_deref(), Some("claude"));
    assert!(context.resume_launch.is_some());

    let no_session = record_args(&["--session-socket", socket.to_str().unwrap(), "--", "x"]);
    assert!(HandoverContext::from_args(&no_session, (80, 24)).is_none());
    let no_socket = record_args(&["--session-id", "s1", "--", "x"]);
    assert!(HandoverContext::from_args(&no_socket, (80, 24)).is_none());
}

/// The group is checked as a whole: a leader that obeys `SIGTERM` and a member
/// that ignores it leaves a group that still has to be killed.
#[cfg(unix)]
#[tokio::test]
async fn a_member_that_ignores_sigterm_is_killed_after_its_leader_has_gone() {
    use std::os::unix::process::CommandExt as _;
    let dir = tempfile::tempdir().unwrap();
    let member = dir.path().join("member.pid");
    let script = format!(
        "(trap '' TERM; sleep 60) & echo $! > '{}'; trap 'exit 0' TERM; wait",
        member.display()
    );
    let mut leader = std::process::Command::new("sh")
        .args(["-c", &script])
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = leader.id();
    let member_pid = loop {
        if let Some(pid) =
            std::fs::read_to_string(&member).ok().and_then(|t| t.trim().parse::<i32>().ok())
        {
            break pid;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    stop_successor(pid, Duration::from_millis(500), || {
        matches!(leader.try_wait(), Ok(Some(_)))
    })
    .await;
    let _ = leader.wait();
    // Reaped by init or by this test's subreaper-less parent: wait for it to go.
    let started = std::time::Instant::now();
    let alive = |pid: i32| {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            !stat
                .rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
        })
    };
    while alive(member_pid) && started.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let survived = alive(member_pid);
    // SAFETY: ends the member this test started, whatever the outcome.
    unsafe { libc::kill(member_pid, libc::SIGKILL) };
    assert!(
        !survived,
        "the member that ignores SIGTERM survived the stop"
    );
}

/// What becomes of the text a clear touched when the transition aborts: left
/// alone while the line still holds it, typed back onto an empty line (as one
/// bracketed paste), and otherwise kept in a file, because typing it onto text
/// would duplicate it.
#[test]
fn the_text_a_failed_clear_touched_is_put_back_or_kept() {
    use ah_agent_activity::Draft;
    let t0 = std::time::Instant::now();
    let touched = |text: &str| {
        let mut clear = ComposerClear::new(b"\x05\x15");
        assert!(matches!(
            clear.step(t0, &Draft::Text(text.into())),
            ClearStep::Write(_)
        ));
        clear
    };
    let never = |_: &[u8]| -> bool { panic!("nothing is typed") };

    // No key was written: nothing to settle.
    let untouched = ComposerClear::new(b"\x05\x15");
    assert_eq!(
        settle_cleared_draft(&untouched, &Draft::Unreadable, never),
        DraftFate::Untouched
    );
    // The line still holds what it held.
    let clear = touched("hello");
    assert_eq!(
        settle_cleared_draft(&clear, &Draft::Text("hello".into()), never),
        DraftFate::Untouched
    );
    // An empty line gets the text back, as one paste that submits nothing.
    let mut typed = Vec::new();
    assert_eq!(
        settle_cleared_draft(&clear, &Draft::Empty, |bytes| {
            typed = bytes.to_vec();
            true
        }),
        DraftFate::Restored
    );
    assert_eq!(typed, bracketed_paste("hello"));
    assert_eq!(
        settle_cleared_draft(&clear, &Draft::Empty, |_| false),
        DraftFate::Kept,
        "text that could not be typed is kept"
    );
    // A line that was altered, or cannot be read, is not typed into.
    assert_eq!(
        settle_cleared_draft(&clear, &Draft::Text("hel".into()), never),
        DraftFate::Kept
    );
    assert_eq!(
        settle_cleared_draft(&clear, &Draft::Unreadable, never),
        DraftFate::Kept
    );
}

/// An abort that keeps the draft deletes the rest of the transition's state
/// and the hand-off, and leaves the text where the person can recover it.
#[test]
fn an_abort_that_keeps_the_draft_deletes_everything_else() {
    let dir = tempfile::tempdir().unwrap();
    let context = context(dir.path());
    let plan = context.plan_stop(&fenced(dir.path(), "/new/ah")).unwrap();
    let state = context.upgrade_state_dir();
    std::fs::create_dir_all(state.join("native")).unwrap();
    std::fs::write(state.join("native/t.jsonl"), "{}").unwrap();
    std::fs::write(state.join("restart-capture.json"), "{}").unwrap();
    DraftStore::new(state.join(DRAFT_DIR)).write("s1", "checkpoint draft").unwrap();

    context.discard_transition_keeping_draft("the text that was cleared");

    assert!(!plan.handoff_file.exists());
    assert!(!state.join("native").exists() && !state.join("restart-capture.json").exists());
    assert_eq!(
        DraftStore::new(state.join(DRAFT_DIR)).read("s1").unwrap(),
        "the text that was cleared"
    );
}
