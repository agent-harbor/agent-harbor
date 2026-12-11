// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An isolated foreground `ah claude` launch that starts a deterministic
//! stand-in agent, for the tests that hold something the launch waits on
//! (the daemon database's write lock, its migration lock) and assert the agent
//! still starts.
//!
//! The agent is pinned through the production `AH_CLAUDE_BINARY` seam: no LLM,
//! no credentials, no network. Tmux runs on a private server
//! (`common/private_tmux.rs`) with `TMUX` unset, and the launch gets an
//! isolated `AH_HOME`, database and socket directory, so the host's daemon, its
//! database and its sessions are never touched.
//!
//! Processes are stopped by identity, never by a command-line pattern: the
//! stand-in agent by the pid it recorded, the launch's runner unit by the
//! session it recorded, and the launch's own daemon through
//! [`super::private_daemon::PrivateDaemon`]. Anything else the launch started
//! is found by [`processes_under`], reported on failure and signalled by pid.

#![allow(dead_code)] // each test binary uses the part it needs

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::failure_log::FailureLog;
use super::private_tmux::{PrivateTmux, shell_quote, tmux_available};

pub fn ah_bin() -> PathBuf {
    PathBuf::from(assert_cmd::cargo::cargo_bin!("ah"))
}

pub fn write_script(path: &Path, body: &str) {
    ah_test_process_tree::write_executable(path, format!("#!/bin/sh\n{body}"))
        .expect("write a script");
}

pub fn git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .reliable_output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

pub fn tmux_out(tmux: &PrivateTmux, args: &[&str]) -> String {
    let out = tmux.command().args(args).reliable_output().expect("run tmux");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Every variable of the test process that would change where a launch goes:
/// all `AH_*` (the test wrapper's daemon and socket paths, an enclosing
/// session's markers), the dev shell's cache and target locations, and an
/// enclosing agent session's command-trace shim.
pub fn ambient_names() -> Vec<String> {
    let mut names: Vec<String> = [
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "CARGO_HOME",
        "CARGO_TARGET_DIR",
        "IN_AGENT_SHELL",
        "LD_PRELOAD",
    ]
    .iter()
    .map(|name| name.to_string())
    .collect();
    names.extend(
        std::env::vars_os()
            .filter_map(|(name, _)| name.into_string().ok())
            .filter(|name| name.starts_with("AH_")),
    );
    names.sort();
    names.dedup();
    names
}

/// Every process whose command line names `root`, with what each of its
/// threads waits in (`/proc/<pid>/task/<tid>/wchan`, readable without
/// privileges), as `(pid, description)`.
#[cfg(target_os = "linux")]
pub fn processes_under(root: &Path) -> Vec<(u32, String)> {
    let needle = root.display().to_string();
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|bytes| String::from_utf8_lossy(&bytes).replace('\0', " "))
            .unwrap_or_default();
        if !cmdline.contains(&needle) {
            continue;
        }
        let mut waits: Vec<String> = std::fs::read_dir(format!("/proc/{pid}/task"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|task| std::fs::read_to_string(task.path().join("wchan")).ok())
            .collect();
        waits.sort();
        waits.dedup();
        found.push((pid, format!("{pid} waits={waits:?} {cmdline}")));
    }
    found
}

/// [`processes_under`] on macOS, which has no `/proc`: one listing of every
/// process, `ps -A -ww -o pid=,wchan=,command=` (`ps(1)`: `-ww` keeps the
/// command line whole, `wchan` is the process's wait channel or `-`), and
/// the processes whose command line names `root`, as `(pid, description)`.
/// The `ps` that lists them never names `root`, so it is not among them.
#[cfg(target_os = "macos")]
pub fn processes_under(root: &Path) -> Vec<(u32, String)> {
    let needle = root.display().to_string();
    let Ok(output) = Command::new(ah_test_process_tree::ps_program())
        .args(["-A", "-ww", "-o", "pid=,wchan=,command="])
        .reliable_output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim_start().split_once(char::is_whitespace)?;
            let pid = pid.parse::<u32>().ok()?;
            let (wait, cmdline) = rest.trim_start().split_once(char::is_whitespace)?;
            let cmdline = cmdline.trim_start();
            cmdline
                .contains(&needle)
                .then(|| (pid, format!("{pid} waits=[{wait:?}] {cmdline}")))
        })
        .collect()
}

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The launch's isolated world.
pub struct LaunchEnv {
    /// Keeps the directory alive; [`Self::keep`] preserves it as evidence.
    root: Option<TempDir>,
    pub base: PathBuf,
    pub ah_home: PathBuf,
    pub repo: PathBuf,
    pub scripts: PathBuf,
    pub database: PathBuf,
    /// Written by the stand-in agent: its pid.
    pub pid_file: PathBuf,
    /// Written by the stand-in agent: the `AH_SESSION_ID` it ran in.
    pub session_file: PathBuf,
    pub log_file: PathBuf,
    /// Shell lines that unset the ambient variables and export the isolated
    /// ones.
    prelude: String,
    /// The launch pane as last captured by [`Self::launch_and_wait`].
    pub pane: String,
    pub daemon: super::private_daemon::PrivateDaemon,
}

impl LaunchEnv {
    pub fn new() -> Self {
        // Under `/tmp`: the daemon's control socket must fit `SUN_LEN`.
        let root = tempfile::Builder::new().prefix("lfx-").tempdir_in("/tmp").expect("temp root");
        let base = root.path().canonicalize().expect("canonical root");
        let (ah_home, home, repo, scripts, run, xdg) = (
            base.join("ah-home"),
            base.join("home"),
            base.join("repo"),
            base.join("scripts"),
            base.join("run"),
            base.join("xdg"),
        );
        for dir in [&ah_home, &home, &repo, &scripts, &run, &xdg] {
            std::fs::create_dir_all(dir).expect("create fixture dir");
        }
        std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
        let database = ah_home.join("daemon.sqlite");
        git(&repo, &["init", "-q"]);
        git(
            &repo,
            &[
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "user.name=T",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        );

        let pid_file = base.join("agent.pid");
        let session_file = base.join("agent.session");
        let agent = scripts.join("fake-claude");
        write_script(
            &agent,
            &format!(
                "if [ \"$1\" = \"--version\" ]; then echo '2.1.312 (Claude Code)'; exit 0; fi\n\
                 echo \"$$\" > '{pid}'\n\
                 echo \"$AH_SESSION_ID\" > '{session}'\n\
                 exec sleep 300\n",
                pid = pid_file.display(),
                session = session_file.display(),
            ),
        );

        let log_file = base.join("ah.log");
        let daemon = super::private_daemon::PrivateDaemon::new(&ah_home);
        let mut prelude = String::new();
        for name in ambient_names() {
            prelude.push_str(&format!("unset {name}\n"));
        }
        for (name, value) in [
            ("HOME", home.display().to_string()),
            ("AH_HOME", ah_home.display().to_string()),
            ("AH_CACHE_HOME", ah_home.join("cache").display().to_string()),
            ("AH_DAEMON_DB_PATH", database.display().to_string()),
            (
                "AH_DAEMON_PID_FILE",
                daemon.pid_file().display().to_string(),
            ),
            (
                "AH_DAEMON_CONTROL_SOCK",
                ah_home.join("d.sock").display().to_string(),
            ),
            ("AH_SOCKET_DIR", run.display().to_string()),
            ("XDG_RUNTIME_DIR", run.display().to_string()),
            ("XDG_STATE_HOME", xdg.join("state").display().to_string()),
            ("XDG_DATA_HOME", xdg.join("data").display().to_string()),
            ("XDG_CONFIG_HOME", xdg.join("config").display().to_string()),
            ("XDG_CACHE_HOME", xdg.join("cache").display().to_string()),
            ("AH_LOG_FILE", log_file.display().to_string()),
            ("AH_REST_HOST", "127.0.0.1".to_string()),
            ("AH_REST_PORT", "0".to_string()),
            // No managed layer from the host (`/etc/agent-harbor/users/…`):
            // a file that does not exist
            // (`ah_test_private_daemon::no_managed_config` says why).
            (
                ah_test_private_daemon::MANAGED_CONFIG_ENV,
                ah_test_private_daemon::absent_managed_config(&ah_home).display().to_string(),
            ),
            ("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key".to_string()),
            ("AH_CLAUDE_BINARY", agent.display().to_string()),
            (
                ah_account_limits::api_collectors::LOOPBACK_ONLY_ENV,
                "1".to_string(),
            ),
        ] {
            prelude.push_str(&format!("export {name}={}\n", shell_quote(&value)));
        }
        Self {
            root: Some(root),
            base,
            ah_home,
            repo,
            scripts,
            database,
            pid_file,
            session_file,
            log_file,
            prelude,
            pane: String::new(),
            daemon,
        }
    }

    /// Start this environment's own daemon (an observer command autospawns it),
    /// so only the launch's own waits are under test.
    pub fn warm_up_daemon(&self, log: &mut FailureLog) {
        let warm_up = self.scripts.join("warm-up.sh");
        write_script(
            &warm_up,
            &format!(
                "{}cd {}\nexec {} session list\n",
                self.prelude,
                shell_quote(&self.repo.display().to_string()),
                shell_quote(&ah_bin().display().to_string()),
            ),
        );
        let warm = Command::new("sh").arg(&warm_up).reliable_output().expect("run the warm-up");
        log.note(&format!(
            "warm-up: {} {}",
            warm.status,
            String::from_utf8_lossy(&warm.stderr)
        ));
        assert!(
            self.daemon.pid_file().exists(),
            "the warm-up did not start the daemon (see {})",
            log.path().display()
        );
    }

    /// The script a pane runs to launch the stand-in agent through `ah claude`.
    pub fn launch_script(&self) -> PathBuf {
        let launch = self.scripts.join("launch.sh");
        write_script(
            &launch,
            &format!(
                "{}cd {repo}\nexec {ah} claude --no-sandbox --working-copy in-place --cwd {repo} -- --resume 00000000-0000-4000-8000-000000000000 2>>{stderr}\n",
                self.prelude,
                repo = shell_quote(&self.repo.display().to_string()),
                ah = shell_quote(&ah_bin().display().to_string()),
                stderr = shell_quote(&self.stderr_file().display().to_string()),
            ),
        );
        launch
    }

    /// Run the launch in a pane of a private tmux server and wait up to
    /// `budget` for the stand-in agent to start. Returns how long it took, or
    /// `None` on a timeout, after writing the pane, the launch log and what
    /// every process under the root waits in to `log`.
    pub fn launch_and_wait(
        &mut self,
        log: &mut FailureLog,
        label: &str,
        budget: Duration,
    ) -> Option<Duration> {
        if !tmux_available() {
            log.note("tmux is not installed; the test cannot run its pane");
            panic!("tmux is required: {}", log.path().display());
        }
        let launch = self.launch_script();
        let tmux_dir = TempDir::new().expect("tmux dir");
        let tmux = PrivateTmux::start(tmux_dir.path(), label, "sleep 3600\n", 120, 40);
        tmux_out(&tmux, &["set-option", "-g", "remain-on-exit", "on"]);
        let started = Instant::now();
        let command = format!("sh {}", shell_quote(&launch.display().to_string()));
        let pane = tmux_out(
            &tmux,
            &["new-window", "-d", "-P", "-F", "#{pane_id}", &command],
        );

        let mut agent_started = false;
        while started.elapsed() < budget {
            if read_trimmed(&self.pid_file).is_some() {
                agent_started = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let elapsed = started.elapsed();
        log.note(&format!("agent started: {agent_started} after {elapsed:?}"));
        // The launch names a skipped write when it gives up on it, which can be
        // after the agent is already running: give it the same budget again.
        let capture = || tmux_out(&tmux, &["capture-pane", "-p", "-J", "-S", "-", "-t", &pane]);
        let mut pane_text = capture();
        let named_by = Instant::now();
        while agent_started
            && !self.launch_stderr().contains("daemon.sqlite")
            && named_by.elapsed() < budget
        {
            std::thread::sleep(Duration::from_millis(500));
            pane_text = capture();
        }
        log.note(&format!("launch stderr:\n{}", self.launch_stderr()));
        log.note(&format!("launch pane:\n{pane_text}"));
        // Where `ah claude` actually logs is under the state directory, not
        // `AH_LOG_FILE`: keep every non-empty log the launch left.
        let logs = std::process::Command::new("sh")
            .arg("-c")
            .arg("for f in $(find \"$0\" -name '*.log' -size +0 2>/dev/null); do echo \"== $f\"; tail -n 60 \"$f\"; done")
            .arg(&self.base)
            .reliable_output()
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default();
        log.note(&format!("logs under the root:\n{logs}"));
        self.pane = pane_text;
        log.note(&format!(
            "launch log:\n{}",
            std::fs::read_to_string(&self.log_file).unwrap_or_default()
        ));
        if !agent_started {
            log.note(&format!(
                "processes under the root:\n{}",
                processes_under(&self.base)
                    .into_iter()
                    .map(|(_, line)| line)
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
            log.note(&format!(
                "/proc/locks:\n{}",
                std::fs::read_to_string("/proc/locks").unwrap_or_default()
            ));
            if let Some(root) = self.root.take() {
                log.note(&format!("evidence kept in {}", root.keep().display()));
            }
        }
        agent_started.then_some(elapsed)
    }

    /// Where the launch's stderr goes: the full-screen agent view overwrites the
    /// pane, so what the launch told the user on stderr is kept in a file.
    pub fn stderr_file(&self) -> PathBuf {
        self.base.join("launch.stderr")
    }

    /// What the launch wrote to stderr so far.
    pub fn launch_stderr(&self) -> String {
        std::fs::read_to_string(self.stderr_file()).unwrap_or_default()
    }

    /// The pane's text is in the log; this is the launch's own log file.
    pub fn launch_log(&self) -> String {
        std::fs::read_to_string(&self.log_file).unwrap_or_default()
    }
}

impl Drop for LaunchEnv {
    fn drop(&mut self) {
        // The stand-in agent's command line does not name the root
        // (`exec sleep`), so it is signalled by the pid it recorded.
        if let Some(pid) = read_trimmed(&self.pid_file) {
            let _ = Command::new("kill").args(["-KILL", &pid]).status();
        }
        if let Some(session) = read_trimmed(&self.session_file) {
            let _ = Command::new("systemctl")
                .args(["--user", "stop", "--quiet"])
                .arg(format!("ah-runner-{session}.service"))
                .status();
        }
        // The launch's daemon is stopped by `PrivateDaemon`'s own drop (after
        // this one). What else the launch left under the root is signalled by
        // pid.
        for (pid, _) in processes_under(&self.base) {
            if pid != std::process::id() {
                let _ = Command::new("kill").args(["-KILL", &pid.to_string()]).status();
            }
        }
    }
}
