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
//!
//! Every case runs twice: reading `/proc` ([`Mode::Procfs`]) and reading
//! `ps` as the guard does where there is no `/proc` ([`Mode::Ps`], selected
//! with `AH_TEST_DAEMON_GUARD_FORCE_PS=1`; procps's `ps eww` prints what
//! macOS's `ps -E` does). Before 2026-11-05 the guard exited 0 without
//! `/proc`, and a macOS test daemon whose suite had died ran on for two days.
//!
//! The primary-state cases give the guard a fake `HOME`, so "the user's own
//! state and log" are directories of the case.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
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
    spawn_stand_in_with(dir, run_id, subcommand, &dir.join("ah-home"), None)
}

/// [`spawn_stand_in`] with the stand-in's `AH_HOME`, and a `--log-file`
/// argument. libtest takes what follows `--` as test-name filters, so the
/// stand-in still runs only [`stand_in_daemon_sleeps`].
fn spawn_stand_in_with(
    dir: &Path,
    run_id: Option<&str>,
    subcommand: [&str; 2],
    ah_home: &Path,
    log_file: Option<&Path>,
) -> Child {
    let mut command = stand_in_command(dir, run_id, subcommand, log_file);
    command.env("AH_HOME", ah_home);
    command.spawn().expect("spawn a stand-in daemon")
}

/// A stand-in with only `env` (plus what the stand-in itself needs) as its
/// environment. A small environment keeps `ps eww` complete: procps cuts a
/// process's command line and environment at 128 KiB, and the dev shell's
/// environment is larger than that, so on the `ps` path the variables that
/// sort last (`XDG_*`) would otherwise read as unset.
fn spawn_stand_in_env(
    dir: &Path,
    run_id: Option<&str>,
    subcommand: [&str; 2],
    log_file: Option<&Path>,
    env: &[(&str, &Path)],
) -> Child {
    let mut command = stand_in_command(dir, run_id, subcommand, log_file);
    command.env_clear().env(STAND_IN_ENV, "1");
    if let Some(run_id) = run_id {
        command.env("AH_TEST_SUITE_RUN_ID", run_id);
    }
    for (name, value) in env {
        command.env(name, value);
    }
    command.spawn().expect("spawn a stand-in daemon")
}

/// The command of a stand-in whose command line is `<dir>/ah … <subcommand…>`
/// and whose environment carries `run_id` (none when `None`).
fn stand_in_command(
    dir: &Path,
    run_id: Option<&str>,
    subcommand: [&str; 2],
    log_file: Option<&Path>,
) -> Command {
    let mut command = Command::new(std::env::current_exe().expect("this test binary"));
    command
        .arg0(dir.join("ah"))
        .args(["--exact", "stand_in_daemon_sleeps", "--nocapture"]);
    if let Some(log_file) = log_file {
        command.arg("--").arg("--log-file").arg(log_file);
    }
    command
        .args(subcommand)
        .env(STAND_IN_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match run_id {
        Some(run_id) => command.env("AH_TEST_SUITE_RUN_ID", run_id),
        None => command.env_remove("AH_TEST_SUITE_RUN_ID"),
    };
    command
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

/// How the guard reads other processes.
#[derive(Clone, Copy, Debug)]
enum Mode {
    Procfs,
    /// As without `/proc` (macOS).
    Ps,
}

impl Mode {
    /// What the guard's report says it read processes through.
    fn read_via(self) -> &'static str {
        match self {
            Self::Procfs => "(read via: /proc)",
            Self::Ps => "(read via: ps)",
        }
    }
}

fn run_guard(root: &Path, run_id: &str, mode: Mode) -> std::process::Output {
    run_guard_with_home(root, run_id, mode, None)
}

/// The guard, with `home` as its `HOME` (the user whose state it protects).
fn run_guard_with_home(
    root: &Path,
    run_id: &str,
    mode: Mode,
    home: Option<&Path>,
) -> std::process::Output {
    run_guard_with_homes(root, run_id, mode, home, None)
}

/// [`run_guard_with_home`], and with `real_home` as the real user's home
/// (`_AH_TEST_HOME`, the test hook `ah_core::resolve_real_user_home` and the
/// guard honour). Without it the guard's `_AH_TEST_HOME` is removed, so the
/// real user is the account's own passwd entry, never a case directory.
fn run_guard_with_homes(
    root: &Path,
    run_id: &str,
    mode: Mode,
    home: Option<&Path>,
    real_home: Option<&Path>,
) -> std::process::Output {
    let mut command = Command::new(root.join("scripts/check-test-daemons.sh"));
    match real_home {
        Some(real_home) => command.env("_AH_TEST_HOME", real_home),
        None => command.env_remove("_AH_TEST_HOME"),
    };
    command
        .env("AH_TEST_SUITE_RUN_ID", run_id)
        .env("AH_TEST_DAEMON_GRACE_SECONDS", "1")
        .current_dir(root)
        .stdin(Stdio::null());
    match mode {
        Mode::Procfs => command.env_remove("AH_TEST_DAEMON_GUARD_FORCE_PS"),
        Mode::Ps => command.env("AH_TEST_DAEMON_GUARD_FORCE_PS", "1"),
    };
    if let Some(home) = home {
        command.env("HOME", home);
    }
    command.reliable_output().expect("run check-test-daemons.sh")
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
    survivor_case(Mode::Procfs);
}

#[test]
fn a_daemon_of_this_run_that_outlived_its_test_fails_the_run_and_is_stopped_without_procfs() {
    survivor_case(Mode::Ps);
}

fn survivor_case(mode: Mode) {
    let root = workspace_root();
    let log = unique_log_path(&root, &format!("survivor-{mode:?}"));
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

    let output = run_guard(&root, &run_id, mode);
    record(&log, "guard with survivors", &output);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a surviving daemon of the run must fail it; {}",
        hint(&log)
    );
    assert!(
        stderr.contains(&format!(
            "outlived the tests that started them {}",
            mode.read_via()
        )),
        "the guard must find the survivors {}; {}",
        mode.read_via(),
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
    let output = run_guard(&root, &run_id, mode);
    record(&log, "guard after the survivors are gone", &output);
    assert!(
        output.status.success(),
        "no daemon of the run is left, so the guard passes; {}",
        hint(&log)
    );
}

#[test]
fn a_run_without_survivors_passes_and_touches_nothing() {
    clean_case(Mode::Procfs);
}

#[test]
fn a_run_without_survivors_passes_and_touches_nothing_without_procfs() {
    clean_case(Mode::Ps);
}

fn clean_case(mode: Mode) {
    let root = workspace_root();
    let log = unique_log_path(&root, &format!("clean-{mode:?}"));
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

    let output = run_guard(&root, &run_id, mode);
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

#[test]
fn a_daemon_of_this_run_on_the_primary_state_or_log_fails_the_run() {
    primary_case(Mode::Procfs);
}

#[test]
fn a_daemon_of_this_run_on_the_primary_state_or_log_fails_the_run_without_procfs() {
    primary_case(Mode::Ps);
}

/// Belt and braces for the daemon's own refusal
/// (`ah_server::primary_state_guard`): a daemon of the run whose `AH_HOME` is
/// the user's own state directory, or whose log is the user's own
/// `daemon.log`, or which has no `AH_HOME` and resolves the user's default,
/// is named as such; one in a dev-mode worktree namespace, or without
/// `AH_HOME` on the suite's redirected `XDG_*` directories, is not.
fn primary_case(mode: Mode) {
    let root = workspace_root();
    let log = unique_log_path(&root, &format!("primary-{mode:?}"));
    let dir = tempfile::Builder::new().prefix("ah-ctd-").tempdir().expect("stand-in dir");
    let run_id = format!("ctd-{}-{}", std::process::id(), nonce());
    let home = dir.path().join("home");
    let primary_state = home.join(".local/state/agent-harbor");
    let primary_log = home.join(".local/share/agent-harbor/daemon.log");

    let mut stand_ins = StandIns(vec![
        spawn_stand_in_with(
            dir.path(),
            Some(&run_id),
            ["server", "start"],
            &primary_state,
            None,
        ),
        spawn_stand_in_with(
            dir.path(),
            Some(&run_id),
            ["server", "start"],
            &dir.path().join("ah-home"),
            Some(&primary_log),
        ),
        spawn_stand_in_with(
            dir.path(),
            Some(&run_id),
            ["server", "start"],
            &primary_state.join("wt-0123abcd"),
            Some(&dir.path().join("ah-home/daemon.log")),
        ),
        // No AH_HOME, outside dev mode, the user's HOME and no XDG
        // redirection: the default it resolves is the user's own.
        spawn_stand_in_env(
            dir.path(),
            Some(&run_id),
            ["server", "start"],
            Some(&dir.path().join("ah-home/default.log")),
            &[("HOME", &home)],
        ),
        // No AH_HOME either, but the suite's redirected XDG directories (as
        // `run-test-suite.sh` exports them): its state is the run's, not the
        // user's, and the daemon's own refusal allows it.
        spawn_stand_in_env(
            dir.path(),
            Some(&run_id),
            ["server", "start"],
            Some(&dir.path().join("ah-home/redirected.log")),
            &[
                ("HOME", &home),
                ("XDG_STATE_HOME", &dir.path().join("xdg-state")),
                ("XDG_DATA_HOME", &dir.path().join("xdg-data")),
            ],
        ),
    ]);
    for child in &stand_ins.0 {
        wait_exec(child, dir.path());
    }
    let [on_state, on_log, namespaced, defaulted, redirected] =
        [0, 1, 2, 3, 4].map(|index| stand_ins.0[index].id());

    let output = run_guard_with_home(&root, &run_id, mode, Some(&home));
    record(&log, "guard with primary-state daemons", &output);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{}", hint(&log));
    let (primary_section, _) = stderr
        .split_once("outlived the tests")
        .unwrap_or_else(|| panic!("the survivors are reported too; {}", hint(&log)));
    assert!(
        primary_section.contains(&format!(
            "used the user's own daemon state directory or log {}",
            mode.read_via()
        )),
        "the guard must report daemons on the user's own state or log; {}",
        hint(&log)
    );
    for (pid, why) in [
        (
            on_state,
            format!(
                "its AH_HOME {} is the user's own state directory",
                primary_state.display()
            ),
        ),
        (
            on_log,
            format!(
                "its log file {} is in the user's own log directory",
                primary_log.display()
            ),
        ),
        (
            defaulted,
            format!(
                "it has no AH_HOME and no dev-mode namespace, so its state {} is the user's own",
                primary_state.display()
            ),
        ),
    ] {
        assert!(
            primary_section.contains(&format!("pid:     {pid}\n  why:     {why}\n")),
            "the guard must name {pid} ({why}); {}",
            hint(&log)
        );
    }
    for (pid, what) in [
        (namespaced, "a daemon in a worktree namespace"),
        (
            redirected,
            "a daemon on the suite's redirected XDG directories",
        ),
    ] {
        assert!(
            !primary_section.contains(&format!("pid:     {pid}\n")),
            "{what} is not on the user's own state; {}",
            hint(&log)
        );
    }
    // All of them outlived their (absent) tests and are stopped.
    let deadline = Instant::now() + Duration::from_secs(10);
    while stand_ins.0.iter_mut().any(running) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !stand_ins.0.iter_mut().any(running),
        "the guard must stop the survivors; {}",
        hint(&log)
    );
}

#[test]
fn a_daemon_of_this_run_in_a_namespace_of_the_real_users_home_fails_the_run() {
    real_home_case(Mode::Procfs);
}

#[test]
fn a_daemon_of_this_run_in_a_namespace_of_the_real_users_home_fails_the_run_without_procfs() {
    real_home_case(Mode::Ps);
}

/// Under the harness the real user's own locations are refused whole, a
/// dev-mode worktree namespace in them included, as the daemon's own refusal
/// does (`ah_server::primary_state_guard`,
/// `issues/2026-11-20-a-test-daemon-in-a-dev-namespace-of-the-users-home-uses-the-users-config-and-sync-servers.org`):
/// a test daemon there reads the user's configuration and connects to the
/// servers it names. The case's `home` is the real user (`_AH_TEST_HOME`)
/// and the guard's `HOME`:
///
/// - `AH_HOME` is a namespace of the user's state root: named;
/// - no `AH_HOME`, dev mode, the user's `HOME`: its default namespace is in
///   the user's state root: named;
/// - an isolated `AH_HOME`, but its log in a namespace of the user's log
///   directory: named;
/// - no `AH_HOME`, dev mode, the user's `HOME`, but the run's own `XDG_*`
///   directories for state, data and configuration: not named;
/// - an isolated `AH_HOME` and log: not named.
fn real_home_case(mode: Mode) {
    let root = workspace_root();
    let log = unique_log_path(&root, &format!("real-home-{mode:?}"));
    let dir = tempfile::Builder::new().prefix("ah-ctd-").tempdir().expect("stand-in dir");
    let run_id = format!("ctd-{}-{}", std::process::id(), nonce());
    let home = dir.path().join("home");
    let primary_state = home.join(".local/state/agent-harbor");
    let namespace = primary_state.join("repo-0123abcd");
    let namespaced_log = home.join(".local/share/agent-harbor/repo-0123abcd/agent-harbor.log");

    let mut stand_ins = StandIns(vec![
        spawn_stand_in_with(
            dir.path(),
            Some(&run_id),
            ["server", "start"],
            &namespace,
            Some(&dir.path().join("ah-home/namespace.log")),
        ),
        spawn_stand_in_env(
            dir.path(),
            Some(&run_id),
            ["server", "start"],
            Some(&dir.path().join("ah-home/dev-default.log")),
            &[("HOME", &home), ("AH_DEV_MODE", Path::new("1"))],
        ),
        spawn_stand_in_with(
            dir.path(),
            Some(&run_id),
            ["server", "start"],
            &dir.path().join("ah-home"),
            Some(&namespaced_log),
        ),
        spawn_stand_in_env(
            dir.path(),
            Some(&run_id),
            ["server", "start"],
            Some(&dir.path().join("ah-home/dev-redirected.log")),
            &[
                ("HOME", &home),
                ("AH_DEV_MODE", Path::new("1")),
                ("XDG_STATE_HOME", &dir.path().join("xdg-state")),
                ("XDG_DATA_HOME", &dir.path().join("xdg-data")),
                ("XDG_CONFIG_HOME", &dir.path().join("xdg-config")),
            ],
        ),
        spawn_stand_in_with(
            dir.path(),
            Some(&run_id),
            ["server", "start"],
            &dir.path().join("ah-home"),
            Some(&dir.path().join("ah-home/daemon.log")),
        ),
    ]);
    for child in &stand_ins.0 {
        wait_exec(child, dir.path());
    }
    let [
        in_namespace,
        dev_default,
        log_in_namespace,
        redirected,
        isolated,
    ] = [0, 1, 2, 3, 4].map(|index| stand_ins.0[index].id());

    let output = run_guard_with_homes(&root, &run_id, mode, Some(&home), Some(&home));
    record(
        &log,
        "guard with daemons in the real user's namespaces",
        &output,
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{}", hint(&log));
    let (primary_section, _) = stderr
        .split_once("outlived the tests")
        .unwrap_or_else(|| panic!("the survivors are reported too; {}", hint(&log)));
    for (pid, why) in [
        (
            in_namespace,
            format!(
                "its AH_HOME {} is under the real user's own {}",
                namespace.display(),
                primary_state.display()
            ),
        ),
        (
            dev_default,
            format!(
                "it has no AH_HOME, so its state (a dev-mode namespace in it or not) {} is the \
                 real user's own",
                primary_state.display()
            ),
        ),
        (
            log_in_namespace,
            format!(
                "its log file {} is under the real user's own {}",
                namespaced_log.display(),
                home.join(".local/share/agent-harbor").display()
            ),
        ),
    ] {
        assert!(
            primary_section.contains(&format!("pid:     {pid}\n  why:     {why}\n")),
            "the guard must name {pid} ({why}); {}",
            hint(&log)
        );
    }
    for (pid, what) in [
        (
            redirected,
            "a dev-mode daemon on the run's own XDG directories",
        ),
        (isolated, "a daemon on an isolated home and log"),
    ] {
        assert!(
            !primary_section.contains(&format!("pid:     {pid}\n")),
            "{what} is not on the real user's own locations; {}",
            hint(&log)
        );
    }
}
