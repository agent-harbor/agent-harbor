// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A substrate backend that runs each job as a host process tree.
//!
//! The process is described by an argv *builder*, so the same machinery
//! serves the real `local-sandbox` substrate (the daemon installs a builder
//! that wraps the job in `ah sandbox …`, see
//! `ah_cli::sandbox_jobs`) and tests of the manager itself.
//!
//! Containment (spec § Crash and restart, § cleanupToken):
//!
//! - The launcher is the leader of a fresh process group, so teardown can
//!   signal the whole tree.
//! - On Linux it gets `PR_SET_PDEATHSIG(SIGTERM)`: if the serving process dies,
//!   the launcher is told to shut down (the `ah sandbox` supervisor
//!   forwards that into its delegated cgroup scope). The spawn happens on one
//!   dedicated, never-exiting thread because the parent-death signal fires
//!   when the *forking thread* exits, and runtime worker threads may be
//!   retired.
//! - Every job's environment carries `AH_SANDBOX_JOB_ID` (the owner tag). The
//!   cleanup-token teardown kills the recorded, start-time-verified launcher
//!   and additionally sweeps same-user processes carrying the tag, which covers
//!   the create-then-crash-before-record window of R1.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use ah_rest_api_contract::sandbox_jobs::{SandboxCleanupOutcome, SandboxSubstrate};
use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::{CommandStatus, JobControl, JobExit, SpawnSpec, SpawnedJob, SubstrateBackend};

/// Environment variable carrying the job id (owner tag) into every job.
pub const JOB_ID_ENV: &str = "AH_SANDBOX_JOB_ID";
/// Environment variable carrying the job name into every job.
pub const JOB_NAME_ENV: &str = "AH_SANDBOX_JOB_NAME";

/// Builds the launcher argv for a job. `argv[0]` is the program.
pub type ArgvBuilder = Arc<dyn Fn(&SpawnSpec) -> Result<Vec<OsString>> + Send + Sync>;

/// Decoded `cleanupToken` payload for process-backed substrates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProcessCleanupPayload {
    pub job_id: String,
    #[serde(default)]
    pub pid: Option<u32>,
    /// Kernel start time of `pid` (Linux `/proc/<pid>/stat` field 22), used to
    /// refuse killing a recycled pid.
    #[serde(default)]
    pub start_time: Option<u64>,
}

/// See module docs.
pub struct ProcessSubstrateBackend {
    substrate: SandboxSubstrate,
    isolation: Vec<String>,
    argv_builder: ArgvBuilder,
    spawner: Spawner,
}

impl ProcessSubstrateBackend {
    /// Create a backend for `substrate` whose jobs are launched by
    /// `argv_builder`. `isolation` is advertised in the capability manifest.
    pub fn new(
        substrate: SandboxSubstrate,
        isolation: Vec<String>,
        argv_builder: ArgvBuilder,
    ) -> Result<Self> {
        Ok(Self {
            substrate,
            isolation,
            argv_builder,
            spawner: Spawner::start()?,
        })
    }
}

#[async_trait]
impl SubstrateBackend for ProcessSubstrateBackend {
    fn substrate(&self) -> SandboxSubstrate {
        self.substrate
    }

    fn isolation(&self) -> Vec<String> {
        self.isolation.clone()
    }

    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnedJob> {
        let argv = (self.argv_builder)(&spec)?;
        let (program, args) = argv.split_first().ok_or_else(|| anyhow!("empty launcher argv"))?;
        write_workload_env(&spec.workload_env_path, &spec.workload_env)?;
        let spawned = self.spawn_launcher(&spec, program, args).await;
        if spawned.is_err() {
            let _ = std::fs::remove_file(&spec.workload_env_path);
        }
        spawned
    }

    async fn cleanup_from_token(
        &self,
        payload: &serde_json::Value,
        grace: Duration,
    ) -> Result<SandboxCleanupOutcome> {
        let payload: ProcessCleanupPayload =
            serde_json::from_value(payload.clone()).context("malformed cleanup payload")?;
        let payload_for_blocking = payload.clone();
        tokio::task::spawn_blocking(move || teardown_from_payload(&payload_for_blocking, grace))
            .await
            .context("cleanup task panicked")?
    }
}

/// Write the workload environment a launcher reads
/// ([`SpawnSpec::workload_env_path`]): a JSON object of names to values, in a
/// file created new with mode 0600, so a stale or planted file is refused
/// rather than reused, and a link at its path is never followed.
pub(super) fn write_workload_env(
    path: &std::path::Path,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("creating the workload environment file {}", path.display()))?;
    file.write_all(&serde_json::to_vec(env)?)
        .and_then(|()| file.sync_all())
        .with_context(|| format!("writing the workload environment file {}", path.display()))
}

impl ProcessSubstrateBackend {
    async fn spawn_launcher(
        &self,
        spec: &SpawnSpec,
        program: &OsString,
        args: &[OsString],
    ) -> Result<SpawnedJob> {
        let mut cmd = std::process::Command::new(program);
        cmd.args(args).env_clear().envs(&spec.env);
        start_in_working_directory(&mut cmd, spec);
        cmd.stdin(if spec.stdin.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(open_log(&spec.stdout_path)?)
        .stderr(open_log(&spec.stderr_path)?);
        configure_containment(&mut cmd);

        let mut child = self.spawner.spawn(cmd).await?;
        let pid = child.id();
        let start_time = process_start_time(pid);

        if let Some(input) = spec.stdin.clone() {
            if let Some(mut stdin) = child.stdin.take() {
                // A job that never reads stdin must not wedge the launch, so
                // feed it from a detached thread; EOF follows the drop.
                std::thread::Builder::new()
                    .name(format!("sbj-stdin-{pid}"))
                    .spawn(move || {
                        use std::io::Write as _;
                        let _ = stdin.write_all(input.as_bytes());
                    })
                    .context("spawning stdin writer thread")?;
            }
        }

        let command_status_path = spec.command_status_path.clone();
        let workload_env_path = spec.workload_env_path.clone();
        let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
        let (reaped_tx, reaped_rx) = tokio::sync::watch::channel(false);
        std::thread::Builder::new()
            .name(format!("sbj-wait-{pid}"))
            .spawn(move || {
                let waited = child.wait();
                // The launcher removes it once read; one that died first did not.
                let _ = std::fs::remove_file(&workload_env_path);
                let exit = match waited {
                    Ok(status) => JobExit {
                        command: CommandStatus::read_beside(&command_status_path, status),
                        ..JobExit::from_status(status)
                    },
                    Err(e) => JobExit {
                        exit_code: None,
                        detail: Some(format!("waiting for job process failed: {e}")),
                        command: None,
                    },
                };
                let _ = reaped_tx.send(true);
                let _ = exit_tx.send(exit);
            })
            .context("spawning job wait thread")?;

        let payload = ProcessCleanupPayload {
            job_id: spec.job_id.clone(),
            pid: Some(pid),
            start_time,
        };
        Ok(SpawnedJob {
            cleanup_payload: serde_json::to_value(&payload)?,
            control: Arc::new(ProcessJobControl {
                pid,
                job_id: spec.job_id.clone(),
                reaped: reaped_rx,
            }),
            exit: exit_rx,
        })
    }
}

fn open_log(path: &std::path::Path) -> Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening job log {}", path.display()))
}

/// Start the launcher in the job's working directory: in the directory the
/// server's gate opened ([`SpawnSpec::opened_working_directory`]) by
/// `fchdir` on that descriptor between fork and exec, so the launcher starts
/// in the directory that was checked whatever its path names by then; else (a
/// directory the server made) by its path.
fn start_in_working_directory(cmd: &mut std::process::Command, spec: &SpawnSpec) {
    #[cfg(unix)]
    if let Some(opened) = &spec.opened_working_directory {
        use std::os::fd::AsRawFd as _;
        use std::os::unix::process::CommandExt as _;
        let held = Arc::clone(&opened.fd);
        // SAFETY: fchdir is async-signal-safe; `held` keeps the descriptor
        // open until the command is dropped.
        unsafe {
            cmd.pre_exec(move || {
                if libc::fchdir(held.as_raw_fd()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        return;
    }
    cmd.current_dir(&spec.working_directory);
}

#[cfg(unix)]
fn configure_containment(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt as _;
    cmd.process_group(0);
    #[cfg(target_os = "linux")]
    {
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: only async-signal-safe libc calls between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    libc::SIGTERM as libc::c_ulong,
                    0,
                    0,
                    0,
                ) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                // The parent may have died between fork and prctl.
                if libc::getppid() != parent {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
    }
}

#[cfg(not(unix))]
fn configure_containment(_cmd: &mut std::process::Command) {}

/// A single long-lived thread that performs every `fork/exec`, so the
/// parent-death signal is tied to a thread that lives as long as the process.
struct Spawner {
    tx: std_mpsc::Sender<(
        std::process::Command,
        tokio::sync::oneshot::Sender<std::io::Result<std::process::Child>>,
    )>,
}

impl Spawner {
    fn start() -> Result<Self> {
        let (tx, rx) = std_mpsc::channel::<(
            std::process::Command,
            tokio::sync::oneshot::Sender<std::io::Result<std::process::Child>>,
        )>();
        std::thread::Builder::new()
            .name("sandbox-job-spawner".into())
            .spawn(move || {
                while let Ok((mut cmd, reply)) = rx.recv() {
                    let _ = reply.send(cmd.spawn());
                }
            })
            .context("starting sandbox-job spawner thread")?;
        Ok(Self { tx })
    }

    async fn spawn(&self, cmd: std::process::Command) -> Result<std::process::Child> {
        let program = cmd.get_program().to_owned();
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        self.tx
            .send((cmd, reply_tx))
            .map_err(|_| anyhow!("sandbox-job spawner thread is gone"))?;
        reply_rx
            .await
            .map_err(|_| anyhow!("sandbox-job spawner dropped the request"))?
            .with_context(|| format!("spawning job launcher {}", PathBuf::from(program).display()))
    }
}

struct ProcessJobControl {
    pid: u32,
    job_id: String,
    reaped: tokio::sync::watch::Receiver<bool>,
}

#[async_trait]
impl JobControl for ProcessJobControl {
    async fn terminate(&self, grace: Duration) {
        let mut reaped = self.reaped.clone();
        if *reaped.borrow() {
            return;
        }
        signal_group(self.pid, Signal::Term);
        if tokio::time::timeout(grace, reaped.wait_for(|r| *r)).await.is_err() {
            tracing::warn!(
                job_id = %self.job_id,
                pid = self.pid,
                "sandbox job ignored SIGTERM for the grace period; force-killing its process group"
            );
            signal_group(self.pid, Signal::Kill);
            // SIGKILL cannot be ignored; bound the wait anyway so a D-state
            // process cannot wedge the destroy path forever.
            let _ = tokio::time::timeout(Duration::from_secs(30), reaped.wait_for(|r| *r)).await;
        }
        // Stragglers that left the process group (setsid) still carry the
        // owner tag.
        let job_id = self.job_id.clone();
        let _ = tokio::task::spawn_blocking(move || kill_tagged_processes(&job_id)).await;
    }
}

#[derive(Clone, Copy)]
enum Signal {
    Term,
    Kill,
}

#[cfg(unix)]
fn signal_group(pgid: u32, sig: Signal) {
    let signo = match sig {
        Signal::Term => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
    };
    // SAFETY: plain syscalls; ESRCH (already gone) is the expected idempotent case.
    unsafe {
        libc::kill(pgid as libc::pid_t, signo);
        libc::kill(-(pgid as libc::pid_t), signo);
    }
}

/// Windows has no process groups to signal; `taskkill /T` walks the process
/// tree from the launcher instead (`/F` for the forced stage). See
/// <https://learn.microsoft.com/windows-server/administration/windows-commands/taskkill>.
#[cfg(windows)]
fn signal_group(pid: u32, sig: Signal) {
    let mut cmd = std::process::Command::new("taskkill");
    cmd.args(["/PID", &pid.to_string(), "/T"]);
    if matches!(sig, Signal::Kill) {
        cmd.arg("/F");
    }
    // Failure (already exited) is the expected idempotent case.
    let _ = cmd
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(not(any(unix, windows)))]
fn signal_group(_pgid: u32, _sig: Signal) {}

/// Kernel start time of `pid` in clock ticks since boot (Linux only).
pub fn process_start_time(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // `comm` (field 2) may contain spaces/parens; fields after the last ')'
        // are space separated, starting with field 3 (state).
        let rest = &stat[stat.rfind(')')? + 1..];
        rest.split_whitespace().nth(19)?.parse().ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only probes existence/permission.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Kill every same-user process whose environment carries
/// `AH_SANDBOX_JOB_ID=<job_id>`. Returns how many were signalled.
fn kill_tagged_processes(job_id: &str) -> usize {
    #[cfg(target_os = "linux")]
    {
        let needle = format!("{JOB_ID_ENV}={job_id}");
        let me = std::process::id();
        let mut killed = 0;
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return 0;
        };
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if pid == me {
                continue;
            }
            // Unreadable environ (other users, kernel threads) is skipped.
            let Ok(environ) = std::fs::read(format!("/proc/{pid}/environ")) else {
                continue;
            };
            if environ.split(|b| *b == 0).any(|var| var == needle.as_bytes()) {
                // SAFETY: plain syscall.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
                killed += 1;
            }
        }
        killed
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = job_id;
        0
    }
}

/// Token-only teardown (no ledger entry, no live handle): R5/R7.
fn teardown_from_payload(
    payload: &ProcessCleanupPayload,
    grace: Duration,
) -> Result<SandboxCleanupOutcome> {
    let mut freed = false;
    if let (Some(pid), Some(recorded)) = (payload.pid, payload.start_time) {
        // Only act on the exact process we launched: a recycled pid has a
        // different start time.
        if process_start_time(pid) == Some(recorded) {
            signal_group(pid, Signal::Term);
            let deadline = std::time::Instant::now() + grace;
            while pid_alive(pid) && process_start_time(pid) == Some(recorded) {
                if std::time::Instant::now() >= deadline {
                    signal_group(pid, Signal::Kill);
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            freed = true;
        }
    }
    if kill_tagged_processes(&payload.job_id) > 0 {
        freed = true;
    }
    Ok(if freed {
        SandboxCleanupOutcome::Freed
    } else {
        SandboxCleanupOutcome::AlreadyFreed
    })
}
