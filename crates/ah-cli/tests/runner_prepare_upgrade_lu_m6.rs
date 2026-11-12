// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M6, slice 2b part 1: a running recorded session's runner prepares an
//! agent upgrade when the daemon asks (`specs/Live-Upgrades.md` § Stop and
//! resume, steps 1 and 2).
//!
//! What is proven, against the real `ah` binary (`ah agent record`, both the
//! headless passthrough recorder that fleet sessions use and the interactive
//! recorder drawing its viewer on a pseudo-terminal), the real filesystem and
//! the real session socket and control link:
//!
//! * `PrepareUpgrade` on the recorder's control connection makes the runner
//!   wait for a safe checkpoint: with the agent mid-turn it answers nothing
//!   and fences nothing;
//! * at the checkpoint (the turn ended, the idle prompt on the screen, the
//!   quiet period passed) it writes the restart capture, copies the agent's
//!   native session files into the session's upgrade state directory, records
//!   `session.upgrade.started`, tells a connected follower `RunnerReplacing`,
//!   and answers the daemon `UpgradePrepared` (fenced);
//! * it does **not** stop the agent: the agent keeps running after the fence;
//! * input that reaches the agent between the checkpoint and the fence aborts
//!   the transition: the daemon is told `aborted input`, nothing is fenced,
//!   and the runner fences at the next checkpoint;
//! * NI-M4: the checkpoint reads the record Claude Code's task ledger feeds,
//!   so a background sub-agent known only from the transcript postpones the
//!   upgrade past the `Stop` that leaves it running.
//!
//! Stand-ins, and why each is allowed here: the **daemon** is a listener this
//! test owns that speaks the recorder-control protocol (the daemon's side of
//! that protocol has its own tests: the executor's `prepare_upgrade`, the
//! aggregator's frame store); the **agent** is a shell script that draws
//! Claude Code's idle composer and logs the lines it is sent (no provider is
//! reachable: the world has no credentials and no network use); the **native
//! session ledger** line that Claude Code's session watcher would write is
//! written by the test, because the script writes no transcript for a watcher
//! to pin. The cases that reach a checkpoint without writing one have the
//! agent write its prompt, as Claude Code does when a turn starts, into a new
//! transcript the watcher follows: the task ledger's classes are known only
//! while the watcher follows the agent's main transcript
//! (Session-Activity-States.md T0). The test then lists `native-1` again, so
//! it stays the session the runner saves. The NI-M4 cases write Claude Code's transcript lines themselves,
//! into a new transcript where the launcher's config directory puts it, so the
//! recorder's watcher pins and reads it as Claude Code's own; the agent stays
//! the same script, and the turn boundaries are the requests its hooks send.
//! Everything that is under test (the runner, its session socket and control
//! link, the input gate, the files it writes) is real.
//!
//! @tag live-upgrades
//! @tag integration

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_core::task_manager_wire::{
    TaskManagerMessage, UPGRADE_PREPARED_ABORTED, UPGRADE_PREPARED_FENCED,
};
use tokio::sync::mpsc;

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use failure_log::FailureLog;
use scratch_home::ScratchWorld;

const SUITE: &str = "runner-prepare-upgrade-lu-m6";
const SESSION: &str = "sess-prepare";

/// The agent: draws Claude Code's idle composer, records where the recorder's
/// hook socket is, and answers every line it is sent by logging it and
/// drawing the composer again. It is the executable `ah claude` launches
/// (pinned through `AH_CLAUDE_BINARY`), so the runner's command is the real
/// shape of one: `ah claude --no-record …`, which a runner can be replaced
/// from (`specs/Live-Upgrades.md` § Stop and resume, step 4).
fn agent_script(dir: &Path) -> String {
    format!(
        "#!/bin/sh\n\
         if [ \"$1\" = \"--version\" ]; then echo '2.1.312 (Claude Code)'; exit 0; fi\n\
         printf '%s\\n%s' \"${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}\" \"$PWD\" > '{dir}/claude-dirs.txt'; \
         printf '%s' \"$AH_RECORDER_IPC_SOCKET\" > '{dir}/ipc.txt'; \
         draw() {{ printf '\\033[2J\\033[H────────────────────────\\r\\n❯ \\r\\n────────────────────────\\r\\n  ? for shortcuts\\r\\n'; }}; \
         draw; echo started >> '{dir}/agent.log'; \
         while IFS= read -r line; do echo \"got:$line\" >> '{dir}/agent.log'; draw; done",
        dir = dir.display()
    )
}

/// What the stand-in daemon saw and can say.
struct Daemon {
    /// Frames the runner sent on its control connection, in order.
    control: Arc<Mutex<Vec<TaskManagerMessage>>>,
    /// Names of the activity observations the runner's event stream carried.
    events: Arc<Mutex<Vec<String>>>,
    /// Frames to send down the control connection.
    to_runner: mpsc::UnboundedSender<TaskManagerMessage>,
    /// The first frame of every connection, for a failure's diagnosis.
    openers: Arc<Mutex<Vec<String>>>,
}

impl Daemon {
    fn start(socket: &Path) -> Self {
        let control = Arc::new(Mutex::new(Vec::new()));
        let events = Arc::new(Mutex::new(Vec::new()));
        let (to_runner, from_test) = mpsc::unbounded_channel::<TaskManagerMessage>();
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(socket).expect("bind");
        let (control_log, event_log) = (Arc::clone(&control), Arc::clone(&events));
        let openers = Arc::new(Mutex::new(Vec::new()));
        let opener_log = Arc::clone(&openers);
        tokio::spawn(async move {
            let mut from_test = Some(from_test);
            while let Ok(mut stream) = listener.accept().await {
                let Ok(first) = TaskManagerMessage::read_from(&mut stream).await else {
                    continue;
                };
                opener_log
                    .lock()
                    .unwrap()
                    .push(format!("{first:?}").chars().take(120).collect());
                match first {
                    TaskManagerMessage::RegisterRecorderControl(_) => {
                        let Some(mut outbound) = from_test.take() else {
                            continue;
                        };
                        let _ = TaskManagerMessage::RecorderControlVerdict(
                            ah_core::task_manager_wire::RECORDER_CONTROL_ACCEPTED,
                        )
                        .write_to(&mut stream)
                        .await;
                        let (mut reader, mut writer) = tokio::io::split(stream);
                        let log = Arc::clone(&control_log);
                        tokio::spawn(async move {
                            while let Ok(frame) = TaskManagerMessage::read_from(&mut reader).await {
                                log.lock().unwrap().push(frame);
                            }
                        });
                        tokio::spawn(async move {
                            while let Some(frame) = outbound.recv().await {
                                if frame.write_to(&mut writer).await.is_err() {
                                    break;
                                }
                            }
                        });
                    }
                    other => {
                        let log = Arc::clone(&event_log);
                        tokio::spawn(async move {
                            let mut frame = Some(other);
                            loop {
                                if let Some(TaskManagerMessage::SessionEvent(
                                    ah_rest_api_contract::SessionEvent::SessionActivityObservation(
                                        observation,
                                    ),
                                )) = frame.take()
                                {
                                    log.lock().unwrap().push(
                                        String::from_utf8_lossy(&observation.name).into_owned(),
                                    );
                                }
                                match TaskManagerMessage::read_from(&mut stream).await {
                                    Ok(next) => frame = Some(next),
                                    Err(_) => break,
                                }
                            }
                        });
                    }
                }
            }
        });
        Self {
            control,
            events,
            to_runner,
            openers,
        }
    }

    fn prepared(&self) -> Vec<(u8, String)> {
        self.control
            .lock()
            .unwrap()
            .iter()
            .filter_map(|frame| match frame {
                TaskManagerMessage::UpgradePrepared(reply) => {
                    Some((reply.outcome, reply.detail_text()))
                }
                _ => None,
            })
            .collect()
    }

    fn saw_event(&self, name: &str) -> bool {
        self.events.lock().unwrap().iter().any(|seen| seen == name)
    }
}

struct Fixture {
    world: ScratchWorld,
    log: FailureLog,
    daemon: Daemon,
    session_socket: PathBuf,
    state_dir: PathBuf,
    agent_dir: PathBuf,
    transcript: PathBuf,
    /// The repository the launch runs in, and the executable it launches.
    repo: PathBuf,
    mock: PathBuf,
}

impl Drop for Fixture {
    /// A failed test keeps what the recorder said, next to its own log.
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.log.note(&format!(
                "daemon saw openers {:?}, control frames {:?}, events {:?}",
                self.daemon.openers.lock().unwrap(),
                self.daemon.control.lock().unwrap(),
                self.daemon.events.lock().unwrap()
            ));
            let kept = self.log.path().with_extension("recorder.log");
            let _ = std::fs::copy(self.world.path().join("recorder.log"), &kept);
            let _ = std::fs::copy(
                self.agent_dir.join("agent.log"),
                self.log.path().with_extension("agent.log"),
            );
            let _ = std::fs::copy(
                self.world.path().join("pty.out"),
                self.log.path().with_extension("pty.out"),
            );
            let _ = std::fs::copy(
                self.world.path().join("ah.log"),
                self.log.path().with_extension("ah.log"),
            );
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr().lock(),
                format_args!("recorder log: {}\n", kept.display()),
            );
        }
    }
}

impl Fixture {
    fn new(test: &str) -> Self {
        let world = ScratchWorld::new("ah-prep-").expect("scratch world");
        let log = FailureLog::new(SUITE, test);
        let root = world.path().to_path_buf();
        let agent_dir = root.join("agent");
        std::fs::create_dir_all(&agent_dir).unwrap();
        // The agent's native session: a transcript and the directory Claude
        // Code keeps beside it, recorded in the ledger as its watcher would.
        let project = root.join("claude/projects/-work");
        std::fs::create_dir_all(project.join("native-1/subagents")).unwrap();
        let transcript = project.join("native-1.jsonl");
        std::fs::write(&transcript, "{\"type\":\"user\"}\n").unwrap();
        std::fs::write(project.join("native-1/subagents/a.jsonl"), "{}\n").unwrap();
        ah_agents::recorded_native_sessions::RecordedNativeSessionsLedger::new(
            world.ah_home().join(ah_agents::recorded_native_sessions::LEDGER_FILE_NAME),
            SESSION,
        )
        .record(&ah_core::AgentType::ClaudeCode, "native-1", &transcript)
        .unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            &["init", "-q"][..],
            &["commit", "-q", "--allow-empty", "-m", "init"],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?}");
        }
        let mock = root.join("fake-claude");
        std::fs::write(&mock, agent_script(&agent_dir)).unwrap();
        std::fs::set_permissions(&mock, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let daemon = Daemon::start(&root.join("tm.sock"));
        Self {
            session_socket: root.join("ses.sock"),
            state_dir: root.join("runners").join(format!("{SESSION}.1.upgrade")),
            world,
            log,
            daemon,
            agent_dir,
            transcript,
            repo,
            mock,
        }
    }

    /// `ah agent record` of the stand-in agent, headless or on a terminal.
    fn recorder(&self, headless: bool, passthrough: bool) -> std::process::Command {
        let root = self.world.path();
        let mut command = self.world.command(env!("CARGO_BIN_EXE_ah"));
        command
            .args(["--log-level", "debug", "--log-file"])
            .arg(root.join("ah.log"))
            .args(["agent", "record"]);
        if passthrough {
            command.arg("--passthrough");
        }
        if headless {
            command.arg("--headless");
        }
        command
            .args(["--session-id", SESSION, "--agent-software", "claude"])
            .args(["--agent-version", "2.1.312"])
            .arg("--session-socket")
            .arg(&self.session_socket)
            .arg("--task-manager-socket")
            .arg(root.join("tm.sock"))
            .arg("--runner-manifest")
            .arg(root.join("runners").join(format!("{SESSION}.json")))
            .arg("--out-file")
            .arg(root.join("rec.ahr"))
            // The workspace whose native sessions the recorder's watcher
            // ingests: the agent's repository, as the launcher passes it.
            .arg("--repo")
            .arg(&self.repo)
            .arg("--")
            .arg(env!("CARGO_BIN_EXE_ah"))
            .args([
                "claude",
                "--no-record",
                "--no-sandbox",
                "--working-copy",
                "in-place",
            ])
            .arg("--cwd")
            .arg(&self.repo)
            .env("AH_TASK_MANAGER_DIRECT_SOCKET", "1")
            .env("AH_CLAUDE_BINARY", &self.mock)
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env_remove("AH_BRANCH_ID")
            .env_remove("AH_BRANCH_PATH")
            .env_remove("IN_AGENT_SHELL")
            .env("CLAUDE_CONFIG_DIR", root.join("claude"))
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_RUNNER_AGENT_FILE")
            .env_remove("AH_RECORDER_IPC_SOCKET");
        command
    }
}

impl Fixture {
    /// The agent's turn begins: it writes its prompt into a new transcript,
    /// which the recorder's watcher follows (Session-Activity-States.md T0)
    /// and lists in the ledger of recorded native sessions. Once it has, the
    /// test lists `native-1` again: the ledger's last line is the native
    /// session the runner saves, and these cases check that session's files.
    fn agent_writes_its_prompt(&self) {
        let mut transcript = TranscriptWriter::new(self);
        transcript.append(
            ah_scenario_format::session_state::TranscriptEntry::UserPrompt {
                origin: "human".into(),
            },
        );
        let ledger =
            self.world.ah_home().join(ah_agents::recorded_native_sessions::LEDGER_FILE_NAME);
        wait_for(
            "the watcher to follow the agent's transcript",
            PATIENCE,
            || {
                std::fs::read_to_string(&ledger)
                    .unwrap_or_default()
                    .contains(&transcript.session_id)
            },
        );
        ah_agents::recorded_native_sessions::RecordedNativeSessionsLedger::new(ledger, SESSION)
            .record(
                &ah_core::AgentType::ClaudeCode,
                "native-1",
                &self.transcript,
            )
            .unwrap();
    }
}

fn wait_for(what: &str, timeout: Duration, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The recorder's hook endpoint. The agent reports its turn ends to the
/// recorder that launched it (Claude Code's hooks name that recorder's socket
/// at launch). The interactive recorder runs its command under the
/// command-trace shim, whose rewrite puts a nested recorder between it and
/// this one, and the nested recorder's socket is the one the stand-in agent
/// then finds in its environment; so a report goes to every recorder socket of
/// the world, which reaches the outer one whichever it is.
struct Hooks(Vec<ah_recorder::ipc::IpcClient>);

impl Hooks {
    async fn notify_activity(&self, awaiting_input: bool) {
        for client in &self.0 {
            client.notify_activity(awaiting_input).await.expect("report to a recorder");
        }
    }

    /// What Claude Code's `SubagentStart` / `SubagentStop` hooks send.
    async fn notify_subagent(&self, started: bool, tool_use_id: &str) {
        for client in &self.0 {
            client
                .notify_subagent(started, tool_use_id)
                .await
                .expect("report to a recorder");
        }
    }
}

fn ipc_client(fixture: &Fixture) -> Hooks {
    let path = fixture.agent_dir.join("ipc.txt");
    wait_for("the agent to start", Duration::from_secs(60), || {
        std::fs::read_to_string(&path).is_ok_and(|text| !text.is_empty())
    });
    let sockets = fixture.world.ah_home().join("s");
    let mut clients = Vec::new();
    for entry in std::fs::read_dir(&sockets).into_iter().flatten().flatten() {
        let socket = entry.path().join("recorder.sock");
        if entry.file_name().to_string_lossy().starts_with("rec-") && socket.exists() {
            clients.push(ah_recorder::ipc::IpcClient::new(socket));
        }
    }
    assert!(
        !clients.is_empty(),
        "no recorder socket under {}",
        sockets.display()
    );
    Hooks(clients)
}

/// The names of the activity observations the recording at `path` holds.
/// Read after the recorder has ended: the recording is finalized then.
fn recorded_event_names(path: &Path) -> Vec<String> {
    let mut reader = ah_recorder::AhrReader::new(path).expect("open the recording");
    let mut names = Vec::new();
    for event in reader.read_all_events().expect("read the recording") {
        let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&payload) else {
            continue;
        };
        // `{"type":"session_activity_observation","name":"...","payload":"..."}`
        if value["type"] == "session_activity_observation" {
            if let Some(name) = value["name"].as_str() {
                names.push(name.to_string());
            }
        }
    }
    names
}

/// The payloads of the activity observations named `name` the recording at
/// `path` holds, in order. Read after the recorder has ended.
fn recorded_observations(path: &Path, name: &str) -> Vec<serde_json::Value> {
    let mut reader = ah_recorder::AhrReader::new(path).expect("open the recording");
    let mut observations = Vec::new();
    for event in reader.read_all_events().expect("read the recording") {
        let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&payload) else {
            continue;
        };
        if value["type"] == "session_activity_observation" && value["name"] == name {
            if let Some(Ok(observation)) = value["payload"].as_str().map(serde_json::from_str) {
                observations.push(observation);
            }
        }
    }
    observations
}

fn agent_log(fixture: &Fixture) -> String {
    std::fs::read_to_string(fixture.agent_dir.join("agent.log")).unwrap_or_default()
}

/// A viewer of the session socket: the frames it is sent, and a way to type.
struct Follower {
    frames: Arc<Mutex<Vec<TaskManagerMessage>>>,
    writer: tokio::io::WriteHalf<ah_core::task_manager_ipc::BoxedIpcStream>,
}

impl Follower {
    async fn attach(socket: &Path) -> Self {
        let deadline = Instant::now() + Duration::from_secs(60);
        let stream = loop {
            match ah_core::task_manager_ipc::connect(socket).await {
                Ok(stream) => break stream,
                Err(error) => {
                    assert!(
                        Instant::now() < deadline,
                        "the session socket never came up: {error}"
                    );
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        };
        let (mut reader, writer) = tokio::io::split(stream);
        let frames = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&frames);
        tokio::spawn(async move {
            while let Ok(frame) = TaskManagerMessage::read_from(&mut reader).await {
                seen.lock().unwrap().push(frame);
            }
        });
        Self { frames, writer }
    }

    async fn type_line(&mut self, line: &str) {
        use tokio::io::AsyncWriteExt as _;
        let frame = TaskManagerMessage::InjectInput(format!("{line}\n").into_bytes());
        self.writer
            .write_all(&frame.to_length_prefixed_bytes())
            .await
            .expect("type a line");
    }

    fn was_told_replacing(&self) -> bool {
        self.frames
            .lock()
            .unwrap()
            .iter()
            .any(|frame| matches!(frame, TaskManagerMessage::RunnerReplacing(_)))
    }
}

/// The recorder under test, started in the world's process tree. The
/// interactive recorder draws its viewer on a pseudo-terminal nobody reads
/// but a thread that drains it.
struct Running {
    /// A headless recorder is a root of the process tree, torn down with it.
    tree: Option<ah_test_process_tree::ProcessTree>,
    /// The interactive recorder must be a session leader to own its terminal,
    /// which a root of the tree (a process group leader) cannot be made.
    child: Option<std::process::Child>,
    _terminal: Option<std::thread::JoinHandle<()>>,
}

fn start_recorder(fixture: &Fixture, headless: bool, passthrough: bool, label: &str) -> Running {
    let mut command = fixture.recorder(headless, passthrough);
    let log = std::fs::File::create(fixture.world.path().join("recorder.log")).unwrap();
    command.stderr(Stdio::from(log.try_clone().unwrap()));
    let mut tree = headless.then(|| ah_test_process_tree::ProcessTree::new(label));
    let mut child = None;
    let mut terminal = None;
    if headless {
        command.stdin(Stdio::null()).stdout(Stdio::from(log));
    } else {
        let pty = nix::pty::openpty(
            Some(&nix::pty::Winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )
        .expect("openpty");
        let slave = std::fs::File::from(pty.slave);
        command
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave));
        // SAFETY: between fork and exec the closure only makes the PTY,
        // already the child's standard input, its controlling terminal.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut command, || {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut master = std::fs::File::from(pty.master);
        let mut screen_log = std::fs::File::create(fixture.world.path().join("pty.out")).unwrap();
        terminal = Some(std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = std::io::Read::read(&mut master, &mut chunk) {
                if n == 0 {
                    break;
                }
                let _ = std::io::Write::write_all(&mut screen_log, &chunk[..n]);
            }
        }));
    }
    match tree.as_mut() {
        Some(tree) => {
            tree.spawn(&mut command).expect("start the recorder");
        }
        None => child = Some(command.spawn().expect("start the recorder")),
    }
    Running {
        tree,
        child,
        _terminal: terminal,
    }
}

impl Drop for Running {
    /// A test that fails does not leave its recorder behind.
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Running {
    fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(tree) = self.tree.as_mut() {
            tree.teardown();
        }
        if let Some(mut child) = self.child.take() {
            // SAFETY: signals the recorder this test started.
            unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
            let deadline = Instant::now() + Duration::from_secs(20);
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

const PATIENCE: Duration = Duration::from_secs(90);

/// The runner waits for the checkpoint and fences at it, saving what the
/// spec lists, telling the follower and the daemon, and leaving the agent
/// running.
async fn prepares_and_fences_at_the_checkpoint(headless: bool, passthrough: bool, name: &str) {
    let mut fixture = Fixture::new(name);
    let running = start_recorder(&fixture, headless, passthrough, name);
    let client = ipc_client(&fixture);
    let mut follower = Follower::attach(&fixture.session_socket).await;
    fixture.agent_writes_its_prompt();

    fixture
        .daemon
        .to_runner
        .send(TaskManagerMessage::PrepareUpgrade(
            ah_core::task_manager_wire::PrepareUpgradePayload::new(
                "/new/claude",
                env!("CARGO_BIN_EXE_ah"),
            ),
        ))
        .unwrap();

    // The agent is mid-turn (it has not reported a turn end): the runner
    // waits, answers nothing, fences nothing, saves nothing.
    std::thread::sleep(Duration::from_secs(8));
    assert!(fixture.daemon.prepared().is_empty(), "no checkpoint yet");
    assert!(!follower.was_told_replacing());
    assert!(
        !fixture.state_dir.exists(),
        "nothing is saved before the checkpoint"
    );

    // The turn ends; the idle composer is on the screen. After the quiet
    // period the runner prepares and fences.
    client.notify_activity(true).await;
    wait_for("the runner to fence", PATIENCE, || {
        !fixture.daemon.prepared().is_empty()
    });
    fixture.log.note(&format!("answers: {:?}", fixture.daemon.prepared()));
    assert_eq!(
        fixture.daemon.prepared(),
        [(UPGRADE_PREPARED_FENCED, String::new())]
    );

    // What the spec says it saves.
    let capture: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(fixture.state_dir.join("restart-capture.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(capture["kind"], "session.restart.capture");
    assert_eq!(capture["cause"], "upgrade");
    assert_eq!(capture["agent"]["version"], "2.1.312");
    assert_eq!(
        std::fs::read_to_string(fixture.state_dir.join("native/native-1.jsonl")).unwrap(),
        std::fs::read_to_string(&fixture.transcript).unwrap(),
        "the transcript is copied"
    );
    assert!(fixture.state_dir.join("native/native-1/subagents/a.jsonl").is_file());

    // What it records and says. The headless recorder sends its events to the
    // task manager socket it was given; the interactive one to the daemon its
    // environment names, so its events are read from its recording.
    if passthrough {
        wait_for("the events to arrive", PATIENCE, || {
            fixture.daemon.saw_event("session.upgrade.started")
        });
        assert!(fixture.daemon.saw_event("session.restart.capture"));
    }
    wait_for("the follower to be told", PATIENCE, || {
        follower.was_told_replacing()
    });
    assert!(fixture
        .daemon
        .control
        .lock()
        .unwrap()
        .iter()
        .any(|frame| matches!(frame, TaskManagerMessage::RunnerReplacing(r) if r.reason_text() == "upgrade" && r.from_text() == "2.1.312")));

    // It did not stop the agent: input after the fence is still delivered
    // (and the runner does not fence or abort a second time).
    follower.type_line("after").await;
    wait_for("the agent to get its input", PATIENCE, || {
        agent_log(&fixture).contains("got:after")
    });
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(fixture.daemon.prepared().len(), 1);
    running.stop();
    let names = recorded_event_names(&fixture.world.path().join("rec.ahr"));
    fixture.log.note(&format!("recorded events: {names:?}"));
    let position = |name: &str| names.iter().position(|seen| seen == name);
    let (capture, started) = (
        position("session.restart.capture"),
        position("session.upgrade.started"),
    );
    assert!(
        capture.is_some() && started.is_some() && capture < started,
        "the recording holds the capture, then the start: {names:?}"
    );
    assert!(position("session.upgrade.aborted").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_headless_runner_prepares_and_fences_at_the_checkpoint() {
    prepares_and_fences_at_the_checkpoint(true, true, "fence-headless").await;
}

/// The native recorder with no viewer of its own (`ah agent record --headless`)
/// is a runner like the passthrough one. The one that draws its viewer is not
/// (`a_recorder_that_draws_its_viewer_refuses_to_be_replaced`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_native_runner_prepares_and_fences_at_the_checkpoint() {
    prepares_and_fences_at_the_checkpoint(true, false, "fence-native").await;
}

/// A recorder that draws its viewer in its own process is the viewer, and a
/// viewer is not replaced: asked to prepare, it answers `aborted` with reason
/// `embedded-viewer` at its checkpoint, fences nothing and tells no follower
/// (`specs/Live-Upgrades.md` § Stop and resume, step 3).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recorder_that_draws_its_viewer_refuses_to_be_replaced() {
    let fixture = Fixture::new("refuse-viewer");
    let running = start_recorder(&fixture, false, true, "refuse-viewer");
    let client = ipc_client(&fixture);
    let follower = Follower::attach(&fixture.session_socket).await;
    fixture.agent_writes_its_prompt();
    fixture
        .daemon
        .to_runner
        .send(TaskManagerMessage::PrepareUpgrade(
            ah_core::task_manager_wire::PrepareUpgradePayload::new(
                "/new/claude",
                env!("CARGO_BIN_EXE_ah"),
            ),
        ))
        .unwrap();
    client.notify_activity(true).await;
    wait_for("the refusal", PATIENCE, || {
        !fixture.daemon.prepared().is_empty()
    });
    assert_eq!(
        fixture.daemon.prepared(),
        [(UPGRADE_PREPARED_ABORTED, "embedded-viewer".to_string())]
    );
    std::thread::sleep(Duration::from_secs(1));
    assert!(!follower.was_told_replacing(), "nothing was fenced");
    assert!(!fixture.state_dir.exists(), "nothing was saved");
    running.stop();
}

/// Input that reaches the agent while the runner saves the native session
/// files (between the checkpoint and the fence) aborts the transition: the
/// daemon is told `aborted input`, the follower is not told the runner is
/// being replaced, the input reaches the agent, and the runner fences at the
/// next checkpoint.
async fn input_before_the_fence_aborts(headless: bool, passthrough: bool, name: &str) {
    let mut fixture = Fixture::new(name);
    // A session with a lot of native files, so that saving them takes a
    // while: a keystroke typed as the copy starts lands before the fence.
    let big = fixture.transcript.with_file_name("native-1");
    for dir in 0..200 {
        let dir = big.join(format!("d{dir}"));
        std::fs::create_dir_all(&dir).unwrap();
        for file in 0..200 {
            std::fs::write(dir.join(format!("f{file}")), "x").unwrap();
        }
    }
    let running = start_recorder(&fixture, headless, passthrough, name);
    let client = ipc_client(&fixture);
    let mut follower = Follower::attach(&fixture.session_socket).await;
    fixture.agent_writes_its_prompt();
    fixture
        .daemon
        .to_runner
        .send(TaskManagerMessage::PrepareUpgrade(
            ah_core::task_manager_wire::PrepareUpgradePayload::new(
                "/new/claude",
                env!("CARGO_BIN_EXE_ah"),
            ),
        ))
        .unwrap();
    client.notify_activity(true).await;

    // The copy has begun: type.
    let native = fixture.state_dir.join("native");
    wait_for("the copy to begin", PATIENCE, || native.exists());
    follower.type_line("x").await;

    wait_for("the abort", PATIENCE, || {
        !fixture.daemon.prepared().is_empty()
    });
    fixture.log.note(&format!("answers: {:?}", fixture.daemon.prepared()));
    assert_eq!(
        fixture.daemon.prepared()[0],
        (UPGRADE_PREPARED_ABORTED, "input".to_string())
    );
    assert!(
        !follower.was_told_replacing(),
        "an aborted transition fences nothing"
    );
    wait_for("the agent to get the input", PATIENCE, || {
        agent_log(&fixture).contains("got:x")
    });

    // The agent starts a turn on the input and ends it: the next checkpoint.
    client.notify_activity(false).await;
    client.notify_activity(true).await;
    wait_for("the second answer", PATIENCE, || {
        fixture.daemon.prepared().len() >= 2
    });
    assert_eq!(
        fixture.daemon.prepared()[1],
        (UPGRADE_PREPARED_FENCED, String::new())
    );
    wait_for("the follower to be told", PATIENCE, || {
        follower.was_told_replacing()
    });
    running.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_before_the_fence_aborts_the_headless_runners_transition() {
    input_before_the_fence_aborts(true, true, "abort-headless").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn input_before_the_fence_aborts_the_native_runners_transition() {
    input_before_the_fence_aborts(true, false, "abort-native").await;
}

/// Writes a Claude Code transcript as Claude Code writes it: a new
/// `<session>.jsonl` in the project directory of the agent's working
/// directory, under the config directory the launcher gave it (the agent
/// reports both in `claude-dirs.txt`), with the lines `ClaudeTranscript`
/// renders (the shapes the task ledger reads; the session-state scenarios use
/// the same renderer). The recorder's session watcher picks it up there, so
/// the lines reach the runner's task ledger as Claude Code's would.
struct TranscriptWriter {
    path: PathBuf,
    session_id: String,
    cwd: String,
    lines: ah_scenario_format::session_state::ClaudeTranscript,
    parent: Option<String>,
}

impl TranscriptWriter {
    fn new(fixture: &Fixture) -> Self {
        let session_id = uuid::Uuid::new_v4().to_string();
        let dirs = std::fs::read_to_string(fixture.agent_dir.join("claude-dirs.txt"))
            .expect("the agent reports its config directory and working directory");
        let (config, cwd) = dirs.split_once('\n').expect("two lines");
        let project = Path::new(config).join("projects").join(
            ah_agents::claude_code::session_store::claude_project_dir_for_cwd(Path::new(cwd)),
        );
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join(format!("{session_id}.jsonl"));
        std::fs::File::create(&path).unwrap();
        Self {
            path,
            session_id,
            cwd: cwd.to_owned(),
            lines: Default::default(),
            parent: None,
        }
    }

    fn append(&mut self, entry: ah_scenario_format::session_state::TranscriptEntry) {
        use std::io::Write as _;
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path).unwrap();
        for mut line in self.lines.lines(&entry, None, now_ms) {
            let uuid = uuid::Uuid::new_v4().to_string();
            line["sessionId"] = self.session_id.clone().into();
            line["cwd"] = self.cwd.clone().into();
            line["uuid"] = uuid.clone().into();
            line["parentUuid"] = self.parent.replace(uuid).into();
            writeln!(file, "{line}").unwrap();
        }
    }
}

/// How long a check that the runner does not fence holds: longer than the
/// quiet period (`ah_agent_activity::QUIET_PERIOD_MS`, 5 s) plus the
/// runner's one-second look and the transcript watcher's latency.
const NO_FENCE_HOLD: Duration = Duration::from_secs(12);

/// NI-M4 (`specs/Session-Activity-States.md` § Where the state is computed
/// and how it travels, Live Upgrades: "the checkpoint reads the same
/// tracker"): an eager upgrade pending on a
/// session whose background sub-agent runs does not act at the `Stop` that
/// leaves the sub-agent running, nor while the turn the sub-agent's
/// notification starts is running, and acts at the `Stop` after it.
///
/// The sub-agent is known only from the transcript (an async `Agent`
/// launch); no `SubagentStart` hook reports it. So the runner sees it only if
/// its checkpoint reads the record Claude Code's task ledger feeds: a record
/// that took the class as known and empty would fence at the first `Stop`.
async fn checkpoint_waits_for_background_subagent(passthrough: bool, name: &str) {
    use ah_scenario_format::session_state::TranscriptEntry;
    let mut fixture = Fixture::new(name);
    let running = start_recorder(&fixture, true, passthrough, name);
    let client = ipc_client(&fixture);
    let mut transcript = TranscriptWriter::new(&fixture);
    let prepare = || {
        fixture
            .daemon
            .to_runner
            .send(TaskManagerMessage::PrepareUpgrade(
                ah_core::task_manager_wire::PrepareUpgradePayload::new(
                    "/new/claude",
                    env!("CARGO_BIN_EXE_ah"),
                ),
            ))
            .unwrap();
    };

    // A turn launches a background sub-agent and ends with it running.
    client.notify_activity(false).await;
    transcript.append(TranscriptEntry::UserPrompt {
        origin: "human".into(),
    });
    transcript.append(TranscriptEntry::AsyncAgentLaunched {
        agent_id: "a1".into(),
        description: "Review the change".into(),
    });
    transcript.append(TranscriptEntry::AssistantText {
        text: "The review runs in the background.".into(),
    });
    // The watcher reads the lines before the turn ends, as Claude Code
    // writes them before its `Stop` hook runs.
    std::thread::sleep(Duration::from_secs(2));
    prepare();
    client.notify_activity(true).await;
    std::thread::sleep(NO_FENCE_HOLD);
    fixture.log.note(&format!(
        "after the first Stop: {:?}",
        fixture.daemon.prepared()
    ));
    assert!(
        fixture.daemon.prepared().is_empty(),
        "the background sub-agent runs: no checkpoint at the Stop"
    );
    assert!(
        !fixture.state_dir.exists(),
        "nothing is saved while the sub-agent runs"
    );

    // The sub-agent's notification is queued, taken at once and starts the
    // next turn: still no checkpoint while that turn runs.
    transcript.append(TranscriptEntry::TaskNotification {
        task_id: "a1".into(),
        status: Some("completed".into()),
    });
    transcript.append(TranscriptEntry::Dequeue { reason: None });
    transcript.append(TranscriptEntry::UserPrompt {
        origin: "task-notification".into(),
    });
    client.notify_activity(false).await;
    std::thread::sleep(NO_FENCE_HOLD);
    assert!(
        fixture.daemon.prepared().is_empty(),
        "the turn the notification started runs: no checkpoint"
    );

    // That turn ends with nothing running: the runner fences.
    transcript.append(TranscriptEntry::AssistantText {
        text: "The review found nothing.".into(),
    });
    client.notify_activity(true).await;
    wait_for("the runner to fence", PATIENCE, || {
        !fixture.daemon.prepared().is_empty()
    });
    fixture.log.note(&format!("answers: {:?}", fixture.daemon.prepared()));
    assert_eq!(
        fixture.daemon.prepared(),
        [(UPGRADE_PREPARED_FENCED, String::new())]
    );
    running.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_m4_checkpoint_waits_for_background_subagent() {
    checkpoint_waits_for_background_subagent(true, "ni-m4-headless").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_m4_checkpoint_waits_for_background_subagent_native() {
    checkpoint_waits_for_background_subagent(false, "ni-m4-native").await;
}

/// Another recording of the same agent in the same repository, started first
/// so that it holds the native session lease (one recorder ingests an agent
/// home's sessions for a workspace). It is not told of any daemon.
fn start_lease_holder(fixture: &Fixture, label: &str) -> Running {
    let root = fixture.world.path();
    let mut command = fixture.world.command(env!("CARGO_BIN_EXE_ah"));
    command
        .args(["agent", "record", "--passthrough", "--headless"])
        .args(["--session-id", "sess-holder", "--agent-software", "claude"])
        .args(["--agent-version", "2.1.312"])
        .arg("--out-file")
        .arg(root.join("holder.ahr"))
        .arg("--repo")
        .arg(&fixture.repo)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_ah"))
        .args([
            "claude",
            "--no-record",
            "--no-sandbox",
            "--working-copy",
            "in-place",
        ])
        .arg("--cwd")
        .arg(&fixture.repo)
        .env("AH_CLAUDE_BINARY", &fixture.mock)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("CLAUDE_CONFIG_DIR", root.join("claude"))
        .env_remove("AH_BRANCH_ID")
        .env_remove("AH_BRANCH_PATH")
        .env_remove("IN_AGENT_SHELL")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_RUNNER_AGENT_FILE")
        .env_remove("AH_RECORDER_IPC_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut tree = ah_test_process_tree::ProcessTree::new(&format!("{label}-holder"));
    tree.spawn(&mut command).expect("start the lease holder");
    Running {
        tree: Some(tree),
        child: None,
        _terminal: None,
    }
}

/// NI-M4 (review): a recorder that cannot take the native session lease runs
/// no session watcher, so no task ledger. Its checkpoint must not read the
/// ledger's classes as known and empty: a background sub-agent then blocks
/// it through what still reports one (the passthrough recorder's
/// `SubagentStart` hook), or by the class being unobservable (the native
/// recorder, which takes no sub-agent hooks; OD-19 (c),
/// `specs/Session-Activity-States.md` § Where the state is computed and how
/// it travels, Live Upgrades: where the ledger does not run, the class is fed
/// by the hooks where the recorder takes them and is otherwise unobservable).
/// Each case then shows what its record held: the passthrough recorder's, the
/// hook's sub-agent (its `tool_executions` are unobservable there without the
/// ledger, so it never fences either); the native recorder's checkpoint, the
/// class as unobservable.
async fn without_the_ledger_a_subagent_still_blocks_the_checkpoint(passthrough: bool, name: &str) {
    use ah_scenario_format::session_state::TranscriptEntry;
    let mut fixture = Fixture::new(name);
    let holder = start_lease_holder(&fixture, name);
    let started = fixture.agent_dir.join("ipc.txt");
    wait_for("the lease holder's agent to start", PATIENCE, || {
        std::fs::read_to_string(&started).is_ok_and(|text| !text.is_empty())
    });
    std::fs::remove_file(&started).unwrap();
    let running = start_recorder(&fixture, true, passthrough, name);
    let client = ipc_client(&fixture);
    let mut transcript = TranscriptWriter::new(&fixture);
    fixture
        .daemon
        .to_runner
        .send(TaskManagerMessage::PrepareUpgrade(
            ah_core::task_manager_wire::PrepareUpgradePayload::new(
                "/new/claude",
                env!("CARGO_BIN_EXE_ah"),
            ),
        ))
        .unwrap();

    client.notify_activity(false).await;
    transcript.append(TranscriptEntry::UserPrompt {
        origin: "human".into(),
    });
    transcript.append(TranscriptEntry::AsyncAgentLaunched {
        agent_id: "a1".into(),
        description: "Review the change".into(),
    });
    client.notify_subagent(true, "toolu_scenario_1").await;
    std::thread::sleep(Duration::from_secs(2));
    client.notify_activity(true).await;
    std::thread::sleep(NO_FENCE_HOLD);
    fixture.log.note(&format!("after the Stop: {:?}", fixture.daemon.prepared()));
    assert!(
        fixture.daemon.prepared().is_empty(),
        "without the ledger, the running sub-agent still blocks the checkpoint"
    );
    running.stop();
    holder.stop();
    // What blocked, in each recorder's own words: the passthrough recorder's
    // record holds the sub-agent its hook reported; the native recorder's
    // checkpoint names the class as unobservable.
    let recording = fixture.world.path().join("rec.ahr");
    if passthrough {
        let records = recorded_observations(&recording, ah_agent_activity::SNAPSHOT_EVENT);
        fixture.log.note(&format!("recorded records: {records:?}"));
        assert!(
            records.iter().any(|record| {
                record["sub_agents"]["Known"].as_array().is_some_and(|items| !items.is_empty())
            }),
            "the passthrough record holds the hook's sub-agent: {records:?}"
        );
    } else {
        let checkpoints = recorded_observations(&recording, ah_agent_activity::CHECKPOINT_EVENT);
        fixture.log.note(&format!("recorded checkpoints: {checkpoints:?}"));
        assert!(
            checkpoints.last().is_some_and(|checkpoint| {
                checkpoint["blockers"].as_array().is_some_and(|blockers| {
                    blockers.iter().any(|blocker| blocker == "unobservable:sub_agents")
                })
            }),
            "the native recorder's checkpoint names sub_agents as unobservable: {checkpoints:?}"
        );
    }
    // The case is the one meant: this recorder ran no ledger, so it
    // published no ledger state.
    let names = recorded_event_names(&fixture.world.path().join("rec.ahr"));
    fixture.log.note(&format!("recorded events: {names:?}"));
    assert!(
        !names.iter().any(|name| name == ah_agent_activity::STATE_EVENT),
        "the recorder that lost the lease runs no state feed: {names:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_m4_without_the_ledger_a_subagent_still_blocks_the_checkpoint() {
    without_the_ledger_a_subagent_still_blocks_the_checkpoint(true, "ni-m4-no-ledger-headless")
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_m4_without_the_ledger_a_subagent_still_blocks_the_checkpoint_native() {
    without_the_ledger_a_subagent_still_blocks_the_checkpoint(false, "ni-m4-no-ledger-native")
        .await;
}
