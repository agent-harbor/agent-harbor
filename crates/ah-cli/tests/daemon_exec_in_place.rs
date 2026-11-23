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
        let bundle_bin = root.join("Agent Harbor.app/Contents/Resources/cli/ah");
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
        use std::os::unix::fs::PermissionsExt as _;
        let ah = assert_cmd::cargo::cargo_bin!("ah");
        std::fs::create_dir_all(self.bundle_bin.parent().expect("parent")).expect("bundle");
        let staging = self.bundle_bin.with_file_name("ah.staging");
        std::fs::copy(ah, &staging).expect("copy ah into the bundle");
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        std::fs::rename(&staging, &self.bundle_bin).expect("install into the bundle");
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
        cmd.args([
            "server",
            "activate-installed-version",
            "--storage-mode",
            "external-immutable",
            "--runtime-channel",
            "test",
        ])
        .arg("--installed-version-dir")
        .arg(installed_dir)
        .arg("--daemon-bin")
        .arg(daemon_bin)
        .arg("--activation-store")
        .arg(&self.activation_store)
        .arg("--pid-file")
        .arg(&self.pid_file)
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
                    let mut seen = seen.lock().unwrap();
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
                    let mut seen = seen.lock().unwrap();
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

/// Run a freshly copied `ah` once (`--version`), waiting as long as it takes
/// (up to 5 minutes): a loaded macOS host can take more than a minute to
/// start a new binary the first time (its first-launch assessment), longer
/// than the 15 s the activation gives the target's `--version`.
fn warm(path: &Path) {
    let mut child = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|error| panic!("start {}: {error}", path.display()));
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                assert!(status.success(), "{} --version: {status}", path.display());
                return;
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                panic!(
                    "{} --version did not finish within 5 minutes",
                    path.display()
                );
            }
        }
    }
}

/// The executable a daemon's PID file identifies it by (`AH_BIN`, else its
/// running executable): the program the sessions it starts run. The identity
/// holds the canonical path (`/tmp` is `/private/tmp` on macOS).
fn identity_executable(pf: &DaemonPidFile) -> PathBuf {
    ah_server::current_build::payload_identity_executable(&pf.version)
        .unwrap_or_else(|| panic!("no executable in the identity {:?}", pf.version))
}

/// `path`, canonical (as identities record it), or as given when it is gone.
fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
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
