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
//! (Session-Activity-States.md T0). The test then lists `NATIVE_ID` again, so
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

#[path = "common/claude_transcript.rs"]
mod claude_transcript;
#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use claude_transcript::TranscriptWriter;
use failure_log::FailureLog;
use scratch_home::ScratchWorld;

const SUITE: &str = "runner-prepare-upgrade-lu-m6";
const SESSION: &str = "sess-prepare";
/// The agent's native session: a hyphenated UUID, as Claude Code names its
/// sessions (its resume recipe refuses any other id).
const NATIVE_ID: &str = "3f0c2a6e-1b7d-4c5e-9a8f-2d4b6c8e0a1f";

/// The agent: draws Claude Code's idle composer, records where the recorder's
/// hook socket is, and answers every line it is sent by logging it and
/// drawing the composer again. Given a session id (`session-id` in its
/// directory), it registers it in Claude Code's live-session registry as
/// Claude Code does when it starts (`<config dir>/sessions/<pid>.json`), which
/// is how a recorder tells its agent's transcript from another recording's. It is the executable `ah claude` launches
/// (pinned through `AH_CLAUDE_BINARY`), so the runner's command is the real
/// shape of one: `ah claude --no-record …`, which a runner can be replaced
/// from (`specs/Live-Upgrades.md` § Stop and resume, step 4).
fn agent_script(dir: &Path) -> String {
    format!(
        "#!/bin/sh\n\
         if [ \"$1\" = \"--version\" ]; then echo '2.1.312 (Claude Code)'; exit 0; fi\n\
         printf '%s\\n%s' \"${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}\" \"$PWD\" > '{dir}/claude-dirs.txt'; \
         if [ -f '{dir}/session-id' ]; then \
           cfg=\"${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}\"; mkdir -p \"$cfg/sessions\"; \
           printf '{{\"pid\":%s,\"sessionId\":\"%s\"}}' $$ \"$(cat '{dir}/session-id')\" > \"$cfg/sessions/$$.json\"; \
         fi; \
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
        std::fs::create_dir_all(project.join(NATIVE_ID).join("subagents")).unwrap();
        let transcript = project.join(format!("{NATIVE_ID}.jsonl"));
        std::fs::write(&transcript, "{\"type\":\"user\"}\n").unwrap();
        std::fs::write(project.join(NATIVE_ID).join("subagents/a.jsonl"), "{}\n").unwrap();
        ah_agents::recorded_native_sessions::RecordedNativeSessionsLedger::new(
            world.ah_home().join(ah_agents::recorded_native_sessions::LEDGER_FILE_NAME),
            SESSION,
        )
        .record(&ah_core::AgentType::ClaudeCode, NATIVE_ID, &transcript)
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
    /// test lists `NATIVE_ID` again: the ledger's last line is the native
    /// session the runner saves, and these cases check that session's files.
    fn agent_writes_its_prompt(&self) {
        let mut transcript = TranscriptWriter::new(&self.agent_dir);
        transcript.agent_writes_its_prompt(self.world.ah_home(), PATIENCE);
        let ledger =
            self.world.ah_home().join(ah_agents::recorded_native_sessions::LEDGER_FILE_NAME);
        ah_agents::recorded_native_sessions::RecordedNativeSessionsLedger::new(ledger, SESSION)
            .record(&ah_core::AgentType::ClaudeCode, NATIVE_ID, &self.transcript)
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
        std::fs::read_to_string(
            fixture.state_dir.join("native").join(format!("{NATIVE_ID}.jsonl"))
        )
        .unwrap(),
        std::fs::read_to_string(&fixture.transcript).unwrap(),
        "the transcript is copied"
    );
    assert!(
        fixture
            .state_dir
            .join("native")
            .join(NATIVE_ID)
            .join("subagents/a.jsonl")
            .is_file()
    );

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
    let big = fixture.transcript.with_file_name(NATIVE_ID);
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
    let mut transcript = TranscriptWriter::new(&fixture.agent_dir);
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

/// Another recording of the same agent in the same repository, started
/// first, so that it holds the native session lease (it is the tuple's first
/// recording; `specs/AHR-Event-Fusion.md` § "Native Session Ownership
/// Invariant", rule 3). Its agent is the stand-in in `agent_dir`, launched
/// from `mock`. It is not told of any daemon.
fn start_other_recording(
    fixture: &Fixture,
    label: &str,
    session: &str,
    agent_dir: &Path,
    mock: &Path,
) -> Running {
    let root = fixture.world.path();
    let mut command = fixture.world.command(env!("CARGO_BIN_EXE_ah"));
    command
        .args(["agent", "record", "--passthrough", "--headless"])
        .args(["--session-id", session, "--agent-software", "claude"])
        .args(["--agent-version", "2.1.312"])
        .arg("--out-file")
        .arg(root.join(format!("{session}.ahr")))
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
        .env("AH_CLAUDE_BINARY", mock)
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
    let mut tree = ah_test_process_tree::ProcessTree::new(&format!("{label}-{session}"));
    tree.spawn(&mut command).expect("start the other recording");
    let started = agent_dir.join("ipc.txt");
    wait_for("the other recording's agent to start", PATIENCE, || {
        std::fs::read_to_string(&started).is_ok_and(|text| !text.is_empty())
    });
    Running {
        tree: Some(tree),
        child: None,
        _terminal: None,
    }
}

/// A second stand-in agent, in its own directory `<world>/<name>`, launched
/// from `<world>/<name>.sh`; given `session_id`, it registers it as Claude
/// Code does.
fn second_agent(fixture: &Fixture, name: &str, session_id: Option<&str>) -> (PathBuf, PathBuf) {
    let dir = fixture.world.path().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    if let Some(session_id) = session_id {
        std::fs::write(dir.join("session-id"), session_id).unwrap();
    }
    let mock = fixture.world.path().join(format!("{name}.sh"));
    std::fs::write(&mock, agent_script(&dir)).unwrap();
    std::fs::set_permissions(&mock, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    (dir, mock)
}

/// The most sub-agents any `session.activity.state` of the recording at
/// `path` counted. Read after the recorder has ended.
fn most_sub_agents(path: &Path) -> Option<u64> {
    recorded_observations(path, ah_agent_activity::STATE_EVENT)
        .iter()
        .filter_map(|state| state["counts"]["sub_agents"].as_u64())
        .max()
}

/// The `(recording session, native session)` pairs of the ledger of recorded
/// native sessions that `ah session import --upload` skips.
fn recorded_native_sessions(fixture: &Fixture) -> Vec<(String, String)> {
    let path = fixture
        .world
        .ah_home()
        .join(ah_agents::recorded_native_sessions::LEDGER_FILE_NAME);
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .map(|entry| {
            (
                entry["session_id"].as_str().unwrap_or_default().to_owned(),
                entry["native_session_id"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

/// NI-M8 (operator decision, 2026-11-12; `specs/Session-Activity-States.md`
/// § Where the state is computed and how it travels, "Every recording runs
/// its own ledger, on its own transcript"): two recordings of Claude Code in
/// one repository and one config directory run at once. Each agent registers
/// its session as Claude Code does and writes its own transcript, one with a
/// background sub-agent and the other with two. Each recording's ledger
/// counts its own sub-agents and never the other's, and each native session
/// is listed once, under the recording that recorded it, in the ledger the
/// import skips, so none is recorded or uploaded twice.
///
/// Before the fix the second recording lost the native session lease and ran
/// no ledger: it published no state at all.
async fn concurrent_recordings_each_count_their_own_sub_agents(passthrough: bool, name: &str) {
    use ah_scenario_format::session_state::TranscriptEntry;
    let mut fixture = Fixture::new(name);
    let other_session = uuid::Uuid::new_v4().to_string();
    let (other_dir, other_mock) = second_agent(&fixture, "agent-other", Some(&other_session));
    let other = start_other_recording(&fixture, name, "sess-other", &other_dir, &other_mock);
    let subject_session = uuid::Uuid::new_v4().to_string();
    std::fs::write(fixture.agent_dir.join("session-id"), &subject_session).unwrap();
    let running = start_recorder(&fixture, true, passthrough, name);
    let client = ipc_client(&fixture);

    let mut theirs = TranscriptWriter::for_session(&other_dir, other_session.clone());
    let mut ours = TranscriptWriter::for_session(&fixture.agent_dir, subject_session.clone());
    client.notify_activity(false).await;
    for (transcript, agents) in [(&mut theirs, &["t1", "t2"][..]), (&mut ours, &["o1"][..])] {
        transcript.append(TranscriptEntry::UserPrompt {
            origin: "human".into(),
        });
        for agent_id in agents {
            transcript.append(TranscriptEntry::AsyncAgentLaunched {
                agent_id: (*agent_id).into(),
                description: "Review the change".into(),
            });
        }
        transcript.append(TranscriptEntry::AssistantText {
            text: "The reviews run in the background.".into(),
        });
    }
    // Long enough for both watchers to find and read their transcripts.
    std::thread::sleep(NO_FENCE_HOLD);
    running.stop();
    other.stop();

    let subject_most = most_sub_agents(&fixture.world.path().join("rec.ahr"));
    let other_most = most_sub_agents(&fixture.world.path().join("sess-other.ahr"));
    let listed = recorded_native_sessions(&fixture);
    fixture.log.note(&format!(
        "subject {subject_session}: {subject_most:?}; other {other_session}: {other_most:?}; \
         listed {listed:?}"
    ));
    assert_eq!(
        subject_most,
        Some(1),
        "the subject's ledger counts its own one sub-agent, not the other's two"
    );
    assert_eq!(
        other_most,
        Some(2),
        "the other recording's ledger counts its own two sub-agents"
    );
    for (recording, native) in [(SESSION, &subject_session), ("sess-other", &other_session)] {
        let listings: Vec<_> = listed.iter().filter(|(_, listed)| listed == native).collect();
        assert_eq!(
            listings,
            [&(recording.to_owned(), native.clone())],
            "native session {native} is listed once, under {recording}: {listed:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_m8_concurrent_recordings_each_count_their_own_sub_agents() {
    concurrent_recordings_each_count_their_own_sub_agents(true, "ni-m8-concurrent-headless").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_m8_concurrent_recordings_each_count_their_own_sub_agents_native() {
    concurrent_recordings_each_count_their_own_sub_agents(false, "ni-m8-concurrent-native").await;
}

/// NI-M8, the operator's decision 3 (2026-11-13; `specs/AHR-Event-Fusion.md`
/// § "Native Session Ownership Invariant", rule 3, "Each attribution decision
/// is recorded in the AHR"): two concurrent recordings of Claude Code in one
/// repository and config directory each write which native session they
/// followed and why. The first writes its own session as `own` and the
/// companion its own as `joined`; neither writes the other's as followed.
async fn concurrent_recordings_record_their_attributions(passthrough: bool, name: &str) {
    use ah_scenario_format::session_state::TranscriptEntry;
    let mut fixture = Fixture::new(name);
    let other_session = uuid::Uuid::new_v4().to_string();
    let (other_dir, other_mock) = second_agent(&fixture, "agent-other", Some(&other_session));
    let other = start_other_recording(&fixture, name, "sess-other", &other_dir, &other_mock);
    let subject_session = uuid::Uuid::new_v4().to_string();
    std::fs::write(fixture.agent_dir.join("session-id"), &subject_session).unwrap();
    let running = start_recorder(&fixture, true, passthrough, name);
    let client = ipc_client(&fixture);
    client.notify_activity(false).await;
    for (dir, session) in [
        (&other_dir, &other_session),
        (&fixture.agent_dir, &subject_session),
    ] {
        let mut transcript = TranscriptWriter::for_session(dir, session.clone());
        transcript.append(TranscriptEntry::UserPrompt {
            origin: "human".into(),
        });
        transcript.append(TranscriptEntry::AssistantText {
            text: "Done.".into(),
        });
    }
    // Long enough for both watchers to find their transcripts.
    std::thread::sleep(NO_FENCE_HOLD);
    running.stop();
    other.stop();

    let decisions = |file: &str| -> Vec<(String, String, bool)> {
        recorded_observations(
            &fixture.world.path().join(file),
            ah_agents::NATIVE_ATTRIBUTION_EVENT,
        )
        .iter()
        .map(|decision| {
            (
                decision["native_session_id"].as_str().unwrap_or_default().to_owned(),
                decision["reason"].as_str().unwrap_or_default().to_owned(),
                decision["followed"].as_bool().unwrap_or_default(),
            )
        })
        .collect()
    };
    let (subject, theirs) = (decisions("rec.ahr"), decisions("sess-other.ahr"));
    fixture.log.note(&format!(
        "subject {subject_session}: {subject:?}; other {other_session}: {theirs:?}"
    ));
    let followed = |decisions: &[(String, String, bool)]| -> Vec<(String, String)> {
        decisions
            .iter()
            .filter(|(_, _, followed)| *followed)
            .map(|(session, reason, _)| (session.clone(), reason.clone()))
            .collect()
    };
    assert_eq!(
        followed(&theirs),
        [(other_session.clone(), "own".to_owned())],
        "the tuple's first recording followed its own session: {theirs:?}"
    );
    assert_eq!(
        followed(&subject),
        [(subject_session.clone(), "joined".to_owned())],
        "the companion followed its own session, as joined: {subject:?}"
    );
    for (decisions, foreign) in [(&subject, &other_session), (&theirs, &subject_session)] {
        assert!(
            decisions
                .iter()
                .filter(|(session, _, _)| session == foreign)
                .all(|(_, reason, followed)| reason == "another" && !followed),
            "the other recording's session is another's, if it is seen at all: {decisions:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_m8_concurrent_recordings_record_their_attributions() {
    concurrent_recordings_record_their_attributions(true, "ni-m8-d3-attribution-headless").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_m8_concurrent_recordings_record_their_attributions_native() {
    concurrent_recordings_record_their_attributions(false, "ni-m8-d3-attribution-native").await;
}

/// NI-M4, as NI-M8 leaves it: a recording whose own transcript it cannot
/// attribute to its agent (its agent never registers, as one in a PID
/// namespace this host cannot check would not, while another recording of
/// the same repository and config directory runs) follows no transcript, so
/// it has no ledger to read. Its checkpoint must not read the ledger's
/// classes as known and empty: `sub_agents` is unobservable and blocks it,
/// in both recorders, and Claude Code's `SubagentStart` hook does not stand
/// in for the ledger (operator decision, 2026-11-12;
/// `specs/Session-Activity-States.md` § Where the state is computed and how
/// it travels).
async fn without_the_ledger_a_subagent_still_blocks_the_checkpoint(passthrough: bool, name: &str) {
    use ah_scenario_format::session_state::TranscriptEntry;
    let mut fixture = Fixture::new(name);
    let (other_dir, other_mock) = second_agent(&fixture, "agent-other", None);
    let other = start_other_recording(&fixture, name, "sess-other", &other_dir, &other_mock);
    let running = start_recorder(&fixture, true, passthrough, name);
    let client = ipc_client(&fixture);
    let mut transcript = TranscriptWriter::new(&fixture.agent_dir);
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
    other.stop();
    let recording = fixture.world.path().join("rec.ahr");
    let states = recorded_observations(&recording, ah_agent_activity::STATE_EVENT);
    fixture.log.note(&format!("recorded states: {states:?}"));
    assert!(
        states.iter().all(|state| {
            state["unobservable"]
                .as_array()
                .is_some_and(|classes| classes.iter().any(|class| class == "sub_agents"))
        }),
        "a recording that follows no transcript of its own never reads sub_agents as known: \
         {states:?}"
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

/// `specs/Session-Activity-States.md` T0 (issue 2026-11-11, ledger-sourced
/// sessions report no background work their screens show): a recording whose
/// watcher follows its agent's transcript counts a running sub-agent; when a
/// second top-level session then appears in the same project that no
/// registration names, the watcher fails closed, and the recording publishes
/// the ledger's classes as unobservable while the agent still runs, instead
/// of the ledger's last count. The passthrough recorder sees it only after
/// the watcher's channel closes (review finding).
async fn a_watcher_that_fails_closed_withdraws_the_ledger(passthrough: bool, name: &str) {
    use ah_scenario_format::session_state::TranscriptEntry;
    let mut fixture = Fixture::new(name);
    let subject_session = uuid::Uuid::new_v4().to_string();
    std::fs::write(fixture.agent_dir.join("session-id"), &subject_session).unwrap();
    let running = start_recorder(&fixture, true, passthrough, name);
    let client = ipc_client(&fixture);

    let mut ours = TranscriptWriter::for_session(&fixture.agent_dir, subject_session.clone());
    client.notify_activity(false).await;
    ours.append(TranscriptEntry::UserPrompt {
        origin: "human".into(),
    });
    ours.append(TranscriptEntry::AsyncAgentLaunched {
        agent_id: "o1".into(),
        description: "Review the change".into(),
    });
    ours.append(TranscriptEntry::AssistantText {
        text: "The review runs in the background.".into(),
    });
    // Long enough for the watcher to find and read the transcript.
    std::thread::sleep(Duration::from_secs(8));

    // A second session no registration names: the watcher waits out the
    // successor proof's grace (5 s) and fails closed.
    let mut stray =
        TranscriptWriter::for_session(&fixture.agent_dir, uuid::Uuid::new_v4().to_string());
    stray.append(TranscriptEntry::UserPrompt {
        origin: "human".into(),
    });
    std::thread::sleep(Duration::from_secs(10));
    running.stop();

    let states = recorded_observations(
        &fixture.world.path().join("rec.ahr"),
        ah_agent_activity::STATE_EVENT,
    );
    let unobservable = |state: &serde_json::Value| {
        state["unobservable"]
            .as_array()
            .is_some_and(|classes| classes.iter().any(|class| class == "sub_agents"))
    };
    let counted = states
        .iter()
        .position(|state| state["counts"]["sub_agents"].as_u64() == Some(1));
    let withdrawn = counted.and_then(|counted| {
        states[counted..].iter().position(unobservable).map(|offset| counted + offset)
    });
    fixture.log.note(&format!(
        "counted at {counted:?}, withdrawn at {withdrawn:?}; states {states:?}"
    ));
    assert!(
        counted.is_some(),
        "the followed transcript's sub-agent is counted"
    );
    assert!(
        withdrawn.is_some(),
        "after the watcher failed closed the sub-agents are unobservable, not the last count"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_t0_a_watcher_that_fails_closed_withdraws_the_ledger() {
    a_watcher_that_fails_closed_withdraws_the_ledger(true, "ni-t0-withdraw-headless").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_t0_a_watcher_that_fails_closed_withdraws_the_ledger_native() {
    a_watcher_that_fails_closed_withdraws_the_ledger(false, "ni-t0-withdraw-native").await;
}
