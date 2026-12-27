// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A snapshot hook that was asked for a snapshot and takes none reports the
//! reason to the session's recorder, which keeps it as a warning in the
//! session's log (`specs/ah-agent-record.md` § 8). The tests hold for any reason
//! and any exit status of the sandboxed hook.
//!
//! No test here needs ZFS: each names the provider where it cannot work, a
//! directory whose snapshots daemon does not exist. The cells that need a
//! dataset the session may snapshot are in `fs_snapshot_leak_zfs.rs`.
//!
//! The daemon's copy of the log is read from the `events.ahr` that the daemon's
//! real aggregator writes in this process; the recorder is a process of its own.
//!
//! What is not real: the agent. A stand-in pinned through `AH_CLAUDE_BINARY`
//! runs the `PostToolUse` hooks the launch installed, exactly as written, three
//! times. The launcher, the Linux sandbox, the recorder and `ah agent fs
//! snapshot` are real.

#![cfg(target_os = "linux")]

#[path = "common/daemon_stand_in.rs"]
mod daemon_stand_in;
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/raw_recorder.rs"]
mod raw_recorder;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput as _;
use ah_rest_api_contract::{SessionEvent, SessionLogLevel};
use private_daemon::PrivateDaemon;
use raw_recorder::{Answer, RawRecorder};

const AH: &str = env!("CARGO_BIN_EXE_ah");
const LAUNCH_WITHIN: Duration = Duration::from_secs(150);
/// How the session's log words a snapshot that was not taken.
const FAILED: &str = "filesystem snapshot failed:";
/// What this test process may have inherited from a session it runs in, or
/// from its host, and no command under test may see.
const INHERITED: &[&str] = &[
    "TMUX",
    "container",
    "AH_AGENT_SANDBOX",
    "AH_CONTINUOUS_SNAPSHOTS",
    "AH_DETACH_AGENTS",
    "AH_FS_SNAPSHOTS",
    "AH_RECORDER_IPC_SOCKET",
    "AH_RECORDINGS_DIR_OVERRIDE",
    "AH_RECORD_OUT_FILE",
    "AH_SESSION_ID",
    "AH_SESSION_TOKEN",
    "AH_DAEMON_SESSION_URL",
    "AH_SNAPSHOT_PROVIDER",
    "AH_BRANCH_EXEC_PATH",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY_FILE",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "AH_CLAUDE_CREDENTIALS_JSON_FILE",
];

/// What a recorder this process runs in may have set for the programs it
/// records, and a recorder under test must not take for its own.
const RECORDER_ROUTES: &[&str] = &[
    "AH_TASK_MANAGER_DIRECT_SOCKET",
    "AH_RECORD_LLM_PROXY",
    "AH_RECORD_LLM_ROUTE_RESOLVED",
    "AH_REQUEST_CAPTURE",
    "AH_REQUEST_CAPTURE_ACTIVE",
];

/// Directories of one test, the workspace outside `/tmp`, which the sandbox
/// replaces with one of its own.
struct Fixture {
    daemon: PrivateDaemon,
    workspace: PathBuf,
    dir: tempfile::TempDir,
    /// Short, so that sockets below it fit `SUN_LEN`.
    _namespace: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let namespace = tempfile::Builder::new()
            .prefix("ah-snapfail-")
            .tempdir_in("/tmp")
            .expect("the namespace directory");
        let dir = tempfile::Builder::new()
            .prefix("snapfail-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("the fixture directory");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(workspace.join(".records")).expect("the workspace");
        // A launch over a directory that is no repository may never reach the
        // local sandbox.
        git(&workspace, &["init", "-q", "-b", "main"]);
        git(&workspace, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let daemon = PrivateDaemon::new(namespace.path());
        for home in ["h", "xdg-config", "xdg-data", "xdg-cache", "snapshots"] {
            std::fs::create_dir_all(daemon.home().join(home)).expect("a home directory");
        }
        Self {
            daemon,
            workspace,
            dir,
            _namespace: namespace,
        }
    }

    /// `ah` in this fixture's own state, with a snapshots daemon socket that
    /// does not exist.
    fn ah(&self) -> Command {
        self.command(AH)
    }

    /// `program` with the environment of [`Self::ah`].
    fn command(&self, program: &str) -> Command {
        let home = self.daemon.home();
        let mut command = Command::new(program);
        self.daemon.configure(&mut command);
        command
            .env("HOME", home.join("h"))
            .env("XDG_CONFIG_HOME", home.join("xdg-config"))
            .env("XDG_DATA_HOME", home.join("xdg-data"))
            .env("XDG_CACHE_HOME", home.join("xdg-cache"))
            .env("AH_LOG_FILE", self.dir.path().join("ah.log"))
            .env(
                "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
                home.join("snapshots/no-daemon.sock"),
            )
            .current_dir(&self.workspace);
        for name in INHERITED {
            command.env_remove(name);
        }
        command
    }

    /// The snapshot hook's command, as a process of the session's sandbox runs
    /// it, reporting to `recorder`.
    fn sandboxed_snapshot(&self, args: &[&str], recorder: &RawRecorder) -> Output {
        self.ah()
            .env(ah_local_db::daemon_db_key::AGENT_SANDBOX_ENV, "1")
            .args(["agent", "fs", "snapshot"])
            .args(args)
            .arg("--recorder-socket")
            .arg(recorder.socket())
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run ah agent fs snapshot")
    }

    fn recorder(&self, answer: Answer) -> RawRecorder {
        RawRecorder::start(self.daemon.home().join("recorder.sock"), answer)
    }

    /// Run a recorded `ah claude` in place with the stand-in agent and `args`.
    fn launch(&self, args: &[&str]) -> Launch {
        let recording = self.dir.path().join("session.ahr");
        let (stdout, stderr) = (
            self.dir.path().join("launch.stdout"),
            self.dir.path().join("launch.stderr"),
        );
        let mut launch = self
            .ah()
            .env("AH_CLAUDE_BINARY", write_stand_in(&self.workspace))
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_RECORD_OUT_FILE", &recording)
            .args(["claude", "--non-interactive", "--no-viewer"])
            .args(["--working-copy", "in-place"])
            .args(args)
            .arg("--cwd")
            .arg(&self.workspace)
            .arg("edit some files")
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout).expect("stdout"))
            .stderr(std::fs::File::create(&stderr).expect("stderr"))
            .spawn()
            .expect("spawn ah claude");
        let deadline = Instant::now() + LAUNCH_WITHIN;
        let status = loop {
            if let Some(status) = launch.try_wait().expect("poll the launch") {
                break status;
            }
            if Instant::now() > deadline {
                let _ = launch.kill();
                let _ = launch.wait();
                panic!("the launch did not finish\n{}", self.logs(&stdout, &stderr));
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let logs = self.logs(&stdout, &stderr);
        assert!(status.success(), "the launch failed ({status})\n{logs}");
        let hooks = std::fs::read_to_string(self.workspace.join(".records/hooks.json"))
            .unwrap_or_else(|error| panic!("the stand-in agent never ran: {error}\n{logs}"));
        let hooks: Vec<String> = serde_json::from_str(&hooks).expect("the hooks it was given");
        let sandboxed = std::fs::read_to_string(self.workspace.join(".records/sandboxed"))
            .expect("what the stand-in saw of its sandbox");
        assert_eq!(
            sandboxed == "1",
            !args.contains(&"--no-sandbox"),
            "the agent ran on the wrong side of the sandbox\n{logs}"
        );
        let events = ah_recorder::llm_traffic::session_events_from_ahr(&recording)
            .unwrap_or_else(|error| panic!("read the recording: {error}\n{logs}"));
        Launch {
            snapshot_hooks: hooks
                .into_iter()
                .filter(|hook| hook.contains("--fs-snapshots"))
                .collect(),
            not_taken: not_taken(&events),
            logs,
        }
    }

    fn logs(&self, stdout: &Path, stderr: &Path) -> String {
        let mut text = String::new();
        for path in [stdout, stderr, &self.dir.path().join("ah.log")] {
            let content = std::fs::read(path).unwrap_or_default();
            let content = String::from_utf8_lossy(&content);
            let lines: Vec<&str> = content.lines().collect();
            text.push_str(&format!(
                "== {} ==\n{}\n",
                path.display(),
                lines[lines.len().saturating_sub(60)..].join("\n")
            ));
        }
        text
    }
}

/// The entries of `events` about snapshots that were not taken.
fn not_taken(events: &[SessionEvent]) -> Vec<(SessionLogLevel, String)> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Log(log) => {
                let message = String::from_utf8_lossy(&log.message).into_owned();
                message.contains(FAILED).then_some((log.level.clone(), message))
            }
            _ => None,
        })
        .collect()
}

/// `git` in `workspace`, without this host's configuration and hooks.
fn git(workspace: &Path, args: &[&str]) {
    let out = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=Fixture"])
        .args(["-c", "user.email=fixture@test.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .current_dir(workspace)
        .reliable_output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// What a finished launch left.
struct Launch {
    /// The hooks that take a snapshot, as the agent was given them.
    snapshot_hooks: Vec<String>,
    /// The session log's entries about snapshots that were not taken.
    not_taken: Vec<(SessionLogLevel, String)>,
    logs: String,
}

/// The stand-in `claude`, in the workspace, which the sandbox shows it. It
/// writes the `PostToolUse` commands it was given to `.records/hooks.json`
/// and runs each of them three times.
fn write_stand_in(workspace: &Path) -> PathBuf {
    let python = which::which("python3").expect("python3 runs the stand-in agent");
    let script = workspace.join(".records/claude.py");
    std::fs::write(
        &script,
        r#"import json, os, subprocess, sys
argv = sys.argv[1:]
if argv[:1] == ["--version"]:
    print("1.2.3 (Claude Code)")
    sys.exit(0)
settings = {}
if "--settings" in argv:
    value = argv[argv.index("--settings") + 1]
    if value.lstrip().startswith("{"):
        settings = json.loads(value)
    else:
        with open(value) as handle:
            settings = json.load(handle)
path = os.path.join(os.environ.get("HOME", ""), ".claude", "settings.json")
if "hooks" not in settings and os.path.exists(path):
    with open(path) as handle:
        settings = json.load(handle)
commands = [hook["command"] for group in settings.get("hooks", {}).get("PostToolUse", [])
            for hook in group.get("hooks", [])]
payload = json.dumps({"hook_event_name": "PostToolUse", "tool_name": "Bash",
                      "tool_input": {"command": "true"}})
for _ in range(3):
    for command in commands:
        subprocess.run(["/bin/sh", "-c", command], input=payload, text=True,
                       stdout=subprocess.DEVNULL)
records = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(records, "sandboxed"), "w") as handle:
    handle.write(os.environ.get("AH_AGENT_SANDBOX", ""))
with open(os.path.join(records, "hooks.json"), "w") as handle:
    json.dump(commands, handle)
"#,
    )
    .expect("write the stand-in");
    let program = workspace.join(".records/claude");
    ah_test_process_tree::write_executable(
        &program,
        format!(
            "#!/bin/sh\nunset LD_PRELOAD\nexec {} {} \"$@\"\n",
            shell_words::quote(&python.to_string_lossy()),
            shell_words::quote(&script.to_string_lossy()),
        ),
    )
    .expect("write the stand-in's front end");
    program
}

/// The hook of an opted-in session reports, with a reason, that it took no
/// snapshot.
#[test]
fn a_snapshot_the_hook_could_not_take_is_reported_to_the_recorder() {
    let fixture = Fixture::new();
    let recorder = fixture.recorder(Answer::Success);
    let out = fixture.sandboxed_snapshot(&["--fs-snapshots", "zfs"], &recorder);
    let requests = recorder.requests();
    let [reason]: [String; 1] = recorder.failures().try_into().unwrap_or_else(|other| {
        panic!(
            "one report of the failure, got {other:?} in {requests:?}\n{}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    assert_eq!(requests.len(), 1, "and nothing else: {requests:?}");
    assert!(
        !reason.is_empty() && !reason.contains(char::is_control),
        "{reason:?}"
    );
}

/// Control: a command nobody asked for a snapshot reports nothing.
#[test]
fn a_hook_that_did_not_opt_in_reports_nothing() {
    let fixture = Fixture::new();
    let recorder = fixture.recorder(Answer::Success);
    for args in [&["--fs-snapshots", "disable"][..], &[][..]] {
        let out = fixture.sandboxed_snapshot(args, &recorder);
        assert!(out.status.success(), "{args:?}: {}", out.status);
    }
    assert_eq!(recorder.requests(), vec![]);
}

/// A recorder that predates the report closes the connection. The hook ends as
/// it does with one that answers, and does not claim a snapshot was taken.
#[test]
fn a_recorder_that_does_not_know_the_report_changes_nothing_for_the_hook() {
    let snapshot = |answer| {
        let fixture = Fixture::new();
        let recorder = fixture.recorder(answer);
        let out = fixture.sandboxed_snapshot(&["--fs-snapshots", "zfs"], &recorder);
        (out.status.code(), recorder.requests())
    };
    let (answered, _) = snapshot(Answer::Success);
    let (unanswered, requests) = snapshot(Answer::Close);
    assert_eq!(unanswered, answered, "the exit status");
    assert_eq!(requests.len(), 1, "one report, not repeated: {requests:?}");
    assert_eq!(requests[0].0, raw_recorder::SNAPSHOT_FAILED);
}

/// Control: a hook whose working directory is gone cannot say what it would
/// have taken a snapshot of, and reports nothing.
#[test]
fn a_hook_whose_directory_is_gone_reports_nothing() {
    let fixture = Fixture::new();
    let recorder = fixture.recorder(Answer::Success);
    let gone = fixture.workspace.join("gone");
    std::fs::create_dir(&gone).expect("the hook's directory");
    let out = fixture
        .command("sh")
        .env(ah_local_db::daemon_db_key::AGENT_SANDBOX_ENV, "1")
        .args(["-c", r#"cd gone && rmdir ../gone && exec "$0" "$@""#, AH])
        .args(["agent", "fs", "snapshot", "--fs-snapshots", "zfs"])
        .arg("--recorder-socket")
        .arg(recorder.socket())
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run the hook");
    assert!(!gone.exists(), "the directory was still there");
    assert!(
        out.status.success(),
        "{}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(recorder.requests(), vec![], "{}", out.status);
}

/// Whatever stopped the hooks of `launch`, the session's log says so, and says
/// each reason once, however many tool calls went without a snapshot.
fn assert_logged_once(launch: &Launch) {
    assert_eq!(launch.snapshot_hooks.len(), 1, "{}", launch.logs);
    assert!(
        !launch.not_taken.is_empty(),
        "the failed hooks left no log entry\n{}",
        launch.logs
    );
    let mut reasons = std::collections::HashSet::new();
    for (level, message) in &launch.not_taken {
        assert_eq!(*level, SessionLogLevel::Warn, "{message}");
        assert!(
            reasons.insert(message),
            "logged twice: {:?}",
            launch.not_taken
        );
    }
}

/// The hooks of a recorded launch in the Linux sandbox.
#[test]
fn a_sandboxed_launch_without_snapshots_says_so_in_its_log() {
    assert_logged_once(&Fixture::new().launch(&["--fs-snapshots", "zfs"]));
}

/// The hooks of a recorded launch outside it.
#[test]
fn an_unsandboxed_launch_without_snapshots_says_so_in_its_log() {
    assert_logged_once(&Fixture::new().launch(&["--fs-snapshots", "zfs", "--no-sandbox"]));
}

/// Control: a launch that did not opt in says nothing.
#[test]
fn a_launch_that_did_not_opt_in_says_nothing_about_snapshots() {
    let launch = Fixture::new().launch(&[]);
    assert_eq!(launch.snapshot_hooks, Vec::<String>::new());
    assert_eq!(launch.not_taken, vec![]);
}

/// A recorder's session, with a hook that fails three times, and what the
/// daemon has of it: `events.ahr`, which only the daemon's aggregator writes,
/// from what the recorder sends it. The hook finds the recorder through its
/// environment.
async fn assert_the_daemon_has_the_warning(passthrough: bool) {
    // Not a `Fixture`: its `PrivateDaemon` stops the process its pid file
    // names, and the aggregator's pid file names this one.
    let dir = tempfile::Builder::new()
        .prefix("ah-snapfail-")
        .tempdir_in("/tmp")
        .expect("the test's directory");
    let home = dir.path().join("d");
    let (_services, _url, task_manager, pid_file, control) = daemon_stand_in::services(&home).await;
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).expect("the workspace");
    git(&workspace, &["init", "-q", "-b", "main"]);
    git(&workspace, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let recording = home.join("recordings/snapfail/recording.ahr");
    std::fs::create_dir_all(recording.parent().expect("a parent")).expect("recordings");

    let mut command = Command::new(AH);
    for name in INHERITED
        .iter()
        .chain(private_daemon::INHERITED_DAEMON_ENDPOINTS)
        .chain(RECORDER_ROUTES)
    {
        command.env_remove(name);
    }
    ah_test_private_daemon::apply_env(
        &mut command,
        &[ah_test_private_daemon::no_managed_config(&home)],
    );
    command
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_DATA_HOME", dir.path().join("xdg-data"))
        .env("XDG_CACHE_HOME", dir.path().join("xdg-cache"))
        .env("XDG_STATE_HOME", dir.path().join("xdg-state"))
        .env("CODEX_HOME", dir.path().join("codex"))
        .env("AH_HOME", &home)
        .env("AH_SOCKET_DIR", daemon_stand_in::socket_dir(&home))
        .env("AH_DAEMON_PID_FILE", pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", control)
        .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", home.join("none.sock"))
        .args(["agent", "record", "--agent-software", "codex", "--headless"]);
    if passthrough {
        command.arg("--passthrough").arg("--session-socket").arg(home.join("view.sock"));
    }
    command
        .args(["--session-id", "snapfail"])
        .arg("--task-manager-socket")
        .arg(task_manager)
        .arg("--out-file")
        .arg(&recording)
        .args(["--", "sh", "-c"])
        .arg(
            r#"for call in 1 2 3; do
                 AH_AGENT_SANDBOX=1 "$0" agent fs snapshot --fs-snapshots zfs
               done; exit 0"#,
        )
        .arg(AH)
        .current_dir(&workspace)
        .stdin(Stdio::null());
    let mut command = tokio::process::Command::from(command);
    let out = tokio::time::timeout(LAUNCH_WITHIN, command.kill_on_drop(true).output())
        .await
        .expect("the recorder ends with its command")
        .expect("run the recorder");
    let logs = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "the recorder failed ({})\n{logs}",
        out.status
    );

    // The aggregator may still be writing when the recorder has ended.
    let deadline = Instant::now() + Duration::from_secs(20);
    let at_daemon = loop {
        let copy = recording.with_file_name("events.ahr");
        let seen = ah_rest_server::ahr_events::reconstruct_session_events(&copy)
            .map(|events| not_taken(&events))
            .unwrap_or_default();
        if !seen.is_empty() || Instant::now() > deadline {
            break seen;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(
        !at_daemon.is_empty(),
        "the daemon's copy has no entry about the failed hooks\n{logs}"
    );
    let recorded = ah_recorder::llm_traffic::session_events_from_ahr(&recording)
        .unwrap_or_else(|error| panic!("read the recording: {error}\n{logs}"));
    assert_eq!(at_daemon, not_taken(&recorded), "the recording's entries");
    assert!(
        at_daemon.iter().all(|(level, _)| *level == SessionLogLevel::Warn),
        "{at_daemon:?}"
    );
}

/// The recorder of a session with a screen of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_has_the_warning_of_the_screen_recorder() {
    assert_the_daemon_has_the_warning(false).await;
}

/// The recorder that passes the agent's terminal through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_has_the_warning_of_the_passthrough_recorder() {
    assert_the_daemon_has_the_warning(true).await;
}
