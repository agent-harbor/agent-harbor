// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A recorded **foreground** direct launch (`ah claude ...` without
//! `--detach`) assembles its session report and publishes `session.finished`,
//! exactly as a detached launch does (`specs/CLI/session.md` § `ah session
//! report`, `specs/CLI/direct-launchers.md`; issue
//! `2026-10-31-a-foreground-direct-launch-has-no-session-report-and-no-session-finished`).
//!
//! ## What runs
//!
//! The real `ah` binary, in an isolated `AH_HOME` with its own local daemon
//! (started by the launch itself, as in production), launching `claude` in the
//! shape the issue was filed against: `--no-sandbox --working-copy in-place
//! --fs-snapshots disable --home-isolation host -- -p <prompt>`. The `claude`
//! it runs is a stand-in shell script named by `AH_CLAUDE_BINARY`, because what
//! is under test is what Agent Harbor does around the agent's exit, and the
//! exit has to be chosen by the test: it notes the session id the launch hands
//! it, prints a line, and exits with the status the test asked for (or waits
//! to be signalled). It is given a placeholder key and a dead-end base URL and
//! proxy, so nothing can reach a provider. Nothing in Agent Harbor is mocked.
//!
//! The result is read the way a caller reads it: the report file in the store,
//! `ah session report <id>`, and `ah agent notifications --session <id>` for the
//! `session.finished` event.
//!
//! @tag ah-cli
//! @tag e2e
//! @tag agent-notification-channel
//! @spec specs/CLI/session.md
//! @spec specs/CLI/direct-launchers.md

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use launcher_commands_e2e::{private_daemon, resolve_ah_bin};

/// How long any one invocation may take. A launch starts the fixture's daemon
/// cold, which on a loaded host is most of a minute for a debug build.
const INVOCATION_BUDGET: Duration = Duration::from_secs(240);

/// The prompt every launch passes to the stand-in after `-p`.
const PROMPT: &str = "foreground report probe";

/// What the stand-in prints, so a launch that ran it is told apart from one
/// refused before it.
const AGENT_ANSWER: &str = "FOREGROUND-REPORT-PROBE-7c41";

/// A successful foreground launch: its report reads `finished` /
/// `succeeded`, `ah session report <id>` answers with that outcome, and one
/// `session.finished` naming it is on the session's queue.
///
/// Fails before the fix: the launch assembles no report at all, and
/// `ah session report <id>` says that "either the id is wrong or the run was
/// started by another installation".
///
/// @tag ah-cli
/// @tag e2e
/// @spec specs/CLI/session.md
#[test]
fn a_successful_foreground_launch_assembles_its_report_and_publishes_session_finished() {
    let fixture = Fixture::new("a_successful_foreground_launch_assembles_its_report_and_publishes");
    let launched = fixture.launch(Ending::Exit(0));
    assert!(
        launched.status.success(),
        "the stand-in exited 0, so the launch succeeds:\n{}",
        fixture.describe(&launched)
    );
    let session_id = fixture.launched_session_id(&launched);
    fixture.assert_settled(&session_id, "succeeded");
}

/// The failing twin of
/// [`a_successful_foreground_launch_assembles_its_report_and_publishes_session_finished`]:
/// the stand-in exits 3, the launch fails, and the report and the
/// `session.finished` event both carry `interrupted` with the exit status as
/// the failure.
///
/// `interrupted`, not `failed`: an agent that exits non-zero, was not killed
/// by a signal and was not stopped has crashed, and its execution ends
/// `interrupted` (`specs/Session-Activity-States.md` § "How an execution ends
/// (operator decisions, 2026-11-12)", decision 2), with its exit kept as the
/// failure reason.
///
/// @tag ah-cli
/// @tag e2e
/// @spec specs/CLI/session.md
#[test]
fn a_failing_foreground_launch_assembles_its_report_and_publishes_session_finished() {
    let fixture = Fixture::new("a_failing_foreground_launch_assembles_its_report_and_publishes");
    let launched = fixture.launch(Ending::Exit(3));
    assert!(
        !launched.status.success(),
        "the stand-in exited 3, so the launch fails:\n{}",
        fixture.describe(&launched)
    );
    let session_id = fixture.launched_session_id(&launched);
    // Decision 2 of 2026-11-12 (see the doc comment).
    let report = fixture.assert_settled(&session_id, "interrupted");
    let failure = report["failure"].as_str().unwrap_or_default();
    assert!(
        failure.contains("non-zero status: 3"),
        "the stored failure names the agent's exit status 3: {report}"
    );
}

/// A foreground launch stopped by `SIGTERM` while its agent runs still
/// settles: the report is `finished`, not left `running`, and
/// `session.finished` is published.
///
/// Which verdict a terminated launch carries is not what this asserts (a
/// launch that receives `SIGTERM` settles `interrupted`, operator decision 1 of
/// 2026-11-12 in `specs/Session-Activity-States.md`, and one an operator
/// stopped as a stop); only that it is not `succeeded`.
///
/// @tag ah-cli
/// @tag e2e
/// @spec specs/CLI/session.md
#[test]
fn a_terminated_foreground_launch_still_settles_its_report() {
    let fixture = Fixture::new("a_terminated_foreground_launch_still_settles_its_report");
    let mut running = fixture.spawn_launch(Ending::WaitForSignal);
    let session_id = fixture.wait_for_session_id(&mut running);
    // SAFETY: a plain signal to the launch, which this test started.
    unsafe { libc::kill(running.child.id() as libc::pid_t, libc::SIGTERM) };
    let ended = fixture.wait_launch(&mut running);
    let report = fixture.stored_report_once_finished(&session_id, &fixture.describe(&ended));
    assert_ne!(
        report["outcome"].as_str(),
        Some("succeeded"),
        "a launch terminated mid-run did not succeed: {report}"
    );
    let finished = fixture.finished_event(&session_id);
    assert!(
        !finished["summary"].as_str().unwrap_or_default().contains(" succeeded "),
        "{finished}"
    );
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// How the stand-in agent ends.
#[derive(Clone, Copy)]
enum Ending {
    /// Exit with this status after printing its answer.
    Exit(i32),
    /// Print its answer and wait until it is signalled.
    WaitForSignal,
}

/// A launch started and not yet waited for.
struct Running {
    child: std::process::Child,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
}

/// A git repository, an isolated `AH_HOME` with its own daemon coordinates,
/// the stand-in `claude`, and a per-test log.
struct Fixture {
    root: tempfile::TempDir,
    repo: PathBuf,
    ah_home: PathBuf,
    agent_dir: PathBuf,
    log: std::cell::RefCell<std::fs::File>,
    log_path: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = tempfile::TempDir::new().expect("tempdir");
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&repo).expect("create the repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@test.invalid"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("subject.txt"), "the subject\n").expect("seed");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);

        let ah_home = root.path().join("ah-home");
        let agent_dir = root.path().join("stand-in");
        for dir in [&ah_home, &root.path().join("sockets"), &agent_dir] {
            std::fs::create_dir_all(dir).expect("create a fixture directory");
        }

        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/test-logs/launcher-commands");
        std::fs::create_dir_all(&log_dir).expect("create the test log directory");
        let log_path = log_dir.join(format!("{name}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("create the test log");

        Self {
            root,
            repo,
            ah_home,
            agent_dir,
            log: std::cell::RefCell::new(log),
            log_path,
        }
    }

    /// Write the stand-in `claude` for `ending`, and return its path.
    fn stand_in(&self, ending: Ending) -> PathBuf {
        let script = self.agent_dir.join("claude");
        let session_file = self.agent_dir.join("session-id");
        let end = match ending {
            Ending::Exit(code) => format!("exit {code}"),
            Ending::WaitForSignal => "while :; do sleep 0.1; done".to_string(),
        };
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 for arg in \"$@\"; do\n\
                 \x20 if [ \"$arg\" = --version ]; then echo '2.1.272 (Claude Code)'; exit 0; fi\n\
                 done\n\
                 printf '%s' \"$AH_SESSION_ID\" > {session}.tmp && mv {session}.tmp {session}\n\
                 echo {AGENT_ANSWER}\n\
                 {end}\n",
                session = shell_quote(&session_file.to_string_lossy()),
            ),
        )
        .expect("write the stand-in agent");
        let mut permissions = std::fs::metadata(&script).expect("stat").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&script, permissions).expect("chmod");
        script
    }

    /// The `ah` invocation with this fixture's isolation, not yet started.
    /// Nothing of the developer's agent session, daemon or provider
    /// credentials reaches it.
    fn ah_command(&self, argv: &[&str]) -> Command {
        let mut invocation = Command::new(resolve_ah_bin());
        invocation
            .current_dir(&self.repo)
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.root.path().join(".config"))
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            // No managed layer from the host (`/etc/agent-harbor/users/…`),
            // so a host whose file declares a fleet server does not have this
            // fixture's daemon sign in to it with the host's declared API key
            // (`private_daemon::no_managed_config` says why the file must not
            // exist).
            .env(
                private_daemon::MANAGED_CONFIG_ENV,
                private_daemon::absent_managed_config(&self.ah_home),
            )
            .env("AH_DAEMON_PID_FILE", self.ah_home.join("server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", self.ah_home.join("control.sock"))
            .env("AH_SOCKET_DIR", self.root.path().join("sockets"))
            .env(
                "AH_DETACHED_RUNS_DIR",
                self.root.path().join("detached-runs"),
            )
            .env_remove("AH_LOG_FILE")
            .env_remove("AH_PRIORITY")
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("IN_AGENT_SHELL")
            .env_remove("AH_API_BASE_URL")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_SUPERVISOR_SESSION_ID")
            .env_remove("AH_NOTIFY_SESSION_ID")
            .env_remove("AH_PARENT_SESSION_ID")
            .env_remove("AH_TENANT_ID")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env_remove("AH_TMUX_SOCKET")
            .args(argv);
        for (key, _) in std::env::vars_os() {
            let key = key.to_string_lossy();
            if key.starts_with("CLAUDE") || key.starts_with("ANTHROPIC") {
                invocation.env_remove(key.as_ref());
            }
        }
        invocation
    }

    /// `ah <argv>`, run to completion within the budget and logged.
    fn ah(&self, argv: &[&str]) -> Output {
        let output = run_within_budget(self.ah_command(argv));
        self.record(&format!(
            "$ ah {}\n{}",
            argv.join(" "),
            self.describe(&output)
        ));
        output
    }

    /// The launch the issue was filed against, with the stand-in's `claude`.
    fn launch_command(&self, ending: Ending) -> Command {
        let script = self.stand_in(ending);
        let mut invocation = self.ah_command(&[
            "claude",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--home-isolation",
            "host",
            "--",
            "-p",
            PROMPT,
        ]);
        invocation
            .env("AH_CLAUDE_BINARY", script)
            .env("ANTHROPIC_API_KEY", "placeholder-not-a-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost");
        invocation
    }

    /// Run the launch to completion.
    fn launch(&self, ending: Ending) -> Output {
        let output = run_within_budget(self.launch_command(ending));
        self.record(&format!(
            "$ ah claude ... -p {PROMPT}\n{}",
            self.describe(&output)
        ));
        output
    }

    /// Start the launch in its own process group, output to files.
    fn spawn_launch(&self, ending: Ending) -> Running {
        use std::os::unix::process::CommandExt as _;
        use std::process::Stdio;
        let stdout_path = self.root.path().join("launch.stdout");
        let stderr_path = self.root.path().join("launch.stderr");
        let mut invocation = self.launch_command(ending);
        invocation
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout_path).expect("create the launch's stdout"))
            .stderr(std::fs::File::create(&stderr_path).expect("create the launch's stderr"));
        let child = invocation.spawn().expect("spawn the launch");
        self.record(&format!(
            "$ ah claude ... (pid {}, not waited for)",
            child.id()
        ));
        Running {
            child,
            stdout_path,
            stderr_path,
        }
    }

    /// Wait for a launch [`Self::spawn_launch`] started, killing its process
    /// group if it outstays the budget.
    fn wait_launch(&self, running: &mut Running) -> Output {
        let deadline = Instant::now() + INVOCATION_BUDGET;
        let status = loop {
            match running.child.try_wait().expect("wait on the launch") {
                Some(status) => break status,
                None if Instant::now() >= deadline => {
                    // SAFETY: a plain signal to the group this child leads.
                    unsafe { libc::killpg(running.child.id() as libc::pid_t, libc::SIGKILL) };
                    break running.child.wait().expect("reap the killed launch");
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let output = Output {
            status,
            stdout: std::fs::read(&running.stdout_path).unwrap_or_default(),
            stderr: std::fs::read(&running.stderr_path).unwrap_or_default(),
        };
        self.record(&format!("launch ended\n{}", self.describe(&output)));
        output
    }

    /// The session id the launch handed its agent, once the agent has run.
    fn wait_for_session_id(&self, running: &mut Running) -> String {
        let deadline = Instant::now() + INVOCATION_BUDGET;
        loop {
            if let Some(id) = self.noted_session_id() {
                return id;
            }
            if let Some(status) = running.child.try_wait().expect("poll the launch") {
                panic!(
                    "the launch exited ({status}) before its agent ran; see {}",
                    self.log_path.display()
                );
            }
            assert!(
                Instant::now() < deadline,
                "the agent did not start; see {}",
                self.log_path.display()
            );
            // Waiting on the launch to start its agent.
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn noted_session_id(&self) -> Option<String> {
        std::fs::read_to_string(self.agent_dir.join("session-id"))
            .ok()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
    }

    /// The session id the completed launch handed its agent; the launch must
    /// have run the agent.
    fn launched_session_id(&self, launched: &Output) -> String {
        assert!(
            combined(launched).contains(AGENT_ANSWER),
            "vacuity: the launch ran the stand-in agent:\n{}",
            self.describe(launched)
        );
        self.noted_session_id().unwrap_or_else(|| {
            panic!(
                "the agent was handed its session id in AH_SESSION_ID:\n{}",
                self.describe(launched)
            )
        })
    }

    /// The session's stored report, once it reads `finished`; `launched`
    /// describes the launch for a failure message.
    fn stored_report_once_finished(&self, session_id: &str, launched: &str) -> serde_json::Value {
        let path = self.ah_home.join("session-reports").join(format!("{session_id}.json"));
        // The launch settles before it exits, so this is read at once; the
        // short poll only absorbs a reader racing the atomic rename.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let read = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
            if let Some(report) = read.as_ref().filter(|report| report["state"] == "finished") {
                self.record(&format!("stored report {}:\n{report:#}", path.display()));
                return report.clone();
            }
            if Instant::now() >= deadline {
                panic!(
                    "a foreground launch that has exited leaves a finished report at {}; found \
                     {read:?}\nlaunch:\n{}\nlog: {}",
                    path.display(),
                    launched,
                    self.log_path.display()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The one `session.finished` event `ah agent notifications` reads for the
    /// session: a launch publishes it once, not once per layer that settles it.
    fn finished_event(&self, session_id: &str) -> serde_json::Value {
        let monitored = self.ah(&["agent", "monitor", "--session", session_id]);
        assert!(
            monitored.status.success(),
            "`ah agent notifications --session {session_id}` drains the ended session's queue:\n{}",
            self.describe(&monitored)
        );
        let mut finished: Vec<serde_json::Value> = String::from_utf8_lossy(&monitored.stdout)
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|event| event["kind"] == "session.finished")
            .collect();
        assert_eq!(
            finished.len(),
            1,
            "the session's queue holds exactly one session.finished: {finished:?}; log: {}",
            self.log_path.display()
        );
        finished.remove(0)
    }

    /// The report is stored and `finished` with `outcome`, `ah session report`
    /// answers with it, and `session.finished` names the session and the
    /// outcome. Returns the stored report.
    fn assert_settled(&self, session_id: &str, outcome: &str) -> serde_json::Value {
        let report = self.stored_report_once_finished(session_id, "(see the test log)");
        assert_eq!(report["subjectId"].as_str(), Some(session_id), "{report}");
        assert_eq!(report["unit"].as_str(), Some("claude"), "{report}");
        assert_eq!(report["outcome"].as_str(), Some(outcome), "{report}");
        // The recording stands where a detached launch's log does, and the
        // settlement keeps the artifact the start recorded.
        let recording = report["artifacts"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|artifact| artifact["label"] == "recording")
            .unwrap_or_else(|| {
                panic!("the finished report lists the launch's recording: {report}")
            });
        assert!(
            recording["path"].as_str().is_some_and(|path| path.ends_with(".ahr")),
            "the recording artifact is the launch's AHR file: {report}"
        );

        let answered = self.ah(&["session", "report", session_id]);
        assert!(
            answered.status.success(),
            "`ah session report {session_id}` answers for a foreground launch:\n{}",
            self.describe(&answered)
        );
        let text = String::from_utf8_lossy(&answered.stdout);
        assert!(
            text.starts_with(&format!("claude {session_id} {outcome}")),
            "the report leads with the launch's outcome:\n{text}"
        );

        let finished = self.finished_event(session_id);
        let summary = finished["summary"].as_str().unwrap_or_default();
        assert!(
            summary.starts_with(&format!("claude {session_id} {outcome}")),
            "session.finished names the session and its outcome: {finished}"
        );
        report
    }

    fn describe(&self, output: &Output) -> String {
        format!(
            "status: {}\nstdout:\n{}\nstderr:\n{}\n(test log: {})",
            output.status,
            indent(&String::from_utf8_lossy(&output.stdout)),
            indent(&String::from_utf8_lossy(&output.stderr)),
            self.log_path.display()
        )
    }

    fn record(&self, text: &str) {
        let _ = writeln!(self.log.borrow_mut(), "{text}");
    }

    /// Stop this fixture's local daemon, if one runs, and wait for it to exit.
    /// (`ah` has no `daemon stop`; the PID file names the process.)
    fn stop_daemon(&self) {
        private_daemon::stop_private_daemon(&self.ah_home);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop_daemon();
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.log_path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.log_path.display()
            );
        }
    }
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn indent(text: &str) -> String {
    text.lines().map(|line| format!("    {line}")).collect::<Vec<_>>().join("\n")
}

/// Run `invocation`, killing its whole process group if it outstays the budget.
fn run_within_budget(mut invocation: Command) -> Output {
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;

    invocation.process_group(0);
    let mut child = invocation
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah");
    let pid = child.id();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        let _ = out_tx.send(buffer);
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        let _ = err_tx.send(buffer);
    });

    let deadline = Instant::now() + INVOCATION_BUDGET;
    let status = loop {
        match child.try_wait().expect("wait on ah") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                // SAFETY: a plain signal to the group this child leads.
                unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
                break child.wait().expect("reap the killed ah");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    Output {
        status,
        stdout: out_rx.recv().unwrap_or_default(),
        stderr: err_rx.recv().unwrap_or_default(),
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@test.invalid")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@test.invalid")
        .reliable_output()
        .unwrap_or_else(|error| panic!("git {args:?} in {}: {error}", dir.display()));
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
