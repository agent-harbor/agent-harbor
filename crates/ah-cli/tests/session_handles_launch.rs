// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launch flags of session handles (`specs/Session-Handles.md` SH-AREQ1,
//! SH-AREQ2, SH-AREQ5; milestone M3 of
//! `milestones/2026-11-06-Session-Handles.milestones.org`): `--name` and
//! `--replace` on `ah <agent>`, through the real `ah` binary.
//!
//! Nothing below the agent is faked. Every launch runs against an `AH_HOME`
//! and a daemon of the test's own (`common/private_daemon.rs`), so neither
//! the developer's daemon nor their sessions are read or written. The agent
//! is a deterministic shell script behind the production `AH_CLAUDE_BINARY`
//! override: it records the session id it runs as, then stays alive until
//! the test writes its stop file, so the session holding a name is live for
//! as long as the test needs it to be. No real LLM, credentials or network.
//!
//! Each test writes one log under `target/test-logs/session-handles-launch/`
//! and names it (with its size) on failure.

#![cfg(unix)]

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use failure_log::FailureLog;
use private_daemon::PrivateDaemon;

const SUITE: &str = "session-handles-launch";

/// The device name the launches report (`AH_DEVICE_NAME`), so the scope a
/// handle is claimed in is this test's rather than the build machine's.
const DEVICE_NAME: &str = "sh-m3-host";

/// How long a launch, or an agent starting, may take on a loaded host.
const DEADLINE: Duration = Duration::from_secs(180);

/// One isolated machine: an `AH_HOME` with its daemon, a git checkout to
/// launch in, and the stand-in agent.
struct Machine {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    /// The stand-in agent appends `$AH_SESSION_ID` here when it starts.
    started: PathBuf,
    /// The stand-in agent exits once this exists.
    stop: PathBuf,
    agent: PathBuf,
    runs_dir: PathBuf,
    daemon: PrivateDaemon,
}

impl Machine {
    fn new() -> Self {
        let tmp = tempfile::Builder::new().prefix("shm3").tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let repo = root.join("repo");
        init_repo(&repo);
        let home = root.join("h");
        std::fs::create_dir_all(&home).expect("create AH_HOME");
        // Empty, so a launch cannot inherit the developer's configuration.
        std::fs::write(home.join("config.toml"), "").expect("write an empty config");
        let started = root.join("started");
        let stop = root.join("stop");
        let agent = root.join("bin").join("claude");
        std::fs::create_dir_all(agent.parent().unwrap()).expect("create bin dir");
        ah_test_process_tree::write_executable(
            &agent,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
                 printf 'started %s\\n' \"$AH_SESSION_ID\" >> '{started}'\n\
                 i=0\n\
                 while [ ! -e '{stop}' ] && [ $i -lt 1500 ]; do sleep 0.2; i=$((i+1)); done\n\
                 exit 0\n",
                started = started.display(),
                stop = stop.display(),
            ),
        )
        .expect("write the stand-in agent");
        let daemon = PrivateDaemon::new(&home);
        Self {
            runs_dir: root.join("runs"),
            _tmp: tmp,
            repo,
            started,
            stop,
            agent,
            daemon,
        }
    }

    /// `ah claude --detach … <extra>`, run to completion.
    fn launch(&self, extra: &[&str], log: &mut FailureLog, label: &str) -> Output {
        self.launch_as(&["--detach"], extra, log, label)
    }

    /// `ah claude <mode> … <extra>`, run to completion: `mode` is
    /// `["--detach"]` for a detached launch, empty for a recorded foreground
    /// one.
    fn launch_as(
        &self,
        mode: &[&str],
        extra: &[&str],
        log: &mut FailureLog,
        label: &str,
    ) -> Output {
        let mut command = self.command_as(mode, extra);
        let output = command.reliable_output().expect("run ah claude");
        log.output(label, &output);
        output
    }

    /// The `ah claude <mode> … <extra>` command [`Self::launch_as`] runs, for
    /// a test that spawns it and acts on it while it runs.
    fn command_as(&self, mode: &[&str], extra: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .arg("claude")
            .args(mode)
            .args([
                "--no-viewer",
                "--non-interactive",
                "--no-monitoring",
                "--no-sandbox",
                "--working-copy",
                "in-place",
            ])
            .arg("--cwd")
            .arg(&self.repo)
            .args(extra)
            .arg("say something")
            .current_dir(&self.repo)
            .env("AH_CLAUDE_BINARY", &self.agent)
            .env("AH_DETACHED_RUNS_DIR", &self.runs_dir)
            .env("AH_DEVICE_NAME", DEVICE_NAME)
            // A stand-in key: the stand-in agent never calls a provider, but
            // a non-interactive Claude launch refuses to start without one.
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_LOG_LEVEL", "error")
            .env_remove("AH_DETACHED_CHILD")
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_RECORD_OUT_FILE")
            .env_remove("IN_AGENT_SHELL")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.daemon.configure(&mut command);
        command
    }

    /// One line per start of the stand-in agent, in order.
    fn agent_starts(&self) -> Vec<String> {
        std::fs::read_to_string(&self.started)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Copy every detached run's log into `log`, for a failure to be read
    /// from (the runs directory goes with the test's temporary directory).
    fn keep_run_logs(&self, log: &mut FailureLog) {
        let Ok(entries) = std::fs::read_dir(&self.runs_dir) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path().join("detached-run.log");
            if let Ok(text) = std::fs::read_to_string(&path) {
                log.note(&format!("{}:\n{text}", path.display()));
            }
        }
        let daemon_log = std::fs::read_to_string(self.daemon.log_file()).unwrap_or_default();
        log.note(&format!("daemon log:\n{daemon_log}"));
    }

    /// Wait until the agent has started `count` times.
    fn wait_for_starts(&self, count: usize, log: &mut FailureLog) {
        let deadline = Instant::now() + DEADLINE;
        loop {
            let starts = self.agent_starts();
            if starts.len() >= count {
                return;
            }
            if Instant::now() >= deadline {
                self.keep_run_logs(log);
                panic!(
                    "the agent started {} times, expected {count}; log: {}",
                    starts.len(),
                    log.path().display()
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn database_path(&self) -> PathBuf {
        self.daemon.home().join("daemon.sqlite")
    }

    /// The detached run directories under `AH_DETACHED_RUNS_DIR`, by name
    /// (each is a session id), sorted.
    fn run_dirs(&self) -> Vec<String> {
        let mut dirs: Vec<String> = std::fs::read_dir(&self.runs_dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort();
        dirs
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        // Let every stand-in agent end, so its detached run settles before
        // the namespace's daemon is stopped.
        let _ = std::fs::write(&self.stop, "");
    }
}

/// An initialized git checkout for the launch's `--cwd`.
fn init_repo(root: &Path) {
    std::fs::create_dir_all(root).expect("create repo");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "--quiet", "-b", "main", "."]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("README.md"), "scratch\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "init"]);
}

/// The session id a detached launch printed (its `session   <id>` line).
fn session_id_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("session "))
        .map(|rest| rest.trim().to_string())
        .filter(|id| !id.is_empty())
        .expect("the launch printed its session id")
}

/// What the daemon database records: every session id, and each session's
/// handle bindings (current and released).
struct Recorded {
    sessions: Vec<String>,
    /// Every `tasks` row's id; a launch's task row has its session's id.
    tasks: Vec<String>,
    current: Vec<(String, String)>,
    released: Vec<(String, String, ah_local_db::session_handles::ReleaseReason)>,
}

/// Read [`Recorded`] from the database at `path`; empty when it does not
/// exist (nothing was ever recorded).
fn recorded(path: &Path) -> Recorded {
    if !path.exists() {
        return Recorded {
            sessions: Vec::new(),
            tasks: Vec::new(),
            current: Vec::new(),
            released: Vec::new(),
        };
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build a runtime");
    runtime.block_on(async {
        let url = format!("sqlite:{}", path.display());
        let db = ah_local_db::Database::open(&url, &ah_local_db::PoolConfig::default())
            .await
            .expect("open the daemon database");
        let mut conn = db.pool().acquire().await.expect("acquire a connection");
        let rows = sqlx::query("SELECT id FROM sessions ORDER BY id")
            .fetch_all(&mut *conn)
            .await
            .expect("list sessions");
        let sessions: Vec<String> = rows
            .iter()
            .map(|row| sqlx::Row::try_get::<String, _>(row, "id").expect("id"))
            .collect();
        let tasks: Vec<String> = sqlx::query("SELECT id FROM tasks ORDER BY id")
            .fetch_all(&mut *conn)
            .await
            .expect("list tasks")
            .iter()
            .map(|row| sqlx::Row::try_get::<String, _>(row, "id").expect("id"))
            .collect();
        let mut current = Vec::new();
        let mut released = Vec::new();
        for id in &sessions {
            let history = ah_local_db::session_handles::SessionHandles::history(
                &mut conn,
                ah_local_db::DEFAULT_TENANT_ID,
                id,
            )
            .await
            .expect("read the handle history");
            for binding in history {
                let name = binding.handle.name.to_string();
                match binding.released {
                    None => current.push((id.clone(), name)),
                    Some((_, reason)) => released.push((id.clone(), name, reason)),
                }
            }
        }
        Recorded {
            sessions,
            tasks,
            current,
            released,
        }
    })
}

/// SH-AREQ2: `ah claude --name Foo` is refused before the launch starts,
/// naming the rule the name breaks, and records no session.
///
/// Fails if the name is accepted (or silently lowercased), if the refusal
/// does not say which rule, or if anything ran or was recorded first.
///
/// @tag ah-cli
/// @tag cli
/// @tag integration
#[test]
fn sh_areq2_invalid_name_is_refused_before_launch() {
    let mut log = FailureLog::new(SUITE, "sh_areq2_invalid_name_is_refused_before_launch");
    let machine = Machine::new();

    let output = machine.launch(&["--name", "Foo"], &mut log, "ah claude --name Foo");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "an invalid --name was accepted; log: {}",
        log.path().display()
    );
    assert!(
        stderr.contains("invalid --name")
            && stderr.contains("a session name starts with a lowercase letter or a digit"),
        "the refusal does not name the rule; log: {}",
        log.path().display()
    );
    assert!(
        machine.agent_starts().is_empty(),
        "the agent ran; log: {}",
        log.path().display()
    );
    let recorded = recorded(&machine.database_path());
    assert!(
        recorded.sessions.is_empty(),
        "a refused launch recorded sessions {:?}; log: {}",
        recorded.sessions,
        log.path().display()
    );
}

/// SH-AREQ5: a second launch asking for a name a live session holds is
/// refused before it starts, and the refusal names the holder; with
/// `--replace` it starts, and the handle moves to it while the first session
/// keeps the name in its record, marked superseded (`replaced`).
///
/// Fails if the second launch starts an agent or leaves anything behind (a
/// session row, a task row, a detached run directory), if the refusal does
/// not name the holding session, or if `--replace` is refused or leaves the
/// name where it was.
///
/// @tag ah-cli
/// @tag cli
/// @tag integration
#[test]
fn sh_areq5_launch_with_held_name_names_the_holder() {
    let mut log = FailureLog::new(SUITE, "sh_areq5_launch_with_held_name_names_the_holder");
    let machine = Machine::new();
    const NAME: &str = "tmux-buttons@agent-upgrades";

    // The holder: a live detached session named NAME.
    let first = machine.launch(&["--name", NAME], &mut log, "first launch");
    assert!(
        first.status.success(),
        "the first launch failed; log: {}",
        log.path().display()
    );
    let holder = session_id_of(&first);
    machine.wait_for_starts(1, &mut log);
    let before = recorded(&machine.database_path());
    assert_eq!(
        before.current,
        vec![(holder.clone(), NAME.to_string())],
        "premise: the first session holds the name; log: {}",
        log.path().display()
    );

    // A second launch asking for the same name is refused before it starts.
    let second = machine.launch(&["--name", NAME], &mut log, "second launch, no --replace");
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        !second.status.success(),
        "a launch with a held name was accepted; log: {}",
        log.path().display()
    );
    let refusal = format!(
        "session name {NAME} is held by live session {holder}; pass --replace to take it over"
    );
    assert!(
        stderr.contains(&refusal),
        "the refusal does not name the holder; log: {}",
        log.path().display()
    );
    // Give a child that should not exist the time to start, then check none did.
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        machine.agent_starts().len(),
        1,
        "the refused launch started an agent; log: {}",
        log.path().display()
    );
    let after_refusal = recorded(&machine.database_path());
    assert_eq!(
        after_refusal.sessions,
        vec![holder.clone()],
        "the refused launch recorded a session; log: {}",
        log.path().display()
    );
    assert_eq!(
        after_refusal.tasks,
        vec![holder.clone()],
        "the refused launch left a task row; log: {}",
        log.path().display()
    );
    assert_eq!(
        machine.run_dirs(),
        vec![holder.clone()],
        "the refused launch left a detached run directory; log: {}",
        log.path().display()
    );

    // With --replace it proceeds, and the handle moves.
    let third = machine.launch(
        &["--name", NAME, "--replace"],
        &mut log,
        "third launch, --replace",
    );
    assert!(
        third.status.success(),
        "a launch with --replace was refused; log: {}",
        log.path().display()
    );
    let replacement = session_id_of(&third);
    machine.wait_for_starts(2, &mut log);
    assert_ne!(replacement, holder);
    let after_replace = recorded(&machine.database_path());
    assert_eq!(
        after_replace.current,
        vec![(replacement.clone(), NAME.to_string())],
        "the handle did not move to the replacement; log: {}",
        log.path().display()
    );
    assert_eq!(
        after_replace.released,
        vec![(
            holder.clone(),
            NAME.to_string(),
            ah_local_db::session_handles::ReleaseReason::Replaced
        )],
        "the first session does not keep the name, superseded; log: {}",
        log.path().display()
    );
}

/// SH-AREQ5, for a recorded **foreground** launch: a name a live session
/// holds refuses `ah claude --name <held>` before the launch prepares
/// anything, as it refuses a detached one, and not after the recorder's
/// setup has opened a remote LLM proxy capture session, bound its fork
/// endpoint and started its monitors, none of which the refusal then undoes.
///
/// The ordering is observed through the first of those steps. The second
/// launch runs under an `[llm-proxy]` section that names no server to vouch
/// for the proxy, so the recorder's capture-session step fails as soon as it
/// is reached, with its own error and without touching the network. A launch
/// that reaches that step before checking the name reports the step's error;
/// one that checks first reports the holder. No proxy, server or LLM is
/// faked.
///
/// Fails if the foreground launch is accepted, if it fails with anything but
/// the refusal naming the holder (the proxy step's error in particular), or
/// if it starts an agent or records a session or task row.
///
/// @tag ah-cli
/// @tag cli
/// @tag integration
#[test]
fn sh_areq5_foreground_launch_with_held_name_is_refused_before_its_setup() {
    let mut log = FailureLog::new(
        SUITE,
        "sh_areq5_foreground_launch_with_held_name_is_refused_before_its_setup",
    );
    let machine = Machine::new();
    const NAME: &str = "fg-held@agent-upgrades";

    let first = machine.launch(&["--name", NAME], &mut log, "holder, detached");
    assert!(
        first.status.success(),
        "the first launch failed; log: {}",
        log.path().display()
    );
    let holder = session_id_of(&first);
    machine.wait_for_starts(1, &mut log);

    // From here on a recorded launch's remote LLM proxy step fails at once:
    // remote mode, with no `server` to vouch for the proxy.
    std::fs::write(
        machine.daemon.home().join("config.toml"),
        "[llm-proxy]\n\
         url = \"https://127.0.0.1:9\"\n\
         ca-sha256 = \"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"\n",
    )
    .expect("write the [llm-proxy] configuration");

    let second = machine.launch_as(&[], &["--name", NAME], &mut log, "foreground, held name");
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        !second.status.success(),
        "a foreground launch with a held name was accepted; log: {}",
        log.path().display()
    );
    let refusal = format!(
        "session name {NAME} is held by live session {holder}; pass --replace to take it over"
    );
    assert!(
        stderr.contains(&refusal),
        "the foreground launch was not refused for the held name before its setup ran; \
         log: {}",
        log.path().display()
    );
    assert_eq!(
        machine.agent_starts().len(),
        1,
        "the refused launch started an agent; log: {}",
        log.path().display()
    );
    let recorded = recorded(&machine.database_path());
    assert_eq!(
        (recorded.sessions, recorded.tasks),
        (vec![holder.clone()], vec![holder]),
        "the refused launch recorded a session or task row; log: {}",
        log.path().display()
    );
}

/// Each session's `status`, by id, from the database at `path`.
fn session_statuses(path: &Path) -> Vec<(String, String)> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build a runtime");
    runtime.block_on(async {
        let url = format!("sqlite:{}", path.display());
        let db = ah_local_db::Database::open(&url, &ah_local_db::PoolConfig::default())
            .await
            .expect("open the daemon database");
        let mut conn = db.pool().acquire().await.expect("acquire a connection");
        sqlx::query("SELECT id, status FROM sessions ORDER BY id")
            .fetch_all(&mut *conn)
            .await
            .expect("list sessions")
            .iter()
            .map(|row| {
                (
                    sqlx::Row::try_get::<String, _>(row, "id").expect("id"),
                    sqlx::Row::try_get::<String, _>(row, "status").expect("status"),
                )
            })
            .collect()
    })
}

/// G5 of the Bridge Manager step-0 smoke (2026-12-04): a recorded foreground
/// launch that a `SIGTERM` ends after it registered its session row and
/// before its recorder handles stop signals (`timeout 60 ai … claude`,
/// whose `timeout` signals the whole process group while the launch waited
/// on a slow daemon) left the row `running` with no process, and the row
/// held its `--name` for good: the next launch with that name was refused
/// "held by live session". A `SIGTERM` reads as a lost execution
/// (`specs/Session-Activity-States.md`, NI-OD5), so the row must end
/// `interrupted` and free the name (SH-AREQ5 counts only a live holder).
///
/// `AH_TEST_HOLD_AFTER_FOREGROUND_REGISTRATION_UNTIL` (debug builds only)
/// holds the launch right after its row is registered, which in a test
/// launch is otherwise a window of milliseconds; the test signals it there.
///
/// Fails if the signalled launch's row is left `running` (or anything but
/// `interrupted`), if its agent started, or if a later launch with the same
/// name is refused.
///
/// @tag ah-cli
/// @tag cli
/// @tag integration
#[test]
fn g5_a_foreground_launch_signalled_before_its_recorder_handles_signals_frees_its_name() {
    let mut log = FailureLog::new(
        SUITE,
        "g5_a_foreground_launch_signalled_before_its_recorder_handles_signals_frees_its_name",
    );
    let machine = Machine::new();
    const NAME: &str = "g5-killed@agent-upgrades";
    let release = machine._tmp.path().join("release-after-registration");
    let held = machine._tmp.path().join("release-after-registration.held");

    let mut command = machine.command_as(&[], &["--name", NAME]);
    command.env("AH_TEST_HOLD_AFTER_FOREGROUND_REGISTRATION_UNTIL", &release);
    let child = command.spawn().expect("spawn the foreground launch");
    let deadline = Instant::now() + DEADLINE;
    while !held.exists() {
        assert!(
            Instant::now() < deadline,
            "the launch never reached the hold after its registration; log: {}",
            log.path().display()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let statuses = session_statuses(&machine.database_path());
    assert_eq!(
        statuses.iter().map(|(_, status)| status.as_str()).collect::<Vec<_>>(),
        vec!["running"],
        "premise: the held launch registered one running row; log: {}",
        log.path().display()
    );
    let session = statuses[0].0.clone();

    // SAFETY: kill(2) on the child this test spawned.
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(rc, 0, "signal the launch");
    let output = child.reliable_wait_with_output().expect("wait for the signalled launch");
    log.output("the signalled foreground launch", &output);

    let statuses = session_statuses(&machine.database_path());
    assert_eq!(
        statuses,
        vec![(session.clone(), "interrupted".to_string())],
        "a launch a SIGTERM ended before its recorder handled signals left its row \
         {statuses:?}, not interrupted; log: {}",
        log.path().display()
    );
    assert!(
        machine.agent_starts().is_empty(),
        "the signalled launch started its agent; log: {}",
        log.path().display()
    );

    // The name is free again: a launch asking for it is not refused.
    let next = machine.launch(&["--name", NAME], &mut log, "next launch with the name");
    let stderr = String::from_utf8_lossy(&next.stderr);
    assert!(
        next.status.success() && !stderr.contains("is held by live session"),
        "the name stayed held by the signalled launch's row; log: {}",
        log.path().display()
    );
    machine.wait_for_starts(1, &mut log);
    std::fs::write(&machine.stop, "").expect("let the stand-in agent exit");
}
