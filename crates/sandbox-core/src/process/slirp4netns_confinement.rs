// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a launch adds to slirp4netns's own confinement
//! (`--enable-sandbox --enable-seccomp`, see [`super::Slirp4netnsFeatures`])
//! before it runs it.
//!
//! slirp4netns's main process stays in the host's network namespace: that is
//! where it opens the connections it makes on the sandbox's behalf. Its own
//! seccomp filter is a denylist that allows `socket(2)` and `connect(2)`, and
//! the read-only `/run` of its sandbox does not stop `connect(2)` on a Unix
//! socket there. A slirp4netns that a libslirp bug turned against its host
//! therefore still reached every Unix socket of the launcher's uid: the
//! session bus (`StartTransientUnit` runs a command outside every sandbox),
//! agent sockets, abstract sockets, and with a root launcher the Docker socket
//! and the system bus (audit #464). This module takes that reach away, and
//! keeps out the libslirp releases with published holes (audit #465):
//!
//! - [`SocketFilter`]: a seccomp filter installed on slirp4netns before it
//!   execs, so it covers the whole process tree from its first instruction.
//!   `socket(2)` may create `AF_INET` sockets only (all slirp4netns and
//!   libslirp create without `--api-socket` and `--enable-ipv6`, which a
//!   launch never passes: libslirp then drops every IPv6 packet before it
//!   makes a socket for one, `ip6_input` in its `ip6_input.c`, so an
//!   `AF_INET6` socket could only serve a slirp4netns turned against its
//!   host), `socketpair(2)` only the `AF_UNIX` `SOCK_STREAM` pair
//!   slirp4netns hands its tap helper (a datagram pair could still be
//!   `sendto`'d to any Unix datagram path), `io_uring` (which can create and
//!   connect sockets without `socket(2)`), the keyring calls (the launcher
//!   uid's keys) and the calls that reach into another process
//!   (`pidfd_open`, `pidfd_getfd`, `ptrace`, `process_vm_*`) fail, and a call
//!   of another ABI (x32, i386
//!   `int 0x80`, whose `socketcall(2)` hides its arguments) kills it;
//! - [`inherit_only`]: slirp4netns inherits the standard streams, the user
//!   namespace descriptor and the ready pipe, and nothing else, so no socket
//!   a library of the launcher left open (and not close-on-exec) reaches it;
//! - [`LIBSLIRP_VERSION_FLOOR`]: a slirp4netns whose libslirp is older, or
//!   that does not say, is refused, unless the host's own
//!   [`HOST_SLIRP4NETNS_POLICY_PATH`] accepts that exact version (a
//!   distribution that backports fixes without changing the version).
//!
//! - the host-reach broker ([`super::slirp4netns_host_reach`]): the filter
//!   sends `connect(2)`, `sendto(2)` with an address and `sendmsg(2)` to a
//!   thread of the launcher, which refuses the host's loopback, link-local,
//!   metadata and LAN addresses and performs every other call itself, on its
//!   own copy of the address; `setsockopt(2)` may set only the options
//!   libslirp sets (no source routes, no `SO_BINDTODEVICE`), `socket(2)`
//!   may create stream and datagram sockets of the TCP, UDP and ICMP echo
//!   protocols only, and `seccomp(2)` may not make a listener of its own,
//!   which could take the broker's calls over once the broker is gone.
//!
//! What this does NOT stop: slirp4netns can still `bind(2)` and `listen(2)`
//! on the host's ports, signal processes of its own uid, reach the host's
//! public address through a router that hairpins it, and fork a process that
//! outlives the launch (which stops slirp4netns's main process only); that
//! process keeps the confinement, and once the broker is gone its brokered
//! calls fail with `ENOSYS`. See
//! `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7.

use std::os::unix::io::RawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nix::libc;
use tracing::warn;

use crate::Result;
use crate::error::Error;

// ---------------------------------------------------------------------------
// The socket filter (audit #464)
// ---------------------------------------------------------------------------

/// `offsetof(struct seccomp_data, nr)`
/// (<https://man7.org/linux/man-pages/man2/seccomp.2.html>).
const SECCOMP_DATA_NR: u32 = 0;
/// `offsetof(struct seccomp_data, arch)`.
const SECCOMP_DATA_ARCH: u32 = 4;
/// The offset of the low 32 bits of `args[n]` (`args` starts at 16 and holds
/// six `__u64`). `socket` and `socketpair` take `int family` and `int type`,
/// and the kernel reads only those 32 bits of the register, so the filter
/// compares exactly them: comparing the full register would be bypassed by
/// setting an upper bit (CVE-2019-10063 for Flatpak's filter).
const fn seccomp_data_arg_low(n: u32) -> u32 {
    16 + 8 * n + if cfg!(target_endian = "big") { 4 } else { 0 }
}

/// The offset of the high 32 bits of `args[n]`, for the one argument the
/// filter reads whole: `sendto(2)`'s destination pointer.
const fn seccomp_data_arg_high(n: u32) -> u32 {
    16 + 8 * n + if cfg!(target_endian = "big") { 0 } else { 4 }
}

/// The `AUDIT_ARCH_*` value of the architecture this launcher runs as
/// (`EM_*` | `__AUDIT_ARCH_64BIT` | `__AUDIT_ARCH_LE`, `linux/audit.h`); a
/// system call of any other ABI is killed.
#[cfg(target_arch = "x86_64")]
const NATIVE_AUDIT_ARCH: Option<u32> = Some(0xC000_003E);
#[cfg(target_arch = "aarch64")]
const NATIVE_AUDIT_ARCH: Option<u32> = Some(0xC000_00B7);
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const NATIVE_AUDIT_ARCH: Option<u32> = None;

/// x32 system calls run on x86_64 with `AUDIT_ARCH_X86_64` and this bit set
/// in their number (`__X32_SYSCALL_BIT`), so the arch check alone lets them
/// through. The filter kills every number at or above it.
#[cfg(target_arch = "x86_64")]
const X32_SYSCALL_BIT: Option<u32> = Some(0x4000_0000);
#[cfg(not(target_arch = "x86_64"))]
const X32_SYSCALL_BIT: Option<u32> = None;

/// `SOCK_TYPE_MASK` (`linux/net.h`): the type bits of `socket(2)`'s and
/// `socketpair(2)`'s `type`, without `SOCK_NONBLOCK` and `SOCK_CLOEXEC`.
const SOCK_TYPE_MASK: u32 = 0xf;

/// System calls that fail with `EPERM` (as in the workload's deny-risky
/// filter): `io_uring` creates and connects sockets through its own
/// operations (`IORING_OP_SOCKET`, `IORING_OP_CONNECT`), out of the socket
/// rules' sight, and the keyring calls reach the launcher uid's keys. The
/// calls that reach into another process (`pidfd_open`, `pidfd_getfd`,
/// `ptrace`, `process_vm_*`) would let slirp4netns, which a non-root launcher
/// runs as its own uid, take the launcher's descriptors, the host-reach
/// broker's listener among them (audit #464); slirp4netns's own filter denies
/// them too, but not in every version. slirp4netns, libslirp and GLib call
/// none of them.
const DENIED_SYSCALLS: [libc::c_long; 11] = [
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_pidfd_open,
    libc::SYS_pidfd_getfd,
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
];

/// The options libslirp sets on its IPv4 sockets (`slirp_socket_set_*` in
/// its `util.h`, `tcp_fconnect`, `udp_output`, `icmp_send`), by level: every
/// other `setsockopt(2)` fails with `EPERM`. Among those refused:
/// `IP_OPTIONS` (a source route sends a connection to the host through its
/// first hop, whatever the checked destination), `SO_BINDTODEVICE` and
/// `SO_MARK` (another route), the SCTP and MPTCP options that connect through
/// `setsockopt(2)`, and every IPv6 option, `IPV6_RTHDR` among them (there is
/// no IPv6 socket to set one on: see [`SocketFilter`]).
const SETSOCKOPT_ALLOWED: [(libc::c_int, &[libc::c_int]); 3] = [
    (libc::SOL_SOCKET, &[libc::SO_REUSEADDR, libc::SO_OOBINLINE]),
    (libc::IPPROTO_TCP, &[libc::TCP_NODELAY]),
    (
        libc::IPPROTO_IP,
        &[libc::IP_TTL, libc::IP_RECVERR, libc::IP_RECVTTL],
    ),
];

/// The `socket(2)` protocols slirp4netns and libslirp ask for: the family's
/// default (0), TCP, UDP and the ICMP echo ("ping") socket. Every other
/// fails with `EPROTONOSUPPORT`: SCTP and MPTCP connect through
/// `setsockopt(2)`, out of the broker's sight.
const SOCKET_PROTOCOLS: [libc::c_int; 4] =
    [0, libc::IPPROTO_TCP, libc::IPPROTO_UDP, libc::IPPROTO_ICMP];

/// Where a jump of [`Insn`] lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Label {
    Allow,
    Kill,
    NoFamily,
    NoSocketType,
    Denied,
    Notify,
    Socketpair,
    Socket,
    SocketType,
    SocketProtocol,
    SendTo,
    Seccomp,
    SetSockOpt,
    /// The option checks of [`SETSOCKOPT_ALLOWED`]'s level at this index.
    Level(usize),
}

/// A jump target: the next instruction, or a label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Branch {
    Next,
    To(Label),
}

/// One instruction of a classic BPF program before its jumps are resolved
/// (<https://www.kernel.org/doc/html/latest/networking/filter.html>).
#[derive(Debug, Clone, Copy)]
enum Insn {
    /// `A = seccomp_data[offset]` (32 bits).
    Load(u32),
    /// `A &= k`.
    And(u32),
    /// `if A == k` then the first branch, else the second.
    JumpEq(u32, Branch, Branch),
    /// `if A >= k` then the first branch, else the second.
    JumpGe(u32, Branch, Branch),
    /// Marks where jumps to the label land; emits nothing.
    Mark(Label),
    /// Return the seccomp action.
    Return(u32),
}

/// Resolve the labels of `insns` into a program. Classic BPF jumps forward
/// only, by at most 255 instructions, which the program here never needs.
fn assemble(insns: &[Insn]) -> std::result::Result<Vec<libc::sock_filter>, String> {
    let mut marks = Vec::new();
    let mut pc = 0usize;
    for insn in insns {
        match insn {
            Insn::Mark(label) => marks.push((*label, pc)),
            _ => pc += 1,
        }
    }
    let offset = |from: usize, branch: Branch| -> std::result::Result<u8, String> {
        let Branch::To(label) = branch else {
            return Ok(0);
        };
        let to = marks
            .iter()
            .find(|(mark, _)| *mark == label)
            .map(|(_, at)| *at)
            .ok_or_else(|| format!("label {label:?} is not marked"))?;
        to.checked_sub(from + 1)
            .and_then(|jump| u8::try_from(jump).ok())
            .ok_or_else(|| format!("jump from {from} to {label:?} ({to}) is out of range"))
    };
    let mut program = Vec::with_capacity(pc);
    for insn in insns {
        let at = program.len();
        let (code, jt, jf, k) = match *insn {
            Insn::Mark(_) => continue,
            Insn::Load(offset) => (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, offset),
            Insn::And(k) => (libc::BPF_ALU | libc::BPF_AND | libc::BPF_K, 0, 0, k),
            Insn::JumpEq(k, then, otherwise) => (
                libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
                offset(at, then)?,
                offset(at, otherwise)?,
                k,
            ),
            Insn::JumpGe(k, then, otherwise) => (
                libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K,
                offset(at, then)?,
                offset(at, otherwise)?,
                k,
            ),
            Insn::Return(action) => (libc::BPF_RET | libc::BPF_K, 0, 0, action),
        };
        let code = u16::try_from(code).map_err(|_| format!("opcode {code:#x} is too wide"))?;
        program.push(libc::sock_filter { code, jt, jf, k });
    }
    Ok(program)
}

/// `SECCOMP_RET_ERRNO` with `errno`.
fn ret_errno(errno: libc::c_int) -> u32 {
    libc::SECCOMP_RET_ERRNO | (errno as u32 & libc::SECCOMP_RET_DATA)
}

/// The filter's instructions for `arch` (see [`SocketFilter`]).
fn socket_filter_insns(arch: u32) -> Vec<Insn> {
    use Branch::{Next, To};
    let mut insns = vec![
        Insn::Load(SECCOMP_DATA_ARCH),
        Insn::JumpEq(arch, Next, To(Label::Kill)),
        Insn::Load(SECCOMP_DATA_NR),
    ];
    if let Some(bit) = X32_SYSCALL_BIT {
        insns.push(Insn::JumpGe(bit, To(Label::Kill), Next));
    }
    for nr in DENIED_SYSCALLS {
        insns.push(Insn::JumpEq(nr as u32, To(Label::Denied), Next));
    }
    insns.extend([
        Insn::JumpEq(libc::SYS_socketpair as u32, To(Label::Socketpair), Next),
        Insn::JumpEq(libc::SYS_socket as u32, To(Label::Socket), Next),
        // The calls that name a destination go to the host-reach broker
        // (`slirp4netns_host_reach`); `sendmmsg(2)`, which neither
        // slirp4netns nor libslirp calls, fails.
        Insn::JumpEq(libc::SYS_connect as u32, To(Label::Notify), Next),
        Insn::JumpEq(libc::SYS_sendto as u32, To(Label::SendTo), Next),
        Insn::JumpEq(libc::SYS_sendmsg as u32, To(Label::Notify), Next),
        Insn::JumpEq(libc::SYS_sendmmsg as u32, To(Label::Denied), Next),
        Insn::JumpEq(libc::SYS_seccomp as u32, To(Label::Seccomp), Next),
        Insn::JumpEq(
            libc::SYS_setsockopt as u32,
            To(Label::SetSockOpt),
            To(Label::Allow),
        ),
        // sendto(2): to the broker when it names a destination (`args[4]`, a
        // pointer, all 64 bits of it); without one it sends on the
        // connection the broker made.
        Insn::Mark(Label::SendTo),
        Insn::Load(seccomp_data_arg_low(4)),
        Insn::JumpEq(0, Next, To(Label::Notify)),
        Insn::Load(seccomp_data_arg_high(4)),
        Insn::JumpEq(0, To(Label::Allow), To(Label::Notify)),
        // seccomp(2): no filter with a listener of its own
        // (`SECCOMP_FILTER_FLAG_NEW_LISTENER`, in `args[1]`). Once the
        // broker's listener is gone, the kernel would hand a call both filters
        // send to a listener to the newer filter's, which could let it go on;
        // without one the call fails with ENOSYS. A filter without a listener
        // still installs, as slirp4netns's own does.
        Insn::Mark(Label::Seccomp),
        Insn::Load(seccomp_data_arg_low(1)),
        Insn::And(libc::SECCOMP_FILTER_FLAG_NEW_LISTENER as u32),
        Insn::JumpEq(0, To(Label::Allow), To(Label::Denied)),
        // socket(2): the family, `args[0]` (IPv4 alone: slirp4netns runs
        // without `--enable-ipv6`), then the type (flags aside) and the
        // protocol.
        Insn::Mark(Label::Socket),
        Insn::Load(seccomp_data_arg_low(0)),
        Insn::JumpEq(
            libc::AF_INET as u32,
            To(Label::SocketType),
            To(Label::NoFamily),
        ),
        Insn::Mark(Label::SocketType),
        Insn::Load(seccomp_data_arg_low(1)),
        Insn::And(SOCK_TYPE_MASK),
        Insn::JumpEq(libc::SOCK_STREAM as u32, To(Label::SocketProtocol), Next),
        Insn::JumpEq(
            libc::SOCK_DGRAM as u32,
            To(Label::SocketProtocol),
            To(Label::NoSocketType),
        ),
        Insn::Mark(Label::SocketProtocol),
        Insn::Load(seccomp_data_arg_low(2)),
    ]);
    for protocol in SOCKET_PROTOCOLS {
        insns.push(Insn::JumpEq(protocol as u32, To(Label::Allow), Next));
    }
    insns.extend([
        Insn::Return(ret_errno(libc::EPROTONOSUPPORT)),
        // socketpair(2): `AF_UNIX`, `SOCK_STREAM` (flags aside).
        Insn::Mark(Label::Socketpair),
        Insn::Load(seccomp_data_arg_low(0)),
        Insn::JumpEq(libc::AF_UNIX as u32, Next, To(Label::NoFamily)),
        Insn::Load(seccomp_data_arg_low(1)),
        Insn::And(SOCK_TYPE_MASK),
        Insn::JumpEq(
            libc::SOCK_STREAM as u32,
            To(Label::Allow),
            To(Label::NoSocketType),
        ),
        // setsockopt(2): the level, `args[1]`, then the option, `args[2]`.
        Insn::Mark(Label::SetSockOpt),
        Insn::Load(seccomp_data_arg_low(1)),
    ]);
    for (index, (level, _)) in SETSOCKOPT_ALLOWED.iter().enumerate() {
        insns.push(Insn::JumpEq(*level as u32, To(Label::Level(index)), Next));
    }
    insns.push(Insn::Return(ret_errno(libc::EPERM)));
    for (index, (_, options)) in SETSOCKOPT_ALLOWED.iter().enumerate() {
        insns.push(Insn::Mark(Label::Level(index)));
        insns.push(Insn::Load(seccomp_data_arg_low(2)));
        for option in options.iter() {
            insns.push(Insn::JumpEq(*option as u32, To(Label::Allow), Next));
        }
        insns.push(Insn::Return(ret_errno(libc::EPERM)));
    }
    insns.extend([
        Insn::Mark(Label::Allow),
        Insn::Return(libc::SECCOMP_RET_ALLOW),
        Insn::Mark(Label::Kill),
        Insn::Return(libc::SECCOMP_RET_KILL_PROCESS),
        // As in the workload's filter and systemd's RestrictAddressFamilies=:
        // an unsupported family, not a forbidden one, so a library probing
        // for one falls back.
        Insn::Mark(Label::NoFamily),
        Insn::Return(ret_errno(libc::EAFNOSUPPORT)),
        Insn::Mark(Label::NoSocketType),
        Insn::Return(ret_errno(libc::ESOCKTNOSUPPORT)),
        Insn::Mark(Label::Denied),
        Insn::Return(ret_errno(libc::EPERM)),
        // Without a listener (the broker is gone) the kernel fails the call
        // with ENOSYS: closed, not open, since no later filter can make a
        // listener to take the call over (see `Label::Seccomp`).
        Insn::Mark(Label::Notify),
        Insn::Return(libc::SECCOMP_RET_USER_NOTIF),
    ]);
    insns
}

/// The seccomp filter a launch installs on slirp4netns before it execs (see
/// the module documentation for its rules and for what it cannot stop).
///
/// It stacks with slirp4netns's own filter, which the kernel evaluates as
/// well, taking the stricter answer: this one never allows what that one
/// kills.
#[derive(Clone)]
pub struct SocketFilter {
    program: Vec<libc::sock_filter>,
}

impl std::fmt::Debug for SocketFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocketFilter")
            .field("instructions", &self.program.len())
            .finish()
    }
}

impl PartialEq for SocketFilter {
    fn eq(&self, other: &Self) -> bool {
        let raw = |p: &[libc::sock_filter]| -> Vec<(u16, u8, u8, u32)> {
            p.iter().map(|i| (i.code, i.jt, i.jf, i.k)).collect()
        };
        raw(&self.program) == raw(&other.program)
    }
}

impl Eq for SocketFilter {}

impl SocketFilter {
    /// Build the filter for the architecture this launcher runs as. An
    /// architecture it has no filter for refuses the launch.
    pub fn new() -> Result<Self> {
        let arch = NATIVE_AUDIT_ARCH.ok_or_else(|| {
            Error::Execution(format!(
                "sandbox network setup cannot be honoured: there is no slirp4netns socket filter \
                 for {}; refusing to run the command with internet access",
                std::env::consts::ARCH
            ))
        })?;
        let program = assemble(&socket_filter_insns(arch)).map_err(|e| {
            Error::Execution(format!(
                "sandbox network setup cannot be honoured: slirp4netns's socket filter does not \
                 assemble ({e}); refusing to run the command with internet access"
            ))
        })?;
        Ok(Self { program })
    }

    /// Install the filter on the calling thread without a listener, after
    /// `PR_SET_NO_NEW_PRIVS`: the calls it sends to the broker then fail with
    /// `ENOSYS`. For the tests of the other rules.
    #[cfg(test)]
    pub fn install(&self) -> std::io::Result<()> {
        // SAFETY: integer arguments only.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        super::install_syscall_filter(&self.program)
    }

    /// Install the filter on the calling thread, after `PR_SET_NO_NEW_PRIVS`
    /// (which an unprivileged process needs for it), and return the listener
    /// of its notifications (`SECCOMP_FILTER_FLAG_NEW_LISTENER`,
    /// <https://man7.org/linux/man-pages/man2/seccomp_unotify.2.html>), which
    /// the caller hands to the host-reach broker
    /// ([`super::slirp4netns_host_reach::ChildEnd::hand_over`]).
    ///
    /// It asks for `SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV` (Linux 5.19), so
    /// that once the broker has read a call, only a fatal signal interrupts
    /// its wait: without it a signal restarts a call the broker already
    /// made. An older kernel refuses the flag (`EINVAL`) and gets the filter
    /// without it. Async-signal-safe (a `pre_exec` closure calls it): system
    /// calls on the program built before the fork, and OS errors only.
    pub fn install_with_listener(&self) -> std::io::Result<RawFd> {
        // SAFETY: integer arguments only.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let len = u16::try_from(self.program.len())
            .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        let fprog = libc::sock_fprog {
            len,
            filter: self.program.as_ptr().cast_mut(),
        };
        let install = |flags: libc::c_ulong| {
            // SAFETY: `fprog` points at the program, which outlives the call.
            unsafe {
                libc::syscall(
                    libc::SYS_seccomp,
                    libc::SECCOMP_SET_MODE_FILTER,
                    flags,
                    &fprog as *const libc::sock_fprog,
                )
            }
        };
        let mut listener = install(
            libc::SECCOMP_FILTER_FLAG_NEW_LISTENER | libc::SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV,
        );
        if listener < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL) {
            listener = install(libc::SECCOMP_FILTER_FLAG_NEW_LISTENER);
        }
        if listener < 0 {
            return Err(std::io::Error::last_os_error());
        }
        RawFd::try_from(listener).map_err(|_| std::io::Error::from_raw_os_error(libc::EBADF))
    }
}

/// The highest descriptor number [`inherit_only`] walks on a kernel without
/// `CLOSE_RANGE_CLOEXEC`: the soft `RLIMIT_NOFILE`, read before the fork.
pub fn descriptor_limit() -> RawFd {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid, writable `rlimit`.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return 1024;
    }
    RawFd::try_from(limit.rlim_cur).unwrap_or(RawFd::MAX)
}

/// Leave the program this process execs next only the standard streams and
/// `keep`: mark every other descriptor close-on-exec, and clear the flag on
/// `keep`. Async-signal-safe (a `pre_exec` closure calls it).
///
/// Uses `close_range(3, ~0, CLOSE_RANGE_CLOEXEC)` (Linux 5.11+), and on an
/// older kernel marks each descriptor below `fd_limit` (see
/// [`descriptor_limit`]). See
/// <https://man7.org/linux/man-pages/man2/close_range.2.html>.
pub fn inherit_only(keep: &[RawFd], fd_limit: RawFd) -> std::io::Result<()> {
    // SAFETY: changes descriptor flags of this process only.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3 as libc::c_uint,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL)) {
            return Err(err);
        }
        for fd in 3..fd_limit {
            // SAFETY: as above; a closed descriptor answers EBADF, ignored.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
    }
    for &fd in keep {
        // SAFETY: as above.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The libslirp version floor (audit #465)
// ---------------------------------------------------------------------------

/// A libslirp release number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LibslirpVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl std::fmt::Display for LibslirpVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl LibslirpVersion {
    /// Read `X.Y.Z` from the start of `text`, ignoring what follows the
    /// third number (`slirp_version_string()` appends the git description to
    /// a build from git since libslirp 4.3.0, e.g. `4.3.1-12-gabcdef`).
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().splitn(3, '.');
        let number = |part: &str| -> Option<u32> {
            let digits = part.len() - part.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            part[..digits].parse().ok()
        };
        let major = parts.next().filter(|p| p.chars().all(|c| c.is_ascii_digit()))?;
        let minor = parts.next().filter(|p| p.chars().all(|c| c.is_ascii_digit()))?;
        let patch = parts.next()?;
        Some(Self {
            major: number(major)?,
            minor: number(minor)?,
            patch: number(patch)?,
        })
    }
}

/// The oldest libslirp a launch runs.
///
/// libslirp 4.6.0 (2021-06-14) fixed the last of the buffer overflows with a
/// CVE before 2026 (CVE-2021-3592, CVE-2021-3593, CVE-2021-3594 and
/// CVE-2021-3595). Older releases also lack the fixes for CVE-2020-1983
/// (4.3.0, a use-after-free in `ip_reass`), CVE-2020-10756 (4.3.1) and
/// CVE-2020-29129 (4.4.0), and before 4.1.0 libslirp ran `tcp_emu`, the
/// source of several more, by default (libslirp's `CHANGELOG.md`,
/// <https://gitlab.freedesktop.org/slirp/libslirp/-/blob/master/CHANGELOG.md>).
///
/// Later releases fix guest-reachable holes too: CVE-2026-9539 (4.9.2, TCP
/// urgent data) and CVE-2026-95507 (4.9.5, NCSI OEM commands; CVE-2026-95508
/// in the same release needs IPv6, which slirp4netns leaves off). The floor
/// stays below them because this repository's own pinned nixpkgs ships
/// libslirp 4.9.1 (slirp4netns 1.3.3): raising it refuses internet access in
/// the dev shell, the tests and the session images until that pin moves.
pub const LIBSLIRP_VERSION_FLOOR: LibslirpVersion = LibslirpVersion {
    major: 4,
    minor: 6,
    patch: 0,
};

/// The libslirp version string in the output of `slirp4netns --version`,
/// whose `libslirp: X.Y.Z` line exists since slirp4netns v1.0.0 ("version
/// output is runc-compatible and machine-parsable", `version()` in its
/// `main.c`).
pub fn reported_libslirp(version_output: &str) -> Option<&str> {
    version_output
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("libslirp:"))
        .map(str::trim)
        .filter(|version| !version.is_empty())
}

/// The host's own file that can accept a libslirp below
/// [`LIBSLIRP_VERSION_FLOOR`], for a distribution that backports the fixes
/// without changing the version:
///
/// ```toml
/// # The exact strings `slirp4netns --version` prints after `libslirp:`.
/// accept-libslirp-versions = ["4.4.0"]
/// ```
///
/// Like the cloud-metadata opt-out (`/etc/agent-harbor/sandbox-network.toml`),
/// it is a file of its own, not a key of the layered configuration, so no
/// task, project, repository or user layer, variable or flag can set it. It
/// is honoured only when root owns it and its directory and neither group
/// nor others can write either (as `sudo` treats `sudoers`), and it is read
/// without following a symlink; otherwise it is ignored, with a warning.
pub const HOST_SLIRP4NETNS_POLICY_PATH: &str = "/etc/agent-harbor/slirp4netns.toml";

/// The largest policy file read; a larger one is ignored.
const HOST_POLICY_MAX_LEN: u64 = 64 * 1024;

/// The keys of [`HOST_SLIRP4NETNS_POLICY_PATH`]; any other is an error.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct HostSlirpPolicyFile {
    #[serde(default)]
    accept_libslirp_versions: Vec<String>,
}

/// The libslirp versions below the floor that the host accepts, and the
/// file that accepts them (see [`HOST_SLIRP4NETNS_POLICY_PATH`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostSlirpPolicy {
    accepted: Vec<String>,
    source: Option<PathBuf>,
}

impl HostSlirpPolicy {
    /// The host's policy, from [`HOST_SLIRP4NETNS_POLICY_PATH`] owned by root.
    pub fn load_host() -> Self {
        Self::load(Path::new(HOST_SLIRP4NETNS_POLICY_PATH), 0)
    }

    /// The policy in `path`, honoured only when `owner` owns it and its
    /// directory and neither group nor others can write either. A missing
    /// file accepts nothing; any other problem accepts nothing and warns.
    pub fn load(path: &Path, owner: u32) -> Self {
        match Self::read(path, owner) {
            Ok(Some(accepted)) => Self {
                accepted,
                source: Some(path.to_path_buf()),
            },
            Ok(None) => Self::default(),
            Err(reason) => {
                warn!(
                    "ignoring {}: {reason}; no libslirp below {LIBSLIRP_VERSION_FLOOR} is accepted",
                    path.display()
                );
                Self::default()
            }
        }
    }

    fn read(path: &Path, owner: u32) -> std::result::Result<Option<Vec<String>>, String> {
        use std::io::Read as _;
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("it cannot be opened without following a link: {e}")),
        };
        let trusted = |what: &str, meta: &std::fs::Metadata| {
            if meta.uid() != owner {
                Err(format!(
                    "{what} is owned by uid {}, not {owner}",
                    meta.uid()
                ))
            } else if meta.mode() & 0o022 != 0 {
                Err(format!(
                    "{what} is writable by its group or others (mode {:o})",
                    meta.mode() & 0o7777
                ))
            } else {
                Ok(())
            }
        };
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("it is not a regular file".to_string());
        }
        trusted("the file", &meta)?;
        let dir = path.parent().ok_or("it has no directory")?;
        let dir_meta = std::fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
        if !dir_meta.is_dir() {
            return Err(format!("{} is not a directory", dir.display()));
        }
        trusted("its directory", &dir_meta)?;
        let mut text = String::new();
        file.take(HOST_POLICY_MAX_LEN + 1)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        if text.len() as u64 > HOST_POLICY_MAX_LEN {
            return Err(format!("it is larger than {HOST_POLICY_MAX_LEN} bytes"));
        }
        let parsed: HostSlirpPolicyFile = toml::from_str(&text).map_err(|e| e.to_string())?;
        Ok(Some(parsed.accept_libslirp_versions))
    }

    /// Whether the host accepts the libslirp that reports `version` (an
    /// exact match of the reported string).
    pub fn accepts(&self, version: &str) -> bool {
        self.accepted.iter().any(|accepted| accepted == version)
    }
}

/// Check the libslirp of the slirp4netns at `program` against
/// [`LIBSLIRP_VERSION_FLOOR`], from the output of its `--version`, refusing
/// one below it (or that does not say) unless the host policy
/// `load_policy` returns (read only then) accepts that version, which is
/// logged.
pub fn check_libslirp(
    program: &Path,
    version_output: &str,
    load_policy: &dyn Fn() -> HostSlirpPolicy,
) -> Result<()> {
    let Some(reported) = reported_libslirp(version_output) else {
        return Err(Error::Execution(format!(
            "sandbox network setup cannot be honoured: `{} --version` does not report its \
             libslirp (slirp4netns v1.0.0 or newer does), so it cannot be checked against \
             libslirp {LIBSLIRP_VERSION_FLOOR}, the oldest one run; refusing to run the command \
             with internet access",
            program.display()
        )));
    };
    match LibslirpVersion::parse(reported) {
        Some(version) if version >= LIBSLIRP_VERSION_FLOOR => return Ok(()),
        _ => {}
    }
    let policy = load_policy();
    if policy.accepts(reported) {
        warn!(
            "running {} with libslirp {reported}, older than {LIBSLIRP_VERSION_FLOOR} (the fixes \
             for CVE-2020-1983 and CVE-2021-3592 to CVE-2021-3595), because {} accepts it",
            program.display(),
            policy.source.as_deref().map_or_else(
                || "the host policy".to_string(),
                |p| p.display().to_string()
            )
        );
        return Ok(());
    }
    Err(Error::Execution(format!(
        "sandbox network setup cannot be honoured: {} uses libslirp {reported}, older than \
         {LIBSLIRP_VERSION_FLOOR}, the oldest one run (it lacks the fixes for CVE-2020-1983 and \
         CVE-2021-3592 to CVE-2021-3595, holes in the code that parses the sandbox's packets on \
         the host); refusing to run the command with internet access. A host whose libslirp \
         {reported} carries those fixes can accept it in {HOST_SLIRP4NETNS_POLICY_PATH}: \
         accept-libslirp-versions = [\"{reported}\"]",
        program.display()
    )))
}

// ---------------------------------------------------------------------------
// Probes
// ---------------------------------------------------------------------------

/// How long a launch waits for `slirp4netns --help` or `--version` (each
/// prints a few lines at once); one that takes longer is stopped and refused.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// [`probe_command_output`] for a plain `Command` of `program`, for the
/// tests.
#[cfg(test)]
pub fn probe_output(program: &Path, arg: &str, timeout: Duration) -> Result<String> {
    probe_command_output(std::process::Command::new(program), program, arg, timeout)
}

/// Run `program arg` with no input and return what it printed (standard
/// output, then standard error), refusing one that cannot run, fails, or
/// does not finish within `timeout`. `command` is already built to run
/// `program` (a launch's resolved helper runs with its fixed environment and
/// `argv[0]`; see `network_helpers::helper_command`): `arg` is appended to
/// it.
pub(crate) fn probe_command_output(
    mut command: std::process::Command,
    program: &Path,
    arg: &str,
    timeout: Duration,
) -> Result<String> {
    use std::io::Read as _;
    use std::process::Stdio;
    let refuse = |what: String| {
        Error::Execution(format!(
            "sandbox network setup cannot be honoured: `{} {arg}` {what}; refusing to run the \
             command with internet access",
            program.display()
        ))
    };
    command
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = ah_process_output::spawn(&mut command)
        .map_err(|e| refuse(format!("could not be run ({e})")))?;
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(refuse(format!("did not finish within {timeout:?}")));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(refuse(format!("could not be waited for ({e})")));
            }
        }
    };
    let mut printed = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_end(&mut printed);
    }
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_end(&mut printed);
    }
    if !status.success() {
        return Err(refuse(format!("ended with {status}")));
    }
    Ok(String::from_utf8_lossy(&printed).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An operation a forked child runs: a raw system call result.
    type Op = fn() -> libc::c_long;

    /// How a forked child's operation ended.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Outcome {
        Ok,
        Errno(i32),
        Killed(i32),
    }

    /// The raw convention of a system call's result: a value, or `-errno`.
    fn raw(rc: libc::c_long) -> libc::c_long {
        if rc < 0 {
            -libc::c_long::from(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
        } else {
            rc
        }
    }

    /// Run `op` in a forked child, under `filter` when given, and report how
    /// it ended. `op` returns a raw system call result and must not allocate
    /// (the test process is multithreaded).
    fn outcome_of(filter: Option<&SocketFilter>, op: Op) -> Outcome {
        // SAFETY: the child makes system calls only and ends with `_exit`.
        match unsafe { nix::unistd::fork() }.expect("fork") {
            nix::unistd::ForkResult::Child => {
                if let Some(filter) = filter {
                    if filter.install().is_err() {
                        // SAFETY: ends the child.
                        unsafe { libc::_exit(255) };
                    }
                }
                let rc = op();
                let code = if rc >= 0 {
                    0
                } else {
                    (-rc).clamp(1, 254) as i32
                };
                // SAFETY: ends the child.
                unsafe { libc::_exit(code) };
            }
            nix::unistd::ForkResult::Parent { child } => {
                match nix::sys::wait::waitpid(child, None).expect("waitpid") {
                    nix::sys::wait::WaitStatus::Exited(_, 255) => {
                        panic!("the socket filter could not be installed")
                    }
                    nix::sys::wait::WaitStatus::Exited(_, 0) => Outcome::Ok,
                    nix::sys::wait::WaitStatus::Exited(_, errno) => Outcome::Errno(errno),
                    nix::sys::wait::WaitStatus::Signaled(_, signal, _) => {
                        Outcome::Killed(signal as i32)
                    }
                    other => panic!("unexpected wait status {other:?}"),
                }
            }
        }
    }

    /// The outcome without the filter, then with it.
    fn baseline_and_filtered(op: Op) -> (Outcome, Outcome) {
        let filter = SocketFilter::new().expect("socket filter");
        (outcome_of(None, op), outcome_of(Some(&filter), op))
    }

    fn socket(family: libc::c_int, kind: libc::c_int) -> libc::c_long {
        // SAFETY: plain system call.
        raw(unsafe { libc::socket(family, kind, 0) }.into())
    }

    fn socketpair(family: libc::c_int, kind: libc::c_int) -> libc::c_long {
        let mut pair = [0; 2];
        // SAFETY: `pair` holds two descriptors.
        raw(unsafe { libc::socketpair(family, kind, 0, pair.as_mut_ptr()) }.into())
    }

    /// slirp4netns keeps what it creates: its `AF_INET` sockets and the
    /// `AF_UNIX` stream pair of its tap helper.
    #[test]
    fn socket_filter_lets_slirp4netns_create_what_it_uses() {
        let ops: [(&str, Op); 4] = [
            ("AF_INET stream", || {
                socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_NONBLOCK)
            }),
            ("AF_INET datagram", || {
                socket(libc::AF_INET, libc::SOCK_DGRAM)
            }),
            ("AF_INET ping", || {
                // SAFETY: plain system call.
                raw(
                    unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP) }
                        .into(),
                )
            }),
            ("AF_UNIX stream pair", || {
                socketpair(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC)
            }),
        ];
        for (name, op) in ops {
            let (baseline, filtered) = baseline_and_filtered(op);
            assert_eq!(filtered, baseline, "{name}: the filter must not change it");
        }
        let (baseline, _) = baseline_and_filtered(|| socket(libc::AF_INET, libc::SOCK_STREAM));
        assert_eq!(baseline, Outcome::Ok, "an AF_INET socket works here");
    }

    /// Every other family fails with `EAFNOSUPPORT`: Unix sockets (path and
    /// abstract alike), IPv6, netlink, packet and vsock among them. (A kernel
    /// without IPv6 refuses `AF_INET6` itself, with the same errno; the
    /// program's own answer is checked in
    /// `socket_filter_program_refuses_ipv6_on_any_kernel`.)
    #[test]
    fn socket_filter_refuses_unix_and_other_families() {
        let ops: [(&str, Op, bool); 8] = [
            (
                "AF_UNIX stream",
                || socket(libc::AF_UNIX, libc::SOCK_STREAM),
                true,
            ),
            (
                "AF_UNIX datagram",
                || socket(libc::AF_UNIX, libc::SOCK_DGRAM),
                true,
            ),
            (
                "AF_UNIX seqpacket",
                || socket(libc::AF_UNIX, libc::SOCK_SEQPACKET),
                true,
            ),
            (
                "AF_INET6 stream",
                || socket(libc::AF_INET6, libc::SOCK_STREAM),
                false,
            ),
            (
                "AF_INET6 datagram",
                || socket(libc::AF_INET6, libc::SOCK_DGRAM),
                false,
            ),
            (
                "AF_NETLINK",
                || socket(libc::AF_NETLINK, libc::SOCK_RAW),
                true,
            ),
            (
                "AF_PACKET",
                || socket(libc::AF_PACKET, libc::SOCK_RAW),
                false,
            ),
            (
                "AF_VSOCK",
                || socket(libc::AF_VSOCK, libc::SOCK_STREAM),
                false,
            ),
        ];
        for (name, op, works_unfiltered) in ops {
            let (baseline, filtered) = baseline_and_filtered(op);
            if works_unfiltered {
                assert_eq!(baseline, Outcome::Ok, "{name} works without the filter");
            }
            assert_eq!(filtered, Outcome::Errno(libc::EAFNOSUPPORT), "{name}");
        }
    }

    /// The filter reads the family from the low 32 bits only, as the kernel
    /// does: an upper bit neither hides a Unix socket nor refuses an Internet
    /// one.
    #[test]
    fn socket_filter_reads_the_family_as_the_kernel_does() {
        let (baseline, filtered) = baseline_and_filtered(|| {
            // SAFETY: plain system call.
            raw(unsafe {
                libc::syscall(
                    libc::SYS_socket,
                    (1u64 << 32) | libc::AF_UNIX as u64,
                    libc::SOCK_STREAM,
                    0,
                )
            })
        });
        assert_eq!(baseline, Outcome::Ok, "the kernel reads it as AF_UNIX");
        assert_eq!(filtered, Outcome::Errno(libc::EAFNOSUPPORT));
        let (baseline, filtered) = baseline_and_filtered(|| {
            // SAFETY: plain system call.
            raw(unsafe {
                libc::syscall(
                    libc::SYS_socket,
                    (1u64 << 32) | libc::AF_INET as u64,
                    libc::SOCK_STREAM,
                    0,
                )
            })
        });
        assert_eq!((baseline, filtered), (Outcome::Ok, Outcome::Ok));
    }

    /// A datagram or seqpacket pair (which `sendto` could aim at any Unix
    /// datagram path) and a pair of another family are refused.
    #[test]
    fn socket_filter_refuses_other_socket_pairs() {
        let (baseline, filtered) =
            baseline_and_filtered(|| socketpair(libc::AF_UNIX, libc::SOCK_DGRAM));
        assert_eq!(baseline, Outcome::Ok);
        assert_eq!(filtered, Outcome::Errno(libc::ESOCKTNOSUPPORT));
        let (baseline, filtered) =
            baseline_and_filtered(|| socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET));
        assert_eq!(baseline, Outcome::Ok);
        assert_eq!(filtered, Outcome::Errno(libc::ESOCKTNOSUPPORT));
        let (_, filtered) = baseline_and_filtered(|| socketpair(libc::AF_INET, libc::SOCK_STREAM));
        assert_eq!(filtered, Outcome::Errno(libc::EAFNOSUPPORT));
    }

    /// `io_uring` and the keyring calls fail with `EPERM`.
    #[test]
    fn socket_filter_denies_io_uring_and_keyrings() {
        let (baseline, filtered) = baseline_and_filtered(|| {
            // `struct io_uring_params` is 120 bytes; zeroed, it asks for defaults.
            let mut params = [0u8; 120];
            // SAFETY: `params` is a writable `io_uring_params`.
            raw(unsafe { libc::syscall(libc::SYS_io_uring_setup, 1u32, params.as_mut_ptr()) })
        });
        if std::fs::read_to_string("/proc/sys/kernel/io_uring_disabled")
            .is_ok_and(|v| v.trim() == "0")
        {
            assert_eq!(
                baseline,
                Outcome::Ok,
                "io_uring works without the filter here"
            );
        }
        assert_eq!(filtered, Outcome::Errno(libc::EPERM), "io_uring_setup");
        let (_, filtered) = baseline_and_filtered(|| {
            // KEYCTL_GET_KEYRING_ID (0) of KEY_SPEC_USER_KEYRING (-4).
            // SAFETY: plain system call.
            raw(unsafe { libc::syscall(libc::SYS_keyctl, 0, -4i32, 0) })
        });
        assert_eq!(filtered, Outcome::Errno(libc::EPERM), "keyctl");
    }

    /// A system call of the x32 ABI kills the process, as one through
    /// `int 0x80` (i386, whose `socket` could otherwise create a Unix socket
    /// out of the rules' sight) does.
    #[cfg(target_arch = "x86_64")]
    /// A process under the filter cannot reach into another: `pidfd_open`,
    /// `pidfd_getfd`, `ptrace` and `process_vm_*` fail with `EPERM`, so a
    /// compromised slirp4netns cannot take the host-reach broker's listener
    /// from its launcher, whatever slirp4netns's own filter denies (audit
    /// #464).
    #[test]
    fn socket_filter_denies_reaching_into_other_processes() {
        fn vm(write: bool) -> libc::c_long {
            let mut byte = 0u8;
            let source = 7u8;
            let local = libc::iovec {
                iov_base: (&mut byte as *mut u8).cast(),
                iov_len: 1,
            };
            let remote = libc::iovec {
                iov_base: (&source as *const u8).cast_mut().cast(),
                iov_len: 1,
            };
            // SAFETY: both vectors describe bytes on this stack.
            raw(unsafe {
                if write {
                    libc::process_vm_writev(libc::getpid(), &remote, 1, &local, 1, 0)
                } else {
                    libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0)
                }
            } as libc::c_long)
        }
        let calls: [(&str, Op); 5] = [
            ("pidfd_open", || {
                // SAFETY: plain system call.
                raw(unsafe { libc::syscall(libc::SYS_pidfd_open, libc::getppid(), 0) })
            }),
            ("pidfd_getfd", || {
                // SAFETY: plain system call, on no descriptor.
                raw(unsafe { libc::syscall(libc::SYS_pidfd_getfd, -1, 0, 0) })
            }),
            ("ptrace", || {
                // SAFETY: plain system call; this process traces nothing.
                raw(unsafe {
                    libc::syscall(
                        libc::SYS_ptrace,
                        libc::PTRACE_PEEKDATA,
                        libc::getppid(),
                        0,
                        0,
                    )
                })
            }),
            ("process_vm_readv", || vm(false)),
            ("process_vm_writev", || vm(true)),
        ];
        for (name, op) in calls {
            let (baseline, filtered) = baseline_and_filtered(op);
            assert_ne!(
                baseline,
                Outcome::Errno(libc::EPERM),
                "{name} without the filter"
            );
            assert_eq!(filtered, Outcome::Errno(libc::EPERM), "{name}");
        }
    }

    /// Under the filter no process can make a seccomp listener: a filter
    /// with `SECCOMP_FILTER_FLAG_NEW_LISTENER` fails with `EPERM`, so once
    /// the broker's listener is gone no later filter can take over the calls
    /// the socket filter sends there (they fail with `ENOSYS`). A filter
    /// without a listener still installs, as slirp4netns's own does (audit
    /// #464).
    #[test]
    fn socket_filter_refuses_a_listener_of_another_filter() {
        fn install(flags: libc::c_ulong) -> libc::c_long {
            let allow = libc::sock_filter {
                code: (libc::BPF_RET | libc::BPF_K) as u16,
                jt: 0,
                jf: 0,
                k: libc::SECCOMP_RET_ALLOW,
            };
            let program = libc::sock_fprog {
                len: 1,
                filter: (&allow as *const libc::sock_filter).cast_mut(),
            };
            // SAFETY: plain system calls on stack data.
            unsafe {
                libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
                raw(libc::syscall(
                    libc::SYS_seccomp,
                    libc::SECCOMP_SET_MODE_FILTER,
                    flags,
                    &program as *const libc::sock_fprog,
                ))
            }
        }
        let (baseline, filtered) = baseline_and_filtered(|| {
            install(libc::SECCOMP_FILTER_FLAG_NEW_LISTENER as libc::c_ulong)
        });
        assert_eq!(baseline, Outcome::Ok, "a listener without the filter");
        assert_eq!(filtered, Outcome::Errno(libc::EPERM), "a listener under it");
        let (baseline, filtered) = baseline_and_filtered(|| install(0));
        assert_eq!(
            (baseline, filtered),
            (Outcome::Ok, Outcome::Ok),
            "a filter without a listener"
        );
    }

    #[test]
    fn socket_filter_kills_calls_of_other_abis() {
        let (_, filtered) = baseline_and_filtered(|| {
            // SAFETY: plain system call (x32 `socket`).
            raw(unsafe {
                libc::syscall(
                    0x4000_0000 | libc::SYS_socket,
                    libc::AF_UNIX,
                    libc::SOCK_STREAM,
                    0,
                )
            })
        });
        assert_eq!(
            filtered,
            Outcome::Killed(libc::SIGSYS),
            "an x32 system call"
        );
        let (baseline, filtered) = baseline_and_filtered(|| {
            let ret: u64;
            // SAFETY: the i386 `socket` (359) through `int 0x80`; `rbx`,
            // which LLVM reserves, is swapped around the call.
            unsafe {
                std::arch::asm!(
                    "xchg {arg0}, rbx",
                    "int 0x80",
                    "xchg {arg0}, rbx",
                    arg0 = inout(reg) libc::AF_UNIX as u64 => _,
                    inlateout("rax") 359u64 => ret,
                    in("rcx") libc::SOCK_STREAM as u64,
                    in("rdx") 0u64,
                );
            }
            libc::c_long::from(ret as u32 as i32)
        });
        if baseline == Outcome::Ok {
            assert_eq!(
                filtered,
                Outcome::Killed(libc::SIGSYS),
                "an i386 system call"
            );
        } else {
            assert_ne!(
                filtered,
                Outcome::Ok,
                "an i386 system call (no IA-32 emulation here)"
            );
        }
    }

    /// `setsockopt(2)` on a datagram socket of `family`, of `level` and
    /// `option`, to the integer 1.
    fn set_option(family: libc::c_int, level: libc::c_int, option: libc::c_int) -> libc::c_long {
        let one: libc::c_int = 1;
        // SAFETY: plain system calls on stack data.
        raw(unsafe {
            let fd = libc::socket(family, libc::SOCK_DGRAM, 0);
            libc::setsockopt(
                fd,
                level,
                option,
                (&one as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        }
        .into())
    }

    /// The options libslirp sets go through unchanged; a source route, a
    /// bound device, a mark, SCTP's options and every IPv6 option do not
    /// (SEC-464). The IPv6 options are set on an IPv4 socket, the only kind
    /// there is under the filter: the kernel would answer `ENOPROTOOPT`, so
    /// `EPERM` is the filter's.
    #[test]
    fn socket_filter_lets_through_only_the_options_libslirp_sets() {
        let allowed: [(&str, Op); 3] = [
            ("SO_REUSEADDR", || {
                set_option(libc::AF_INET, libc::SOL_SOCKET, libc::SO_REUSEADDR)
            }),
            ("IP_TTL", || {
                set_option(libc::AF_INET, libc::IPPROTO_IP, libc::IP_TTL)
            }),
            ("IP_RECVERR", || {
                set_option(libc::AF_INET, libc::IPPROTO_IP, libc::IP_RECVERR)
            }),
        ];
        for (name, op) in allowed {
            let (baseline, filtered) = baseline_and_filtered(op);
            assert_eq!(filtered, baseline, "{name}: the filter must not change it");
        }
        let refused: [(&str, Op); 7] = [
            ("IP_OPTIONS", || {
                set_option(libc::AF_INET, libc::IPPROTO_IP, libc::IP_OPTIONS)
            }),
            ("SO_BINDTODEVICE", || {
                set_option(libc::AF_INET, libc::SOL_SOCKET, libc::SO_BINDTODEVICE)
            }),
            ("SO_MARK", || {
                set_option(libc::AF_INET, libc::SOL_SOCKET, libc::SO_MARK)
            }),
            ("IPV6_RTHDR", || {
                set_option(libc::AF_INET, libc::IPPROTO_IPV6, libc::IPV6_RTHDR)
            }),
            ("IPV6_V6ONLY", || {
                set_option(libc::AF_INET, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY)
            }),
            ("IPV6_UNICAST_HOPS", || {
                set_option(libc::AF_INET, libc::IPPROTO_IPV6, libc::IPV6_UNICAST_HOPS)
            }),
            ("SOL_SCTP", || set_option(libc::AF_INET, 132, 1)),
        ];
        for (name, op) in refused {
            let (_, filtered) = baseline_and_filtered(op);
            assert_eq!(filtered, Outcome::Errno(libc::EPERM), "{name}");
        }
    }

    /// `socket(2)` creates stream and datagram sockets of the protocols
    /// libslirp asks for only: no raw socket (whose header slirp4netns would
    /// write), no SCTP or MPTCP (which connect through `setsockopt(2)`).
    #[test]
    fn socket_filter_refuses_other_socket_types_and_protocols() {
        let (_, filtered) = baseline_and_filtered(|| {
            // SAFETY: plain system call.
            raw(unsafe { libc::socket(libc::AF_INET, libc::SOCK_RAW, libc::IPPROTO_UDP) }.into())
        });
        assert_eq!(filtered, Outcome::Errno(libc::ESOCKTNOSUPPORT), "SOCK_RAW");
        let (_, filtered) = baseline_and_filtered(|| {
            // SAFETY: plain system call.
            raw(unsafe { libc::socket(libc::AF_INET, libc::SOCK_SEQPACKET, 0) }.into())
        });
        assert_eq!(
            filtered,
            Outcome::Errno(libc::ESOCKTNOSUPPORT),
            "SOCK_SEQPACKET"
        );
        let (_, filtered) = baseline_and_filtered(|| {
            // SAFETY: plain system call (IPPROTO_SCTP).
            raw(unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 132) }.into())
        });
        assert_eq!(filtered, Outcome::Errno(libc::EPROTONOSUPPORT), "SCTP");
        let (_, filtered) = baseline_and_filtered(|| {
            // SAFETY: plain system call (IPPROTO_MPTCP).
            raw(unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 262) }.into())
        });
        assert_eq!(filtered, Outcome::Errno(libc::EPROTONOSUPPORT), "MPTCP");
        let (_, filtered) = baseline_and_filtered(|| {
            // SAFETY: plain system call.
            raw(
                unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMPV6) }
                    .into(),
            )
        });
        assert_eq!(filtered, Outcome::Errno(libc::EPROTONOSUPPORT), "ICMPv6");
        let (baseline, filtered) = baseline_and_filtered(|| {
            // SAFETY: plain system call.
            raw(unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, libc::IPPROTO_TCP) }.into())
        });
        assert_eq!((baseline, filtered), (Outcome::Ok, Outcome::Ok), "TCP");
    }

    /// Without its broker (no listener), a call the filter sends there fails
    /// with `ENOSYS`: closed, not open (audit #464).
    #[test]
    fn socket_filter_fails_closed_without_its_broker() {
        let (baseline, filtered) = baseline_and_filtered(|| {
            let addr = libc::sockaddr_in {
                sin_family: libc::AF_INET as libc::sa_family_t,
                sin_port: 9u16.to_be(),
                sin_addr: libc::in_addr {
                    s_addr: u32::from(std::net::Ipv4Addr::LOCALHOST).to_be(),
                },
                sin_zero: [0; 8],
            };
            // SAFETY: plain system calls on stack data.
            raw(unsafe {
                let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
                libc::connect(
                    fd,
                    (&addr as *const libc::sockaddr_in).cast(),
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                )
            }
            .into())
        });
        assert_eq!(
            baseline,
            Outcome::Ok,
            "a datagram socket connects to the host's loopback"
        );
        assert_eq!(filtered, Outcome::Errno(libc::ENOSYS));
    }

    /// What `program` answers for `data`, as the kernel's classic BPF
    /// interpreter would (`seccomp_run_filters`; the instructions
    /// [`assemble`] emits only).
    fn run_program(program: &[libc::sock_filter], data: &libc::seccomp_data) -> u32 {
        // SAFETY: `seccomp_data` is plain data of 64 bytes.
        let bytes: [u8; 64] = unsafe { std::mem::transmute_copy(data) };
        let mut accumulator = 0u32;
        let mut pc = 0usize;
        loop {
            let insn = program[pc];
            let code = u32::from(insn.code);
            pc += 1;
            if code == libc::BPF_LD | libc::BPF_W | libc::BPF_ABS {
                let at = insn.k as usize;
                accumulator = u32::from_ne_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
            } else if code == libc::BPF_ALU | libc::BPF_AND | libc::BPF_K {
                accumulator &= insn.k;
            } else if code == libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K {
                pc += usize::from(if accumulator == insn.k {
                    insn.jt
                } else {
                    insn.jf
                });
            } else if code == libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K {
                pc += usize::from(if accumulator >= insn.k {
                    insn.jt
                } else {
                    insn.jf
                });
            } else if code == libc::BPF_RET | libc::BPF_K {
                return insn.k;
            } else {
                panic!("instruction {code:#x} is not one `assemble` emits");
            }
        }
    }

    /// The program itself refuses an `AF_INET6` socket with `EAFNOSUPPORT`,
    /// whatever the kernel would answer (a kernel booted without IPv6, as
    /// some test machines are, refuses it on its own) and keeps `AF_INET`
    /// ones (SEC-464: slirp4netns runs without `--enable-ipv6`).
    #[test]
    fn socket_filter_program_refuses_ipv6_on_any_kernel() {
        let filter = SocketFilter::new().expect("socket filter");
        let socket_call = |family: libc::c_int, kind: libc::c_int, protocol: libc::c_int| {
            // SAFETY: `seccomp_data` is plain data; zero is a valid value.
            let mut data: libc::seccomp_data = unsafe { std::mem::zeroed() };
            data.nr = libc::SYS_socket as libc::c_int;
            data.arch = NATIVE_AUDIT_ARCH.expect("a supported architecture");
            data.args[0] = family as u64;
            data.args[1] = kind as u64;
            data.args[2] = protocol as u64;
            run_program(&filter.program, &data)
        };
        for (kind, protocol) in [
            (libc::SOCK_STREAM, 0),
            (libc::SOCK_DGRAM, 0),
            (libc::SOCK_DGRAM, libc::IPPROTO_ICMPV6),
            (libc::SOCK_STREAM | libc::SOCK_NONBLOCK, libc::IPPROTO_TCP),
        ] {
            assert_eq!(
                socket_call(libc::AF_INET6, kind, protocol),
                ret_errno(libc::EAFNOSUPPORT),
                "AF_INET6 type {kind:#x} protocol {protocol}"
            );
            assert_ne!(
                socket_call(libc::AF_INET, kind, protocol),
                ret_errno(libc::EAFNOSUPPORT),
                "AF_INET type {kind:#x} protocol {protocol}"
            );
        }
        assert_eq!(
            socket_call(libc::AF_INET, libc::SOCK_DGRAM, 0),
            libc::SECCOMP_RET_ALLOW
        );
        assert_eq!(
            socket_call(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP),
            libc::SECCOMP_RET_ALLOW
        );
        assert_eq!(
            socket_call(libc::AF_UNIX, libc::SOCK_STREAM, 0),
            ret_errno(libc::EAFNOSUPPORT)
        );
    }

    /// The program assembles, and every label it jumps to is marked.
    #[test]
    fn socket_filter_assembles_for_this_architecture() {
        let filter = SocketFilter::new().expect("socket filter");
        assert!(filter.program.len() > 10);
        let unmarked = assemble(&[Insn::JumpEq(0, Branch::To(Label::Allow), Branch::Next)]);
        assert!(unmarked.is_err(), "a jump to an unmarked label is an error");
    }

    /// Descriptors other than the standard streams and `keep` are marked
    /// close-on-exec; `keep` is cleared.
    #[test]
    fn inherit_only_passes_on_the_kept_descriptors_alone() {
        let (keep_fd, drop_fd) = nix::unistd::pipe().expect("pipe");
        // The kept one close-on-exec, the other not, as a careless library
        // leaves one.
        // SAFETY: plain system calls on descriptors this test owns.
        unsafe {
            libc::fcntl(keep_fd, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(drop_fd, libc::F_SETFD, 0);
        }
        // SAFETY: the child makes system calls only and ends with `_exit`.
        match unsafe { nix::unistd::fork() }.expect("fork") {
            nix::unistd::ForkResult::Child => {
                let flags = |fd| {
                    // SAFETY: plain system call.
                    unsafe { libc::fcntl(fd, libc::F_GETFD) }
                };
                let ok = inherit_only(&[keep_fd], descriptor_limit()).is_ok()
                    && flags(keep_fd) & libc::FD_CLOEXEC == 0
                    && flags(drop_fd) & libc::FD_CLOEXEC != 0
                    && flags(libc::STDERR_FILENO) & libc::FD_CLOEXEC == 0;
                // SAFETY: ends the child.
                unsafe { libc::_exit(if ok { 0 } else { 1 }) };
            }
            nix::unistd::ForkResult::Parent { child } => {
                let status = nix::sys::wait::waitpid(child, None).expect("waitpid");
                let _ = nix::unistd::close(keep_fd);
                let _ = nix::unistd::close(drop_fd);
                assert_eq!(
                    status,
                    nix::sys::wait::WaitStatus::Exited(child, 0),
                    "only the kept descriptor stays inheritable"
                );
            }
        }
    }

    #[test]
    fn libslirp_versions_are_read_from_slirp4netns_version() {
        let output = "slirp4netns version 1.3.8\ncommit: 1326659\nlibslirp: 4.9.8\n\
                      SLIRP_CONFIG_VERSION_MAX: 6\nlibseccomp: 2.5.5\n";
        assert_eq!(reported_libslirp(output), Some("4.9.8"));
        assert_eq!(
            reported_libslirp("slirp4netns version 0.4.3\ncommit: abc\n"),
            None
        );
        assert_eq!(reported_libslirp("libslirp: \n"), None);
        let v = |major, minor, patch| LibslirpVersion {
            major,
            minor,
            patch,
        };
        assert_eq!(LibslirpVersion::parse("4.9.8"), Some(v(4, 9, 8)));
        assert_eq!(LibslirpVersion::parse("4.3.1-12-gabcdef"), Some(v(4, 3, 1)));
        assert_eq!(LibslirpVersion::parse("4.10.0"), Some(v(4, 10, 0)));
        for unreadable in ["", "4.6", "v4.6.0", "4.x.0", "four", "4.6.x"] {
            assert_eq!(LibslirpVersion::parse(unreadable), None, "{unreadable:?}");
        }
        assert!(v(4, 10, 0) > v(4, 9, 8), "versions compare numerically");
    }

    fn version_output(libslirp: &str) -> String {
        format!("slirp4netns version 1.3.8\nlibslirp: {libslirp}\n")
    }

    /// Below the floor, or unreported, is refused; at or above it runs.
    #[test]
    fn libslirp_below_the_floor_is_refused() {
        let program = Path::new("/usr/bin/slirp4netns");
        let none = &HostSlirpPolicy::default;
        for old in ["4.5.0", "4.4.0", "4.1.0", "3.9.9"] {
            let err = check_libslirp(program, &version_output(old), none)
                .expect_err(&format!("libslirp {old} is below the floor"))
                .to_string();
            assert!(err.contains("refusing"), "{err}");
            assert!(err.contains(old) && err.contains("4.6.0"), "{err}");
            assert!(err.contains("CVE-2021-3592") && err.contains(HOST_SLIRP4NETNS_POLICY_PATH));
        }
        let err = check_libslirp(program, "slirp4netns version 0.4.3\n", none)
            .expect_err("an unreported libslirp is refused")
            .to_string();
        assert!(err.contains("does not report its libslirp"), "{err}");
        check_libslirp(program, &version_output("4.6.0-dirty"), none)
            .expect("a 4.6.0 build from a dirty tree is 4.6.0");
        check_libslirp(program, &version_output("4.6"), none)
            .expect_err("an unreadable version is refused");
        for current in ["4.6.0", "4.7.0", "4.9.1", "4.9.8", "4.10.0", "5.0.0"] {
            check_libslirp(program, &version_output(current), none)
                .unwrap_or_else(|e| panic!("libslirp {current} runs: {e}"));
        }
    }

    /// The host's policy accepts exactly the versions it names.
    #[test]
    fn host_policy_accepts_exactly_the_versions_it_names() {
        let program = Path::new("/usr/bin/slirp4netns");
        let policy = HostSlirpPolicy {
            accepted: vec!["4.4.0".to_string()],
            source: Some(PathBuf::from("/etc/agent-harbor/slirp4netns.toml")),
        };
        let load = &|| policy.clone();
        check_libslirp(program, &version_output("4.4.0"), load).expect("accepted");
        check_libslirp(program, &version_output("4.4.1"), load).expect_err("not named");
        check_libslirp(program, "slirp4netns version 0.4.3\n", load).expect_err("unreported");
        // Read only for a libslirp below the floor.
        let unread = &|| -> HostSlirpPolicy { panic!("the policy is read only when needed") };
        check_libslirp(program, &version_output("4.9.8"), unread).expect("current");
    }

    /// A directory that only `owner` can write, holding the policy `text`.
    fn policy_dir(text: &str) -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.path().join("slirp4netns.toml");
        std::fs::write(&path, text).expect("policy file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        (dir, path)
    }

    /// The policy file is honoured only when its owner alone can write it
    /// and its directory, it is a regular file reached without a symlink, and
    /// it parses with the known key only.
    #[test]
    fn host_policy_file_is_honoured_only_when_trusted() {
        use std::os::unix::fs::PermissionsExt as _;
        let me = nix::unistd::geteuid().as_raw();
        let accepting = "accept-libslirp-versions = [\"4.4.0\"]\n";

        let (_dir, path) = policy_dir(accepting);
        let policy = HostSlirpPolicy::load(&path, me);
        assert!(
            policy.accepts("4.4.0") && !policy.accepts("4.4.1"),
            "{policy:?}"
        );
        assert_eq!(policy.source.as_deref(), Some(path.as_path()));

        assert_eq!(
            HostSlirpPolicy::load(&path.with_file_name("missing.toml"), me),
            HostSlirpPolicy::default()
        );
        assert!(
            !HostSlirpPolicy::load(&path, me.wrapping_add(1)).accepts("4.4.0"),
            "owner"
        );

        for mode in [0o664, 0o646] {
            let (_dir, path) = policy_dir(accepting);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(
                !HostSlirpPolicy::load(&path, me).accepts("4.4.0"),
                "file mode {mode:o}"
            );
        }
        let (dir, path) = policy_dir(accepting);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(
            !HostSlirpPolicy::load(&path, me).accepts("4.4.0"),
            "group-writable directory"
        );

        let (dir, target) = policy_dir(accepting);
        let link = dir.path().join("link.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(
            !HostSlirpPolicy::load(&link, me).accepts("4.4.0"),
            "a symlink"
        );

        for text in [
            "accept-libslirp-versions = \"4.4.0\"\n",
            "accept-libslirp-version = [\"4.4.0\"]\n",
            "accept-libslirp-versions = [\"4.4.0\"]\nallow-anything = true\n",
            "not toml",
        ] {
            let (_dir, path) = policy_dir(text);
            assert!(
                !HostSlirpPolicy::load(&path, me).accepts("4.4.0"),
                "{text:?}"
            );
        }
        assert_eq!(
            HOST_SLIRP4NETNS_POLICY_PATH,
            "/etc/agent-harbor/slirp4netns.toml"
        );
    }

    /// A probe that does not finish in time is stopped and refused; one that
    /// fails is refused; one that succeeds returns its output.
    #[test]
    fn probes_are_bounded_in_time() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hang = dir.path().join("hang");
        ah_test_process_tree::write_executable(&hang, "#!/bin/sh\nexec sleep 30\n").unwrap();
        let started = std::time::Instant::now();
        let err = probe_output(&hang, "--version", Duration::from_millis(300))
            .expect_err("a probe that hangs is refused")
            .to_string();
        assert!(
            err.contains("did not finish") && err.contains("refusing"),
            "{err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "it is stopped at the deadline"
        );

        let fail = dir.path().join("fail");
        ah_test_process_tree::write_executable(&fail, "#!/bin/sh\necho no >&2\nexit 3\n").unwrap();
        probe_output(&fail, "--help", PROBE_TIMEOUT).expect_err("a failing probe is refused");

        let ok = dir.path().join("ok");
        ah_test_process_tree::write_executable(&ok, "#!/bin/sh\necho \"libslirp: 4.9.8\"\n")
            .unwrap();
        let printed = probe_output(&ok, "--version", PROBE_TIMEOUT).expect("probe output");
        assert_eq!(reported_libslirp(&printed), Some("4.9.8"));
    }
}
