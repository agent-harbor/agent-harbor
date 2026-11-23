// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AQ7 / DMI-AREQ1 decision D6: on macOS the daemon is started by launchd, and a
//! daemon running as a child of a CLI is handed over to a launchd-started
//! successor before it serves a desktop request.
//!
//! `specs/Computer-Use/Computer-Use.md` § "Which process holds the grant
//! (decision D6, operator 2026-11-12)" and § "Failure modes", and
//! `specs/CLI/desktop.md` § "Daemon-mediated execution on macOS". The code
//! under test is `ah_server::launchd_start` (the launchd start, the request
//! file, the daemon-side hand-over check and the client's retry),
//! `ah_core::resident::AutostartEngine::macos_start_now` (the LaunchAgent
//! registration and the `launchctl` sequence) and
//! `ah_cli::daemon::upgrade::commit_and_drain` (the hot-upgrade hand-over of
//! `specs/Daemon-Hot-Upgrades.md`, which the successor runs).
//!
//! # What is real
//!
//! * The route's production code: the request file, the registration of the
//!   LaunchAgent plist, `launchctl print`/`bootstrap`/`kickstart` as the
//!   engine issues them, the discovery loop of `ah_server::client`, the
//!   daemon's hand-over check before a desktop request, the client's wait and
//!   single retry, and the hand-over record and drain signal of the successor.
//! * Real daemon processes: each daemon is a separate process (this test binary
//!   re-run as [`aq7_fake_daemon_process`]) holding the real instance lock,
//!   publishing a real PID file and serving the real control-socket connection
//!   loop (`serve_daemon_control_socket`) with the real desktop service.
//!
//! # Fakes, and why each is needed (mock justification)
//!
//! * [`FakeLaunchd`] answers `launchctl`. The real one is the user's own
//!   per-user launchd domain, which no test may touch: a real `bootstrap` of
//!   `com.agent-harbor.daemon` would load the user's own daemon label. The fake
//!   does what launchd does with a LaunchAgent: it reads the plist the engine
//!   wrote and starts its `ProgramArguments` with its `EnvironmentVariables`
//!   and nothing else, as a process of its own, and reports the job's pid in
//!   `print`. Its state is a file, because launchd is asked both by the client
//!   (a cold start) and by a daemon (its own hand-over), which are different
//!   processes. Each command is recorded with the pid that issued it. It is
//!   handed to the route in code; production has no switch that selects it.
//! * The daemon's desktop backend is `FakeBackend`, because the native one
//!   calls the macOS accessibility and event APIs, which need a grant and a
//!   display and would raise a permission prompt. The daemon writes each action
//!   the backend performed, with the pid that performed it, to a calls file.
//! * The daemon is not the `ah` binary: a real `ah` daemon on macOS performs
//!   desktop requests with the native backend, and selecting a fake backend in
//!   it would need the kind of switch the GA7 review removed. The daemon here
//!   runs the same hand-over (`commit_and_drain`), the same request handling
//!   (`take_launchd_request`, `predecessor_to_take_over`) that `ah server start
//!   --at-startup` runs, and the same launch check (`LaunchdIdentity`) the `ah`
//!   daemon's desktop service carries on macOS.
//!
//! Each test writes its own log under `CARGO_TARGET_TMPDIR`; a failure prints
//! the log's path and size, and the daemons' own logs sit beside it.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // test diagnostics go to the console

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_core::control_plane_wire::DesktopResponse;
use ah_core::desktop_input::{CODE_APP_BUNDLE_REQUIRED, CODE_HANDOVER_FAILED, DesktopOp};
use ah_core::resident::DAEMON_APP;
use ah_core::resident::autostart::{
    AutostartPaths, AutostartSpec, CommandOutput, CommandRunner, CommandSpec,
    parse_macos_plist_argv, parse_macos_plist_environment,
};
use ah_server::client::{EnsureDaemonOptions, ensure_daemon_running_with_spawner};
use ah_server::launchd_start::{
    LaunchdRoute, LaunchdSpawner, desktop_request_with_handover, launchd_request_path,
};
use serde::{Deserialize, Serialize};

/// The environment that makes this test binary a daemon (set only by this file).
const DAEMON_ROLE_ENV: &str = "AQ7_FAKE_DAEMON";
/// Set in the LaunchAgent's environment only: this daemon is the startup
/// service launchd runs, so it reads the launchd request, as `ah server start
/// --at-startup` does. A daemon started as a CLI child never has it.
const STARTUP_SERVICE_ENV: &str = "AQ7_STARTUP_SERVICE";
/// The harness root: the PID file, socket, calls file, fake launchd state and
/// the LaunchAgents home all live under it.
const ROOT_ENV: &str = "AQ7_ROOT";
/// Where a daemon writes its own log lines.
const DAEMON_LOG_ENV: &str = "AQ7_DAEMON_LOG";
/// The directory a fake launchd job's log goes to.
const JOB_LOG_DIR_ENV: &str = "AQ7_JOB_LOG_DIR";
/// The program the fake daemon stands for in its launch check
/// ([`Layout::program`]).
const PROGRAM_ENV: &str = "AQ7_PROGRAM";
/// The name of the daemon entry, as libtest selects it.
const DAEMON_ENTRY: &str = "aq7_fake_daemon_process";

// =============================================================================
// The paths of one harness (shared by the test and its daemons)
// =============================================================================

#[derive(Clone)]
struct Layout {
    root: PathBuf,
    log_dir: PathBuf,
    /// The program the fake daemon stands for in its launch check
    /// (`LaunchdIdentity::with_program`): an app bundle's daemon binary by
    /// default, because only the bundle's daemon may serve desktop requests
    /// (operator decision of 2026-11-21); this test binary itself, the
    /// program the LaunchAgent names, for a Mac without the app bundle. The
    /// daemon runs from this test binary's own path either way, which the
    /// unsigned build's peer attestation requires.
    program: PathBuf,
}

impl Layout {
    fn pid_file(&self) -> PathBuf {
        self.root.join("server.pid")
    }
    fn control_sock(&self) -> PathBuf {
        self.root.join("control.sock")
    }
    fn calls(&self) -> PathBuf {
        self.root.join("calls.jsonl")
    }
    fn launchd_state(&self) -> PathBuf {
        self.root.join("fake-launchd.json")
    }
    fn home(&self) -> PathBuf {
        self.root.join("home")
    }
    fn paths(&self) -> AutostartPaths {
        AutostartPaths::for_test(self.home(), None)
    }
    fn direct_spawn_marker(&self) -> PathBuf {
        self.root.join("direct-spawn-ran")
    }

    /// The LaunchAgent the route registers: this binary as the daemon, with
    /// the environment a registration carries.
    fn registration(&self) -> AutostartSpec {
        let exe = std::env::current_exe().expect("this test binary");
        AutostartSpec::new(DAEMON_APP, exe)
            .with_args([DAEMON_ENTRY, "--exact", "--nocapture", "--test-threads=1"])
            .with_environment([
                (DAEMON_ROLE_ENV.to_string(), "1".to_string()),
                (STARTUP_SERVICE_ENV.to_string(), "1".to_string()),
                (ROOT_ENV.to_string(), self.root.display().to_string()),
                (PROGRAM_ENV.to_string(), self.program.display().to_string()),
                (
                    JOB_LOG_DIR_ENV.to_string(),
                    self.log_dir.display().to_string(),
                ),
                ("HOME".to_string(), self.home().display().to_string()),
            ])
            .with_keep_alive_after_failure(true)
    }

    /// The launchd route over the fake launchd of this layout.
    fn route(&self) -> LaunchdRoute {
        let launchd: Arc<dyn CommandRunner + Send + Sync> = Arc::new(FakeLaunchd {
            layout: self.clone(),
        });
        LaunchdRoute::new(self.paths(), launchd, Some(self.registration()))
    }

    fn from_env() -> Self {
        Self {
            root: PathBuf::from(std::env::var_os(ROOT_ENV).expect("AQ7_ROOT")),
            log_dir: PathBuf::from(std::env::var_os(JOB_LOG_DIR_ENV).expect("AQ7_JOB_LOG_DIR")),
            program: std::env::var_os(PROGRAM_ENV).map_or_else(
                || std::env::current_exe().expect("this daemon's executable"),
                PathBuf::from,
            ),
        }
    }
}

// =============================================================================
// Test log
// =============================================================================

/// One log per test (AGENTS.md test-writing guidelines). On failure the path
/// and size are printed; the content stays in the file.
struct TestLog {
    path: PathBuf,
    dir: PathBuf,
    file: Mutex<std::fs::File>,
}

impl TestLog {
    fn create(name: &str) -> Arc<Self> {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("test-logs")
            .join("desktop_daemon_launchd_handover");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let stem = format!("{name}-{}", std::process::id());
        let path = dir.join(format!("{stem}.log"));
        let file = std::fs::File::create(&path).expect("create the test log");
        let daemons = dir.join(stem);
        std::fs::create_dir_all(&daemons).expect("create the daemon log directory");
        Arc::new(Self {
            path,
            dir: daemons,
            file: Mutex::new(file),
        })
    }

    fn record(&self, line: impl AsRef<str>) {
        let mut file = self.file.lock().unwrap_or_else(|poison| poison.into_inner());
        let _ = writeln!(file, "{}", line.as_ref());
        let _ = file.flush();
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
        format!(
            "test log: {} ({size} bytes); daemon logs in {}",
            self.path.display(),
            self.dir.display()
        )
    }
}

// =============================================================================
// The fake launchd
// =============================================================================

/// The fake launchd's state, kept in a file so the client and the daemons ask
/// the same launchd.
#[derive(Default, Serialize, Deserialize)]
struct LaunchdState {
    loaded: bool,
    /// When set, `bootstrap` and `kickstart` fail as launchd does when it
    /// refuses a job.
    refuse: bool,
    /// The job's processes, in start order; the last is the job.
    jobs: Vec<u32>,
    /// Every command, rendered, with the pid of the process that issued it.
    commands: Vec<(u32, String)>,
}

/// Answers `launchctl` for one per-user domain, and starts the LaunchAgent's
/// program the way launchd does. See the module comment for why it is needed.
struct FakeLaunchd {
    layout: Layout,
}

/// A lock over the state file (an exclusive directory create), so the client
/// and a daemon never interleave a read-modify-write.
struct StateLock(PathBuf);

impl StateLock {
    fn take(state: &Path) -> Self {
        let lock = state.with_extension("lock");
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::fs::create_dir(&lock).is_err() {
            assert!(
                Instant::now() < deadline,
                "the fake launchd's lock is stuck"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        Self(lock)
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

fn read_state(path: &Path) -> LaunchdState {
    std::fs::read(path)
        .ok()
        .and_then(|body| serde_json::from_slice(&body).ok())
        .unwrap_or_default()
}

fn write_state(path: &Path, state: &LaunchdState) {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(state).expect("encode")).expect("write state");
    std::fs::rename(&tmp, path).expect("publish state");
}

fn alive(pid: u32) -> bool {
    ah_server::pidfile::is_pid_alive(pid) && !ah_server::pidfile::is_zombie(pid)
}

fn answer(code: i32, stdout: impl Into<String>, stderr: impl Into<String>) -> CommandOutput {
    CommandOutput {
        code: Some(code),
        stdout: stdout.into(),
        stderr: stderr.into(),
    }
}

impl FakeLaunchd {
    fn running_pid(state: &LaunchdState) -> Option<u32> {
        state.jobs.last().copied().filter(|pid| alive(*pid))
    }

    /// Start the program of the loaded plist: its argv, its environment and
    /// nothing of the asking process's (launchd does not pass the asker's
    /// environment), detached from the asker.
    fn start_job(&self, state: &mut LaunchdState) -> Result<u32, String> {
        let plist = self.layout.paths().macos_plist_path(&DAEMON_APP);
        let plist = std::fs::read_to_string(&plist)
            .map_err(|error| format!("no plist at {}: {error}", plist.display()))?;
        let argv = parse_macos_plist_argv(&plist).ok_or("the plist has no ProgramArguments")?;
        let mut env: Vec<(OsString, OsString)> =
            vec![("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into())];
        let log = self.layout.log_dir.join(format!("launchd-job-{}.log", state.jobs.len()));
        env.push((DAEMON_LOG_ENV.into(), log.into_os_string()));
        env.extend(
            parse_macos_plist_environment(&plist)
                .into_iter()
                .map(|(key, value)| (OsString::from(key), OsString::from(value))),
        );
        let child = ah_server::spawn::spawn_detached_exact_env(
            argv.into_iter().map(OsString::from).collect(),
            env,
        )
        .map_err(|error| format!("spawn the job: {error:#}"))?;
        let pid = child.id();
        drop(child);
        state.jobs.push(pid);
        Ok(pid)
    }
}

impl CommandRunner for FakeLaunchd {
    fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput> {
        assert_eq!(
            command.program, "launchctl",
            "only launchctl goes through the seam"
        );
        let path = self.layout.launchd_state();
        let _lock = StateLock::take(&path);
        let mut state = read_state(&path);
        state.commands.push((std::process::id(), command.rendered()));
        let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
        let reply = match args.as_slice() {
            ["print-disabled", _] => answer(0, "disabled services = {\n}\n", ""),
            ["enable", _] => answer(0, "", ""),
            ["print", target] => {
                if !state.loaded {
                    answer(113, "", format!("Could not find service \"{target}\""))
                } else {
                    let mut out = format!("{target} = {{\n");
                    match Self::running_pid(&state) {
                        Some(pid) => out.push_str(&format!("\tstate = running\n\tpid = {pid}\n")),
                        None => out.push_str("\tstate = not running\n"),
                    }
                    out.push_str("}\n");
                    answer(0, out, "")
                }
            }
            ["bootstrap", _, _plist] => {
                if state.refuse {
                    answer(5, "", "Bootstrap failed: 5: Input/output error")
                } else if state.loaded {
                    answer(5, "", "Bootstrap failed: 5: service already loaded")
                } else {
                    state.loaded = true;
                    // RunAtLoad: launchd starts the job as it loads it.
                    match self.start_job(&mut state) {
                        Ok(_) => answer(0, "", ""),
                        Err(error) => answer(5, "", error),
                    }
                }
            }
            ["bootout", _] => {
                state.loaded = false;
                answer(0, "", "")
            }
            ["kickstart", target] => {
                if state.refuse || !state.loaded {
                    answer(
                        113,
                        "",
                        format!("Could not find service \"{target}\" in domain"),
                    )
                } else if Self::running_pid(&state).is_some() {
                    answer(0, "", "")
                } else {
                    match self.start_job(&mut state) {
                        Ok(_) => answer(0, "", ""),
                        Err(error) => answer(5, "", error),
                    }
                }
            }
            other => answer(64, "", format!("unexpected launchctl {other:?}")),
        };
        write_state(&path, &state);
        Ok(reply)
    }
}

// =============================================================================
// The harness
// =============================================================================

/// One isolated daemon home under a short temp directory (the socket path must
/// fit `sun_path`), with the fake launchd and the LaunchAgents directory under
/// it, and nothing of the user's.
struct Harness {
    log: Arc<TestLog>,
    _dir: tempfile::TempDir,
    layout: Layout,
    route: LaunchdRoute,
    /// Daemons this test started as CLI children; killed at the end if alive.
    cli_children: Mutex<Vec<u32>>,
}

impl Harness {
    /// A harness whose LaunchAgent names an app bundle's daemon binary.
    fn new(name: &str) -> Self {
        Self::create(name, true)
    }

    /// A harness on a Mac without the app bundle: the LaunchAgent names the
    /// build at its own path (as a Nix-store `ah` would be registered).
    fn without_app_bundle(name: &str) -> Self {
        Self::create(name, false)
    }

    fn create(name: &str, app_bundle: bool) -> Self {
        let log = TestLog::create(name);
        let dir = tempfile::Builder::new().prefix("aq7").tempdir_in("/tmp").expect("temp dir");
        let program = if app_bundle {
            dir.path()
                .join(ah_core::resident::autostart::MACOS_APP_BUNDLE_NAME)
                .join(ah_core::resident::autostart::MACOS_APP_BUNDLE_DAEMON)
        } else {
            std::env::current_exe().expect("this test binary")
        };
        let layout = Layout {
            root: dir.path().to_path_buf(),
            log_dir: log.dir.clone(),
            program,
        };
        let route = layout.route();
        log.record(format!("harness root {}", layout.root.display()));
        Self {
            log,
            _dir: dir,
            layout,
            route,
            cli_children: Mutex::new(Vec::new()),
        }
    }

    fn state(&self) -> LaunchdState {
        read_state(&self.layout.launchd_state())
    }

    fn set_refuse(&self, refuse: bool) {
        let path = self.layout.launchd_state();
        let _lock = StateLock::take(&path);
        let mut state = read_state(&path);
        state.refuse = refuse;
        write_state(&path, &state);
    }

    /// The client options: this home's PID file and socket, a short budget,
    /// and a spawn argv that would leave a marker if anything ran it (the
    /// launchd route must never run it).
    fn opts(&self) -> EnsureDaemonOptions {
        let mut opts = EnsureDaemonOptions::new(self.layout.pid_file(), self.layout.control_sock());
        opts.spawn_args = vec![
            "/bin/sh".into(),
            "-c".into(),
            format!(
                "echo spawned > '{}'",
                self.layout.direct_spawn_marker().display()
            )
            .into(),
        ];
        opts.overall_timeout = Duration::from_secs(30);
        opts
    }

    /// Start a daemon the way an `ah` of an older build does: a detached child
    /// of this process (`ah_server::spawn::spawn_detached`), without the
    /// startup-service environment. Waits for its PID file.
    fn start_cli_child_daemon(&self) -> u32 {
        let exe = std::env::current_exe().expect("this test binary");
        let log = self.log.dir.join("cli-child.log");
        let args: Vec<OsString> = vec![
            exe.into_os_string(),
            DAEMON_ENTRY.into(),
            "--exact".into(),
            "--nocapture".into(),
            "--test-threads=1".into(),
        ];
        let env: Vec<(OsString, OsString)> = vec![
            ("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into()),
            (DAEMON_ROLE_ENV.into(), "1".into()),
            (ROOT_ENV.into(), self.layout.root.clone().into_os_string()),
            // The same registration as the client's, so the hand-over's
            // launchd start does not rewrite it.
            (
                PROGRAM_ENV.into(),
                self.layout.program.clone().into_os_string(),
            ),
            (
                JOB_LOG_DIR_ENV.into(),
                self.layout.log_dir.clone().into_os_string(),
            ),
            (DAEMON_LOG_ENV.into(), log.clone().into_os_string()),
        ];
        let child =
            ah_server::spawn::spawn_detached_exact_env(args, env).expect("spawn the CLI child");
        let pid = child.id();
        drop(child); // handed to the reaper, as the CLI does
        self.cli_children.lock().expect("children").push(pid);
        self.log.record(format!("CLI-child daemon pid {pid}, log {}", log.display()));
        let named = wait_until(Duration::from_secs(30), || self.pid_file_pid() == Some(pid));
        assert!(
            named,
            "the CLI-child daemon never published its PID file; {}",
            self.log.hint()
        );
        pid
    }

    fn pid_file_pid(&self) -> Option<u32> {
        ah_server::pidfile::read_pid_file_opt(&self.layout.pid_file())
            .ok()
            .flatten()
            .map(|pf| pf.pid)
    }

    /// The actions the daemons' backends performed: `(pid, verb)`.
    fn backend_calls(&self) -> Vec<(u32, String)> {
        std::fs::read_to_string(self.layout.calls())
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .map(|call| {
                (
                    call["pid"].as_u64().unwrap_or_default() as u32,
                    call["verb"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    fn handover_record(&self) -> Option<serde_json::Value> {
        let mut path = self.layout.pid_file().into_os_string();
        path.push(".handover");
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    /// The client's connect: the discovery of `ah_server::client`, starting a
    /// missing daemon through this harness's launchd.
    async fn ensure(&self, opts: EnsureDaemonOptions) -> anyhow::Result<ah_ipc::BoxedIpcStream> {
        ensure_daemon_running_with_spawner(opts, &LaunchdSpawner::new(&self.route)).await
    }

    /// A desktop request as the `ah desktop` thin client sends it.
    async fn desktop(&self, op: &DesktopOp) -> anyhow::Result<DesktopResponse> {
        desktop_request_with_handover(&self.opts(), |opts| self.ensure(opts), "local", "", op).await
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // What launchd was asked, by whom, and what it ran: the first
            // thing to read when a hand-over did not happen. A moment first,
            // so the daemons' own logs show where they are.
            std::thread::sleep(Duration::from_secs(1));
            let state = self.state();
            self.log.record(format!("hand-over record: {:?}", self.handover_record()));
            self.log.record(format!(
                "fake launchd at failure: loaded={} jobs={:?} commands={:?}",
                state.loaded, state.jobs, state.commands
            ));
            self.log.record(format!("PID file names {:?}", self.pid_file_pid()));
        }
        let mut ours: Vec<u32> = self.cli_children.lock().map(|c| c.clone()).unwrap_or_default();
        ours.extend(self.state().jobs);
        for pid in ours {
            // Only processes this test or its fake launchd started.
            if alive(pid) {
                // SAFETY: `kill` only sends a signal to a pid this test
                // spawned (directly or through its fake launchd) and still
                // sees alive.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
        }
        if std::thread::panicking() {
            eprintln!("{}", self.log.hint());
        }
    }
}

fn wait_until(budget: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + budget;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn click() -> DesktopOp {
    DesktopOp::Click {
        x: 10.0,
        y: 20.0,
        button: "left".to_string(),
        app: None,
    }
}

/// A non-desktop request: whether the daemon answered it (an `Err` the daemon
/// sends counts; a transport failure does not).
async fn non_desktop_round_trip(stream: &mut ah_ipc::BoxedIpcStream) -> Result<(), String> {
    match ah_server::rpc::client::server_connections_on_stream(stream).await {
        Ok(_) => Ok(()),
        Err(reason) if reason.starts_with("write ") || reason.starts_with("read ") => Err(reason),
        Err(_answered) => Ok(()),
    }
}

// =============================================================================
// The tests
// =============================================================================

/// The required AQ7 test. A daemon running as a CLI child does not serve a
/// desktop request: it asks launchd for a successor, the successor takes over
/// and serves the request (the backend records the successor's pid), the old
/// daemon exits, and no "not eligible" answer exists on the way. The client
/// never runs `launchctl` for this (so it works from inside an agent's
/// sandbox): every launchd command of the hand-over comes from the old daemon.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_request_to_cli_child_daemon_hands_over_to_launchd() {
    let h = Harness::new("desktop_request_to_cli_child_daemon_hands_over_to_launchd");
    let predecessor = h.start_cli_child_daemon();
    assert_eq!(
        h.route.job_pid(),
        None,
        "launchd runs no job yet; {}",
        h.log.hint()
    );
    let commands_before = h.state().commands.len();

    let response = h
        .desktop(&click())
        .await
        .unwrap_or_else(|error| panic!("desktop request failed: {error:#}; {}", h.log.hint()));
    let message = String::from_utf8_lossy(&response.message).into_owned();
    let code = String::from_utf8_lossy(&response.code).into_owned();
    h.log.record(format!(
        "desktop reply ok={} code={code} message={message}",
        response.ok
    ));
    assert!(
        response.ok,
        "the request was refused ({code}: {message}); {}",
        h.log.hint()
    );
    assert!(
        !code.contains("eligible") && !message.contains("eligible"),
        "no eligibility answer exists: {code} {message}"
    );

    let successor = h.pid_file_pid().expect("the successor's PID file");
    assert_ne!(
        successor,
        predecessor,
        "a successor serves; {}",
        h.log.hint()
    );
    let state = h.state();
    assert_eq!(
        state.jobs,
        vec![successor],
        "the successor is the one process launchd started; {}",
        h.log.hint()
    );
    assert_eq!(
        h.route.job_pid(),
        Some(successor),
        "launchd reports the successor as its job"
    );
    assert_eq!(
        h.backend_calls(),
        vec![(successor, "click".to_string())],
        "the successor, and only it, performed the click; {}",
        h.log.hint()
    );
    let hand_over_commands = &state.commands[commands_before..];
    h.log.record(format!(
        "launchctl during the hand-over: {hand_over_commands:?}"
    ));
    assert!(
        hand_over_commands.iter().any(|(_, c)| c.contains("bootstrap")),
        "{hand_over_commands:?}"
    );
    assert!(
        hand_over_commands
            .iter()
            .filter(|(_, c)| !c.starts_with("launchctl print gui/"))
            .all(|(pid, _)| *pid == predecessor),
        "the client asked launchd itself: {hand_over_commands:?}"
    );
    assert!(
        hand_over_commands.iter().all(|(pid, _)| *pid != std::process::id()),
        "the client ran launchctl during the hand-over: {hand_over_commands:?}"
    );
    assert!(
        wait_until(Duration::from_secs(30), || !alive(predecessor)),
        "the CLI-child daemon {predecessor} did not exit after the hand-over; {}",
        h.log.hint()
    );
    let record = h.handover_record().expect("the hot-upgrade hand-over record");
    assert_eq!(record["phase"], "serving", "{record}");
    assert_eq!(record["successor_pid"], successor, "{record}");
    assert_eq!(record["predecessor_pid"], predecessor, "{record}");
    assert!(
        !h.layout.direct_spawn_marker().exists(),
        "nothing was spawned directly"
    );
    assert!(
        !launchd_request_path(&h.layout.pid_file()).exists(),
        "the successor consumed the launchd request"
    );
}

/// A cold start goes through launchd: the LaunchAgent is registered (the plist
/// written, loaded, kickstarted) and the daemon that serves is the process
/// launchd started; the client's own spawn argv never runs. A daemon launchd
/// started serves a desktop request without a hand-over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_start_goes_through_launchd_and_never_spawns_the_daemon_directly() {
    let h = Harness::new("a_cold_start_goes_through_launchd_and_never_spawns_the_daemon_directly");
    let mut stream = h
        .ensure(h.opts())
        .await
        .unwrap_or_else(|error| panic!("cold start failed: {error:#}; {}", h.log.hint()));
    non_desktop_round_trip(&mut stream)
        .await
        .unwrap_or_else(|error| panic!("the daemon did not answer: {error}; {}", h.log.hint()));

    let serving = h.pid_file_pid().expect("PID file");
    assert_eq!(h.state().jobs, vec![serving], "{}", h.log.hint());
    assert!(
        !h.layout.direct_spawn_marker().exists(),
        "the client spawned the daemon itself"
    );
    let plist = std::fs::read_to_string(h.route.plist_path()).expect("the registered plist");
    let argv = parse_macos_plist_argv(&plist).expect("ProgramArguments");
    assert_eq!(
        argv[1], DAEMON_ENTRY,
        "the registered program is the LaunchAgent's: {argv:?}"
    );
    let commands: Vec<String> = h.state().commands.into_iter().map(|(_, c)| c).collect();
    let bootstrap = commands.iter().position(|c| c.starts_with("launchctl bootstrap gui/"));
    let kickstart = commands.iter().position(|c| c.starts_with("launchctl kickstart gui/"));
    assert!(
        matches!((bootstrap, kickstart), (Some(b), Some(k)) if b < k),
        "registered, loaded, then started in the per-user domain: {commands:?}"
    );
    assert!(
        commands.iter().all(|c| !c.contains(" system")),
        "never the system domain: {commands:?}"
    );

    let reply = h.desktop(&click()).await.expect("desktop reply");
    assert!(reply.ok, "{}", String::from_utf8_lossy(&reply.message));
    assert_eq!(
        h.state().jobs,
        vec![serving],
        "a launchd daemon is not handed over"
    );
    assert_eq!(h.backend_calls(), vec![(serving, "click".to_string())]);
}

/// The operator's decision of 2026-11-21 on a Mac without the Agent Harbor
/// app bundle: the LaunchAgent names the build that asks (here this binary
/// at its own path, standing in for a Nix-store `ah`), the daemon still
/// starts through launchd (D6), and a desktop request is refused with
/// `app-bundle-required`, naming the operator's action, before the backend
/// performs anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_the_app_bundle_launchd_starts_the_daemon_and_desktop_requests_name_the_bundle() {
    let h = Harness::without_app_bundle(
        "without_the_app_bundle_launchd_starts_the_daemon_and_desktop_requests_name_the_bundle",
    );
    let mut stream = h
        .ensure(h.opts())
        .await
        .unwrap_or_else(|error| panic!("cold start failed: {error:#}; {}", h.log.hint()));
    non_desktop_round_trip(&mut stream)
        .await
        .unwrap_or_else(|error| panic!("the daemon did not answer: {error}; {}", h.log.hint()));
    let serving = h.pid_file_pid().expect("PID file");
    assert_eq!(
        h.state().jobs,
        vec![serving],
        "launchd started it; {}",
        h.log.hint()
    );
    let plist = std::fs::read_to_string(h.route.plist_path()).expect("the registered plist");
    let argv = parse_macos_plist_argv(&plist).expect("ProgramArguments");
    assert_eq!(
        PathBuf::from(&argv[0]),
        std::env::current_exe().expect("exe"),
        "the registration names the build that asked; {}",
        h.log.hint()
    );

    let reply = h.desktop(&click()).await.expect("desktop reply");
    let code = String::from_utf8_lossy(&reply.code).into_owned();
    let message = String::from_utf8_lossy(&reply.message).into_owned();
    h.log.record(format!(
        "reply: ok {} code {code} message {message}",
        reply.ok
    ));
    assert!(!reply.ok, "{}", h.log.hint());
    assert_eq!(code, CODE_APP_BUNDLE_REQUIRED, "{}", h.log.hint());
    assert!(
        message.contains("install the Agent Harbor app bundle"),
        "{message}; {}",
        h.log.hint()
    );
    assert!(h.backend_calls().is_empty(), "nothing was performed");
    assert_eq!(h.state().jobs, vec![serving], "no hand-over was asked for");
}

/// launchd refusing the start is an error that names launchd and what to
/// check, and nothing falls back to a daemon this client starts itself. A
/// hand-over launchd refuses is answered `hand-over-failed`: the old daemon
/// is left serving and performs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_launchd_failure_is_reported_and_never_falls_back_to_a_cli_child() {
    let h = Harness::new("a_launchd_failure_is_reported_and_never_falls_back_to_a_cli_child");
    h.set_refuse(true);

    let started = Instant::now();
    let error = match h.ensure(h.opts()).await {
        Ok(_) => panic!(
            "a refused launchd start produced a daemon; {}",
            h.log.hint()
        ),
        Err(error) => format!("{error:#}"),
    };
    h.log.record(format!("cold-start error: {error}"));
    assert!(
        error.contains("launchd could not start the Agent Harbor daemon"),
        "{error}"
    );
    assert!(
        error.contains("ah server autostart status"),
        "names what to check: {error}"
    );
    assert!(
        error.contains("Bootstrap failed"),
        "carries launchd's answer: {error}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "fails at once, not at the deadline"
    );
    assert!(
        !h.layout.direct_spawn_marker().exists(),
        "fell back to spawning the daemon directly"
    );
    assert!(h.state().jobs.is_empty());
    assert_eq!(h.pid_file_pid(), None, "no daemon of any kind");
    assert!(
        !launchd_request_path(&h.layout.pid_file()).exists(),
        "the unused request is removed"
    );

    // The hand-over of a CLI-child daemon fails the same way.
    let predecessor = h.start_cli_child_daemon();
    let reply = h.desktop(&click()).await.expect("the daemon answers");
    let code = String::from_utf8_lossy(&reply.code).into_owned();
    let message = String::from_utf8_lossy(&reply.message).into_owned();
    h.log.record(format!("hand-over reply: {code}: {message}"));
    assert!(!reply.ok);
    assert_eq!(code, CODE_HANDOVER_FAILED, "{message}");
    assert!(message.contains("Bootstrap failed"), "{message}");
    assert!(message.contains("nothing was performed"), "{message}");
    assert!(
        alive(predecessor),
        "a failed hand-over leaves the old daemon running"
    );
    assert_eq!(h.pid_file_pid(), Some(predecessor));
    assert!(
        h.backend_calls().is_empty(),
        "nothing was performed by anyone"
    );
    assert!(!h.layout.direct_spawn_marker().exists());
}

/// A non-desktop client of the old daemon is not lost by the hand-over, as far
/// as the hot-upgrade hand-over promises (`specs/Daemon-Hot-Upgrades.md` §
/// "Listeners Transfer, Accepted Streams Reconnect", § "Control RPC"): its
/// accepted stream ends with the old daemon, and its reconnect reaches the
/// successor without a third daemon being started.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_desktop_client_survives_the_hand_over_by_reconnecting() {
    let h = Harness::new("a_non_desktop_client_survives_the_hand_over_by_reconnecting");
    let predecessor = h.start_cli_child_daemon();
    let mut client = ah_server::ensure_daemon_running(h.opts())
        .await
        .unwrap_or_else(|error| panic!("connect to the old daemon: {error:#}; {}", h.log.hint()));
    non_desktop_round_trip(&mut client)
        .await
        .unwrap_or_else(|error| panic!("the old daemon did not answer: {error}; {}", h.log.hint()));

    let reply = h.desktop(&click()).await.expect("desktop reply");
    assert!(reply.ok, "{}", String::from_utf8_lossy(&reply.message));
    let successor = h.pid_file_pid().expect("PID file");
    assert_ne!(successor, predecessor);
    assert!(
        wait_until(Duration::from_secs(30), || !alive(predecessor)),
        "the old daemon did not exit; {}",
        h.log.hint()
    );

    let old_stream = non_desktop_round_trip(&mut client).await;
    h.log.record(format!("old stream after the hand-over: {old_stream:?}"));
    let mut reconnected = h
        .ensure(h.opts())
        .await
        .unwrap_or_else(|error| panic!("reconnect failed: {error:#}; {}", h.log.hint()));
    non_desktop_round_trip(&mut reconnected)
        .await
        .unwrap_or_else(|error| panic!("the successor did not answer: {error}; {}", h.log.hint()));
    assert_eq!(
        h.pid_file_pid(),
        Some(successor),
        "the reconnect reached the successor"
    );
    assert_eq!(
        h.state().jobs,
        vec![successor],
        "no third daemon was started"
    );
    assert!(!h.layout.direct_spawn_marker().exists());
}

// =============================================================================
// The daemon process
// =============================================================================

/// Not a test of its own: the daemon process the other tests start (as a CLI
/// child, or through the fake launchd), selected by [`DAEMON_ROLE_ENV`], which
/// only this file sets. Without it, it returns at once.
#[test]
fn aq7_fake_daemon_process() {
    if std::env::var_os(DAEMON_ROLE_ENV).is_none() {
        return;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("daemon runtime");
    let code = match runtime.block_on(daemon::run()) {
        Ok(()) => 0,
        Err(error) => {
            daemon::say(format!(
                "fake daemon {} failed: {error:#}",
                std::process::id()
            ));
            1
        }
    };
    std::process::exit(code);
}

mod daemon {
    //! The daemon: instance lock, PID file, control socket with the real
    //! connection loop and desktop service (with the launchd check), the
    //! launchd request and the hand-over of the successor, and a drain on
    //! SIGTERM.

    use super::*;
    use ah_core::desktop_input::{DesktopOutput, Grant, GrantSnapshot, RequestOutcome};
    use ah_server::desktop_input::{
        DesktopBackend, DesktopBackendError, DesktopService, DesktopServiceOptions, FakeBackend,
        LaunchIdentity, ManualClock, RateLimit, RecordingAudit, RecordingIndicator,
        ScriptedConsent,
    };
    use ah_server::launchd_start::LaunchdIdentity;
    use ah_server::pidfile::{DaemonPidFile, write_pid_file_atomic};
    use ah_server::rpc::server::{ControlPeer, serve_daemon_control_socket};
    use ah_server::test_support::NullTaskManager;
    use anyhow::{Context, Result, bail};
    use async_trait::async_trait;

    /// `FakeBackend`, writing each performed action and the acting pid to the
    /// calls file the test reads.
    struct RecordingBackend {
        inner: Arc<FakeBackend>,
        calls: PathBuf,
    }

    #[async_trait]
    impl DesktopBackend for RecordingBackend {
        fn grants(&self) -> GrantSnapshot {
            self.inner.grants()
        }

        fn request_grant(&self, grant: Grant) -> RequestOutcome {
            self.inner.request_grant(grant)
        }

        async fn act(&self, op: &DesktopOp) -> Result<DesktopOutput, DesktopBackendError> {
            let result = self.inner.act(op).await;
            if result.is_ok() {
                let line = serde_json::json!({ "pid": std::process::id(), "verb": op.verb() });
                if let Ok(mut file) =
                    std::fs::OpenOptions::new().create(true).append(true).open(&self.calls)
                {
                    let _ = writeln!(file, "{line}");
                }
            }
            result
        }
    }

    /// A line of the daemon's own log.
    pub(super) fn say(line: String) {
        match std::env::var_os(DAEMON_LOG_ENV) {
            Some(path) => {
                if let Ok(mut file) =
                    std::fs::OpenOptions::new().create(true).append(true).open(path)
                {
                    let _ = writeln!(file, "{line}");
                }
            }
            None => eprintln!("{line}"),
        }
    }

    pub(super) async fn run() -> Result<()> {
        let layout = Layout::from_env();
        let pid_file = layout.pid_file();
        let control_sock = layout.control_sock();
        let me = std::process::id();

        // The startup service's launchd request, as `ah server start
        // --at-startup` reads it.
        let mut handover = None;
        if std::env::var_os(STARTUP_SERVICE_ENV).is_some() {
            if let Some(request) = ah_cli::daemon::launchd_start::take_launchd_request(&pid_file) {
                if let Some(predecessor) =
                    ah_cli::daemon::launchd_start::predecessor_to_take_over(&pid_file, &request)
                {
                    say(format!("{me}: taking over from {predecessor}"));
                    let successor =
                        ah_cli::daemon::handover::SuccessorHandover::new(&pid_file, predecessor);
                    successor.begin();
                    ah_cli::daemon::upgrade::commit_and_drain(&successor, predecessor, &pid_file)
                        .await?;
                    handover = Some(successor);
                }
            }
        }

        let Some(lock) = ah_server::pidfile::acquire_instance_lock(
            &pid_file,
            std::time::Instant::now() + Duration::from_secs(20),
        )
        .await?
        else {
            bail!("another daemon holds the instance lock");
        };
        let _ = std::fs::remove_file(&control_sock);
        let listener = tokio::net::UnixListener::bind(&control_sock)
            .with_context(|| format!("bind {}", control_sock.display()))?;
        // The launch check the `ah` daemon's service carries on macOS, over
        // this harness's launchd.
        let launch: Arc<dyn LaunchIdentity> = Arc::new(
            LaunchdIdentity::new(layout.route(), pid_file.clone())
                .with_program(Some(layout.program.clone())),
        );
        let service = Arc::new(
            DesktopService::new(
                Arc::new(RecordingBackend {
                    inner: FakeBackend::granted(),
                    calls: layout.calls(),
                }),
                DesktopServiceOptions {
                    clock: Arc::new(ManualClock::default()),
                    audit: Arc::new(RecordingAudit::default()),
                    consent: Arc::new(ScriptedConsent::new(true)),
                    indicator: Arc::new(RecordingIndicator::default()),
                    rate: RateLimit::default(),
                },
            )
            .with_launch_identity(Some(launch)),
        );
        write_pid_file_atomic(
            &pid_file,
            &DaemonPidFile {
                pid: me,
                version: "aq7-fake-daemon".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: control_sock.clone(),
                rest: None,
                fleet: None,
                acp_sock: None,
                task_manager_sock: None,
                database: None,
                build: None,
                commit: None,
                log_file: None,
                ..Default::default()
            },
        )?;
        if let Some(successor) = &handover {
            successor.record(ah_cli::daemon::handover::HandoverPhase::Serving, None);
        }
        say(format!("{me}: serving on {}", control_sock.display()));

        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut connections = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, _) = accepted?;
                    let peer = ah_ipc::PeerProcess::of_unix_stream(&stream);
                    let control = ControlPeer::new(peer, None).with_desktop_service(Some(service.clone()));
                    connections.spawn(async move {
                        let _ = serve_daemon_control_socket(
                            Arc::new(NullTaskManager), stream, None, None, None, control, None,
                        ).await;
                    });
                }
                _ = terminate.recv() => break,
            }
        }

        // Drain, as the daemon's graceful shutdown does: stop accepting, let
        // go of the PID file and the instance lock so the successor can take
        // over, give requests in flight a moment, then exit.
        say(format!("{me}: draining"));
        drop(listener);
        if ah_server::pidfile::read_pid_file_opt(&pid_file)
            .ok()
            .flatten()
            .is_some_and(|current| current.pid == me)
        {
            let _ = std::fs::remove_file(&pid_file);
        }
        drop(lock);
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            while connections.join_next().await.is_some() {}
        })
        .await;
        connections.abort_all();
        say(format!("{me}: exiting"));
        Ok(())
    }
}
