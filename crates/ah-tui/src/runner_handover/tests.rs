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
    ABORT_RESUME_UNSUPPORTED, ABORT_SANDBOX_NOT_ADOPTABLE, SavedNativeSession,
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

/// The host's sandbox answer for a launch on the host.
fn unsandboxed(_args: &[String]) -> Result<Option<String>, String> {
    Ok(None)
}

/// The host's sandbox answer for a launch in the default local sandbox.
fn local_sandbox(_args: &[String]) -> Result<Option<String>, String> {
    Ok(Some("local".into()))
}

/// The host's sandbox answer for arguments it cannot read.
fn unreadable(_args: &[String]) -> Result<Option<String>, String> {
    Err("does not parse".into())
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
        launch_sandbox: Some(unsandboxed),
        own_exe: Some(PathBuf::from("/old/ah")),
        rollback: false,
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
}

/// A sandboxed launch is refused before the fence: its successor's launch
/// would provision a new sandbox rather than adopt this one
/// (`specs/Live-Upgrades.md` § Stop and resume, step 4), and no backend can
/// be adopted yet. So is a launch whose sandbox cannot be told.
#[test]
fn a_sandboxed_launch_is_refused_until_its_sandbox_can_be_adopted() {
    let dir = tempfile::tempdir().unwrap();
    let refusal = |sandbox: Option<LaunchSandboxFn>| {
        let mut context = context(dir.path());
        context.launch_sandbox = sandbox;
        context.refusal(&HostFacts::default())
    };

    let sandboxed = refusal(Some(local_sandbox)).expect("a sandboxed launch is refused");
    assert_eq!(sandboxed.reason, ABORT_SANDBOX_NOT_ADOPTABLE);
    assert!(
        sandboxed.detail.contains("\"local\""),
        "{}",
        sandboxed.detail
    );

    let unread = refusal(Some(unreadable)).expect("an unreadable launch is refused");
    assert_eq!(unread.reason, ABORT_SANDBOX_NOT_ADOPTABLE);
    assert!(
        unread.detail.contains("does not parse"),
        "{}",
        unread.detail
    );

    let untold = refusal(None).expect("a launch nobody can judge is refused");
    assert_eq!(untold.reason, ABORT_SANDBOX_NOT_ADOPTABLE);

    assert_eq!(refusal(Some(unsandboxed)), None);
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
    #[cfg(unix)]
    {
        let elsewhere = dir.path().join("elsewhere.json");
        running_manifest(&elsewhere, serde_json::json!({"state": "resumed"}));
        let linked = dir.path().join("linked.json");
        std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
        assert!(!successor_has_resumed(&linked, &expected()));
    }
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
        stop_successor(
            pid,
            Duration::from_millis(500),
            || matches!(child.try_wait(), Ok(Some(_))),
            &mut SuccessorTree::new(pid),
        )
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
    // Once the runner has made its session cgroup, it is in a cgroup below its
    // unit's; in the daemon's unit that one is named for the runner.
    let moved = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/ah-runner-sess-9.service/runner\n";
    let moved_child = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/ah-daemon.service/ah-runner-sess-9-77/runner\n";
    let in_another_runners = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/ah-runner-other-1.service/ah-runner-sess-9-77/runner\n";
    let scope_in_service = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/ah-runner-sess-9.service/x.scope/y\n";
    assert!(unit_hosted_from_cgroup(unit));
    assert!(unit_hosted_from_cgroup(generation));
    assert!(unit_hosted_from_cgroup(moved));
    assert!(!unit_hosted_from_cgroup(moved_child));
    assert!(!unit_hosted_from_cgroup(in_another_runners));
    assert!(!unit_hosted_from_cgroup(scope_in_service));
    assert!(!unit_hosted_from_cgroup(scope));
    assert!(!unit_hosted_from_cgroup(other));
    assert!(!unit_hosted_from_cgroup(""));
}

/// The successor of a unit-hosted runner is a unit of its own named for its
/// generation, and is unit-hosted in turn: its own hand-over goes the same way.
#[test]
fn a_successor_unit_is_named_for_its_generation_and_is_unit_hosted() {
    let unit = successor_unit_name("sess-9", 2);
    assert_eq!(unit, "ah-runner-sess-9-2");
    let cgroup =
        format!("0::/user.slice/user-1000.slice/user@1000.service/app.slice/{unit}.service\n");
    assert!(unit_hosted_from_cgroup(&cgroup));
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
    assert!(context.launch_sandbox.is_none(), "only the CLI sets it");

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
    stop_successor(
        pid,
        Duration::from_millis(500),
        || matches!(leader.try_wait(), Ok(Some(_))),
        &mut SuccessorTree::new(pid),
    )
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

// ---- The rollback (`specs/Live-Upgrades.md` § Failure and rollback) ----------

/// The agent file's record of an executable, as a launch writes it.
fn record_of(executable: &Path) -> ah_agents::agent_record::AgentRecord {
    let canonical = executable.canonicalize().unwrap();
    ah_agents::agent_record::AgentRecord {
        software: "claude".into(),
        executable: executable.to_path_buf(),
        identity: ah_agents::agent_record::FileIdentity::of(&canonical).unwrap(),
        canonical_executable: canonical,
        version: Some("2.1.312".into()),
        resolution: ah_agents::agent_record::RecordedResolution {
            override_env_var: "AH_CLAUDE_BINARY".into(),
            override_value: Some("/the/override".into()),
            home: None,
            path: None,
        },
    }
}

/// A session at the failed hand-over: the hand-off written by the stop, the
/// native session files saved at the checkpoint (and the new executable having
/// migrated the original), and the executable the agent ran.
struct Failed {
    dir: tempfile::TempDir,
    context: HandoverContext,
    plan: StopPlan,
    transcript: PathBuf,
}

fn failed_handover() -> Failed {
    let dir = tempfile::tempdir().unwrap();
    let context = context(dir.path());
    write_manifest(dir.path());
    let transcript = dir.path().join("native-1.jsonl");
    std::fs::write(&transcript, "before the upgrade\n").unwrap();
    // The state directory the checkpoint left, listing the copy it made.
    let state = context.upgrade_state_dir();
    std::fs::create_dir_all(state.join("native")).unwrap();
    let copy = state.join("native/native-1.jsonl");
    std::fs::copy(&transcript, &copy).unwrap();
    std::fs::write(
        state.join(crate::runner_upgrade::NATIVE_COPY_MANIFEST),
        serde_json::to_vec(&SavedNativeSession {
            agent: "claude-code".into(),
            native_session_id: "native-1".into(),
            files: vec![crate::runner_upgrade::SavedFile {
                original: transcript.clone(),
                copy,
            }],
        })
        .unwrap(),
    )
    .unwrap();
    let mut plan = context.plan_stop(&fenced(dir.path(), "/new/ah")).unwrap();
    // What the new executable did to the session while it failed to resume it.
    std::fs::write(&transcript, "migrated by the new executable\n").unwrap();
    let previous = dir.path().join("claude-1");
    #[cfg(unix)]
    ah_test_process_tree::write_executable(&previous, "#!/bin/sh\nexit 0\n").unwrap();
    // The rollback only identifies the file, never runs it; the helper above
    // comes from a Unix-only dev-dependency.
    #[cfg(not(unix))]
    std::fs::write(&previous, "#!/bin/sh\nexit 0\n").unwrap();
    plan.previous_agent = Some(record_of(&previous));
    Failed {
        dir,
        context,
        plan,
        transcript,
    }
}

/// The rollback restores the files saved at the checkpoint and rewrites the
/// hand-off for the previous build: generation `+2`, the old runner's own
/// executable, the same resume argv and environment, the previous agent
/// executable as a pin (its canonical path, with the override it hides), the
/// reason, and the numbering to continue after.
#[test]
fn the_rollback_restores_the_session_files_and_rewrites_the_handoff_for_the_previous_build() {
    let failed = failed_handover();
    let before = Handoff::read(&failed.plan.handoff_file).unwrap();
    let rollback = failed
        .context
        .plan_rollback(&failed.plan, &HandoverFailure::SuccessorExited, Some(77))
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(&failed.transcript).unwrap(),
        "before the upgrade\n",
        "what the new executable migrated is overwritten by the copy"
    );
    assert_eq!(rollback.generation, 3);
    assert_eq!(rollback.program, "/old/ah", "the previous build's runner");
    assert_eq!(rollback.manifest, failed.dir.path().join("s1.3.json"));
    let handoff = Handoff::read(&rollback.handoff_file).unwrap();
    assert_eq!(handoff.runner_generation, 3);
    assert_eq!(handoff.command, "/old/ah");
    assert_eq!(
        handoff.predecessor_manifest,
        failed.dir.path().join("s1.json")
    );
    assert_eq!(handoff.runner_manifest, Some(rollback.manifest.clone()));
    assert_eq!(handoff.rollback_reason.as_deref(), Some("successor-exited"));
    assert_eq!(handoff.continue_after, Some(77));
    assert_eq!(handoff.args, before.args, "the same resume argv");
    assert_eq!(handoff.environment, before.environment, "and environment");
    let pin = handoff.agent_pin.expect("the previous executable is pinned");
    assert_eq!(pin.env_var, "AH_CLAUDE_BINARY");
    assert_eq!(
        PathBuf::from(&pin.value),
        failed.dir.path().join("claude-1").canonicalize().unwrap()
    );
    assert_eq!(pin.original.as_deref(), Some("/the/override"));
    // The hand-off names a rollback two generations back, which the adoption
    // accepts (the old runner's manifest is `final`).
    ah_agents::runner_handoff::finalize_manifest(&failed.context.manifest_path, Some(5), 1)
        .unwrap();
    assert!(
        Handoff::read(&rollback.handoff_file)
            .unwrap()
            .check_predecessor(|_, _| false)
            .is_ok()
    );

    // The rollback runner is started with the adoption argv.
    let started = failed
        .context
        .start_rollback(&rollback, |argv| {
            assert_eq!(
                argv,
                vec![
                    OsString::from("/old/ah"),
                    OsString::from("agent"),
                    OsString::from("record"),
                    OsString::from("--adopt"),
                    rollback.handoff_file.clone().into_os_string(),
                ]
            );
            Ok(4242)
        })
        .unwrap();
    assert_eq!(started.pid, 4242);
    assert_eq!(started.manifest, rollback.manifest);
}

/// A rollback that cannot put the session back as it was does not start the
/// previous executable on what is left: it fails with a reason that names why,
/// and the executable it would run is checked first for being the file that ran
/// (gone, replaced in place, or never recorded).
#[test]
fn a_rollback_that_cannot_restore_or_find_the_previous_executable_fails_with_a_reason() {
    // The saved files cannot be read back.
    let failed = failed_handover();
    std::fs::remove_file(
        failed
            .context
            .upgrade_state_dir()
            .join(crate::runner_upgrade::NATIVE_COPY_MANIFEST),
    )
    .unwrap();
    let why = failed
        .context
        .plan_rollback(&failed.plan, &HandoverFailure::ResumeNotConfirmed, None)
        .unwrap_err();
    assert_eq!(why.code(), "native-files-not-restored", "{why:?}");

    // The executable is gone.
    let failed = failed_handover();
    std::fs::remove_file(failed.dir.path().join("claude-1")).unwrap();
    let why = failed
        .context
        .plan_rollback(&failed.plan, &HandoverFailure::ResumeNotConfirmed, None)
        .unwrap_err();
    assert_eq!(why.code(), "previous-executable-unusable", "{why:?}");

    // An install replaced the file in place: it is not what ran.
    let failed = failed_handover();
    std::fs::write(
        failed.dir.path().join("claude-1"),
        "#!/bin/sh\n# a newer one\nexit 0\n",
    )
    .unwrap();
    let why = failed
        .context
        .plan_rollback(&failed.plan, &HandoverFailure::ResumeNotConfirmed, None)
        .unwrap_err();
    assert_eq!(why.code(), "previous-executable-unusable", "{why:?}");
    assert!(
        why.detail().contains("replaced in place"),
        "{}",
        why.detail()
    );

    // The record names no override variable to pin the executable through.
    let mut failed = failed_handover();
    failed.plan.previous_agent.as_mut().unwrap().resolution.override_env_var.clear();
    let why = failed
        .context
        .plan_rollback(&failed.plan, &HandoverFailure::ResumeNotConfirmed, None)
        .unwrap_err();
    assert_eq!(why.code(), "previous-executable-unusable", "{why:?}");

    // The agent file recorded nothing.
    let mut failed = failed_handover();
    failed.plan.previous_agent = None;
    let why = failed
        .context
        .plan_rollback(&failed.plan, &HandoverFailure::ResumeNotConfirmed, None)
        .unwrap_err();
    assert_eq!(why.code(), "previous-executable-unusable", "{why:?}");
}

/// The rollback runner continues the frame numbering after every number used:
/// the old runner's own, the stood-down new runner's (its final manifest says),
/// and, for a new runner that was killed and so could not say, past a block
/// that runner cannot have used up; with no new runner, the old runner's own.
#[test]
fn the_rollback_continues_the_frame_numbering_past_every_number_used() {
    let failed = failed_handover();
    let context = &failed.context;
    assert_eq!(context.rollback_continue_after(Some(10), false), Some(10));
    assert_eq!(
        context.rollback_continue_after(None, true),
        Some(SEQUENCE_GAP_AFTER_KILL),
        "a runner with no numbering of its own still skips past a new runner that may have used some"
    );
    assert_eq!(context.rollback_continue_after(None, false), None);
    assert_eq!(
        context.rollback_continue_after(Some(10), true),
        Some(10 + SEQUENCE_GAP_AFTER_KILL),
        "a new runner that left no final manifest may have used any number"
    );
    // The new runner stood down and said where it ended.
    let successor = failed.dir.path().join("s1.2.json");
    std::fs::write(
        &successor,
        serde_json::json!({
            "pid": 1, "state": "running", "session_id": "s1",
            "session_socket": failed.dir.path().join("s1.sock"), "runner_generation": 2,
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        context.rollback_continue_after(Some(10), true),
        Some(10 + SEQUENCE_GAP_AFTER_KILL),
        "a manifest that is not final says nothing"
    );
    ah_agents::runner_handoff::finalize_manifest(&successor, Some(31), 1).unwrap();
    assert_eq!(context.rollback_continue_after(Some(10), true), Some(31));
    assert_eq!(context.successor_last_emitted(), Some(31));
}

/// A new runner that obeys the request to stand down ends, with its agent's
/// group; one that does not is killed with its group after the grace.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_runner_is_asked_to_stand_down_and_killed_with_its_group_when_it_does_not() {
    use std::os::unix::process::CommandExt as _;
    let dir = tempfile::tempdir().unwrap();
    for obeys in [true, false] {
        let seen = dir.path().join(format!("asked-{obeys}"));
        let script = if obeys {
            format!(
                "trap 'echo asked > {}; exit 0' USR1; sleep 60 & wait",
                seen.display()
            )
        } else {
            "trap '' USR1; sleep 60 & wait".to_string()
        };
        let mut child = std::process::Command::new("sh")
            .args(["-c", &script])
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        tokio::time::sleep(Duration::from_millis(300)).await;
        stand_down_successor(
            pid,
            Duration::from_secs(2),
            || matches!(child.try_wait(), Ok(Some(_))),
            || false,
            &mut SuccessorTree::new(pid),
        )
        .await;
        let _ = child.wait();
        assert_eq!(
            seen.exists(),
            obeys,
            "a runner that obeys is asked with SIGUSR1, and not told to end the session"
        );
        // The member of the group (the agent) is gone with it either way.
        let started = std::time::Instant::now();
        // SAFETY: signal 0 only asks whether the group has a member.
        while unsafe { libc::kill(-(pid as i32), 0) } == 0
            && started.elapsed() < Duration::from_secs(5)
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            // SAFETY: as above.
            unsafe { libc::kill(-(pid as i32), 0) } != 0,
            "the group is gone (obeys: {obeys})"
        );
    }
}

#[test]
fn the_native_resume_command_is_the_agents_own() {
    assert_eq!(
        native_resume_command("claude", "abc"),
        "claude --resume abc"
    );
    assert_eq!(native_resume_command("codex", "abc"), "codex resume abc");
    assert!(native_resume_command("goose", "abc").contains("abc"));
}

/// A rollback runner's pin is its own: the environment it hands on to a later
/// upgrade carries neither the pin nor the original it hides, but keeps what
/// else the launch had.
#[test]
fn the_pin_of_a_rollback_runner_is_not_handed_on() {
    let mut args = crate::record::RecordArgs::parse_from([
        "record",
        "--session-id",
        "s1",
        "--session-socket",
        "/s1.sock",
        "--runner-manifest",
        "/s1.3.json",
        "--env",
        "KEEP=1",
        "--env",
        "AH_CLAUDE_BINARY=/the/override",
        "--env",
        "AH_CLAUDE_BINARY=/pinned/claude",
        "--env",
        "AH_RUNNER_AGENT_PIN_ORIGINAL=/the/override",
        "--",
        "ah",
        "claude",
    ]);
    args.adoption.adopted = Some(crate::runner_adopt::Adopted {
        runner_generation: 3,
        predecessor_manifest: PathBuf::from("/s1.json"),
        resources: Default::default(),
        last_emitted_frame_seq: None,
        claim: PathBuf::from("/s1.3.claim"),
        handoff_file: PathBuf::from("/s1.handoff.json"),
        previous_manifest: PathBuf::from("/s1.json"),
        rollback_reason: Some("successor-exited".into()),
        agent_pin: Some(ah_agents::runner_handoff::AgentPin {
            env_var: "AH_CLAUDE_BINARY".into(),
            value: "/pinned/claude".into(),
            original: Some("/the/override".into()),
        }),
        ledger_rebuild: None,
    });
    let context = HandoverContext::from_args(&args, (80, 24)).unwrap();
    assert!(context.rollback);
    assert_eq!(context.generation, 3);
    assert_eq!(
        context.environment,
        vec![
            ("KEEP".to_string(), "1".to_string()),
            ("AH_CLAUDE_BINARY".to_string(), "/the/override".to_string()),
        ],
        "the launch's own override stays; the pin and the note of it go"
    );
    assert_eq!(
        context.predecessor_state_dir(),
        crate::runner_upgrade::upgrade_state_dir(Path::new("/"), "s1", 1),
        "a rollback reads the capture and the draft of the old runner, two generations back"
    );
}

/// A new runner that never started never ran the new executable: the rollback
/// does not touch the session files (there is nothing to put back), where for
/// every other failure it restores them.
#[test]
fn a_new_runner_that_never_started_leaves_the_session_files_alone() {
    let failed = failed_handover();
    failed
        .context
        .plan_rollback(
            &failed.plan,
            &HandoverFailure::SpawnFailed("no such file".into()),
            None,
        )
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&failed.transcript).unwrap(),
        "migrated by the new executable\n",
        "nothing was restored"
    );
}

#[cfg(target_os = "linux")]
fn process_runs(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        !stat
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
    })
}

/// The agent is not in the new runner's process group: the recorder starts it
/// as the leader of a session of its own, so killing the runner's group leaves
/// it alive. A runner that ignores the request to stand down is killed with its
/// tree, the agent in its own session included, and the stop reports it gone;
/// without that, a rollback would restore the files under a live agent and start
/// a second one.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_in_a_session_of_its_own_is_killed_with_a_new_runner_that_ignores_the_request() {
    use std::os::unix::process::CommandExt as _;
    let dir = tempfile::tempdir().unwrap();
    let agent_pid = dir.path().join("agent.pid");
    // The runner starts its "agent" as a session leader (what the PTY spawn
    // does) and ignores SIGUSR1.
    let script = format!(
        "trap '' USR1; setsid sleep 60 & echo $! > '{}'; wait",
        agent_pid.display()
    );
    let mut runner = std::process::Command::new("sh")
        .args(["-c", &script])
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = runner.id();
    let agent: u32 = loop {
        if let Some(agent) =
            std::fs::read_to_string(&agent_pid).ok().and_then(|t| t.trim().parse().ok())
        {
            break agent;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    // SAFETY: reads the session id of the process this test started.
    assert_ne!(
        unsafe { libc::getsid(agent as i32) },
        unsafe { libc::getsid(pid as i32) },
        "the stand-in agent leads a session of its own, as a PTY agent does"
    );
    let mut tree = SuccessorTree::new(pid);
    let ended = stand_down_successor(
        pid,
        Duration::from_secs(1),
        || matches!(runner.try_wait(), Ok(Some(_))),
        || false,
        &mut tree,
    )
    .await;
    let _ = runner.wait();
    assert_eq!(ended, StopEnd::Gone, "{ended:?}");
    assert!(!process_runs(agent), "the agent in its own session is gone");
}

/// The same for a new runner that ended by itself and left its agent behind:
/// what was seen of its tree while it was waited on is killed.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_a_dead_new_runner_left_behind_is_found_by_what_was_seen_of_its_tree() {
    use std::os::unix::process::CommandExt as _;
    let dir = tempfile::tempdir().unwrap();
    let agent_pid = dir.path().join("agent.pid");
    let script = format!(
        "setsid sleep 60 & echo $! > '{}'; sleep 1; kill -9 $$",
        agent_pid.display()
    );
    let mut runner = std::process::Command::new("sh")
        .args(["-c", &script])
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = runner.id();
    let mut tree = SuccessorTree::new(pid);
    let agent: u32 = loop {
        tree.tick();
        if let Some(agent) =
            std::fs::read_to_string(&agent_pid).ok().and_then(|t| t.trim().parse().ok())
        {
            break agent;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    tree.refresh();
    let _ = runner.wait();
    assert!(
        process_runs(agent),
        "the agent outlives the runner that was killed"
    );
    let ended = stop_successor(pid, Duration::from_millis(200), || true, &mut tree).await;
    assert_eq!(ended, StopEnd::Gone, "{ended:?}");
    assert!(!process_runs(agent));
}

/// A new runner that confirms its resume during the stand-down grace is not
/// killed: the manifest is read again before every signal that kills, and the
/// answer is `Resumed`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_runner_that_confirms_during_the_grace_is_not_killed() {
    use std::os::unix::process::CommandExt as _;
    let mut runner = std::process::Command::new("sh")
        .args(["-c", "trap '' USR1; sleep 60 & wait"])
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = runner.id();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = std::time::Instant::now();
    let mut tree = SuccessorTree::new(pid);
    let ended = stand_down_successor(
        pid,
        Duration::from_secs(5),
        || matches!(runner.try_wait(), Ok(Some(_))),
        // It confirms half a second into the grace.
        || started.elapsed() > Duration::from_millis(500),
        &mut tree,
    )
    .await;
    assert_eq!(ended, StopEnd::Resumed);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "it did not wait out the grace"
    );
    assert!(
        runner.try_wait().unwrap().is_none(),
        "the runner that confirmed was not killed"
    );
    // SAFETY: ends the runner this test started.
    unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
    let _ = runner.wait();
}

/// A unit successor's main process is reaped by the user manager as soon as it
/// exits, so its pid can name another process: here a process of this test,
/// in a group of its own, stands for that other process (its start time is not
/// the one the successor was seen with). It is not taken for the runner, and
/// stopping the successor signals neither it nor its group: a unit is signalled
/// through the user manager, by name (this unit name names no unit).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_unit_successor_whose_pid_was_reused_is_not_running_and_is_not_signalled() {
    use std::os::unix::process::CommandExt as _;
    let mut other = std::process::Command::new("sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .expect("a process standing for the one the pid was given to");
    let pid = other.id();
    let start_ticks = process_start_ticks(pid).expect("its start time");
    let successor = UnitSuccessor {
        unit: format!("ah-runner-test-reused-pid-{pid}"),
        pid,
        start_ticks: start_ticks + 1,
        cgroup: None,
    };
    assert!(!successor.running(), "a reused pid is not the runner");

    let ended = stop_successor_target(
        &SuccessorTarget::Unit(successor.clone()),
        Duration::from_millis(200),
        || true,
        &mut SuccessorTree::for_unit(&successor),
    )
    .await;
    assert_eq!(ended, StopEnd::Gone);
    let ended = stand_down_successor_target(
        &SuccessorTarget::Unit(successor.clone()),
        Duration::from_millis(200),
        || true,
        || false,
        &mut SuccessorTree::for_unit(&successor),
    )
    .await;
    assert_eq!(ended, StopEnd::Gone);
    assert!(
        matches!(other.try_wait(), Ok(None)),
        "the process the pid now names was not signalled"
    );
    let _ = other.kill();
    let _ = other.wait();
}

/// A unit's main process is identified by its cgroup: only the unit's own
/// service counts, for a process in its cgroup or below it, and the service's
/// cgroup v2 path is kept to read what is left of the unit.
#[test]
fn a_unit_successor_is_known_by_its_own_service_cgroup() {
    let v2 = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/ah-runner-s-2.service\n";
    assert_eq!(
        unit_cgroup(v2, "ah-runner-s-2"),
        Some(UnitCgroup {
            v2_path: Some(
                "/user.slice/user-1000.slice/user@1000.service/app.slice/ah-runner-s-2.service"
                    .to_string()
            )
        })
    );
    assert_eq!(unit_cgroup(v2, "ah-runner-s-1"), None);
    assert_eq!(unit_cgroup(v2, "ah-runner-s"), None);
    let v1 = "1:name=systemd:/user.slice/user@1000.service/app.slice/ah-runner-s-2.service\n";
    assert_eq!(
        unit_cgroup(v1, "ah-runner-s-2"),
        Some(UnitCgroup { v2_path: None })
    );
    assert_eq!(unit_cgroup("", "ah-runner-s-2"), None);
    // A runner that moved below its unit's cgroup is still in the unit, and the
    // unit's own cgroup is the one to read.
    let moved = v2.replace(".service\n", ".service/runner\n");
    assert_eq!(
        unit_cgroup(&moved, "ah-runner-s-2"),
        unit_cgroup(v2, "ah-runner-s-2")
    );
    assert_eq!(unit_cgroup(&moved, "ah-runner-s-1"), None);
}

/// A unit is occupied while anything is left in its cgroup or below it, which
/// only the kernel's `populated` line says: a runner's own unit cgroup lists no
/// process once the runner has moved below it.
#[cfg(unix)]
#[test]
fn a_unit_whose_runner_moved_below_its_cgroup_is_occupied() {
    let dir = tempfile::tempdir().expect("tempdir");
    let successor = UnitSuccessor {
        unit: "ah-runner-test-occupied-2".to_string(),
        pid: 0,
        start_ticks: 0,
        cgroup: Some(dir.path().to_path_buf()),
    };
    std::fs::write(dir.path().join("cgroup.procs"), "").expect("procs");
    let events = dir.path().join("cgroup.events");
    std::fs::write(&events, "populated 1\nfrozen 0\n").expect("events");
    assert!(successor.occupied());
    std::fs::write(&events, "populated 0\nfrozen 0\n").expect("events");
    assert!(!successor.occupied());
    std::fs::remove_file(&events).expect("remove");
    assert!(!successor.occupied(), "a unit that is gone has no cgroup");
}
