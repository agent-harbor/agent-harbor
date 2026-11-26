// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah daemon footprint` subcommand (M11 of the Auto-Daemonization plan).
//!
//! Spawns the unified daemon, drives it through three load points
//! (`cold`, `warm`, `post_load`), and emits a JSON object with RSS, file
//! descriptors, threads, and idle CPU at each point. The numbers feed
//! the Regime A vs Regime B decision documented in
//! `specs/Auto-Daemonization.md` §_What to measure before
//! deciding_.

// Only the `FootprintArgs::run` entry point compiles on non-unix (it just
// returns an "unsupported" error). Everything else — including the helper
// imports, sampling constants, `phase_timeout`, and the counter helpers — is
// consumed strictly inside `#[cfg(unix)]` bodies. Gate them so Windows clippy
// does not flag them as dead code.
#[cfg(unix)]
use std::ffi::OsString;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use anyhow::Context;
use anyhow::{Result, anyhow};
use clap::Args;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use tokio::time::Instant;

#[cfg(unix)]
use ah_server::pidfile::{is_pid_alive, read_pid_file_opt};

/// Default number of sessions for the post-load phase.
const DEFAULT_LOAD_SESSIONS: u32 = 10;
/// CPU sample window. sysinfo needs >= MINIMUM_CPU_UPDATE_INTERVAL between
/// refreshes; 2 s is the spec-mandated window and well above the floor.
#[cfg(unix)]
const CPU_SAMPLE_WINDOW: Duration = Duration::from_secs(2);
/// Polling interval while waiting for the daemon to come up / drain.
#[cfg(unix)]
const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Default bound on every per-phase wait to keep tests tractable.
#[cfg(unix)]
const PHASE_TIMEOUT: Duration = Duration::from_secs(20);
/// Env override (in seconds) for [`PHASE_TIMEOUT`]. Integration tests set
/// this so the daemon cold-start readiness wait stays tolerant of full
/// `just test-rust` parallelism, where sqlx migrations + socket binds can
/// exceed the 20 s production default. Unset in normal `ah daemon
/// footprint` use, so production behavior is unchanged.
#[cfg(unix)]
const PHASE_TIMEOUT_ENV: &str = "AH_FOOTPRINT_PHASE_TIMEOUT_SECS";

/// Per-phase readiness bound, honoring [`PHASE_TIMEOUT_ENV`] when set.
#[cfg(unix)]
fn phase_timeout() -> Duration {
    std::env::var(PHASE_TIMEOUT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(PHASE_TIMEOUT)
}

/// Arguments for `ah daemon footprint`.
#[derive(Args, Debug, Clone)]
pub struct FootprintArgs {
    /// Emit JSON to stdout. Default is true; the flag is accepted for
    /// explicitness in scripted invocations.
    #[arg(long, default_value_t = true)]
    pub json: bool,

    /// Write the JSON report to this file instead of stdout.
    #[arg(long)]
    pub output: Option<PathBuf>,

    /// Number of sessions to drive through the daemon for the post-load
    /// phase. Defaults to 10 per the spec.
    #[arg(long = "load-sessions", default_value_t = DEFAULT_LOAD_SESSIONS)]
    pub load_sessions: u32,
}

/// One phase of the footprint measurement.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PhaseFootprint {
    pub rss_bytes: u64,
    pub fds: u64,
    pub threads: u64,
    pub idle_cpu_pct: f64,
}

/// Top-level JSON shape emitted by `ah daemon footprint --json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FootprintReport {
    pub cold: PhaseFootprint,
    pub warm: PhaseFootprint,
    pub post_load: PhaseFootprint,
}

impl FootprintArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(unix)]
        {
            run_footprint(self).await
        }
        #[cfg(not(unix))]
        {
            let _ = self;
            Err(anyhow!(
                "ah daemon footprint is not yet supported on this platform"
            ))
        }
    }
}

#[cfg(unix)]
async fn run_footprint(args: FootprintArgs) -> Result<()> {
    let report = collect_footprint(args.load_sessions).await?;
    emit_report(&report, args.output.as_deref(), args.json)
}

#[cfg(unix)]
fn emit_report(
    report: &FootprintReport,
    output: Option<&std::path::Path>,
    emit_json: bool,
) -> Result<()> {
    let json = serde_json::to_string_pretty(report).context("serializing footprint JSON")?;
    if let Some(path) = output {
        let mut file = std::fs::File::create(path)
            .with_context(|| format!("creating footprint output file {}", path.display()))?;
        file.write_all(json.as_bytes())
            .with_context(|| format!("writing footprint output to {}", path.display()))?;
        file.write_all(b"\n").ok();
        return Ok(());
    }

    if emit_json {
        // Direct stdout write: this is a user-facing CLI command.
        #[allow(clippy::disallowed_methods)]
        {
            println!("{json}");
        }
    } else {
        // Human-readable summary plus JSON, for interactive use.
        let summary = format_human(report);
        #[allow(clippy::disallowed_methods)]
        {
            println!("{summary}");
            println!("{json}");
        }
    }
    Ok(())
}

#[cfg(unix)]
fn format_human(report: &FootprintReport) -> String {
    fn line(label: &str, p: &PhaseFootprint) -> String {
        format!(
            "{label:>10}: rss={:>8} KiB  fds={:>4}  threads={:>3}  idle_cpu={:.2}%",
            p.rss_bytes / 1024,
            p.fds,
            p.threads,
            p.idle_cpu_pct,
        )
    }
    format!(
        "Daemon footprint:\n{}\n{}\n{}",
        line("cold", &report.cold),
        line("warm", &report.warm),
        line("post_load", &report.post_load),
    )
}

#[cfg(unix)]
async fn collect_footprint(load_sessions: u32) -> Result<FootprintReport> {
    let env = FootprintEnv::new()?;

    let runner = if std::env::var(ah_server::client::INPROC_ENV_VAR).is_ok() {
        DaemonRunner::start_inproc(&env).await?
    } else {
        DaemonRunner::start_subprocess(&env).await?
    };

    let result = collect_with_runner(&env, &runner, load_sessions).await;

    runner.shutdown().await;
    result
}

/// Bundle of paths + temp dir guard used by the footprint measurement.
#[cfg(unix)]
struct FootprintEnv {
    _tmp: tempfile::TempDir,
    pid_file: PathBuf,
    control_sock: PathBuf,
    task_manager_sock: PathBuf,
    recordings_dir: PathBuf,
    acp_sock: PathBuf,
    webui_pid_file: PathBuf,
}

#[cfg(unix)]
impl FootprintEnv {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir().context("creating footprint tmpdir")?;
        let pid_file = tmp.path().join("daemon.pid");
        let control_sock = tmp.path().join("daemon.sock");
        let task_manager_sock = tmp.path().join("tm.sock");
        let recordings_dir = tmp.path().join("recordings");
        let acp_sock = tmp.path().join("acp.sock");
        let webui_pid_file = tmp.path().join("webui.pid");
        std::fs::create_dir_all(&recordings_dir).context("creating recordings dir")?;
        Ok(Self {
            _tmp: tmp,
            pid_file,
            control_sock,
            task_manager_sock,
            recordings_dir,
            acp_sock,
            webui_pid_file,
        })
    }
}

#[cfg(unix)]
enum DaemonRunner {
    Subprocess {
        child: tokio::sync::Mutex<Option<std::process::Child>>,
        pid: u32,
    },
    InProc {
        shutdown: tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        handle: tokio::sync::Mutex<Option<std::thread::JoinHandle<Result<()>>>>,
        pid: u32,
        pid_file: PathBuf,
        control_sock: PathBuf,
        task_manager_sock: PathBuf,
    },
}

#[cfg(unix)]
impl DaemonRunner {
    fn pid(&self) -> u32 {
        match self {
            DaemonRunner::Subprocess { pid, .. } => *pid,
            DaemonRunner::InProc { pid, .. } => *pid,
        }
    }

    async fn start_subprocess(env: &FootprintEnv) -> Result<Self> {
        let exe = std::env::current_exe().context("locating current executable")?;
        let spawn_args: Vec<OsString> = vec![
            "daemon".into(),
            "serve".into(),
            "--daemon-child".into(),
            "--pid-file".into(),
            env.pid_file.clone().into(),
            "--control-sock".into(),
            env.control_sock.clone().into(),
            "--task-manager-sock".into(),
            env.task_manager_sock.clone().into(),
            "--recordings-dir".into(),
            env.recordings_dir.clone().into(),
            "--acp-sock".into(),
            env.acp_sock.clone().into(),
            "--webui-pid-file".into(),
            env.webui_pid_file.clone().into(),
            "--rest-port".into(),
            "0".into(),
            "--idle-timeout".into(),
            "300".into(),
        ];

        let mut cmd = std::process::Command::new(&exe);
        cmd.args(&spawn_args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());

        // The daemon defaults to inheriting AH_DAEMON_PID_FILE etc; we pass
        // explicit flags so the daemon binds the temp paths regardless of
        // the user's environment.
        let child = cmd.spawn().context("spawning daemon child for footprint")?;
        let pid = child.id();

        wait_for_pid_file_with_tm_sock(&env.pid_file, phase_timeout()).await?;

        Ok(DaemonRunner::Subprocess {
            child: tokio::sync::Mutex::new(Some(child)),
            pid,
        })
    }

    async fn start_inproc(env: &FootprintEnv) -> Result<Self> {
        let serve_args = super::ServeArgs {
            idle_timeout: Some(300),
            daemon_child: false,
            pid_file: Some(env.pid_file.clone()),
            control_sock: Some(env.control_sock.clone()),
            rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            rest_port: Some(0),
            no_rest: false,
            webui_pid_file: Some(env.webui_pid_file.clone()),
            acp_sock: Some(env.acp_sock.clone()),
            no_acp: false,
            task_manager_sock: Some(env.task_manager_sock.clone()),
            no_recording: false,
            recordings_dir: Some(env.recordings_dir.clone()),
            remote_server: None,
            target_tokens_per_sec: None,
            upgrade_from: None,
        };
        // The complete daemon future legitimately contains borrowed store
        // helpers whose concrete lifetimes are local to individual request
        // futures. Requiring that opaque aggregate future to be `Send` through
        // `tokio::spawn` over-constrains those higher-ranked borrows and can make
        // an otherwise valid release build fail with "Send is not general
        // enough". The footprint harness only needs concurrency, not migration
        // between executor threads, so host it on a dedicated current-thread
        // runtime and construct/poll the non-Send future inside that thread.
        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
        let handle = std::thread::Builder::new()
            .name("ah-footprint-daemon".to_string())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .context("building in-process footprint runtime")?;
                runtime.block_on(async move {
                    tokio::select! {
                        result = serve_args.run() => result,
                        _ = shutdown_rx => Ok(()),
                    }
                })
            })
            .context("spawning in-process footprint runtime")?;

        wait_for_pid_file_with_tm_sock(&env.pid_file, phase_timeout()).await?;

        Ok(DaemonRunner::InProc {
            shutdown: tokio::sync::Mutex::new(Some(shutdown)),
            handle: tokio::sync::Mutex::new(Some(handle)),
            pid: std::process::id(),
            pid_file: env.pid_file.clone(),
            control_sock: env.control_sock.clone(),
            task_manager_sock: env.task_manager_sock.clone(),
        })
    }

    async fn shutdown(&self) {
        match self {
            DaemonRunner::Subprocess { child, pid } => {
                let mut guard = child.lock().await;
                if let Some(mut c) = guard.take() {
                    unsafe {
                        libc::kill(*pid as libc::pid_t, libc::SIGTERM);
                    }
                    let deadline = Instant::now() + Duration::from_secs(5);
                    loop {
                        match c.try_wait() {
                            Ok(Some(_)) => break,
                            Ok(None) if Instant::now() >= deadline => {
                                let _ = c.kill();
                                let _ = c.wait();
                                break;
                            }
                            Ok(None) => tokio::time::sleep(POLL_INTERVAL).await,
                            Err(_) => break,
                        }
                    }
                }
            }
            DaemonRunner::InProc {
                shutdown,
                handle,
                pid_file,
                control_sock,
                task_manager_sock,
                ..
            } => {
                if let Some(sender) = shutdown.lock().await.take() {
                    let _ = sender.send(());
                }
                if let Some(thread) = handle.lock().await.take() {
                    // Joining can briefly block while dropping the server
                    // future. Keep that blocking wait off the caller's runtime.
                    let _ = tokio::task::spawn_blocking(move || thread.join()).await;
                }
                let _ = std::fs::remove_file(pid_file);
                let _ = std::fs::remove_file(control_sock);
                let _ = std::fs::remove_file(task_manager_sock);
            }
        }
    }
}

#[cfg(unix)]
async fn collect_with_runner(
    env: &FootprintEnv,
    runner: &DaemonRunner,
    load_sessions: u32,
) -> Result<FootprintReport> {
    let pid = runner.pid();

    // Cold: measure as soon as the daemon is responsive. The 2-s sample
    // window doubles as a settle delay before we drive any sessions.
    let cold = measure_phase(pid).await?;

    // Warm: drive exactly one session through the daemon's task_manager
    // socket and let it close (which finalizes the recording).
    drive_one_session(env, runner, "footprint-warm").await?;
    wait_for_idle(pid).await;
    let warm = measure_phase(pid).await?;

    // Post-load: drive `load_sessions` more sessions in sequence.
    for i in 0..load_sessions {
        let session_id = format!("footprint-load-{i}");
        drive_one_session(env, runner, &session_id).await?;
    }
    wait_for_idle(pid).await;
    let post_load = measure_phase(pid).await?;

    Ok(FootprintReport {
        cold,
        warm,
        post_load,
    })
}

#[cfg(unix)]
async fn drive_one_session(
    env: &FootprintEnv,
    runner: &DaemonRunner,
    session_id: &str,
) -> Result<()> {
    use ah_rest_api_contract::{SessionEvent, SessionStatus};

    let mut client = match runner {
        DaemonRunner::Subprocess { .. } => ah_server::recorder::DaemonSessionClient::open(
            session_id.to_string(),
            env.pid_file.clone(),
            env.control_sock.clone(),
            // The daemon is already up and our spawn args are unused;
            // pass a non-empty placeholder so `ensure_daemon_running`'s
            // contract is honored if a respawn is somehow needed.
            vec![std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ah")).into()],
            Vec::new(),
        ),
        DaemonRunner::InProc {
            pid_file,
            control_sock,
            task_manager_sock,
            ..
        } => {
            let pid_file = pid_file.clone();
            let control_sock = control_sock.clone();
            let task_manager_sock = task_manager_sock.clone();
            let recordings_dir = env.recordings_dir.clone();
            let inproc = move |_opts: ah_server::client::EnsureDaemonOptions| {
                let pid_file = pid_file.clone();
                let control_sock = control_sock.clone();
                let task_manager_sock = task_manager_sock.clone();
                let recordings_dir = recordings_dir.clone();
                let fut: std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>> =
                    Box::pin(async move {
                        // Already-running daemon: nothing to spawn.
                        let _ = (pid_file, control_sock, task_manager_sock, recordings_dir);
                        Ok(())
                    });
                fut
            };
            ah_server::recorder::DaemonSessionClient::open_for_tests(
                session_id.to_string(),
                env.pid_file.clone(),
                env.control_sock.clone(),
                inproc,
            )
        }
    };

    client
        .send(SessionEvent::status(SessionStatus::Running, 1))
        .await
        .with_context(|| format!("sending Running event for {session_id}"))?;
    client
        .send(SessionEvent::status(SessionStatus::Completed, 2))
        .await
        .with_context(|| format!("sending Completed event for {session_id}"))?;
    client.close().await.with_context(|| format!("closing session {session_id}"))?;
    Ok(())
}

#[cfg(unix)]
async fn wait_for_idle(pid: u32) {
    // Brief drain delay so any post-disconnect aggregator work settles
    // before the next CPU sample. Bounded; never blocks indefinitely.
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if !is_pid_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(unix)]
async fn measure_phase(pid: u32) -> Result<PhaseFootprint> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

    let mut system = System::new();
    let target = Pid::from_u32(pid);

    // First refresh: prime the cpu_usage baseline.
    // `ah daemon footprint` measures the daemon's memory and CPU once, on request:
    // sysinfo's sampling is what it reports, and it is not a per-session check (RA-M6).
    #[allow(clippy::disallowed_methods)]
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::everything(),
    );

    tokio::time::sleep(CPU_SAMPLE_WINDOW).await;

    // Second refresh: cpu_usage now reflects the sampling window.
    // `ah daemon footprint` measures the daemon's memory and CPU once, on request:
    // sysinfo's sampling is what it reports, and it is not a per-session check (RA-M6).
    #[allow(clippy::disallowed_methods)]
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::everything(),
    );

    let process = system
        .process(target)
        .ok_or_else(|| anyhow!("daemon pid {pid} not visible to sysinfo"))?;

    let rss_bytes = process.memory();
    let idle_cpu_pct = process.cpu_usage() as f64;

    let threads = count_threads(pid)?;
    let fds = count_fds(pid)?;

    Ok(PhaseFootprint {
        rss_bytes,
        fds,
        threads,
        idle_cpu_pct,
    })
}

#[cfg(target_os = "linux")]
fn count_threads(pid: u32) -> Result<u64> {
    let path = PathBuf::from(format!("/proc/{pid}/task"));
    let entries = std::fs::read_dir(&path)
        .with_context(|| format!("reading thread directory {}", path.display()))?;
    Ok(entries.filter(|e| e.is_ok()).count() as u64)
}

#[cfg(target_os = "macos")]
fn count_threads(pid: u32) -> Result<u64> {
    // sysinfo's Process::tasks() returns child threads on macOS for newer
    // versions. For 0.32 macOS, fall back to a 1 lower-bound — the daemon
    // always has at least one thread, and the count goes into a JSON
    // report consumed by humans for triage.
    let _ = pid;
    Ok(1)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn count_threads(pid: u32) -> Result<u64> {
    let _ = pid;
    Ok(1)
}
// The non-unix fallback is intentionally omitted: `count_threads` is only
// reached from `measure_phase`, which is `#[cfg(unix)]`.

// Counting open FDs cross-platform is intentionally minimal: /proc/{pid}/fd
// is the canonical Linux source; macOS would need libproc; Windows uses
// GetProcessHandleCount but the daemon is Unix-only today, so we report 0.
//
// On Linux an unreadable directory is an error, not a count of 0: the kernel
// refuses it for a non-dumpable daemon (APR-AREQ6, a daemon started with
// `AH_LOGIN_AUTO_PROVISION=1`), even to its own user, and a report of 0 fds
// would be taken for a measurement.
#[cfg(target_os = "linux")]
fn count_fds(pid: u32) -> Result<u64> {
    let path = PathBuf::from(format!("/proc/{pid}/fd"));
    match std::fs::read_dir(&path) {
        Ok(entries) => Ok(entries.filter(|e| e.is_ok()).count() as u64),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Err(anyhow!(
            "the daemon's open file descriptors cannot be counted: {} is refused \
             ({error}): the daemon is non-dumpable, as one that provisions \
             approval surfaces is (AH_LOGIN_AUTO_PROVISION=1 in its \
             environment); measure it without that setting",
            path.display()
        )),
        Err(error) => {
            Err(error).with_context(|| format!("reading the fd directory {}", path.display()))
        }
    }
}

// Only `measure_phase` (unix-only) calls this, so no Windows fallback is
// needed — restrict the non-linux path to unix hosts.
#[cfg(all(unix, not(target_os = "linux")))]
fn count_fds(pid: u32) -> Result<u64> {
    let _ = pid;
    Ok(0)
}

#[cfg(unix)]
async fn wait_for_pid_file_with_tm_sock(path: &std::path::Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(Some(parsed)) = read_pid_file_opt(path) {
            if parsed.task_manager_sock.is_some() && is_pid_alive(parsed.pid) {
                return Ok(());
            }
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    Err(anyhow!(
        "timed out waiting for daemon PID file with task_manager_sock at {}",
        path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue `2026-11-17-a-client-cannot-tell-that-a-non-dumpable-daemon-runs-its-own-package`:
    /// a non-dumpable daemon's fd count is reported as unavailable, with the
    /// reason, instead of as 0. A process's own fds are always countable.
    /// Without `CAP_SYS_PTRACE` the kernel refuses the non-dumpable child's
    /// `/proc/<pid>/fd`; a privileged run can read it and counts it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_non_dumpable_daemons_fd_count_is_an_error_not_zero() {
        assert!(count_fds(std::process::id()).expect("own fds") > 0);
        let mut child = std::process::Command::new("/proc/self/exe")
            .args([
                "--exact",
                "daemon::footprint::tests::helper_non_dumpable_wait",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn helper");
        // The helper prints its marker once it is non-dumpable; the read is
        // bounded so a helper that never prints cannot hang the test.
        let stdout = child.stdout.take().expect("helper stdout");
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::BufRead;
            let ready = std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
                .any(|line| line.contains("NONDUMPABLE"));
            let _ = sender.send(ready);
        });
        let ready = receiver.recv_timeout(Duration::from_secs(60)).unwrap_or(false);
        let counted = count_fds(child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert!(ready, "the helper became non-dumpable");
        let status = std::fs::read_to_string("/proc/self/status").expect("own status");
        let effective = status
            .lines()
            .find_map(|line| line.strip_prefix("CapEff:"))
            .and_then(|caps| u64::from_str_radix(caps.trim(), 16).ok())
            .expect("CapEff");
        // capability(7): CAP_SYS_PTRACE is capability number 19.
        if effective & (1 << 19) == 0 {
            let error = counted.expect_err("a refused fd directory is not a count");
            assert!(format!("{error:#}").contains("non-dumpable"), "{error:#}");
        } else {
            assert!(counted.expect("a privileged run reads it") > 0);
        }
    }

    /// Helper process for [`a_non_dumpable_daemons_fd_count_is_an_error_not_zero`]:
    /// becomes non-dumpable, says so, and waits until its stdin closes.
    /// Ignored, so it never runs on its own.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "helper process of a_non_dumpable_daemons_fd_count_is_an_error_not_zero"]
    fn helper_non_dumpable_wait() {
        use std::io::{Read, Write};
        // SAFETY: `prctl(PR_SET_DUMPABLE)` takes only integer arguments and
        // touches no memory of this process.
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) }, 0);
        let mut stdout = std::io::stdout();
        stdout.write_all(b"\nNONDUMPABLE\n").expect("write marker");
        stdout.flush().expect("flush marker");
        let mut sink = String::new();
        let _ = std::io::stdin().read_to_string(&mut sink);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn inproc_runner_shutdown_joins_thread_and_cleans_runtime_files() {
        let tmp = tempfile::tempdir().expect("footprint runner tmpdir");
        let pid_file = tmp.path().join("daemon.pid");
        let control_sock = tmp.path().join("daemon.sock");
        let task_manager_sock = tmp.path().join("task-manager.sock");
        for path in [&pid_file, &control_sock, &task_manager_sock] {
            std::fs::write(path, b"test").expect("create runtime file");
        }

        let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
        let handle = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build test runtime");
            runtime.block_on(async move {
                let _ = shutdown_rx.await;
                Ok(())
            })
        });
        let runner = DaemonRunner::InProc {
            shutdown: tokio::sync::Mutex::new(Some(shutdown)),
            handle: tokio::sync::Mutex::new(Some(handle)),
            pid: std::process::id(),
            pid_file: pid_file.clone(),
            control_sock: control_sock.clone(),
            task_manager_sock: task_manager_sock.clone(),
        };

        tokio::time::timeout(Duration::from_secs(2), runner.shutdown())
            .await
            .expect("shutdown should not block the caller runtime");

        for path in [pid_file, control_sock, task_manager_sock] {
            assert!(!path.exists(), "{} should be removed", path.display());
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn footprint_report_round_trips_through_serde() {
        let report = FootprintReport {
            cold: PhaseFootprint {
                rss_bytes: 12_345_678,
                fds: 32,
                threads: 8,
                idle_cpu_pct: 0.05,
            },
            warm: PhaseFootprint {
                rss_bytes: 14_000_000,
                fds: 35,
                threads: 8,
                idle_cpu_pct: 0.04,
            },
            post_load: PhaseFootprint {
                rss_bytes: 18_000_000,
                fds: 40,
                threads: 9,
                idle_cpu_pct: 0.05,
            },
        };
        let json = serde_json::to_string(&report).unwrap();
        let restored: FootprintReport = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, report);
    }
}
