// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A world for the supervised-launch tests of Agent Session Supervision M4:
//! the real `ah server start` of this build hosted in a transient systemd
//! user service with `Delegate=yes` (as the CLI's autostart registration and
//! the NixOS and Home Manager modules host it), a scratch home and daemon
//! namespace, a git repository to launch in, and a stand-in agent behind the
//! production `AH_CLAUDE_BINARY` seam.
//!
//! Why the agent is a stand-in: no provider is reachable from the tests (no
//! credentials, no network). Everything else the tests drive is the real
//! binary: the daemon, the launcher, the runner, the viewer and the user
//! manager. Only the units a test starts are stopped, by their exact names.
//!
//! The binary that includes this module must also include
//! `common/failure_log.rs`, `common/private_daemon.rs` and
//! `common/scratch_home.rs`.

#![allow(dead_code)] // each test binary uses the part it needs

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput as _;

use crate::failure_log::FailureLog;
use crate::scratch_home::ScratchWorld;

/// How long a step may take on a loaded host (a cold debug daemon takes tens
/// of seconds to start).
pub const PATIENCE: Duration = Duration::from_secs(240);

/// The daemon's environment variable whose value the runner must receive
/// unchanged. Not an `AH_` name, so nothing the launch scrubs by prefix
/// takes it.
pub const PROBE: &str = "SUPERVISION_RUNNER_ENV_PROBE";

/// The units a test started, stopped by exact name when it ends.
pub struct Units(pub Vec<String>);

impl Drop for Units {
    fn drop(&mut self) {
        for unit in &self.0 {
            let _ = Command::new("systemctl")
                .args(["--user", "stop", "--quiet"])
                .arg(format!("{unit}.service"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

pub struct World {
    // Units first: they are stopped before the world's directories go.
    pub units: Units,
    pub world: ScratchWorld,
    pub repo: PathBuf,
    pub agent: PathBuf,
    /// One line per agent start: `<AH_SESSION_ID> <pid>`.
    pub started: PathBuf,
    /// The default agent exits once this file exists.
    pub stop: PathBuf,
    pub daemon_unit: String,
    pub probe_value: String,
    /// Variables [`Self::ah`] sets on top of the world's, for the daemon too
    /// (its environment is [`Self::ah_environment`]).
    pub extra_env: Vec<(OsString, OsString)>,
}

impl World {
    /// A world whose agent records its start and waits for the stop file.
    pub fn new(prefix: &str) -> Self {
        let world = ScratchWorld::new(prefix).expect("scratch world");
        let root = world.path().to_path_buf();
        std::fs::write(world.ah_home().join("config.toml"), "").expect("empty config");
        let repo = root.join("repo");
        init_repo(&repo);
        let started = root.join("started");
        let stop = root.join("stop");
        let agent = root.join("bin").join("claude");
        std::fs::create_dir_all(agent.parent().expect("bin")).expect("bin dir");
        let token = format!(
            "probe-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default()
        );
        let this = Self {
            units: Units(Vec::new()),
            daemon_unit: format!("ah-test-daemon-{}-{prefix}", std::process::id()),
            probe_value: format!("first line\nsecond line {token}"),
            world,
            repo,
            agent,
            started,
            stop,
            extra_env: Vec::new(),
        };
        this.write_agent(&format!(
            "i=0\n\
             while [ ! -e '{stop}' ] && [ $i -lt 1500 ]; do sleep 0.2; i=$((i+1)); done\n\
             exit 0\n",
            stop = this.stop.display(),
        ));
        this
    }

    /// Replace the stand-in agent's behaviour after it has recorded its
    /// start: `body` is the rest of a `sh` script.
    pub fn write_agent(&self, body: &str) {
        let _ = std::fs::remove_file(&self.agent);
        ah_test_process_tree::write_executable(
            &self.agent,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
                 printf '%s %s\\n' \"$AH_SESSION_ID\" \"$$\" >> '{started}'\n\
                 {body}",
                started = self.started.display(),
            ),
        )
        .expect("write the stand-in agent");
    }

    /// `ah` of this world: its daemon namespace and its stand-in agent, with
    /// no `AH_*` of an enclosing session.
    pub fn ah(&self) -> Command {
        let mut command = self.world.command(env!("CARGO_BIN_EXE_ah"));
        command
            .env("AH_CLAUDE_BINARY", &self.agent)
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_LOG_LEVEL", "info")
            .env(PROBE, &self.probe_value)
            .current_dir(&self.repo)
            .stdin(Stdio::null());
        for (name, value) in &self.extra_env {
            command.env(name, value);
        }
        let set_here: Vec<OsString> =
            command.get_envs().map(|(name, _)| name.to_os_string()).collect();
        for (name, _) in std::env::vars_os() {
            let name_text = name.to_string_lossy();
            let inherited_session = name_text.starts_with("AH_")
                || ah_proc_contain::runner_env::is_service_manager_unit_variable(&name);
            if inherited_session && !set_here.contains(&name) {
                command.env_remove(&name);
            }
        }
        command
    }

    /// The complete environment [`Self::ah`] gives a process.
    pub fn ah_environment(&self) -> Vec<(OsString, OsString)> {
        let command = self.ah();
        let mut environment: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        for (name, value) in command.get_envs() {
            environment.retain(|(existing, _)| existing != name);
            if let Some(value) = value {
                environment.push((name.to_os_string(), value.to_os_string()));
            }
        }
        environment
    }

    /// Start the daemon as the transient user service `self.daemon_unit`,
    /// and wait until it serves.
    pub fn start_daemon(&mut self, log: &mut FailureLog) {
        let env_file = self.world.path().join("daemon.env");
        let _ = std::fs::remove_file(&env_file);
        ah_proc_contain::runner_env::write_file(&env_file, &self.ah_environment())
            .expect("write the daemon's environment file");
        let out = self.world.path().join("daemon.out");
        let ah = Path::new(env!("CARGO_BIN_EXE_ah"));
        let output = Command::new("systemd-run")
            .args(["--user", "--quiet", "--collect", "--property=Type=exec"])
            .arg(format!("--unit={}", self.daemon_unit))
            .arg("--property=Delegate=yes")
            .arg(format!(
                "--working-directory={}",
                self.world.path().display()
            ))
            .arg(format!(
                "--property=StandardOutput=append:{}",
                out.display()
            ))
            .arg(format!("--property=StandardError=append:{}", out.display()))
            .arg("--")
            .arg(ah)
            .arg(ah_proc_contain::runner_env::ARGUMENT)
            .arg(&env_file)
            .arg(ah)
            .args(["server", "start", "--no-access-point-loop", "--acp-uds"])
            .arg(self.world.path().join("acp.sock"))
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run systemd-run for the daemon");
        log.output("systemd-run (daemon)", &output);
        assert!(
            output.status.success(),
            "the daemon unit did not start; log: {}",
            log.path().display()
        );
        if !self.units.0.contains(&self.daemon_unit) {
            self.units.0.push(self.daemon_unit.clone());
        }
        // Served by a daemon of this unit: the pid file of an earlier start
        // names a daemon that is gone.
        let pid_file = self.world.ah_home().join("server.pid");
        let in_unit = format!("/{}.service", self.daemon_unit);
        wait_for("the daemon to serve", PATIENCE, log, || {
            ah_cli::daemon::read_pid_file_opt(&pid_file)
                .ok()
                .flatten()
                .is_some_and(|record| {
                    record.rest.is_some() && cgroup_of(record.pid).contains(&in_unit)
                })
        });
    }

    pub fn stop_daemon(&self, log: &mut FailureLog) {
        let output = systemctl(&["stop"], &self.daemon_unit);
        log.output("systemctl stop (daemon)", &output);
        wait_for("the daemon unit to stop", PATIENCE, log, || {
            !unit_active(&self.daemon_unit)
        });
    }

    /// Every `(session id, agent pid)` the stand-in recorded, in order.
    pub fn started_agents(&self) -> Vec<(String, u32)> {
        std::fs::read_to_string(&self.started)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (session, pid) = line.split_once(' ')?;
                Some((session.to_string(), pid.trim().parse().ok()?))
            })
            .collect()
    }

    /// The session id and the agent's pid of the first agent that started.
    pub fn started_agent(&self) -> Option<(String, u32)> {
        self.started_agents().into_iter().next()
    }

    /// The agent pid the stand-in recorded for `session`.
    pub fn agent_of(&self, session: &str) -> Option<u32> {
        self.started_agents()
            .into_iter()
            .find_map(|(id, pid)| (id == session).then_some(pid))
    }

    /// [`wait_for`] that, when it times out, first copies what the world's
    /// processes wrote (the daemon's log and output, and every `*.stderr`
    /// file of the world) into `log`, so a failure can be read after the
    /// world's directory is gone.
    pub fn wait(
        &self,
        what: &str,
        timeout: Duration,
        log: &mut FailureLog,
        mut ready: impl FnMut() -> bool,
    ) {
        let deadline = Instant::now() + timeout;
        while !ready() {
            if Instant::now() >= deadline {
                self.note_diagnostics(log);
                wait_for(what, Duration::ZERO, log, || false);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Copy the tails of the world's logs into `log`.
    pub fn note_diagnostics(&self, log: &mut FailureLog) {
        let mut files = vec![
            self.world.ah_home().join("daemon.log"),
            self.world.path().join("daemon.out"),
        ];
        if let Ok(entries) = std::fs::read_dir(self.world.path()) {
            files.extend(
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|path| path.extension().is_some_and(|ext| ext == "stderr")),
            );
        }
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            let tail = lines[lines.len().saturating_sub(300)..].join("\n");
            log.note(&format!(
                "--- {} (last 300 lines) ---\n{tail}",
                file.display()
            ));
        }
    }

    /// The daemon's ledger (`daemon.sqlite` of the namespace).
    pub fn ledger_path(&self) -> PathBuf {
        self.world.ah_home().join("daemon.sqlite")
    }

    /// Open the daemon's ledger, keyed when the daemon keyed it.
    pub async fn open_ledger(&self) -> ah_local_db::Database {
        let database = self.ledger_path();
        let keys = self.world.ah_home().join("test-keys");
        let config = ah_local_db::PoolConfig::default();
        match crate::history_db::daemon_key_hex_from(&database, Some(&keys)) {
            Some(hex) => {
                let bytes: [u8; 32] =
                    hex::decode(hex).expect("hex").try_into().expect("a 32-byte daemon key");
                ah_local_db::Database::open_sqlite_path_keyed(
                    &database,
                    &config,
                    ah_local_db::SymmetricKey::from_bytes(bytes),
                )
                .await
            }
            None => ah_local_db::Database::open_sqlite_path(&database, &config).await,
        }
        .expect("open the daemon's ledger")
    }

    /// The first column, as text, of every row `sql` selects from the
    /// daemon's ledger, with `session` bound to each `?`; for diagnostics,
    /// so a failed read is returned as its error.
    pub fn ledger_texts(&self, sql: &str, session: &str) -> Vec<String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let db = self.open_ledger().await;
            let mut query = sqlx::query(sql);
            for _ in 0..sql.matches('?').count() {
                query = query.bind(session);
            }
            match query.fetch_all(db.pool()).await {
                Ok(rows) => rows
                    .iter()
                    .map(|row| {
                        use sqlx::Row as _;
                        row.try_get::<Option<String>, _>(0)
                            .map(|text| text.unwrap_or_else(|| "NULL".into()))
                            .unwrap_or_else(|error| format!("<{error}>"))
                    })
                    .collect(),
                Err(error) => vec![format!("<{error}>")],
            }
        })
    }

    /// The session obligation the daemon's ledger holds for `session`, or
    /// `None` when it holds none.
    ///
    /// The test is a process of the user outside any sandbox, so it may hold
    /// the daemon key as any such process may: the namespace injects it into
    /// its keys directory (`private_daemon.rs`).
    pub fn obligation(&self, session: &str) -> Option<ObligationRow> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let db = self.open_ledger().await;
            let row = sqlx::query(
                "SELECT management_mode, desired_progress, observed_execution, start_phase, \
                 execution_epoch, process_id, process_birth_identity, launch_surface_id \
                 FROM session_obligations WHERE session_id = ?",
            )
            .bind(session)
            .fetch_optional(db.pool())
            .await
            .expect("read the session's obligation");
            row.map(|row| {
                use sqlx::Row as _;
                ObligationRow {
                    management_mode: row.try_get("management_mode").expect("management_mode"),
                    desired_progress: row.try_get("desired_progress").expect("desired_progress"),
                    observed_execution: row
                        .try_get("observed_execution")
                        .expect("observed_execution"),
                    start_phase: row.try_get("start_phase").expect("start_phase"),
                    execution_epoch: row.try_get("execution_epoch").expect("execution_epoch"),
                    process_id: row.try_get("process_id").expect("process_id"),
                    process_birth_identity: row
                        .try_get("process_birth_identity")
                        .expect("process_birth_identity"),
                    launch_surface_id: row.try_get("launch_surface_id").expect("launch_surface_id"),
                }
            })
        })
    }

    /// One column of the session's obligation, as text: `NULL` when the
    /// column is unset or no obligation names the session.
    pub fn obligation_column(&self, column: &str, session: &str) -> String {
        self.ledger_texts(
            &format!("SELECT {column} FROM session_obligations WHERE session_id = ?"),
            session,
        )
        .into_iter()
        .next()
        .unwrap_or_else(|| "NULL".into())
    }

    /// `SIGKILL` the daemon (its unit's main process, so only the daemon this
    /// world started is signalled) and wait until its unit is gone, so that
    /// nothing stores a report until [`Self::start_daemon`] runs again.
    /// Returns when the signal was sent, in milliseconds since the Unix epoch.
    pub fn kill_daemon(&self, log: &mut FailureLog) -> u64 {
        let daemon_pid = unit_main_pid(&self.daemon_unit).expect("the daemon's pid");
        log.note(&format!("SIGKILL to the daemon {daemon_pid}"));
        let killed_at = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_millis(),
        )
        .expect("milliseconds fit u64");
        // SAFETY: `kill(2)` with a PID and a signal number has no memory
        // preconditions; the PID is this world's daemon, read from its unit.
        let killed = unsafe {
            libc::kill(
                libc::pid_t::try_from(daemon_pid).expect("pid"),
                libc::SIGKILL,
            )
        };
        assert_eq!(
            killed,
            0,
            "SIGKILL the daemon: {}",
            std::io::Error::last_os_error()
        );
        self.wait("the daemon's unit to go", PATIENCE, log, || {
            !unit_active(&self.daemon_unit)
                && matches!(
                    unit_property(&self.daemon_unit, "ActiveState").as_str(),
                    "inactive" | "failed" | ""
                )
        });
        if unit_property(&self.daemon_unit, "LoadState") != "not-found" {
            // A failed transient unit not yet collected keeps its name.
            let reset = systemctl(&["reset-failed"], &self.daemon_unit);
            log.output("systemctl reset-failed (daemon)", &reset);
        }
        killed_at
    }
}

/// What the tests read of a session obligation (`session_obligations`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObligationRow {
    pub management_mode: String,
    pub desired_progress: String,
    pub observed_execution: String,
    pub start_phase: String,
    pub execution_epoch: i64,
    pub process_id: Option<i64>,
    pub process_birth_identity: Option<String>,
    pub launch_surface_id: String,
}

/// Fail with the remedy when no systemd user manager answers.
pub fn require_user_manager() {
    assert!(
        ah_proc_contain::runner_env::user_manager_reachable(),
        "no systemd user manager answers (`systemctl --user show-environment`); run this test \
         in a login session with `systemd --user` (or enable lingering: `loginctl \
         enable-linger`)"
    );
}

pub fn init_repo(repo: &Path) {
    std::fs::create_dir_all(repo).expect("repo dir");
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let status = Command::new("git")
            .args(args)
            .current_dir(repo)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    }
}

pub fn wait_for(
    what: &str,
    timeout: Duration,
    log: &mut FailureLog,
    mut ready: impl FnMut() -> bool,
) {
    let deadline = Instant::now() + timeout;
    while !ready() {
        if Instant::now() >= deadline {
            log.note(&format!("timed out waiting for {what}"));
            panic!(
                "timed out waiting for {what}; log: {}",
                log.path().display()
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub fn systemctl(args: &[&str], unit: &str) -> Output {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .arg(format!("{unit}.service"))
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run systemctl")
}

pub fn unit_property(unit: &str, property: &str) -> String {
    let output = systemctl(
        &["show", &format!("--property={property}"), "--value"],
        unit,
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

pub fn unit_main_pid(unit: &str) -> Option<u32> {
    unit_property(unit, "MainPID").parse().ok().filter(|pid| *pid != 0)
}

pub fn unit_active(unit: &str) -> bool {
    systemctl(&["is-active", "--quiet"], unit).status.success()
}

/// The cgroup v2 path of `pid` (`/proc/<pid>/cgroup`, its `0::` line).
pub fn cgroup_of(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .unwrap_or_default()
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .unwrap_or_default()
        .to_string()
}

/// The start time of `pid` (`/proc/<pid>/stat` field 22), `None` once it is
/// gone or a zombie.
pub fn start_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_name = &stat[stat.rfind(')')? + 1..];
    let mut fields = after_name.split_whitespace();
    if fields.next()? == "Z" {
        return None;
    }
    fields.nth(18)?.parse().ok()
}

/// The command line of `pid`, its arguments joined by spaces.
pub fn cmdline_of(pid: u32) -> String {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .unwrap_or_default()
        .split(|byte| *byte == 0)
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}
