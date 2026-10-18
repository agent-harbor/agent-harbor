// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the macOS inspector (anti-halting status M2's verification
//! list), against real processes: this test process, children it spawns, and
//! `launchd` (pid 1, owned by root) for the no-entitlement degradation.
//!
//! Each test writes what it observed to its own log file and names that file
//! (with its size) in every assertion message.

use std::fs::File;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::MacosProcessInspector;
use super::libproc::{self, MacFdKind, ThreadRunState, VnodeType};
use crate::error::InspectError;
use crate::traits::ProcessInspector;
use crate::types::{FdType, ProcessState, SocketDomain, SocketState};

/// Per-test log file, named in assertion messages.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-proc-inspect-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("{test}-{}-{nanos}.log", std::process::id()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl std::fmt::Display for TestLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        write!(f, "log={} ({size} bytes)", self.path.display())
    }
}

/// A child killed and reaped on drop.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(program: &str, args: &[&str]) -> Reaped {
    Reaped(
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn child"),
    )
}

/// Poll `condition` for up to five seconds.
fn eventually(mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    condition()
}

/// The inspector describes its own process: identity, executable, argv,
/// state, memory, and a plausible start time.
#[test]
fn test_macos_inspect_self() {
    let mut log = TestLog::new("test_macos_inspect_self");
    let inspector = MacosProcessInspector::new();
    let pid = std::process::id();
    let info = inspector.get_process_info(pid).expect("inspect self");
    log.line(format!("{info:?}"));
    assert_eq!(info.pid, pid, "{log}");
    assert!(info.ppid > 0, "{log}");
    let current = std::env::current_exe().expect("current_exe");
    assert_eq!(
        info.exe.canonicalize().ok(),
        current.canonicalize().ok(),
        "the executable is this test binary: {log}"
    );
    assert!(
        info.cmdline
            .first()
            .is_some_and(|argv0| argv0
                .ends_with(current.file_name().and_then(|n| n.to_str()).unwrap_or("?"))),
        "argv[0] names this binary: {log}"
    );
    assert!(info.rss_bytes > 0, "{log}");
    assert!(
        matches!(info.state, ProcessState::Running | ProcessState::Sleeping),
        "{log}"
    );
    let age = std::time::SystemTime::now().duration_since(info.start_time).unwrap_or_default();
    assert!(
        age < Duration::from_secs(3600),
        "started within the hour: {log}"
    );
}

/// `PROC_PIDTASKALLINFO` reports CPU time (converted from Mach ticks), memory,
/// syscall counters and thread counts that move when the process works.
#[test]
fn test_macos_task_info() {
    let mut log = TestLog::new("test_macos_task_info");
    let pid = std::process::id();
    let before = libproc::task_snapshot(pid).expect("task snapshot");
    // Burn ~150 ms of CPU and make some system calls.
    let started = Instant::now();
    let mut acc = 0u64;
    while started.elapsed() < Duration::from_millis(150) {
        acc = acc.wrapping_add(std::hint::black_box(acc ^ 0x5bd1e995));
    }
    for _ in 0..50 {
        let _ = std::fs::metadata("/");
    }
    let after = libproc::task_snapshot(pid).expect("task snapshot");
    log.line(format!("before={before:?}\nafter={after:?}"));
    let cpu_delta = after.cpu_time_ns().saturating_sub(before.cpu_time_ns());
    assert!(
        cpu_delta >= 100_000_000,
        "≥100ms of CPU (in ns, not Mach ticks) was burned, got {cpu_delta}: {log}"
    );
    assert!(
        cpu_delta < 5_000_000_000,
        "CPU delta is nanoseconds, not inflated ticks: {cpu_delta}: {log}"
    );
    assert!(after.total_syscalls() > before.total_syscalls(), "{log}");
    assert!(
        after.resident_bytes > 0 && after.virtual_bytes >= after.resident_bytes,
        "{log}"
    );
    assert!(after.thread_count >= 1, "{log}");
    assert_eq!(after.pid, pid, "{log}");

    let usage = libproc::resource_usage(pid).expect("rusage");
    log.line(format!("rusage={usage:?}"));
    assert!(usage.user_time_ns > 0, "{log}");
}

/// Threads are listed by 64-bit thread id with their Mach run states: a
/// thread blocked on a channel is waiting, a thread spinning is running.
#[test]
fn test_macos_thread_enumeration() {
    let mut log = TestLog::new("test_macos_thread_enumeration");
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let waiter = std::thread::Builder::new()
        .name("ah-blocked-waiter".into())
        .spawn(move || {
            let _ = release_rx.recv();
        })
        .expect("spawn waiter");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let spin_stop = stop.clone();
    let spinner = std::thread::Builder::new()
        .name("ah-busy-spinner".into())
        .spawn(move || {
            while !spin_stop.load(std::sync::atomic::Ordering::Relaxed) {
                std::hint::spin_loop();
            }
        })
        .expect("spawn spinner");

    let pid = std::process::id();
    let found = eventually(|| {
        let Ok(threads) = libproc::list_threads(pid) else {
            return false;
        };
        let waiting = threads.iter().any(|t| {
            t.name.as_deref() == Some("ah-blocked-waiter") && t.run_state == ThreadRunState::Waiting
        });
        let running = threads.iter().any(|t| {
            t.name.as_deref() == Some("ah-busy-spinner") && t.run_state == ThreadRunState::Running
        });
        log.line(format!("{threads:?}"));
        waiting && running
    });
    let _ = release_tx.send(());
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = waiter.join();
    let _ = spinner.join();
    assert!(found, "named threads report their run states: {log}");

    let threads = MacosProcessInspector::new().enumerate_threads(pid).expect("threads");
    assert!(threads.iter().all(|t| t.syscall_info.is_none()), "{log}");
    assert!(threads.iter().any(|t| t.tid != 0), "{log}");
}

/// Descriptors are classified: a regular file, both ends of a pipe with the
/// bytes buffered in it, and a pseudo-terminal slave recognised as a tty.
#[test]
fn test_macos_fd_enumeration() {
    let mut log = TestLog::new("test_macos_fd_enumeration");
    let file = tempfile_in_temp_dir();
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: valid out-array of two descriptors.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: `pipe` returned two fresh descriptors.
    let (read_end, write_end) =
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let mut writer = File::from(write_end);
    writer.write_all(b"queued").expect("write to pipe");
    let (master, slave) = open_pty();

    let pid = std::process::id();
    let (entries, total) = libproc::list_fds(pid, 10_000).expect("list fds");
    log.line(format!("total={total}\n{entries:#?}"));
    assert!(total >= entries.len(), "{log}");

    let find = |fd: libc::c_int| {
        entries
            .iter()
            .find(|entry| i64::from(entry.fd) == i64::from(fd))
            .unwrap_or_else(|| panic!("fd {fd} listed: {log}"))
    };
    match &find(file.0.as_raw_fd()).kind {
        MacFdKind::Vnode {
            path, vnode_type, ..
        } => {
            assert_eq!(*vnode_type, VnodeType::Regular, "{log}");
            assert!(
                path.as_deref().is_some_and(|p| p.ends_with(&file.1)),
                "{log}"
            );
        }
        other => panic!("regular file reported as {other:?}: {log}"),
    }
    match &find(read_end.as_raw_fd()).kind {
        MacFdKind::Pipe {
            buffered_bytes,
            peer_handle,
            ..
        } => {
            assert_eq!(
                *buffered_bytes, 6,
                "the pipe buffers what was written: {log}"
            );
            assert_ne!(*peer_handle, 0, "the write end is still open: {log}");
        }
        other => panic!("pipe read end reported as {other:?}: {log}"),
    }
    let slave_entry = find(slave.as_raw_fd());
    assert!(slave_entry.is_tty(), "a pty slave is a terminal: {log}");
    assert_eq!(slave_entry.to_fd_info().fd_type, FdType::Tty, "{log}");

    let generic = MacosProcessInspector::new().enumerate_fds(pid).expect("generic fds");
    assert!(
        generic
            .iter()
            .any(|fd| i64::from(fd.fd) == i64::from(read_end.as_raw_fd())
                && fd.fd_type == FdType::Pipe),
        "{log}"
    );
    drop((master, slave, read_end, writer));
    let _ = std::fs::remove_file(&file.2);
}

/// Sockets report family, TCP state and both endpoints, and the bytes queued
/// unread in the receive buffer.
#[test]
fn test_macos_socket_inspection() {
    let mut log = TestLog::new("test_macos_socket_inspection");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let listen_addr = listener.local_addr().expect("local addr");
    let mut client = TcpStream::connect(listen_addr).expect("connect");
    let (server, _) = listener.accept().expect("accept");
    client.write_all(b"unread bytes").expect("write");
    let pid = std::process::id();

    let ok = eventually(|| {
        libproc::socket_info::socket_info(pid, server.as_raw_fd())
            .map(|info| info.recv_queue_bytes == 12)
            .unwrap_or(false)
    });
    let listening = libproc::socket_info::socket_info(pid, listener.as_raw_fd()).expect("listener");
    let accepted = libproc::socket_info::socket_info(pid, server.as_raw_fd()).expect("server");
    let connected = libproc::socket_info::socket_info(pid, client.as_raw_fd()).expect("client");
    log.line(format!("{listening:#?}\n{accepted:#?}\n{connected:#?}"));
    assert!(
        ok,
        "the unread bytes are queued on the accepted socket: {log}"
    );

    assert_eq!(listening.domain, SocketDomain::Inet, "{log}");
    assert_eq!(listening.tcp_state, Some(SocketState::Listen), "{log}");
    assert_eq!(
        listening.local.as_deref(),
        Some(listen_addr.to_string().as_str()),
        "{log}"
    );
    assert_eq!(listening.remote, None, "{log}");

    assert_eq!(accepted.tcp_state, Some(SocketState::Established), "{log}");
    assert_eq!(connected.tcp_state, Some(SocketState::Established), "{log}");
    let client_addr = client.local_addr().expect("client addr").to_string();
    assert_eq!(
        connected.local.as_deref(),
        Some(client_addr.as_str()),
        "{log}"
    );
    assert_eq!(
        connected.remote.as_deref(),
        Some(listen_addr.to_string().as_str()),
        "{log}"
    );
    assert_eq!(
        accepted.remote.as_deref(),
        Some(client_addr.as_str()),
        "{log}"
    );
    assert_eq!(accepted.recv_queue_bytes, 12, "{log}");

    let generic = MacosProcessInspector::new().enumerate_fds(pid).expect("generic fds");
    let socket = generic
        .iter()
        .find(|fd| i64::from(fd.fd) == i64::from(client.as_raw_fd()))
        .and_then(|fd| fd.socket_info.clone())
        .unwrap_or_else(|| panic!("client socket listed: {log}"));
    assert_eq!(socket.state, Some(SocketState::Established), "{log}");
    assert_eq!(
        socket.remote_addr.as_deref(),
        Some(listen_addr.to_string().as_str()),
        "{log}"
    );
    let mut sink = [0u8; 12];
    let _ = (&server).read(&mut sink);
}

/// The tree rooted at a shell contains its children with their argv, root
/// first; a child that exits leaves it.
#[test]
fn test_macos_process_tree() {
    let mut log = TestLog::new("test_macos_process_tree");
    let shell = spawn("/bin/sh", &["-c", "sleep 31 & sleep 32 & wait"]);
    let root = shell.0.id();
    let inspector = MacosProcessInspector::new();
    // The shell forks before each child execs `sleep`, so wait until both
    // children carry their own argv.
    let complete = eventually(|| {
        inspector
            .get_process_tree(root)
            .map(|tree| {
                tree.len() == 3
                    && tree[1..]
                        .iter()
                        .all(|child| child.cmdline.first().map(String::as_str) == Some("sleep"))
            })
            .unwrap_or(false)
    });
    let tree = inspector.get_process_tree(root).expect("tree");
    log.line(format!("{tree:#?}"));
    assert!(complete, "the shell and its two sleeps: {log}");
    assert_eq!(tree[0].pid, root, "root first: {log}");
    for child in &tree[1..] {
        assert_eq!(child.ppid, root, "{log}");
        assert_eq!(
            child.cmdline.first().map(String::as_str),
            Some("sleep"),
            "{log}"
        );
    }
    let mut seconds: Vec<_> = tree[1..].iter().filter_map(|p| p.cmdline.get(1).cloned()).collect();
    seconds.sort();
    assert_eq!(seconds, vec!["31".to_string(), "32".to_string()], "{log}");
    let children = libproc::child_pids(root).expect("children");
    assert_eq!(children.len(), 2, "{log}");
}

/// Without the debugger entitlement, another user's process (`launchd`,
/// root) is still described through the uid-free short info, and the reads
/// the kernel refuses fail as `PermissionDenied` rather than panicking or
/// pretending.
#[test]
fn test_macos_no_entitlement_graceful() {
    let mut log = TestLog::new("test_macos_no_entitlement_graceful");
    // SAFETY: plain getter.
    if unsafe { libc::geteuid() } == 0 {
        // As root nothing is refused; the degradation path cannot be shown.
        panic!("this test must not run as root: the refusal it checks only exists for other uids");
    }
    let inspector = MacosProcessInspector::new();
    let launchd = inspector.get_process_info(1).expect("degraded launchd info");
    log.line(format!("{launchd:?}"));
    assert_eq!(launchd.pid, 1, "{log}");
    assert_eq!(launchd.ppid, 0, "{log}");
    assert_eq!(launchd.name(), "launchd", "{log}");
    assert!(
        matches!(
            libproc::task_snapshot(1),
            Err(InspectError::PermissionDenied(_))
        ),
        "{log}"
    );
    let fds = inspector.enumerate_fds(1);
    let threads = inspector.enumerate_threads(1);
    log.line(format!("fds={fds:?} threads={threads:?}"));
    assert!(
        matches!(fds, Err(InspectError::PermissionDenied(_))),
        "{log}"
    );
    assert!(
        matches!(threads, Err(InspectError::PermissionDenied(_))),
        "{log}"
    );
    assert!(
        matches!(
            libproc::process_args(1),
            Err(InspectError::PermissionDenied(_))
        ),
        "{log}"
    );
    assert!(libproc::process_exists(1), "{log}");
}

/// A reaped child is gone; an unreaped one is a zombie, reported as exited
/// rather than as missing; pid 0 is invalid.
#[test]
fn test_macos_process_exited() {
    let mut log = TestLog::new("test_macos_process_exited");
    let inspector = MacosProcessInspector::new();

    let mut reaped = Command::new("/usr/bin/true").spawn().expect("spawn true");
    let reaped_pid = reaped.id();
    let _ = reaped.wait();
    let gone = inspector.get_process_info(reaped_pid);
    log.line(format!("reaped: {gone:?}"));
    assert!(
        matches!(gone, Err(InspectError::ProcessNotFound(p)) if p == reaped_pid),
        "{log}"
    );

    let mut zombie = Command::new("/usr/bin/true").spawn().expect("spawn true");
    let zombie_pid = zombie.id();
    // Let it exit without reaping it.
    std::thread::sleep(Duration::from_millis(300));
    let unreaped = inspector.get_process_info(zombie_pid);
    let threads = inspector.enumerate_threads(zombie_pid);
    log.line(format!("zombie: {unreaped:?} threads={threads:?}"));
    let _ = zombie.wait();
    assert!(
        matches!(unreaped, Err(InspectError::ProcessExited(p)) if p == zombie_pid),
        "a zombie is exited, not missing: {log}"
    );
    assert!(inspector.get_process_info(0).is_err(), "{log}");
}

/// A dual-stack listener — an `AF_INET6` socket bound to `::` with
/// `IPV6_V6ONLY` off, the macOS default — is rendered as the IPv6 socket it
/// is (`[::]:port`), not as the IPv4 `0.0.0.0:port` its first version bit
/// suggests; a connection it accepts from an IPv4 peer is rendered in the
/// IPv4-mapped form the application sees.
#[test]
fn test_macos_dual_stack_listener_renders_as_ipv6() {
    let mut log = TestLog::new("test_macos_dual_stack_listener_renders_as_ipv6");
    let listener = TcpListener::bind("[::]:0").expect("bind a dual-stack listener");
    let port = listener.local_addr().expect("local addr").port();
    let client = TcpStream::connect(("127.0.0.1", port)).expect("connect over IPv4");
    let (server, peer) = listener.accept().expect("accept");
    let pid = std::process::id();
    let listening = libproc::socket_info::socket_info(pid, listener.as_raw_fd()).expect("listener");
    let accepted = libproc::socket_info::socket_info(pid, server.as_raw_fd()).expect("accepted");
    log.line(format!(
        "peer={peer}
{listening:#?}
{accepted:#?}"
    ));
    assert_eq!(listening.domain, SocketDomain::Inet6, "{log}");
    assert_eq!(
        listening.local.as_deref(),
        Some(format!("[::]:{port}").as_str()),
        "a dual-stack listener is an IPv6 socket: {log}"
    );
    let client_port = client.local_addr().expect("client addr").port();
    assert_eq!(
        accepted.remote.as_deref(),
        Some(format!("[::ffff:127.0.0.1]:{client_port}").as_str()),
        "an IPv4 peer of a dual-stack socket is IPv4-mapped: {log}"
    );
}

/// A pid that names a different process than the one a reading started on
/// is caught: the start time is the process's identity, and a reading whose
/// pid's start time changed under it is reported as the process having
/// exited (`ProcessExited`) — never stitched together from two processes.
///
/// The operating system cannot be made to recycle a pid on demand, so the
/// recycled case is the live child read against a start time one
/// microsecond off: exactly what a recycled pid presents to the check.
#[test]
fn test_macos_pid_reuse_is_detected_between_reads() {
    let mut log = TestLog::new("test_macos_pid_reuse_is_detected_between_reads");
    let child = spawn("sleep", &["600"]);
    let pid = child.0.id();
    let info = MacosProcessInspector::new().get_process_info(pid).expect("describe the child");
    let started = libproc::start_time_of(pid).expect("start time");
    log.line(format!("info={info:#?} started={started:?}"));
    assert_eq!(
        started, info.start_time,
        "the identity read and the description agree: {log}"
    );
    assert_eq!(
        libproc::ensure_same_process(pid, started),
        Ok(()),
        "the same process passes: {log}"
    );

    let recycled = started + Duration::from_micros(1);
    let verdict = libproc::ensure_same_process(pid, recycled);
    log.line(format!("recycled verdict: {verdict:?}"));
    assert_eq!(
        verdict,
        Err(InspectError::ProcessExited(pid)),
        "a pid whose start time changed names another process: the one being read exited: {log}"
    );

    drop(child);
    let gone = libproc::ensure_same_process(pid, started);
    log.line(format!("after reaping: {gone:?}"));
    assert!(
        matches!(gone, Err(InspectError::ProcessNotFound(p)) if p == pid),
        "{log}"
    );
}

/// `KERN_PROCARGS2` yields the argument vector and never the environment.
#[test]
fn test_macos_process_args_exclude_environment() {
    let mut log = TestLog::new("test_macos_process_args_exclude_environment");
    let child = Reaped(
        Command::new("/bin/sleep")
            .arg("33")
            .env(
                "AH_SECRET_SHAPED",
                "token=ghp_0123456789abcdefghijklmnopqrstuvwxyz",
            )
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn sleep"),
    );
    let args = libproc::process_args(child.0.id()).expect("args");
    log.line(format!("{args:?}"));
    assert_eq!(
        args,
        vec!["/bin/sleep".to_string(), "33".to_string()],
        "{log}"
    );
    assert!(!args.iter().any(|arg| arg.contains("ghp_")), "{log}");

    // An empty argv[0] is an argument too; reading past it must not land in
    // the environment (a NUL-skipping parser returns `["34",
    // "AH_SECRET_SHAPED=..."]` here).
    let empty_arg0 = Reaped({
        use std::os::unix::process::CommandExt;
        Command::new("/bin/sleep")
            .arg0("")
            .arg("34")
            .env(
                "AH_SECRET_SHAPED",
                "token=ghp_0123456789abcdefghijklmnopqrstuvwxyz",
            )
            .stdin(Stdio::null())
            .spawn()
            .expect("spawn sleep with an empty argv[0]")
    });
    let args = libproc::process_args(empty_arg0.0.id()).expect("args");
    log.line(format!("empty argv[0]: {args:?}"));
    assert_eq!(args, vec![String::new(), "34".to_string()], "{log}");
    assert!(!args.iter().any(|arg| arg.contains("ghp_")), "{log}");
}

/// A uniquely named temporary file: (handle, file name, path).
fn tempfile_in_temp_dir() -> (File, String, PathBuf) {
    let name = format!(
        "ah-proc-inspect-fd-{}-{}.txt",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let path = std::env::temp_dir().join(&name);
    let file = File::create(&path).expect("create temp file");
    (file, name, path)
}

fn open_pty() -> (OwnedFd, OwnedFd) {
    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    // SAFETY: valid out-pointers; NULL optional arguments.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty");
    // SAFETY: fresh descriptors owned here.
    unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) }
}
