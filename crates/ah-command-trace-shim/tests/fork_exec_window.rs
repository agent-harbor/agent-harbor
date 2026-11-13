// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A child forked by a multithreaded program reaches `exec` under the shim.
//!
//! Spec: `specs/Command-Execution-Tracing.md`  "1. Self-Reporting Shim
//! Initialization" (nothing between `fork` and `exec` may lock, allocate or
//! connect). Issue:
//! `issues/2026-11-04-a-cargo-child-deadlocks-under-the-command-trace-shim-while-holding-the-target-cargo-lock.org`.
//!
//! cargo starts rustc and clippy-driver with the jobserver configured, and the
//! `jobserver` crate installs a `pre_exec` closure, which moves Rust's
//! `Command` off `posix_spawn` and onto `fork` + `exec`. So cargo, a
//! multithreaded process, forks children that run the shim's `dup2` and
//! `execvp` hooks before they exec. Only the forking thread exists in such a
//! child: a lock any other thread held at the fork stays held forever, and a
//! child that waits on one keeps every descriptor it inherited, among them
//! the flock'd `target/debug/.cargo-lock`, because `O_CLOEXEC` takes effect
//! only at the exec that never comes.
//!
//! The case runs **this test binary** as that program, under the shim built
//! from this tree and with a live recorder: spawner threads start children
//! through `Command` with a `pre_exec` closure and piped stdio, while other
//! threads do what cargo's other threads do (read and change the
//! environment, write to and close descriptors, allocate). The program holds
//! an exclusive `flock` on a file opened close-on-exec, as cargo holds its
//! build lock. It must keep finishing children until it is done: a child
//! that stalls before its exec stops its spawner, and once the other spawners
//! are done nothing finishes any more. If no child finishes for a while, or
//! the whole run takes far longer than it should, the test records every
//! process of its tree (state, wait channel, the system call
//! it is blocked in and, for a `futex`, which loaded object the futex word
//! lives in), kills the program alone to show whether a child still holds
//! the lock, then kills the whole tree and fails.

#![cfg(target_os = "linux")]

use std::fmt::Write as _;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ah_command_trace_proto::Request;
use ah_command_trace_server::test_utils::TestServer;

/// Selects what this binary does when it starts: `parent` is the program
/// under test, `child` is the image its children exec.
const ROLE_ENV: &str = "AH_TEST_FORK_EXEC_ROLE";
/// The file the parent holds an exclusive `flock` on.
const LOCK_ENV: &str = "AH_TEST_FORK_EXEC_LOCK";
/// The file the parent keeps the number of children it has finished in.
const PROGRESS_ENV: &str = "AH_TEST_FORK_EXEC_PROGRESS";
/// A variable the environment threads keep changing.
const HAMMER_ENV: &str = "AH_TEST_FORK_EXEC_HAMMER";
/// Marks the environment of the children started with fork + exec, so their
/// starts can be told from the `posix_spawn`ed ones on the recorder.
const VIA_FORK: &str = "AH_TEST_FORK_EXEC_VIA=fork";

/// Threads that fork and exec, and children each of them starts.
const SPAWNER_THREADS: usize = 6;
const CHILDREN_PER_SPAWNER: usize = 600;

/// How long the program may go without finishing a child before it is taken
/// to hang. A child finishes every few tens of milliseconds at most while the
/// run is healthy, even on a host with no idle CPU; a child that stalls
/// before its exec stops its spawner for good, and the program stops
/// finishing children once the other spawners are done.
///
/// The hang is told by this, not by the run's length. On the 8-CPU aarch64
/// Linux builder VM the run takes three to five seconds when the VM is idle,
/// 10 to 28 s when six processes of its own keep CPUs busy, and up to 150 s
/// when the host it shares is busy as well (a build on that host); the same
/// run with the shim inert (no recorder) took 16 to 21 s under the six
/// processes, as the 3600 `fork`s of a 13-thread process cost that much
/// there. A bound on the run's length alone either fails a healthy run on a
/// busy host or reports a hang long after it began.
const STALL_LIMIT: Duration = Duration::from_secs(10);

/// The longest the whole run may take, far above any healthy run measured
/// (see [`STALL_LIMIT`]). It is no hang detector (a run of finite work that
/// keeps finishing children ends); it keeps the report, with the process
/// tree, coming from this test rather than from nextest's kill, which
/// `.config/nextest.toml` sets beyond it for this binary.
const RUN_LIMIT: Duration = Duration::from_secs(300);

/// Exit codes the parent reports a failed precondition with.
const EXIT_BAD_ENV: i32 = 92;
const EXIT_SETUP_FAILED: i32 = 93;
const EXIT_CHILD_FAILED: i32 = 94;

#[ctor::ctor]
fn fork_exec_role() {
    let Some(role) = std::env::var_os(ROLE_ENV) else {
        return;
    };
    let code = match role.to_str() {
        // The exec'd image has nothing to do: reaching it is the point.
        Some("child") => 0,
        Some("parent") => program::run(),
        _ => EXIT_BAD_ENV,
    };
    // SAFETY: ends this process through the hooked libc call, as a program
    // would.
    unsafe { libc::exit(code) };
}

mod program {
    use super::*;
    use ah_process_output::ReliableOutput;
    use std::os::fd::AsRawFd;

    pub(super) fn run() -> i32 {
        let (Some(lock_path), Some(progress_path)) =
            (std::env::var_os(LOCK_ENV), std::env::var_os(PROGRESS_ENV))
        else {
            return EXIT_BAD_ENV;
        };
        let Ok(progress) = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&progress_path)
        else {
            return EXIT_SETUP_FAILED;
        };
        let progress = Arc::new(Progress {
            file: progress,
            finished: AtomicU64::new(0),
        });
        let Ok(exe) = std::env::current_exe() else {
            return EXIT_SETUP_FAILED;
        };
        // cargo's build lock: opened close-on-exec (std's default) and
        // flock'd for the whole build.
        let Ok(lock) = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
        else {
            return EXIT_SETUP_FAILED;
        };
        // SAFETY: flock on a descriptor this process owns.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return EXIT_SETUP_FAILED;
        }

        let stop = Arc::new(AtomicBool::new(false));
        let mut background = Vec::new();
        background.push(std::thread::spawn({
            let stop = Arc::clone(&stop);
            move || environment_traffic(&stop)
        }));
        for _ in 0..3 {
            background.push(std::thread::spawn({
                let stop = Arc::clone(&stop);
                move || descriptor_traffic(&stop)
            }));
        }
        background.push(std::thread::spawn({
            let stop = Arc::clone(&stop);
            let exe = exe.clone();
            move || posix_spawn_traffic(&stop, &exe)
        }));

        let spawners: Vec<_> = (0..SPAWNER_THREADS)
            .map(|_| {
                let exe = exe.clone();
                let progress = Arc::clone(&progress);
                std::thread::spawn(move || spawn_children(&exe, &progress))
            })
            .collect();
        let mut failed = false;
        for spawner in spawners {
            failed |= !spawner.join().unwrap_or(false);
        }
        stop.store(true, Ordering::Relaxed);
        for thread in background {
            let _ = thread.join();
        }
        drop(lock);
        if failed { EXIT_CHILD_FAILED } else { 0 }
    }

    /// The count of children the spawners have finished, published in a file
    /// the test watches to tell a slow run from a hung one.
    struct Progress {
        file: std::fs::File,
        finished: AtomicU64,
    }

    impl Progress {
        /// Count one more finished child. `pwrite`, which the shim does not
        /// hook, of the count's 8 bytes over the previous count.
        fn child_finished(&self) {
            use std::os::unix::fs::FileExt;
            let finished = self.finished.fetch_add(1, Ordering::Relaxed) + 1;
            let _ = self.file.write_at(&finished.to_le_bytes(), 0);
        }
    }

    /// Start children the way cargo starts rustc: `fork` + `exec` (forced by
    /// the `pre_exec` closure, as the jobserver's is), stdout and stderr
    /// piped (which the child sets up with `dup2` before it execs).
    fn spawn_children(exe: &Path, progress: &Progress) -> bool {
        for _ in 0..CHILDREN_PER_SPAWNER {
            let mut command = Command::new(exe);
            let (via_key, via_value) = VIA_FORK.split_once('=').expect("marker");
            command
                .env(ROLE_ENV, "child")
                .env(via_key, via_value)
                // The exec'd image's shim stays inert (no recorder), so the
                // only start the recorder can see for this child is the one
                // the exec hook sent from the forked child.
                .env("AH_CMDTRACE_SOCKET", "")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            // SAFETY: the closure does nothing; it exists to select fork+exec.
            unsafe {
                command.pre_exec(|| Ok(()));
            }
            match command.reliable_output() {
                Ok(output) if output.status.success() => progress.child_finished(),
                _ => return false,
            }
        }
        true
    }

    /// Children started the other way, through `posix_spawn` (no `pre_exec`
    /// closure), whose hooks run in this process while the other threads
    /// fork.
    fn posix_spawn_traffic(stop: &AtomicBool, exe: &Path) {
        while !stop.load(Ordering::Relaxed) {
            let _ = Command::new(exe)
                .env(ROLE_ENV, "child")
                .env("AH_CMDTRACE_SOCKET", "")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    /// What a thread of a build tool does with the environment: reads it, and
    /// now and then changes it.
    fn environment_traffic(stop: &AtomicBool) {
        let mut n: u64 = 0;
        while !stop.load(Ordering::Relaxed) {
            n = n.wrapping_add(1);
            std::env::set_var(HAMMER_ENV, n.to_string());
            let _ = std::env::var_os("PATH");
            let _ = std::env::var_os(HAMMER_ENV);
        }
    }

    /// Descriptor traffic through the hooked calls: writes, `dup`s and closes,
    /// plus the allocation that goes with any work.
    fn descriptor_traffic(stop: &AtomicBool) {
        let devnull = c"/dev/null";
        let payload = [b'x'; 64];
        while !stop.load(Ordering::Relaxed) {
            let scratch: Vec<u8> = vec![0; 4096];
            // SAFETY: plain descriptor operations on descriptors this thread
            // opens and closes itself.
            unsafe {
                let fd = libc::open(devnull.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                if fd < 0 {
                    continue;
                }
                libc::write(fd, payload.as_ptr().cast(), payload.len());
                let copy = libc::dup(fd);
                if copy >= 0 {
                    libc::write(copy, scratch.as_ptr().cast(), 16);
                    libc::close(copy);
                }
                libc::close(fd);
            }
            drop(scratch);
        }
    }
}

/// One process of the program's tree, as `/proc` shows it.
struct ProcessSnapshot {
    pid: i32,
    ppid: i32,
    state: String,
    wchan: String,
    syscall: String,
    futex_owner: Option<String>,
}

/// Every process whose process group is `pgid` (the program started its own).
fn process_tree(pgid: i32) -> Vec<ProcessSnapshot> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut tree = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        // Fields after the parenthesised command: state, ppid, pgrp, ...
        let Some(rest) = stat.rsplit_once(')').map(|(_, rest)| rest) else {
            continue;
        };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if fields.get(2).and_then(|f| f.parse::<i32>().ok()) != Some(pgid) {
            continue;
        }
        let read = |name: &str| {
            std::fs::read_to_string(format!("/proc/{pid}/{name}"))
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let syscall = read("syscall");
        let futex_owner = futex_word_owner(pid, &syscall);
        tree.push(ProcessSnapshot {
            pid,
            ppid: fields.get(1).and_then(|f| f.parse().ok()).unwrap_or(0),
            state: fields.first().copied().unwrap_or("?").to_string(),
            wchan: read("wchan"),
            syscall,
            futex_owner,
        });
    }
    tree.sort_by_key(|p| p.pid);
    tree
}

/// For a process blocked in `futex(2)` (`/proc/<pid>/syscall` starts with
/// its number, then the futex word's address), the mapping the word is in
/// and its offset there, so a symbol table can name the lock.
fn futex_word_owner(pid: i32, syscall: &str) -> Option<String> {
    let mut words = syscall.split_whitespace();
    if words.next()?.parse::<i64>().ok()? != libc::SYS_futex {
        return None;
    }
    let address = u64::from_str_radix(words.next()?.trim_start_matches("0x"), 16).ok()?;
    let maps = std::fs::read_to_string(format!("/proc/{pid}/maps")).ok()?;
    for line in maps.lines() {
        let mut cols = line.split_whitespace();
        let range = cols.next()?;
        let _perms = cols.next();
        let offset = u64::from_str_radix(cols.next().unwrap_or("0"), 16).unwrap_or(0);
        let _dev = cols.next();
        let _inode = cols.next();
        let path = cols.next().unwrap_or("[anonymous]");
        let (start, end) = range.split_once('-')?;
        let (start, end) = (
            u64::from_str_radix(start, 16).ok()?,
            u64::from_str_radix(end, 16).ok()?,
        );
        if (start..end).contains(&address) {
            let name = Path::new(path).file_name().map_or(path.into(), |n| n.to_string_lossy());
            return Some(format!(
                "futex word {address:#x} in {name} at file offset {:#x}",
                address - start + offset
            ));
        }
    }
    Some(format!("futex word {address:#x} in no mapping"))
}

/// The number of children the program has finished, as it last wrote it to
/// `path` (`program::Progress`), or 0 before it has written one.
fn finished_children(path: &Path) -> u64 {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| bytes.get(..8)?.try_into().ok())
        .map_or(0, u64::from_le_bytes)
}

/// Whether some process still holds an exclusive `flock` on `path`.
fn lock_is_held(path: &Path) -> bool {
    let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) else {
        return false;
    };
    use std::os::fd::AsRawFd;
    // SAFETY: flock on a descriptor this test owns; released when it closes.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) != 0 }
}

fn wait_for_socket(socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(socket).is_err() {
        assert!(Instant::now() < deadline, "the recorder never listened");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A multithreaded program whose children fork and exec under the shim, with
/// a live recorder, finishes: no child stalls between `fork` and `exec`
/// holding the program's lock.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn children_forked_by_a_multithreaded_program_reach_exec() {
    let shim = ah_safety_harness::locate_command_trace_shim().expect("the built shim");
    let dir = tempfile::Builder::new().prefix("forkexec").tempdir().expect("temp dir");
    let socket = dir.path().join("rec.sock");
    assert!(
        socket.as_os_str().len() < 100,
        "socket path too long for sun_path: {}",
        socket.display()
    );
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).expect("isolated home");
    let lock_path = dir.path().join(".cargo-lock");
    let progress_path = dir.path().join("progress");
    let log_path: PathBuf = dir.path().join("fork-exec-window.log");

    let server = TestServer::new(&socket);
    let recorded = server.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("recorder runtime");
        // `serve`, not `run`: `run` stops after 30 seconds, and the starts sent
        // before it serves again are refused, so a slow run would lose them.
        let _ = runtime.block_on(server.serve());
    });
    wait_for_socket(&socket);

    let stderr_path = dir.path().join("program.stderr");
    let mut program = Command::new(std::env::current_exe().expect("this test binary"))
        .env_clear()
        .env(ROLE_ENV, "parent")
        .env(LOCK_ENV, &lock_path)
        .env(PROGRESS_ENV, &progress_path)
        .env("AH_CMDTRACE_SOCKET", &socket)
        .env("AH_CMDTRACE_LOG", "0")
        .env("LD_PRELOAD", &shim)
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"))
        // Its own process group, so the whole tree can be found and killed.
        .process_group(0)
        .spawn()
        .expect("spawn the program under the shim");
    let pgid = program.id() as i32;

    let started = Instant::now();
    let mut finished = 0;
    let mut last_progress = started;
    let outcome = loop {
        if let Some(status) = program.try_wait().expect("wait") {
            break Ok(status);
        }
        let now = Instant::now();
        let count = finished_children(&progress_path);
        if count != finished {
            finished = count;
            last_progress = now;
        }
        if now - last_progress >= STALL_LIMIT {
            break Err(format!(
                "no child finished for {STALL_LIMIT:?} (after {finished} had)"
            ));
        }
        if now - started >= RUN_LIMIT {
            break Err(format!(
                "the program did not finish within {RUN_LIMIT:?} (it had finished {finished} \
                 children and was still finishing them)"
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let hang = match outcome {
        Err(hang) => hang,
        Ok(status) => {
            let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
            assert_eq!(
                status.code(),
                Some(0),
                "the program failed (93: setup, 94: a child did not exit 0)\n    stderr: {}",
                stderr.trim()
            );
            // Not hanging is not enough: the start of every forked child still
            // reaches the recorder, sent by the exec hook before the exec.
            let expected = SPAWNER_THREADS * CHILDREN_PER_SPAWNER;
            let runtime = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
            let deadline = Instant::now() + Duration::from_secs(10);
            let reported = loop {
                let pids: std::collections::BTreeSet<u32> = runtime
                    .block_on(recorded.get_requests())
                    .into_iter()
                    .filter_map(|request| match request {
                        Request::CommandStart(start)
                            if start
                                .env
                                .iter()
                                .any(|entry| entry.as_slice() == VIA_FORK.as_bytes()) =>
                        {
                            Some(start.pid)
                        }
                        _ => None,
                    })
                    .collect();
                if pids.len() >= expected || Instant::now() >= deadline {
                    break pids.len();
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            assert_eq!(
                reported, expected,
                "the recorder saw the start of {reported} of the {expected} children started with \
             fork + exec"
            );
            return;
        }
    };

    // Hung. Record the tree before touching it.
    let tree = process_tree(pgid);
    let mut report = format!("{hang}; its process tree (pgid {pgid}):\n");
    for p in &tree {
        let _ = writeln!(
            report,
            "  pid {} ppid {} state {} wchan {} syscall [{}]{}",
            p.pid,
            p.ppid,
            p.state,
            p.wchan,
            p.syscall,
            p.futex_owner.as_deref().map(|o| format!(" {o}")).unwrap_or_default()
        );
    }
    let stalled: Vec<&ProcessSnapshot> =
        tree.iter().filter(|p| p.ppid == pgid && p.state != "Z").collect();

    // Kill the program alone: a child stuck before its exec still holds the
    // program's close-on-exec lock descriptor.
    let _ = program.kill();
    let _ = program.wait();
    std::thread::sleep(Duration::from_millis(200));
    let held_after_parent_died = lock_is_held(&lock_path);
    let _ = writeln!(
        report,
        "after the program itself was killed, its lock was {}",
        if held_after_parent_died {
            "STILL HELD (by a child that never reached exec)"
        } else {
            "released"
        }
    );

    // SAFETY: SIGKILL to the process group this test created.
    unsafe {
        libc::kill(-pgid, libc::SIGKILL);
    }
    let _ = std::fs::write(&log_path, &report);
    let kept = dir.keep();
    panic!(
        "{} child(ren) stalled between fork and exec under the shim; log: {} ({} bytes)\n{}",
        stalled.len(),
        kept.join("fork-exec-window.log").display(),
        report.len(),
        report
    );
}
