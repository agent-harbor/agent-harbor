// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A command the agent put in the background itself is registered with the
//! session's manager without being taken over (`specs/Agent-Anti-Halting.md`
//! § "A command the agent backgrounded itself"; BG5 of
//! `milestones/2026-12-18-Agent-Backgrounding.milestones.org`).
//!
//! No mocks: the commands are real processes, their descriptors and cgroup
//! are read from `/proc`, and every request goes through the manager's
//! control answer, the same one the `ah agent` commands reach over the
//! session's socket.
//!
//! The pid-reuse test needs a pid to recur on purpose. It re-runs itself in
//! a new user and pid namespace (`unshare --user --map-root-user --pid
//! --fork --mount-proc`), where it may write `ns_last_pid` and so give a new
//! process the pid of the one it registered.
//!
//! @tag integration

#![cfg(target_os = "linux")]

use std::fs::File;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use ah_process_output::ReliableOutput;
use std::time::{Duration, Instant};

use ah_background_proc::{
    BackgroundOrigin, BackgroundProcessManager, ControlAnswer, ControlOp, KeySequence,
    ManagerConfig,
};

/// The environment variable that marks the run inside the namespaces.
const INSIDE_NAMESPACES: &str = "AH_BG5_PID_REUSE_INSIDE";

/// A log file of this test's own, named on failure.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-bg5-registration-tests");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    fn at(&self) -> String {
        format!("(log: {})", self.path.display())
    }
}

/// What registration must leave unchanged about a process: the identity of
/// each standard descriptor (device, inode and type of what it is open on),
/// its parent, process group, session and cgroup.
#[derive(Debug, PartialEq, Eq)]
struct Placement {
    descriptors: Vec<(u64, u64, u32)>,
    parent: String,
    group: String,
    session: String,
    cgroup: String,
}

fn placement(pid: u32) -> Placement {
    let descriptors = (0..3)
        .map(|fd| {
            let metadata = std::fs::metadata(format!("/proc/{pid}/fd/{fd}"))
                .unwrap_or_else(|error| panic!("fd {fd} of {pid}: {error}"));
            (
                metadata.dev(),
                metadata.ino(),
                metadata.mode() & libc::S_IFMT,
            )
        })
        .collect();
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("stat");
    // The fields after the parenthesised command name: state, ppid, pgrp, sid.
    let after = stat.rsplit_once(')').map(|(_, rest)| rest).expect("stat format");
    let fields: Vec<&str> = after.split_whitespace().collect();
    Placement {
        descriptors,
        parent: fields[1].to_string(),
        group: fields[2].to_string(),
        session: fields[3].to_string(),
        cgroup: std::fs::read_to_string(format!("/proc/{pid}/cgroup")).expect("cgroup"),
    }
}

/// A background command shaped like Claude Code's: standard output a regular
/// file, standard input a pipe. It prints a marker and then keeps running in
/// the same process (`exec`).
fn spawn_background_command(output: &Path, marker: &str) -> Child {
    let stdout = File::create(output).expect("output file");
    Command::new("sh")
        .arg("-c")
        .arg(format!("printf '%s\\n' {marker}; exec sleep 300"))
        .stdin(Stdio::piped())
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn")
}

/// The process's start as the monitor reads it when it starts monitoring.
fn start_of(pid: u32) -> u64 {
    ah_background_proc::host_process(pid).expect("a running process").start
}

fn wait_until(what: &str, deadline: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn file_contains(path: &Path, text: &str) -> bool {
    std::fs::read_to_string(path).is_ok_and(|contents| contents.contains(text))
}

/// A manager whose deadline has already passed for anything it would time out.
fn manager_with_no_time_left() -> BackgroundProcessManager {
    BackgroundProcessManager::new(ManagerConfig::default().with_timeout(Duration::ZERO))
}

fn answer(manager: &mut BackgroundProcessManager, op: ControlOp) -> ControlAnswer {
    manager.answer_control("ses_bg5", op)
}

/// A command the agent backgrounded is listed and reachable, and nothing
/// about it changes: its descriptors, parent, group, session and cgroup are
/// the same after registration, its output file's tail is its view, keys are
/// refused (no terminal of Agent Harbor's), and `kill` ends it.
#[test]
fn a_native_background_command_is_listed_and_reachable_without_changing_its_descriptors() {
    let mut log = TestLog::new("listed-and-reachable");
    let dir = tempfile::tempdir().expect("tempdir");
    let output = dir.path().join("bg-output.txt");
    let mut child = spawn_background_command(&output, "BG5-OUTPUT-MARKER");
    let pid = child.id();
    wait_until("the marker", Duration::from_secs(10), || {
        file_contains(&output, "BG5-OUTPUT-MARKER")
    });

    let mut manager = manager_with_no_time_left();
    // Negative control: nothing is listed until the command is registered.
    let ControlAnswer::Background { processes, .. } =
        answer(&mut manager, ControlOp::ListBackground {})
    else {
        panic!("a listing");
    };
    assert!(processes.is_empty(), "nothing registered yet");

    let before = placement(pid);
    log.line(format!("before: {before:?}"));
    let key = manager
        .register_agent_backgrounded(
            pid,
            start_of(pid),
            "sleep 300".into(),
            "cmd-bg5-a",
            Some(&output),
        )
        .expect("registered");
    // A second report of the same command changes nothing.
    let again = manager
        .register_agent_backgrounded(
            pid,
            start_of(pid),
            "sleep 300".into(),
            "cmd-bg5-a",
            Some(&output),
        )
        .expect("registered again");
    assert_eq!(again, key, "the same command is not registered twice");
    // Nor under no command id at all: its root pid still names it.
    let by_pid = manager
        .register_agent_backgrounded(pid, start_of(pid), "sleep 300".into(), "", None)
        .expect("registered by pid");
    assert_eq!(by_pid, key, "the same process is not registered twice");
    assert_eq!(manager.agent_owned_count(), 1);
    // The watchdog's tick with every deadline passed neither ends nor
    // drops it: it has no deadline.
    let removed = manager.cleanup_expired();
    assert!(
        removed.is_empty(),
        "nothing expired: {removed:?} {}",
        log.at()
    );
    let after = placement(pid);
    log.line(format!("after: {after:?}"));
    assert_eq!(after, before, "registration changed nothing {}", log.at());

    let ControlAnswer::Background { processes, .. } =
        answer(&mut manager, ControlOp::ListBackground {})
    else {
        panic!("a listing");
    };
    log.line(format!("listed: {processes:?}"));
    assert_eq!(processes.len(), 1, "{}", log.at());
    let entry = &processes[0];
    assert_eq!(entry.id, "cmd-bg5-a");
    assert_eq!(entry.pid, pid);
    assert_eq!(entry.origin, BackgroundOrigin::Agent);
    assert!(!entry.taken_over && !entry.has_terminal);
    assert_eq!(entry.auto_terminate_in_secs, None, "no deadline");

    let snapshot = answer(
        &mut manager,
        ControlOp::PtySnapshot {
            id: "cmd-bg5-a".into(),
            max_lines: 10,
        },
    );
    log.line(format!("snapshot: {snapshot:?}"));
    assert!(
        matches!(&snapshot, ControlAnswer::Snapshot { lines, .. }
            if lines.iter().any(|line| line == "BG5-OUTPUT-MARKER")),
        "the view is the output file's tail {}",
        log.at()
    );

    let keys = manager.send_keys(key, &KeySequence::from_text("y"));
    assert!(
        matches!(keys, Err(ah_background_proc::InteractError::NoTerminal(_))),
        "keys need a terminal of Agent Harbor's: {keys:?}"
    );
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "still running"
    );

    let killed = answer(
        &mut manager,
        ControlOp::Kill {
            id: "cmd-bg5".into(),
        },
    );
    log.line(format!("kill: {killed:?}"));
    assert!(
        matches!(&killed, ControlAnswer::Killed { survivors, .. } if survivors.is_empty()),
        "kill ends it {}",
        log.at()
    );
    let status = child.wait().expect("wait");
    assert!(status.code().is_none(), "ended by a signal: {status:?}");
    assert_eq!(manager.agent_owned_count(), 0);
    assert!(manager.is_empty(), "its entry left the manager");
}

/// The output file a report names is the command's view only when it is the
/// file the command writes to: a report naming another regular file gives no
/// view, so a report can never point a view at a file the command does not
/// write (on Linux, where the command's own descriptor 1 is opened).
#[cfg(target_os = "linux")]
#[test]
fn a_named_file_that_is_not_the_commands_output_gives_no_view() {
    let mut log = TestLog::new("named-file-not-output");
    let dir = tempfile::tempdir().expect("tempdir");
    let output = dir.path().join("real-output.txt");
    let decoy = dir.path().join("decoy.txt");
    std::fs::write(&decoy, "BG5-DECOY\n").expect("decoy");
    let mut child = spawn_background_command(&output, "BG5-REAL");
    let pid = child.id();
    wait_until("the marker", Duration::from_secs(10), || {
        file_contains(&output, "BG5-REAL")
    });

    let mut manager = manager_with_no_time_left();
    manager
        .register_agent_backgrounded(
            pid,
            start_of(pid),
            "sleep 300".into(),
            "cmd-decoy",
            Some(&decoy),
        )
        .expect("registered");
    let snapshot = answer(
        &mut manager,
        ControlOp::PtySnapshot {
            id: "cmd-decoy".into(),
            max_lines: 10,
        },
    );
    log.line(format!("snapshot: {snapshot:?}"));
    assert!(
        matches!(&snapshot, ControlAnswer::Refused { message }
            if message.contains("neither a terminal nor an output file")),
        "no view of a file the command does not write (and not refused for another reason) {}",
        log.at()
    );
    // Vacuity guard: the command does write to its own file, which the same
    // registration path shows when the report names it.
    manager.terminate_all();
    let _ = child.wait();
    let mut child = spawn_background_command(&output, "BG5-REAL-2");
    let pid = child.id();
    wait_until("the marker", Duration::from_secs(10), || {
        file_contains(&output, "BG5-REAL-2")
    });
    manager
        .register_agent_backgrounded(
            pid,
            start_of(pid),
            "sleep 300".into(),
            "cmd-real",
            Some(&output),
        )
        .expect("registered");
    let snapshot = answer(
        &mut manager,
        ControlOp::PtySnapshot {
            id: "cmd-real".into(),
            max_lines: 10,
        },
    );
    log.line(format!("snapshot: {snapshot:?}"));
    assert!(
        matches!(&snapshot, ControlAnswer::Snapshot { lines, .. }
            if lines.iter().any(|line| line == "BG5-REAL-2")),
        "the command's own output file is its view {}",
        log.at()
    );
    manager.terminate_all();
    let _ = child.wait();
}

/// A registered command that ends on its own leaves the manager on the next
/// tick; one still running at session end is terminated by `terminate_all`.
#[test]
fn a_native_background_command_ends_with_its_tree_and_is_reaped_at_session_end() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut manager = manager_with_no_time_left();

    // Runs until its standard input closes, so it is registered while it
    // runs however loaded the host is, and then ends on its own.
    let mut short = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .expect("spawn");
    manager
        .register_agent_backgrounded(
            short.id(),
            start_of(short.id()),
            "cat".into(),
            "cmd-short",
            None,
        )
        .expect("registered");
    drop(short.stdin.take());
    short.wait().expect("wait");
    manager.cleanup_expired();
    assert_eq!(
        manager.agent_owned_count(),
        0,
        "an ended command leaves the manager"
    );

    let output = dir.path().join("long.txt");
    let mut long = spawn_background_command(&output, "BG5-LONG");
    manager
        .register_agent_backgrounded(
            long.id(),
            start_of(long.id()),
            "sleep 300".into(),
            "cmd-long",
            Some(&output),
        )
        .expect("registered");
    let survivors = manager.terminate_all();
    assert!(survivors.is_empty(), "{survivors:?}");
    let status = long.wait().expect("wait");
    assert!(
        status.code().is_none(),
        "session end terminated it: {status:?}"
    );
    assert!(manager.is_empty());
}

/// A pid that names no running process registers nothing.
#[test]
fn a_pid_that_names_no_process_registers_nothing() {
    let mut gone = Command::new("true").spawn().expect("spawn");
    let pid = gone.id();
    gone.wait().expect("wait");
    let mut manager = manager_with_no_time_left();
    let registered = manager.register_agent_backgrounded(pid, 1, "true".into(), "cmd-gone", None);
    assert!(registered.is_err(), "{registered:?}");
    assert!(manager.is_empty());

    let mut other = Command::new("sleep").arg("300").spawn().expect("spawn");
    let start = start_of(other.id());
    let refused =
        manager.register_agent_backgrounded(other.id(), start + 1, "sleep".into(), "cmd-x", None);
    assert!(
        refused.is_err(),
        "another start is another process: {refused:?}"
    );
    assert!(manager.is_empty());
    assert!(
        other.try_wait().expect("try_wait").is_none(),
        "and it is untouched"
    );
    other.kill().expect("kill");
    other.wait().expect("reap");
}

/// A registered command ends, and a new process outside the session is then
/// given its pid. `kill` and `send-keys` for the registration are refused, the
/// new process is untouched, and the registration ends.
#[test]
fn a_registered_background_command_whose_pid_is_reused_is_never_signalled() {
    if std::env::var_os(INSIDE_NAMESPACES).is_none() {
        // Run this test again where pids can be chosen.
        let exe = std::env::current_exe().expect("test binary");
        let output = Command::new("unshare")
            .args([
                "--user",
                "--map-root-user",
                "--pid",
                "--fork",
                "--mount-proc",
            ])
            .arg(exe)
            .args([
                "--exact",
                "a_registered_background_command_whose_pid_is_reused_is_never_signalled",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(INSIDE_NAMESPACES, "1")
            .reliable_output()
            .expect("unshare (util-linux) runs");
        let mut log = TestLog::new("pid-reuse-outer");
        log.line(String::from_utf8_lossy(&output.stdout));
        log.line(String::from_utf8_lossy(&output.stderr));
        assert!(
            output.status.success(),
            "the run inside a new user and pid namespace failed {}",
            log.at()
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "the inner run ran the test {}",
            log.at()
        );
        return;
    }

    let mut log = TestLog::new("pid-reuse-inner");
    let mut registered = Command::new("sleep").arg("300").spawn().expect("spawn");
    let pid = registered.id();
    let mut manager = manager_with_no_time_left();
    let key = manager
        .register_agent_backgrounded(pid, start_of(pid), "sleep 300".into(), "cmd-reused", None)
        .expect("registered");
    registered.kill().expect("kill");
    registered.wait().expect("reap");

    // A start time is counted in clock ticks (10 ms at the usual HZ=100), so a
    // process started within the same tick as the one it replaces could not
    // be told from it; a real recycled pid comes much later than that.
    std::thread::sleep(Duration::from_millis(50));
    // The next process this namespace creates gets `pid`.
    std::fs::write("/proc/sys/kernel/ns_last_pid", (pid - 1).to_string())
        .expect("write ns_last_pid (root in the new user namespace)");
    let mut stranger = Command::new("sleep").arg("300").spawn().expect("spawn");
    log.line(format!("registered {pid}, stranger {}", stranger.id()));
    // Vacuity guard: the stranger really holds the registered pid.
    assert_eq!(stranger.id(), pid, "the pid recurred {}", log.at());

    let keys = manager.send_keys(key, &KeySequence::from_text("y"));
    assert!(
        matches!(keys, Err(ah_background_proc::InteractError::Ended(_))),
        "{keys:?} {}",
        log.at()
    );
    // The registration has ended, so `kill` no longer finds it; either way it
    // signals nothing.
    let killed = answer(
        &mut manager,
        ControlOp::Kill {
            id: "cmd-reused".into(),
        },
    );
    log.line(format!("kill: {killed:?}"));
    assert!(
        matches!(killed, ControlAnswer::Refused { .. }),
        "{killed:?} {}",
        log.at()
    );
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        stranger.try_wait().expect("try_wait").is_none(),
        "the stranger is alive {}",
        log.at()
    );
    assert!(manager.is_empty(), "the registration ended");
    stranger.kill().expect("kill");
    stranger.wait().expect("reap");
}

/// Same as above, asked first by `kill`: the identity check comes before any
/// signal, so the stranger survives a direct kill request too.
#[test]
fn a_kill_for_a_registration_whose_pid_is_reused_signals_nothing() {
    if std::env::var_os(INSIDE_NAMESPACES).is_none() {
        let exe = std::env::current_exe().expect("test binary");
        let output = Command::new("unshare")
            .args([
                "--user",
                "--map-root-user",
                "--pid",
                "--fork",
                "--mount-proc",
            ])
            .arg(exe)
            .args([
                "--exact",
                "a_kill_for_a_registration_whose_pid_is_reused_signals_nothing",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(INSIDE_NAMESPACES, "1")
            .reliable_output()
            .expect("unshare (util-linux) runs");
        let mut log = TestLog::new("pid-reuse-kill-outer");
        log.line(String::from_utf8_lossy(&output.stdout));
        log.line(String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "inner run failed {}", log.at());
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "the inner run ran the test {}",
            log.at()
        );
        return;
    }

    let mut registered = Command::new("sleep").arg("300").spawn().expect("spawn");
    let pid = registered.id();
    let mut manager = manager_with_no_time_left();
    manager
        .register_agent_backgrounded(pid, start_of(pid), "sleep 300".into(), "cmd-reused", None)
        .expect("registered");
    registered.kill().expect("kill");
    registered.wait().expect("reap");
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write("/proc/sys/kernel/ns_last_pid", (pid - 1).to_string())
        .expect("write ns_last_pid");
    let mut stranger = Command::new("sleep").arg("300").spawn().expect("spawn");
    assert_eq!(stranger.id(), pid, "the pid recurred");

    let killed = answer(
        &mut manager,
        ControlOp::Kill {
            id: "cmd-reused".into(),
        },
    );
    assert!(
        matches!(killed, ControlAnswer::Refused { .. }),
        "{killed:?}"
    );
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        stranger.try_wait().expect("try_wait").is_none(),
        "the stranger is alive"
    );
    assert!(manager.is_empty(), "the registration ended");
    stranger.kill().expect("kill");
    stranger.wait().expect("reap");
}
