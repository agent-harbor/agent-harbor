// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M6, slice 2b part 2: a running recorded session's runner stops its agent
//! and hands the session to a new runner, which resumes the conversation
//! (`specs/Live-Upgrades.md` § Stop and resume, steps 3 to 6), for Claude Code.
//!
//! One test per recorder that can be replaced (the headless passthrough
//! recorder fleet sessions use, and the native recorder with no viewer of its
//! own), each against the real `ah` binary, in a scratch world:
//!
//! * the session is running under `ah agent record -- ah claude --no-record …`,
//!   the runner's command in production, with a mock `claude` pinned through
//!   the `AH_CLAUDE_BINARY` seam;
//! * the stand-in daemon sends `PrepareUpgrade`; the runner waits for the
//!   checkpoint, fences, writes the hand-off, types the agent's quit, and the
//!   agent exits;
//! * a new runner is started from the hand-off and resumes: **the same session
//!   id**, **one `.ahr`** that continues (the new generation's output follows
//!   the old one's), the **session socket served by the new runner**, the
//!   agent restarted with `--resume <native id>` and **no prompt**, the new
//!   manifest `resumed`, the old runner gone and its hand-off file deleted;
//! * the session **did not end**: followers saw `RunnerReplacing` and never
//!   `PtyExit`, and the daemon was sent no `ExitStatus` and no terminal status;
//! * the frame sequence continues: the final manifest of the old runner says
//!   where it ended and the new runner's manifest says where it continued.
//!
//! Stand-ins, and why each is allowed here: the **daemon** is a listener this
//! test owns that speaks the recorder-control protocol (the daemon's side has
//! its own tests); the **agent** is a shell script that draws Claude Code's
//! idle composer, logs its arguments and the lines it is sent, and exits on
//! `/exit` (no provider is reachable: the world has no credentials and no
//! network use); the agent's **transcript** is written by the test, as Claude
//! Code writes it when a turn starts (its prompt, in a new `<native id>.jsonl`
//! where the launcher's config directory puts it), because the script writes
//! none: the recorder's session watcher follows it and lists the native session
//! in the recording's ledger, and the task ledger's classes are known only
//! while the watcher follows the agent's main transcript
//! (`specs/Session-Activity-States.md` T0), so without it no runner reaches a
//! checkpoint. The turn end that Claude's `Stop`
//! hook reports is sent to the recorder's hook socket by the test. Everything
//! under test (both runners, the session socket and control link, the input
//! gate, the files, the process start) is real.
//!
//! LU-M6 slice 3b adds the rollback (`§ Failure and rollback`): a new agent
//! executable that cannot resume the conversation (here, one that exits at
//! once, after migrating the native session file) leaves the session on the
//! executable it had, running, with the session file restored, under a runner
//! of generation +2 that reports `session.upgrade.rolled_back`; and a rollback
//! that cannot run the previous executable ends the session `interrupted` with
//! the native resume command. The new agent's two executables are files of the
//! scratch world reached through a link, as an installed agent is: the link is
//! the "install" that moves to the new file. The same stand-ins as above apply.
//!
//! @tag live-upgrades
//! @tag integration

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_core::task_manager_wire::{TaskManagerMessage, UPGRADE_PREPARED_FENCED};
use tokio::sync::mpsc;

#[path = "common/attached_viewer.rs"]
mod attached_viewer;
#[path = "common/claude_transcript.rs"]
mod claude_transcript;
#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use attached_viewer::Viewer;
use claude_transcript::TranscriptWriter;
use failure_log::FailureLog;
use scratch_home::ScratchWorld;

const SUITE: &str = "runner-upgrade-resume-lu-m6";
const SESSION: &str = "sess-resume";
const PROMPT: &str = "do the task nobody must submit twice";
const PATIENCE: Duration = Duration::from_secs(90);

/// How the stand-in `claude` behaves.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Agent {
    /// Reads whole lines; `/exit` ends it, as Claude Code's does.
    Plain,
    /// As `Plain`, but never obeys `/exit`: the runner has to retire it.
    IgnoresExit,
    /// A composer that holds the text typed into it and edits it by key (a
    /// bracketed paste, Backspace, Ctrl-U to clear it), submitting on Enter:
    /// the shape of Claude Code's input line, to test unsent input.
    Composer,
    /// As `Composer`, but Ctrl-U deletes only the last word.
    ComposerPartialClear,
    /// As `Composer`, but the agent ends when it is sent Ctrl-U.
    ComposerExitsOnClear,
}

impl Agent {
    fn composer_quirk(self) -> &'static str {
        match self {
            Agent::ComposerPartialClear => "partial",
            Agent::ComposerExitsOnClear => "exit",
            _ => "none",
        }
    }
}

/// The stand-in `claude`: its argv and every line it is sent go to
/// `agent.log`.
fn agent_script(dir: &Path, agent: Agent) -> String {
    let preamble = format!(
        r#"if [ "$1" = "--version" ]; then echo "2.1.312 (Claude Code)"; exit 0; fi
D='{dir}'
echo "$$" >> "$D/agent.pids"
{{ echo START; for a in "$@"; do echo "arg:$a"; done; }} >> "$D/agent.log"
echo "exe:$0" >> "$D/agent.log"
printf '%s\n%s' "${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}" "$PWD" > "$D/claude-dirs.txt"
echo "pwd:$PWD" >> "$D/agent.log"
echo "config:${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}" >> "$D/agent.log"
printf '%s' "$AH_RECORDER_IPC_SOCKET" > "$D/ipc.txt"
resumed=0; prev=""; id=""
for a in "$@"; do [ "$prev" = "--resume" ] && {{ resumed=1; id="$a"; }}; prev="$a"; done
# Claude Code names its native session itself unless it resumes one.
# `read` is a builtin: a native recorder that injects its command tracing into
# the agent's shell intercepts an external `cat` (and answers with terminal
# sequences), which made the name garbage on a host where the injection works.
[ -z "$id" ] && read -r id < /proc/sys/kernel/random/uuid
echo "native:$id" >> "$D/agent.log"
# The resumed conversation is named on the composer's own footer, so a screen
# drawn later still shows it (a clear would erase a line printed before it).
mark=""; [ "$resumed" = 1 ] && mark=" RESUMED-CONVERSATION"
"#,
        dir = dir.display()
    );
    let body = match agent {
        Agent::Plain | Agent::IgnoresExit => {
            let on_exit = if agent == Agent::Plain {
                r#"printf 'bye\r\n'; exit 0"#
            } else {
                "true"
            };
            format!(
                r#"draw() {{ printf '\033[2J\033[H────────────────────────\r\n❯ \r\n────────────────────────\r\n  ? for shortcuts%s\r\n' "$mark"; }}
draw
while IFS= read -r line; do
  echo "got:$line" >> "$D/agent.log"
  if [ "$line" = "/exit" ]; then {on_exit}; fi
  draw
done
"#
            )
        }
        _ => r#"quirk='@QUIRK@'
buf=""; pasted=0
draw() {
  printf '\033[2J\033[H────────────────────────\r\n❯ %s\r\n────────────────────────\r\n  ? for shortcuts%s\r\n' "$buf" "$mark"
  echo "composer:$buf" >> "$D/agent.log"
}
stty raw -echo 2>/dev/null
draw
while IFS= read -rsn1 ch; do
  case "$ch" in
    $'\r'|$'\n'|"")
      echo "got:$buf" >> "$D/agent.log"
      if [ "$buf" = "/exit" ]; then printf 'bye\r\n'; exit 0; fi
      buf=""; pasted=0; draw;;
    $'\x15')
      echo "ctrl-u" >> "$D/agent.log"
      case "$quirk" in
        partial) buf="${buf% *}"; draw;;
        exit) printf 'bye\r\n'; exit 0;;
        *) buf=""; pasted=0; draw;;
      esac;;
    $'\x05') ;;
    $'\x7f') buf="${buf%?}"; draw;;
    $'\x1b') IFS= read -rsn5 -t 1 marker; [ "$marker" = "[200~" ] && pasted=1;;
    *) buf="$buf$ch"; draw;;
  esac
done
"#
        .replace("@QUIRK@", agent.composer_quirk()),
    };
    let interpreter = if !matches!(agent, Agent::Plain | Agent::IgnoresExit) {
        "#!/usr/bin/env bash\n"
    } else {
        "#!/bin/sh\n"
    };
    format!("{interpreter}{preamble}{body}")
}

/// What the stand-in daemon saw.
struct Daemon {
    control: Arc<Mutex<Vec<TaskManagerMessage>>>,
    /// Every event other than an activity observation, as text.
    other_events: Arc<Mutex<Vec<String>>>,
    /// Every activity observation, as `name:payload`.
    observations: Arc<Mutex<Vec<String>>>,
    to_runner: mpsc::UnboundedSender<TaskManagerMessage>,
    /// How many control connections registered.
    registrations: Arc<Mutex<usize>>,
}

impl Daemon {
    fn start(socket: &Path) -> Self {
        let control = Arc::new(Mutex::new(Vec::new()));
        let other_events = Arc::new(Mutex::new(Vec::new()));
        let observations = Arc::new(Mutex::new(Vec::new()));
        let registrations = Arc::new(Mutex::new(0usize));
        let (to_runner, from_test) = mpsc::unbounded_channel::<TaskManagerMessage>();
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(socket).expect("bind");
        let (control_log, event_log, registered, observation_log) = (
            Arc::clone(&control),
            Arc::clone(&other_events),
            Arc::clone(&registrations),
            Arc::clone(&observations),
        );
        tokio::spawn(async move {
            let mut from_test = Some(from_test);
            while let Ok(mut stream) = listener.accept().await {
                let Ok(first) = TaskManagerMessage::read_from(&mut stream).await else {
                    continue;
                };
                match first {
                    TaskManagerMessage::RegisterRecorderControl(_) => {
                        *registered.lock().unwrap() += 1;
                        let outbound = from_test.take();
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
                        if let Some(mut outbound) = outbound {
                            tokio::spawn(async move {
                                while let Some(frame) = outbound.recv().await {
                                    if frame.write_to(&mut writer).await.is_err() {
                                        break;
                                    }
                                }
                            });
                        }
                    }
                    other => {
                        let log = Arc::clone(&event_log);
                        let observation_log = Arc::clone(&observation_log);
                        tokio::spawn(async move {
                            let mut frame = Some(other);
                            loop {
                                // Events arrive bare (a runner that delivers directly) or
                                // numbered (the daemon client the native recorder keeps).
                                let event = match frame.take() {
                                    Some(TaskManagerMessage::SessionEvent(event)) => Some(event),
                                    Some(TaskManagerMessage::SessionEventSeq(numbered)) => {
                                        numbered.decode_event().ok()
                                    }
                                    _ => None,
                                };
                                if let Some(event) = event {
                                    if let ah_rest_api_contract::SessionEvent::SessionActivityObservation(
                                        observed,
                                    ) = &event
                                    {
                                        observation_log.lock().unwrap().push(format!(
                                            "{}:{}",
                                            String::from_utf8_lossy(&observed.name),
                                            String::from_utf8_lossy(&observed.payload)
                                        ));
                                    } else {
                                        log.lock().unwrap().push(format!("{event:?}"));
                                    }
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
            other_events,
            observations,
            to_runner,
            registrations,
        }
    }

    fn prepared(&self) -> Vec<u8> {
        self.control
            .lock()
            .unwrap()
            .iter()
            .filter_map(|frame| match frame {
                TaskManagerMessage::UpgradePrepared(reply) => Some(reply.outcome),
                _ => None,
            })
            .collect()
    }

    /// Whether an observation named `name` whose payload holds `needle` arrived.
    fn observed(&self, name: &str, needle: &str) -> bool {
        self.observations
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.starts_with(&format!("{name}:")) && line.contains(needle))
    }

    fn saw_exit_status(&self) -> bool {
        self.control
            .lock()
            .unwrap()
            .iter()
            .any(|frame| matches!(frame, TaskManagerMessage::ExitStatus(_)))
    }
}

struct Fixture {
    /// The session's id: [`SESSION`], unless a test needs one of its own.
    session: String,
    world: ScratchWorld,
    log: FailureLog,
    daemon: Daemon,
    runners: PathBuf,
    session_socket: PathBuf,
    agent_dir: PathBuf,
    repo: PathBuf,
    mock: PathBuf,
}

impl Drop for Fixture {
    /// A failed test keeps what the agent and the runners said.
    fn drop(&mut self) {
        if std::thread::panicking() {
            let kept = self.log.path().with_extension("agent.log");
            let _ = std::fs::copy(self.agent_dir.join("agent.log"), &kept);
            let _ = std::fs::copy(
                self.world.path().join("recorder.log"),
                self.log.path().with_extension("recorder.log"),
            );
            let _ = std::fs::copy(
                self.world.path().join("ah.log"),
                self.log.path().with_extension("ah.log"),
            );
            let _ = std::fs::write(
                self.log.path().with_extension("daemon.txt"),
                format!(
                    "control frames: {:?}\nother events: {:?}\nregistrations: {}\n",
                    self.daemon.control.lock().unwrap(),
                    self.daemon.other_events.lock().unwrap(),
                    self.daemon.registrations.lock().unwrap()
                ),
            );
            let listing = std::process::Command::new("find")
                .arg(self.world.ah_home().join("s"))
                .reliable_output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            let _ = std::fs::write(
                self.log.path().with_extension("sockets.txt"),
                format!(
                    "ipc.txt: {:?}\n{listing}",
                    std::fs::read_to_string(self.agent_dir.join("ipc.txt"))
                ),
            );
            // What the recording holds of the runners' own events.
            let mut dump = String::new();
            if let Ok(mut reader) = ah_recorder::AhrReader::new(self.ahr()) {
                for event in reader.read_all_events().unwrap_or_default() {
                    if let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event {
                        dump.push_str(&String::from_utf8_lossy(&payload));
                        dump.push('\n');
                    }
                }
            }
            let _ = std::fs::write(self.log.path().with_extension("events.txt"), dump);
            let runners = self.log.path().with_extension("runners");
            let _ = std::fs::create_dir_all(&runners);
            for entry in std::fs::read_dir(&self.runners).into_iter().flatten().flatten() {
                if entry.path().is_file() {
                    let _ = std::fs::copy(entry.path(), runners.join(entry.file_name()));
                }
            }
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr().lock(),
                format_args!("logs kept next to {}\n", self.log.path().display()),
            );
        }
    }
}

impl Fixture {
    fn new(test: &str) -> Self {
        let world = ScratchWorld::new("ah-res-").expect("scratch world");
        let log = FailureLog::new(SUITE, test);
        let root = world.path().to_path_buf();
        let agent_dir = root.join("agent");
        let repo = root.join("repo");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let init = |args: &[&str]| {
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
        };
        init(&["init", "-q"]);
        init(&["commit", "-q", "--allow-empty", "-m", "init"]);
        let mock = root.join("fake-claude");
        std::fs::write(&mock, agent_script(&agent_dir, Agent::Plain)).unwrap();
        std::fs::set_permissions(&mock, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let runners = world.ah_home().join("s").join("runners");
        std::fs::create_dir_all(&runners).unwrap();
        let daemon = Daemon::start(&root.join("tm.sock"));
        Self {
            session: SESSION.to_string(),
            session_socket: root.join("ses.sock"),
            runners,
            world,
            log,
            daemon,
            agent_dir,
            repo,
            mock,
        }
    }

    fn ahr(&self) -> PathBuf {
        self.world.path().join("rec.ahr")
    }

    fn manifest(&self, generation: Option<u64>) -> PathBuf {
        match generation {
            None => self.runners.join(format!("{}.json", self.session)),
            Some(generation) => self.runners.join(format!("{}.{generation}.json", self.session)),
        }
    }

    fn agent_log(&self) -> String {
        std::fs::read_to_string(self.agent_dir.join("agent.log")).unwrap_or_default()
    }

    /// `ah agent record` of a real-shaped launch (`ah claude --no-record …`).
    fn recorder(&self, passthrough: bool) -> std::process::Command {
        let root = self.world.path();
        let mut command = self.world.command(env!("CARGO_BIN_EXE_ah"));
        command
            .args(["--log-level", "debug", "--log-file"])
            .arg(root.join("ah.log"))
            .args(["agent", "record", "--headless"]);
        if passthrough {
            command.arg("--passthrough");
        }
        command
            .args(["--session-id", &self.session, "--agent-software", "claude"])
            .args(["--agent-version", "2.1.312"])
            .arg("--session-socket")
            .arg(&self.session_socket)
            .arg("--task-manager-socket")
            .arg(root.join("tm.sock"))
            .arg("--runner-manifest")
            .arg(self.manifest(None))
            .arg("--out-file")
            .arg(self.ahr())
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
            .arg(PROMPT)
            .env("AH_TASK_MANAGER_DIRECT_SOCKET", "1")
            .env("AH_CLAUDE_BINARY", &self.mock)
            .env("CLAUDE_CONFIG_DIR", root.join("claude"))
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_LOG_LEVEL", "error")
            .env_remove("AH_BRANCH_ID")
            .env_remove("AH_BRANCH_PATH")
            .env_remove("IN_AGENT_SHELL");
        // Nothing of an enclosing agent session's `AH_*` reaches the runner,
        // except what this world sets for it (its home, daemon namespace and
        // socket directory).
        let set_here: Vec<std::ffi::OsString> =
            command.get_envs().map(|(name, _)| name.to_os_string()).collect();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("AH_") && !set_here.contains(&name) {
                command.env_remove(&name);
            }
        }
        command
    }
}

fn wait_for(what: &str, timeout: Duration, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The recorder's hook endpoint, reached through every recorder socket of the
/// world (the nested launches each have one).
struct Hooks(Vec<ah_recorder::ipc::IpcClient>);

impl Hooks {
    fn of(fixture: &Fixture) -> Self {
        let sockets = fixture.world.ah_home().join("s");
        let mut clients = Vec::new();
        // The hook socket the agent was handed, and every recorder socket of
        // the world: the nested launches each have one.
        if let Ok(path) = std::fs::read_to_string(fixture.agent_dir.join("ipc.txt")) {
            if !path.is_empty() && Path::new(&path).exists() {
                clients.push(ah_recorder::ipc::IpcClient::new(PathBuf::from(path)));
            }
        }
        for entry in std::fs::read_dir(&sockets).into_iter().flatten().flatten() {
            let socket = entry.path().join("recorder.sock");
            if entry.file_name().to_string_lossy().starts_with("rec-") && socket.exists() {
                clients.push(ah_recorder::ipc::IpcClient::new(socket));
            }
        }
        assert!(
            !clients.is_empty(),
            "no recorder socket: the agent saw {:?}; {} holds {:?}",
            std::fs::read_to_string(fixture.agent_dir.join("ipc.txt")),
            sockets.display(),
            std::fs::read_dir(&sockets).map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>())
        );
        Self(clients)
    }

    async fn turn_ended(&self) {
        for client in &self.0 {
            client.notify_activity(true).await.expect("report to a recorder");
        }
    }
}

/// A viewer of the session socket.
struct Follower {
    frames: Arc<Mutex<Vec<TaskManagerMessage>>>,
    writer: Arc<tokio::sync::Mutex<Box<dyn tokio::io::AsyncWrite + Unpin + Send>>>,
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
        Self {
            frames,
            writer: Arc::new(tokio::sync::Mutex::new(Box::new(writer))),
        }
    }

    /// Type `bytes` at the agent, as a viewer's keystrokes do.
    async fn type_bytes(&self, bytes: &[u8]) {
        let mut writer = self.writer.lock().await;
        TaskManagerMessage::InjectInput(bytes.to_vec())
            .write_to(&mut *writer)
            .await
            .expect("send keystrokes to the session socket");
    }

    fn was_told_replacing(&self) -> bool {
        self.frames
            .lock()
            .unwrap()
            .iter()
            .any(|frame| matches!(frame, TaskManagerMessage::RunnerReplacing(_)))
    }

    fn was_told_the_fence_is_lifted(&self) -> bool {
        self.frames
            .lock()
            .unwrap()
            .iter()
            .any(|frame| matches!(frame, TaskManagerMessage::RunnerReplacingAborted(_)))
    }

    fn saw_exit(&self) -> bool {
        self.frames
            .lock()
            .unwrap()
            .iter()
            .any(|frame| matches!(frame, TaskManagerMessage::PtyExit(_)))
    }

    fn output(&self) -> String {
        let mut bytes = Vec::new();
        for frame in self.frames.lock().unwrap().iter() {
            if let TaskManagerMessage::PtyData(data) = frame {
                bytes.extend_from_slice(data);
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn manifest_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Whether the process has ended (gone, or a zombie nobody has reaped yet).
fn process_ended(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .is_some_and(|state| state == "Z" || state == "X"),
    }
}

/// Stops the processes the test started: the recorder's tree, and the new
/// runner (started by the old one, outside the tree) by the pid its manifest
/// names.
struct Running {
    tree: ah_test_process_tree::ProcessTree,
    /// The manifests of the runners the old one starts: the new runner's, and a
    /// rollback runner's.
    successor_manifests: Vec<PathBuf>,
}

impl Drop for Running {
    fn drop(&mut self) {
        for manifest in &self.successor_manifests {
            Self::stop_runner_of(manifest);
        }
        self.tree.teardown();
    }
}

impl Running {
    fn stop_runner_of(manifest: &Path) {
        if let Some(pid) = manifest_json(manifest)
            .and_then(|manifest| manifest["pid"].as_u64())
            .and_then(|pid| i32::try_from(pid).ok())
        {
            // SAFETY: signals the runner this test's runner started.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let deadline = Instant::now() + Duration::from_secs(20);
            while !process_ended(pid as u32) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
            // SAFETY: as above.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// The native session id the first launch of the agent named itself.
fn first_native_id(log: &str) -> Option<String> {
    log.lines().find_map(|line| line.strip_prefix("native:")).map(str::to_string)
}

/// A session that is running and has a native session in the ledger.
struct Started {
    fixture: Fixture,
    _running: Running,
    native: String,
    /// The agent's transcript of its native session.
    transcript: PathBuf,
    old_pid: u32,
}

/// Start the runner of a session, wait for its agent, have the agent write its
/// prompt into its native session's transcript, wait for the recorder's
/// watcher to follow it (it lists the native session in the recording's
/// ledger) and wait for the runner's manifest.
async fn start_session(passthrough: bool, name: &str) -> Started {
    start_session_with(passthrough, name, |_| {}).await
}

/// [`start_session`] with a hook on the fixture before the runner starts (the
/// agent's script can be replaced there).
async fn start_session_with(
    passthrough: bool,
    name: &str,
    prepare: impl FnOnce(&mut Fixture),
) -> Started {
    let mut fixture = Fixture::new(name);
    prepare(&mut fixture);
    let mut tree = ah_test_process_tree::ProcessTree::new(name);
    let log_file = std::fs::File::create(fixture.world.path().join("recorder.log")).unwrap();
    let mut command = fixture.recorder(passthrough);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file.try_clone().unwrap()))
        .stderr(Stdio::from(log_file));
    tree.spawn(&mut command).expect("start the recorder");
    let running = Running {
        tree,
        successor_manifests: vec![fixture.manifest(Some(2)), fixture.manifest(Some(3))],
    };
    session_started(fixture, running)
}

/// Wait for the runner the test started to have a running agent whose native
/// session the recorder follows, and for its manifest (see [`start_session`]).
fn session_started(fixture: Fixture, running: Running) -> Started {
    // The agent starts under the real launch and names its native session.
    wait_for("the agent to start", PATIENCE, || {
        fixture.agent_log().contains("native:")
    });
    let first_log = fixture.agent_log();
    let native = first_native_id(&first_log).expect("the agent names its native session");
    assert!(
        first_log.contains(&format!("arg:{PROMPT}")),
        "the launch submits its prompt once"
    );
    // Claude Code writes the prompt of the turn the launch starts into the
    // native session's transcript, which the recorder's watcher follows.
    let mut writer = TranscriptWriter::for_session(&fixture.agent_dir, native.clone());
    writer.agent_writes_its_prompt(fixture.world.ah_home(), PATIENCE);
    let transcript = writer.path.clone();

    wait_for("the old runner's manifest", PATIENCE, || {
        manifest_json(&fixture.manifest(None)).is_some()
    });
    let old_pid = manifest_json(&fixture.manifest(None)).unwrap()["pid"].as_u64().unwrap() as u32;
    assert_eq!(
        manifest_json(&fixture.manifest(None)).unwrap()["state"],
        "running"
    );
    Started {
        fixture,
        _running: running,
        native,
        transcript,
        old_pid,
    }
}

/// What the daemon would send as the new runner's program: the `ah` launcher
/// of a runtime root, found the way the trigger finds it
/// (`CurrentBuild::launcher`). The launcher here links to the real `ah`.
fn launcher_of_a_build(world: &Path) -> String {
    use std::os::unix::fs::symlink;
    let root = world.join("runtime-root");
    std::fs::create_dir_all(root.join("bin")).unwrap();
    symlink(env!("CARGO_BIN_EXE_ah"), root.join("bin/ah")).unwrap();
    ah_server::current_build::CurrentBuild::from_root(&root)
        .and_then(|build| build.launcher())
        .expect("the build has a launcher")
        .display()
        .to_string()
}

/// A viewer on a terminal, `ah session attach --launched`, lives through a real
/// hand-over: the old runner fences it, stops its agent and releases the
/// session socket, the new runner binds it and resumes the conversation. The
/// viewer draws the placeholder, buffers a line typed meanwhile, takes the new
/// runner's screen, and the new agent gets the line once. The viewer does not
/// exit (`specs/Live-Upgrades.md` § Stop and resume, steps 2, 3 and 6).
async fn a_viewer_lives_through_a_real_handover(passthrough: bool, name: &str) {
    // The viewer finds its runner's socket the way a launch's viewer does: in
    // the user's session-socket directory, named by the session's short id.
    let Started {
        mut fixture,
        _running,
        old_pid,
        ..
    } = start_session_with(passthrough, name, |fixture| {
        let dir = fixture.world.path().join("x/ah-sess").join("sess-res");
        std::fs::create_dir_all(&dir).unwrap();
        for path in [fixture.world.path().join("x/ah-sess"), dir.clone()] {
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .unwrap();
        }
        fixture.session_socket = dir.join("ses.sock");
    })
    .await;
    let hooks = Hooks::of(&fixture);
    let runtime_dir = fixture.world.path().join("x");
    let mut viewer = Viewer::start(&fixture.world, &runtime_dir, SESSION, 150_000);
    wait_for("the viewer to paint the agent's screen", PATIENCE, || {
        viewer.screen_text().contains("for shortcuts")
    });

    ask(&fixture, &hooks, &launcher_of_a_build(fixture.world.path())).await;
    wait_for("the viewer's placeholder", PATIENCE, || {
        viewer.screen_text().contains("the conversation resumes")
    });
    // Typed under the placeholder: held back, not sent to the runner that is
    // going away, whose agent is being quit.
    viewer.type_bytes(b"typed-in-the-gap\r");

    wait_for("the new runner to confirm the resume", PATIENCE, || {
        manifest_json(&fixture.manifest(Some(2))).is_some_and(|m| m["state"] == "resumed")
    });
    wait_for("the old runner to exit", PATIENCE, || {
        process_ended(old_pid)
    });
    wait_for("the new runner's screen in the viewer", PATIENCE, || {
        viewer.screen_text().contains("RESUMED-CONVERSATION")
    });
    wait_for("the held line to reach the resumed agent", PATIENCE, || {
        fixture.agent_log().contains("got:typed-in-the-gap")
    });
    let log = fixture.agent_log();
    fixture.log.note(&format!("agent log:\n{log}"));
    assert_eq!(
        log.matches("got:typed-in-the-gap").count(),
        1,
        "the held line is sent once"
    );
    let second_start = log.match_indices("START").nth(1).map(|(at, _)| at).expect("a resume");
    assert!(
        log.find("got:typed-in-the-gap").unwrap() > second_start,
        "it reaches the new agent, not the one that was quit: {log}"
    );
    assert!(
        viewer.still_running(),
        "the viewer outlives the hand-over: {}",
        viewer.screen_text()
    );
    assert!(!viewer.screen_text().contains("ended."));
    let _ = &mut fixture;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_lives_through_a_real_handover_of_the_headless_runner() {
    a_viewer_lives_through_a_real_handover(true, "viewer-passthrough").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_lives_through_a_real_handover_of_the_native_runner() {
    a_viewer_lives_through_a_real_handover(false, "viewer-native").await;
}

async fn stops_and_resumes(passthrough: bool, name: &str) {
    let Started {
        mut fixture,
        _running,
        native,
        old_pid,
        ..
    } = start_session(passthrough, name).await;
    let hooks = Hooks::of(&fixture);
    let follower = Follower::attach(&fixture.session_socket).await;

    // The daemon asks; the agent's turn ends; the runner prepares and fences.
    fixture
        .daemon
        .to_runner
        .send(TaskManagerMessage::PrepareUpgrade(
            ah_core::task_manager_wire::PrepareUpgradePayload::new(
                "/new/claude",
                &launcher_of_a_build(fixture.world.path()),
            ),
        ))
        .unwrap();
    hooks.turn_ended().await;
    wait_for("the runner to fence", PATIENCE, || {
        fixture.daemon.prepared().contains(&UPGRADE_PREPARED_FENCED)
    });
    wait_for("the follower to be told", PATIENCE, || {
        follower.was_told_replacing()
    });

    // The agent is asked to quit, and the new runner resumes the conversation.
    wait_for("the agent to be sent /exit", PATIENCE, || {
        fixture.agent_log().contains("got:/exit")
    });
    wait_for("the new runner to confirm the resume", PATIENCE, || {
        manifest_json(&fixture.manifest(Some(2))).is_some_and(|m| m["state"] == "resumed")
    });
    wait_for("the old runner to exit", PATIENCE, || {
        process_ended(old_pid)
    });
    fixture.log.note(&format!("agent log:\n{}", fixture.agent_log()));
    // What only a rollback needs goes once the new runner is confirmed: the
    // saved native session files, the capture and the draft.
    assert_eq!(
        transition_files(&fixture),
        Vec::<String>::new(),
        "the upgrade state directory is deleted when the resume is confirmed"
    );

    // The same session, resumed under the next generation.
    let second = manifest_json(&fixture.manifest(Some(2))).unwrap();
    assert_eq!(second["session_id"], SESSION);
    assert_eq!(second["runner_generation"], 2);
    assert_ne!(second["pid"].as_u64().unwrap() as u32, old_pid);
    // The old runner's exit takes no file the new one reads with it: the agent
    // file stays (the new runner's launch records the new executable in it).
    assert!(
        fixture.runners.join(format!("{SESSION}.agent.json")).exists(),
        "the session's agent file stays"
    );
    let first = manifest_json(&fixture.manifest(None)).expect("the old manifest stays");
    assert_eq!(first["state"], "final");
    let last = first["last_emitted_frame_seq"]
        .as_u64()
        .expect("the old runner's last frame sequence");
    assert!(last > 0, "the old runner emitted frames: {first}");
    assert_eq!(
        second["adopted"]["last_emitted_frame_seq"].as_u64(),
        Some(last)
    );

    // The resume argv: the conversation, and no prompt.
    let log = agent_launches(&fixture.agent_log());
    assert_eq!(log.len(), 2, "the agent started twice: {log:?}");
    assert!(log[0].iter().any(|a| a == PROMPT), "{:?}", log[0]);
    assert!(
        !log[1].iter().any(|a| a == PROMPT || a == "do"),
        "the resume submits no prompt: {:?}",
        log[1]
    );
    let resume = log[1].iter().position(|a| a == "--resume").expect("--resume");
    assert_eq!(
        log[1][resume + 1],
        native,
        "it resumes the pinned native session"
    );
    assert!(
        !log[1].iter().any(|a| a == "--session-id"),
        "and pins and forks nothing"
    );

    // One recording that continues across the generations.
    let ahrs: Vec<_> = std::fs::read_dir(fixture.world.path())
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "ahr"))
        .collect();
    assert_eq!(ahrs.len(), 1, "one .ahr: {ahrs:?}");

    // The session did not end.
    assert!(follower.was_told_replacing());
    assert!(
        !follower.saw_exit(),
        "followers keep the placeholder; they are not told the session ended"
    );
    assert!(
        !fixture.daemon.saw_exit_status(),
        "the daemon is told no exit"
    );
    let others = fixture.daemon.other_events.lock().unwrap().clone();
    assert!(
        !others
            .iter()
            .any(|e| e.contains("Completed") || e.contains("Failed") || e.contains("Stopped")),
        "no terminal status was sent: {others:?}"
    );

    // The new runner serves the session socket: a viewer attaching now is
    // painted with the resumed conversation.
    let viewer = Follower::attach(&fixture.session_socket).await;
    wait_for("the new runner's screen", PATIENCE, || {
        viewer.output().contains("RESUMED-CONVERSATION")
    });

    // The hand-off file is the old runner's to delete, once resumed.
    wait_for("the hand-off file to be deleted", PATIENCE, || {
        !fixture.runners.join(format!("{SESSION}.handoff.json")).exists()
    });
    assert!(
        *fixture.daemon.registrations.lock().unwrap() >= 2,
        "the new runner registered its control link"
    );

    // Stop the new runner; the recording is then whole and holds both
    // generations in order.
    let successor_pid = second["pid"].as_u64().unwrap() as i32;
    // SAFETY: signals the runner the old runner started for this test.
    unsafe { libc::kill(successor_pid, libc::SIGTERM) };
    wait_for("the new runner to end", PATIENCE, || {
        process_ended(successor_pid as u32)
    });
    let names_and_text = recording(&fixture.ahr());
    fixture.log.note(&format!("recording: {names_and_text:?}"));
    let started = names_and_text.iter().position(|e| e == "event:session.upgrade.started");
    let resumed_output = names_and_text
        .iter()
        .position(|e| e.starts_with("data:") && e.contains("RESUMED-CONVERSATION"));
    let first_output = names_and_text.iter().position(|e| e.starts_with("data:"));
    assert!(
        first_output.is_some() && started.is_some() && resumed_output.is_some(),
        "{names_and_text:?}"
    );
    assert!(
        first_output < started && started < resumed_output,
        "the first generation's output, the upgrade, then the second's: {names_and_text:?}"
    );
}

/// The agent's launches, as argument lists, from its log.
fn agent_launches(log: &str) -> Vec<Vec<String>> {
    let mut launches: Vec<Vec<String>> = Vec::new();
    for line in log.lines() {
        if line == "START" {
            launches.push(Vec::new());
        } else if let (Some(arg), Some(current)) = (line.strip_prefix("arg:"), launches.last_mut())
        {
            current.push(arg.to_string());
        }
    }
    launches
}

/// The recording's PTY output and activity observations, in order, as text.
fn recording(path: &Path) -> Vec<String> {
    let mut reader = ah_recorder::AhrReader::new(path).expect("open the recording");
    let mut out = Vec::new();
    for event in reader.read_all_events().expect("read the recording") {
        match event {
            ah_recorder::AhrEvent::Data { data, .. } => {
                out.push(format!("data:{}", String::from_utf8_lossy(&data)));
            }
            ah_recorder::AhrEvent::AgentEvent { payload, .. } => {
                if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&payload) {
                    if value["type"] == "session_activity_observation" {
                        if let Some(name) = value["name"].as_str() {
                            out.push(format!("event:{name}"));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_headless_runner_stops_its_agent_and_a_new_runner_resumes_the_conversation() {
    stops_and_resumes(true, "resume-passthrough").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_native_runner_stops_its_agent_and_a_new_runner_resumes_the_conversation() {
    stops_and_resumes(false, "resume-native").await;
}

/// Whether a systemd user manager answers on this host, so a runner can be
/// hosted as a transient user service, as `ah <agent>` hosts a viewed run's
/// runner (`specs/Live-Upgrades.md` § Who starts the runner).
fn user_manager_available() -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The transient user services a test started, stopped when it ends.
struct Units(Vec<String>);

impl Drop for Units {
    fn drop(&mut self) {
        for unit in &self.0 {
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "stop", "--quiet"])
                .arg(format!("{unit}.service"))
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// The service unit whose cgroup, or one below it, holds `pid`, read from
/// `/proc/<pid>/cgroup`.
fn service_of(pid: u32) -> Option<String> {
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    cgroup.lines().find_map(|line| {
        line.rsplit('/').find(|name| name.ends_with(".service")).map(str::to_string)
    })
}

/// Whether `pid` moved itself into the cgroup a runner makes for itself below
/// its unit's, as it does before it makes its session cgroup.
fn is_below_its_unit(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .is_ok_and(|cgroup| cgroup.lines().any(|line| line.ends_with(".service/runner")))
}

/// Whether the user manager reports `unit` active.
fn unit_active(unit: &str) -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", "is-active", "--quiet"])
        .arg(format!("{unit}.service"))
        .status()
        .is_ok_and(|status| status.success())
}

/// Start `command` as the transient user service `unit`, the way `ah <agent>`
/// starts a viewed run's runner (`launch_detached_run_in_user_unit` in
/// `crates/ah-cli/src/detach.rs`): the user manager is its parent, its
/// environment (this process's, with the command's changes) goes through an
/// environment file, and its output is appended to `log`.
fn start_in_unit(command: &std::process::Command, unit: &str, dir: &Path, log: &Path) {
    let mut env: std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString> =
        std::env::vars_os().collect();
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => env.insert(name.to_os_string(), value.to_os_string()),
            None => env.remove(name),
        };
    }
    let mut body = String::new();
    for (name, value) in &env {
        let (Some(name), Some(value)) = (name.to_str(), value.to_str()) else {
            continue;
        };
        let assignable = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !assignable || value.contains(['\n', '\r']) {
            continue;
        }
        let value = value.replace('\\', "\\\\").replace('"', "\\\"");
        body.push_str(&format!("{name}=\"{value}\"\n"));
    }
    // The values are the test's environment: the file is this user's alone,
    // created exclusively, and deleted once the unit has read it (`Type=exec`
    // makes `systemd-run` return only after the program is executed).
    let env_file = log.with_extension("env");
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&env_file)
            .expect("the unit's environment file");
        file.write_all(body.as_bytes()).expect("write the environment file");
    }
    let status = std::process::Command::new("systemd-run")
        .args(["--user", "--quiet", "--collect", "--property=Type=exec"])
        // As the product starts it: the runner makes cgroups below the unit's.
        .arg("--property=Delegate=yes")
        .arg(format!("--unit={unit}"))
        .arg(format!("--working-directory={}", dir.display()))
        .arg(format!(
            "--property=StandardOutput=append:{}",
            log.display()
        ))
        .arg(format!("--property=StandardError=append:{}", log.display()))
        .arg(format!("--property=EnvironmentFile={}", env_file.display()))
        .arg("--")
        .arg(command.get_program())
        .args(command.get_args())
        .status()
        .expect("systemd-run");
    let _ = std::fs::remove_file(&env_file);
    assert!(status.success(), "systemd-run could not start {unit}");
}

/// The prefix of the session ids, and so of the unit names
/// (`ah-runner-<session>-<generation>`), of the unit-hosted test: followed by
/// the test process's pid, so a run never touches another's units and a later
/// run can find the units a killed run left.
const UNIT_TEST_SESSION_PREFIX: &str = "utest";

/// A session id no other run of the unit-hosted test shares, on this host or
/// in another checkout: `utest-<pid>-<nanoseconds>`.
fn unit_test_session() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos());
    format!("{UNIT_TEST_SESSION_PREFIX}-{}-{nanos}", std::process::id())
}

/// Stop the units an earlier run of the unit-hosted test left behind (it was
/// killed before its `Units` were dropped): those whose session names a test
/// process that is gone. A unit of a run that is still going is left alone.
fn stop_units_left_by_dead_runs() {
    let prefix = format!("ah-runner-{UNIT_TEST_SESSION_PREFIX}-");
    let Ok(listed) = std::process::Command::new("systemctl")
        .args([
            "--user",
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--no-pager",
        ])
        .arg(format!("{prefix}*"))
        .reliable_output()
    else {
        return;
    };
    for line in String::from_utf8_lossy(&listed.stdout).lines() {
        let Some(unit) = line.split_whitespace().next() else {
            continue;
        };
        let Some(pid) = unit.strip_prefix(&prefix).and_then(|rest| rest.split('-').next()) else {
            continue;
        };
        if pid.parse::<u32>().is_ok() && !Path::new("/proc").join(pid).exists() {
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "stop", "--quiet"])
                .arg(unit)
                .status();
        }
    }
}

/// A runner hosted as its own transient user service, as `ah <agent>` hosts a
/// viewed run's runner on Linux, hands the session to a new runner in a unit of
/// its own, named for its generation (`ah-runner-<id>-2`): the old unit ends
/// with the old runner and everything left in its cgroup, and the new runner
/// outlives it (`specs/Live-Upgrades.md` § Who starts the runner, rule 1; §
/// Stop and resume, step 4). A successor that was the old runner's child would
/// be in the old unit and be stopped with it.
///
/// Skipped, with a line saying so, where no systemd user manager answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_runner_hosted_as_its_own_unit_hands_over_to_a_unit_of_its_own() {
    if !user_manager_available() {
        // `eprintln!` is disallowed (specs/Logging-Guidelines.md); the
        // fixture's own notes go to stderr this way too.
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr().lock(),
            format_args!("skipped: no systemd user manager answers on this host\n"),
        );
        return;
    }
    stop_units_left_by_dead_runs();
    let mut fixture = Fixture::new("unit-hosted");
    fixture.session = unit_test_session();
    let session = fixture.session.clone();
    let old_unit = format!("ah-runner-{session}-1");
    let new_unit = format!("ah-runner-{session}-2");
    // Every unit of this run, the rollback's included, is stopped by name when
    // the test ends; none is signalled by pid.
    let _units = Units(vec![
        old_unit.clone(),
        new_unit.clone(),
        format!("ah-runner-{session}-3"),
    ]);
    let log = fixture.world.path().join("recorder.log");
    start_in_unit(&fixture.recorder(true), &old_unit, &fixture.repo, &log);
    let running = Running {
        tree: ah_test_process_tree::ProcessTree::new("unit-hosted"),
        successor_manifests: Vec::new(),
    };
    let Started {
        fixture,
        _running,
        native,
        old_pid,
        ..
    } = session_started(fixture, running);
    assert_eq!(
        service_of(old_pid).as_deref(),
        Some(format!("{old_unit}.service").as_str()),
        "the old runner is hosted as its own unit"
    );
    assert!(
        is_below_its_unit(old_pid),
        "vacuity: the old runner made its session cgroup, as one of a real launch does"
    );

    let hooks = Hooks::of(&fixture);
    ask(&fixture, &hooks, &launcher_of_a_build(fixture.world.path())).await;
    wait_for("the runner to answer", PATIENCE, || {
        !fixture.daemon.prepared().is_empty()
    });
    assert_eq!(
        fixture.daemon.prepared(),
        vec![UPGRADE_PREPARED_FENCED],
        "a unit-hosted runner is replaced, not refused: {}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );

    wait_for("the new runner to confirm the resume", PATIENCE, || {
        manifest_json(&fixture.manifest(Some(2))).is_some_and(|m| m["state"] == "resumed")
    });
    let new_pid =
        manifest_json(&fixture.manifest(Some(2))).unwrap()["pid"].as_u64().unwrap() as u32;
    assert_eq!(
        service_of(new_pid).as_deref(),
        Some(format!("{new_unit}.service").as_str()),
        "the new runner is a unit of its own, named for its generation"
    );
    wait_for("the old runner to exit", PATIENCE, || {
        process_ended(old_pid)
    });
    wait_for("the old unit to end", PATIENCE, || !unit_active(&old_unit));
    // The old unit's end stops what was left in its cgroup; the new runner was
    // not there.
    std::thread::sleep(Duration::from_secs(2));
    assert!(
        !process_ended(new_pid),
        "the new runner outlives the old runner's unit"
    );
    assert!(unit_active(&new_unit), "and its own unit is active");
    let launches = agent_launches(&fixture.agent_log());
    assert_eq!(launches.len(), 2, "the agent started twice: {launches:?}");
    let resume = launches[1].iter().position(|a| a == "--resume").expect("--resume");
    assert_eq!(
        launches[1][resume + 1],
        native,
        "it resumes the conversation"
    );
}

/// What the daemon used to send (the build's runtime root, a directory) is
/// refused before the fence: the agent is not quit and no viewer is told the
/// session is being replaced, so a request the successor could never be
/// started from does not end the conversation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_runtime_root_as_the_target_runner_aborts_before_the_agent_is_quit() {
    let Started {
        fixture, _running, ..
    } = start_session(true, "resume-root-target").await;
    let hooks = Hooks::of(&fixture);
    let follower = Follower::attach(&fixture.session_socket).await;
    let root = fixture.world.path().join("runtime-root");
    std::fs::create_dir_all(root.join("bin")).unwrap();
    fixture
        .daemon
        .to_runner
        .send(TaskManagerMessage::PrepareUpgrade(
            ah_core::task_manager_wire::PrepareUpgradePayload::new(
                "/new/claude",
                &root.display().to_string(),
            ),
        ))
        .unwrap();
    hooks.turn_ended().await;
    wait_for("the runner to answer", PATIENCE, || {
        !fixture.daemon.prepared().is_empty()
    });
    assert_eq!(
        fixture.daemon.prepared(),
        vec![ah_core::task_manager_wire::UPGRADE_PREPARED_ABORTED]
    );
    assert!(!follower.was_told_replacing());
    assert!(
        !fixture.agent_log().contains("got:/exit"),
        "the agent was not quit: {}",
        fixture.agent_log()
    );
}

fn set_agent(fixture: &mut Fixture, agent: Agent) {
    std::fs::write(&fixture.mock, agent_script(&fixture.agent_dir, agent)).unwrap();
}

/// Ask the runner to prepare an upgrade towards `runner` and report a turn end.
async fn ask(fixture: &Fixture, hooks: &Hooks, runner: &str) {
    fixture
        .daemon
        .to_runner
        .send(TaskManagerMessage::PrepareUpgrade(
            ah_core::task_manager_wire::PrepareUpgradePayload::new("/new/claude", runner),
        ))
        .unwrap();
    hooks.turn_ended().await;
}

fn signal(pid: u32, signal: i32) {
    // SAFETY: signals the runner this test started.
    unsafe { libc::kill(pid as i32, signal) };
}

/// A Stop (here the SIGTERM a stopped session's runner gets) that reaches the
/// runner after the fence ends the session: the agent's exit is then the
/// session's exit and no new runner is started. Only the exit that the
/// runner's own quit causes is the hand-over. The agent here ignores the quit,
/// so the window stays open until the Stop arrives.
async fn a_stop_after_the_fence_cancels_the_handover(passthrough: bool, name: &str) {
    let Started {
        mut fixture,
        _running,
        old_pid,
        ..
    } = start_session_with(passthrough, name, |f| set_agent(f, Agent::IgnoresExit)).await;
    let hooks = Hooks::of(&fixture);
    let follower = Follower::attach(&fixture.session_socket).await;
    ask(&fixture, &hooks, &launcher_of_a_build(fixture.world.path())).await;
    wait_for("the runner to fence", PATIENCE, || {
        fixture.daemon.prepared().contains(&UPGRADE_PREPARED_FENCED)
    });
    wait_for("the quit to be typed", PATIENCE, || {
        fixture.agent_log().contains("got:/exit")
    });

    signal(old_pid, libc::SIGTERM);
    wait_for("the stopped runner to end", PATIENCE, || {
        process_ended(old_pid)
    });
    // Whatever a hand-over would have started has had time to appear.
    std::thread::sleep(Duration::from_secs(3));
    fixture.log.note(&format!("agent log:\n{}", fixture.agent_log()));
    assert!(
        !fixture.manifest(Some(2)).exists(),
        "a stopped session starts no new runner"
    );
    assert_eq!(agent_launches(&fixture.agent_log()).len(), 1);
    assert!(
        !fixture.runners.join(format!("{SESSION}.handoff.json")).exists(),
        "the hand-off of a cancelled transition is deleted"
    );
    let _ = (&mut fixture, &follower);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_after_the_fence_cancels_the_handover_of_the_headless_runner() {
    a_stop_after_the_fence_cancels_the_handover(true, "stop-passthrough").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_after_the_fence_cancels_the_handover_of_the_native_runner() {
    a_stop_after_the_fence_cancels_the_handover(false, "stop-native").await;
}

/// Text typed at the composer and not sent is not part of the quit: the quit
/// is typed on an emptied line, so the agent sees `/exit` and not
/// `<draft>/exit`, and the draft is typed back after the resume.
async fn unsent_input_is_kept_out_of_the_quit_and_restored(passthrough: bool, name: &str) {
    let draft = "half typed thought";
    let Started {
        mut fixture,
        _running,
        old_pid,
        ..
    } = start_session_with(passthrough, name, |f| set_agent(f, Agent::Composer)).await;
    let hooks = Hooks::of(&fixture);
    let follower = Follower::attach(&fixture.session_socket).await;
    follower.type_bytes(draft.as_bytes()).await;
    wait_for("the composer to hold the draft", PATIENCE, || {
        fixture.agent_log().contains(&format!("composer:{draft}"))
    });
    ask(&fixture, &hooks, &launcher_of_a_build(fixture.world.path())).await;
    wait_for("the agent to be sent the quit", PATIENCE, || {
        fixture
            .agent_log()
            .lines()
            .any(|line| line.starts_with("got:") && line.ends_with("/exit"))
    });
    wait_for("the new runner to confirm the resume", PATIENCE, || {
        manifest_json(&fixture.manifest(Some(2))).is_some_and(|m| m["state"] == "resumed")
    });
    wait_for("the old runner to exit", PATIENCE, || {
        process_ended(old_pid)
    });
    // The paste is typed into the resumed composer a key at a time.
    wait_for("the draft to be typed back", PATIENCE, || {
        fixture
            .agent_log()
            .rsplit("START")
            .next()
            .is_some_and(|after| after.contains(&format!("composer:{draft}")))
    });
    let log = fixture.agent_log();
    fixture.log.note(&format!("agent log:\n{log}"));
    assert!(
        log.lines().any(|line| line == "got:/exit"),
        "the quit reached the agent as a line of its own:\n{log}"
    );
    assert!(
        !log.lines().any(|line| line.starts_with("got:") && line.contains(draft)),
        "the draft was submitted with the quit:\n{log}"
    );
    // The resumed agent's composer holds the draft again.
    let after_resume = log.rsplit("START").next().unwrap_or_default();
    assert!(
        after_resume.contains(&format!("composer:{draft}")),
        "the draft was not typed back after the resume:\n{log}"
    );
    let _ = &mut fixture;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsent_input_is_kept_out_of_the_quit_by_the_headless_runner() {
    unsent_input_is_kept_out_of_the_quit_and_restored(true, "draft-passthrough").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsent_input_is_kept_out_of_the_quit_by_the_native_runner() {
    unsent_input_is_kept_out_of_the_quit_and_restored(false, "draft-native").await;
}

/// A hand-off that cannot be written, after the fence and before the agent is
/// quit, aborts the transition: the fence is released and the daemon told, the
/// agent is not quit, and a later request runs the whole hand-over.
async fn a_handoff_that_cannot_be_written_aborts_and_releases_the_fence(
    passthrough: bool,
    name: &str,
) {
    let Started {
        mut fixture,
        _running,
        old_pid,
        ..
    } = start_session(passthrough, name).await;
    let hooks = Hooks::of(&fixture);
    let follower = Follower::attach(&fixture.session_socket).await;
    // A directory where the hand-off file goes: the write fails.
    let handoff = fixture.runners.join(format!("{SESSION}.handoff.json"));
    std::fs::create_dir(&handoff).unwrap();
    let launcher = launcher_of_a_build(fixture.world.path());
    ask(&fixture, &hooks, &launcher).await;
    wait_for("the runner to fence and then abort", PATIENCE, || {
        fixture.daemon.prepared().len() >= 2
    });
    assert_eq!(
        fixture.daemon.prepared(),
        vec![
            UPGRADE_PREPARED_FENCED,
            ah_core::task_manager_wire::UPGRADE_PREPARED_ABORTED
        ],
        "fenced, then told the transition aborted"
    );
    assert!(follower.was_told_replacing());
    // The followers hold the placeholder from the fence: the abort lifts it.
    wait_for(
        "the follower to be told the fence is lifted",
        PATIENCE,
        || follower.was_told_the_fence_is_lifted(),
    );
    // Neither frame is kept in the backlog: a viewer that attaches after the
    // abort is painted from the screen and is told of no fence.
    let late = Follower::attach(&fixture.session_socket).await;
    wait_for("the late follower's screen", PATIENCE, || {
        !late.output().is_empty()
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !late.was_told_replacing() && !late.was_told_the_fence_is_lifted(),
        "a fence and its abort are not replayed to a later attacher"
    );
    assert!(
        !fixture.agent_log().contains("got:/exit"),
        "the agent is not quit when the hand-over cannot be set up"
    );
    assert!(!process_ended(old_pid), "the session goes on");
    // The headless runner's events reach the stand-in daemon directly; the
    // native runner's go through the daemon client to a daemon of the world,
    // so for it the event is covered by the runner's unit tests
    // (`an_abort_after_the_fence_releases_it_and_a_later_request_runs`).
    if passthrough {
        wait_for(
            "the abort to be recorded with its reason code",
            PATIENCE,
            || fixture.daemon.observed("session.upgrade.aborted", "handoff-write-failed"),
        );
    }

    // The fence was released: a later request runs the transition through.
    std::fs::remove_dir(&handoff).unwrap();
    ask(&fixture, &hooks, &launcher).await;
    wait_for("the second request to fence", PATIENCE, || {
        fixture.daemon.prepared().len() >= 3
    });
    wait_for("the new runner to confirm the resume", PATIENCE, || {
        manifest_json(&fixture.manifest(Some(2))).is_some_and(|m| m["state"] == "resumed")
    });
    wait_for("the old runner to exit", PATIENCE, || {
        process_ended(old_pid)
    });
    let _ = &mut fixture;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handoff_that_cannot_be_written_aborts_the_headless_runner_and_releases_the_fence() {
    a_handoff_that_cannot_be_written_aborts_and_releases_the_fence(true, "handoff-passthrough")
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handoff_that_cannot_be_written_aborts_the_native_runner_and_releases_the_fence() {
    a_handoff_that_cannot_be_written_aborts_and_releases_the_fence(false, "handoff-native").await;
}

/// A hand-over that fails after the agent has gone says why, with a reason
/// code, from either recorder: the new runner ended before it said `resumed`,
/// or could not be started at all.
async fn a_failed_handover_is_recorded_with_a_reason_code(
    passthrough: bool,
    name: &str,
    program: &str,
    code: &str,
) {
    let Started {
        mut fixture,
        _running,
        old_pid,
        ..
    } = start_session(passthrough, name).await;
    let hooks = Hooks::of(&fixture);
    let target = fixture.world.path().join("failing-ah");
    std::fs::write(&target, program).unwrap();
    std::fs::set_permissions(&target, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    ask(&fixture, &hooks, &target.display().to_string()).await;
    if passthrough {
        wait_for("the failure to be recorded", PATIENCE, || {
            fixture.daemon.observed("session.upgrade.failed", code)
        });
    } else {
        // The native runner's events go through the daemon client (covered by
        // `a_failed_native_handover_sends_the_failed_event_and_closes_the_daemon_client`);
        // here the runner says the code in its own log when it exits 75.
        let log = fixture.world.path().join("ah.log");
        wait_for("the runner to log the failure", PATIENCE, || {
            std::fs::read_to_string(&log).is_ok_and(|text| text.contains(&format!("\"{code}\"")))
        });
    }
    wait_for("the old runner to end", PATIENCE, || process_ended(old_pid));
    fixture.log.note(&format!(
        "observations: {:?}",
        fixture.daemon.observations.lock().unwrap()
    ));
    let _ = &mut fixture;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_runner_that_ends_at_once_fails_the_handover_of_the_headless_runner() {
    a_failed_handover_is_recorded_with_a_reason_code(
        true,
        "failed-exit-passthrough",
        "#!/bin/sh\nexit 3\n",
        "successor-exited",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_runner_that_ends_at_once_fails_the_handover_of_the_native_runner() {
    a_failed_handover_is_recorded_with_a_reason_code(
        false,
        "failed-exit-native",
        "#!/bin/sh\nexit 3\n",
        "successor-exited",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_runner_that_cannot_be_started_fails_the_handover_of_the_native_runner() {
    a_failed_handover_is_recorded_with_a_reason_code(
        false,
        "failed-spawn-native",
        "#!/nonexistent/interpreter\n",
        "successor-spawn-failed",
    )
    .await;
}

/// The names, in the runners directory, of what a transition writes for the
/// session and a runner that does not hand over must not leave: the hand-off
/// file and the upgrade state directories.
fn transition_files(fixture: &Fixture) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(&fixture.runners)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.starts_with(&format!("{SESSION}."))
                && (name.ends_with(".upgrade") || name.ends_with(".handoff.json"))
        })
        .collect();
    found.sort();
    found
}

/// A line the screen shows only in part (the agent collapsed a paste into a
/// `[Pasted text` placeholder; here the person types that very text) cannot be
/// read whole, so clearing it could destroy text that was never kept: the
/// transition aborts with `draft-unreadable` before any key is typed, and the
/// text is still in the composer.
async fn an_unreadable_line_aborts_before_any_key_is_typed(passthrough: bool, name: &str) {
    let Started {
        mut fixture,
        _running,
        old_pid,
        ..
    } = start_session_with(passthrough, name, |f| set_agent(f, Agent::Composer)).await;
    let hooks = Hooks::of(&fixture);
    let follower = Follower::attach(&fixture.session_socket).await;
    follower.type_bytes(b"[Pasted text #1 +9 lines] secret").await;
    wait_for("the composer to show the collapsed paste", PATIENCE, || {
        fixture.agent_log().contains("composer:[Pasted text")
    });
    ask(&fixture, &hooks, &launcher_of_a_build(fixture.world.path())).await;
    wait_for("the runner to fence and then abort", PATIENCE, || {
        fixture.daemon.prepared().len() >= 2
    });
    let log = fixture.agent_log();
    assert_eq!(
        fixture.daemon.prepared(),
        vec![
            UPGRADE_PREPARED_FENCED,
            ah_core::task_manager_wire::UPGRADE_PREPARED_ABORTED
        ]
    );
    assert!(
        !log.contains("ctrl-u") && !log.contains("got:"),
        "no key reached the composer after the paste:\n{log}"
    );
    assert!(!process_ended(old_pid), "the session goes on");
    if passthrough {
        wait_for("the reason to be recorded", PATIENCE, || {
            fixture.daemon.observed("session.upgrade.aborted", "draft-unreadable")
        });
    }
    let _ = (&mut fixture, &follower);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_line_aborts_the_headless_runner_before_any_key_is_typed() {
    an_unreadable_line_aborts_before_any_key_is_typed(true, "unreadable-passthrough").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_line_aborts_the_native_runner_before_any_key_is_typed() {
    an_unreadable_line_aborts_before_any_key_is_typed(false, "unreadable-native").await;
}

/// A clear that only removes part of the line leaves text the runner cannot
/// put back as it was: the abort keeps the draft it saved, and deletes the rest
/// of the transition's state.
async fn a_failed_clear_keeps_the_draft_it_cannot_restore(passthrough: bool, name: &str) {
    let draft = "half typed thought";
    let Started {
        mut fixture,
        _running,
        ..
    } = start_session_with(passthrough, name, |f| {
        set_agent(f, Agent::ComposerPartialClear)
    })
    .await;
    let hooks = Hooks::of(&fixture);
    let follower = Follower::attach(&fixture.session_socket).await;
    follower.type_bytes(draft.as_bytes()).await;
    wait_for("the composer to hold the draft", PATIENCE, || {
        fixture.agent_log().contains(&format!("composer:{draft}"))
    });
    ask(&fixture, &hooks, &launcher_of_a_build(fixture.world.path())).await;
    wait_for("the runner to give up on the clear", PATIENCE, || {
        fixture.daemon.prepared().len() >= 2
    });
    assert!(
        !fixture.agent_log().contains("got:"),
        "the quit was never typed"
    );
    let kept = fixture
        .runners
        .join(format!("{SESSION}.1.upgrade"))
        .join("draft")
        .join(format!("{SESSION}.draft"));
    assert_eq!(
        std::fs::read_to_string(&kept).unwrap_or_default(),
        draft,
        "the draft the clear damaged is kept at {}",
        kept.display()
    );
    assert!(
        !fixture.runners.join(format!("{SESSION}.1.upgrade")).join("native").exists(),
        "the rest of the state is deleted"
    );
    assert!(!fixture.runners.join(format!("{SESSION}.handoff.json")).exists());
    let _ = (&mut fixture, &follower);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_clear_keeps_the_draft_it_cannot_restore_in_the_headless_runner() {
    a_failed_clear_keeps_the_draft_it_cannot_restore(true, "partial-passthrough").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_clear_keeps_the_draft_it_cannot_restore_in_the_native_runner() {
    a_failed_clear_keeps_the_draft_it_cannot_restore(false, "partial-native").await;
}

/// An agent that ends on its own while the runner is emptying its input line
/// ends the session: the runner leaves nothing it wrote for the transition.
async fn a_session_that_ends_during_the_stop_leaves_no_hand_off(passthrough: bool, name: &str) {
    let Started {
        mut fixture,
        _running,
        old_pid,
        ..
    } = start_session_with(passthrough, name, |f| {
        set_agent(f, Agent::ComposerExitsOnClear)
    })
    .await;
    let hooks = Hooks::of(&fixture);
    let follower = Follower::attach(&fixture.session_socket).await;
    follower.type_bytes(b"unsent").await;
    wait_for("the composer to hold the text", PATIENCE, || {
        fixture.agent_log().contains("composer:unsent")
    });
    ask(&fixture, &hooks, &launcher_of_a_build(fixture.world.path())).await;
    wait_for("the agent to receive the clear and end", PATIENCE, || {
        fixture.agent_log().contains("ctrl-u")
    });
    wait_for("the runner to end", PATIENCE, || process_ended(old_pid));
    assert_eq!(
        transition_files(&fixture),
        Vec::<String>::new(),
        "the hand-off (it holds the launch environment) and the state are deleted"
    );
    assert!(!fixture.manifest(Some(2)).exists());
    let _ = (&mut fixture, &follower);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_ends_during_the_stop_leaves_no_hand_off_in_the_headless_runner() {
    a_session_that_ends_during_the_stop_leaves_no_hand_off(true, "ends-passthrough").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_ends_during_the_stop_leaves_no_hand_off_in_the_native_runner() {
    a_session_that_ends_during_the_stop_leaves_no_hand_off(false, "ends-native").await;
}

/// A new runner that ends before `resumed` leaves an agent of its own process
/// group behind (it started one); the old runner stops that too.
async fn a_new_runner_that_ends_leaves_no_agent_behind(passthrough: bool, name: &str) {
    let Started {
        mut fixture,
        _running,
        old_pid,
        ..
    } = start_session(passthrough, name).await;
    let hooks = Hooks::of(&fixture);
    let orphan_pid = fixture.world.path().join("orphan.pid");
    let target = fixture.world.path().join("failing-ah");
    std::fs::write(
        &target,
        format!(
            "#!/bin/sh\nsleep 300 &\necho $! > '{}'\nexit 3\n",
            orphan_pid.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&target, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    ask(&fixture, &hooks, &target.display().to_string()).await;
    wait_for("the orphan to be started", PATIENCE, || orphan_pid.exists());
    let orphan: u32 = loop {
        if let Some(pid) = std::fs::read_to_string(&orphan_pid)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            break pid;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    wait_for("the old runner to end", PATIENCE, || process_ended(old_pid));
    wait_for("the new runner's agent to be stopped", PATIENCE, || {
        process_ended(orphan)
    });
    let _ = &mut fixture;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_runner_that_ends_leaves_no_agent_behind_the_headless_runner() {
    a_new_runner_that_ends_leaves_no_agent_behind(true, "orphan-passthrough").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_runner_that_ends_leaves_no_agent_behind_the_native_runner() {
    a_new_runner_that_ends_leaves_no_agent_behind(false, "orphan-native").await;
}

// ---- The rollback (LU-M6 slice 3b) -------------------------------------------

/// The "new" agent executable: it logs its launch, migrates the native session
/// file (what a newer Claude Code may do to a transcript it opens) and exits at
/// once, so the new runner's resume is not confirmed.
fn failing_agent_script(dir: &Path, transcript: &Path) -> String {
    format!(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "2.2.0 (Claude Code)"; exit 0; fi
D='{dir}'
echo "$$" >> "$D/agent.pids"
{{ echo START; for a in "$@"; do echo "arg:$a"; done; }} >> "$D/agent.log"
echo "exe:v2" >> "$D/agent.log"
echo MIGRATED-BY-THE-NEW-EXECUTABLE >> '{transcript}'
exit 3
"#,
        dir = dir.display(),
        transcript = transcript.display()
    )
}

/// A session whose agent is reached through a link (`AH_CLAUDE_BINARY` names
/// the link, as an installed agent's path does) and whose link then moves to a
/// new executable that cannot resume the conversation. Returns the started
/// session, the native session file, and the file the link pointed to.
async fn start_session_behind_a_link(passthrough: bool, name: &str) -> (Started, PathBuf, PathBuf) {
    let started = start_session_with(passthrough, name, |fixture| {
        let first = fixture.world.path().join("claude-v1");
        std::fs::rename(&fixture.mock, &first).unwrap();
        std::os::unix::fs::symlink(&first, &fixture.mock).unwrap();
    })
    .await;
    let transcript = started.transcript.clone();
    let first = started.fixture.world.path().join("claude-v1");
    // The install: the link moves to the new executable.
    let second = started.fixture.world.path().join("claude-v2");
    std::fs::write(
        &second,
        failing_agent_script(&started.fixture.agent_dir, &transcript),
    )
    .unwrap();
    std::fs::set_permissions(&second, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::remove_file(&started.fixture.mock).unwrap();
    std::os::unix::fs::symlink(&second, &started.fixture.mock).unwrap();
    (started, transcript, first)
}

/// The executables the agent was launched as, in order, as its log says.
fn launched_as(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|line| line.strip_prefix("exe:"))
        .map(str::to_string)
        .collect()
}

/// A new executable that cannot resume the conversation leaves the session on
/// the one it had (`upgrade_rollback_to_previous_executable`, OD-11): the new
/// runner stands down without telling anyone the session ended, the old runner
/// restores the native session file the new executable migrated, and a runner
/// of generation +2 resumes the conversation with the **previous** executable
/// (pinned by its canonical path: the link now points to the new one), the
/// same resume argv and no prompt, and reports `session.upgrade.rolled_back`.
async fn upgrade_rollback_to_previous_executable(passthrough: bool, name: &str) {
    let (
        Started {
            mut fixture,
            _running,
            native,
            old_pid,
            ..
        },
        transcript,
        _first,
    ) = start_session_behind_a_link(passthrough, name).await;
    let hooks = Hooks::of(&fixture);
    let follower = Follower::attach(&fixture.session_socket).await;
    let before = std::fs::read_to_string(&transcript).unwrap();

    ask(&fixture, &hooks, &launcher_of_a_build(fixture.world.path())).await;
    wait_for(
        "the rollback runner to confirm the resume",
        PATIENCE,
        || manifest_json(&fixture.manifest(Some(3))).is_some_and(|m| m["state"] == "resumed"),
    );
    wait_for("the old runner to end", PATIENCE, || process_ended(old_pid));
    let log = fixture.agent_log();
    fixture.log.note(&format!("agent log:\n{log}"));

    // The conversation came back on the previous executable, from the native
    // session, with no prompt.
    let launches = agent_launches(&log);
    assert_eq!(
        launches.len(),
        3,
        "first run, the new executable, the rollback: {launches:?}"
    );
    let exes = launched_as(&log);
    assert_eq!(exes[1], "v2", "the new executable ran second: {exes:?}");
    assert!(
        exes[2].ends_with("/claude-v1"),
        "the rollback runs the previous executable by its own path, not the link: {exes:?}"
    );
    for (index, launch) in launches.iter().enumerate().skip(1) {
        let resume = launch.iter().position(|a| a == "--resume").expect("--resume");
        assert_eq!(
            launch[resume + 1],
            native,
            "launch {index} resumes the pinned native session"
        );
        assert!(
            !launch.iter().any(|a| a == PROMPT || a == "--session-id"),
            "{launch:?}"
        );
    }

    // The files the new executable migrated are what they were at the
    // checkpoint.
    assert_eq!(
        std::fs::read_to_string(&transcript).unwrap(),
        before,
        "the native session file is restored"
    );

    // The rollback runner is generation +2 and the session did not end.
    let third = manifest_json(&fixture.manifest(Some(3))).unwrap();
    assert_eq!(third["runner_generation"], 3);
    assert_eq!(third["session_id"], SESSION);
    assert!(
        !follower.saw_exit(),
        "followers are not told the session ended"
    );
    assert!(
        !fixture.daemon.saw_exit_status(),
        "the daemon is told no exit"
    );
    let others = fixture.daemon.other_events.lock().unwrap().clone();
    assert!(
        !others.iter().any(|e| e.contains("Completed")
            || e.contains("Failed")
            || e.contains("Stopped")
            || e.contains("Interrupted")),
        "no terminal status was sent: {others:?}"
    );
    let viewer = Follower::attach(&fixture.session_socket).await;
    wait_for("the rollback runner's screen", PATIENCE, || {
        viewer.output().contains("RESUMED-CONVERSATION")
    });

    // What the transition left is gone: the hand-off, the saved files, the
    // failed runner's manifest. The agent file says what runs (the previous
    // executable) and what a new launch resolves from (the link), so the
    // upgrade stays pending for the session.
    wait_for("the transition's files to be deleted", PATIENCE, || {
        transition_files(&fixture).is_empty() && !fixture.manifest(Some(2)).exists()
    });
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.runners.join(format!("{SESSION}.agent.json"))).unwrap(),
    )
    .unwrap();
    assert!(
        record["executable"].as_str().unwrap().ends_with("/claude-v1"),
        "the agent file records what runs: {record}"
    );
    assert_eq!(
        record["resolution"]["override_value"].as_str().map(PathBuf::from),
        Some(fixture.mock.clone()),
        "and resolves a new launch from the link, not from the pin: {record}"
    );

    // Stop the rollback runner; the recording then holds the failure's end and
    // the rollback, in order, after the fence.
    signal(third["pid"].as_u64().unwrap() as u32, libc::SIGTERM);
    wait_for("the rollback runner to end", PATIENCE, || {
        process_ended(third["pid"].as_u64().unwrap() as u32)
    });
    let events = recording(&fixture.ahr());
    fixture.log.note(&format!("recording: {events:?}"));
    let started = events.iter().position(|e| e == "event:session.upgrade.started").unwrap();
    let rolled_back = events
        .iter()
        .position(|e| e == "event:session.upgrade.rolled_back")
        .expect("the rollback runner records session.upgrade.rolled_back");
    assert!(started < rolled_back, "{events:?}");
    assert!(
        !events.iter().any(|e| e == "event:session.upgrade.completed"),
        "a rollback is no adoption: {events:?}"
    );
    // The headless runner delivers its events on the task manager's socket,
    // which the stand-in daemon reads. The native runner's go through the
    // daemon client, which this world has no daemon for: the same events and
    // the failure of a rollback reach a real aggregator in
    // `a_failed_native_handover_sends_the_failed_event_and_closes_the_daemon_client`,
    // and the rollback runner's own record is the recording asserted above.
    if passthrough {
        wait_for("the daemon to be told", PATIENCE, || {
            fixture.daemon.observed("session.upgrade.failed", "successor-exited")
                && fixture.daemon.observed("session.upgrade.rolled_back", "successor-exited")
        });
    }
    let _ = &mut fixture;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upgrade_rollback_to_previous_executable_of_the_headless_runner() {
    upgrade_rollback_to_previous_executable(true, "rollback-passthrough").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upgrade_rollback_to_previous_executable_of_the_native_runner() {
    upgrade_rollback_to_previous_executable(false, "rollback-native").await;
}

/// A rollback that cannot run the previous executable (it was removed) ends the
/// session `interrupted`, with the native resume command in the runner's report;
/// the native session file is restored all the same, so a person resuming by
/// hand finds it as it was at the checkpoint, and no third agent is started.
async fn a_rollback_that_fails_ends_the_session_interrupted(passthrough: bool, name: &str) {
    let (
        Started {
            mut fixture,
            _running,
            native,
            old_pid,
            ..
        },
        transcript,
        first,
    ) = start_session_behind_a_link(passthrough, name).await;
    let hooks = Hooks::of(&fixture);
    let before = std::fs::read_to_string(&transcript).unwrap();
    // The running agent has its script open; the file is gone for a new launch.
    std::fs::remove_file(&first).unwrap();

    ask(&fixture, &hooks, &launcher_of_a_build(fixture.world.path())).await;
    wait_for("the old runner to end", PATIENCE, || process_ended(old_pid));
    let log_file = fixture.world.path().join("ah.log");
    let text = std::fs::read_to_string(&log_file).unwrap_or_default();
    fixture.log.note(&format!("ah.log:\n{text}"));
    assert!(text.contains("previous-executable-unusable"), "{text}");
    assert!(
        text.contains(&format!("claude --resume {native}")),
        "the report carries the native resume command: {text}"
    );
    // The native runner's events go through a daemon client this world has no
    // daemon for; `a_failed_native_handover_sends_the_failed_event_and_closes_the_daemon_client`
    // asserts them (the failure, the resume command, `interrupted`) against a real
    // aggregator, and the log above carries the same words.
    if passthrough {
        wait_for("the failure to be recorded", PATIENCE, || {
            fixture.daemon.observed(
                "session.upgrade.rollback_failed",
                "previous-executable-unusable",
            )
        });
        assert!(
            fixture.daemon.observed(
                "session.upgrade.rollback_failed",
                &format!("claude --resume {native}")
            ),
            "the event carries the resume command"
        );
        wait_for("the interrupted status", PATIENCE, || {
            fixture
                .daemon
                .other_events
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.contains("Interrupted"))
        });
    }
    assert_eq!(
        std::fs::read_to_string(&transcript).unwrap(),
        before,
        "the session file is restored before the previous executable is looked for"
    );
    assert_eq!(
        agent_launches(&fixture.agent_log()).len(),
        2,
        "no third agent was started: {}",
        fixture.agent_log()
    );
    assert!(
        !fixture.manifest(Some(3)).exists(),
        "no rollback runner was started"
    );
    let _ = &mut fixture;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rollback_that_fails_ends_the_headless_session_interrupted() {
    a_rollback_that_fails_ends_the_session_interrupted(true, "rollback-fails-passthrough").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rollback_that_fails_ends_the_native_session_interrupted() {
    a_rollback_that_fails_ends_the_session_interrupted(false, "rollback-fails-native").await;
}

/// The activity observations the recording holds, as `(name, payload)`:
/// what the runners wrote to the `.ahr`, including what they send nowhere
/// else (the ledger's projections and its rebuild report).
fn recorded_observations(fixture: &Fixture) -> Vec<(String, serde_json::Value)> {
    let mut out = Vec::new();
    let Ok(mut reader) = ah_recorder::AhrReader::new(fixture.ahr()) else {
        return out;
    };
    // The runners are still writing: a block not yet written whole ends the
    // read, and what came before it stands.
    let mut events = Vec::new();
    while let Ok(Some(block)) = reader.read_next_block() {
        events.extend(block);
    }
    for event in events {
        let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event else {
            continue;
        };
        let Ok(ah_rest_api_contract::SessionEvent::SessionActivityObservation(observed)) =
            serde_json::from_slice(&payload)
        else {
            continue;
        };
        out.push((
            String::from_utf8_lossy(&observed.name).into_owned(),
            serde_json::from_slice(&observed.payload).unwrap_or(serde_json::Value::Null),
        ));
    }
    out
}

/// The `session.activity.state` payloads the runners published, in order,
/// as their recording holds them. Both recorders record every state they
/// publish, and the stand-in daemon is not sent the native recorder's.
fn published_states(fixture: &Fixture) -> Vec<serde_json::Value> {
    recorded_observations(fixture)
        .into_iter()
        .filter(|(name, _)| name == ah_agent_activity::STATE_EVENT)
        .map(|(_, payload)| payload)
        .collect()
}

/// Whether a published state reads the ledger's classes as known
/// (`specs/Session-Activity-States.md` T0): `sub_agents` is not among the
/// classes it names unobservable.
fn ledger_classes_known(state: &serde_json::Value) -> bool {
    state["unobservable"]
        .as_array()
        .is_some_and(|classes| !classes.iter().any(|class| class == "sub_agents"))
}

/// Claude Code's side of a session the stand-in agent runs, written as Claude
/// Code writes it: the live-session registry entry of the agent's process
/// (`<config dir>/sessions/<pid>.json`, rewritten by a resumed process) and
/// the session's transcript in the project directory of the agent's working
/// directory (the repository: the launch works in place), with the lines
/// `ClaudeTranscript` renders, each carrying the session id, the working
/// directory, a `uuid` chain and its own time. The recorder's session
/// watcher attributes the transcript to the agent through the registry and
/// feeds the lines to the runner's task ledger.
struct ClaudeSide {
    config: PathBuf,
    transcript: PathBuf,
    session_id: String,
    cwd: String,
    parent: Option<String>,
}

impl ClaudeSide {
    /// The session `session_id` of the agent, in the config directory and
    /// working directory the agent itself reported (`config:` and `pwd:` in
    /// its log), as Claude Code would use them.
    fn new(fixture: &Fixture, session_id: &str) -> Self {
        let log = fixture.agent_log();
        let reported = |key: &str| {
            log.lines()
                .find_map(|line| line.strip_prefix(key))
                .map(PathBuf::from)
                .unwrap_or_else(|| panic!("the agent reports its {key} in its log"))
        };
        let config = reported("config:");
        let cwd = reported("pwd:");
        let project = config
            .join("projects")
            .join(ah_agents::claude_code::session_store::claude_project_dir_for_cwd(&cwd));
        std::fs::create_dir_all(&project).unwrap();
        Self {
            config,
            transcript: project.join(format!("{session_id}.jsonl")),
            session_id: session_id.to_string(),
            cwd: cwd.display().to_string(),
            parent: None,
        }
    }

    /// Registers the stand-in agent's latest process as running the session.
    fn register_latest_agent(&self, fixture: &Fixture) {
        let pids = std::fs::read_to_string(fixture.agent_dir.join("agent.pids")).unwrap();
        let pid = pids.lines().last().expect("the agent wrote its pid").trim();
        let sessions = self.config.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(
            sessions.join(format!("{pid}.json")),
            format!(r#"{{"pid":{pid},"sessionId":"{}"}}"#, self.session_id),
        )
        .unwrap();
    }

    fn append(&mut self, entry: ah_scenario_format::session_state::TranscriptEntry) {
        use std::io::Write as _;
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.transcript)
            .unwrap();
        for mut line in ah_scenario_format::session_state::ClaudeTranscript::default()
            .lines(&entry, None, now_ms)
        {
            let uuid = uuid::Uuid::new_v4().to_string();
            line["sessionId"] = self.session_id.clone().into();
            line["cwd"] = self.cwd.clone().into();
            line["uuid"] = uuid.clone().into();
            line["parentUuid"] = self.parent.replace(uuid).into();
            writeln!(file, "{line}").unwrap();
        }
    }
}

/// Decision 2 (operator, 2026-11-13): after a live-upgrade runner
/// replacement, the new runner's task ledger knows its classes, as the old
/// runner's did, instead of reading them unobservable until it follows the
/// transcript again (`specs/Session-Activity-States.md` T0). The old runner
/// follows the agent's transcript (it appeared after the launch), so its
/// published state reads the classes as known; the resumed agent continues
/// that same transcript, which predates the new runner's launch.
async fn a_resumed_runner_knows_its_ledgers_classes(passthrough: bool, name: &str) {
    // The session's start has the agent write its prompt into its
    // transcript and waits until the old runner's watcher follows it.
    let Started {
        mut fixture,
        _running,
        native,
        transcript: _,
        old_pid,
    } = start_session(passthrough, name).await;
    let hooks = Hooks::of(&fixture);
    use ah_scenario_format::session_state::TranscriptEntry;

    // The agent registers its session and writes its first prompt, after the
    // launch: the old runner's watcher takes the transcript as its agent's
    // and follows it, so its state reads the classes as known once a turn
    // has ended.
    let mut claude = ClaudeSide::new(&fixture, &native);
    claude.register_latest_agent(&fixture);
    claude.append(TranscriptEntry::UserPrompt {
        origin: "human".into(),
    });
    hooks.turn_ended().await;
    let deadline = Instant::now() + PATIENCE;
    while !published_states(&fixture).iter().any(ledger_classes_known) {
        if Instant::now() >= deadline {
            let log =
                std::fs::read_to_string(fixture.world.path().join("ah.log")).unwrap_or_default();
            let watcher: Vec<&str> = log
                .lines()
                .filter(|line| {
                    [
                        "native",
                        "watcher",
                        "transcript",
                        "lease",
                        "attribut",
                        "ledger",
                    ]
                    .iter()
                    .any(|needle| line.contains(needle))
                })
                .collect();
            panic!(
                "the old runner's ledger never knew its classes; states: {:?}; transcript {}; \
                 registry {:?}; agent log:\n{}\nwatcher log:\n{}",
                published_states(&fixture),
                claude.transcript.display(),
                std::fs::read_dir(claude.config.join("sessions"))
                    .map(|dir| dir.flatten().map(|e| e.path()).collect::<Vec<_>>()),
                fixture.agent_log(),
                watcher.join("\n")
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    fixture
        .daemon
        .to_runner
        .send(TaskManagerMessage::PrepareUpgrade(
            ah_core::task_manager_wire::PrepareUpgradePayload::new(
                "/new/claude",
                &launcher_of_a_build(fixture.world.path()),
            ),
        ))
        .unwrap();
    // The checkpoint is taken at a turn's end after the request, as in
    // `stops_and_resumes`.
    hooks.turn_ended().await;
    wait_for("the runner to fence", PATIENCE, || {
        fixture.daemon.prepared().contains(&UPGRADE_PREPARED_FENCED)
    });
    wait_for("the new runner to confirm the resume", PATIENCE, || {
        manifest_json(&fixture.manifest(Some(2))).is_some_and(|m| m["state"] == "resumed")
    });
    wait_for("the old runner to exit", PATIENCE, || {
        process_ended(old_pid)
    });
    let before = published_states(&fixture).len();

    // The resumed agent registers the session it continues and writes its
    // transcript again, as Claude Code does on its next record, and its turn
    // ends.
    claude.register_latest_agent(&fixture);
    claude.append(TranscriptEntry::UserPrompt {
        origin: "human".into(),
    });
    let path = std::fs::read_to_string(fixture.agent_dir.join("ipc.txt")).unwrap();
    ah_recorder::ipc::IpcClient::new(PathBuf::from(path))
        .notify_activity(true)
        .await
        .expect("report the turn end to the new runner");

    // The new runner publishes a state, and within the time the old runner
    // took to know its classes, one that knows them.
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if published_states(&fixture)[before..].iter().any(ledger_classes_known) {
            // The new runner rebuilt its ledger from what the old one
            // recorded (Session-Activity-States.md T10): the recording holds
            // the old runner's projection of the prompt line, and the new
            // runner's report of the rebuild counts it.
            // The new runner's projection of its agent's prompt may be written
            // just after the state that knows its classes.
            let new_runners_projection = |recorded: &[(String, serde_json::Value)]| {
                recorded
                    .iter()
                    .skip_while(|(name, _)| name != ah_agent_activity::LEDGER_REBUILT_EVENT)
                    .any(|(name, _)| name == ah_agent_activity::LEDGER_LINE_EVENT)
            };
            let wait_until = Instant::now() + Duration::from_secs(30);
            while !new_runners_projection(&recorded_observations(&fixture))
                && Instant::now() < wait_until
            {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let recorded = recorded_observations(&fixture);
            let rebuilt: Vec<_> = recorded
                .iter()
                .filter(|(name, _)| name == ah_agent_activity::LEDGER_REBUILT_EVENT)
                .collect();
            assert!(
                matches!(rebuilt.as_slice(), [(_, report)] if report["projections"].as_u64() >= Some(1)),
                "the new runner rebuilt its ledger once, from the old runner's projections: \
                 {rebuilt:?}"
            );
            // Both runners record projections: the old one's before the
            // rebuild report, the new one's (its resumed agent's prompt) after.
            let report_at = recorded
                .iter()
                .position(|(name, _)| name == ah_agent_activity::LEDGER_REBUILT_EVENT)
                .expect("the report");
            let projections = |part: &[(String, serde_json::Value)]| {
                part.iter()
                    .filter(|(name, _)| name == ah_agent_activity::LEDGER_LINE_EVENT)
                    .count()
            };
            assert!(
                projections(&recorded[..report_at]) >= 1,
                "the old runner's: {recorded:?}"
            );
            assert!(
                projections(&recorded[report_at..]) >= 1,
                "the new runner's: {recorded:?}"
            );
            // They are the recording's only: the daemon is sent neither.
            for name in [
                ah_agent_activity::LEDGER_LINE_EVENT,
                ah_agent_activity::LEDGER_REBUILT_EVENT,
            ] {
                assert!(
                    !fixture.daemon.observed(name, ""),
                    "the daemon was sent {name}"
                );
            }
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let after = published_states(&fixture)[before..].to_vec();
    fixture.log.note(&format!("the new runner's states: {after:?}"));
    let _ = &mut fixture;
    panic!("the new runner's ledger never knew its classes: {after:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_resumed_headless_runner_knows_its_ledgers_classes() {
    a_resumed_runner_knows_its_ledgers_classes(true, "ledger-after-resume-passthrough").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_resumed_native_runner_knows_its_ledgers_classes() {
    a_resumed_runner_knows_its_ledgers_classes(false, "ledger-after-resume-native").await;
}
