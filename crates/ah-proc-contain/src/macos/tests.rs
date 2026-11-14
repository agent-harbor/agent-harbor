// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the macOS process-tree container.
//!
//! # The fixture, and why it re-enters this test binary
//!
//! The load-bearing test here is
//! [`a_setsid_escapee_that_ignores_graceful_signals_is_still_terminated`]. It
//! needs a descendant that
//!
//!   1. leaves the root's **session and process group** (`setsid(2)`), and
//!   2. **ignores SIGTERM, SIGHUP and SIGINT**.
//!
//! Property (1) is what makes a `killpg`-based implementation fail; property
//! (2) is what forces the SIGKILL escalation. Drop either and the test
//! silently degrades into something a much weaker implementation would also
//! pass.
//!
//! macOS ships no `setsid(1)` program (it is util-linux), so the escape has to
//! be performed by a `pre_exec` hook, which means the fixture has to be Rust.
//! Rather than add a helper crate or a second build artifact, this test binary
//! **re-enters itself**: [`macos_container_fixture_process`] is an ordinary
//! `#[test]` that does nothing during a normal run and only becomes the fixture
//! when `AH_PROC_CONTAIN_FIXTURE_ROLE` is set — which happens only inside the
//! process tree the test under test spawns. This mirrors the fixture in
//! `crates/ah-tui/tests/click_to_open.rs`, which covers the same guarantee for
//! `ah_mux_ah::AhPane::kill`.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nix::sys::signal::{SigHandler, Signal};
use nix::unistd::Pid;

use super::container::{ProcessTreeContainedProcess, ProcessTreeContainer};
use super::tree::{
    ProcessIdentity, ProcessTable, is_signallable_pid, process_table_scans, walk_descendants,
};
use crate::error::ContainError;
use crate::tier::ContainmentTier;
use crate::traits::{ContainedProcess, ProcessContainer};

// ---------------------------------------------------------------------------
// Fixture protocol
// ---------------------------------------------------------------------------

/// Role this process plays in the fixture. Unset during a normal test run,
/// which is what makes [`macos_container_fixture_process`] a no-op there.
const FIXTURE_ROLE_ENV: &str = "AH_PROC_CONTAIN_FIXTURE_ROLE";

/// Path this fixture process must publish its own PID to.
const FIXTURE_PID_FILE_ENV: &str = "AH_PROC_CONTAIN_FIXTURE_PID_FILE";

/// Path the root role hands down to the escapee role as *its* PID file.
///
/// Cleared in the escapee's environment so an escapee can never re-enter the
/// root role and fork-bomb the host.
const FIXTURE_ESCAPEE_PID_FILE_ENV: &str = "AH_PROC_CONTAIN_FIXTURE_ESCAPEE_PID_FILE";

/// libtest name of the fixture entry point, used to re-enter this binary.
const FIXTURE_TEST_NAME: &str = "macos::tests::macos_container_fixture_process";

const ROLE_ROOT: &str = "root";
const ROLE_ESCAPEE: &str = "escapee";

// ---------------------------------------------------------------------------
// Per-test logging
// ---------------------------------------------------------------------------

/// A log file unique to one test run.
///
/// The project's testing convention is that every test captures its full output
/// to its own file and prints only a path (plus size) on failure, so that a
/// failure is fully diagnosable without flooding a console or an AI context
/// window with passing-run noise.
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-proc-contain/macos");
        let _ = fs::create_dir_all(&directory);
        // A PID+nanosecond suffix keeps concurrent runs of the same test (retries,
        // or two workspaces sharing a target dir) from overwriting each other.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        let unique = format!("{}-{nanos}", std::process::id());
        let path = directory.join(format!("{name}-{unique}.log"));
        let Ok(mut file) = fs::File::create(&path) else {
            panic!("could not create test log at {}", path.display());
        };
        let _ = writeln!(file, "test={name}");
        Self { path, file }
    }

    fn record(&mut self, line: impl std::fmt::Display) {
        let _ = writeln!(self.file, "{line}");
        let _ = self.file.flush();
    }

    /// The hint printed on failure: enough to find the log, nothing more.
    fn hint(&self) -> String {
        let size = fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }
}

// ---------------------------------------------------------------------------
// Fixture roles
// ---------------------------------------------------------------------------

fn publish_fixture_pid() {
    let Some(raw) = std::env::var_os(FIXTURE_PID_FILE_ENV) else {
        panic!("{FIXTURE_PID_FILE_ENV} must name the fixture PID file");
    };
    let path = PathBuf::from(raw);
    // Staged then renamed, so a polling test can never observe (and fail to
    // parse) a half-written PID.
    let staging = path.with_extension("pid.tmp");
    let Ok(()) = fs::write(&staging, format!("{}\n", std::process::id())) else {
        panic!("could not stage fixture pid at {}", staging.display());
    };
    let Ok(()) = fs::rename(&staging, &path) else {
        panic!("could not publish fixture pid to {}", path.display());
    };
}

/// Survive the graceful half of the escalation.
///
/// Without this the test would pass against an implementation that only ever
/// sends SIGTERM.
fn ignore_graceful_termination_signals() {
    for signal in [Signal::SIGTERM, Signal::SIGHUP, Signal::SIGINT] {
        // SAFETY: installing SIG_IGN for a catchable signal is always valid and
        // touches no memory owned by this process.
        let installed = unsafe { nix::sys::signal::signal(signal, SigHandler::SigIgn) };
        assert!(installed.is_ok(), "ignore {signal:?}");
    }
}

/// Block forever; a fixture process may only ever be removed by SIGKILL.
fn park_forever() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(30));
    }
}

/// The root the container owns: starts the session-escaping descendant, then
/// hangs while ignoring graceful signals.
///
/// `clippy::zombie_processes` is allowed deliberately: not reaping the
/// descendant is exactly what a daemonizing launcher does, and it is what the
/// code under test has to cope with. Calling `wait()` here would block forever
/// anyway, since the descendant never exits on its own.
#[allow(clippy::zombie_processes)]
fn run_root_role() -> ! {
    use std::os::unix::process::CommandExt as _;

    let Some(escapee_pid_file) = std::env::var_os(FIXTURE_ESCAPEE_PID_FILE_ENV) else {
        panic!("{FIXTURE_ESCAPEE_PID_FILE_ENV} must name the escapee PID file");
    };
    let escapee_pid_file = PathBuf::from(escapee_pid_file);
    // Keep the escapee's diagnostics: its stdio must not stay on the parent's
    // (a daemonizing helper closes it), but silently discarding a panic would
    // turn any future breakage into an unexplained readiness timeout.
    let escapee_log = escapee_pid_file.with_extension("pid.log");

    let Ok(current_exe) = std::env::current_exe() else {
        panic!("fixture root cannot locate its own binary");
    };
    let mut command = Command::new(current_exe);
    command
        .arg("--exact")
        .arg(FIXTURE_TEST_NAME)
        .arg("--nocapture")
        .env(FIXTURE_ROLE_ENV, ROLE_ESCAPEE)
        .env(FIXTURE_PID_FILE_ENV, &escapee_pid_file)
        // Never let the escapee re-enter the root role.
        .env_remove(FIXTURE_ESCAPEE_PID_FILE_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    match fs::File::create(&escapee_log) {
        Ok(file) => {
            command.stderr(Stdio::from(file));
        }
        Err(_) => {
            command.stderr(Stdio::null());
        }
    }

    // SAFETY: `setsid` is async-signal-safe and is the only call made in the
    // forked child before exec.
    unsafe {
        command.pre_exec(|| {
            nix::unistd::setsid()
                .map(|_| ())
                .map_err(|errno| std::io::Error::from_raw_os_error(errno as i32))
        });
    }

    let Ok(_escapee) = command.spawn() else {
        panic!("fixture root could not spawn the escapee");
    };

    // Ignore signals only after the escapee exists: a SIGTERM that arrived
    // during the spawn would otherwise leave a root with no descendant.
    ignore_graceful_termination_signals();
    publish_fixture_pid();
    park_forever();
}

/// The descendant: already out of the root's session (its parent did the
/// `setsid` in `pre_exec`), now also deaf to graceful signals.
fn run_escapee_role() -> ! {
    ignore_graceful_termination_signals();
    publish_fixture_pid();
    park_forever();
}

/// Fixture entry point. A no-op during a normal suite run.
#[test]
#[serial_test::parallel(process_state)]
fn macos_container_fixture_process() {
    let Some(role) = std::env::var_os(FIXTURE_ROLE_ENV) else {
        return;
    };
    match role.to_str() {
        Some(ROLE_ROOT) => run_root_role(),
        Some(ROLE_ESCAPEE) => run_escapee_role(),
        other => panic!("unknown fixture role {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Helpers shared by the process-spawning tests
// ---------------------------------------------------------------------------

/// Poll `condition` until it is true or `timeout` elapses.
fn wait_for(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Read a PID a fixture process published, waiting for it to appear.
fn wait_for_published_pid(path: &Path, timeout: Duration) -> Option<u32> {
    let mut pid = None;
    wait_for(timeout, || {
        pid = fs::read_to_string(path).ok().and_then(|text| text.trim().parse::<u32>().ok());
        pid.is_some()
    });
    pid
}

fn pid_is_alive(pid: u32) -> bool {
    ProcessTable::capture().start_time_of(pid).is_some()
}

/// Start the fixture root under a container, and return it with both PIDs.
///
/// Returns `None` when the fixture could not be brought up, so the caller can
/// fail with its own log hint rather than this helper panicking opaquely.
struct Fixture {
    container: ProcessTreeContainedProcess,
    root_pid: u32,
    escapee_pid: u32,
    _scratch: tempfile::TempDir,
}

impl Fixture {
    fn start(log: &mut TestLog) -> Fixture {
        let Ok(scratch) = tempfile::tempdir() else {
            panic!("could not create fixture scratch directory; {}", log.hint());
        };
        let root_pid_file = scratch.path().join("root.pid");
        let escapee_pid_file = scratch.path().join("escapee.pid");

        let Ok(current_exe) = std::env::current_exe() else {
            panic!("cannot locate the test binary; {}", log.hint());
        };
        let mut command = Command::new(current_exe);
        command
            .arg("--exact")
            .arg(FIXTURE_TEST_NAME)
            .arg("--nocapture")
            .env(FIXTURE_ROLE_ENV, ROLE_ROOT)
            .env(FIXTURE_PID_FILE_ENV, &root_pid_file)
            .env(FIXTURE_ESCAPEE_PID_FILE_ENV, &escapee_pid_file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let Ok(child) = command.spawn() else {
            panic!("could not spawn the fixture root; {}", log.hint());
        };
        let spawned_pid = child.id();
        log.record(format!("spawned fixture root pid={spawned_pid}"));

        let container = match ProcessTreeContainedProcess::adopt(child) {
            Ok(container) => container,
            Err(error) => panic!("could not adopt the fixture root: {error}; {}", log.hint()),
        };

        let readiness = Duration::from_secs(30);
        let Some(root_pid) = wait_for_published_pid(&root_pid_file, readiness) else {
            panic!("fixture root never published its pid; {}", log.hint());
        };
        let Some(escapee_pid) = wait_for_published_pid(&escapee_pid_file, readiness) else {
            panic!("fixture escapee never published its pid; {}", log.hint());
        };
        log.record(format!(
            "fixture ready root={root_pid} escapee={escapee_pid}"
        ));
        assert_eq!(
            root_pid, spawned_pid,
            "the adopted child is the fixture root"
        );

        Fixture {
            container,
            root_pid,
            escapee_pid,
            _scratch: scratch,
        }
    }
}

/// Best-effort teardown so a failing assertion cannot leak parked processes.
impl Drop for Fixture {
    fn drop(&mut self) {
        for pid in [self.escapee_pid, self.root_pid] {
            if is_signallable_pid(pid) {
                if let Ok(raw) = i32::try_from(pid) {
                    let _ = nix::sys::signal::kill(Pid::from_raw(raw), Signal::SIGKILL);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tier and trait-contract tests (no child processes required)
// ---------------------------------------------------------------------------

#[test]
#[serial_test::parallel(process_state)]
fn the_macos_container_reports_process_group_only() {
    let container = ProcessTreeContainer::new();
    assert_eq!(container.tier(), ContainmentTier::ProcessGroupOnly);
}

/// The tier's capability predicates must be the ones that are actually true of
/// this container, which is the entire justification for reusing the variant
/// rather than adding a fourth. If any of these ever stops matching reality,
/// the tier choice has to be revisited rather than the assertion relaxed.
#[test]
#[serial_test::parallel(process_state)]
fn the_reported_tier_describes_this_containers_real_capabilities() {
    let tier = ProcessTreeContainer::new().tier();
    assert!(
        !tier.supports_atomic_freeze(),
        "there is no freezer on macOS, and `freeze` refuses"
    );
    assert!(
        !tier.is_escape_proof(),
        "a descendant that double-forks between observations is unreachable"
    );
    assert!(
        tier.requires_pid_enumeration(),
        "every operation walks and enumerates the tree"
    );
}

#[test]
#[serial_test::parallel(process_state)]
fn freeze_and_thaw_refuse_rather_than_pretending() {
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg("sleep 30");
    let container = ProcessTreeContainer::new();
    let Ok(contained) = container.spawn(&command) else {
        panic!("spawning /bin/sh must succeed");
    };

    assert!(matches!(
        contained.freeze(),
        Err(ContainError::FreezeNotSupported)
    ));
    assert!(matches!(
        contained.thaw(),
        Err(ContainError::FreezeNotSupported)
    ));

    let _ = contained.kill();
    let _ = contained.wait_empty(Duration::from_secs(5));
}

#[test]
#[serial_test::parallel(process_state)]
fn attaching_to_an_illegal_or_dead_root_is_refused() {
    // PID 1 is launchd; PID 0 is the kernel task; self must never be a root.
    assert!(matches!(
        ProcessTreeContainedProcess::attach(1),
        Err(ContainError::ContainerNotFound(_))
    ));
    assert!(matches!(
        ProcessTreeContainedProcess::attach(0),
        Err(ContainError::ContainerNotFound(_))
    ));
    assert!(matches!(
        ProcessTreeContainedProcess::attach(std::process::id()),
        Err(ContainError::ContainerNotFound(_))
    ));
}

#[test]
#[serial_test::parallel(process_state)]
fn wait_empty_with_a_zero_timeout_performs_exactly_one_check() {
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg("sleep 30");
    let container = ProcessTreeContainer::new();
    let Ok(contained) = container.spawn(&command) else {
        panic!("spawning /bin/sh must succeed");
    };

    let started = Instant::now();
    let empty = contained.wait_empty(Duration::ZERO);
    let elapsed = started.elapsed();
    assert_eq!(empty.ok(), Some(false), "a running tree is not empty");
    assert!(
        elapsed < Duration::from_secs(1),
        "a zero timeout must not wait; took {elapsed:?}"
    );

    let _ = contained.kill();
    let _ = contained.wait_empty(Duration::from_secs(5));
}

// ---------------------------------------------------------------------------
// Tree discovery and termination
// ---------------------------------------------------------------------------

#[test]
#[serial_test::parallel(process_state)]
fn the_spawned_tree_is_enumerated_and_killed() {
    let mut log = TestLog::new("the_spawned_tree_is_enumerated_and_killed");

    // `sh` execs a grandchild, so the container must report two PIDs at
    // different depths rather than only the root it spawned.
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg("sleep 120 & wait");
    let container = ProcessTreeContainer::new();
    let Ok(contained) = container.spawn(&command) else {
        panic!("spawning /bin/sh must succeed; {}", log.hint());
    };

    let mut pids = Vec::new();
    let found = wait_for(Duration::from_secs(30), || {
        pids = contained.list_pids().unwrap_or_default();
        pids.len() >= 2
    });
    log.record(format!("enumerated pids={pids:?}"));
    assert!(
        found,
        "the `sleep` grandchild must be discovered; {}",
        log.hint()
    );

    // The spawned root must lead its *own* process group. This is a shipped
    // deliverable (`Command::process_group(0)`), and without this block deleting
    // that call breaks no test at all. Asserted order-independently, because
    // `ContainedProcess::list_pids` does not promise an order: every member must
    // share one process group, that group must not be the test runner's, and the
    // group id must itself be a member — which is what "the root leads it" means.
    let Ok(own_pgid) = nix::unistd::getpgid(None) else {
        panic!("could not read the test runner's pgid; {}", log.hint());
    };
    let member_pgids: Vec<Pid> = pids
        .iter()
        .map(|&pid| {
            let Ok(raw) = i32::try_from(pid) else {
                panic!("listed pid {pid} does not fit in pid_t; {}", log.hint());
            };
            let Ok(pgid) = nix::unistd::getpgid(Some(Pid::from_raw(raw))) else {
                panic!("could not read the pgid of {pid}; {}", log.hint());
            };
            pgid
        })
        .collect();
    log.record(format!(
        "runner pgid={own_pgid:?} member pgids={member_pgids:?}"
    ));
    let Some(&group) = member_pgids.first() else {
        panic!("the enumerated tree must be non-empty; {}", log.hint());
    };
    assert!(
        member_pgids.iter().all(|pgid| *pgid == group),
        "the spawned tree must share one process group; {}",
        log.hint()
    );
    assert_ne!(
        group,
        own_pgid,
        "the tree must be spawned into a new group, not the runner's; {}",
        log.hint()
    );
    let Ok(group_raw) = u32::try_from(group.as_raw()) else {
        panic!("pgid {group:?} is not a valid pid; {}", log.hint());
    };
    assert!(
        pids.contains(&group_raw),
        "the container root must lead the group it was spawned into; {}",
        log.hint()
    );

    assert!(
        contained.kill().is_ok(),
        "kill must succeed; {}",
        log.hint()
    );
    let emptied = contained.wait_empty(Duration::from_secs(10));
    assert_eq!(
        emptied.ok(),
        Some(true),
        "the tree must empty; {}",
        log.hint()
    );

    for pid in pids {
        assert!(
            !pid_is_alive(pid),
            "pid {pid} survived kill; {}",
            log.hint()
        );
    }
}

/// The guarantee this whole module exists for.
///
/// A descendant that has left the session, left the process group, and ignores
/// SIGTERM/SIGHUP/SIGINT is still terminated. The test asserts the escape
/// explicitly (different session, different process group) so that it cannot
/// quietly degrade into a check a `killpg` implementation would also pass.
#[test]
#[serial_test::parallel(process_state)]
fn a_setsid_escapee_that_ignores_graceful_signals_is_still_terminated() {
    let mut log =
        TestLog::new("a_setsid_escapee_that_ignores_graceful_signals_is_still_terminated");
    let fixture = Fixture::start(&mut log);

    let Ok(root_raw) = i32::try_from(fixture.root_pid) else {
        panic!("root pid does not fit in pid_t; {}", log.hint());
    };
    let Ok(escapee_raw) = i32::try_from(fixture.escapee_pid) else {
        panic!("escapee pid does not fit in pid_t; {}", log.hint());
    };

    // (1) The escapee really did leave the root's session and process group.
    let root_sid = nix::unistd::getsid(Some(Pid::from_raw(root_raw)));
    let escapee_sid = nix::unistd::getsid(Some(Pid::from_raw(escapee_raw)));
    let root_pgid = nix::unistd::getpgid(Some(Pid::from_raw(root_raw)));
    let escapee_pgid = nix::unistd::getpgid(Some(Pid::from_raw(escapee_raw)));
    log.record(format!(
        "root sid={root_sid:?} pgid={root_pgid:?}; escapee sid={escapee_sid:?} pgid={escapee_pgid:?}"
    ));
    assert!(
        root_sid.is_ok() && escapee_sid.is_ok(),
        "sessions readable; {}",
        log.hint()
    );
    assert_ne!(
        root_sid.ok(),
        escapee_sid.ok(),
        "the escapee must be in a different session, or this test proves nothing; {}",
        log.hint()
    );
    assert_ne!(
        root_pgid.ok(),
        escapee_pgid.ok(),
        "the escapee must be in a different process group, or `killpg` would suffice; {}",
        log.hint()
    );
    assert_eq!(
        escapee_pgid.ok(),
        Some(Pid::from_raw(escapee_raw)),
        "a `setsid` escapee leads its own group; {}",
        log.hint()
    );

    // (2) The container nevertheless sees it, because `setsid` does not break
    //     the PPID link the walk follows.
    let listed = fixture.container.list_pids().unwrap_or_default();
    log.record(format!("listed={listed:?}"));
    assert!(
        listed.contains(&fixture.root_pid) && listed.contains(&fixture.escapee_pid),
        "the tree walk must find the escapee; {}",
        log.hint()
    );

    // (3) The full escalation terminates both, despite SIGTERM being ignored.
    let terminated = fixture
        .container
        .terminate(super::DEFAULT_GRACEFUL_TIMEOUT, Duration::from_secs(5));
    log.record(format!("terminate -> {terminated:?}"));
    assert_eq!(
        terminated.as_deref().map(<[u32]>::to_vec),
        Ok(Vec::new()),
        "no survivor is permitted; {}",
        log.hint()
    );
    assert!(
        !pid_is_alive(fixture.root_pid),
        "root survived; {}",
        log.hint()
    );
    assert!(
        !pid_is_alive(fixture.escapee_pid),
        "the setsid escapee survived; {}",
        log.hint()
    );
}

/// A helper observed before the root died is still terminated afterwards.
///
/// This is the property that distinguishes the container's cumulative
/// membership from a single pre-kill snapshot. Once the root exits, the escapee
/// is reparented to `launchd` and no PPID link connects it to the container any
/// more — only the remembered identity does.
#[test]
#[serial_test::parallel(process_state)]
fn a_reparented_helper_observed_before_the_root_died_is_still_terminated() {
    let mut log =
        TestLog::new("a_reparented_helper_observed_before_the_root_died_is_still_terminated");
    let fixture = Fixture::start(&mut log);

    // Observe while the root still owns the escapee. This is the only moment at
    // which the link exists.
    let listed = fixture.container.list_pids().unwrap_or_default();
    log.record(format!("observed before root death: {listed:?}"));
    assert!(
        listed.contains(&fixture.escapee_pid),
        "the escapee must be observed before the root dies; {}",
        log.hint()
    );

    // Kill the root out from under the container, exactly as an agent crashing
    // would. The escapee is reparented to launchd.
    let Ok(root_raw) = i32::try_from(fixture.root_pid) else {
        panic!("root pid does not fit in pid_t; {}", log.hint());
    };
    let killed = nix::sys::signal::kill(Pid::from_raw(root_raw), Signal::SIGKILL);
    assert!(
        killed.is_ok(),
        "could not kill the root directly; {}",
        log.hint()
    );
    let gone = wait_for(Duration::from_secs(10), || {
        // `list_pids` reaps the owned root as a side effect, which is what lets
        // the PID leave the table instead of lingering as a zombie.
        let _ = fixture.container.list_pids();
        !pid_is_alive(fixture.root_pid)
    });
    assert!(gone, "the root did not die; {}", log.hint());
    assert!(
        pid_is_alive(fixture.escapee_pid),
        "the escapee must outlive its parent, or this test proves nothing; {}",
        log.hint()
    );

    let listed_after = fixture.container.list_pids().unwrap_or_default();
    log.record(format!("observed after root death: {listed_after:?}"));
    assert!(
        listed_after.contains(&fixture.escapee_pid),
        "a reparented member must stay in the container; {}",
        log.hint()
    );

    let terminated = fixture
        .container
        .terminate(super::DEFAULT_GRACEFUL_TIMEOUT, Duration::from_secs(5));
    log.record(format!("terminate -> {terminated:?}"));
    assert_eq!(
        terminated.as_deref().map(<[u32]>::to_vec),
        Ok(Vec::new()),
        "no survivor is permitted; {}",
        log.hint()
    );
    assert!(
        !pid_is_alive(fixture.escapee_pid),
        "the reparented escapee survived; {}",
        log.hint()
    );
}

/// The container must never signal a PID that has been recycled onto a
/// different process.
#[test]
#[serial_test::parallel(process_state)]
fn a_recycled_pid_is_not_signalled_in_place_of_the_process_that_left() {
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg("sleep 60");
    let container = ProcessTreeContainer::new();
    let Ok(contained) = container.spawn(&command) else {
        panic!("spawning /bin/sh must succeed");
    };

    let pids = contained.list_pids().unwrap_or_default();
    assert!(!pids.is_empty(), "the spawned root must be listed");

    // Forge an identity with the right PID and the wrong start time — the shape
    // a recycled PID takes — and confirm the signal is withheld.
    let table = ProcessTable::capture();
    let Some(pid) = pids.first().copied() else {
        panic!("listed pids must be non-empty");
    };
    let Some(start_time) = table.start_time_of(pid) else {
        panic!("the listed pid must be live");
    };
    let mut table = ProcessTable::capture();
    let stale = ProcessIdentity {
        pid,
        start_time: start_time.wrapping_add(1),
        depth: 0,
    };
    let outcome = super::tree::signal_identity(&mut table, &stale, Signal::SIGKILL);
    assert_eq!(outcome, super::tree::SignalOutcome::Absent);
    assert!(
        pid_is_alive(pid),
        "a stale identity must not have killed the process"
    );

    let _ = contained.kill();
    let _ = contained.wait_empty(Duration::from_secs(5));
}

/// A watchdog observes every tree it guards on every tick, so observing must
/// cost the size of the tree and not a scan of the machine: on a busy host a
/// scan per tree per tick held an agent wrapper at a core. `list_pids`,
/// `wait_empty` and `is_empty` are the observing calls; none may capture the
/// process table. (Exclusive with the other tests, which signal and so do
/// capture it, because the scan counter is process-wide.)
#[test]
#[serial_test::serial(process_state)]
fn observing_a_tree_does_not_scan_the_process_table() {
    let mut log = TestLog::new("observing_a_tree_does_not_scan_the_process_table");
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg("sleep 120 & wait");
    let container = ProcessTreeContainer::new();
    let Ok(contained) = container.spawn(&command) else {
        panic!("spawning /bin/sh must succeed; {}", log.hint());
    };
    let mut pids = Vec::new();
    assert!(
        wait_for(Duration::from_secs(30), || {
            pids = contained.list_pids().unwrap_or_default();
            pids.len() >= 2
        }),
        "the `sleep` grandchild must be discovered; {}",
        log.hint()
    );

    let before = process_table_scans();
    for _ in 0..25 {
        let listed = contained.list_pids().unwrap_or_default();
        assert!(
            listed.len() >= 2,
            "the tree stays observable; {}",
            log.hint()
        );
        assert_eq!(contained.wait_empty(Duration::ZERO).ok(), Some(false));
    }
    let scans = process_table_scans() - before;
    log.record(format!(
        "{scans} full process-table scans over 25 observations"
    ));
    assert_eq!(
        scans,
        0,
        "observing a tree captured the whole process table {scans} times; {}",
        log.hint()
    );

    assert!(
        contained.kill().is_ok(),
        "kill must succeed; {}",
        log.hint()
    );
    assert_eq!(
        contained.wait_empty(Duration::from_secs(10)).ok(),
        Some(true)
    );
}

/// The targeted walk must find what the table walk finds, `setsid()` escapee
/// included, with identical identities, or switching the watchdog to it would
/// quietly shrink what a tree is.
#[test]
#[serial_test::parallel(process_state)]
fn the_targeted_walk_agrees_with_the_table_walk() {
    let mut log = TestLog::new("the_targeted_walk_agrees_with_the_table_walk");
    let fixture = Fixture::start(&mut log);
    let table = ProcessTable::capture();
    let Some(root) = table.identify(fixture.root_pid, 0) else {
        panic!("the fixture root must be in the table; {}", log.hint());
    };
    let by_table = table.descendants_of(&root);
    let by_walk = walk_descendants(std::slice::from_ref(&root));
    log.record(format!(
        "table walk {by_table:?}; targeted walk {by_walk:?}"
    ));
    assert!(
        by_walk.iter().any(|member| member.pid == fixture.escapee_pid),
        "the escapee must be found; {}",
        log.hint()
    );
    assert_eq!(by_walk, by_table, "the two walks disagree; {}", log.hint());

    let stale = ProcessIdentity {
        start_time: root.start_time.wrapping_add(3),
        ..root
    };
    assert!(
        walk_descendants(&[stale]).is_empty(),
        "a recycled root must contribute nothing; {}",
        log.hint()
    );
}
