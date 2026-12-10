// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real daemon's in-place hand-over (`specs/Daemon-Hot-Upgrades.md`
//! § "In-place hand-over (macOS)", operator decision 2026-11-20).
//!
//! The daemon runs from an app bundle's daemon binary
//! (`<root>/Agent Harbor.app/Contents/Resources/cli/ah`, a copy of this
//! build's `ah`), which a test updates in place (a new file renamed over the
//! path) before handing it over. On macOS the hand-over is the public one:
//! `ah server activate-installed-version` naming the bundle's binary, which
//! starts nothing and asks the daemon to exec in place. Elsewhere activation
//! keeps the overlapping hand-over, so the test asks for the in-place one
//! through the library the macOS coordinator uses
//! (`ah_server::exec_handover::hand_over_in_place`); the daemon side is the
//! same on every Unix.
//!
//! No test reaches launchd: nothing here runs `launchctl`.
//!
//! Each test writes its own log; a failure names it and the evidence
//! directory.

#![cfg(unix)]

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_cli::daemon::{DaemonPidFile, read_pid_file_opt};
use ah_process_output::ReliableOutput;
use ah_server::exec_handover::{ExecStage, read_exec_record};

#[path = "common/in_place_handover.rs"]
mod in_place_handover;
#[cfg(target_os = "macos")]
use in_place_handover::warm;
use in_place_handover::{canonical, identity_executable};

struct Env {
    root: PathBuf,
    pid_file: PathBuf,
    control_sock: PathBuf,
    activation_store: PathBuf,
    bundle_bin: PathBuf,
    daemon_log: PathBuf,
    log_path: PathBuf,
    log: std::fs::File,
}

impl Env {
    fn new(test_name: &str) -> Self {
        let root = PathBuf::from("/tmp").join(format!(
            "ahei-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros()
                % 1_000_000_000
        ));
        for dir in [
            "home",
            "ah-home",
            "run",
            "recordings",
            "xdg-state",
            "xdg-data",
            "xdg-config",
            "xdg-cache",
        ] {
            std::fs::create_dir_all(root.join(dir)).expect("dir");
        }
        let log_path = root.join(format!("{test_name}.log"));
        let log = std::fs::File::create(&log_path).expect("log");
        let bundle_bin = in_place_handover::bundle_daemon_bin(&root);
        let env = Self {
            pid_file: root.join("ah-home").join("server.pid"),
            control_sock: root.join("run").join("ctl.sock"),
            activation_store: root.join("activation-store"),
            bundle_bin,
            daemon_log: root.join("daemon.log"),
            root,
            log_path,
            log,
        };
        env.update_bundle_in_place();
        env
    }

    /// Install this build's `ah` as the bundle's daemon binary: a new file
    /// renamed over the path, as an app update replaces it.
    fn update_bundle_in_place(&self) {
        in_place_handover::update_bundle_in_place(&self.bundle_bin);
    }

    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.env("HOME", self.root.join("home"))
            .env("AH_HOME", self.root.join("ah-home"))
            .env("XDG_STATE_HOME", self.root.join("xdg-state"))
            .env("XDG_DATA_HOME", self.root.join("xdg-data"))
            .env("XDG_CONFIG_HOME", self.root.join("xdg-config"))
            .env("XDG_CACHE_HOME", self.root.join("xdg-cache"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("AH_SOCKET_DIR", self.root.join("run"))
            .env("AH_RECORDINGS_DIR", self.root.join("recordings"))
            .env(
                "AH_DAEMON_DB_PATH",
                self.root.join("ah-home").join("daemon.sqlite"),
            )
            .env("AH_DAEMON_PID_FILE", &self.pid_file)
            .env("AH_DAEMON_CONTROL_SOCK", &self.control_sock)
            .env("AH_ACTIVATION_STORE", &self.activation_store)
            .env("AH_LOG_FILE", &self.daemon_log)
            .env("AH_FS_RECONCILE_ENABLED", "0")
            .env("AH_LEAK_GC_ENABLED", "0")
            .env("RUST_LOG", "info")
            .env_remove("TMUX")
            .env_remove("AH_BIN")
            .env_remove("AH_DAEMON_PAYLOAD_VERSION")
            .env_remove(ah_server::exec_handover::TEST_FAULT_ENV)
            .stdin(Stdio::null());
        cmd
    }

    fn log(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.log, "{}", line.as_ref());
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
        format!(
            "log: {} ({size} bytes); daemon log: {}; evidence dir: {}",
            self.log_path.display(),
            self.daemon_log.display(),
            self.root.display()
        )
    }

    /// Start the daemon from the bundle, as its job (this test is its parent,
    /// as launchd would be).
    fn start_daemon(&self, extra_env: &[(&str, &str)]) -> Daemon {
        self.start_daemon_from(&self.bundle_bin.clone(), extra_env)
    }

    /// Start the daemon from `program` (the bundle's binary, or another build).
    fn start_daemon_from(&self, program: &Path, extra_env: &[(&str, &str)]) -> Daemon {
        let mut cmd = self.command(program);
        cmd.args([
            "server",
            "start",
            "--no-access-point-loop",
            "--daemon-child",
            "--idle-timeout",
            "600",
            "--rest-port",
            "0",
            "--no-acp",
            "--pid-file",
        ])
        .arg(&self.pid_file)
        .arg("--control-sock")
        .arg(&self.control_sock)
        .arg("--task-manager-sock")
        .arg(self.root.join("run").join("tm.sock"))
        .arg("--recordings-dir")
        .arg(self.root.join("recordings"));
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        cmd.stdout(std::fs::File::create(self.root.join("daemon.stdout.log")).expect("log"));
        cmd.stderr(std::fs::File::create(self.root.join("daemon.stderr.log")).expect("log"));
        let child = cmd.spawn().expect("start the daemon");
        let daemon = Daemon { child };
        let pid = daemon.child.id();
        self.wait_for_pid_file(Duration::from_secs(120), |pf| pf.pid == pid);
        daemon
    }

    fn wait_for_pid_file(
        &self,
        timeout: Duration,
        accept: impl Fn(&DaemonPidFile) -> bool,
    ) -> DaemonPidFile {
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(Some(pf)) = read_pid_file_opt(&self.pid_file) {
                if accept(&pf) {
                    return pf;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {}; {}",
                self.pid_file.display(),
                self.hint()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The public macOS activation of the bundle's binary.
    #[cfg(target_os = "macos")]
    fn activate_bundle(&mut self, daemon_bin: &Path, installed_dir: &Path) -> std::process::Output {
        let mut cmd = self.command(assert_cmd::cargo::cargo_bin!("ah"));
        cmd.args(in_place_handover::activation_args(
            daemon_bin,
            installed_dir,
            &self.activation_store,
            &self.pid_file,
        ))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let output = cmd.reliable_output().expect("run the activation");
        self.log(format!(
            "activation: {:?}\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        output
    }
}

struct Daemon {
    child: Child,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What the looping clients saw.
#[derive(Default)]
struct Seen {
    control_ok: usize,
    rest_ok: usize,
    errors: Vec<String>,
    /// The longest a request waited for its answer (connect to answer), by
    /// client.
    slowest_control: Duration,
    slowest_rest: Duration,
}

/// Clients connecting to the control socket (one request each) and to the
/// REST listener (`GET /healthz`) in a tight loop, one connection at a time.
struct Clients {
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Seen>>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Clients {
    fn start(control_sock: &Path, rest_port: u16) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let mut threads = Vec::new();
        {
            let (stop, seen, sock) = (stop.clone(), seen.clone(), control_sock.to_path_buf());
            threads.push(std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                while !stop.load(Ordering::SeqCst) {
                    let began = Instant::now();
                    let answer = runtime.block_on(async {
                        let mut stream =
                            tokio::time::timeout(Duration::from_secs(30), ah_ipc::connect(&sock))
                                .await
                                .map_err(|_| "control connect timed out".to_string())?
                                .map_err(|e| format!("control connect: {e} ({:?})", e.kind()))?;
                        match tokio::time::timeout(
                            Duration::from_secs(60),
                            ah_server::rpc::client::server_connections_on_stream(&mut stream),
                        )
                        .await
                        {
                            Err(_) => Err("control request timed out".to_string()),
                            // Any answer of the daemon counts; only a broken
                            // exchange is a failure.
                            Ok(Err(e)) if e.starts_with("write") || e.starts_with("read") => {
                                Err(format!("control exchange: {e}"))
                            }
                            Ok(_) => Ok(()),
                        }
                    });
                    let took = began.elapsed();
                    let mut seen = seen.lock().unwrap();
                    seen.slowest_control = seen.slowest_control.max(took);
                    match answer {
                        Ok(()) => seen.control_ok += 1,
                        Err(e) => seen.errors.push(e),
                    }
                }
            }));
        }
        {
            let (stop, seen) = (stop.clone(), seen.clone());
            threads.push(std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let began = Instant::now();
                    let answer = (|| -> Result<(), String> {
                        let mut stream = std::net::TcpStream::connect(("127.0.0.1", rest_port))
                            .map_err(|e| format!("rest connect: {e} ({:?})", e.kind()))?;
                        stream
                            .set_read_timeout(Some(Duration::from_secs(60)))
                            .map_err(|e| e.to_string())?;
                        stream
                            .write_all(
                                b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
                            )
                            .map_err(|e| format!("rest write: {e}"))?;
                        let mut status = String::new();
                        BufReader::new(stream)
                            .read_line(&mut status)
                            .map_err(|e| format!("rest read: {e}"))?;
                        if status.starts_with("HTTP/1.1 ") {
                            Ok(())
                        } else {
                            Err(format!("rest answer {status:?}"))
                        }
                    })();
                    let took = began.elapsed();
                    let mut seen = seen.lock().unwrap();
                    seen.slowest_rest = seen.slowest_rest.max(took);
                    match answer {
                        Ok(()) => seen.rest_ok += 1,
                        Err(e) => seen.errors.push(e),
                    }
                }
            }));
        }
        Self {
            stop,
            seen,
            threads,
        }
    }

    fn run_on(&self, more: usize) {
        let total = |s: &Seen| s.control_ok.min(s.rest_ok);
        let target = total(&self.seen.lock().unwrap()) + more;
        let deadline = Instant::now() + Duration::from_secs(120);
        while total(&self.seen.lock().unwrap()) < target && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn finish(mut self) -> Seen {
        self.stop.store(true, Ordering::SeqCst);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

/// Hand the daemon over in place to the bundle's (updated) binary: on macOS
/// through `ah server activate-installed-version`, elsewhere through the
/// library that command uses. `Ok(())` when the new build serves.
fn hand_over(env: &mut Env, pid: u32) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let bin = env.bundle_bin.clone();
        let dir = bin.parent().expect("cli dir").to_path_buf();
        let output = env.activate_bundle(&bin, &dir);
        let _ = pid;
        if output.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let outcome = ah_server::exec_handover::hand_over_in_place(
            &env.pid_file,
            pid,
            &env.bundle_bin,
            ah_server::exec_handover::InPlaceBudgets {
                take: Duration::from_secs(60),
                total: Duration::from_secs(300),
            },
        );
        env.log(format!("hand-over: {outcome:?}"));
        match outcome {
            Ok(ah_server::exec_handover::InPlaceOutcome::Serving) => Ok(()),
            Ok(other) => Err(format!(
                "{other:?}: the previous build was run again in place"
            )),
            Err(error) => Err(format!("{error:#}")),
        }
    }
}

/// Requirement (2): the daemon execs the new build under the same pid (it
/// stays the job its parent started), republishes its PID file, and clients
/// looping on the control socket and the REST listener across the exec are
/// never refused nor find the socket missing. On macOS this is the public
/// activation, which starts no process of its own.
#[test]
fn the_daemon_execs_in_place_keeping_its_pid_and_refusing_no_connection() {
    let mut env = Env::new("the_daemon_execs_in_place_keeping_its_pid_and_refusing_no_connection");
    let daemon = env.start_daemon(&[]);
    let pid = daemon.child.id();
    let before = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    let rest_port = before.rest.as_ref().expect("REST endpoint").port;
    let clients = Clients::start(&env.control_sock, rest_port);
    clients.run_on(5);
    env.update_bundle_in_place();
    let outcome = hand_over(&mut env, pid);
    env.log(format!("outcome: {outcome:?}"));
    clients.run_on(10);
    let seen = clients.finish();
    env.log(format!(
        "control ok {}, rest ok {}, errors {:?}",
        seen.control_ok, seen.rest_ok, seen.errors
    ));
    assert!(outcome.is_ok(), "{outcome:?}; {}", env.hint());
    assert!(
        seen.errors.is_empty(),
        "a client was refused or cut: {:?}; {}",
        seen.errors,
        env.hint()
    );
    let after = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    assert_eq!(after.pid, pid, "the pid is kept; {}", env.hint());
    assert_ne!(
        after.started_at, before.started_at,
        "the new image republished it"
    );
    assert_eq!(
        after.rest, before.rest,
        "the REST listener was passed, not rebound"
    );
    assert_eq!(after.control_sock, before.control_sock);
    let record = read_exec_record(&env.pid_file).expect("the hand-over record");
    assert_eq!(record.stage, ExecStage::Serving, "{}", env.hint());
    let mut daemon = daemon;
    assert!(
        matches!(daemon.child.try_wait(), Ok(None)),
        "the daemon process (the job) still runs; {}",
        env.hint()
    );
    let _ = std::fs::remove_dir_all(&env.root);
}

/// Requirement (1) on the real daemon: a new build that fails to start runs
/// the previous build in place (same pid, still serving); on macOS the
/// activation reports it and restores the previous pointer.
#[test]
fn a_daemon_build_that_fails_to_start_runs_the_previous_build_in_place() {
    let mut env = Env::new("a_daemon_build_that_fails_to_start_runs_the_previous_build_in_place");
    let daemon = env.start_daemon(&[(ah_server::exec_handover::TEST_FAULT_ENV, "fail-startup")]);
    let pid = daemon.child.id();
    let before = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    let rest_port = before.rest.as_ref().expect("REST endpoint").port;
    let clients = Clients::start(&env.control_sock, rest_port);
    clients.run_on(5);
    env.update_bundle_in_place();
    let outcome = hand_over(&mut env, pid);
    env.log(format!("outcome: {outcome:?}"));
    clients.run_on(10);
    let seen = clients.finish();
    env.log(format!(
        "control ok {}, rest ok {}, errors {:?}",
        seen.control_ok, seen.rest_ok, seen.errors
    ));
    let error = outcome.expect_err("the hand-over fell back");
    assert!(
        error.contains("previous build was run again in place"),
        "{error}; {}",
        env.hint()
    );
    assert!(seen.errors.is_empty(), "{:?}; {}", seen.errors, env.hint());
    let after = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    assert_eq!(after.pid, pid);
    let record = read_exec_record(&env.pid_file).expect("record");
    assert!(
        matches!(record.stage, ExecStage::FallbackServing { .. }),
        "{:?}; {}",
        record.stage,
        env.hint()
    );
    let _ = std::fs::remove_dir_all(&env.root);
}

/// Requirement (5), refusal: on macOS an activation whose daemon binary is
/// in the activation store (not the signed bundle's) is refused with the
/// operator's action named, and the daemon is left alone: same pid, no
/// request, no exec.
#[cfg(target_os = "macos")]
#[test]
fn macos_activation_of_an_activation_store_build_is_refused_naming_the_operator_action() {
    let mut env = Env::new(
        "macos_activation_of_an_activation_store_build_is_refused_naming_the_operator_action",
    );
    let daemon = env.start_daemon(&[]);
    let pid = daemon.child.id();
    let store = ah_activation_store::ActivationStore::open(&env.activation_store).expect("store");
    let version = ah_activation_store::VersionId::new("v2".to_string()).expect("version");
    let staged = store.stage_version(version.clone()).expect("stage");
    std::fs::create_dir_all(staged.path().join("bin")).expect("bin");
    std::fs::copy(
        assert_cmd::cargo::cargo_bin!("ah"),
        staged.path().join("bin/ah"),
    )
    .expect("copy");
    let root = staged.commit().expect("commit");
    // The activation runs the target's `--version` (15 s bound) before it
    // decides; the first exec of this freshly copied debug build can take
    // longer than that on a loaded Mac (its first-launch assessment), which
    // an installed, signed build has had at install. Pay it here, as the
    // test of the non-bundle daemon does.
    warm(&root.join("bin/ah"));
    let output = env.activate_bundle(&root.join("bin/ah"), &root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{}", env.hint());
    assert!(stderr.contains("activation store"), "{stderr}");
    assert!(
        stderr.contains("install or update the signed Agent Harbor app bundle"),
        "{stderr}"
    );
    assert!(stderr.contains("then rerun"), "{stderr}");
    let after = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    assert_eq!(after.pid, pid, "the daemon is untouched");
    assert!(
        read_exec_record(&env.pid_file).is_none(),
        "no hand-over happened"
    );
    assert!(
        !ah_server::exec_handover::exec_request_path(&env.pid_file).exists(),
        "no request was written"
    );
    let _ = std::fs::remove_dir_all(&env.root);
}

/// Defects 1 and 2 of the AQ7 review on the real daemon. After a new build
/// failed to start in place and the previous build serves:
///
/// * the daemon identifies itself by (and its sessions run, through
///   `AH_BIN`) the retained copy of the previous build, which stays on disk
///   and runs;
/// * an activation of the same failed file is refused before anything
///   happens;
/// * a restart of the registered program after a crash, and the startup
///   service's start at login or boot (`--at-startup`), find the failed build
///   at the bundle path and run the retained previous build instead;
/// * once a different build is installed in the bundle, its activation from
///   that state succeeds and the known-bad record is cleared.
#[test]
fn a_failed_build_left_by_a_fallback_never_serves_after_a_crash_or_at_startup() {
    let mut env =
        Env::new("a_failed_build_left_by_a_fallback_never_serves_after_a_crash_or_at_startup");
    let fault = env.root.join("fault");
    let fault_env = format!("file:{}", fault.display());
    let bundle = env.bundle_bin.to_string_lossy().into_owned();
    let daemon_env = [
        (ah_server::exec_handover::TEST_FAULT_ENV, fault_env.as_str()),
        ("AH_BIN", bundle.as_str()),
    ];
    let mut daemon = env.start_daemon(&daemon_env);
    let pid = daemon.child.id();
    std::fs::write(&fault, "fail-startup").expect("fault");
    env.update_bundle_in_place();
    let outcome = hand_over(&mut env, pid);
    env.log(format!("outcome: {outcome:?}"));
    let error = outcome.expect_err("the hand-over fell back");
    assert!(
        error.contains("previous build was run again in place"),
        "{error}; {}",
        env.hint()
    );
    let retained_dir = canonical(&ah_server::exec_handover::previous_build_dir(&env.pid_file));
    let known_bad = ah_server::exec_handover::read_known_bad(&env.pid_file).expect("known bad");
    env.log(format!("known bad: {known_bad:?}"));
    let after = env.wait_for_pid_file(Duration::from_secs(30), |pf| {
        pf.pid == pid && identity_executable(pf).parent() == Some(retained_dir.as_path())
    });
    let retained = identity_executable(&after);
    assert_eq!(retained, canonical(&known_bad.good.path), "{}", env.hint());
    let version = Command::new(&retained)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run the retained build");
    assert!(
        version.success(),
        "the program sessions start through AH_BIN runs; {}",
        env.hint()
    );

    // The same failed file again: refused, the daemon untouched.
    let error = hand_over(&mut env, pid).expect_err("refused");
    assert!(error.contains("already failed"), "{error}; {}", env.hint());
    env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);

    // A crash: the registered program is started again.
    let _ = daemon.child.kill();
    let _ = daemon.child.wait();
    drop(daemon);
    let daemon = env.start_daemon(&daemon_env);
    let restarted = daemon.child.id();
    let pf = env.wait_for_pid_file(Duration::from_secs(60), |pf| pf.pid == restarted);
    assert_eq!(
        identity_executable(&pf),
        canonical(&known_bad.good.path),
        "the restart runs the retained previous build, not the failed one; {}",
        env.hint()
    );
    drop(daemon);

    // The startup service at login or boot (run at startup is off here, so
    // it exits 0 after deciding): the failed build execs the retained one,
    // which makes the decision.
    let mut cmd = env.command(&env.bundle_bin);
    cmd.args([
        "server",
        "start",
        "--no-access-point-loop",
        "--at-startup",
        "--pid-file",
    ])
    .arg(&env.pid_file)
    .arg("--control-sock")
    .arg(&env.control_sock)
    .env(ah_server::exec_handover::TEST_FAULT_ENV, &fault_env)
    .env("AH_BIN", &bundle)
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let output = cmd.reliable_output().expect("run the startup service");
    let stderr = String::from_utf8_lossy(&output.stderr);
    env.log(format!(
        "--at-startup: {:?}\nstderr: {stderr}",
        output.status
    ));
    assert!(output.status.success(), "{}", env.hint());
    assert!(
        stderr.contains("failed to start in place earlier"),
        "the failed build recognised itself; {}",
        env.hint()
    );
    assert!(
        stderr.contains("running as the retained previous build"),
        "the retained previous build made the start; {}",
        env.hint()
    );

    // A different, working build is installed in the bundle.
    std::fs::remove_file(&fault).expect("remove the fault");
    let daemon = env.start_daemon(&daemon_env);
    let pid = daemon.child.id();
    env.update_bundle_in_place();
    let outcome = hand_over(&mut env, pid);
    env.log(format!("later activation: {outcome:?}"));
    assert!(outcome.is_ok(), "{outcome:?}; {}", env.hint());
    let pf = env.wait_for_pid_file(Duration::from_secs(30), |pf| {
        pf.pid == pid && identity_executable(pf) == canonical(&env.bundle_bin)
    });
    assert_eq!(pf.pid, pid);
    assert!(
        ah_server::exec_handover::read_known_bad(&env.pid_file).is_none(),
        "{}",
        env.hint()
    );
    assert!(!retained_dir.exists(), "{}", env.hint());
    assert!(
        !retained.exists(),
        "the retained copy is removed; {}",
        env.hint()
    );
    drop(daemon);
    let _ = std::fs::remove_dir_all(&env.root);
}

/// The operator's decision of 2026-11-21, "never displace the bundle", in its
/// narrowed form: an activation-store build is refused only when it would hand
/// over a daemon that runs the app bundle's daemon binary (the test above). A
/// daemon of another build (a Mac without the app bundle, where nix-darwin or
/// Home Manager activations run) is handed over in place to it.
#[cfg(target_os = "macos")]
#[test]
fn macos_activation_of_an_activation_store_build_hands_over_a_non_bundle_daemon() {
    let mut env =
        Env::new("macos_activation_of_an_activation_store_build_hands_over_a_non_bundle_daemon");
    let program = env.root.join("bin/ah");
    std::fs::create_dir_all(program.parent().expect("parent")).expect("bin");
    std::fs::copy(assert_cmd::cargo::cargo_bin!("ah"), &program).expect("copy");
    warm(&program);
    let daemon = env.start_daemon_from(&program, &[]);
    let pid = daemon.child.id();
    let store = ah_activation_store::ActivationStore::open(&env.activation_store).expect("store");
    let version = ah_activation_store::VersionId::new("v2".to_string()).expect("version");
    let staged = store.stage_version(version).expect("stage");
    std::fs::create_dir_all(staged.path().join("bin")).expect("bin");
    std::fs::copy(
        assert_cmd::cargo::cargo_bin!("ah"),
        staged.path().join("bin/ah"),
    )
    .expect("copy");
    let root = staged.commit().expect("commit");
    warm(&root.join("bin/ah"));
    let output = env.activate_bundle(&root.join("bin/ah"), &root);
    assert!(
        output.status.success(),
        "{}; {}",
        String::from_utf8_lossy(&output.stderr),
        env.hint()
    );
    let target = root.join("bin/ah");
    let after = env.wait_for_pid_file(Duration::from_secs(60), |pf| {
        pf.pid == pid
            && ah_server::current_build::payload_identity_executable(&pf.version)
                .and_then(|exe| exe.canonicalize().ok())
                == target.canonicalize().ok()
    });
    assert_eq!(after.pid, pid, "handed over in place; {}", env.hint());
    let record = read_exec_record(&env.pid_file).expect("record");
    assert_eq!(record.stage, ExecStage::Serving, "{}", env.hint());
    drop(daemon);
    let _ = std::fs::remove_dir_all(&env.root);
}

/// How long a client connected across an in-place exec may wait for its
/// answer: the drain, the exec and the new image's startup up to its accept
/// loops, with the slow startup steps (the VM launchers' probes, the
/// sandbox-job manager) deferred. Measured on a loaded macOS host (load 20 to
/// 35) with the deferral: see the AQ7 entry of the milestone and
/// `specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)", "Answering
/// first". It stays below the 15 s the forced-slow `tart --version` probe
/// alone costs, so a start that waits for that probe again fails.
const ANSWER_FIRST_BOUND: Duration = Duration::from_secs(12);

/// The startup-step timings of every daemon image in `daemon_log`, one line
/// each (`<time> <message> step=… elapsed_ms=…`), for the test's log.
fn startup_step_timings(daemon_log: &Path) -> String {
    let raw = std::fs::read_to_string(daemon_log).unwrap_or_default();
    let mut out = String::new();
    for line in raw.lines() {
        // Strip the ANSI colours of the log's text format.
        let mut plain = String::with_capacity(line.len());
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                for c in chars.by_ref() {
                    if c == 'm' {
                        break;
                    }
                }
            } else {
                plain.push(c);
            }
        }
        if [
            "startup step",
            "startup complete",
            "how this daemon image started",
            "draining before the exec",
            "no request in flight",
        ]
        .iter()
        .any(|needle| plain.contains(needle))
        {
            out.push_str(&plain);
            out.push('\n');
        }
    }
    out
}

/// Task 2 of the AQ7 review: the image started by an in-place exec answers
/// first. With `tart --version` forced slow (a fake `tart` on the daemon's
/// `PATH` that never answers, so its probe costs its full 15 s timeout),
/// clients looping on the control socket and the REST listener across the
/// exec each get their answer within [`ANSWER_FIRST_BOUND`]: the new image
/// adopts its listeners and serves before the slow steps finish, which run in
/// the background. The per-step timings of both images go to the test's log.
#[test]
fn the_exec_d_image_answers_before_its_slow_startup_steps_finish() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut env = Env::new("the_exec_d_image_answers_before_its_slow_startup_steps_finish");
    let slow_tools = env.root.join("slow-tools");
    std::fs::create_dir_all(&slow_tools).expect("dir");
    let tart = slow_tools.join("tart");
    std::fs::write(&tart, "#!/bin/sh\nexec sleep 600\n").expect("fake tart");
    std::fs::set_permissions(&tart, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let path = format!(
        "{}:{}",
        slow_tools.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let daemon = env.start_daemon(&[
        ("PATH", path.as_str()),
        // The loaded host's new image may take minutes without the deferral;
        // the hand-over must not fall back for that.
        ("AH_DAEMON_EXEC_READY_TIMEOUT_SECS", "600"),
    ]);
    let pid = daemon.child.id();
    let before = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    let rest_port = before.rest.as_ref().expect("REST endpoint").port;
    let clients = Clients::start(&env.control_sock, rest_port);
    clients.run_on(5);
    let warmed_up = {
        let seen = clients.seen.lock().unwrap();
        (seen.slowest_control, seen.slowest_rest)
    };
    {
        // Only what crosses the exec counts.
        let mut seen = clients.seen.lock().unwrap();
        seen.slowest_control = Duration::ZERO;
        seen.slowest_rest = Duration::ZERO;
    }
    env.update_bundle_in_place();
    #[cfg(target_os = "macos")]
    warm(&env.bundle_bin);
    let outcome = hand_over(&mut env, pid);
    env.log(format!("outcome: {outcome:?}"));
    let after = env.wait_for_pid_file(Duration::from_secs(300), |pf| {
        pf.pid == pid && pf.started_at != before.started_at
    });
    clients.run_on(10);
    let seen = clients.finish();
    let timings = startup_step_timings(&env.daemon_log);
    env.log(format!(
        "before the exec, slowest answers: control {:?}, rest {:?}",
        warmed_up.0, warmed_up.1
    ));
    env.log(format!(
        "across the exec: control ok {}, rest ok {}, slowest control {:?}, slowest rest {:?}, errors {:?}",
        seen.control_ok, seen.rest_ok, seen.slowest_control, seen.slowest_rest, seen.errors
    ));
    env.log(format!("startup steps of both images:\n{timings}"));
    assert!(outcome.is_ok(), "{outcome:?}; {}", env.hint());
    assert_eq!(after.pid, pid, "{}", env.hint());
    assert!(
        seen.errors.is_empty(),
        "a client was refused or cut: {:?}; {}",
        seen.errors,
        env.hint()
    );
    assert!(
        seen.slowest_control <= ANSWER_FIRST_BOUND && seen.slowest_rest <= ANSWER_FIRST_BOUND,
        "a client waited longer than {ANSWER_FIRST_BOUND:?} for its answer across the exec \
         (control {:?}, rest {:?}): the new image answered only after its slow startup steps; {}",
        seen.slowest_control,
        seen.slowest_rest,
        env.hint()
    );
    let mut daemon = daemon;
    assert!(
        matches!(daemon.child.try_wait(), Ok(None)),
        "{}",
        env.hint()
    );
    drop(daemon);
    // The log, with the measured timings, outlives the test's root (and the
    // test-suite wrapper's temporary directory) where the crate's test logs
    // are kept.
    let kept_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/daemon_exec_in_place");
    let _ = std::fs::create_dir_all(&kept_dir);
    let _ = std::fs::copy(
        &env.log_path,
        kept_dir.join(format!(
            "the_exec_d_image_answers_before_its_slow_startup_steps_finish-{}.log",
            std::process::id()
        )),
    );
    let _ = std::fs::remove_dir_all(&env.root);
}

/// The environment a running process of this user was started with
/// (`ps -E`, which reads it from the kernel: for an exec'd image, the
/// environment of that exec), as ` KEY=VALUE` words after its command.
#[cfg(target_os = "macos")]
fn process_environment(pid: u32) -> String {
    let output = Command::new("/bin/ps")
        .args(["-wwE", "-o", "command=", "-p"])
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run ps");
    format!(" {}", String::from_utf8_lossy(&output.stdout).trim_end())
}

/// The environment of the image exec'd in place
/// (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)", "The new
/// image's environment"): it is the daemon's own, not the coordinator's. Its
/// `PATH` is the one the daemon ran with (OD-18 of `specs/Live-Upgrades.md`:
/// the hand-over leaves the host-tool fingerprint of its identity as it was),
/// even though the activation ran with another `PATH`; only what names the
/// build it now runs, the installed-version directory (`AH_RUNTIME_ROOT`) and
/// the store (`AH_ACTIVATION_STORE`), is replaced, by the values the
/// activation wrote into the private request file; and the old image's
/// payload stamp is not carried.
#[cfg(target_os = "macos")]
#[test]
fn the_exec_d_image_runs_with_the_daemons_environment_and_the_published_runtime_root() {
    let mut env = Env::new(
        "the_exec_d_image_runs_with_the_daemons_environment_and_the_published_runtime_root",
    );
    let daemon_tools = env.root.join("daemon-tools");
    let coordinator_tools = env.root.join("coordinator-tools");
    let old_root = env.root.join("old-runtime-root");
    for dir in [&daemon_tools, &coordinator_tools, &old_root] {
        std::fs::create_dir_all(dir).expect("dir");
    }
    let base_path = std::env::var("PATH").unwrap_or_default();
    let daemon_path = format!("{}:{base_path}", daemon_tools.display());
    let coordinator_path = format!("{}:{base_path}", coordinator_tools.display());
    let old_root_text = old_root.to_string_lossy().into_owned();
    let old_store = env.root.join("old-store").to_string_lossy().into_owned();
    let daemon = env.start_daemon(&[
        ("PATH", daemon_path.as_str()),
        ("AH_RUNTIME_ROOT", old_root_text.as_str()),
        ("AH_ACTIVATION_STORE", old_store.as_str()),
        ("AH_DAEMON_PAYLOAD_VERSION", "stamped-by-the-spawner"),
    ]);
    let pid = daemon.child.id();
    let before = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    let before_env = process_environment(pid);
    env.log(format!("before: {before:?}\nenvironment: {before_env}"));
    assert!(
        before_env.contains(&format!(" PATH={daemon_path}")),
        "the daemon runs with its own PATH: {before_env}; {}",
        env.hint()
    );

    env.update_bundle_in_place();
    warm(&env.bundle_bin);
    let installed_dir = env.bundle_bin.parent().expect("cli dir").to_path_buf();
    let mut cmd = env.command(assert_cmd::cargo::cargo_bin!("ah"));
    cmd.args(in_place_handover::bundle_activation_args(
        &env.bundle_bin,
        &env.activation_store,
        &env.pid_file,
    ))
    .env("PATH", &coordinator_path)
    .env("AH_RUNTIME_ROOT", env.root.join("coordinator-root"))
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let output = cmd.reliable_output().expect("run the activation");
    env.log(format!(
        "activation: {:?}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(output.status.success(), "{}", env.hint());
    let after = env.wait_for_pid_file(Duration::from_secs(300), |pf| {
        pf.pid == pid && pf.started_at != before.started_at
    });
    let after_env = process_environment(pid);
    env.log(format!("after: {after:?}\nenvironment: {after_env}"));
    assert!(
        after_env.contains(&format!(" PATH={daemon_path}")),
        "the exec'd image runs with the daemon's PATH, not the activation's: {after_env}; {}",
        env.hint()
    );
    assert!(
        !after_env.contains(&coordinator_tools.to_string_lossy().into_owned()),
        "nothing of the activation's environment reaches the exec'd image: {after_env}; {}",
        env.hint()
    );
    assert!(
        after_env.contains(&format!(" AH_RUNTIME_ROOT={}", installed_dir.display())),
        "the runtime root is the installed version the activation published: {after_env}; {}",
        env.hint()
    );
    assert!(
        after_env.contains(&format!(
            " AH_ACTIVATION_STORE={}",
            env.activation_store.display()
        )),
        "the store is the one the activation published: {after_env}; {}",
        env.hint()
    );
    assert!(
        !after_env.contains("AH_DAEMON_PAYLOAD_VERSION="),
        "the old image's payload stamp is not carried: {after_env}; {}",
        env.hint()
    );
    // The identity's host-tool fingerprint follows the daemon's PATH, so the
    // hand-over alone leaves it as the daemon's own build would compute it.
    let tools = |version: &str| version.split_once("|runtime-tools:").map(|(_, t)| t.to_string());
    assert!(
        tools(&after.version).is_some(),
        "the exec'd image publishes its computed identity: {:?}; {}",
        after.version,
        env.hint()
    );
    drop(daemon);
    let _ = std::fs::remove_dir_all(&env.root);
}

/// The schema of the daemon database at `path`: its tables and the
/// migrations recorded as applied, one line each.
fn schema_fingerprint(path: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    conn.busy_timeout(Duration::from_secs(30)).expect("busy timeout");
    let mut rows = Vec::new();
    for (label, sql) in [
        (
            "table",
            "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name",
        ),
        (
            "migration",
            "SELECT CAST(version AS TEXT) FROM ah_schema_migrations ORDER BY version",
        ),
    ] {
        let mut stmt = conn.prepare(sql).expect("prepare");
        let names = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query")
            .map(|row| row.expect("row"));
        rows.extend(names.map(|name| format!("{label}: {name}")));
    }
    rows
}

/// `GET <path>` on the daemon's REST listener: the status line.
fn rest_status(port: u16, path: &str) -> String {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(60))).expect("timeout");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .expect("write");
    let mut status = String::new();
    BufReader::new(stream).read_line(&mut status).expect("read");
    status.trim_end().to_string()
}

/// Behaviour 6 of the AQ7 review: a fallback finds the database as the
/// previous build left it (`specs/Daemon-Hot-Upgrades.md` § "In-place
/// hand-over (macOS)", step 6, "The database"; DBISO-AREQ1). The new build
/// owes one more migration than the previous one (the test hook
/// `AH_TEST_EXEC_HANDOVER_EXTRA_MIGRATION`, honoured by the image started as
/// the new build only) and fails to start after it has opened its databases.
/// After the fallback the schema is exactly what it was (the same tables, the
/// same migrations recorded) and the previous build serves from the database.
/// A later hand-over to a build that starts applies the migration, after its
/// commit.
#[test]
fn a_fallback_finds_the_database_as_the_previous_build_left_it() {
    let mut env = Env::new("a_fallback_finds_the_database_as_the_previous_build_left_it");
    let fault = env.root.join("fault");
    let fault_env = format!("file:{}", fault.display());
    let db = env.root.join("ah-home").join("daemon.sqlite");
    let extra = format!(
        "table: {}",
        ah_local_db::connection::deferred_migrations::TEST_EXTRA_MIGRATION_TABLE
    );
    let daemon = env.start_daemon(&[
        (ah_server::exec_handover::TEST_FAULT_ENV, fault_env.as_str()),
        (ah_server::exec_handover::TEST_EXTRA_MIGRATION_ENV, "1"),
        ("AH_DAEMON_EXEC_READY_TIMEOUT_SECS", "600"),
    ]);
    let pid = daemon.child.id();
    let before = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    let schema_before = schema_fingerprint(&db);
    env.log(format!("schema before: {schema_before:#?}"));
    assert!(
        schema_before.iter().any(|row| row.starts_with("migration: ")),
        "{}",
        env.hint()
    );
    assert!(!schema_before.contains(&extra), "{}", env.hint());

    std::fs::write(&fault, "fail-startup").expect("fault");
    env.update_bundle_in_place();
    #[cfg(target_os = "macos")]
    warm(&env.bundle_bin);
    let outcome = hand_over(&mut env, pid);
    env.log(format!("hand-over with a failing new build: {outcome:?}"));
    let error = outcome.expect_err("the new build fails and the previous build runs again");
    assert!(
        error.contains("previous build was run again in place"),
        "{error}; {}",
        env.hint()
    );
    let after = env.wait_for_pid_file(Duration::from_secs(300), |pf| {
        pf.pid == pid && pf.started_at != before.started_at
    });
    assert!(
        matches!(
            read_exec_record(&env.pid_file).map(|record| record.stage),
            Some(ExecStage::FallbackServing { .. })
        ),
        "{}",
        env.hint()
    );
    let schema_after = schema_fingerprint(&db);
    env.log(format!("schema after the fallback: {schema_after:#?}"));
    assert_eq!(
        schema_after,
        schema_before,
        "the fallback found the database migrated by the failed build; {}",
        env.hint()
    );
    let port = after.rest.as_ref().expect("REST endpoint").port;
    let status = rest_status(port, "/api/v1/sessions");
    env.log(format!("the previous build's /api/v1/sessions: {status}"));
    assert!(
        status.starts_with("HTTP/1.1 200"),
        "the previous build serves from the database: {status}; {}",
        env.hint()
    );

    // A build that starts: it migrates, after its commit.
    std::fs::remove_file(&fault).expect("remove the fault");
    env.update_bundle_in_place();
    #[cfg(target_os = "macos")]
    warm(&env.bundle_bin);
    let outcome = hand_over(&mut env, pid);
    env.log(format!("hand-over with a working new build: {outcome:?}"));
    assert!(outcome.is_ok(), "{outcome:?}; {}", env.hint());
    let serving = env.wait_for_pid_file(Duration::from_secs(300), |pf| {
        pf.pid == pid && pf.started_at != after.started_at
    });
    assert_eq!(
        read_exec_record(&env.pid_file).map(|record| record.stage),
        Some(ExecStage::Serving),
        "{}",
        env.hint()
    );
    let schema_served = schema_fingerprint(&db);
    env.log(format!(
        "schema after the committed hand-over: {schema_served:#?}"
    ));
    assert!(
        schema_served.contains(&extra),
        "the committed new build applied its migration; {}",
        env.hint()
    );
    let port = serving.rest.as_ref().expect("REST endpoint").port;
    let status = rest_status(port, "/api/v1/sessions");
    assert!(
        status.starts_with("HTTP/1.1 200"),
        "{status}; {}",
        env.hint()
    );
    drop(daemon);
    let _ = std::fs::remove_dir_all(&env.root);
}

/// The migration that added `sessions.origin_front_end` (FES-M2): the first
/// one the 0.6.17 releases lack and 0.6.20 has.
const ORIGIN_FRONT_END_MIGRATION: i64 = 20_261_126_001_100;

/// Give the daemon database at `path` the schema of a build that predates
/// `first_version`: every migration from it on is reverted by its own down
/// migration (`crates/ah-local-db/migrations/<version>_<name>.down.sql`),
/// newest first, and its row is removed from the migration ledger. Returns
/// the versions reverted.
fn revert_migrations_from(path: &Path, first_version: i64) -> Vec<i64> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ah-local-db/migrations");
    let mut downs: Vec<(i64, PathBuf)> = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_str()?.to_owned();
            let version: i64 = name.strip_suffix(".down.sql")?.split('_').next()?.parse().ok()?;
            (version >= first_version).then_some((version, path))
        })
        .collect();
    downs.sort_by(|a, b| b.0.cmp(&a.0));
    let mut conn = rusqlite::Connection::open(path)
        .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    conn.busy_timeout(Duration::from_secs(30)).expect("busy timeout");
    // One transaction: no open of the database sees a half-reverted ledger.
    let conn = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .expect("begin the revert");
    for (version, down) in &downs {
        let sql = std::fs::read_to_string(down).expect("down migration");
        // Statement by statement, each one's rows drained: a down migration
        // may hold a statement that returns rows (a PRAGMA), which
        // `execute_batch` refuses.
        let mut batch = rusqlite::Batch::new(&conn, &sql);
        while let Some(mut statement) =
            batch.next().unwrap_or_else(|error| panic!("revert {version}: {error}"))
        {
            let mut rows =
                statement.query([]).unwrap_or_else(|error| panic!("revert {version}: {error}"));
            while rows
                .next()
                .unwrap_or_else(|error| panic!("revert {version}: {error}"))
                .is_some()
            {}
        }
        let removed = conn
            .execute(
                "DELETE FROM ah_schema_migrations WHERE version = ?1",
                [version],
            )
            .unwrap_or_else(|error| panic!("unrecord {version}: {error}"));
        assert_eq!(removed, 1, "migration {version} was recorded as applied");
    }
    conn.commit().expect("commit the revert");
    downs.into_iter().map(|(version, _)| version).collect()
}

/// Whether the `sessions` table of the daemon database at `path` has `column`.
fn sessions_column_exists(path: &Path, column: &str) -> bool {
    let conn = rusqlite::Connection::open(path).expect("open the daemon database");
    conn.busy_timeout(Duration::from_secs(30)).expect("busy timeout");
    conn.query_row(
        "SELECT count(*) FROM pragma_table_info('sessions') WHERE name = ?1",
        [column],
        |row| row.get::<_, i64>(0),
    )
    .expect("table info")
        > 0
}

/// Write the row a previous daemon left `running` for a session whose event
/// log already ends `completed` at `ended_ms` (it stopped between the two
/// writes). Only the columns the schema at hand requires are written, so the
/// row fits a database of any build.
fn plant_running_session_whose_log_ended(path: &Path, session_id: &str, ended_ms: u64) {
    let conn = rusqlite::Connection::open(path).expect("open the daemon database");
    conn.busy_timeout(Duration::from_secs(30)).expect("busy timeout");
    let started_at = "2026-12-04T10:00:00+00:00";
    let mut columns = vec![
        "id".to_string(),
        "status".to_string(),
        "started_at".to_string(),
    ];
    let mut values: Vec<rusqlite::types::Value> = vec![
        session_id.to_string().into(),
        "running".to_string().into(),
        started_at.to_string().into(),
    ];
    let mut stmt = conn
        .prepare(
            "SELECT name, type FROM pragma_table_info('sessions') \
             WHERE \"notnull\" = 1 AND dflt_value IS NULL AND pk = 0",
        )
        .expect("table info");
    let required = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .expect("query")
        .map(|row| row.expect("row"))
        .collect::<Vec<_>>();
    for (name, kind) in required {
        if columns.contains(&name) {
            continue;
        }
        values.push(if kind.to_ascii_uppercase().contains("INT") {
            0_i64.into()
        } else {
            String::new().into()
        });
        columns.push(name);
    }
    let placeholders = (1..=columns.len()).map(|i| format!("?{i}")).collect::<Vec<_>>();
    conn.execute(
        &format!(
            "INSERT INTO sessions ({}) VALUES ({})",
            columns.join(", "),
            placeholders.join(", ")
        ),
        rusqlite::params_from_iter(values),
    )
    .expect("insert the running session");
    let payload =
        serde_json::json!({"type": "status", "status": "completed", "timestamp": ended_ms});
    conn.execute(
        "INSERT INTO session_events (session_id, seq, kind, payload, created_at) \
         VALUES (?1, 1, 'status', ?2, ?3)",
        rusqlite::params![session_id, payload.to_string(), started_at],
    )
    .expect("insert the session's terminal status event");
}

fn session_status(path: &Path, session_id: &str) -> String {
    let conn = rusqlite::Connection::open(path).expect("open the daemon database");
    conn.busy_timeout(Duration::from_secs(30)).expect("busy timeout");
    conn.query_row(
        "SELECT status FROM sessions WHERE id = ?1",
        [session_id],
        |row| row.get::<_, String>(0),
    )
    .expect("the planted session")
}

/// An in-place hand-over to a build whose migrations change the `sessions`
/// table (FES-M2's `origin_front_end` column, which every 0.6.17 → 0.6.20
/// hand-over met): the new build serves, its migrations are applied, and the
/// session the previous daemon left `running` although its event log ended is
/// settled. The start-up reconciliation reads and writes `sessions`, so in the
/// image started as the new build it runs after the commit has applied the
/// migrations it owed, never against the previous build's schema
/// (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)", step 6,
/// "The database"). Without that, the reconciliation's query fails on the
/// missing column, the start falls back, and the previous build serves on.
///
/// The previous build is this build's daemon on a database whose migrations
/// from FES-M2 on were reverted by their own down migrations while it served:
/// the schema a 0.6.17 daemon leaves, which is what the new image meets.
#[test]
fn a_new_build_that_adds_a_session_column_settles_the_previous_builds_sessions_after_its_commit() {
    let mut env = Env::new("a_new_build_that_adds_a_session_column_settles_sessions_after_commit");
    let db = env.root.join("ah-home").join("daemon.sqlite");
    let session_id = "previous-build-session-left-running";
    let ended_ms = 1_796_400_000_000_u64;
    // The previous build here is this build, which would migrate the database
    // again at its next open (the hand-over request itself opens it); a 0.6.17
    // daemon knows no such migration. While the hold file exists, every open
    // of the daemon holds pending migrations back, as a build that does not
    // know them leaves them; the new image's commit still applies them.
    let hold = env.root.join("hold-migrations");
    let hold_env = hold.display().to_string();
    let daemon = env.start_daemon(&[
        ("AH_DAEMON_EXEC_READY_TIMEOUT_SECS", "600"),
        (
            ah_server::exec_handover::TEST_HOLD_MIGRATIONS_ENV,
            hold_env.as_str(),
        ),
    ]);
    let pid = daemon.child.id();
    let before = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);

    std::fs::write(&hold, "").expect("the hold file");
    let reverted = revert_migrations_from(&db, ORIGIN_FRONT_END_MIGRATION);
    env.log(format!("reverted migrations: {reverted:?}"));
    assert!(
        reverted.contains(&ORIGIN_FRONT_END_MIGRATION),
        "{}",
        env.hint()
    );
    assert!(
        !sessions_column_exists(&db, "origin_front_end"),
        "the database has the previous build's schema; {}",
        env.hint()
    );
    plant_running_session_whose_log_ended(&db, session_id, ended_ms);
    assert_eq!(session_status(&db, session_id), "running", "{}", env.hint());

    env.update_bundle_in_place();
    #[cfg(target_os = "macos")]
    warm(&env.bundle_bin);
    assert!(
        !sessions_column_exists(&db, "origin_front_end"),
        "the previous build left its schema as it was until the hand-over; {}",
        env.hint()
    );
    let outcome = hand_over(&mut env, pid);
    env.log(format!(
        "hand-over to the build that adds the column: {outcome:?}"
    ));
    assert!(
        outcome.is_ok(),
        "the new build fell back instead of serving: {outcome:?}; {}",
        env.hint()
    );
    let serving = env.wait_for_pid_file(Duration::from_secs(300), |pf| {
        pf.pid == pid && pf.started_at != before.started_at
    });
    assert_eq!(
        read_exec_record(&env.pid_file).map(|record| record.stage),
        Some(ExecStage::Serving),
        "{}",
        env.hint()
    );
    assert!(
        sessions_column_exists(&db, "origin_front_end"),
        "the committed new build applied the migrations it owed; {}",
        env.hint()
    );
    let recorded: Vec<String> = schema_fingerprint(&db)
        .into_iter()
        .filter_map(|row| row.strip_prefix("migration: ").map(str::to_string))
        .collect();
    for version in &reverted {
        assert!(
            recorded.contains(&version.to_string()),
            "migration {version} is applied again; {}",
            env.hint()
        );
    }
    assert_eq!(
        session_status(&db, session_id),
        "completed",
        "the new build settled the session its event log had ended; {}",
        env.hint()
    );
    let port = serving.rest.as_ref().expect("REST endpoint").port;
    let status = rest_status(port, "/api/v1/sessions");
    assert!(
        status.starts_with("HTTP/1.1 200"),
        "{status}; {}",
        env.hint()
    );
    drop(daemon);
    let _ = std::fs::remove_dir_all(&env.root);
}

// ---------------------------------------------------------------------------
// `specs/Auto-Daemonization.md` AD-AREQ10: an `AH_HOME` daemon's task-manager
// sockets across the in-place exec.
// ---------------------------------------------------------------------------

/// Whether a daemon accepts connections on the task-manager socket at `path`
/// now (`ah_core::task_manager_wire::task_manager_socket_answers`, the probe
/// a current client runs before it settles on `run/`).
fn task_manager_socket_answers(path: &Path) -> bool {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(ah_core::task_manager_wire::task_manager_socket_answers(
            path,
            Duration::from_secs(10),
        ))
}

impl Env {
    /// The daemon of an `AH_HOME` with no `AH_SOCKET_DIR`, on its default
    /// task-manager sockets (no `--task-manager-sock`) and its default ACP
    /// socket, from the bundle.
    fn start_ah_home_daemon(&self, extra_env: &[(&str, &str)]) -> Daemon {
        let mut cmd = self.command(&self.bundle_bin.clone());
        cmd.env_remove("AH_SOCKET_DIR")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .args([
                "server",
                "start",
                "--no-access-point-loop",
                "--daemon-child",
                "--idle-timeout",
                "600",
                "--rest-port",
                "0",
                "--pid-file",
            ])
            .arg(&self.pid_file)
            .arg("--control-sock")
            .arg(&self.control_sock)
            .arg("--recordings-dir")
            .arg(self.root.join("recordings"));
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        cmd.stdout(std::fs::File::create(self.root.join("daemon.stdout.log")).expect("log"));
        cmd.stderr(std::fs::File::create(self.root.join("daemon.stderr.log")).expect("log"));
        let child = cmd.spawn().expect("start the daemon");
        let daemon = Daemon { child };
        let pid = daemon.child.id();
        self.wait_for_pid_file(Duration::from_secs(120), |pf| pf.pid == pid);
        daemon
    }

    /// Check what an `AH_HOME` daemon publishes and serves (AD-AREQ10): its
    /// PID file names the transition path in `task_manager_sock` and
    /// `run/task-manager/task-manager.sock` in `task_manager_run_sock`; both
    /// answer; `run/task-manager/` is owner-only and holds the task-manager
    /// socket and nothing else.
    fn assert_both_task_manager_sockets(&mut self, pf: &DaemonPidFile, when: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        let ah_home = self.root.join("ah-home");
        let legacy = ah_home.join("task-manager.sock");
        let run_dir = ah_home.join("run").join("task-manager");
        let run = run_dir.join("task-manager.sock");
        let entries: Vec<String> = std::fs::read_dir(&run_dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        let mode = std::fs::metadata(&run_dir).map(|m| m.permissions().mode() & 0o777);
        let answers = (
            task_manager_socket_answers(&legacy),
            task_manager_socket_answers(&run),
        );
        self.log(format!(
            "{when}: pid file task_manager_sock={:?} task_manager_run_sock={:?} acp_sock={:?}; \
             run/task-manager/ = {entries:?} mode {:?}; answers (legacy, run) = {answers:?}",
            pf.task_manager_sock,
            pf.task_manager_run_sock,
            pf.acp_sock,
            mode.as_ref().map(|mode| format!("{mode:o}"))
        ));
        assert_eq!(
            pf.task_manager_sock.as_deref(),
            Some(legacy.as_path()),
            "{when}; {}",
            self.hint()
        );
        assert_eq!(
            pf.task_manager_run_sock.as_deref(),
            Some(run.as_path()),
            "{when}; {}",
            self.hint()
        );
        assert_eq!(
            answers,
            (true, true),
            "{when}: both answer; {}",
            self.hint()
        );
        assert_eq!(
            entries,
            vec!["task-manager.sock".to_string()],
            "{when}: run/task-manager/ holds the task-manager socket only; {}",
            self.hint()
        );
        assert_eq!(
            mode.ok(),
            Some(0o700),
            "{when}: run/task-manager/ is owner-only; {}",
            self.hint()
        );
        for other in [Some(&pf.control_sock), pf.acp_sock.as_ref()].into_iter().flatten() {
            assert_ne!(
                other.parent(),
                Some(run_dir.as_path()),
                "{when}: {} is never in run/; {}",
                other.display(),
                self.hint()
            );
        }
        assert_ne!(self.pid_file.parent(), Some(run_dir.as_path()));
    }
}

/// AD-AREQ10 on the real daemon: an `AH_HOME` daemon serves
/// `$AH_HOME/run/task-manager/task-manager.sock` and the transition path
/// `$AH_HOME/task-manager.sock`, and keeps both across an in-place exec of a
/// build that has both (both descriptors pass and are adopted at their own
/// paths), under the same pid; `run/` holds only the task-manager socket.
#[test]
fn an_ah_home_daemon_keeps_both_task_manager_sockets_across_an_in_place_exec() {
    let mut env =
        Env::new("an_ah_home_daemon_keeps_both_task_manager_sockets_across_an_in_place_exec");
    let daemon = env.start_ah_home_daemon(&[]);
    let pid = daemon.child.id();
    let before = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    env.assert_both_task_manager_sockets(&before, "before the exec");
    env.update_bundle_in_place();
    let outcome = hand_over(&mut env, pid);
    env.log(format!("outcome: {outcome:?}"));
    assert!(outcome.is_ok(), "{outcome:?}; {}", env.hint());
    let after = env.wait_for_pid_file(Duration::from_secs(30), |pf| {
        pf.pid == pid && pf.started_at != before.started_at
    });
    env.assert_both_task_manager_sockets(&after, "after the exec");
    let _ = std::fs::remove_dir_all(&env.root);
}

/// AD-AREQ10 and step 6 on the real daemon: an `AH_HOME` daemon whose new
/// build fails to start runs the previous build in place with both
/// task-manager sockets, and both still answer.
#[test]
fn an_ah_home_daemons_fallback_keeps_both_task_manager_sockets() {
    let mut env = Env::new("an_ah_home_daemons_fallback_keeps_both_task_manager_sockets");
    let daemon =
        env.start_ah_home_daemon(&[(ah_server::exec_handover::TEST_FAULT_ENV, "fail-startup")]);
    let pid = daemon.child.id();
    let before = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    env.assert_both_task_manager_sockets(&before, "before the exec");
    env.update_bundle_in_place();
    let outcome = hand_over(&mut env, pid);
    env.log(format!("outcome: {outcome:?}"));
    assert!(
        outcome.is_err(),
        "the hand-over fell back: {outcome:?}; {}",
        env.hint()
    );
    let after = env.wait_for_pid_file(Duration::from_secs(30), |pf| {
        pf.pid == pid && pf.started_at != before.started_at
    });
    env.assert_both_task_manager_sockets(&after, "after the fallback");
    let _ = std::fs::remove_dir_all(&env.root);
}

/// AD-AREQ10, AQ7 (a): an `AH_HOME` so deep that
/// `$AH_HOME/run/task-manager/task-manager.sock` does not fit `sun_path` (104
/// bytes on macOS, 108 on Linux), here under a "Library/Application
/// Support"-like scratch path, while the transition path does: the daemon
/// serves the transition path alone, publishes no `task_manager_run_sock`,
/// and binds nothing in `run/task-manager/`; a client computing the path
/// (`task_manager_socket_candidates`, by the same rule) looks there.
#[test]
fn an_ah_home_too_deep_for_the_run_socket_serves_the_transition_path_alone() {
    let mut env =
        Env::new("an_ah_home_too_deep_for_the_run_socket_serves_the_transition_path_alone");
    let limit = ah_core::task_manager_wire::UNIX_SOCKET_PATH_SIZE;
    let base = env.root.join("Library").join("Application Support");
    let fixed = base.join("ah-").join("task-manager.sock");
    let pad = limit - 1 - ah_core::task_manager_wire::unix_socket_bound_len(&fixed) - 5;
    let ah_home = base.join(format!("ah-{}", "x".repeat(pad)));
    std::fs::create_dir_all(&ah_home).expect("deep AH_HOME");
    let legacy = ah_home.join("task-manager.sock");
    let run = ah_home.join("run").join("task-manager").join("task-manager.sock");
    assert!(
        ah_core::task_manager_wire::unix_socket_path_fits(&legacy)
            && !ah_core::task_manager_wire::unix_socket_path_fits(&run),
        "precondition: {} fits, {} does not (limit {limit})",
        legacy.display(),
        run.display()
    );
    let ah_home_value = ah_home.clone().into_os_string();
    let ah_home_env = ah_home_value.to_string_lossy().into_owned();
    let daemon = env.start_ah_home_daemon(&[("AH_HOME", ah_home_env.as_str())]);
    let pid = daemon.child.id();
    let pf = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    let answers = task_manager_socket_answers(&legacy);
    env.log(format!(
        "pid file task_manager_sock={:?} task_manager_run_sock={:?}; legacy answers {answers}",
        pf.task_manager_sock, pf.task_manager_run_sock
    ));
    assert_eq!(
        pf.task_manager_sock.as_deref(),
        Some(legacy.as_path()),
        "{}",
        env.hint()
    );
    assert_eq!(
        pf.task_manager_run_sock,
        None,
        "no run/ socket; {}",
        env.hint()
    );
    assert!(answers, "the transition path answers; {}", env.hint());
    assert!(
        !run.exists(),
        "nothing bound in run/task-manager/; {}",
        env.hint()
    );
    let candidates = {
        let vars = |name: &str| (name == "AH_HOME").then(|| ah_home_value.clone());
        ah_core::task_manager_wire::ah_home_task_manager_sockets_from(vars)
    };
    assert_eq!(
        candidates,
        None,
        "a client computes no run/ path either; {}",
        env.hint()
    );
    let _ = std::fs::remove_dir_all(&env.root);
}

/// AD-AREQ10, AQ7 (b) and the manager's ruling of 2026-11-25, on a fresh
/// start: an `AH_HOME` daemon that finds `run/task-manager/` left `0755`
/// refuses it (binds nothing there, does not tighten it) but still starts. It
/// serves the transition path alone, publishes no `task_manager_run_sock`,
/// and reports why: in its PID file, in `ah daemon status`
/// (`task_manager_run_sock_problem=`) and in its log, each naming the path.
#[test]
fn an_ah_home_daemon_with_a_loose_run_directory_serves_the_transition_path_and_reports() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut env = Env::new(
        "an_ah_home_daemon_with_a_loose_run_directory_serves_the_transition_path_and_reports",
    );
    let ah_home = env.root.join("ah-home");
    let leaf = ah_home.join("run").join("task-manager");
    std::fs::create_dir_all(&leaf).expect("a loose leaf");
    std::fs::set_permissions(&leaf, std::fs::Permissions::from_mode(0o755)).expect("0755");
    let legacy = ah_home.join("task-manager.sock");
    let daemon = env.start_ah_home_daemon(&[]);
    let pid = daemon.child.id();
    let pf = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    let status = env
        .command(assert_cmd::cargo::cargo_bin!("ah"))
        .args(["daemon", "status", "--pid-file"])
        .arg(&env.pid_file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .reliable_output()
        .expect("ah daemon status");
    let status_text = String::from_utf8_lossy(&status.stdout).into_owned();
    let log_text = std::fs::read_to_string(&env.daemon_log).unwrap_or_default();
    env.log(format!(
        "pid file task_manager_sock={:?} task_manager_run_sock={:?} problem={:?}\nstatus:\n{status_text}",
        pf.task_manager_sock, pf.task_manager_run_sock, pf.task_manager_run_sock_problem
    ));
    assert_eq!(
        pf.task_manager_sock.as_deref(),
        Some(legacy.as_path()),
        "{}",
        env.hint()
    );
    assert_eq!(
        pf.task_manager_run_sock,
        None,
        "no run/ socket; {}",
        env.hint()
    );
    let problem = pf.task_manager_run_sock_problem.clone().unwrap_or_default();
    assert!(
        problem.contains(&leaf.display().to_string()) && problem.contains("755"),
        "the PID file names the directory and why: {problem:?}; {}",
        env.hint()
    );
    assert!(
        task_manager_socket_answers(&legacy),
        "the transition path answers; {}",
        env.hint()
    );
    assert!(
        !leaf.join("task-manager.sock").exists(),
        "nothing bound in the refused directory; {}",
        env.hint()
    );
    assert_eq!(
        std::fs::metadata(&leaf).unwrap().permissions().mode() & 0o7777,
        0o755,
        "refused, not tightened; {}",
        env.hint()
    );
    assert!(
        status_text.contains(&format!("task_manager_run_sock_problem={problem}\n")),
        "ah daemon status prints it; {}",
        env.hint()
    );
    assert!(
        log_text.contains("not binding the task-manager socket in its run/ directory")
            && log_text.contains(&leaf.display().to_string()),
        "the daemon logs the path and the reason; {}",
        env.hint()
    );
    drop(daemon);
    let _ = std::fs::remove_dir_all(&env.root);
}

/// A PostgreSQL database owned by a fresh ordinary role of the same name, on
/// the cluster `DATABASE_URL` names (`scripts/with-ephemeral-postgres.sh`, as
/// `common/hub_replicas.rs` creates one for a hub's replicas). Dropped on drop.
struct ReplicaDatabase {
    name: String,
    admin_url: String,
    url: String,
}

impl ReplicaDatabase {
    fn create(runtime: &tokio::runtime::Runtime) -> Self {
        let admin_url = std::env::var("DATABASE_URL").expect(
            "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); \
             refusing a vacuous pass",
        );
        let name = format!("inplace_{}", uuid::Uuid::new_v4().simple());
        runtime.block_on(async {
            let admin = Self::connect(&admin_url).await;
            for statement in [
                format!("CREATE ROLE {name} LOGIN NOSUPERUSER NOBYPASSRLS"),
                format!("CREATE DATABASE {name} OWNER {name}"),
            ] {
                sqlx::query(&statement).execute(&admin).await.expect("create the database");
            }
            admin.close().await;
        });
        // `postgres://postgres@127.0.0.1:<port>/<db>` -> as the owner role.
        let authority = admin_url
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('@'))
            .and_then(|(_, rest)| rest.split_once('/'))
            .map(|(authority, _)| authority.to_string())
            .expect("DATABASE_URL has the shape postgres://user@host:port/db");
        Self {
            url: format!("postgres://{name}@{authority}/{name}"),
            name,
            admin_url,
        }
    }

    async fn connect(url: &str) -> sqlx::AnyPool {
        sqlx::any::install_default_drivers();
        sqlx::any::AnyPoolOptions::new()
            .max_connections(2)
            .acquire_timeout(Duration::from_secs(20))
            .connect(url)
            .await
            .unwrap_or_else(|e| panic!("connect to {url}: {e}"))
    }

    /// The migrations recorded in the database, in order (the tracking table
    /// of `ah_db_migrations`, `DEFAULT_TRACKING_TABLE`).
    fn migrations(&self, runtime: &tokio::runtime::Runtime) -> Vec<i64> {
        runtime.block_on(async {
            let pool = Self::connect(&self.url).await;
            let versions = sqlx::query_scalar::<_, i64>(
                "SELECT version FROM ah_schema_migrations ORDER BY version",
            )
            .fetch_all(&pool)
            .await
            .expect("read the migrations");
            pool.close().await;
            versions
        })
    }
}

impl Drop for ReplicaDatabase {
    fn drop(&mut self) {
        let (admin_url, name) = (self.admin_url.clone(), self.name.clone());
        // Its own thread: a drop may run inside a test's runtime.
        let _ = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
            if let Ok(runtime) = runtime {
                runtime.block_on(async {
                    let admin = Self::connect(&admin_url).await;
                    let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
                        .execute(&admin)
                        .await;
                    let _ =
                        sqlx::query(&format!("DROP ROLE IF EXISTS {name}")).execute(&admin).await;
                });
            }
        })
        .join();
    }
}

/// The daemon log's lines without the ANSI colours of its text format.
fn plain_log_lines(daemon_log: &Path) -> Vec<String> {
    let raw = std::fs::read_to_string(daemon_log).unwrap_or_default();
    raw.lines()
        .map(|line| {
            let mut plain = String::with_capacity(line.len());
            let mut chars = line.chars();
            while let Some(c) = chars.next() {
                if c == '\u{1b}' {
                    for c in chars.by_ref() {
                        if c == 'm' {
                            break;
                        }
                    }
                } else {
                    plain.push(c);
                }
            }
            plain
        })
        .collect()
}

/// FHA-M8: a hub replica that shares its PostgreSQL database with peers
/// (`AH_COORDINATION_MODE=db-claimed`) is never handed over in place
/// (`specs/Durable-Execution-State-and-HA.md` § FHA-AREQ4,
/// `specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)"). The new
/// build refuses its start, naming the rolling restart, before any startup
/// step: no database open, migration, node lease or ownership claim. The
/// hand-over fails, and the previous build keeps serving under the same pid.
///
/// What the new build did is read from the daemon log, between the line in
/// which the new build says how it started and the one in which the previous
/// build, run again, says so. Every database step of a start is a logged
/// startup step, and the replica's scope claim logs its own line; both are
/// asserted to be in the log for the other starts, so their absence in the
/// new build's part is not an artefact of the log. The recorded migrations
/// are compared too, with the new build owing one more than it has
/// (`AH_TEST_EXEC_HANDOVER_EXTRA_MIGRATION`).
#[test]
fn a_replica_sharing_its_database_is_not_handed_over_in_place_and_keeps_serving() {
    let mut env =
        Env::new("a_replica_sharing_its_database_is_not_handed_over_in_place_and_keeps_serving");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let database = ReplicaDatabase::create(&runtime);
    let daemon = env.start_daemon(&[
        ("AH_HUB_POSTGRES_URL", database.url.as_str()),
        ("AH_COORDINATION_MODE", "db-claimed"),
        ("AH_NODE_ID", "replica-a"),
        ("AH_DEPLOYMENT_ID", "in-place-refusal"),
        (ah_server::exec_handover::TEST_EXTRA_MIGRATION_ENV, "1"),
    ]);
    let pid = daemon.child.id();
    let before = env.wait_for_pid_file(Duration::from_secs(5), |pf| pf.pid == pid);
    let rest_port = before.rest.as_ref().expect("REST endpoint").port;
    let migrations_before = database.migrations(&runtime);
    env.log(format!("migrations before: {migrations_before:?}"));

    env.update_bundle_in_place();
    let outcome = hand_over(&mut env, pid);
    env.log(format!("outcome: {outcome:?}"));
    let error = outcome.expect_err("the hand-over of a db-claimed replica is refused");
    assert!(
        error.contains("previous build was run again in place"),
        "{error}; {}",
        env.hint()
    );

    // The previous build keeps serving, under the same pid.
    let after = env.wait_for_pid_file(Duration::from_secs(60), |pf| pf.pid == pid);
    let refusal =
        "a hub replica sharing its database upgrades by rolling restart, not in-place hand-over";
    let record = read_exec_record(&env.pid_file).expect("the hand-over record");
    assert!(
        matches!(&record.stage, ExecStage::FallbackServing { reason } if reason.contains(refusal)),
        "the previous build serves again, for the refusal: {:?}; {}",
        record.stage,
        env.hint()
    );
    let mut daemon = daemon;
    assert!(
        matches!(daemon.child.try_wait(), Ok(None)),
        "the daemon process still runs; {}",
        env.hint()
    );
    let rest_port_after = after.rest.as_ref().expect("REST endpoint").port;
    assert_eq!(
        rest_port_after, rest_port,
        "the REST listener was passed back"
    );
    // A REST route the previous build serves from the hub database.
    let status = rest_status(rest_port_after, "/api/v1/sessions");
    assert!(
        status.starts_with("HTTP/1.1 200"),
        "{status}; {}",
        env.hint()
    );
    assert_eq!(
        database.migrations(&runtime),
        migrations_before,
        "nothing was migrated; {}",
        env.hint()
    );

    // What each image did, from the daemon log.
    let lines = plain_log_lines(&env.daemon_log);
    let started = |mode: &str| {
        lines
            .iter()
            .position(|line| line.contains("how this daemon image started") && line.contains(mode))
    };
    let new_build = started("ExecTarget")
        .unwrap_or_else(|| panic!("the new build logged how it started; {}", env.hint()));
    let previous_again = started("Fallback").unwrap_or_else(|| {
        panic!(
            "the previous build, run again, logged how it started; {}",
            env.hint()
        )
    });
    assert!(new_build < previous_again, "{}", env.hint());
    let scope_claim = "the startup reconciliation is limited to this replica's sessions";
    let database_step = |line: &String| line.contains("startup step") || line.contains(scope_claim);
    assert!(
        lines[..new_build].iter().any(|line| line.contains(scope_claim))
            && lines[previous_again..].iter().any(|line| line.contains(scope_claim)),
        "the first start and the previous build run again each claimed this replica's scope, \
         so the log shows such a claim; {}",
        env.hint()
    );
    assert!(
        lines[..new_build].iter().any(|line| line.contains("startup step")),
        "the log shows startup steps; {}",
        env.hint()
    );
    let new_builds_part = &lines[new_build..previous_again];
    assert!(
        new_builds_part.iter().any(|line| line.contains(refusal)),
        "the new build named the rolling restart: {new_builds_part:#?}; {}",
        env.hint()
    );
    let stepped: Vec<&String> = new_builds_part.iter().filter(|line| database_step(line)).collect();
    assert!(
        stepped.is_empty(),
        "the new build refused before any startup step: {stepped:#?}; {}",
        env.hint()
    );
    drop(daemon);
    drop(database);
    let _ = std::fs::remove_dir_all(&env.root);
}
