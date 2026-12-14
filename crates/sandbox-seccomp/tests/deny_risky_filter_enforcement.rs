// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The deny-risky program ([`sandbox_seccomp::build_deny_risky_seccomp_program`])
//! enforced by the kernel, not merely compiled.
//!
//! Each test forks a real child, installs the exported program in it with
//! `prctl(PR_SET_SECCOMP)` (the way its consumer, sandbox-core's
//! `with_risky_syscalls_denied`, applies it), makes the
//! calls under test there and reports each one's errno to the parent over a
//! pipe. Nothing is mocked: the denials are the kernel's.
//!
//! The terminal-injection probe needs a terminal it is allowed to target, so
//! the child starts a session of its own and takes a fresh pseudo-terminal as
//! its controlling terminal: without the filter, `TIOCSTI` then succeeds
//! where `dev.tty.legacy_tiocsti` is 1 and fails with `EIO` where it is 0,
//! never with the filter's `EPERM`. `AF_VSOCK` creation succeeds on a kernel
//! with the vsock core (it needs no hypervisor to create a socket). Every
//! denied case is also run without the filter and must get a different
//! answer there, so no case can pass on a kernel that would refuse the call
//! anyway.
//!
//! Namespace creation is probed with the raw `clone(2)` and `clone3(2)`
//! system calls (the gap `unshare`/`setns` denial alone left open). A `clone`
//! carrying `CLONE_NEWUSER` succeeds unprivileged on a host with user
//! namespaces; the other namespace flags need `CAP_SYS_ADMIN`, so those cases
//! run in a child that has first entered a user namespace of its own (before
//! the filter is installed, where it holds that capability), and succeed
//! there without the filter. Finally, the shared Python probe
//! (`fixtures/seccomp_argument_probe.py`) is exec'd under the filter to show
//! that glibc's `pthread_create` and `posix_spawn`, which try `clone3` first,
//! fall back to `clone` on `ENOSYS`, and that `fork`, Python's `subprocess`
//! and `git` keep working; Node.js (`fixtures/seccomp_node_workload_probe.js`)
//! and a multi-threaded tokio runtime (this test binary, re-exec'd under the
//! filter) are run the same way, as the runtimes agents and Agent Harbor
//! itself use.
//!
//! The namespace-creation program
//! ([`sandbox_seccomp::build_deny_namespace_creation_seccomp_program`], which
//! sandbox-core installs for a sandbox with `containers = false`) is probed
//! the same way: it denies the same namespace calls, and `ptrace`, which the
//! deny-risky program denies, stays allowed under it. The debugging program
//! (`build_workload_seccomp_program` with only `debugging`, which
//! sandbox-core installs for a sandbox with `debug = false`) denies `ptrace`
//! and `process_vm_readv` and leaves namespace creation alone, and the
//! program holding both denials denies both.
//!
//! Each test writes its full output to a unique log under
//! `target/test-logs/sandbox-seccomp/` and prints only the log path on
//! failure.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use sandbox_seccomp::WorkloadSyscallDenials;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// A per-test log file. Assertion failures name it instead of dumping output.
struct TestLog {
    file: File,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox-seccomp");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Self { file, path }
    }

    fn note(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write test log");
        self.file.flush().expect("flush test log");
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        format!("full output in {} ({size} bytes)", self.path.display())
    }
}

/// One call made in the probe child.
#[derive(Clone, Copy, Debug)]
enum Probe {
    /// `ioctl(tty, request, arg)` through the raw syscall, so all 64 bits of
    /// `request` reach the kernel (and the filter) unchanged.
    Ioctl { request: u64, arg: ProbeArg },
    /// `socket(family, kind, 0)` through the raw syscall, for the same reason.
    Socket { family: u64, kind: libc::c_int },
    /// `clone(flags, 0, 0, 0, 0)` through the raw syscall: fork semantics
    /// (no new stack, no `CLONE_VM`); the clone child `_exit`s at once.
    /// `flags` is the first argument on x86_64 and aarch64 alike.
    Clone { flags: u64 },
    /// `clone3(&args, sizeof args)` with `args.flags = flags` and `SIGCHLD`
    /// as the exit signal; the clone child `_exit`s at once.
    Clone3 { flags: u64 },
    /// `unshare(flags)` through the raw syscall. A success moves the probe
    /// child into the new namespaces, so it goes after the probes it would
    /// disturb.
    Unshare { flags: u64 },
    /// `process_vm_readv(2)` of a byte of the probe child's own memory: the
    /// kernel lets a process read itself, so only a filter refuses it.
    ProcessVmReadvSelf,
    /// `ptrace(PTRACE_TRACEME)`: the probe child asks to be traced by the
    /// test process. Last in a probe list: a traced child stops on every
    /// signal it is sent, which a later clone's `SIGCHLD` would be.
    PtraceTraceme,
}

/// The program a probe child installs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    /// [`sandbox_seccomp::build_deny_risky_seccomp_program`].
    DenyRisky,
    /// [`sandbox_seccomp::build_deny_namespace_creation_seccomp_program`].
    NamespaceCreation,
    /// [`sandbox_seccomp::build_workload_seccomp_program`] denying
    /// debugging only (`debug = false`).
    Debugging,
    /// [`sandbox_seccomp::build_workload_seccomp_program`] denying both
    /// (`containers = false` and `debug = false`).
    NamespaceCreationAndDebugging,
}

/// `struct clone_args` up to `CLONE_ARGS_SIZE_VER0` (64 bytes), declared here
/// because the libc crate does not export it on every target
/// (<https://man7.org/linux/man-pages/man2/clone3.2.html>).
#[repr(C)]
#[derive(Default)]
struct CloneArgs {
    flags: u64,
    pidfd: u64,
    child_tid: u64,
    parent_tid: u64,
    exit_signal: u64,
    stack: u64,
    stack_size: u64,
    tls: u64,
}

/// How the probe child is prepared before the filter is installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChildSetup {
    /// The test's own credentials.
    Plain,
    /// After `unshare(CLONE_NEWUSER)`: all capabilities inside a fresh user
    /// namespace, so creating any other namespace succeeds without the
    /// filter.
    OwnUserNamespace,
}

/// A namespace flag as the 64-bit register value the probe passes.
fn flag(value: libc::c_int) -> u64 {
    u64::try_from(value).expect("clone flags are positive")
}

/// The exit signal in `clone(2)`'s flags, so the child can be reaped.
fn sigchld() -> u64 {
    flag(libc::SIGCHLD)
}

/// What the ioctl's third argument points at.
#[derive(Clone, Copy, Debug)]
enum ProbeArg {
    /// A byte: the character for `TIOCSTI`, the subcode for `TIOCLINUX`.
    Byte(u8),
    /// A `struct winsize` to fill (`TIOCGWINSZ`).
    WinSize,
}

/// The bit a 32-bit argument ignores and a 64-bit seccomp comparison sees
/// (CVE-2019-10063).
const UPPER_BIT: u64 = 1 << 32;

/// An ioctl request number as the 64-bit register value the probe passes.
/// libc's `Ioctl` type is `c_ulong` on glibc but `c_int` on musl, so the cast
/// is a no-op only on some targets.
#[allow(clippy::unnecessary_cast)]
fn ioctl_request(request: libc::Ioctl) -> u64 {
    request as u64
}

/// Outcome of one probe: `0` when the call succeeded, otherwise its errno.
type Outcome = i32;

/// The deny-risky program, compiled to the instructions `prctl` installs.
fn deny_risky_program() -> Vec<libc::sock_filter> {
    filter_program(Filter::DenyRisky)
}

/// `filter`'s program, compiled to the instructions `prctl` installs.
fn filter_program(filter: Filter) -> Vec<libc::sock_filter> {
    match filter {
        Filter::DenyRisky => sandbox_seccomp::build_deny_risky_seccomp_program(),
        Filter::NamespaceCreation => {
            sandbox_seccomp::build_deny_namespace_creation_seccomp_program()
        }
        Filter::Debugging => {
            sandbox_seccomp::build_workload_seccomp_program(WorkloadSyscallDenials {
                namespace_creation: false,
                debugging: true,
            })
        }
        Filter::NamespaceCreationAndDebugging => {
            sandbox_seccomp::build_workload_seccomp_program(WorkloadSyscallDenials {
                namespace_creation: true,
                debugging: true,
            })
        }
    }
    .unwrap_or_else(|e| panic!("the {filter:?} program builds: {e}"))
    .instructions()
    .expect("the program reads back")
}

/// Install `fprog` in the calling (forked) child, `_exit`ing with a setup
/// code on failure.
///
/// # Safety
///
/// Only for a forked child: it makes raw system calls and may `_exit`.
unsafe fn install_filter_or_exit(fprog: &libc::sock_fprog) {
    // SAFETY: async-signal-safe prctl calls with a valid program pointer.
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            libc::_exit(11);
        }
        if libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER,
            fprog as *const libc::sock_fprog,
        ) != 0
        {
            libc::_exit(12);
        }
    }
}

/// Run `probes` in a forked child prepared by `setup`, under `filter` when
/// one is given, and return their outcomes.
fn run_probes(filter: Option<Filter>, setup: ChildSetup, probes: &[Probe]) -> Vec<Outcome> {
    // Everything that allocates happens here, before forking: the child of a
    // multi-threaded test harness may only make async-signal-safe calls.
    let filtered = filter.is_some();
    let program = filter_program(filter.unwrap_or(Filter::DenyRisky));
    let fprog = libc::sock_fprog {
        len: u16::try_from(program.len()).expect("program length fits"),
        filter: program.as_ptr().cast_mut(),
    };

    let (mut master, mut slave) = (-1, -1);
    // SAFETY: plain libc call with valid out-pointers and no name/termios.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: openpty returned two fresh descriptors we now own.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };

    let mut pipe_fds = [0; 2];
    // SAFETY: valid two-element out array.
    assert_eq!(
        unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC) },
        0
    );
    // SAFETY: pipe2 returned two fresh descriptors we now own.
    let (reader, writer) = unsafe {
        (
            OwnedFd::from_raw_fd(pipe_fds[0]),
            OwnedFd::from_raw_fd(pipe_fds[1]),
        )
    };

    let mut outcomes = vec![0 as Outcome; probes.len()];
    // SAFETY: the child below only makes raw system calls and `_exit`s.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
    if pid == 0 {
        // SAFETY (whole block): async-signal-safe system calls on descriptors
        // and buffers that the fork copied into this child.
        unsafe {
            // A session of our own, with the pseudo-terminal as its
            // controlling terminal: the terminal TIOCSTI is allowed to target.
            if libc::setsid() < 0 || libc::ioctl(slave.as_raw_fd(), libc::TIOCSCTTY, 0) < 0 {
                libc::_exit(10);
            }
            if setup == ChildSetup::OwnUserNamespace && libc::unshare(libc::CLONE_NEWUSER) != 0 {
                libc::_exit(14);
            }
            if filtered {
                install_filter_or_exit(&fprog);
            }
            for (probe, outcome) in probes.iter().zip(outcomes.iter_mut()) {
                let ret = match *probe {
                    Probe::Ioctl { request, arg } => {
                        let mut byte = match arg {
                            ProbeArg::Byte(value) => value,
                            ProbeArg::WinSize => 0,
                        };
                        let mut winsize: libc::winsize = std::mem::zeroed();
                        let pointer: *mut libc::c_void = match arg {
                            ProbeArg::Byte(_) => (&mut byte as *mut u8).cast(),
                            ProbeArg::WinSize => (&mut winsize as *mut libc::winsize).cast(),
                        };
                        libc::syscall(
                            libc::SYS_ioctl,
                            libc::c_long::from(slave.as_raw_fd()),
                            request,
                            pointer,
                        )
                    }
                    Probe::Socket { family, kind } => {
                        let ret = libc::syscall(
                            libc::SYS_socket,
                            family,
                            libc::c_long::from(kind),
                            0 as libc::c_long,
                        );
                        if ret >= 0 {
                            libc::close(ret as libc::c_int);
                        }
                        ret
                    }
                    Probe::Clone { flags } => reap_clone(libc::syscall(
                        libc::SYS_clone,
                        flags,
                        0 as libc::c_long,
                        0 as libc::c_long,
                        0 as libc::c_long,
                        0 as libc::c_long,
                    )),
                    Probe::Clone3 { flags } => {
                        let args = CloneArgs {
                            flags,
                            exit_signal: sigchld(),
                            ..CloneArgs::default()
                        };
                        reap_clone(libc::syscall(
                            libc::SYS_clone3,
                            &args as *const CloneArgs,
                            std::mem::size_of::<CloneArgs>(),
                        ))
                    }
                    Probe::Unshare { flags } => libc::syscall(libc::SYS_unshare, flags),
                    Probe::ProcessVmReadvSelf => {
                        let source = 0x5a_u8;
                        let mut target = 0_u8;
                        let local = libc::iovec {
                            iov_base: (&mut target as *mut u8).cast(),
                            iov_len: 1,
                        };
                        let remote = libc::iovec {
                            iov_base: (&source as *const u8).cast_mut().cast(),
                            iov_len: 1,
                        };
                        libc::syscall(
                            libc::SYS_process_vm_readv,
                            libc::c_long::from(libc::getpid()),
                            &local as *const libc::iovec,
                            1 as libc::c_ulong,
                            &remote as *const libc::iovec,
                            1 as libc::c_ulong,
                            0 as libc::c_ulong,
                        )
                    }
                    Probe::PtraceTraceme => libc::syscall(
                        libc::SYS_ptrace,
                        libc::PTRACE_TRACEME as libc::c_long,
                        0 as libc::c_long,
                        0 as libc::c_long,
                        0 as libc::c_long,
                    ),
                };
                *outcome = if ret < 0 {
                    *libc::__errno_location()
                } else {
                    0
                };
            }
            let bytes = std::mem::size_of_val(outcomes.as_slice());
            if libc::write(writer.as_raw_fd(), outcomes.as_ptr().cast(), bytes) != bytes as isize {
                libc::_exit(13);
            }
            libc::_exit(0);
        }
    }

    drop(writer);
    let mut bytes = Vec::new();
    File::from(reader).read_to_end(&mut bytes).expect("read probe outcomes");
    let mut status = 0;
    // SAFETY: reaping our own child.
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    assert!(
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        "probe child failed during setup (wait status {status:#x}; exit 14 means \
         this host cannot create an unprivileged user namespace)"
    );
    drop((master, slave));
    assert_eq!(bytes.len(), std::mem::size_of_val(outcomes.as_slice()));
    bytes
        .chunks_exact(std::mem::size_of::<Outcome>())
        .map(|chunk| Outcome::from_ne_bytes(chunk.try_into().expect("outcome width")))
        .collect()
}

/// After a raw `clone`/`clone3` in the probe child: the clone child (`0`)
/// exits at once, the parent reaps it. Returns `ret` unchanged.
///
/// # Safety
///
/// Only for the forked probe child: `_exit` and `waitpid` are
/// async-signal-safe.
unsafe fn reap_clone(ret: libc::c_long) -> libc::c_long {
    // SAFETY: see above.
    unsafe {
        if ret == 0 {
            libc::_exit(0);
        }
        if ret > 0 {
            let mut status = 0;
            libc::waitpid(ret as libc::pid_t, &mut status, 0);
        }
    }
    ret
}

fn describe(outcome: Outcome) -> String {
    if outcome == 0 {
        "ok".to_string()
    } else {
        format!(
            "{} ({})",
            std::io::Error::from_raw_os_error(outcome),
            outcome
        )
    }
}

/// Runs `cases` filtered and unfiltered, logs both and checks the filtered
/// outcome of each against its expectation (`None`: must succeed). An
/// expected denial must differ from the unfiltered outcome, so that every
/// case fails without the filter.
fn assert_filtered_outcomes(
    log: &mut TestLog,
    setup: ChildSetup,
    cases: &[(&str, Probe, Option<Outcome>)],
) {
    assert_outcomes_under(log, Filter::DenyRisky, setup, cases);
}

/// [`assert_filtered_outcomes`] under `filter`.
fn assert_outcomes_under(
    log: &mut TestLog,
    filter: Filter,
    setup: ChildSetup,
    cases: &[(&str, Probe, Option<Outcome>)],
) {
    let probes: Vec<Probe> = cases.iter().map(|(_, probe, _)| *probe).collect();
    let unfiltered = run_probes(None, setup, &probes);
    let filtered = run_probes(Some(filter), setup, &probes);
    log.note(format!("under the {filter:?} program"));
    let mut failures = Vec::new();
    for (((name, probe, expected), native), got) in cases.iter().zip(&unfiltered).zip(&filtered) {
        log.note(format!(
            "{name}: {probe:?}\n  without filter: {}\n  with filter:    {}",
            describe(*native),
            describe(*got)
        ));
        let ok = match expected {
            Some(errno) => got == errno,
            None => *got == 0,
        };
        if !ok {
            failures.push(format!(
                "{name}: expected {}, got {}",
                expected.map_or_else(|| "success".to_string(), describe),
                describe(*got)
            ));
        }
        // A denial is only observed when the kernel itself answers
        // differently: otherwise the case passes with or without the filter
        // (e.g. `EAFNOSUPPORT` from a kernel built without the family).
        if expected.is_some_and(|errno| *native == errno) {
            failures.push(format!(
                "{name}: the kernel already answers {} without the filter, so this case \
                 cannot observe the filter's denial; probe a family/request this kernel serves",
                describe(*native)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{}; {}",
        failures.join("; "),
        log.hint()
    );
}

/// `TIOCSTI` and `TIOCLINUX` are denied with `EPERM` on the caller's own
/// controlling terminal, also when the request carries bits above the 32
/// the kernel reads; ordinary terminal ioctls keep working.
#[test]
fn deny_risky_filter_blocks_terminal_input_injection() {
    let mut log = TestLog::new("deny_risky_filter_blocks_terminal_input_injection");
    let tiocsti = ioctl_request(libc::TIOCSTI);
    let tioclinux = ioctl_request(libc::TIOCLINUX);
    // TIOCLINUX subcode 3 is TIOCL_PASTESEL, the paste of CVE-2023-28100.
    let paste = ProbeArg::Byte(3);
    assert_filtered_outcomes(
        &mut log,
        ChildSetup::Plain,
        &[
            (
                "TIOCSTI",
                Probe::Ioctl {
                    request: tiocsti,
                    arg: ProbeArg::Byte(b'x'),
                },
                Some(libc::EPERM),
            ),
            (
                "TIOCSTI with an upper bit set",
                Probe::Ioctl {
                    request: tiocsti | UPPER_BIT,
                    arg: ProbeArg::Byte(b'x'),
                },
                Some(libc::EPERM),
            ),
            (
                "TIOCLINUX",
                Probe::Ioctl {
                    request: tioclinux,
                    arg: paste,
                },
                Some(libc::EPERM),
            ),
            (
                "TIOCLINUX with an upper bit set",
                Probe::Ioctl {
                    request: tioclinux | UPPER_BIT,
                    arg: paste,
                },
                Some(libc::EPERM),
            ),
            (
                "TIOCGWINSZ (allowed)",
                Probe::Ioctl {
                    request: ioctl_request(libc::TIOCGWINSZ),
                    arg: ProbeArg::WinSize,
                },
                None,
            ),
        ],
    );
}

/// `socket(2)` is limited to `AF_UNIX`, `AF_INET`, `AF_INET6` and
/// `AF_NETLINK`: `AF_VSOCK` (which no network namespace confines) and the
/// other families fail with `EAFNOSUPPORT`, also with an upper bit set.
#[test]
fn deny_risky_filter_limits_socket_address_families() {
    let mut log = TestLog::new("deny_risky_filter_limits_socket_address_families");
    let family = |f: libc::c_int| u64::try_from(f).expect("address families are positive");
    let denied = Some(libc::EAFNOSUPPORT);
    assert_filtered_outcomes(
        &mut log,
        ChildSetup::Plain,
        &[
            (
                "AF_VSOCK",
                Probe::Socket {
                    family: family(libc::AF_VSOCK),
                    kind: libc::SOCK_STREAM,
                },
                denied,
            ),
            (
                "AF_VSOCK with an upper bit set",
                Probe::Socket {
                    family: family(libc::AF_VSOCK) | UPPER_BIT,
                    kind: libc::SOCK_STREAM,
                },
                denied,
            ),
            (
                "AF_ALG (above the allowed families)",
                Probe::Socket {
                    family: family(libc::AF_ALG),
                    kind: libc::SOCK_SEQPACKET,
                },
                denied,
            ),
            (
                "AF_KEY (between AF_INET6 and AF_NETLINK)",
                Probe::Socket {
                    family: family(libc::AF_KEY),
                    kind: libc::SOCK_RAW,
                },
                denied,
            ),
            (
                "AF_INET with an upper bit set",
                Probe::Socket {
                    family: family(libc::AF_INET) | UPPER_BIT,
                    kind: libc::SOCK_STREAM,
                },
                denied,
            ),
            (
                "AF_UNIX (allowed)",
                Probe::Socket {
                    family: family(libc::AF_UNIX),
                    kind: libc::SOCK_STREAM,
                },
                None,
            ),
            (
                "AF_INET (allowed)",
                Probe::Socket {
                    family: family(libc::AF_INET),
                    kind: libc::SOCK_STREAM,
                },
                None,
            ),
            (
                "AF_INET6 (allowed)",
                Probe::Socket {
                    family: family(libc::AF_INET6),
                    kind: libc::SOCK_DGRAM,
                },
                None,
            ),
            (
                "AF_NETLINK (allowed)",
                Probe::Socket {
                    family: family(libc::AF_NETLINK),
                    kind: libc::SOCK_RAW,
                },
                None,
            ),
        ],
    );
}

/// `clone(2)` cannot create a user namespace (also with an upper bit set,
/// which the kernel ignores), and `clone3(2)`, whose flags the filter cannot
/// read, answers `ENOSYS` whatever it is asked; a plain fork through `clone`
/// and a `vfork`-style clone keep working.
#[test]
fn deny_risky_filter_blocks_user_namespace_creation_through_clone() {
    let mut log = TestLog::new("deny_risky_filter_blocks_user_namespace_creation_through_clone");
    let newuser = flag(libc::CLONE_NEWUSER);
    assert_filtered_outcomes(
        &mut log,
        ChildSetup::Plain,
        &[
            (
                "clone(CLONE_NEWUSER)",
                Probe::Clone {
                    flags: newuser | sigchld(),
                },
                Some(libc::EPERM),
            ),
            (
                "clone(CLONE_NEWUSER) with an upper bit set",
                Probe::Clone {
                    flags: newuser | sigchld() | UPPER_BIT,
                },
                Some(libc::EPERM),
            ),
            (
                "clone(CLONE_NEWUSER | CLONE_NEWNS | CLONE_NEWPID | CLONE_NEWNET)",
                Probe::Clone {
                    flags: newuser
                        | flag(libc::CLONE_NEWNS)
                        | flag(libc::CLONE_NEWPID)
                        | flag(libc::CLONE_NEWNET)
                        | sigchld(),
                },
                Some(libc::EPERM),
            ),
            (
                "clone3(CLONE_NEWUSER)",
                Probe::Clone3 { flags: newuser },
                Some(libc::ENOSYS),
            ),
            (
                "clone3 without namespace flags",
                Probe::Clone3 { flags: 0 },
                Some(libc::ENOSYS),
            ),
            (
                "clone(SIGCHLD), i.e. fork (allowed)",
                Probe::Clone { flags: sigchld() },
                None,
            ),
            (
                "clone(CLONE_VFORK | SIGCHLD) (allowed)",
                Probe::Clone {
                    flags: flag(libc::CLONE_VFORK) | sigchld(),
                },
                None,
            ),
        ],
    );
}

/// Every other `CLONE_NEW*` flag is denied on its own as well, consistent
/// with the outright `unshare(2)` denial. These run in a child that holds
/// `CAP_SYS_ADMIN` in a user namespace of its own, so that each succeeds
/// without the filter. (`CLONE_NEWUSER` is covered by the test above: in an
/// unmapped user namespace the kernel refuses a nested one by itself.)
#[test]
fn deny_risky_filter_blocks_every_namespace_flag_of_clone() {
    let mut log = TestLog::new("deny_risky_filter_blocks_every_namespace_flag_of_clone");
    let denied = |name: &'static str, value: libc::c_int| {
        (
            name,
            Probe::Clone {
                flags: flag(value) | sigchld(),
            },
            Some(libc::EPERM),
        )
    };
    assert_filtered_outcomes(
        &mut log,
        ChildSetup::OwnUserNamespace,
        &[
            denied("clone(CLONE_NEWNS)", libc::CLONE_NEWNS),
            denied("clone(CLONE_NEWCGROUP)", libc::CLONE_NEWCGROUP),
            denied("clone(CLONE_NEWUTS)", libc::CLONE_NEWUTS),
            denied("clone(CLONE_NEWIPC)", libc::CLONE_NEWIPC),
            denied("clone(CLONE_NEWPID)", libc::CLONE_NEWPID),
            denied("clone(CLONE_NEWNET)", libc::CLONE_NEWNET),
            (
                "clone(SIGCHLD), i.e. fork (allowed)",
                Probe::Clone { flags: sigchld() },
                None,
            ),
        ],
    );
}

/// The namespace-creation program denies what the deny-risky program denies
/// of namespace creation (`clone` with `CLONE_NEWUSER`, also with an upper
/// bit set, `unshare(CLONE_NEWUSER)`, and `clone3` with `ENOSYS`), keeps a
/// plain fork working, and leaves `ptrace` alone: `PTRACE_TRACEME`
/// succeeds under it, where the deny-risky program answers `EPERM`.
#[test]
fn namespace_creation_filter_denies_namespaces_and_leaves_ptrace() {
    let mut log = TestLog::new("namespace_creation_filter_denies_namespaces_and_leaves_ptrace");
    let newuser = flag(libc::CLONE_NEWUSER);
    let cases = |ptrace: Option<Outcome>| {
        [
            (
                "clone(CLONE_NEWUSER)",
                Probe::Clone {
                    flags: newuser | sigchld(),
                },
                Some(libc::EPERM),
            ),
            (
                "clone(CLONE_NEWUSER) with an upper bit set",
                Probe::Clone {
                    flags: newuser | sigchld() | UPPER_BIT,
                },
                Some(libc::EPERM),
            ),
            (
                "clone3(CLONE_NEWUSER)",
                Probe::Clone3 { flags: newuser },
                Some(libc::ENOSYS),
            ),
            (
                "clone(SIGCHLD), i.e. fork (allowed)",
                Probe::Clone { flags: sigchld() },
                None,
            ),
            (
                "unshare(CLONE_NEWUSER)",
                Probe::Unshare { flags: newuser },
                Some(libc::EPERM),
            ),
            ("ptrace(PTRACE_TRACEME)", Probe::PtraceTraceme, ptrace),
        ]
    };
    assert_outcomes_under(
        &mut log,
        Filter::NamespaceCreation,
        ChildSetup::Plain,
        &cases(None),
    );
    // Control: the same probe tells the two programs apart.
    assert_outcomes_under(
        &mut log,
        Filter::DenyRisky,
        ChildSetup::Plain,
        &cases(Some(libc::EPERM)),
    );
}

/// The debugging program denies `ptrace(PTRACE_TRACEME)` and
/// `process_vm_readv` with `EPERM` and leaves namespace creation alone
/// (`clone` and `unshare` with `CLONE_NEWUSER` and `clone3` succeed under
/// it); the program holding both denials denies all of them, `clone3` with
/// `ENOSYS`. A plain fork works under both.
#[test]
fn debugging_filter_denies_ptrace_and_composes_with_namespace_creation() {
    let mut log =
        TestLog::new("debugging_filter_denies_ptrace_and_composes_with_namespace_creation");
    let newuser = flag(libc::CLONE_NEWUSER);
    let cases = |namespaces: [Option<Outcome>; 3]| {
        [
            (
                "clone(CLONE_NEWUSER)",
                Probe::Clone {
                    flags: newuser | sigchld(),
                },
                namespaces[0],
            ),
            (
                "clone3(CLONE_NEWUSER)",
                Probe::Clone3 { flags: newuser },
                namespaces[1],
            ),
            (
                "clone(SIGCHLD), i.e. fork (allowed)",
                Probe::Clone { flags: sigchld() },
                None,
            ),
            (
                "process_vm_readv(self)",
                Probe::ProcessVmReadvSelf,
                Some(libc::EPERM),
            ),
            (
                "unshare(CLONE_NEWUSER)",
                Probe::Unshare { flags: newuser },
                namespaces[2],
            ),
            (
                "ptrace(PTRACE_TRACEME)",
                Probe::PtraceTraceme,
                Some(libc::EPERM),
            ),
        ]
    };
    assert_outcomes_under(
        &mut log,
        Filter::Debugging,
        ChildSetup::Plain,
        &cases([None, None, None]),
    );
    assert_outcomes_under(
        &mut log,
        Filter::NamespaceCreationAndDebugging,
        ChildSetup::Plain,
        &cases([Some(libc::EPERM), Some(libc::ENOSYS), Some(libc::EPERM)]),
    );
}

/// The probe shared with the sandbox e2e tests; see its docstring.
const SECCOMP_ARGUMENT_PROBE: &str = include_str!("fixtures/seccomp_argument_probe.py");

/// The Node.js workload probe; see its header comment.
const NODE_WORKLOAD_PROBE: &str = include_str!("fixtures/seccomp_node_workload_probe.js");

/// Set in the environment of this test binary when it is re-exec'd under the
/// filter to run [`tokio_workload`] (see
/// [`deny_risky_filter_keeps_a_tokio_runtime_working`]).
const TOKIO_WORKLOAD_ENV: &str = "AH_SECCOMP_TEST_TOKIO_WORKLOAD";

/// Absolute path of a host tool on `PATH`.
fn host_tool(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// A host tool on `PATH` as a C string for `execve`, failing the test (naming
/// the log) when it is absent: the dev shell provides every tool used here.
fn required_host_tool(log: &TestLog, name: &str) -> std::ffi::CString {
    let tool = host_tool(name);
    assert!(
        tool.is_some(),
        "{name} is required on PATH for the probe; {}",
        log.hint()
    );
    std::ffi::CString::new(tool.unwrap().into_os_string().into_encoded_bytes())
        .expect("tool path has no NUL")
}

/// Exec `argv` (with `PATH` and `extra_env` as its whole environment) in a
/// forked child, under the deny-risky filter when `filtered`, and return its
/// stdout. Its stderr goes to the log. Panics (naming the log) unless the
/// program exits 0.
fn run_program(
    log: &mut TestLog,
    label: &str,
    filtered: bool,
    argv: &[std::ffi::CString],
    extra_env: &[(&str, &str)],
) -> String {
    use std::ffi::CString;

    // Everything that allocates happens here, before forking: the child of a
    // multi-threaded test harness may only make async-signal-safe calls.
    let mut argv_ptrs: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());
    let path = std::env::var("PATH").expect("PATH is set");
    let env_owned: Vec<CString> = std::iter::once(("PATH", path.as_str()))
        .chain(extra_env.iter().copied())
        .map(|(key, value)| CString::new(format!("{key}={value}")).expect("env has no NUL"))
        .collect();
    let mut envp: Vec<*const libc::c_char> = env_owned.iter().map(|e| e.as_ptr()).collect();
    envp.push(std::ptr::null());

    let program = deny_risky_program();
    let fprog = libc::sock_fprog {
        len: u16::try_from(program.len()).expect("program length fits"),
        filter: program.as_ptr().cast_mut(),
    };
    let stderr = log.file.try_clone().expect("clone log descriptor");

    let mut pipe_fds = [0; 2];
    // SAFETY: valid two-element out array.
    assert_eq!(
        unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC) },
        0
    );
    // SAFETY: pipe2 returned two fresh descriptors we now own.
    let (reader, writer) = unsafe {
        (
            OwnedFd::from_raw_fd(pipe_fds[0]),
            OwnedFd::from_raw_fd(pipe_fds[1]),
        )
    };

    // SAFETY: the child below only makes raw system calls, then execs.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
    if pid == 0 {
        // SAFETY (whole block): async-signal-safe calls on descriptors and
        // buffers the fork copied into this child; dup2 clears CLOEXEC.
        unsafe {
            if libc::dup2(writer.as_raw_fd(), 1) < 0 || libc::dup2(stderr.as_raw_fd(), 2) < 0 {
                libc::_exit(10);
            }
            if filtered {
                install_filter_or_exit(&fprog);
            }
            libc::execve(argv_ptrs[0], argv_ptrs.as_ptr(), envp.as_ptr());
            libc::_exit(13);
        }
    }

    drop(writer);
    let mut stdout = String::new();
    File::from(reader).read_to_string(&mut stdout).expect("read probe output");
    let mut status = 0;
    // SAFETY: reaping our own child.
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    log.note(format!(
        "{label} ({}), wait status {status:#x}:\n{stdout}",
        if filtered { "filtered" } else { "unfiltered" }
    ));
    assert!(
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        "the {label} failed (wait status {status:#x}); {}",
        log.hint()
    );
    stdout
}

/// Whether `stdout` has `line` as one of its lines.
fn has_line(stdout: &str, line: &str) -> bool {
    stdout.lines().any(|l| l.trim_end() == line)
}

/// Assert that the filtered run of `label` reported every one of `lines`.
fn assert_reported(log: &TestLog, label: &str, stdout: &str, lines: &[&str]) {
    for line in lines {
        assert!(
            has_line(stdout, line),
            "under the filter the {label} must report {line}; {}",
            log.hint()
        );
    }
}

/// Under the filter, a real program's namespace creation through `clone` and
/// `clone3` fails, while threads (glibc's `pthread_create` tries `clone3`
/// first and must fall back), `fork`, `posix_spawn`, Python's `subprocess`
/// and `git` keep working. Without the filter the two namespace probes
/// succeed, so they observe the filter.
#[test]
fn deny_risky_filter_keeps_process_and_thread_creation_working() {
    let mut log = TestLog::new("deny_risky_filter_keeps_process_and_thread_creation_working");
    let argv = [
        required_host_tool(&log, "python3"),
        std::ffi::CString::new("-c").unwrap(),
        std::ffi::CString::new(SECCOMP_ARGUMENT_PROBE).expect("probe has no NUL"),
    ];

    let unfiltered = run_program(&mut log, "python probe", false, &argv, &[]);
    for line in ["clone_newuser=ok", "clone3_newuser=ok"] {
        assert!(
            has_line(&unfiltered, line),
            "without the filter the probe must report {line}; {}",
            log.hint()
        );
    }

    let filtered = run_program(&mut log, "python probe", true, &argv, &[]);
    assert_reported(
        &log,
        "python probe",
        &filtered,
        &[
            "clone_newuser=EPERM",
            "clone3_newuser=ENOSYS",
            "clone_plain=ok",
            "thread=ok",
            "fork=ok",
            "posix_spawn=ok",
            "subprocess=ok",
            "git=ok",
        ],
    );
}

/// Node.js, the runtime of most coding agents (Claude Code, Codex's launcher,
/// Gemini CLI), starts and keeps working under the filter: its V8 platform
/// and libuv threads, a `worker_threads` worker, libuv thread-pool work, and
/// child processes through `spawn`, `spawnSync` and `execFile` (libuv
/// creates processes with glibc, which tries `clone3` first and must fall
/// back to `clone` on the filter's `ENOSYS`). The probe reports the
/// process's seccomp mode, so a run that is not actually filtered fails.
#[test]
fn deny_risky_filter_keeps_node_working() {
    let mut log = TestLog::new("deny_risky_filter_keeps_node_working");
    let argv = [
        required_host_tool(&log, "node"),
        std::ffi::CString::new("-e").unwrap(),
        std::ffi::CString::new(NODE_WORKLOAD_PROBE).expect("probe has no NUL"),
    ];
    let filtered = run_program(&mut log, "node probe", true, &argv, &[]);
    assert_reported(
        &log,
        "node probe",
        &filtered,
        &[
            "seccomp=2",
            "worker=ok",
            "threadpool=ok",
            "spawn=ok",
            "spawn_sync=ok",
            "exec_file=ok",
            "git=ok",
        ],
    );
}

/// A multi-threaded tokio runtime, the shape of Agent Harbor's own Rust
/// processes, keeps working under the filter: worker and blocking-pool
/// threads (Rust's `std::thread` uses glibc's `pthread_create`), and child
/// processes through `tokio::process` and `std::process` (`posix_spawn` or
/// `fork`, both through glibc's `clone3`-then-`clone` path). The test binary
/// re-execs itself under the filter with [`TOKIO_WORKLOAD_ENV`] set, so the
/// runtime starts in a fresh, filtered process; the workload reports the
/// seccomp mode and that its own raw `clone3` gets `ENOSYS`, so a run that is
/// not actually filtered fails.
#[test]
fn deny_risky_filter_keeps_a_tokio_runtime_working() {
    if std::env::var_os(TOKIO_WORKLOAD_ENV).is_some() {
        tokio_workload();
        return;
    }
    let mut log = TestLog::new("deny_risky_filter_keeps_a_tokio_runtime_working");
    let exe = std::env::current_exe().expect("test binary path");
    let argv = [
        std::ffi::CString::new(exe.into_os_string().into_encoded_bytes())
            .expect("test binary path has no NUL"),
        std::ffi::CString::new("deny_risky_filter_keeps_a_tokio_runtime_working").unwrap(),
        std::ffi::CString::new("--exact").unwrap(),
        std::ffi::CString::new("--nocapture").unwrap(),
        // libtest's quiet format prints its per-test marker after the test's
        // output instead of before it, so the workload's lines stay whole.
        std::ffi::CString::new("--quiet").unwrap(),
    ];
    let filtered = run_program(
        &mut log,
        "tokio workload",
        true,
        &argv,
        &[(TOKIO_WORKLOAD_ENV, "1")],
    );
    assert_reported(
        &log,
        "tokio workload",
        &filtered,
        &[
            "seccomp=2",
            "clone3=ENOSYS",
            "runtime=ok",
            "tasks=ok",
            "spawn_blocking=ok",
            "std_thread=ok",
            "tokio_process=ok",
            "std_process=ok",
        ],
    );
}

/// The workload of [`deny_risky_filter_keeps_a_tokio_runtime_working`], run
/// in the re-exec'd, filtered test binary. Prints `<label>=ok` or
/// `<label>=<error>` per check, for the parent to assert on.
fn tokio_workload() {
    /// One result line on stdout, which the parent reads through a pipe.
    /// (`println!` is disallowed workspace-wide; this is the test's protocol,
    /// not logging.)
    fn say(line: &str) {
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{line}").expect("write workload output");
    }
    fn report(label: &str, result: Result<(), String>) {
        match result {
            Ok(()) => say(&format!("{label}=ok")),
            Err(error) => say(&format!("{label}={error}")),
        }
    }

    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mode = status
        .lines()
        .find_map(|line| line.strip_prefix("Seccomp:"))
        .map_or("unknown", str::trim);
    say(&format!("seccomp={mode}"));

    let args = CloneArgs {
        flags: 0,
        exit_signal: sigchld(),
        ..CloneArgs::default()
    };
    // SAFETY: a valid `struct clone_args`; a successful clone (only possible
    // without the filter) is reaped, its child `_exit`s at once.
    let ret = unsafe {
        reap_clone(libc::syscall(
            libc::SYS_clone3,
            &args as *const CloneArgs,
            std::mem::size_of::<CloneArgs>(),
        ))
    };
    let clone3 = match std::io::Error::last_os_error().raw_os_error() {
        _ if ret >= 0 => "ok".to_string(),
        Some(libc::ENOSYS) => "ENOSYS".to_string(),
        Some(errno) => describe(errno),
        None => "unknown error".to_string(),
    };
    say(&format!("clone3={clone3}"));

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .max_blocking_threads(8)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            say(&format!("runtime={error}"));
            return;
        }
    };
    say("runtime=ok");

    runtime.block_on(async {
        let tasks: Vec<_> = (0..32u64).map(|i| tokio::spawn(async move { i * 2 })).collect();
        let mut sum = 0;
        let mut failure = None;
        for task in tasks {
            match task.await {
                Ok(value) => sum += value,
                Err(error) => failure = Some(error.to_string()),
            }
        }
        report(
            "tasks",
            match failure {
                Some(error) => Err(error),
                None if sum == 992 => Ok(()),
                None => Err(format!("sum {sum}")),
            },
        );

        let blocking: Vec<_> = (0..16)
            .map(|_| {
                tokio::task::spawn_blocking(|| {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    std::thread::current().id()
                })
            })
            .collect();
        let mut threads = std::collections::HashSet::new();
        let mut failure = None;
        for task in blocking {
            match task.await {
                Ok(id) => {
                    threads.insert(id);
                }
                Err(error) => failure = Some(error.to_string()),
            }
        }
        report(
            "spawn_blocking",
            match failure {
                Some(error) => Err(error),
                // Sixteen sleeping jobs on a pool of up to eight threads:
                // more than one thread must have been created.
                None if threads.len() > 1 => Ok(()),
                None => Err(format!("{} blocking threads", threads.len())),
            },
        );

        report(
            "std_thread",
            std::thread::Builder::new()
                .spawn(|| 7)
                .map_err(|error| error.to_string())
                .and_then(|handle| handle.join().map_err(|_| "thread panicked".to_string()))
                .and_then(|value| {
                    if value == 7 {
                        Ok(())
                    } else {
                        Err(format!("{value}"))
                    }
                }),
        );

        report(
            "tokio_process",
            match tokio::process::Command::new("git").arg("--version").output().await {
                Ok(output) if output.status.success() => Ok(()),
                Ok(output) => Err(format!("git exited with {}", output.status)),
                Err(error) => Err(error.to_string()),
            },
        );

        report(
            "std_process",
            tokio::task::spawn_blocking(|| {
                std::process::Command::new("git").arg("--version").reliable_output()
            })
            .await
            .map_err(|error| error.to_string())
            .and_then(|output| output.map_err(|error| error.to_string()))
            .and_then(|output| {
                if output.status.success() {
                    Ok(())
                } else {
                    Err(format!("git exited with {}", output.status))
                }
            }),
        );
    });
}
