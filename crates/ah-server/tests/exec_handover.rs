// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The in-place hand-over mechanism (`ah_server::exec_handover`,
//! `specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)", operator
//! decision 2026-11-20), driven end to end on any Unix with the
//! `exec_handover_probe` helper: a minimal daemon on the same library, run as
//! a job this test supervises the way launchd's `KeepAlive` does (a process
//! that exits unsuccessfully is started again from its program path).
//!
//! The probe's builds are copies of its binary: the "previous" build is the
//! file the job was started from, the "new" one another copy (or the same
//! path, updated in place by a rename, as an app bundle is). Failing new
//! builds are made with `AH_TEST_EXEC_HANDOVER_FAULT`, which only the image
//! started as the new build of a hand-over obeys, or by replacing the target
//! with a file that cannot be executed after the daemon checked it.
//!
//! Each test writes its own log; a failure names it and its size.

#![cfg(unix)]

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_server::exec_handover::{
    ExecStage, InPlaceBudgets, InPlaceOutcome, hand_over_in_place, read_exec_record,
};

const PROBE: &str = env!("CARGO_BIN_EXE_exec_handover_probe");

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn create(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("test-logs")
            .join("exec_handover");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log {} ({size} bytes)", self.path.display())
    }
}

/// A short private directory (a Unix socket path must fit `sun_path`).
fn short_dir(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = PathBuf::from("/tmp").join(format!(
        "ahx-{}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst),
        &name[..name.len().min(6)]
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

/// Where a test installs the probe's builds: an app bundle's daemon binary,
/// which on macOS is the only target the daemon execs in place (an in-place
/// update of the bundle it runs from). Every test updates it in place.
fn bundle_program(dir: &Path) -> PathBuf {
    dir.join("App.app/Contents/Resources/cli/ah")
}

/// A copy of the probe at `path`, executable.
fn install_build(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let staging = path.with_extension("staging");
    std::fs::copy(PROBE, &staging).expect("copy the probe");
    std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    // A rename: an in-place update gives the path a new file.
    std::fs::rename(&staging, path).expect("install");
}

/// The probe job, restarted from its program path when it exits
/// unsuccessfully (launchd's `KeepAlive = { SuccessfulExit = false; }`), at
/// most `max_restarts` times.
struct Job {
    dir: PathBuf,
    restarts: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    current: Arc<Mutex<Option<u32>>>,
    supervisor: Option<std::thread::JoinHandle<()>>,
}

impl Job {
    fn start(program: &Path, dir: &Path, env: &[(&str, String)], max_restarts: usize) -> Self {
        let restarts = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let current = Arc::new(Mutex::new(None));
        let (program, dir_c, env) = (
            program.to_path_buf(),
            dir.to_path_buf(),
            env.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect::<Vec<_>>(),
        );
        let (restarts_c, stop_c, current_c) = (restarts.clone(), stop.clone(), current.clone());
        let supervisor = std::thread::spawn(move || {
            let mut spawned = 0usize;
            loop {
                let stderr = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(dir_c.join("job.stderr.log"))
                    .expect("stderr log");
                let mut command = std::process::Command::new(&program);
                command
                    .arg("serve")
                    .arg(&dir_c)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(stderr)
                    .env_remove(ah_server::exec_handover::TEST_FAULT_ENV);
                for (key, value) in &env {
                    command.env(key, value);
                }
                let mut child = command.spawn().expect("start the job");
                *current_c.lock().unwrap() = Some(child.id());
                let status = loop {
                    if stop_c.load(Ordering::SeqCst) {
                        let _ = child.kill();
                        let _ = child.wait();
                        return;
                    }
                    if let Ok(Some(status)) = child.try_wait() {
                        break status;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                };
                let _ = writeln!(
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(dir_c.join("job.events.log"))
                        .expect("events"),
                    "job pid {} ended: {status}",
                    child.id()
                );
                // No job runs until the next one is spawned: a waiter must not
                // take the ended process's PID file for the restarted job.
                *current_c.lock().unwrap() = None;
                if status.success() || spawned >= max_restarts || stop_c.load(Ordering::SeqCst) {
                    *current_c.lock().unwrap() = None;
                    return;
                }
                spawned += 1;
                restarts_c.fetch_add(1, Ordering::SeqCst);
            }
        });
        let job = Self {
            dir: dir.to_path_buf(),
            restarts,
            stop,
            current,
            supervisor: Some(supervisor),
        };
        // The first start of a freshly copied binary can take a minute or
        // more on a loaded macOS host (its first-launch assessment).
        job.wait_ready(Duration::from_secs(180));
        job
    }

    fn pid_file(&self) -> PathBuf {
        self.dir.join("server.pid")
    }

    fn pid(&self) -> u32 {
        self.current.lock().unwrap().expect("the job runs")
    }

    /// Wait until the PID file names the running job.
    fn wait_ready(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let (Some(pid), Ok(Some(pf))) = (
                *self.current.lock().unwrap(),
                ah_server::pidfile::read_pid_file_opt(&self.pid_file()),
            ) {
                if pf.pid == pid {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!(
            "the probe job did not become ready; see {}",
            self.dir.display()
        );
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
    }
}

/// What a client looping on the probe's sockets saw.
#[derive(Default)]
struct Seen {
    ok: usize,
    pids: Vec<u32>,
    modes: Vec<String>,
    errors: Vec<String>,
}

/// A client that connects, asks and reads the answer in a tight loop over
/// both of the probe's listeners until stopped. One connection is open at a
/// time, so it never fills a listen queue on its own.
struct Clients {
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Seen>>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Clients {
    fn start(dir: &Path) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let socket = dir.join("probe.sock");
        let port: u16 = std::fs::read_to_string(dir.join("port"))
            .expect("port")
            .trim()
            .parse()
            .expect("port number");
        let mut threads = Vec::new();
        for tcp in [false, true] {
            let (stop, seen, socket) = (stop.clone(), seen.clone(), socket.clone());
            threads.push(std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let answer = if tcp {
                        std::net::TcpStream::connect(("127.0.0.1", port))
                            .map_err(|e| format!("tcp connect: {e} ({:?})", e.kind()))
                            .and_then(ask)
                    } else {
                        std::os::unix::net::UnixStream::connect(&socket)
                            .map_err(|e| format!("unix connect: {e} ({:?})", e.kind()))
                            .and_then(ask)
                    };
                    let mut seen = seen.lock().unwrap();
                    match answer {
                        Ok((pid, mode)) => {
                            seen.ok += 1;
                            if seen.pids.last() != Some(&pid) {
                                seen.pids.push(pid);
                            }
                            if seen.modes.last() != Some(&mode) {
                                seen.modes.push(mode);
                            }
                        }
                        Err(error) => seen.errors.push(error),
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

    fn ok(&self) -> usize {
        self.seen.lock().unwrap().ok
    }

    /// Let the clients run until they got `more` answers past now.
    fn run_on(&self, more: usize) {
        let target = self.ok() + more;
        let deadline = Instant::now() + Duration::from_secs(60);
        while self.ok() < target && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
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

/// Bound every read and write, so a connection nobody accepts fails the test
/// instead of hanging it.
trait Timeouts {
    fn bound(&self);
}

impl Timeouts for std::net::TcpStream {
    fn bound(&self) {
        let _ = self.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = self.set_write_timeout(Some(Duration::from_secs(30)));
    }
}

impl Timeouts for std::os::unix::net::UnixStream {
    fn bound(&self) {
        let _ = self.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = self.set_write_timeout(Some(Duration::from_secs(30)));
    }
}

fn ask<S: std::io::Read + std::io::Write + Timeouts>(
    mut stream: S,
) -> Result<(u32, String), String> {
    stream.bound();
    stream.write_all(b"ping\n").map_err(|e| format!("write: {e}"))?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).map_err(|e| format!("read: {e}"))?;
    let mut words = line.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some("pong"), Some(pid), Some(mode)) => Ok((
            pid.parse().map_err(|e| format!("pid {pid}: {e}"))?,
            mode.to_string(),
        )),
        _ => Err(format!("unexpected answer {line:?}")),
    }
}

/// Ask the probe's control socket `line` and return its answer.
fn ask_line(dir: &Path, line: &str) -> String {
    let mut stream =
        std::os::unix::net::UnixStream::connect(dir.join("probe.sock")).expect("connect");
    stream.bound();
    writeln!(stream, "{line}").expect("write");
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).expect("read");
    answer.trim().to_string()
}

/// Whether `path` is inside the preserved-build directory of `pid_file`.
fn is_retained(pid_file: &Path, path: &Path) -> bool {
    path.parent() == Some(ah_server::exec_handover::previous_build_dir(pid_file).as_path())
}

/// The reports the probe images wrote, in order.
fn reports(dir: &Path) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    for n in 0.. {
        let Ok(body) = std::fs::read(dir.join(format!("report-{n}.json"))) else {
            break;
        };
        out.push(serde_json::from_slice(&body).expect("report"));
    }
    out
}

/// Generous bounds: each hand-over runs at least one freshly copied binary
/// for the first time, which a loaded macOS host can take a minute or more
/// to start.
fn budgets() -> InPlaceBudgets {
    InPlaceBudgets {
        take: Duration::from_secs(60),
        total: Duration::from_secs(300),
    }
}

/// Requirements (2) and (3): the new build serves under the same pid, a
/// client looping on both listeners across the exec never sees a refused or
/// missing socket, and the new image inherits nothing but stdio and the
/// passed listeners, although the old one held inheritable descriptors.
#[test]
fn exec_in_place_keeps_the_pid_passes_only_the_listeners_and_refuses_no_connection() {
    let mut log = TestLog::create(
        "exec_in_place_keeps_the_pid_passes_only_the_listeners_and_refuses_no_connection",
    );
    let dir = short_dir("keeps");
    let target = bundle_program(&dir);
    install_build(&target);
    let job = Job::start(&target, &dir, &[], 0);
    let pid = job.pid();
    // The new build: the bundle updated in place.
    install_build(&target);
    let clients = Clients::start(&dir);
    clients.run_on(50);
    let outcome = hand_over_in_place(&job.pid_file(), pid, &target, budgets());
    log.record(format!("outcome: {outcome:?}"));
    clients.run_on(50);
    let seen = clients.finish();
    log.record(format!(
        "ok {}, pids {:?}, modes {:?}, errors {:?}",
        seen.ok, seen.pids, seen.modes, seen.errors
    ));
    assert_eq!(
        outcome.as_ref().ok(),
        Some(&InPlaceOutcome::Serving),
        "{}",
        log.hint()
    );
    assert!(
        seen.errors.is_empty(),
        "a client failed: {:?}; {}",
        seen.errors,
        log.hint()
    );
    assert_eq!(seen.pids, vec![pid], "the pid changed; {}", log.hint());
    assert_eq!(
        seen.modes.last().map(String::as_str),
        Some("ExecTarget"),
        "the new build answers; {}",
        log.hint()
    );
    assert_eq!(job.pid(), pid, "the job was not restarted");
    assert_eq!(job.restarts.load(Ordering::SeqCst), 0);
    let record = read_exec_record(&job.pid_file()).expect("record");
    assert_eq!(record.stage, ExecStage::Serving, "{}", log.hint());
    assert!(
        !ah_server::exec_handover::previous_build_dir(&job.pid_file()).exists(),
        "the preserved previous build is removed once the new one serves"
    );

    let reports = reports(&dir);
    log.record(format!("reports: {reports:#?}"));
    let new_image = reports.last().expect("the new image's report");
    assert_eq!(new_image["mode"], "exec-target", "{}", log.hint());
    let exe = PathBuf::from(new_image["exe"].as_str().expect("exe"));
    assert_eq!(
        std::fs::canonicalize(&exe).ok(),
        std::fs::canonicalize(&target).ok(),
        "the new image runs the bundle's binary; {}",
        log.hint()
    );
    let passed: Vec<i64> = new_image["adopted"]
        .as_array()
        .expect("adopted")
        .iter()
        .map(|p| p["fd"].as_i64().expect("fd"))
        .collect();
    assert_eq!(
        passed.len(),
        2,
        "both listeners were passed; {}",
        log.hint()
    );
    let mut expected: Vec<i64> = vec![0, 1, 2];
    expected.extend(&passed);
    expected.sort_unstable();
    let inherited: Vec<i64> = new_image["inherited_fds"]
        .as_array()
        .expect("inherited")
        .iter()
        .map(|fd| fd.as_i64().expect("fd"))
        .collect();
    assert_eq!(
        inherited,
        expected,
        "the new image inherited only stdio and the listeners; {}",
        log.hint()
    );
    let noise: Vec<i64> =
        serde_json::from_slice(&std::fs::read(dir.join("noise-fds")).expect("noise")).unwrap();
    assert!(
        noise.len() >= 4,
        "the old image held inheritable descriptors"
    );
    assert!(
        noise.iter().all(|fd| !passed.contains(fd)),
        "a noise descriptor was passed; {}",
        log.hint()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The new build removes the preserved previous build before it records
/// `serving` (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)",
/// step 6): whoever sees `serving` finds the copy gone. The cleanup is slowed
/// (`AH_TEST_EXEC_HANDOVER_SLOW_CLEANUP_MS`) so that, recorded the other way
/// round, `serving` would be visible for seconds with the copy still there.
#[test]
fn serving_is_recorded_only_after_the_preserved_previous_build_is_removed() {
    let mut log =
        TestLog::create("serving_is_recorded_only_after_the_preserved_previous_build_is_removed");
    let dir = short_dir("cleanup");
    let target = bundle_program(&dir);
    install_build(&target);
    let job = Job::start(
        &target,
        &dir,
        &[(
            ah_server::exec_handover::TEST_SLOW_CLEANUP_ENV,
            "3000".to_string(),
        )],
        0,
    );
    let pid = job.pid();
    install_build(&target);
    let outcome = hand_over_in_place(&job.pid_file(), pid, &target, budgets());
    let preserved_present = ah_server::exec_handover::previous_build_dir(&job.pid_file()).exists();
    let stage = read_exec_record(&job.pid_file()).map(|record| record.stage);
    log.record(format!(
        "outcome: {outcome:?}; stage {stage:?}; preserved copy present: {preserved_present}"
    ));
    assert_eq!(
        outcome.as_ref().ok(),
        Some(&InPlaceOutcome::Serving),
        "{}",
        log.hint()
    );
    assert_eq!(stage, Some(ExecStage::Serving), "{}", log.hint());
    assert!(
        !preserved_present,
        "`serving` was visible while the preserved previous build was still there; {}",
        log.hint()
    );
    assert_eq!(job.pid(), pid, "{}", log.hint());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Requirement (1), `execve` failing after the drain (injected after the
/// identity check, where a real `execve` error surfaces). The daemon, still
/// itself, execs its preserved copy (the previous build) with the listeners:
/// same pid, no refused connection, the record says the hand-over fell back.
#[test]
fn an_exec_that_fails_after_the_drain_runs_the_previous_build_in_place() {
    let mut log =
        TestLog::create("an_exec_that_fails_after_the_drain_runs_the_previous_build_in_place");
    let dir = short_dir("execf");
    let target = bundle_program(&dir);
    install_build(&target);
    let job = Job::start(
        &target,
        &dir,
        &[(
            ah_server::exec_handover::TEST_EXECVE_FAILS_ENV,
            "1".to_string(),
        )],
        0,
    );
    let pid = job.pid();
    install_build(&target);
    let clients = Clients::start(&dir);
    clients.run_on(20);
    let outcome = hand_over_in_place(&job.pid_file(), pid, &target, budgets());
    log.record(format!("outcome: {outcome:?}"));
    clients.run_on(30);
    let seen = clients.finish();
    log.record(format!(
        "ok {}, pids {:?}, modes {:?}, errors {:?}",
        seen.ok, seen.pids, seen.modes, seen.errors
    ));
    match &outcome {
        Ok(InPlaceOutcome::FellBack {
            reason,
            pid: serving,
        }) => {
            assert!(reason.contains("exec of"), "{reason}; {}", log.hint());
            assert_eq!(*serving, pid);
        }
        other => panic!("expected a fallback, got {other:?}; {}", log.hint()),
    }
    assert!(
        seen.errors.is_empty(),
        "a client failed: {:?}; {}",
        seen.errors,
        log.hint()
    );
    assert_eq!(seen.pids, vec![pid], "{}", log.hint());
    assert_eq!(
        seen.modes.last().map(String::as_str),
        Some("Fallback"),
        "{}",
        log.hint()
    );
    assert_eq!(
        job.restarts.load(Ordering::SeqCst),
        0,
        "no restart was needed"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Defect 3 of the AQ7 review: the target is replaced (by another build that
/// runs) after the daemon checked it and while it drained. The identity
/// checked is compared again right before `execve`: the replaced file is not
/// exec'd, the daemon restarts its own build in place with the listeners
/// (same pid, no refused connection), the record says `aborted`, nothing is
/// recorded as known bad, and the coordinator gets the error. A later
/// hand-over then works.
#[test]
fn a_target_replaced_between_its_check_and_the_exec_is_not_execd_and_the_daemon_serves_on() {
    let mut log = TestLog::create(
        "a_target_replaced_between_its_check_and_the_exec_is_not_execd_and_the_daemon_serves_on",
    );
    let dir = short_dir("swap");
    let target = bundle_program(&dir);
    install_build(&target);
    let hold = dir.join("hold");
    std::fs::write(&hold, b"").unwrap();
    let job = Job::start(
        &target,
        &dir,
        &[(
            ah_server::exec_handover::TEST_HOLD_FILE_ENV,
            hold.to_string_lossy().into_owned(),
        )],
        0,
    );
    let pid = job.pid();
    install_build(&target);
    let clients = Clients::start(&dir);
    clients.run_on(20);
    let pid_file = job.pid_file();
    let (pid_file_c, target_c) = (pid_file.clone(), target.clone());
    let coordinator =
        std::thread::spawn(move || hand_over_in_place(&pid_file_c, pid, &target_c, budgets()));
    // The daemon checked the target and waits in the hold, right before it
    // checks the target again and execs it: the replacement lands between
    // that check of the identity recorded at accept and the exec.
    let entered = ah_server::exec_handover::test_hold_entered_path(&hold);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !entered.exists() {
        assert!(Instant::now() < deadline, "never held; {}", log.hint());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        read_exec_record(&pid_file).map(|r| r.stage),
        Some(ExecStage::ExecPending),
        "{}",
        log.hint()
    );
    // Another build that runs replaces the checked one.
    install_build(&target);
    std::fs::remove_file(&hold).unwrap();
    let outcome = coordinator.join().expect("coordinator");
    log.record(format!("outcome: {outcome:?}"));
    clients.run_on(30);
    let seen = clients.finish();
    log.record(format!(
        "ok {}, pids {:?}, modes {:?}, errors {:?}",
        seen.ok, seen.pids, seen.modes, seen.errors
    ));
    let error = format!("{:#}", outcome.expect_err("the hand-over was aborted"));
    assert!(
        error.contains("changed between its check and the exec"),
        "{error}; {}",
        log.hint()
    );
    assert!(error.contains("serves on"), "{error}; {}", log.hint());
    assert!(
        seen.errors.is_empty(),
        "a client failed: {:?}; {}",
        seen.errors,
        log.hint()
    );
    assert_eq!(seen.pids, vec![pid], "{}", log.hint());
    assert_eq!(
        seen.modes,
        vec!["Fresh", "Restarted"],
        "the daemon's own build serves again, never the replaced file; {}",
        log.hint()
    );
    assert!(
        matches!(
            read_exec_record(&pid_file).map(|r| r.stage),
            Some(ExecStage::Aborted { .. })
        ),
        "{}",
        log.hint()
    );
    assert!(
        ah_server::exec_handover::read_known_bad(&pid_file).is_none(),
        "a replaced target is not a failed one; {}",
        log.hint()
    );
    assert_eq!(job.restarts.load(Ordering::SeqCst), 0);
    // The daemon is healthy: a hand-over to the (now checked) target works.
    let outcome = hand_over_in_place(&pid_file, pid, &target, budgets());
    log.record(format!("second outcome: {outcome:?}"));
    assert_eq!(
        outcome.as_ref().ok(),
        Some(&InPlaceOutcome::Serving),
        "{}",
        log.hint()
    );
    let modes: Vec<serde_json::Value> = reports(&dir).iter().map(|r| r["mode"].clone()).collect();
    assert_eq!(
        modes,
        vec!["fresh", "restarted", "exec-target"],
        "{}",
        log.hint()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Requirement (1), the new build failing to start (or hanging): it execs the
/// previous build in place with the listeners, once.
#[test]
fn a_new_build_that_fails_or_hangs_before_ready_is_replaced_by_the_previous_build() {
    let mut log = TestLog::create(
        "a_new_build_that_fails_or_hangs_before_ready_is_replaced_by_the_previous_build",
    );
    for fault in ["fail-startup", "hang-before-ready"] {
        let dir = short_dir(fault);
        let target = bundle_program(&dir);
        install_build(&target);
        let job = Job::start(
            &target,
            &dir,
            &[
                (ah_server::exec_handover::TEST_FAULT_ENV, fault.to_string()),
                (ah_server::exec_handover::READY_TIMEOUT_ENV, "2".to_string()),
            ],
            0,
        );
        let pid = job.pid();
        install_build(&target);
        let clients = Clients::start(&dir);
        clients.run_on(20);
        let outcome = hand_over_in_place(&job.pid_file(), pid, &target, budgets());
        log.record(format!("{fault}: outcome {outcome:?}"));
        clients.run_on(30);
        let seen = clients.finish();
        log.record(format!(
            "{fault}: ok {}, pids {:?}, modes {:?}, errors {:?}",
            seen.ok, seen.pids, seen.modes, seen.errors
        ));
        assert!(
            matches!(&outcome, Ok(InPlaceOutcome::FellBack { pid: p, .. }) if *p == pid),
            "{fault}: {outcome:?}; {}",
            log.hint()
        );
        assert!(
            seen.errors.is_empty(),
            "{fault}: {:?}; {}",
            seen.errors,
            log.hint()
        );
        assert_eq!(seen.pids, vec![pid], "{fault}; {}", log.hint());
        assert_eq!(
            seen.modes.last().map(String::as_str),
            Some("Fallback"),
            "{}",
            log.hint()
        );
        assert_eq!(job.restarts.load(Ordering::SeqCst), 0, "{fault}");
        let modes: Vec<serde_json::Value> =
            reports(&dir).iter().map(|r| r["mode"].clone()).collect();
        assert_eq!(
            modes,
            vec!["fresh", "exec-target", "fallback"],
            "{fault}: one fallback, no ping-pong; {}",
            log.hint()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Requirement (1), the new build dying before it is ready, at the path the
/// job is registered with (an in-place update): the supervisor restarts the
/// job's program once, which finds the record pending and runs the previous
/// build. When that one then dies too, the next restart starts the program
/// (which still holds the failed build) as an ordinary start, and that start
/// runs the retained previous build in its place (defect 1 of the AQ7
/// review): the failed build is never run again, and nothing ping-pongs.
#[test]
fn a_new_build_that_dies_before_ready_is_restarted_once_into_the_previous_build() {
    let mut log = TestLog::create(
        "a_new_build_that_dies_before_ready_is_restarted_once_into_the_previous_build",
    );
    let dir = short_dir("dies");
    let program = bundle_program(&dir);
    install_build(&program);
    let job = Job::start(
        &program,
        &dir,
        &[(
            ah_server::exec_handover::TEST_FAULT_ENV,
            "abort-before-ready".to_string(),
        )],
        3,
    );
    let pid = job.pid();
    // The bundle is updated in place: a new file at the registered path.
    install_build(&program);
    let outcome = hand_over_in_place(&job.pid_file(), pid, &program, budgets());
    log.record(format!("outcome: {outcome:?}"));
    let serving = match &outcome {
        Ok(InPlaceOutcome::FellBack {
            pid: serving,
            reason,
        }) => {
            assert!(reason.contains("restarted"), "{reason}; {}", log.hint());
            *serving
        }
        other => panic!("expected a fallback, got {other:?}; {}", log.hint()),
    };
    assert_ne!(serving, pid, "the restart is a new process");
    assert_eq!(
        job.restarts.load(Ordering::SeqCst),
        1,
        "one restart; {}",
        log.hint()
    );
    job.wait_ready(Duration::from_secs(180));
    let clients = Clients::start(&dir);
    clients.run_on(10);
    let seen = clients.finish();
    assert!(seen.errors.is_empty(), "{:?}; {}", seen.errors, log.hint());
    assert_eq!(
        seen.modes,
        vec!["Fallback"],
        "the previous build serves; {}",
        log.hint()
    );
    assert_eq!(
        read_exec_record(&job.pid_file()).map(|r| r.stage),
        Some(ExecStage::FallbackServing {
            reason: match &outcome {
                Ok(InPlaceOutcome::FellBack { reason, .. }) => reason.clone(),
                _ => unreachable!(),
            }
        })
    );

    // The previous build dies too: launchd starts the program again, as an
    // ordinary start. No second fallback, no exec back to anything.
    // SAFETY: kill(2) with a pid this test's job owns.
    unsafe { libc::kill(serving as libc::pid_t, libc::SIGKILL) };
    let deadline = Instant::now() + Duration::from_secs(30);
    while job.restarts.load(Ordering::SeqCst) < 2 {
        assert!(
            Instant::now() < deadline,
            "no second restart; {}",
            log.hint()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    job.wait_ready(Duration::from_secs(180));
    let reports = reports(&dir);
    let modes: Vec<serde_json::Value> = reports.iter().map(|r| r["mode"].clone()).collect();
    log.record(format!("reports: {reports:#?}"));
    assert_eq!(
        modes,
        vec!["fresh", "exec-target", "fallback", "fresh"],
        "one fallback, then ordinary starts; {}",
        log.hint()
    );
    let last = reports.last().expect("the restarted image's report");
    let exe = PathBuf::from(last["exe"].as_str().expect("exe"));
    assert!(
        is_retained(&job.pid_file(), &exe),
        "the restart runs the retained previous build, not the failed one at {}: {}; {}",
        program.display(),
        exe.display(),
        log.hint()
    );
    assert_eq!(last["substitute"], true, "{}", log.hint());
    assert_eq!(job.restarts.load(Ordering::SeqCst), 2, "{}", log.hint());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Defects 1 and 2 of the AQ7 review, end to end on the probe. After a new
/// build failed to start and the previous one serves in its place:
///
/// * the previous build runs from a retained copy that stays on disk, which
///   `AH_BIN` names, so a session started through it runs;
/// * a hand-over to the same failed file is refused before anything happens;
/// * a crash of the previous build, and a fresh start of the job (a reboot
///   or login), start the registered program, which still holds the failed
///   build: each such start runs the retained previous build instead, so the
///   failed build never serves;
/// * once a different build is installed at the program's path, a hand-over
///   to it from that state succeeds, the known-bad record and the retained
///   copy are cleared, and later restarts run the program itself.
#[test]
fn after_a_fallback_the_failed_build_never_runs_again_until_another_build_is_installed() {
    let mut log = TestLog::create(
        "after_a_fallback_the_failed_build_never_runs_again_until_another_build_is_installed",
    );
    let dir = short_dir("kbad");
    let program = bundle_program(&dir);
    install_build(&program);
    let fault = dir.join("fault");
    let env = [
        (
            ah_server::exec_handover::TEST_FAULT_ENV,
            format!("file:{}", fault.display()),
        ),
        (ah_server::exec_handover::READY_TIMEOUT_ENV, "2".to_string()),
        ("AH_BIN", program.to_string_lossy().into_owned()),
    ];
    let job = Job::start(&program, &dir, &env, 5);
    let pid = job.pid();
    let pid_file = job.pid_file();
    std::fs::write(&fault, "fail-startup").unwrap();
    install_build(&program);
    let outcome = hand_over_in_place(&pid_file, pid, &program, budgets());
    log.record(format!("outcome: {outcome:?}"));
    assert!(
        matches!(&outcome, Ok(InPlaceOutcome::FellBack { pid: p, .. }) if *p == pid),
        "{outcome:?}; {}",
        log.hint()
    );
    let known_bad = ah_server::exec_handover::read_known_bad(&pid_file).expect("known bad");
    log.record(format!("known bad: {known_bad:?}"));
    assert!(
        is_retained(&pid_file, &known_bad.good.path),
        "{}",
        log.hint()
    );

    // The previous build runs from the retained copy, which `AH_BIN` names
    // and which stays on disk while it serves.
    let ah_bin = ask_line(&dir, "ahbin");
    log.record(format!("after the fallback: {ah_bin}"));
    assert_eq!(
        ah_bin,
        format!("ahbin ok {}", known_bad.good.path.display()),
        "a session started through AH_BIN runs the build that serves; {}",
        log.hint()
    );

    // The same failed file again: refused before anything happens.
    let error = format!(
        "{:#}",
        hand_over_in_place(&pid_file, pid, &program, budgets()).expect_err("refused")
    );
    assert!(error.contains("already failed"), "{error}; {}", log.hint());
    assert_eq!(job.pid(), pid);

    let serving_exe = |log: &mut TestLog| -> (PathBuf, serde_json::Value) {
        let last = reports(&dir).last().cloned().expect("a report");
        log.record(format!("serving image: {last}"));
        (
            PathBuf::from(last["exe"].as_str().expect("exe")),
            last["substitute"].clone(),
        )
    };

    // A crash of the previous build: the job's program is started again.
    // SAFETY: kill(2) with a pid this test's job owns.
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    let deadline = Instant::now() + Duration::from_secs(30);
    while job.restarts.load(Ordering::SeqCst) < 1 {
        assert!(Instant::now() < deadline, "no restart; {}", log.hint());
        std::thread::sleep(Duration::from_millis(20));
    }
    job.wait_ready(Duration::from_secs(180));
    let (exe, substitute) = serving_exe(&mut log);
    assert_eq!(
        exe,
        known_bad.good.path,
        "the restart after a crash runs the retained previous build; {}",
        log.hint()
    );
    assert_eq!(substitute, true);
    assert!(
        ask_line(&dir, "ahbin").starts_with("ahbin ok "),
        "{}",
        log.hint()
    );
    assert_eq!(
        job.restarts.load(Ordering::SeqCst),
        1,
        "one start, one exec: no restart loop; {}",
        log.hint()
    );

    // A reboot or login: a fresh start of the job.
    drop(job);
    let job = Job::start(&program, &dir, &env, 5);
    let (exe, substitute) = serving_exe(&mut log);
    assert_eq!(
        exe,
        known_bad.good.path,
        "a fresh start runs the retained previous build; {}",
        log.hint()
    );
    assert_eq!(substitute, true);
    assert_eq!(job.restarts.load(Ordering::SeqCst), 0);

    // A different, working build is installed: the hand-over from this state
    // succeeds and clears the record and the retained copy.
    std::fs::remove_file(&fault).unwrap();
    install_build(&program);
    let pid = job.pid();
    let outcome = hand_over_in_place(&pid_file, pid, &program, budgets());
    log.record(format!("later activation: {outcome:?}"));
    assert_eq!(
        outcome.as_ref().ok(),
        Some(&InPlaceOutcome::Serving),
        "{}",
        log.hint()
    );
    assert!(ah_server::exec_handover::read_known_bad(&pid_file).is_none());
    assert!(!ah_server::exec_handover::previous_build_dir(&pid_file).exists());
    let (exe, substitute) = serving_exe(&mut log);
    assert_eq!(
        std::fs::canonicalize(&exe).ok(),
        std::fs::canonicalize(&program).ok(),
        "{}",
        log.hint()
    );
    assert_eq!(substitute, false);
    assert_eq!(
        ask_line(&dir, "ahbin"),
        format!("ahbin ok {}", program.display())
    );

    // And a crash now restarts the program itself.
    // SAFETY: kill(2) with a pid this test's job owns.
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    let deadline = Instant::now() + Duration::from_secs(30);
    while job.restarts.load(Ordering::SeqCst) < 1 {
        assert!(Instant::now() < deadline, "no restart; {}", log.hint());
        std::thread::sleep(Duration::from_millis(20));
    }
    job.wait_ready(Duration::from_secs(180));
    let (exe, _) = serving_exe(&mut log);
    assert_eq!(
        std::fs::canonicalize(&exe).ok(),
        std::fs::canonicalize(&program).ok(),
        "{}",
        log.hint()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Requirement (1), a target that does not run is refused before the daemon
/// drains: it keeps serving, unchanged, and the coordinator gets the reason.
#[test]
fn a_target_that_does_not_run_is_refused_while_the_daemon_serves_on() {
    let mut log =
        TestLog::create("a_target_that_does_not_run_is_refused_while_the_daemon_serves_on");
    let dir = short_dir("refuse");
    let target = bundle_program(&dir);
    install_build(&target);
    let job = Job::start(&target, &dir, &[], 0);
    let pid = job.pid();
    // A "new build" that does not run replaces the bundle's binary.
    {
        use std::os::unix::fs::PermissionsExt as _;
        let broken = dir.join("broken");
        std::fs::write(&broken, b"#!/bin/sh\nexit 3\n").unwrap();
        std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&broken, &target).unwrap();
    }
    let clients = Clients::start(&dir);
    let outcome = hand_over_in_place(&job.pid_file(), pid, &target, budgets());
    log.record(format!("outcome: {outcome:?}"));
    clients.run_on(20);
    let seen = clients.finish();
    let error = format!("{:#}", outcome.expect_err("refused"));
    assert!(error.contains("refused"), "{error}; {}", log.hint());
    assert!(error.contains("--version"), "{error}; {}", log.hint());
    assert!(seen.errors.is_empty(), "{:?}", seen.errors);
    assert_eq!(
        seen.modes,
        vec!["Fresh"],
        "the old build serves on; {}",
        log.hint()
    );
    assert_eq!(seen.pids, vec![pid]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Never displace the bundle, daemon-side (operator decision of 2026-11-21):
/// a job whose registered program is not an app bundle's daemon binary (as
/// nix-darwin's LaunchAgent names a Nix-store `ah`) execs the installed
/// bundle's daemon binary in place before it binds anything: same pid, no
/// restart, the bundle serves. A job started from the bundle never execs
/// away, and with no bundle installed the job serves its own build.
#[test]
fn a_non_bundle_start_execs_the_installed_app_bundle_in_place_and_only_then() {
    let mut log =
        TestLog::create("a_non_bundle_start_execs_the_installed_app_bundle_in_place_and_only_then");
    for case in ["redirect", "from-bundle", "no-bundle"] {
        let dir = short_dir(case);
        let apps = dir.join("Applications");
        std::fs::create_dir_all(&apps).unwrap();
        let bundle = apps
            .join(ah_core::resident::autostart::MACOS_APP_BUNDLE_NAME)
            .join(ah_core::resident::autostart::MACOS_APP_BUNDLE_DAEMON);
        let nix = dir.join("nix-store/abc-agent-harbor/bin/ah");
        install_build(&nix);
        if case != "no-bundle" {
            install_build(&bundle);
        }
        let program = if case == "from-bundle" { &bundle } else { &nix };
        let job = Job::start(
            program,
            &dir,
            &[(
                ah_server::exec_handover::TEST_APP_BUNDLE_DIRS_ENV,
                apps.to_string_lossy().into_owned(),
            )],
            0,
        );
        let pid = job.pid();
        let reports = reports(&dir);
        log.record(format!("{case}: {reports:#?}"));
        assert_eq!(reports.len(), 1, "{case}: one image served; {}", log.hint());
        let serving = &reports[0];
        assert_eq!(serving["pid"], pid, "{case}: the same pid; {}", log.hint());
        let exe = PathBuf::from(serving["exe"].as_str().expect("exe"));
        let expected = if case == "no-bundle" { &nix } else { &bundle };
        assert_eq!(
            std::fs::canonicalize(&exe).ok(),
            std::fs::canonicalize(expected).ok(),
            "{case}; {}",
            log.hint()
        );
        assert_eq!(job.restarts.load(Ordering::SeqCst), 0, "{case}");
        let clients = Clients::start(&dir);
        clients.run_on(5);
        let seen = clients.finish();
        assert!(
            seen.errors.is_empty(),
            "{case}: {:?}; {}",
            seen.errors,
            log.hint()
        );
        assert_eq!(seen.pids, vec![pid], "{case}");
        drop(job);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------------------------------------------------------------------------
// Two task-manager sockets across the exec (`specs/Auto-Daemonization.md`
// AD-AREQ10): `<dir>/tm.sock` stands for `$AH_HOME/task-manager.sock`, the
// transition path, and `<dir>/run/tm.sock` for `$AH_HOME/run/task-manager/task-manager.sock`.
// The probe serves them with `AH_TEST_PROBE_TASK_MANAGER=both`; a build that
// predates `run/` is the probe with `AH_TEST_PROBE_PRE_MOVE_WHEN=<start mode>`,
// which takes the first passed task-manager socket by role alone, as such a
// build does (the test cannot build an older binary; the role-only take is
// the behaviour that matters across the exec).
// ---------------------------------------------------------------------------

fn legacy_tm(dir: &Path) -> PathBuf {
    dir.join("tm.sock")
}

fn run_tm(dir: &Path) -> PathBuf {
    dir.join("run").join("tm.sock")
}

/// The answer of the task-manager socket at `path`, which the probe writes
/// on accepting a connection: `(pid, start mode)`.
fn tm_answer(path: &Path) -> Result<(u32, String), String> {
    let stream = std::os::unix::net::UnixStream::connect(path)
        .map_err(|e| format!("connect {}: {e} ({:?})", path.display(), e.kind()))?;
    stream.bound();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).map_err(|e| format!("read: {e}"))?;
    let mut words = line.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some("pong"), Some(pid), Some(mode)) => Ok((
            pid.parse().map_err(|e| format!("pid {pid}: {e}"))?,
            mode.to_string(),
        )),
        _ => Err(format!(
            "unexpected answer {line:?} from {}",
            path.display()
        )),
    }
}

/// What a current client of the probe's task-manager sockets reaches, run/
/// first then the transition path
/// (`ah_core::task_manager_wire::connect_task_manager_socket`), how long that
/// took, and the answer.
fn tm_client(dir: &Path) -> (PathBuf, Duration, Result<(u32, String), String>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let candidates = vec![run_tm(dir), legacy_tm(dir)];
    let started = Instant::now();
    let connected = runtime.block_on(ah_core::task_manager_wire::connect_task_manager_socket(
        &candidates,
        ah_core::task_manager_wire::TASK_MANAGER_CANDIDATE_PROBE_TIMEOUT,
    ));
    let took = started.elapsed();
    match connected {
        Ok((path, stream)) => {
            drop(stream);
            let answer = tm_answer(&path);
            (path, took, answer)
        }
        Err(error) => (PathBuf::new(), took, Err(format!("connect: {error}"))),
    }
}

/// The task-manager paths each probe image served, as its sockets said.
fn served(dir: &Path) -> Vec<Vec<Option<PathBuf>>> {
    let mut out = Vec::new();
    for n in 0.. {
        let Ok(body) = std::fs::read(dir.join(format!("served-{n}.json"))) else {
            break;
        };
        out.push(serde_json::from_slice(&body).expect("served"));
    }
    out
}

/// The task-manager entries an image's report says it adopted, by path.
fn adopted_task_managers(report: &serde_json::Value) -> Vec<Option<PathBuf>> {
    report["adopted"]
        .as_array()
        .expect("adopted")
        .iter()
        .filter(|passed| passed["role"] == "task-manager")
        .map(|passed| passed["path"].as_str().map(PathBuf::from))
        .collect()
}

/// AD-AREQ10: an in-place exec of a daemon that serves both task-manager
/// sockets passes both, the new image adopts both (each at the path it is
/// bound to), and both answer the new image, under the same pid. With the
/// hand-over keyed by role alone, the first socket was dropped from the
/// passed set when the second registered.
#[test]
fn both_task_manager_sockets_cross_an_exec_and_both_answer() {
    let mut log = TestLog::create("both_task_manager_sockets_cross_an_exec_and_both_answer");
    let dir = short_dir("tmboth");
    let target = bundle_program(&dir);
    install_build(&target);
    let job = Job::start(
        &target,
        &dir,
        &[("AH_TEST_PROBE_TASK_MANAGER", "both".to_string())],
        0,
    );
    let pid = job.pid();
    for path in [legacy_tm(&dir), run_tm(&dir)] {
        assert_eq!(
            tm_answer(&path),
            Ok((pid, "Fresh".to_string())),
            "before: {}; {}",
            path.display(),
            log.hint()
        );
    }
    install_build(&target);
    let outcome = hand_over_in_place(&job.pid_file(), pid, &target, budgets());
    log.record(format!("outcome: {outcome:?}"));
    log.record(format!("served: {:?}", served(&dir)));
    let reports = reports(&dir);
    log.record(format!("reports: {reports:#?}"));
    assert_eq!(
        outcome.as_ref().ok(),
        Some(&InPlaceOutcome::Serving),
        "{}",
        log.hint()
    );
    for path in [legacy_tm(&dir), run_tm(&dir)] {
        assert_eq!(
            tm_answer(&path),
            Ok((pid, "ExecTarget".to_string())),
            "after: {}; {}",
            path.display(),
            log.hint()
        );
    }
    let new_image = reports.last().expect("the new image's report");
    assert_eq!(
        adopted_task_managers(new_image),
        vec![Some(legacy_tm(&dir)), Some(run_tm(&dir))],
        "both adopted, the transition path first; {}",
        log.hint()
    );
    assert_eq!(
        served(&dir).last().cloned(),
        Some(vec![Some(legacy_tm(&dir)), Some(run_tm(&dir))]),
        "each served where it is bound, none bound afresh; {}",
        log.hint()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// AD-AREQ10: an in-place exec of a daemon that predates `run/` (it serves the
/// transition path alone) passes that one socket; the new image adopts it at
/// its own path, never as `run/`, creates the `run/` leaf directory
/// owner-only (AQ7 (b): no other step of an exec'd image creates it) and binds
/// `run/` afresh, and both answer.
#[test]
fn an_exec_of_a_build_that_predates_run_serves_both_paths_after() {
    let mut log = TestLog::create("an_exec_of_a_build_that_predates_run_serves_both_paths_after");
    let dir = short_dir("tmpre");
    let target = bundle_program(&dir);
    install_build(&target);
    let job = Job::start(
        &target,
        &dir,
        &[
            ("AH_TEST_PROBE_TASK_MANAGER", "both".to_string()),
            ("AH_TEST_PROBE_PRE_MOVE_WHEN", "fresh".to_string()),
        ],
        0,
    );
    let pid = job.pid();
    assert_eq!(tm_answer(&legacy_tm(&dir)), Ok((pid, "Fresh".to_string())));
    assert!(
        tm_answer(&run_tm(&dir)).is_err(),
        "the older build serves no run/ socket; {}",
        log.hint()
    );
    install_build(&target);
    let outcome = hand_over_in_place(&job.pid_file(), pid, &target, budgets());
    log.record(format!("outcome: {outcome:?}"));
    log.record(format!("served: {:?}", served(&dir)));
    let reports = reports(&dir);
    log.record(format!("reports: {reports:#?}"));
    assert_eq!(
        outcome.as_ref().ok(),
        Some(&InPlaceOutcome::Serving),
        "{}",
        log.hint()
    );
    for path in [legacy_tm(&dir), run_tm(&dir)] {
        assert_eq!(
            tm_answer(&path),
            Ok((pid, "ExecTarget".to_string())),
            "after: {}; {}",
            path.display(),
            log.hint()
        );
    }
    assert_eq!(
        adopted_task_managers(reports.last().expect("the new image's report")),
        vec![Some(legacy_tm(&dir))],
        "the one passed socket, at the transition path; {}",
        log.hint()
    );
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(dir.join("run")).expect("run/").permissions().mode();
        assert_eq!(
            mode & 0o7777,
            0o700,
            "the leaf is created owner-only; {}",
            log.hint()
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// AD-AREQ10, AQ7 (b) and the manager's ruling of 2026-11-25: the image an
/// in-place exec starts from a build that predates `run/` refuses a `run/`
/// leaf directory it finds that is not a `0700` directory of this user's
/// (here one left `0755`): it binds nothing in it and does not tighten it.
/// The refusal does not fail its start: the hand-over completes, the new
/// image serves the transition path alone and reports the reason (naming the
/// directory and its mode), and the directory is left as it was.
#[test]
fn an_exec_refuses_a_run_directory_that_is_not_private_and_serves_the_transition_path() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut log = TestLog::create(
        "an_exec_refuses_a_run_directory_that_is_not_private_and_serves_the_transition_path",
    );
    let dir = short_dir("tmloose");
    let target = bundle_program(&dir);
    install_build(&target);
    let job = Job::start(
        &target,
        &dir,
        &[
            ("AH_TEST_PROBE_TASK_MANAGER", "both".to_string()),
            ("AH_TEST_PROBE_PRE_MOVE_WHEN", "fresh".to_string()),
        ],
        0,
    );
    let pid = job.pid();
    std::fs::create_dir(dir.join("run")).expect("a loose run/");
    std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o755))
        .expect("0755");
    install_build(&target);
    let outcome = hand_over_in_place(&job.pid_file(), pid, &target, budgets());
    log.record(format!("outcome: {outcome:?}"));
    log.record(format!("served: {:?}", served(&dir)));
    log.record(format!("reports: {:#?}", reports(&dir)));
    assert_eq!(
        outcome.as_ref().ok(),
        Some(&InPlaceOutcome::Serving),
        "the refusal does not fail the start; {}",
        log.hint()
    );
    assert_eq!(
        tm_answer(&legacy_tm(&dir)),
        Ok((pid, "ExecTarget".to_string())),
        "the new image serves the transition path; {}",
        log.hint()
    );
    assert!(
        tm_answer(&run_tm(&dir)).is_err(),
        "nothing bound in run/; {}",
        log.hint()
    );
    assert_eq!(
        served(&dir).last().cloned(),
        Some(vec![Some(legacy_tm(&dir))]),
        "{}",
        log.hint()
    );
    let problem = std::fs::read_to_string(dir.join("task-manager-problem")).unwrap_or_default();
    assert!(
        problem.contains("refusing the task-manager socket directory")
            && problem.contains(&dir.join("run").display().to_string())
            && problem.contains("755"),
        "the report names the directory and its mode: {problem:?}; {}",
        log.hint()
    );
    assert_eq!(
        std::fs::metadata(dir.join("run")).unwrap().permissions().mode() & 0o7777,
        0o755,
        "refused, not tightened; {}",
        log.hint()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// AD-AREQ10 and step 6 of the in-place hand-over: a new build that fails
/// before it is ready execs the previous build with both task-manager
/// sockets, and both still answer (the previous build's), under the same pid.
#[test]
fn a_fallback_with_two_task_manager_sockets_answers_on_both() {
    let mut log = TestLog::create("a_fallback_with_two_task_manager_sockets_answers_on_both");
    let dir = short_dir("tmfall");
    let target = bundle_program(&dir);
    install_build(&target);
    let job = Job::start(
        &target,
        &dir,
        &[
            ("AH_TEST_PROBE_TASK_MANAGER", "both".to_string()),
            (
                ah_server::exec_handover::TEST_FAULT_ENV,
                "fail-startup".to_string(),
            ),
            (ah_server::exec_handover::READY_TIMEOUT_ENV, "2".to_string()),
        ],
        0,
    );
    let pid = job.pid();
    install_build(&target);
    let outcome = hand_over_in_place(&job.pid_file(), pid, &target, budgets());
    log.record(format!("outcome: {outcome:?}"));
    log.record(format!("served: {:?}", served(&dir)));
    log.record(format!("reports: {:#?}", reports(&dir)));
    assert!(
        matches!(&outcome, Ok(InPlaceOutcome::FellBack { pid: p, .. }) if *p == pid),
        "{outcome:?}; {}",
        log.hint()
    );
    for path in [legacy_tm(&dir), run_tm(&dir)] {
        assert_eq!(
            tm_answer(&path),
            Ok((pid, "Fallback".to_string())),
            "after the fallback: {}; {}",
            path.display(),
            log.hint()
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// AD-AREQ10 and step 6 of the in-place hand-over, falling back to a build
/// that predates `run/`: that build takes the first passed task-manager socket
/// (the transition path, which the daemon registers first) and nothing takes
/// `run/`. A current client, trying `run/` first, still gets an answer within
/// its probe budget, from the transition path: `run/` is closed once the
/// previous build is ready, and before that a `run/` socket nobody accepts on
/// is skipped when it does not answer the probe.
#[test]
fn a_fallback_to_a_build_that_predates_run_still_answers_within_the_bound() {
    let mut log =
        TestLog::create("a_fallback_to_a_build_that_predates_run_still_answers_within_the_bound");
    let dir = short_dir("tmfpre");
    let target = bundle_program(&dir);
    install_build(&target);
    let job = Job::start(
        &target,
        &dir,
        &[
            ("AH_TEST_PROBE_TASK_MANAGER", "both".to_string()),
            ("AH_TEST_PROBE_PRE_MOVE_WHEN", "fallback".to_string()),
            (
                ah_server::exec_handover::TEST_FAULT_ENV,
                "fail-startup".to_string(),
            ),
            (ah_server::exec_handover::READY_TIMEOUT_ENV, "2".to_string()),
        ],
        0,
    );
    let pid = job.pid();
    install_build(&target);
    let outcome = hand_over_in_place(&job.pid_file(), pid, &target, budgets());
    log.record(format!("outcome: {outcome:?}"));
    log.record(format!("served: {:?}", served(&dir)));
    log.record(format!("reports: {:#?}", reports(&dir)));
    assert!(
        matches!(&outcome, Ok(InPlaceOutcome::FellBack { pid: p, .. }) if *p == pid),
        "{outcome:?}; {}",
        log.hint()
    );
    assert_eq!(
        served(&dir).last().cloned(),
        Some(vec![Some(legacy_tm(&dir))]),
        "the older build took the transition path; {}",
        log.hint()
    );
    let bound =
        ah_core::task_manager_wire::TASK_MANAGER_CANDIDATE_PROBE_TIMEOUT + Duration::from_secs(2);
    for attempt in 0..3 {
        let (path, took, answer) = tm_client(&dir);
        log.record(format!(
            "client {attempt}: {} in {took:?}: {answer:?}",
            path.display()
        ));
        assert_eq!(
            answer,
            Ok((pid, "Fallback".to_string())),
            "client {attempt}; {}",
            log.hint()
        );
        assert_eq!(path, legacy_tm(&dir), "client {attempt}; {}", log.hint());
        assert!(
            took < bound,
            "client {attempt} took {took:?}, over {bound:?}; {}",
            log.hint()
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
