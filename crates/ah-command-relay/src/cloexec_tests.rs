// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every descriptor this crate creates is close-on-exec **from the moment it
//! exists**.
//!
//! A descriptor made inheritable and marked `FD_CLOEXEC` by a second system
//! call is inherited by any child another thread of the process forks in
//! between. The recorder runs the [takeover server](crate::server) among
//! threads that spawn processes, so a relay pipe, socket pair or terminal
//! master leaked that way would let an unrelated child read or inject a
//! command's I/O. Three checks, on Linux:
//!
//! * [`filtered::every_descriptor_is_close_on_exec_when_created`] makes every kind of
//!   descriptor the crate makes on a thread whose seccomp filter refuses
//!   `fcntl(F_SETFD)` and `ioctl(FIOCLEX)`, so a descriptor can be
//!   close-on-exec there only if it was created so. Deterministic: a creation
//!   that marks its descriptor afterwards fails every run.
//! * [`filtered::the_takeover_server_keeps_no_wake_up_channel`] runs the
//!   takeover server where no pipe, socket pair or eventfd can be made: the
//!   server in the multi-threaded recorder creates nothing that macOS, lacking
//!   `pipe2`, would have to mark afterwards.
//! * [`a_child_spawned_meanwhile_inherits_none_of_them`] spawns unrelated
//!   children while other threads create descriptors in a loop, and reads
//!   what each child holds in `/proc/<pid>/fd`: the property itself, end to
//!   end.

use std::collections::HashSet;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::MetadataExt as _;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;

use crate::test_log::TestLog;

/// [`crate::keeper::open_pty`], one thread at a time.
fn open_pty() -> io::Result<(OwnedFd, OwnedFd)> {
    let _turn = crate::keeper::tests::OPEN_PTY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    crate::keeper::open_pty()
}

/// The deterministic check, on the architectures whose system call numbers
/// the seccomp filter is written for.
#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    target_endian = "little"
))]
mod filtered {
    use super::*;
    use std::mem::offset_of;
    use std::time::{Duration, Instant};

    use crate::protocol::{FrameReader, KeeperMessage};

    /// Whether `fd` is close-on-exec.
    fn is_cloexec(fd: RawFd) -> bool {
        // SAFETY: F_GETFD only queries.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert!(
            flags >= 0,
            "F_GETFD on {fd}: {}",
            io::Error::last_os_error()
        );
        flags & libc::FD_CLOEXEC != 0
    }

    /// `AUDIT_ARCH_X86_64` / `AUDIT_ARCH_AARCH64` (`<linux/audit.h>`: the ELF
    /// machine, `__AUDIT_ARCH_64BIT`, `__AUDIT_ARCH_LE`): the system call table
    /// the filter's numbers belong to.
    #[cfg(target_arch = "x86_64")]
    const AUDIT_ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const AUDIT_ARCH: u32 = 0xC000_00B7;

    /// Refuse `fcntl(F_SETFD)` and `ioctl(FIOCLEX)` to the calling thread (and
    /// to the threads it starts) with `EPERM`: from then on a descriptor made on
    /// it is close-on-exec only if it was **created** so.
    ///
    /// A seccomp filter installed without `SECCOMP_FILTER_FLAG_TSYNC` applies to
    /// the installing thread only
    /// (<https://man7.org/linux/man-pages/man2/seccomp.2.html>), so the test
    /// harness's other threads are unaffected; `PR_SET_NO_NEW_PRIVS` lets an
    /// unprivileged thread install it. The program is classic BPF over
    /// `struct seccomp_data` (<https://docs.kernel.org/userspace-api/seccomp_filter.html>).
    fn refuse_marking_close_on_exec() -> io::Result<()> {
        // The low half of the second argument (little-endian): fcntl's command,
        // ioctl's request.
        let second = offset_of!(libc::seccomp_data, args) + std::mem::size_of::<u64>();
        install(&[
            /* 0 */ load(offset_of!(libc::seccomp_data, arch)),
            /* 1 */ jump_if(AUDIT_ARCH, 0, 7), // another table: 9
            /* 2 */ load(offset_of!(libc::seccomp_data, nr)),
            /* 3 */ jump_if(libc::SYS_fcntl as u32, 0, 2), // not fcntl: 6
            /* 4 */ load(second),
            /* 5 */ jump_if(libc::F_SETFD as u32, 4, 3), // F_SETFD: 10, else 9
            /* 6 */ jump_if(libc::SYS_ioctl as u32, 0, 2), // not ioctl: 9
            /* 7 */ load(second),
            /* 8 */ jump_if(libc::FIOCLEX as u32, 1, 0), // FIOCLEX: 10, else 9
            /* 9 */ answer(libc::SECCOMP_RET_ALLOW),
            /* 10 */ answer(REFUSE),
        ])
    }

    /// Refuse every system call that makes a pipe, a socket pair or an
    /// eventfd to the calling thread (and to the threads it starts) with
    /// `EPERM`: whatever runs there from then on holds no such channel.
    fn refuse_making_channels() -> io::Result<()> {
        let mut calls = vec![libc::SYS_pipe2, libc::SYS_socketpair, libc::SYS_eventfd2];
        // The older calls aarch64 never had.
        #[cfg(target_arch = "x86_64")]
        calls.extend([libc::SYS_pipe, libc::SYS_eventfd]);
        let count = u8::try_from(calls.len()).expect("a handful of calls");
        let mut program = vec![
            load(offset_of!(libc::seccomp_data, arch)),
            jump_if(AUDIT_ARCH, 0, count + 1), // another table: allow
            load(offset_of!(libc::seccomp_data, nr)),
        ];
        for (checked, call) in (0..count).zip(&calls) {
            // A match jumps past the remaining checks and the allowance.
            program.push(jump_if(*call as u32, count - checked, 0));
        }
        program.push(answer(libc::SECCOMP_RET_ALLOW));
        program.push(answer(REFUSE));
        install(&program)
    }

    /// The verdict refusing a call with `EPERM`.
    const REFUSE: u32 = libc::SECCOMP_RET_ERRNO | (libc::EPERM as u32 & libc::SECCOMP_RET_DATA);

    /// `A = *(u32 *)(seccomp_data + offset)`.
    fn load(offset: usize) -> libc::sock_filter {
        libc::sock_filter {
            code: (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
            jt: 0,
            jf: 0,
            k: offset as u32,
        }
    }

    /// Jump `then` instructions ahead when the accumulator is `value`,
    /// `otherwise` ahead when it is not.
    fn jump_if(value: u32, then: u8, otherwise: u8) -> libc::sock_filter {
        libc::sock_filter {
            code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
            jt: then,
            jf: otherwise,
            k: value,
        }
    }

    /// Return `verdict`.
    fn answer(verdict: u32) -> libc::sock_filter {
        libc::sock_filter {
            code: (libc::BPF_RET | libc::BPF_K) as u16,
            jt: 0,
            jf: 0,
            k: verdict,
        }
    }

    /// Install `program` as the calling thread's seccomp filter, inherited
    /// by the threads it starts afterwards.
    fn install(program: &[libc::sock_filter]) -> io::Result<()> {
        let filter = libc::sock_fprog {
            len: u16::try_from(program.len()).expect("a short program"),
            filter: program.as_ptr().cast_mut(),
        };
        let (on, none): (libc::c_ulong, libc::c_ulong) = (1, 0);
        // SAFETY: prctl with the documented arguments; `filter` points at
        // `program`, both alive for the call (the kernel copies the program).
        unsafe {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, on, none, none, none) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER as libc::c_ulong,
                &filter as *const libc::sock_fprog,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// Every kind of descriptor the crate makes, made on a thread that cannot
    /// mark a descriptor close-on-exec afterwards: each must be close-on-exec all
    /// the same, i.e. created so (`pipe2(O_CLOEXEC)`, `SOCK_CLOEXEC`, `O_CLOEXEC`,
    /// `F_DUPFD_CLOEXEC`, `MSG_CMSG_CLOEXEC`). A creation that makes its
    /// descriptor inheritable and marks it in a second step leaves it
    /// inheritable here, every run — the window a concurrent `fork` on another
    /// thread falls into, made permanent.
    #[test]
    fn every_descriptor_is_close_on_exec_when_created() {
        let mut log = TestLog::new("every_descriptor_is_close_on_exec_when_created");
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("takeover.sock");
        let made = std::thread::Builder::new()
            .name("no-fd-marking".into())
            .spawn(move || -> Result<Vec<(&'static str, bool)>, String> {
                refuse_marking_close_on_exec()
                    .map_err(|error| format!("installing the seccomp filter failed: {error}"))?;
                // The filter is in force: an inheritable descriptor cannot be
                // marked. Without this the test would pass against a two-step
                // creation on a kernel that ignored the filter.
                // SAFETY: opening /dev/null, deliberately without O_CLOEXEC.
                let probe = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY) };
                if probe < 0 {
                    return Err(format!("open /dev/null: {}", io::Error::last_os_error()));
                }
                // SAFETY: just opened, owned here.
                let probe = unsafe { OwnedFd::from_raw_fd(probe) };
                crate::protocol::set_cloexec(probe.as_raw_fd());
                // SAFETY: FIOCLEX on an owned descriptor.
                let ioctl = unsafe { libc::ioctl(probe.as_raw_fd(), libc::FIOCLEX) };
                if is_cloexec(probe.as_raw_fd()) || ioctl != -1 {
                    return Err("the seccomp filter let a close-on-exec marking through".into());
                }
                drop(probe);

                let failed = |what: &str, error: &dyn std::fmt::Display| format!("{what}: {error}");
                let mut made: Vec<(&'static str, OwnedFd)> = Vec::new();
                let (read, write) = crate::stdio::pipe().map_err(|e| failed("pipe", &e))?;
                made.push(("stdio::pipe, read end", read));
                made.push(("stdio::pipe, write end", write));
                let (left, right) =
                    crate::protocol::socket_pair().map_err(|e| failed("socket_pair", &e))?;
                made.push(("protocol::socket_pair, first end", left));
                made.push(("protocol::socket_pair, second end", right));
                let (master, slave) = open_pty().map_err(|e| failed("open_pty", &e))?;
                made.push(("keeper::open_pty, master", master));
                made.push(("keeper::open_pty, slave", slave));
                let duplicate = crate::stdio::dup_untraced(made[0].1.as_raw_fd(), 10)
                    .map_err(|e| failed("dup_untraced", &e))?;
                made.push(("stdio::dup_untraced", duplicate));
                // A descriptor a peer hands over (the recorder's side of a
                // takeover).
                let (sender, receiver) =
                    crate::protocol::socket_pair().map_err(|e| failed("socket_pair", &e))?;
                let carried = tempfile::tempfile().map_err(|e| failed("tempfile", &e))?;
                crate::protocol::send(
                    sender.as_raw_fd(),
                    &KeeperMessage::Goodbye,
                    &[carried.as_raw_fd()],
                )
                .map_err(|e| failed("send", &e))?;
                let mut reader = FrameReader::new();
                reader
                    .recv::<KeeperMessage>(receiver.as_raw_fd(), Duration::from_secs(5))
                    .map_err(|e| failed("recv", &e))?;
                let received = reader
                    .take_fds(1)
                    .pop()
                    .ok_or_else(|| "the descriptor sent did not arrive".to_string())?;
                made.push(("protocol::FrameReader, received descriptor", received));
                // The relay's connection to the recorder's takeover socket.
                let server = crate::server::TakeoverServer::bind(&socket)
                    .map_err(|e| failed("TakeoverServer::bind", &e))?;
                let connection =
                    crate::relay::hello(&socket).map_err(|e| failed("relay::hello", &e))?;
                made.push(("relay::hello, connection", connection));
                let verdicts =
                    made.iter().map(|(what, fd)| (*what, is_cloexec(fd.as_raw_fd()))).collect();
                drop(server);
                Ok(verdicts)
            })
            .expect("spawn the filtered thread")
            .join()
            .expect("the filtered thread panicked");
        let made = made.unwrap_or_else(|error| panic!("{error}; {log}"));
        for (what, cloexec) in &made {
            log.line(format!("{what}: FD_CLOEXEC={cloexec}"));
        }
        let inheritable: Vec<&str> =
            made.iter().filter(|(_, cloexec)| !cloexec).map(|(what, _)| *what).collect();
        assert!(
            inheritable.is_empty(),
            "created inheritable and close-on-exec only by a second step, which a fork on \
             another thread can precede: {inheritable:?}; {log}"
        );
    }

    /// The takeover server wakes its accept thread with no channel of its
    /// own: it binds, accepts and stops on a thread (and its threads) that
    /// cannot make a pipe, a socket pair or an eventfd, and it stops promptly.
    ///
    /// It used to keep a wake-up pipe. Where there is no `pipe2` (macOS) that
    /// pipe was made inheritable and marked afterwards, in the multi-threaded
    /// recorder hosting the server: the window this crate's descriptors must
    /// not have. Making that pipe now fails `TakeoverServer::bind` here.
    #[test]
    fn the_takeover_server_keeps_no_wake_up_channel() {
        let mut log = TestLog::new("the_takeover_server_keeps_no_wake_up_channel");
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("takeover.sock");
        let stopped = std::thread::Builder::new()
            .name("no-channels".into())
            .spawn(move || -> Result<Duration, String> {
                refuse_making_channels()
                    .map_err(|error| format!("installing the seccomp filter failed: {error}"))?;
                // The filter is in force: without this the test would pass
                // against a server keeping a pipe on a kernel that ignored it.
                if crate::stdio::pipe().is_ok() {
                    return Err("the seccomp filter let a pipe through".into());
                }
                let server = crate::server::TakeoverServer::bind(&socket)
                    .map_err(|error| format!("TakeoverServer::bind: {error}"))?;
                // The accept thread takes a connection under the filter too.
                let connection = std::os::unix::net::UnixStream::connect(&socket)
                    .map_err(|error| format!("connect: {error}"))?;
                let stopping = Instant::now();
                drop(server);
                let stopped = stopping.elapsed();
                drop(connection);
                Ok(stopped)
            })
            .expect("spawn the filtered thread")
            .join()
            .expect("the filtered thread panicked")
            .unwrap_or_else(|error| panic!("{error}; {log}"));
        log.line(format!("the server stopped in {stopped:?}"));
        assert!(
            stopped < Duration::from_secs(2),
            "dropping the server took {stopped:?}; {log}"
        );
    }
}

/// What a descriptor refers to, comparable across processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Object {
    /// `(st_dev, st_ino)`: a pipe, a socket, a terminal's slave, a file.
    Inode(u64, u64),
    /// A terminal master, by the terminal's index (every master is the same
    /// `ptmx` inode).
    Master(u32),
}

/// The object `fd` refers to.
fn object_of(fd: RawFd) -> Object {
    let entry = crate::stdio::classify(fd);
    assert_ne!(
        entry.kind,
        crate::stdio::StdioKind::Closed,
        "{fd} is not open"
    );
    Object::Inode(entry.dev, entry.ino)
}

/// The terminal whose master `fd` is.
fn master_of(fd: RawFd) -> Object {
    let mut index: libc::c_uint = 0;
    // SAFETY: TIOCGPTN writes the terminal's index into `index`.
    assert_eq!(
        unsafe { libc::ioctl(fd, libc::TIOCGPTN, &mut index) },
        0,
        "TIOCGPTN {fd}"
    );
    Object::Master(index)
}

/// What the descriptors of process `pid` refer to.
fn held_by(pid: u32) -> io::Result<Vec<(RawFd, Object)>> {
    let mut held = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/{pid}/fd"))? {
        let entry = entry?;
        let Some(fd) = entry.file_name().to_str().and_then(|name| name.parse().ok()) else {
            continue;
        };
        // A descriptor the child closed meanwhile is simply gone.
        let link = match std::fs::read_link(entry.path()) {
            Ok(link) => link,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if link.file_name().is_some_and(|name| name == "ptmx") {
            let info = std::fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}"))?;
            let index = info
                .lines()
                .find_map(|line| line.strip_prefix("tty-index:"))
                .and_then(|value| value.trim().parse().ok())
                .ok_or_else(|| {
                    io::Error::other(format!(
                        "no tty-index in the fdinfo of terminal master {fd} of {pid}: {info}"
                    ))
                })?;
            held.push((fd, Object::Master(index)));
            continue;
        }
        match std::fs::metadata(entry.path()) {
            Ok(meta) => held.push((fd, Object::Inode(meta.dev(), meta.ino()))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(held)
}

/// Spawn an unrelated child (a shell waiting on its standard input) and
/// read what it inherited, once it executes.
fn spawn_and_inspect() -> io::Result<Vec<(RawFd, Object)>> {
    // `spawn` returns once the child has executed (`posix_spawn` or the
    // standard library's exec-error pipe), so its descriptors are final.
    let mut child = Command::new("/bin/sh")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let held = held_by(child.id());
    drop(child.stdin.take());
    child.wait()?;
    held
}

/// How many unrelated children [`a_child_spawned_meanwhile_inherits_none_of_them`]
/// spawns. When a creation takes two steps, each child's `fork` can land
/// between them: on a 4-CPU VM about one child in 15 caught a terminal
/// master half made (the narrowest window), one in 7 a socket pair, one in 4
/// a pipe. A thousand children miss even a window five times narrower than
/// the terminal's with a probability under 10^-5; at head they cost about a
/// second.
const SPAWNS: usize = 1000;

/// Run `make` in a loop on a thread of its own until `stop`; what it made,
/// and how often.
fn creator(
    name: &'static str,
    stop: &Arc<AtomicBool>,
    running: &Arc<AtomicUsize>,
    make: impl Fn() -> Vec<Object> + Send + 'static,
) -> JoinHandle<(usize, HashSet<Object>)> {
    let stop = Arc::clone(stop);
    let running = Arc::clone(running);
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut made = HashSet::new();
            let mut count = 0usize;
            running.fetch_add(1, Ordering::SeqCst);
            while !stop.load(Ordering::Relaxed) {
                made.extend(make());
                count += 1;
            }
            (count, made)
        })
        .expect("spawn a creator thread")
}

/// While other threads create pipes, socket pairs, terminals and duplicates
/// as fast as they can, children spawned meanwhile hold none of them: each
/// is close-on-exec before any `fork` can copy it. A creation in two steps
/// (`pipe` then `fcntl`) is caught in the act — a child forked between the
/// steps keeps the descriptor across `exec`.
#[test]
fn a_child_spawned_meanwhile_inherits_none_of_them() {
    let mut log = TestLog::new("a_child_spawned_meanwhile_inherits_none_of_them");

    // The inspection sees what a child inherits: a pipe and a terminal
    // master made inheritable on purpose are found in a child.
    let mut fds = [0 as RawFd; 2];
    // SAFETY: room for two descriptors; deliberately not close-on-exec.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0, "control pipe");
    // SAFETY: freshly created, owned here.
    let control = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    // SAFETY: deliberately not close-on-exec.
    let master = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) };
    assert!(
        master >= 0,
        "control terminal: {}",
        io::Error::last_os_error()
    );
    // SAFETY: just opened, owned here.
    let master = unsafe { OwnedFd::from_raw_fd(master) };
    let expected = [
        object_of(control.0.as_raw_fd()),
        master_of(master.as_raw_fd()),
    ];
    let held = spawn_and_inspect().unwrap_or_else(|error| panic!("inspect: {error}; {log}"));
    log.line(format!("control: expected {expected:?} in {held:?}"));
    for object in expected {
        assert!(
            held.iter().any(|(_, seen)| *seen == object),
            "the inspection misses an inherited {object:?}, so it would prove nothing; {log}"
        );
    }
    drop((control, master));

    let stop = Arc::new(AtomicBool::new(false));
    let running = Arc::new(AtomicUsize::new(0));
    // A duplicate's object is its source's, which is close-on-exec itself
    // (the standard library opens files with O_CLOEXEC): a child holding it
    // holds a duplicate.
    let source = Arc::new(tempfile::tempfile().expect("tempfile"));
    let duplicated = object_of(source.as_raw_fd());
    let creators = [
        creator("pipe", &stop, &running, || {
            let (read, _write) = crate::stdio::pipe().expect("pipe");
            vec![object_of(read.as_raw_fd())]
        }),
        creator("socket pair", &stop, &running, || {
            let (left, right) = crate::protocol::socket_pair().expect("socket_pair");
            vec![object_of(left.as_raw_fd()), object_of(right.as_raw_fd())]
        }),
        creator("terminal", &stop, &running, || {
            let (master, slave) = open_pty().expect("open_pty");
            vec![master_of(master.as_raw_fd()), object_of(slave.as_raw_fd())]
        }),
        creator("duplicate", &stop, &running, move || {
            drop(crate::stdio::dup_untraced(source.as_raw_fd(), 10).expect("dup_untraced"));
            Vec::new()
        }),
    ];
    while running.load(Ordering::SeqCst) < creators.len() {
        std::thread::yield_now();
    }
    let mut inherited: Vec<(usize, RawFd, Object)> = Vec::new();
    let mut failures = Vec::new();
    for spawn in 0..SPAWNS {
        match spawn_and_inspect() {
            Ok(held) => inherited.extend(held.into_iter().map(|(fd, object)| (spawn, fd, object))),
            Err(error) => failures.push(format!("child {spawn}: {error}")),
        }
    }
    stop.store(true, Ordering::Relaxed);
    let mut made: Vec<(&str, usize, HashSet<Object>)> = Vec::new();
    for (name, handle) in ["pipe", "socket pair", "terminal", "duplicate"].into_iter().zip(creators)
    {
        let (count, mut objects) = handle.join().expect("a creator thread panicked");
        if name == "duplicate" {
            objects.insert(duplicated);
        }
        log.line(format!("{name}: {count} created"));
        made.push((name, count, objects));
    }
    assert!(
        failures.is_empty(),
        "children could not be inspected: {failures:?}; {log}"
    );
    for (name, count, _) in &made {
        assert!(
            *count >= 100,
            "the {name} thread created only {count} times while the children were spawned, \
             too few for the test to mean anything; {log}"
        );
    }
    let mut leaks: Vec<String> = Vec::new();
    for (name, _, objects) in &made {
        let children: HashSet<usize> = inherited
            .iter()
            .filter(|(_, _, object)| objects.contains(object))
            .map(|(spawn, _, _)| *spawn)
            .collect();
        log.line(format!(
            "{name}: leaked into {} of {SPAWNS} children",
            children.len()
        ));
        if !children.is_empty() {
            leaks.push(format!("{name}: {} of {SPAWNS} children", children.len()));
        }
    }
    assert!(
        leaks.is_empty(),
        "descriptors this crate created were inherited by unrelated children spawned on \
         another thread: {leaks:?}; {log}"
    );
}
