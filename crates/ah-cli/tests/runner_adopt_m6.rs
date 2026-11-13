// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M6, slice 1: a runner started with `ah agent record --adopt <hand-off>`
//! takes over a session from the runner before it (`specs/Live-Upgrades.md`
//! § Stop and resume, steps 4 and 5).
//!
//! What is proven, against the real `ah` binary and the real filesystem:
//!
//! * the new runner adopts what the hand-off file names: it starts in the
//!   hand-off's workspace, the child has the hand-off's environment, it binds
//!   the session socket the old runner released, and it appends to the
//!   session's `.ahr` as the next generation instead of starting a new one;
//! * it writes its own manifest as `{session}.{generation}.json`, in the state
//!   `running`, and removes it when the session ends (a Stop); an agent that
//!   exits before the resume is confirmed (nothing here confirms it: the
//!   stand-in agent draws no idle prompt) is a failed resume, so the runner
//!   stands down instead (`specs/Live-Upgrades.md` § Failure and rollback): its
//!   manifest stays, `final`, with its claim, for the runner that takes the
//!   session back;
//! * it refuses to start (and starts nothing) while the runner it replaces is
//!   alive and has not written its final manifest, when it is not the next
//!   generation, and when the hand-off file is readable by other users: the
//!   file holds secrets.
//!
//! Nothing is mocked: the "old runner" is a manifest and a recording on disk,
//! which is all a new runner ever reads of it.
//!
//! @tag live-upgrades
//! @tag integration

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use ah_agents::runner_handoff::{AdoptedResources, HANDOFF_SCHEMA, Handoff};

#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use scratch_home::ScratchWorld;

const SESSION: &str = "sess-adopt";

/// A session as its old runner left it, in a scratch world.
struct Left {
    world: ScratchWorld,
    workspace: PathBuf,
    recording: PathBuf,
    runners: PathBuf,
    socket: PathBuf,
}

impl Left {
    /// The old runner's recording (one output record), its released session
    /// socket (the path is left, nothing listens), and its manifest.
    fn new(prefix: &str, manifest: serde_json::Value) -> Self {
        let world = ScratchWorld::new(prefix).expect("scratch world");
        let runners = world.ah_home().join("s").join("runners");
        std::fs::create_dir_all(&runners).unwrap();
        let workspace = world.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let recording = world.path().join("rec.ahr");
        let mut writer =
            ah_recorder::AhrWriter::create(&recording, ah_recorder::WriterConfig::default())
                .unwrap();
        writer
            .append_record_sync(ah_recorder::Record::Data(ah_recorder::RecData::new(
                1,
                0,
                b"old generation output\r\n".to_vec(),
            )))
            .unwrap();
        writer.finalize().unwrap();
        let socket = world.path().join("ses.sock");
        drop(UnixListener::bind(&socket).unwrap());
        std::fs::write(
            runners.join(format!("{SESSION}.json")),
            manifest.to_string(),
        )
        .unwrap();
        Self {
            world,
            workspace,
            recording,
            runners,
            socket,
        }
    }

    /// The hand-off of generation `generation`, starting `script` under `sh`.
    fn handoff(&self, generation: u64, script: &str) -> Handoff {
        Handoff {
            schema: HANDOFF_SCHEMA.into(),
            session_id: SESSION.into(),
            runner_generation: generation,
            predecessor_manifest: self.runners.join(format!("{SESSION}.json")),
            environment: vec![("ADOPT_TOKEN".into(), "from-the-handoff".into())],
            adopted: AdoptedResources {
                workspace: Some(self.workspace.clone()),
                sandbox: Some("sandbox-1".into()),
                ..AdoptedResources::default()
            },
            session_socket: self.socket.clone(),
            recording: Some(self.recording.clone()),
            pty_cols: 100,
            pty_rows: 30,
            command: "sh".into(),
            args: vec!["-c".into(), script.into()],
            recorder: Default::default(),
            runner_manifest: None,
            rollback_reason: None,
            continue_after: None,
            agent_pin: None,
        }
    }

    /// `ah agent record --headless --adopt <file>` in the world.
    fn adopt_command(&self, handoff: &Handoff, mode: u32) -> Command {
        let file = self.runners.join(format!("{SESSION}.handoff.json"));
        handoff.write(&file).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        let mut command = self.world.command(env!("CARGO_BIN_EXE_ah"));
        command
            .args(["agent", "record", "--headless", "--adopt"])
            .arg(&file)
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_RUNNER_AGENT_FILE");
        command
    }
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn the_new_runner_adopts_the_workspace_socket_and_recording() {
    let left = Left::new(
        "ah-adopt-",
        serde_json::json!({"pid": 1, "runner_generation": 1, "state": "final"}),
    );
    let marker = left.world.path().join("child.out");
    let script = format!(
        "pwd > '{m}'; echo \"$ADOPT_TOKEN\" >> '{m}'; echo adopted-output; sleep 3",
        m = marker.display()
    );
    let mut command = left.adopt_command(&left.handoff(2, &script), 0o600);
    let mut tree = ah_test_process_tree::ProcessTree::new("runner_adopt");
    let child = tree.spawn(&mut command).expect("start the adopting runner");

    wait_for("the adopted child to run", || marker.exists());
    let seen = std::fs::read_to_string(&marker).unwrap();
    let mut lines = seen.lines();
    assert_eq!(
        Path::new(lines.next().unwrap()).canonicalize().unwrap(),
        left.workspace.canonicalize().unwrap(),
        "the child starts in the hand-off's workspace"
    );
    assert_eq!(
        lines.next(),
        Some("from-the-handoff"),
        "and has the hand-off's environment"
    );

    let manifest = read_json(&left.runners.join(format!("{SESSION}.2.json")));
    assert_eq!(manifest["runner_generation"], 2);
    assert_eq!(manifest["state"], "running");
    assert_eq!(manifest["session_id"], SESSION);
    assert_eq!(manifest["adopted"]["resources"]["sandbox"], "sandbox-1");
    UnixStream::connect(&left.socket).expect("the new runner serves the released session socket");

    // The child ends after a moment and the runner exits with it, flushing
    // the recording as a runner does.
    let status = child.wait().expect("the adopting runner ends");
    assert!(
        status.success(),
        "the adopting runner exits cleanly: {status:?}"
    );
    // The stand-in agent ended before any resume was confirmed: the runner
    // stood down, leaving its final manifest for the runner that takes the
    // session back.
    assert_eq!(
        read_json(&left.runners.join(format!("{SESSION}.2.json")))["state"],
        "final",
        "a runner that stands down writes its manifest final"
    );
    tree.teardown();

    let mut reader = ah_recorder::AhrReader::new(&left.recording).unwrap();
    let data: Vec<u8> = reader
        .read_all_events()
        .unwrap()
        .into_iter()
        .filter_map(|event| match event {
            ah_recorder::AhrEvent::Data { data, .. } => Some(data),
            _ => None,
        })
        .flatten()
        .collect();
    let text = String::from_utf8_lossy(&data);
    let old = text.find("old generation output").expect("the old generation's output is kept");
    let new = text.find("adopted-output").expect("the new generation's output is appended");
    assert!(old < new, "appended after, not before: {text}");
}

#[test]
fn a_runner_that_still_writes_is_not_replaced() {
    // This test process stands for the old runner: alive, and with no final
    // manifest.
    let left = Left::new(
        "ah-adopt-",
        serde_json::json!({"pid": std::process::id(), "runner_generation": 1}),
    );
    let marker = left.world.path().join("child.out");
    let script = format!("echo ran > '{}'", marker.display());
    let mut command = left.adopt_command(&left.handoff(2, &script), 0o600);
    let mut tree = ah_test_process_tree::ProcessTree::new("runner_adopt_alive");
    let output = tree.output(&mut command).unwrap();
    assert!(!output.status.success(), "must refuse: {output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("still running"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!marker.exists(), "nothing was started");
    assert!(
        !left.runners.join(format!("{SESSION}.2.json")).exists(),
        "no manifest was written"
    );
}

#[test]
fn a_hand_off_for_the_wrong_generation_or_readable_by_others_is_refused() {
    let left = Left::new(
        "ah-adopt-",
        serde_json::json!({"pid": 1, "runner_generation": 1, "state": "final"}),
    );
    let marker = left.world.path().join("child.out");
    let script = format!("echo ran > '{}'", marker.display());
    let mut tree = ah_test_process_tree::ProcessTree::new("runner_adopt_refused");

    let mut skipped = left.adopt_command(&left.handoff(3, &script), 0o600);
    let output = tree.output(&mut skipped).unwrap();
    assert!(!output.status.success(), "generation 3 after 1: {output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("next generation"));

    let mut open = left.adopt_command(&left.handoff(2, &script), 0o644);
    let output = tree.output(&mut open).unwrap();
    assert!(
        !output.status.success(),
        "a world-readable hand-off: {output:?}"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("readable by users other than"));
    assert!(!marker.exists(), "nothing was started");
}

#[test]
fn a_second_adopter_of_the_same_generation_is_refused_and_disturbs_nothing() {
    let left = Left::new(
        "ah-adopt-",
        serde_json::json!({"pid": 1, "runner_generation": 1, "state": "final"}),
    );
    let marker = left.world.path().join("child.out");
    let script = format!(
        "echo first >> '{m}'; echo first-output; sleep 4",
        m = marker.display()
    );
    let mut first = left.adopt_command(&left.handoff(2, &script), 0o600);
    let mut tree = ah_test_process_tree::ProcessTree::new("runner_adopt_twice");
    let first = tree.spawn(&mut first).expect("start the first adopter");
    wait_for("the first adopter's child", || marker.exists());

    // The same hand-off, adopted again while the first runner lives.
    let second_script = format!("echo second >> '{}'", marker.display());
    let mut second = left.adopt_command(&left.handoff(2, &second_script), 0o600);
    let mut second_tree = ah_test_process_tree::ProcessTree::new("runner_adopt_twice_second");
    let output = second_tree.output(&mut second).unwrap();
    assert!(!output.status.success(), "must refuse: {output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("already adopted") || stderr.contains("served by a live runner"),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        "first\n",
        "no second agent ran"
    );

    // The first runner is undisturbed: its manifest stands, and it ends well.
    assert_eq!(
        read_json(&left.runners.join(format!("{SESSION}.2.json")))["runner_generation"],
        2
    );
    assert!(first.wait().unwrap().success());
    assert!(
        left.runners.join(format!("{SESSION}.2.claim")).exists(),
        "a runner that stands down keeps its claim for the runner that takes the session back"
    );
}

/// A request to end the session reaches an adopting runner before its resume is
/// confirmed (a Stop, here `SIGTERM`): the session ends normally and the runner
/// does not stand down, so nothing is left for a rollback that will not come.
#[test]
fn a_stop_ends_an_unconfirmed_adopter_normally_and_leaves_its_files_to_no_one() {
    let left = Left::new(
        "ah-adopt-",
        serde_json::json!({"pid": 1, "runner_generation": 1, "state": "final"}),
    );
    let marker = left.world.path().join("child.out");
    let script = format!("echo ran > '{}'; sleep 60", marker.display());
    let mut command = left.adopt_command(&left.handoff(2, &script), 0o600);
    let mut tree = ah_test_process_tree::ProcessTree::new("runner_adopt_stop");
    let child = tree.spawn(&mut command).expect("start the adopting runner");
    wait_for("the adopted child to run", || marker.exists());
    wait_for("the adopter's manifest", || {
        left.runners.join(format!("{SESSION}.2.json")).exists()
    });
    // SAFETY: signals the runner this test started.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let _ = child.wait();
    assert!(
        !left.runners.join(format!("{SESSION}.2.json")).exists(),
        "a stopped session's manifest goes with its runner, as it did before the rollback existed"
    );
    assert!(!left.runners.join(format!("{SESSION}.2.claim")).exists());
    tree.teardown();
}
