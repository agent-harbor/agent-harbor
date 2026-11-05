// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The suite guard `scripts/check-test-daemons.sh` fails a run that leaves an
//! `ah` daemon of its own behind, names it and stops it, and leaves every
//! other daemon alone (`specs/Auto-Daemonization.md` § "Test-run binding").
//!
//! The defect it guards against
//! (`issues/2026-11-05-leaked-test-daemons-poll-host-zfs-and-melt-the-host.org`):
//! daemons that tests auto-started outlived their tests by hours, and the
//! suite's cleanup stopped them silently or, for a killed run, not at all.
//!
//! The "daemons" are stand-ins: this test binary run again
//! ([`stand_in_daemon_sleeps`]) with `argv[0]` set to `<dir>/ah` and the
//! arguments `server start` (or `daemon serve`) among its libtest filters, so
//! its command line has the shape of an `ah` daemon's. What tells them apart is
//! only their environment, which is what the guard must read:
//!
//! - one with this case's run id (`AH_TEST_SUITE_RUN_ID`): the survivor;
//! - one with another run's id;
//! - one with no run id at all.
//!
//! Each case uses a run id of its own, so the guards of real runs on the host
//! never match these stand-ins, and these never match real daemons.

#![cfg(target_os = "linux")]

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Set in a stand-in's environment; unset, [`stand_in_daemon_sleeps`] returns.
const STAND_IN_ENV: &str = "AH_TEST_DAEMON_GUARD_STAND_IN";

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .expect("cargo-test-catalog is nested below the workspace root")
}

fn nonce() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_nanos()
}

fn unique_log_path(root: &Path, name: &str) -> PathBuf {
    let directory = root.join("target/test-logs/cargo-test-catalog");
    std::fs::create_dir_all(&directory).expect("create test log directory");
    directory.join(format!(
        "check-test-daemons-{name}-{}-{}.log",
        std::process::id(),
        nonce()
    ))
}

/// The stand-in daemon: sleep until killed. A no-op in an ordinary run.
#[test]
fn stand_in_daemon_sleeps() {
    if std::env::var_os(STAND_IN_ENV).is_some() {
        std::thread::sleep(Duration::from_secs(300));
    }
}

/// A stand-in whose command line is `<dir>/ah … <subcommand…>` and whose
/// environment carries `run_id` (none when `None`).
fn spawn_stand_in(dir: &Path, run_id: Option<&str>, subcommand: [&str; 2]) -> Child {
    let mut command = Command::new(std::env::current_exe().expect("this test binary"));
    command
        .arg0(dir.join("ah"))
        .args(["--exact", "stand_in_daemon_sleeps", "--nocapture"])
        .args(subcommand)
        .env(STAND_IN_ENV, "1")
        .env("AH_HOME", dir.join("ah-home"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match run_id {
        Some(run_id) => command.env("AH_TEST_SUITE_RUN_ID", run_id),
        None => command.env_remove("AH_TEST_SUITE_RUN_ID"),
    };
    command.spawn().expect("spawn a stand-in daemon")
}

/// Whether `child` still runs (reaping it if it has exited).
fn running(child: &mut Child) -> bool {
    matches!(child.try_wait(), Ok(None))
}

/// Wait until the stand-in's command line is in place (exec has happened).
fn wait_exec(child: &Child, dir: &Path) {
    let expected = dir.join("ah");
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Ok(cmdline) = std::fs::read(format!("/proc/{}/cmdline", child.id())) {
            if cmdline.starts_with(expected.as_os_str().as_encoded_bytes()) {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the stand-in {} never ran", child.id());
}

/// Stand-ins that are killed and reaped when the case ends, whatever it
/// asserted.
struct StandIns(Vec<Child>);

impl Drop for StandIns {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn run_guard(root: &Path, run_id: &str) -> std::process::Output {
    Command::new(root.join("scripts/check-test-daemons.sh"))
        .env("AH_TEST_SUITE_RUN_ID", run_id)
        .env("AH_TEST_DAEMON_GRACE_SECONDS", "1")
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .expect("run check-test-daemons.sh")
}

fn record(log: &Path, label: &str, output: &std::process::Output) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .expect("open the log");
    let _ = writeln!(
        file,
        "--- {label}: {} ---\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn hint(log: &Path) -> String {
    let size = std::fs::metadata(log).map(|meta| meta.len()).unwrap_or(0);
    format!("log={} size={size} bytes", log.display())
}

#[test]
fn a_daemon_of_this_run_that_outlived_its_test_fails_the_run_and_is_stopped() {
    let root = workspace_root();
    let log = unique_log_path(&root, "survivor");
    let dir = tempfile::Builder::new().prefix("ah-ctd-").tempdir().expect("stand-in dir");
    let run_id = format!("ctd-{}-{}", std::process::id(), nonce());
    let other_run = format!("{run_id}-other");

    let mut stand_ins = StandIns(vec![
        spawn_stand_in(dir.path(), Some(&run_id), ["server", "start"]),
        spawn_stand_in(dir.path(), Some(&other_run), ["server", "start"]),
        spawn_stand_in(dir.path(), None, ["daemon", "serve"]),
        spawn_stand_in(dir.path(), Some(&run_id), ["daemon", "serve"]),
    ]);
    for child in &stand_ins.0 {
        wait_exec(child, dir.path());
    }
    let [owned, other, unmarked, owned_serve] = [0, 1, 2, 3].map(|index| stand_ins.0[index].id());

    let output = run_guard(&root, &run_id);
    record(&log, "guard with survivors", &output);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a surviving daemon of the run must fail it; {}",
        hint(&log)
    );
    for pid in [owned, owned_serve] {
        assert!(
            stderr.contains(&format!("pid:     {pid}\n")),
            "the guard must name the survivor {pid}; {}",
            hint(&log)
        );
    }
    for pid in [other, unmarked] {
        assert!(
            !stderr.contains(&format!("pid:     {pid}\n")),
            "the guard must not name {pid}, which is not this run's; {}",
            hint(&log)
        );
    }
    assert!(
        stderr.contains(&format!(
            "AH_HOME: {}",
            dir.path().join("ah-home").display()
        )),
        "the guard must name the survivor's AH_HOME; {}",
        hint(&log)
    );

    // Stopped: SIGTERM ends the stand-in.
    let deadline = Instant::now() + Duration::from_secs(10);
    while (running(&mut stand_ins.0[0]) || running(&mut stand_ins.0[3]))
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !running(&mut stand_ins.0[0]) && !running(&mut stand_ins.0[3]),
        "the guard must stop the survivors; {}",
        hint(&log)
    );
    assert!(
        running(&mut stand_ins.0[1]) && running(&mut stand_ins.0[2]),
        "the guard must leave another run's daemon and an unmarked one alone; {}",
        hint(&log)
    );

    // With the survivors gone, the same run passes.
    let output = run_guard(&root, &run_id);
    record(&log, "guard after the survivors are gone", &output);
    assert!(
        output.status.success(),
        "no daemon of the run is left, so the guard passes; {}",
        hint(&log)
    );
}

#[test]
fn a_run_without_survivors_passes_and_touches_nothing() {
    let root = workspace_root();
    let log = unique_log_path(&root, "clean");
    let dir = tempfile::Builder::new().prefix("ah-ctd-").tempdir().expect("stand-in dir");
    let run_id = format!("ctd-{}-{}", std::process::id(), nonce());

    let mut stand_ins = StandIns(vec![
        spawn_stand_in(
            dir.path(),
            Some(&format!("{run_id}-other")),
            ["server", "start"],
        ),
        spawn_stand_in(dir.path(), None, ["server", "start"]),
    ]);
    for child in &stand_ins.0 {
        wait_exec(child, dir.path());
    }

    let output = run_guard(&root, &run_id);
    record(&log, "guard", &output);
    assert!(
        output.status.success(),
        "a run that left no daemon passes; {}",
        hint(&log)
    );
    assert!(
        stand_ins.0.iter_mut().all(running),
        "the guard must not stop daemons that are not this run's; {}",
        hint(&log)
    );
}
