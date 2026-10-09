// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The deny-risky program ([`sandbox_seccomp::build_bwrap_seccomp_program`])
//! enforced by the kernel, not merely compiled.
//!
//! Each test forks a real child, installs the exported program in it with
//! `prctl(PR_SET_SECCOMP)` (the way both of its consumers apply it: `bwrap
//! --seccomp` and sandbox-core's `with_risky_syscalls_denied`), makes the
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
//! Each test writes its full output to a unique log under
//! `target/test-logs/sandbox-seccomp/` and prints only the log path on
//! failure.

#![cfg(target_os = "linux")]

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

/// Run `probes` in a forked child, under the deny-risky filter when
/// `filtered`, and return their outcomes.
fn run_probes(filtered: bool, probes: &[Probe]) -> Vec<Outcome> {
    // Everything that allocates happens here, before forking: the child of a
    // multi-threaded test harness may only make async-signal-safe calls.
    let program = sandbox_seccomp::build_bwrap_seccomp_program()
        .expect("the deny-risky program builds")
        .instructions()
        .expect("the program reads back");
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
            if filtered {
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    libc::_exit(11);
                }
                if libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER,
                    &fprog as *const libc::sock_fprog,
                ) != 0
                {
                    libc::_exit(12);
                }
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
        "probe child failed during setup (wait status {status:#x})"
    );
    drop((master, slave));
    assert_eq!(bytes.len(), std::mem::size_of_val(outcomes.as_slice()));
    bytes
        .chunks_exact(std::mem::size_of::<Outcome>())
        .map(|chunk| Outcome::from_ne_bytes(chunk.try_into().expect("outcome width")))
        .collect()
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
fn assert_filtered_outcomes(log: &mut TestLog, cases: &[(&str, Probe, Option<Outcome>)]) {
    let probes: Vec<Probe> = cases.iter().map(|(_, probe, _)| *probe).collect();
    let unfiltered = run_probes(false, &probes);
    let filtered = run_probes(true, &probes);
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
