// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore aarch svc getregset setregset prstatus regset iovec execve
// cspell:ignore execveat openat waitpid errno seize toctou passthrough addfd

//! SBI-A5c-2 — aarch64 external USER_NOTIF notifier for the hybrid backstop.
//!
//! This is the aarch64 sibling of [`crate::notifier`] (the x86_64 reference).
//! The mechanism is byte-for-byte the same SHAPE — receive the seccomp listener
//! fd the injected shim exports (via `SCM_RIGHTS`) during `arm_backstop`, then
//! loop servicing `SECCOMP_IOCTL_NOTIF_RECV`; on each notification validate the
//! id (`SECCOMP_IOCTL_NOTIF_ID_VALID`, TOCTOU) and apply the SAME policy the
//! in-tracee hooks use, rewriting the blocked syscall via a brief
//! `PTRACE_SEIZE`. Only the ARCH-SPECIFIC pieces differ from x86_64:
//!
//!   * **registers** go through `PTRACE_GETREGSET`/`PTRACE_SETREGSET` with the
//!     `NT_PRSTATUS` regset (`PTRACE_GETREGS`/`SETREGS` are x86-only). The
//!     aarch64 `user_regs_struct` is `{ regs: [u64;31], sp, pc, pstate }`; the
//!     syscall nr lives in `regs[8]` (`x8`), args in `regs[0..6]`, the program
//!     counter in `pc`, the stack pointer in `sp`.
//!   * **the allowlisted gadget** is an `svc #0; ret` (`01 00 00 d4  c0 03 5f
//!     d6`) inside the shim `.text` — the aarch64 analogue of the x86_64
//!     `syscall; ret` (`0f 05 c3`). The shim's `ah_h3_untraced_syscall` ends in
//!     exactly `svc #0; ret`, so this is always present.
//!   * **syscall numbers** are the aarch64 (asm-generic) values.
//!
//! Everything else — the `SCM_RIGHTS` receive, the ioctl encodings, the
//! `seccomp_notif` layout, the allowlist SSZ RPC + Route command render, the
//! `/proc/<pid>/mem` reads/writes, and the F2 `openat` ADDFD redirect — is
//! arch-agnostic and is ported verbatim from the x86_64 notifier.
//!
//! aarch64-linux only.

#![cfg(all(target_os = "linux", target_arch = "aarch64"))]
#![allow(clippy::disallowed_methods)]

use std::ffi::c_void;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// `_IOC(dir, type, nr, size)` classic ioctl encoding (asm-generic).
const fn ioc(dir: u32, typ: u32, nr: u32, size: u32) -> u64 {
    (((dir) << 30) | ((size) << 16) | ((typ) << 8) | (nr)) as u64
}
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

/// `SECCOMP_IOCTL_NOTIF_RECV = _IOWR('!', 0, struct seccomp_notif)`.
fn ioctl_notif_recv() -> u64 {
    ioc(
        IOC_READ | IOC_WRITE,
        b'!' as u32,
        0,
        std::mem::size_of::<libc::seccomp_notif>() as u32,
    )
}
/// `SECCOMP_IOCTL_NOTIF_SEND = _IOWR('!', 1, struct seccomp_notif_resp)`.
fn ioctl_notif_send() -> u64 {
    ioc(
        IOC_READ | IOC_WRITE,
        b'!' as u32,
        1,
        std::mem::size_of::<libc::seccomp_notif_resp>() as u32,
    )
}
/// `SECCOMP_IOCTL_NOTIF_ID_VALID = _IOW('!', 2, __u64)`.
fn ioctl_notif_id_valid() -> u64 {
    ioc(IOC_WRITE, b'!' as u32, 2, std::mem::size_of::<u64>() as u32)
}
/// `SECCOMP_IOCTL_NOTIF_ADDFD = _IOW('!', 3, struct seccomp_notif_addfd)`.
fn ioctl_notif_addfd() -> u64 {
    ioc(
        IOC_WRITE,
        b'!' as u32,
        3,
        std::mem::size_of::<libc::seccomp_notif_addfd>() as u32,
    )
}

/// Inject `srcfd` (a notifier-held fd) into the tracee AND complete the
/// notification, returning that fd number as the syscall result — atomic, via
/// `SECCOMP_ADDFD_FLAG_SEND` (Linux ≥5.14). This is how F2 redirects a missed
/// `openat`: the notifier opens the REDIRECT target itself and hands the fd to
/// the tracee so its subsequent write/close on that fd land on the redirect.
fn addfd_send(listener_fd: RawFd, id: u64, srcfd: RawFd) -> io::Result<()> {
    let addfd = libc::seccomp_notif_addfd {
        id,
        flags: libc::SECCOMP_ADDFD_FLAG_SEND as u32,
        srcfd: srcfd as u32,
        newfd: 0,
        newfd_flags: 0,
    };
    let rc = unsafe {
        libc::ioctl(
            listener_fd,
            ioctl_notif_addfd() as _,
            std::ptr::addr_of!(addfd),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Response flag: let the kernel actually run the notified syscall (Linux ≥5.5).
const SECCOMP_USER_NOTIF_FLAG_CONTINUE: u32 = 1;

/// TOCTOU guard: confirm the notification `id` still names a LIVE, blocked
/// syscall before we act on / trust the tracee memory it points at. If the
/// notified thread was killed (or the id was already answered / recycled) the
/// ioctl fails, and we must NOT touch the (now-stale) pid/regs. Returns `true`
/// iff the id is still valid.
fn notif_id_is_valid(listener_fd: RawFd, id: u64) -> bool {
    let rc = unsafe {
        libc::ioctl(
            listener_fd,
            ioctl_notif_id_valid() as _,
            std::ptr::addr_of!(id),
        )
    };
    rc == 0
}

/// A single observed notification: the notified syscall number and the source
/// pid the kernel attributed it to.
#[derive(Debug, Clone, Copy)]
pub struct ObservedNotification {
    /// The notified syscall number (e.g. 221 = `execve`, 281 = `execveat`).
    pub nr: i32,
    /// The kernel-reported source pid of the trapped thread.
    pub pid: u32,
    /// The notification id (used to respond / validate).
    pub id: u64,
}

/// Bind an AF_UNIX listener at `path`, returning the listener. The injected
/// shim connects here to hand over the seccomp listener fd via `SCM_RIGHTS`.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    let _ = std::fs::remove_file(path);
    UnixListener::bind(path)
}

/// Accept the shim's handoff connection within `deadline` (bounded so a failed
/// arm — where the shim never connects — does not wedge the caller forever),
/// then receive the seccomp listener fd via `SCM_RIGHTS`.
fn accept_with_deadline(
    listener: &UnixListener,
    deadline: std::time::Duration,
) -> io::Result<OwnedFd> {
    listener.set_nonblocking(true)?;
    let until = std::time::Instant::now() + deadline;
    let stream = loop {
        match listener.accept() {
            Ok((s, _)) => break s,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= until {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "notifier: no SCM_RIGHTS handoff within deadline",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    };
    // Received a connection; recvmsg wants a blocking fd for the one-shot read.
    stream.set_nonblocking(false)?;
    recv_scm_rights_fd(&stream)
}

/// Accept one connection from the shim and receive the seccomp listener fd it
/// sends via `SCM_RIGHTS` (one accompanying data byte). Returns the received fd.
pub fn receive_listener_fd(listener: &UnixListener) -> io::Result<OwnedFd> {
    let (stream, _addr) = listener.accept()?;
    recv_scm_rights_fd(&stream)
}

/// Receive a single `SCM_RIGHTS` fd (with one accompanying data byte) from an
/// already-accepted stream.
fn recv_scm_rights_fd(stream: &std::os::unix::net::UnixStream) -> io::Result<OwnedFd> {
    let sock_fd = {
        use std::os::fd::AsRawFd;
        stream.as_raw_fd()
    };

    let mut data = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // Control buffer for one fd: CMSG_SPACE(sizeof(int)).
    let mut cbuf = [0u8; 64];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cbuf.as_mut_ptr().cast();
    msg.msg_controllen = cbuf.len() as _;

    let n = unsafe { libc::recvmsg(sock_fd, &mut msg, 0) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }

    // Walk the control messages for SCM_RIGHTS.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let fd_ptr = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                let fd = std::ptr::read_unaligned(fd_ptr);
                return Ok(OwnedFd::from_raw_fd(fd));
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "no SCM_RIGHTS fd in the notifier handoff message",
    ))
}

/// Block on the listener fd until one notification arrives, `RECV` it, and
/// return the observed `(nr, pid, id)`. Does NOT respond — call
/// [`respond_continue`] to release the trapped thread.
pub fn recv_one(listener_fd: RawFd) -> io::Result<ObservedNotification> {
    let mut notif: libc::seccomp_notif = unsafe { std::mem::zeroed() };
    // NOTIF_RECV blocks until a notification is available.
    let rc = unsafe {
        libc::ioctl(
            listener_fd,
            ioctl_notif_recv() as _,
            std::ptr::addr_of_mut!(notif),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ObservedNotification {
        nr: notif.data.nr,
        pid: notif.pid,
        id: notif.id,
    })
}

/// Respond to a notification with `CONTINUE` — the kernel runs the notified
/// syscall using the trapped thread's CURRENT registers. When we have first
/// ptrace-rewritten those registers (F3 exec rewrite / F2 openat redirect), the
/// CONTINUE'd syscall picks up the rewrite; when we have not, it runs unchanged.
pub fn respond_continue(listener_fd: RawFd, id: u64) -> io::Result<()> {
    let resp = libc::seccomp_notif_resp {
        id,
        val: 0,
        error: 0,
        flags: SECCOMP_USER_NOTIF_FLAG_CONTINUE,
    };
    let rc = unsafe {
        libc::ioctl(
            listener_fd,
            ioctl_notif_send() as _,
            std::ptr::addr_of!(resp),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Respond to a notification by CANCELLING the notified syscall — it returns 0
/// WITHOUT running. Used after the F3 rewrite has redirected the thread's `pc`
/// to an allowlisted gadget: the original (blocked) execve must not run at its
/// old PC; the thread instead resumes at the gadget and runs the rewritten exec.
fn respond_cancel(listener_fd: RawFd, id: u64) -> io::Result<()> {
    let resp = libc::seccomp_notif_resp {
        id,
        val: 0,
        error: 0,
        flags: 0,
    };
    let rc = unsafe {
        libc::ioctl(
            listener_fd,
            ioctl_notif_send() as _,
            std::ptr::addr_of!(resp),
        )
    };
    if rc < 0 {
        let e = io::Error::last_os_error();
        // ENOENT = the notification was already resolved (the tracee resumed and
        // the syscall we redirected via ptrace already ran with the rewritten
        // registers). That is the SUCCESS case for the gadget path, not a
        // failure — the kernel released the notify when we detached the
        // ptrace-stop into the resumed (register-rewritten) syscall.
        if e.raw_os_error() == Some(libc::ENOENT) {
            return Ok(());
        }
        return Err(e);
    }
    Ok(())
}

// ===========================================================================
// SBI-F3 — missed-exec notifier (the rare kernel-boundary backstop for exec).
//
// The PRIMARY interception is the in-tracee body-patch of the (unique) execve
// stub (SBI-A5a). The scan reliably hits it, so on the common path the notif
// NEVER fires. This notifier exists for version-drift robustness — a scan miss
// (inlined/LTO'd/second execve site) whose exec would otherwise run
// un-rerouted. On such a missed exec the notifier does the allowlist check and,
// when the command must route, REWRITES the exec via a brief PTRACE_SEIZE
// (rewrite argv + redirect `pc` to an allowlisted gadget so the rewritten exec
// runs un-filtered — see `rewrite_exec_via_ptrace`); a non-routable miss runs
// unchanged (CONTINUE). Never a silent leak of a routable command.
// ===========================================================================

/// aarch64 `execve` / `execveat` syscall numbers (asm-generic).
const NR_EXECVE: i32 = 221;
const NR_EXECVEAT: i32 = 281;
/// aarch64 H5 non-exec set the backstop routes to USER_NOTIF (F2).
const NR_OPENAT: i32 = 56;
const NR_WRITE: i32 = 64;
const NR_CLOSE: i32 = 57;
const NR_CONNECT: i32 = 203;

/// Counters the launcher reads back after the agent exits.
#[derive(Debug, Default)]
struct NotifierCounters {
    observed: AtomicU64,
    routed: AtomicU64,
}

/// Snapshot of what the notifier serviced (returned by the join handle).
#[derive(Debug, Clone, Copy, Default)]
pub struct NotifierStats {
    /// Missed exec/non-exec syscalls the notifier observed at the kernel
    /// boundary (F3 exec + F2 non-exec).
    pub observed: u64,
    /// Missed syscalls the notifier REWROTE / redirected (allowlist-routed exec
    /// or prefix-redirected openat).
    pub routed: u64,
    /// The agent's exit code, reaped by the notifier when it OWNED the wait
    /// (`agent_pid` is a waitable child). `None` when the notifier did not reap
    /// it (no missed syscall arose / not a direct child) — the caller then waits
    /// itself. See [`spawn_missed_exec_notifier`].
    pub exit_code: Option<i32>,
}

/// The shim's allowlisted `.text` bounds `[start, end)`. Shared so the caller
/// can publish them (from the `arm_backstop` outcome) AFTER the notifier thread
/// is already spawned. The notifier needs an ALLOWLISTED `svc` gadget PC to run
/// a rewritten exec un-filtered: a USER_NOTIF `CONTINUE` re-issues the syscall
/// at the ORIGINAL (out-of-range) PC, which just re-notifies forever, so F3
/// instead redirects `pc` to a `svc #0; ret` inside this allowlisted range.
#[derive(Debug, Default)]
pub struct ShimTextBounds {
    start: AtomicU64,
    end: AtomicU64,
}

impl ShimTextBounds {
    fn get(&self) -> Option<(u64, u64)> {
        let s = self.start.load(Ordering::Relaxed);
        let e = self.end.load(Ordering::Relaxed);
        if s != 0 && e > s { Some((s, e)) } else { None }
    }
    /// Publish the shim `.text` bounds discovered by `arm_backstop`.
    pub fn set(&self, start: u64, end: u64) {
        self.start.store(start, Ordering::Relaxed);
        self.end.store(end, Ordering::Relaxed);
    }
}

/// Handle to the background missed-exec notifier thread.
pub struct MissedExecNotifier {
    handle: std::thread::JoinHandle<()>,
    counters: Arc<NotifierCounters>,
    shim_text: Arc<ShimTextBounds>,
    exit_code: Arc<std::sync::atomic::AtomicI64>,
}

impl MissedExecNotifier {
    /// Publish the shim's allowlisted `.text` bounds (from the `arm_backstop`
    /// outcome) so the F3 exec rewrite can find an `svc` gadget to run the
    /// rewritten exec un-filtered. Call this right after a successful arm.
    pub fn set_shim_text(&self, start: u64, end: u64) {
        self.shim_text.set(start, end);
    }

    /// Join the notifier thread (it exits when the listener fd goes dead — i.e.
    /// the traced agent has exited) and return what it serviced.
    #[must_use]
    pub fn join(self) -> NotifierStats {
        let _ = self.handle.join();
        let raw_exit = self.exit_code.load(Ordering::Relaxed);
        NotifierStats {
            observed: self.counters.observed.load(Ordering::Relaxed),
            routed: self.counters.routed.load(Ordering::Relaxed),
            exit_code: (raw_exit != i64::MIN).then_some(raw_exit as i32),
        }
    }
}

/// Spawn the missed-exec notifier: receive the seccomp listener fd the shim
/// exports (via `SCM_RIGHTS`) during `arm_backstop`, then loop servicing
/// notifications until the agent (`agent_pid`) exits and the listener fd dies.
///
/// For each notified exec: render the command from the tracee's live syscall
/// args, run the SAME `AllowlistMatchConsume` RPC the in-tracee policy and the
/// supervisor use, and act on the decision (see [`service_missed_exec`]).
///
/// The notifier's F2/F3 rewrites `PTRACE_SEIZE` + `waitpid` the notified thread.
/// If ANOTHER thread also `waitpid`s `agent_pid`, the two waits race for the
/// notifier's transient ptrace-stops and can wedge the tracee in a `t` state.
/// The convenience wrapper spawns with `reap_exit = true`.
#[must_use]
pub fn spawn_missed_exec_notifier(listener: UnixListener, agent_pid: i32) -> MissedExecNotifier {
    spawn_missed_exec_notifier_ex(listener, agent_pid, true)
}

/// Like [`spawn_missed_exec_notifier`] but `reap_exit` chooses who waits for the
/// agent:
///   * `true`  — the notifier OWNS the wait: after its RECV loop ends (agent
///     exit → listener fd dead) it `waitpid`s `agent_pid` and reports the code in
///     [`NotifierStats::exit_code`]. The caller must NOT `waitpid(agent_pid)`
///     itself (that would race the notifier's ptrace stops). Used by the F2/F3
///     ptrace-rewrite tests, where the notifier does multiple SEIZE cycles.
///   * `false` — the CALLER owns the wait (e.g. the launcher waits on a bwrap
///     monitor pid distinct from `agent_pid`). The notifier does not reap;
///     `exit_code` stays `None`. Safe when misses (hence SEIZEs) are rare.
/// Decode a `waitpid` status into the [`NotifierStats::exit_code`] convention:
/// a clean exit gives the exit code; a signal-kill gives `128 + signo`; anything
/// else is `i64::MIN` (reported as `None`).
fn exit_code_from_status(status: libc::c_int) -> i64 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status) as i64
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status) as i64
    } else {
        i64::MIN
    }
}

#[must_use]
pub fn spawn_missed_exec_notifier_ex(
    listener: UnixListener,
    agent_pid: i32,
    reap_exit: bool,
) -> MissedExecNotifier {
    let counters = Arc::new(NotifierCounters::default());
    let counters_thread = Arc::clone(&counters);
    let shim_text = Arc::new(ShimTextBounds::default());
    let shim_text_thread = Arc::clone(&shim_text);
    let exit_code = Arc::new(std::sync::atomic::AtomicI64::new(i64::MIN));
    let exit_code_thread = Arc::clone(&exit_code);
    let handle = std::thread::spawn(move || {
        // 1. Receive the exported seccomp listener fd from the shim. The handoff
        //    happens synchronously during `arm_backstop` (ms after this thread
        //    starts), so bound the accept: if arming FAILED the shim never
        //    connects, and a blocking `accept` would wedge the launcher's
        //    `join()` at agent-exit. Poll with a deadline instead.
        let listener_fd = match accept_with_deadline(&listener, std::time::Duration::from_secs(30))
        {
            Ok(fd) => fd,
            Err(e) => {
                tracing::error!(
                    error = %e,
                    "static-hybrid notifier: SCM_RIGHTS handoff not received (arm may have \
                     failed / no missed-exec route) — notifier idle"
                );
                return;
            }
        };
        let raw = listener_fd.as_raw_fd();
        tracing::debug!(
            fd = raw,
            "static-hybrid notifier: received seccomp listener fd"
        );

        // 2. Service missed syscalls until the agent exits. We POLL the listener
        //    fd with a short timeout rather than a plain blocking NOTIF_RECV,
        //    because on this aarch64 kernel (6.8) a blocked RECV is NOT woken when
        //    the SOLE tracee becomes an UNREAPED ZOMBIE: the zombie still pins the
        //    seccomp filter, and — with `reap_exit` — the notifier OWNS that reap,
        //    so a bare blocking RECV would DEADLOCK (RECV waits for filter release
        //    → filter release waits for reap → reap runs only after the loop).
        //    Between polls we WNOHANG-reap the agent; reaping the zombie releases
        //    the filter and ends the loop. Dispatch by nr: exec → F3 rewrite; the
        //    H5 non-exec set → F2 policy; anything else → CONTINUE (shouldn't
        //    happen given the filter, but fail-open safely).
        let mut reaped = false;
        loop {
            let mut pfd = libc::pollfd {
                fd: raw,
                events: libc::POLLIN,
                revents: 0,
            };
            let pr = unsafe { libc::poll(&mut pfd, 1, 50) };
            if pr < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                tracing::debug!(error = %e, "static-hybrid notifier: poll ended");
                break;
            }
            if pr > 0 && (pfd.revents & libc::POLLIN) != 0 {
                match recv_one_exec(raw) {
                    Ok(obs) => {
                        counters_thread.observed.fetch_add(1, Ordering::Relaxed);
                        let routed = if obs.nr == NR_EXECVE || obs.nr == NR_EXECVEAT {
                            service_missed_exec(raw, agent_pid, &shim_text_thread, &obs.into())
                        } else {
                            service_missed_nonexec(raw, agent_pid, &obs)
                        };
                        if routed {
                            counters_thread.routed.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Err(e) => {
                        tracing::debug!(error = %e, "static-hybrid notifier: RECV ended (agent exit)");
                        break;
                    }
                }
                continue;
            }
            if pr > 0 && (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                // Filter defunct / listener closed → the agent is gone.
                break;
            }
            // Timeout (pr == 0): no notification pending. Check whether the agent
            // has exited. When we own the reap, WNOHANG-reap it (this also releases
            // the seccomp filter a zombie would otherwise pin); otherwise probe
            // liveness so the loop can still end.
            if reap_exit {
                let mut status: libc::c_int = 0;
                let rc =
                    unsafe { libc::waitpid(agent_pid, &mut status, libc::WNOHANG | libc::__WALL) };
                if rc == agent_pid {
                    exit_code_thread.store(exit_code_from_status(status), Ordering::Relaxed);
                    reaped = true;
                    break;
                }
            } else if unsafe { libc::kill(agent_pid, 0) } != 0 {
                break;
            }
        }

        // 3. If we OWN the wait but the loop ended via a RECV/POLLHUP path (not the
        //    WNOHANG branch above), reap the agent now. The caller must NOT also
        //    waitpid it. `__WALL` reaps a SEIZE'd or plain child.
        if reap_exit && !reaped {
            let mut status: libc::c_int = 0;
            let rc = unsafe { libc::waitpid(agent_pid, &mut status, libc::__WALL) };
            if rc == agent_pid {
                exit_code_thread.store(exit_code_from_status(status), Ordering::Relaxed);
            }
        }
    });
    MissedExecNotifier {
        handle,
        counters,
        shim_text,
        exit_code,
    }
}

/// A single observed notification WITH the trapped syscall's args (path/argv/
/// envp pointers in the tracee's address space). Extends [`ObservedNotification`]
/// used by the SBI-A5b proof.
#[derive(Debug, Clone, Copy)]
pub struct ObservedExec {
    /// Notified syscall nr (221 execve / 281 execveat).
    pub nr: i32,
    /// Kernel-attributed source pid of the trapped thread.
    pub pid: u32,
    /// Notification id (used to respond).
    pub id: u64,
    /// The six syscall args as the kernel captured them (tracee addresses).
    pub args: [u64; 6],
}

/// Like [`recv_one`] but also returns the trapped syscall's args, needed to
/// recover the exec's PATHNAME + argv for the allowlist decision.
pub fn recv_one_exec(listener_fd: RawFd) -> io::Result<ObservedExec> {
    let mut notif: libc::seccomp_notif = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::ioctl(
            listener_fd,
            ioctl_notif_recv() as _,
            std::ptr::addr_of_mut!(notif),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ObservedExec {
        nr: notif.data.nr,
        pid: notif.pid,
        id: notif.id,
        args: notif.data.args,
    })
}

/// Service one missed exec. Returns `true` iff the allowlist matched (the
/// command must route).
///
/// PRIMARY-PATH GUARANTEE: this is only reached for a scan MISS; the agent's
/// tool exec is caught in-process by the patched execve stub and never lands
/// here. For a miss:
///   * NOT routable → respond `CONTINUE` (the exec runs unchanged — correct);
///   * routable → REWRITE the exec via a brief PTRACE_SEIZE
///     ([`rewrite_exec_via_ptrace`]): stage the Route argv, point the execve args
///     at it, redirect `pc` to an allowlisted `svc` gadget so the rewritten exec
///     runs un-filtered, and CANCEL the original notified execve. On a ptrace
///     failure we LOG LOUDLY + CONTINUE the original (never a silent leak of a
///     routable command). The load-bearing routing is the in-process patch; this
///     branch essentially never fires.
fn service_missed_exec(
    listener_fd: RawFd,
    agent_pid: i32,
    shim_text: &ShimTextBounds,
    obs: &ObservedExecCompat,
) -> bool {
    let ObservedExecCompat {
        nr,
        pid: _,
        id,
        args,
    } = *obs;
    if nr != NR_EXECVE && nr != NR_EXECVEAT {
        // Only exec is routed to USER_NOTIF; anything else is a misconfiguration.
        let _ = respond_continue(listener_fd, id);
        return false;
    }

    // Recover the exec PATHNAME + argv from the tracee's memory. For execve the
    // args are (path, argv, envp); for execveat they are (dirfd, path, argv,
    // envp, flags) — mirror the in-tracee A5a policy's arg selection.
    let (path_ptr, argv_ptr, envp_ptr) = if nr == NR_EXECVEAT {
        (args[1], args[2], args[3])
    } else {
        (args[0], args[1], args[2])
    };

    // TOCTOU: the pid/args in `obs` are only trustworthy while the notif id is
    // still valid (the thread still blocked). Re-check right before we read the
    // decision AND again before the register rewrite (below).
    if !notif_id_is_valid(listener_fd, id) {
        return false;
    }

    let decision = decide_missed_exec(agent_pid, path_ptr, argv_ptr, envp_ptr);
    match decision {
        MissedExecDecision::Local => {
            let _ = respond_continue(listener_fd, id);
            false
        }
        MissedExecDecision::Route { cmd, route_argv } => {
            // SBI-F3: perform the exec REWRITE via a brief PTRACE_SEIZE of the
            // trapped thread. We SEIZE+INTERRUPT the notified pid, write the
            // Route argv (`ah agent record --passthrough … -- <orig>`) into a
            // scratch region below the thread's SP, point the execve args at it,
            // and REDIRECT `pc` to an allowlisted `svc` gadget in the shim
            // `.text` so the rewritten execve runs UN-FILTERED (a plain CONTINUE
            // would re-issue execve at the original out-of-range PC and re-notify
            // forever). On any ptrace failure we FAIL LOUD + CONTINUE the original
            // (never silently drop a routable command).
            let pid = obs.pid as i32;
            match rewrite_exec_via_ptrace(pid, listener_fd, id, shim_text, &route_argv, envp_ptr) {
                Ok(()) => {
                    tracing::info!(
                        agent_pid,
                        pid,
                        cmd = %cmd,
                        "static-hybrid notifier: F3 REWROTE missed exec → route via ptrace"
                    );
                    true
                }
                Err(e) => {
                    tracing::error!(
                        agent_pid,
                        pid,
                        cmd = %cmd,
                        route_argv = ?route_argv,
                        error = %e,
                        "static-hybrid notifier: MISSED exec is ROUTABLE but the ptrace rewrite \
                         FAILED — running the original un-rerouted (the in-process body-patch is \
                         the primary route; investigate the unpatched syscall site)"
                    );
                    // The rewrite path may have already consumed the notif id via
                    // a NOTIF_SEND; only CONTINUE if it is still outstanding.
                    if notif_id_is_valid(listener_fd, id) {
                        let _ = respond_continue(listener_fd, id);
                    }
                    true
                }
            }
        }
    }
}

/// Service one missed NON-exec syscall (F2 + SBI-FU1). The H5 policy at the
/// kernel boundary. Unlike exec, a non-exec `CONTINUE` does NOT loop (the kernel
/// runs the notified syscall once and returns past it), but a `CONTINUE` uses the
/// ORIGINAL latched register args — ptrace *register* rewrites are ignored,
/// while ptrace *memory* rewrites ARE honoured (the syscall re-reads user memory
/// when the kernel actually runs it). SBI-FU1 exploits exactly that split:
///   * `openat` under `AH_H5_FS_INTERPOSE_PREFIX` with WRITE intent → the
///     notifier OPENS the redirect target itself and injects that fd into the
///     tracee via `SECCOMP_IOCTL_NOTIF_ADDFD` (`FLAG_SEND`), completing the
///     notification with the injected fd as the openat result. The tracee's
///     subsequent write/close on that fd then land on the redirect target
///     (`routed=true`). Falls back to CONTINUE if ADDFD is unavailable.
///   * **`connect` (SBI-FU1 REWRITE)** to an `AF_INET` destination matching an
///     `AH_H5_CONNECT_REDIRECT` (`FROMIP:PORT=TOIP:PORT`) rule → the notifier
///     rewrites the tracee's `sockaddr_in` IN PLACE (a MEMORY write, honoured by
///     CONTINUE) to the local MITM address, then CONTINUEs so the tracee's own
///     `connect` re-issues to the rewritten destination. A non-matching /
///     non-`AF_INET` destination passes through (CONTINUE unchanged).
///   * **`write` (SBI-FU1 REDIRECT)** whose fd resolves (via `/proc/<pid>/fd`)
///     to a path under `AH_H5_FS_INTERPOSE_PREFIX` → the notifier reads the
///     bytes from the tracee and forwards them to the filesystem redirect target
///     (the same `AH_H5_FS_INTERPOSE_REDIR` base F2 uses), then answers the
///     notification with a SYNTHETIC SUCCESS (the original `write` never runs, so
///     the bytes never touch the original path). A write to any other fd passes
///     through (CONTINUE unchanged).
///   * `close`, read-only / non-prefix `openat` → CONTINUE unchanged (OBSERVE).
///
/// Coverage note: the `write` redirect routes to the FILESYSTEM redirect target
/// (a path rewrite, matching F2's model in this suite), NOT the AgentHarborFS SSZ
/// socket sink — the in-`.text` H5 body-patch remains the full-fidelity
/// socket-forwarding route. This guarantees a miss is always caught + serviced
/// (never silently dropped or leaked to the host).
fn service_missed_nonexec(listener_fd: RawFd, agent_pid: i32, obs: &ObservedExec) -> bool {
    if !notif_id_is_valid(listener_fd, obs.id) {
        return false;
    }
    let pid = obs.pid as i32;

    // F2 openat redirect via ADDFD when the open is a write under the prefix.
    if obs.nr == NR_OPENAT {
        if let Some(new_path) = openat_redirect_target(agent_pid, obs) {
            match redirect_openat_via_addfd(listener_fd, obs, &new_path) {
                Ok(()) => {
                    tracing::info!(
                        agent_pid, pid, redirected = %new_path,
                        "static-hybrid notifier: F2 REDIRECTED missed openat via ADDFD"
                    );
                    return true;
                }
                Err(e) => {
                    tracing::error!(
                        agent_pid, pid, redirected = %new_path, error = %e,
                        "static-hybrid notifier: F2 openat ADDFD redirect FAILED — running the \
                         original open unchanged (CONTINUE)"
                    );
                    if notif_id_is_valid(listener_fd, obs.id) {
                        let _ = respond_continue(listener_fd, obs.id);
                    }
                    return false;
                }
            }
        }
    }

    // SBI-FU1 connect REWRITE: a missed connect to an AF_INET destination that
    // matches an AH_H5_CONNECT_REDIRECT rule → rewrite the sockaddr in the tracee
    // IN PLACE, then CONTINUE so the tracee's own connect re-issues to the MITM.
    if obs.nr == NR_CONNECT {
        if let Some((addr, new_bytes)) = connect_redirect_target(agent_pid, obs) {
            match rewrite_connect_sockaddr(pid, listener_fd, obs.id, addr, &new_bytes) {
                Ok(()) => {
                    tracing::info!(
                        agent_pid,
                        pid,
                        "static-hybrid notifier: FU1 REWROTE missed connect sockaddr → MITM \
                         (CONTINUE re-issues to the redirect target)"
                    );
                    if notif_id_is_valid(listener_fd, obs.id) {
                        let _ = respond_continue(listener_fd, obs.id);
                    }
                    return true;
                }
                Err(e) => {
                    tracing::error!(
                        agent_pid, pid, error = %e,
                        "static-hybrid notifier: FU1 connect sockaddr rewrite FAILED — running the \
                         original connect unchanged (CONTINUE)"
                    );
                    if notif_id_is_valid(listener_fd, obs.id) {
                        let _ = respond_continue(listener_fd, obs.id);
                    }
                    return false;
                }
            }
        }
        // Non-matching / non-AF_INET destination: pass through unchanged.
        let _ = respond_continue(listener_fd, obs.id);
        return false;
    }

    // SBI-FU1 write REDIRECT: a missed write whose fd maps (via /proc/<pid>/fd) to
    // a path under the interpose prefix → forward the bytes to the redirect target
    // and answer with a SYNTHETIC SUCCESS (the original write does NOT run, so the
    // bytes never land on the original path).
    if obs.nr == NR_WRITE {
        if let Some((target, bytes)) = write_redirect_target(agent_pid, obs) {
            match forward_write_bytes(&target, &bytes) {
                Ok(n) => {
                    tracing::info!(
                        agent_pid, pid, redirected = %target, bytes = n,
                        "static-hybrid notifier: FU1 REDIRECTED missed write → interpose target \
                         (synthetic success; original write not run)"
                    );
                    if notif_id_is_valid(listener_fd, obs.id) {
                        let _ = respond_success(listener_fd, obs.id, n as i64);
                    }
                    return true;
                }
                Err(e) => {
                    tracing::error!(
                        agent_pid, pid, redirected = %target, error = %e,
                        "static-hybrid notifier: FU1 write redirect FAILED — running the original \
                         write unchanged (CONTINUE)"
                    );
                    if notif_id_is_valid(listener_fd, obs.id) {
                        let _ = respond_continue(listener_fd, obs.id);
                    }
                    return false;
                }
            }
        }
        // Write to a non-redirected fd: pass through unchanged.
        let _ = respond_continue(listener_fd, obs.id);
        return false;
    }

    // Everything else (non-prefix openat, close): OBSERVE + record and CONTINUE.
    tracing::debug!(
        agent_pid,
        pid,
        nr = obs.nr,
        "static-hybrid notifier: observed MISSED non-exec ({}) — running unchanged (CONTINUE)",
        nonexec_name(obs.nr),
    );
    let _ = respond_continue(listener_fd, obs.id);
    false
}

/// Answer a notification with a SYNTHETIC SUCCESS: the original syscall does NOT
/// run; the kernel returns `val` (>= 0) to the tracee. Used by the FU1 write
/// redirect — the notifier has already forwarded the bytes to the redirect
/// target, so the tracee's `write` "succeeds" with `val` = bytes forwarded
/// WITHOUT the original write touching the host path.
fn respond_success(listener_fd: RawFd, id: u64, val: i64) -> io::Result<()> {
    let resp = libc::seccomp_notif_resp {
        id,
        val,
        error: 0,
        flags: 0,
    };
    let rc = unsafe {
        libc::ioctl(
            listener_fd,
            ioctl_notif_send() as _,
            std::ptr::addr_of!(resp),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Parse `"A.B.C.D:PORT"` into `(ipv4, port)` with the IPv4 packed MSB-first into
/// a `u32` (the same host representation `connect_redirect_target` compares
/// against). Returns `None` on malformed input. Mirrors the in-`.text`
/// `ah_parse_ip_port`.
fn parse_ip_port(s: &str) -> Option<(u32, u16)> {
    let (ip, port) = s.trim().rsplit_once(':')?;
    let port: u16 = port.trim().parse().ok()?;
    let mut addr: u32 = 0;
    let mut n = 0u32;
    for oct in ip.split('.') {
        let o: u8 = oct.parse().ok()?;
        addr = (addr << 8) | o as u32;
        n += 1;
    }
    if n != 4 {
        return None;
    }
    Some((addr, port))
}

/// If the notified `connect` targets an `AF_INET` destination matching an
/// `AH_H5_CONNECT_REDIRECT` (`FROMIP:PORT=TOIP:PORT`, comma-separated) rule,
/// return `(tracee_addr, replacement_bytes)` covering `sin_port` + `sin_addr`
/// (6 bytes at `sockaddr` offset 2). Else `None` (run unchanged). connect args:
/// x0=sockfd x1=sockaddr* x2=addrlen.
fn connect_redirect_target(agent_pid: i32, obs: &ObservedExec) -> Option<(u64, Vec<u8>)> {
    use std::os::unix::fs::FileExt as _;
    let sa_ptr = obs.args[1];
    let addrlen = obs.args[2];
    if sa_ptr == 0 || addrlen < 8 {
        return None;
    }
    let mem = std::fs::File::open(format!("/proc/{agent_pid}/mem")).ok()?;
    let mut sa = [0u8; 8];
    let n = mem.read_at(&mut sa, sa_ptr).ok()?;
    if n < 8 {
        return None;
    }
    // sockaddr_in: u16 sin_family (host order); u16 sin_port (BE); u32 sin_addr (BE).
    let fam = sa[0] as u16 | ((sa[1] as u16) << 8);
    if fam != 2 {
        return None; // AF_INET only
    }
    let cur_port = ((sa[2] as u16) << 8) | sa[3] as u16;
    let cur_ip =
        ((sa[4] as u32) << 24) | ((sa[5] as u32) << 16) | ((sa[6] as u32) << 8) | sa[7] as u32;

    let env = read_proc_environ(agent_pid);
    let rules = env
        .iter()
        .find_map(|e| e.strip_prefix("AH_H5_CONNECT_REDIRECT="))
        .filter(|v| !v.is_empty())?;
    for seg in rules.split(',') {
        let Some((from, to)) = seg.split_once('=') else {
            continue;
        };
        let Some((fip, fport)) = parse_ip_port(from) else {
            continue;
        };
        let Some((tip, tport)) = parse_ip_port(to) else {
            continue;
        };
        if fip == cur_ip && fport == cur_port {
            let bytes = vec![
                ((tport >> 8) & 0xff) as u8,
                (tport & 0xff) as u8,
                ((tip >> 24) & 0xff) as u8,
                ((tip >> 16) & 0xff) as u8,
                ((tip >> 8) & 0xff) as u8,
                (tip & 0xff) as u8,
            ];
            return Some((sa_ptr + 2, bytes));
        }
    }
    None
}

/// SBI-FU1 connect rewrite — overwrite `bytes` at the tracee's `addr` (the
/// `sin_port`+`sin_addr` of the notified connect's sockaddr). We SEIZE +
/// INTERRUPT the notify-blocked thread so the `/proc/<pid>/mem` write is coherent
/// (mirrors the F3 exec rewrite), touch MEMORY only (never registers), then
/// DETACH. The caller then CONTINUEs the notification; the kernel re-reads the
/// (rewritten) sockaddr when it runs the connect, so it connects to the MITM.
fn rewrite_connect_sockaddr(
    pid: i32,
    listener_fd: RawFd,
    id: u64,
    addr: u64,
    bytes: &[u8],
) -> io::Result<()> {
    if !notif_id_is_valid(listener_fd, id) {
        return Err(io::Error::other("notif id no longer valid"));
    }
    let _regs = seize_and_getregs(pid)?;
    let res = write_tracee_mem(pid, addr, bytes);
    let _ = ptrace_detach(pid);
    res
}

/// If the notified `write`'s fd resolves (via `/proc/<pid>/fd`) to a path under
/// `AH_H5_FS_INTERPOSE_PREFIX`, return `(redirect_target_path, bytes)` — the
/// bytes the tracee intended to write, read out of its memory. Else `None` (run
/// unchanged). write args: x0=fd x1=buf x2=count.
fn write_redirect_target(agent_pid: i32, obs: &ObservedExec) -> Option<(String, Vec<u8>)> {
    use std::os::unix::fs::FileExt as _;
    let fd = obs.args[0] as i64;
    let buf_ptr = obs.args[1];
    let count = obs.args[2] as usize;
    if fd < 0 || buf_ptr == 0 || count == 0 || count > (1 << 20) {
        return None;
    }
    // fd-provenance: resolve the fd to its backing path. Only a write to a file
    // UNDER the interpose prefix is redirected.
    let link = std::fs::read_link(format!("/proc/{agent_pid}/fd/{fd}")).ok()?;
    let path = link.to_str()?.to_string();

    let env = read_proc_environ(agent_pid);
    let lookup = |key: &str| -> Option<String> {
        let pfx = format!("{key}=");
        env.iter().find_map(|e| e.strip_prefix(&pfx).map(str::to_string))
    };
    let prefix = lookup("AH_H5_FS_INTERPOSE_PREFIX").filter(|v| !v.is_empty())?;
    // Match on a PATH-COMPONENT boundary, not a raw string prefix: the redirect
    // target (e.g. `<prefix>.ah-interpose/…`) string-starts-with `<prefix>` but
    // is NOT under it — an ADDFD-redirected fd (F2) must not be re-redirected.
    if !path_under_prefix(&path, &prefix) {
        return None;
    }
    let target = redirect_path_target(&path, &prefix, &lookup)?;

    let mem = std::fs::File::open(format!("/proc/{agent_pid}/mem")).ok()?;
    let mut buf = vec![0u8; count];
    let n = mem.read_at(&mut buf, buf_ptr).ok()?;
    buf.truncate(n);
    if buf.is_empty() {
        return None;
    }
    Some((target, buf))
}

/// Whether `path` is `prefix` itself or lives UNDER it on a path-component
/// boundary (`<prefix>/…`). A plain `str::starts_with` would wrongly treat a
/// sibling like `<prefix>.ah-interpose/…` (the redirect target) as under the
/// prefix and loop the redirect.
fn path_under_prefix(path: &str, prefix: &str) -> bool {
    let prefix = prefix.trim_end_matches('/');
    if prefix.is_empty() {
        return false;
    }
    path == prefix || path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'))
}

/// Forward `bytes` to the FU1 write-redirect target file (created if needed,
/// APPEND so repeated missed writes accumulate in order). Returns bytes written.
fn forward_write_bytes(target: &str, bytes: &[u8]) -> io::Result<usize> {
    use std::io::Write as _;
    if let Some(parent) = Path::new(target).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(target)?;
    f.write_all(bytes)?;
    Ok(bytes.len())
}

/// Open `new_path` in the NOTIFIER with the tracee's original openat flags/mode,
/// then inject that fd into the tracee and complete the notification with it via
/// ADDFD+SEND. The tracee gets a valid fd naming the redirect target.
fn redirect_openat_via_addfd(
    listener_fd: RawFd,
    obs: &ObservedExec,
    new_path: &str,
) -> io::Result<()> {
    const O_CREAT: i32 = 0x40;
    let flags = obs.args[2] as i32;
    let mut mode = obs.args[3] as u32;
    // If the open creates a file but carries no (or an unusable) mode, fall back
    // to 0o644 so the redirected file is accessible (some agents pass mode in a
    // scratch register the raw stub does not place in x3).
    if (flags & O_CREAT) != 0 && (mode & 0o400) == 0 {
        mode = 0o644;
    }
    let cpath = std::ffi::CString::new(new_path)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path has NUL"))?;
    // Open with the tracee's flags (write intent already gated by the caller).
    // SAFETY: owned fresh fd, closed below after ADDFD has dup'd it into the
    // tracee.
    let fd: RawFd =
        unsafe { libc::openat(libc::AT_FDCWD, cpath.as_ptr(), flags, mode as libc::c_uint) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let res = if notif_id_is_valid(listener_fd, obs.id) {
        addfd_send(listener_fd, obs.id, fd)
    } else {
        Err(io::Error::other("notif id no longer valid"))
    };
    unsafe { libc::close(fd) }; // the tracee holds its own dup after ADDFD
    res
}

/// Human-readable name for an H5 non-exec nr (diagnostics only).
fn nonexec_name(nr: i32) -> &'static str {
    match nr {
        NR_OPENAT => "openat",
        NR_WRITE => "write",
        NR_CLOSE => "close",
        NR_CONNECT => "connect",
        _ => "?",
    }
}

/// If the notified openat is a WRITE-intent open of a path under the configured
/// interpose PREFIX, return the REDIRECT target path (else `None` = run
/// unchanged). openat args: x0=dirfd x1=pathname x2=flags x3=mode.
fn openat_redirect_target(agent_pid: i32, obs: &ObservedExec) -> Option<String> {
    const O_WRONLY: u64 = 0x1;
    const O_RDWR: u64 = 0x2;
    const O_CREAT: u64 = 0x40;

    let flags = obs.args[2];
    if (flags & (O_WRONLY | O_RDWR | O_CREAT)) == 0 {
        return None; // read-only → never redirect
    }
    let mem = std::fs::File::open(format!("/proc/{agent_pid}/mem")).ok()?;
    let path = read_c_string(&mem, obs.args[1]).filter(|p| !p.is_empty())?;

    let env = read_proc_environ(agent_pid);
    let lookup = |key: &str| -> Option<String> {
        let pfx = format!("{key}=");
        env.iter().find_map(|e| e.strip_prefix(&pfx).map(str::to_string))
    };
    let prefix = lookup("AH_H5_FS_INTERPOSE_PREFIX").filter(|v| !v.is_empty())?;
    // Require the interpose socket env too, mirroring the in-tracee gate.
    lookup("AH_H5_FS_INTERPOSE_SOCKET").filter(|v| !v.is_empty())?;
    if !path.starts_with(prefix.as_str()) {
        return None;
    }
    redirect_path_target(&path, &prefix, &lookup)
}

/// Compute the redirect target path for an openat under `prefix`. Prefers an
/// explicit `AH_H5_FS_INTERPOSE_REDIR` base (the prefix component is swapped for
/// it); otherwise falls back to a sibling `<prefix>.ah-interpose/<tail>` so the
/// bytes land OUTSIDE the original prefix (proving the redirect took effect).
fn redirect_path_target(
    path: &str,
    prefix: &str,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let tail = path.strip_prefix(prefix)?;
    let tail = tail.strip_prefix('/').unwrap_or(tail);
    if let Some(redir) = lookup("AH_H5_FS_INTERPOSE_REDIR").filter(|v| !v.is_empty()) {
        let redir = redir.trim_end_matches('/');
        return Some(if tail.is_empty() {
            redir.to_string()
        } else {
            format!("{redir}/{tail}")
        });
    }
    let base = prefix.trim_end_matches('/');
    Some(if tail.is_empty() {
        format!("{base}.ah-interpose")
    } else {
        format!("{base}.ah-interpose/{tail}")
    })
}

/// Read `/proc/<pid>/environ` into a `KEY=VALUE` vector (non-exec syscalls carry
/// no envp; the notifier reads the live environ the same way the in-tracee H5
/// policy reads `/proc/self/environ`).
fn read_proc_environ(pid: i32) -> Vec<String> {
    let Ok(bytes) = std::fs::read(format!("/proc/{pid}/environ")) else {
        return Vec::new();
    };
    bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// Compatibility shim so `service_missed_exec` can be exercised with the plain
/// [`ObservedNotification`] (no args) in unit tests AND the real
/// [`ObservedExec`] (with args) at runtime. Runtime always populates `args`.
#[derive(Debug, Clone, Copy)]
pub struct ObservedExecCompat {
    /// Notified syscall nr.
    pub nr: i32,
    /// Source pid.
    pub pid: u32,
    /// Notification id.
    pub id: u64,
    /// Syscall args (tracee addresses).
    pub args: [u64; 6],
}

impl From<ObservedExec> for ObservedExecCompat {
    fn from(o: ObservedExec) -> Self {
        Self {
            nr: o.nr,
            pid: o.pid,
            id: o.id,
            args: o.args,
        }
    }
}

/// The notifier's decision for a missed exec.
enum MissedExecDecision {
    /// Run the exec unchanged (not allowlisted / render failed / RPC error).
    Local,
    /// The command matched the allowlist and must route; carries the rendered
    /// command + the Route argv the rewrite WOULD install.
    Route {
        cmd: String,
        route_argv: Vec<String>,
    },
}

/// Render the missed exec's command and run the allowlist RPC to decide route
/// vs local, reading the tracee's PATHNAME/argv/envp out of `/proc/<pid>/mem`.
fn decide_missed_exec(
    agent_pid: i32,
    path_ptr: u64,
    argv_ptr: u64,
    envp_ptr: u64,
) -> MissedExecDecision {
    let Ok(mem) = std::fs::File::open(format!("/proc/{agent_pid}/mem")) else {
        return MissedExecDecision::Local;
    };
    let path = match read_c_string(&mem, path_ptr) {
        Some(p) if !p.is_empty() => p,
        _ => return MissedExecDecision::Local,
    };
    let argv = read_c_string_vec(&mem, argv_ptr);
    let env = read_c_string_vec(&mem, envp_ptr);
    build_missed_exec_decision(&path, &argv, &env, allowlist_match_consume)
}

/// Pure route decision for a missed exec (unit-testable — no live tracee).
///
/// Renders the command with the SHARED renderer, gates on the allowlist via the
/// injected `route_check` (the real RPC at runtime; a stub in tests), and builds
/// the byte-identical Route argv the supervisor + shim produce. Reads
/// `AH_CMDTRACE_*` from the exec's OWN `env` (the values it would carry).
fn build_missed_exec_decision(
    path: &str,
    argv: &[String],
    env: &[String],
    route_check: impl Fn(&str, &str) -> bool,
) -> MissedExecDecision {
    // Render exactly like render_cmd_string / the in-tracee policy: real program
    // (the exec PATHNAME) in slot 0, then the caught argv[1..].
    let mut effective: Vec<Vec<u8>> = Vec::with_capacity(argv.len().max(1));
    effective.push(path.as_bytes().to_vec());
    effective.extend(argv.iter().skip(1).map(|a| a.as_bytes().to_vec()));
    let cmd = ah_cmdtrace_allowlist::render_cmd_string(&effective);

    let lookup = |key: &str| -> Option<String> {
        let pfx = format!("{key}=");
        env.iter().find_map(|e| e.strip_prefix(&pfx).map(str::to_string))
    };
    let Some(allow_sock) = lookup("AH_CMDTRACE_ALLOWLIST_SOCKET").filter(|v| !v.is_empty()) else {
        return MissedExecDecision::Local; // allowlist mode off → never route
    };
    if !route_check(&allow_sock, &cmd) {
        return MissedExecDecision::Local;
    }
    let Some(session_sock) = lookup("AH_CMDTRACE_SESSION_SOCKET").filter(|v| !v.is_empty()) else {
        return MissedExecDecision::Local; // Route needs the session socket
    };
    let ah_path = lookup("AH_CMDTRACE_AH_PATH")
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "ah".to_string());
    let headless = lookup("AH_REMOTE_COMMAND_EXEC_SOCKET").is_some_and(|v| !v.is_empty());
    let parent = lookup("AH_CMDTRACE_PARENT_SOCKET").filter(|v| !v.is_empty());

    // Build the byte-identical Route argv the supervisor / shim produce.
    let mut route_argv = vec![
        ah_path,
        "agent".into(),
        "record".into(),
        "--passthrough".into(),
        "--cmd".into(),
        cmd.clone(),
        "--session-socket".into(),
        session_sock,
    ];
    if headless {
        route_argv.push("--headless".into());
    }
    if let Some(p) = parent {
        route_argv.push("--parent-recorder-socket".into());
        route_argv.push(p);
    }
    route_argv.push("--".into());
    route_argv.push(path.to_string());
    route_argv.extend(argv.iter().skip(1).cloned());

    MissedExecDecision::Route { cmd, route_argv }
}

/// Read a NUL-terminated C string from the tracee at `addr` via a positioned
/// read on `/proc/<pid>/mem`. Bounded to 4 KiB (path/arg length sanity).
fn read_c_string(mem: &std::fs::File, addr: u64) -> Option<String> {
    use std::os::unix::fs::FileExt as _;
    if addr == 0 {
        return None;
    }
    let mut buf = [0u8; 4096];
    let n = mem.read_at(&mut buf, addr).ok()?;
    let end = buf[..n].iter().position(|&b| b == 0).unwrap_or(n);
    Some(String::from_utf8_lossy(&buf[..end]).into_owned())
}

/// Read a NULL-terminated pointer vector (argv/envp) and follow each entry to a
/// C string. Bounded to 1024 entries.
fn read_c_string_vec(mem: &std::fs::File, vec_addr: u64) -> Vec<String> {
    use std::os::unix::fs::FileExt as _;
    let mut out = Vec::new();
    if vec_addr == 0 {
        return out;
    }
    for i in 0..1024u64 {
        let mut p = [0u8; 8];
        if mem.read_at(&mut p, vec_addr + i * 8).is_err() {
            break;
        }
        let ptr = u64::from_le_bytes(p);
        if ptr == 0 {
            break;
        }
        match read_c_string(mem, ptr) {
            Some(s) => out.push(s),
            None => break,
        }
    }
    out
}

/// The same atomic `AllowlistMatchConsume` RPC the supervisor + shim issue:
/// one blocking round-trip with timeouts, fail-safe to `false` on any error.
fn allowlist_match_consume(socket: &str, cmd: &str) -> bool {
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let request = ah_command_trace_proto::Request::AllowlistMatchConsume(
        ah_command_trace_proto::AllowlistMatchConsume {
            command: cmd.as_bytes().to_vec(),
        },
    );
    let payload = ah_command_trace_proto::encode_ssz(&request);
    let Ok(len) = u32::try_from(payload.len()) else {
        return false;
    };
    let attempt = || -> io::Result<bool> {
        let mut stream = UnixStream::connect(socket)?;
        let t = Duration::from_millis(500);
        stream.set_read_timeout(Some(t))?;
        stream.set_write_timeout(Some(t))?;
        stream.write_all(&len.to_le_bytes())?;
        stream.write_all(&payload)?;
        stream.flush()?;
        let mut rl = [0u8; 4];
        stream.read_exact(&mut rl)?;
        let rlen = u32::from_le_bytes(rl) as usize;
        if rlen > 64 * 1024 {
            return Ok(false);
        }
        let mut rb = vec![0u8; rlen];
        stream.read_exact(&mut rb)?;
        match ah_command_trace_proto::decode_ssz::<ah_command_trace_proto::Response>(&rb) {
            Ok(ah_command_trace_proto::Response::AllowlistMatchConsume(r)) => Ok(r.route),
            _ => Ok(false),
        }
    };
    attempt().unwrap_or(false)
}

// ===========================================================================
// SBI-F2/F3 — ptrace SEIZE + register/memory rewrite of a USER_NOTIF-blocked
// syscall (aarch64).
//
// The notified thread is blocked in the kernel waiting for our NOTIF response
// (it is NOT ptrace-stopped, and this process does not already trace it — the
// launcher DETACHed before the agent ran). To rewrite the blocked syscall's
// arguments we:
//   1. PTRACE_SEIZE(pid)                — attach without stopping,
//   2. PTRACE_INTERRUPT(pid) + waitpid  — force a ptrace-stop so GETREGSET/
//                                         SETREGSET and /proc/pid/mem writes are
//                                         coherent,
//   3. write the replacement bytes into a scratch region BELOW the thread's SP
//      (untouched stack the blocked thread will not use; execve then discards
//      the whole address space anyway),
//   4. SETREGSET to repoint the syscall's pointer args at the scratch,
//   5. PTRACE_CONT(pid)                 — release the ptrace-stop,
//   6. respond NOTIF_SEND(CONTINUE)     — the kernel re-issues the syscall with
//      the now-rewritten registers,
//   7. PTRACE_DETACH(pid).
//
// All raw libc::ptrace — nix does not expose SEIZE/INTERRUPT ergonomically and
// the notifier must not perturb the (separate) injection ptrace session. The
// register file is accessed with the same GETREGSET/SETREGSET(NT_PRSTATUS)
// dance the aarch64 driver uses.
// ===========================================================================

/// `NT_ARM` regset selector for the GP registers.
const NT_PRSTATUS: i32 = 1;

/// Scratch offset below SP where we stage rewritten argv/path bytes. The blocked
/// thread will not touch it before execve; aarch64 (AAPCS64) has no red zone.
const SCRATCH_BELOW_RSP: u64 = 0x4000;

/// Wait for the SEIZE/INTERRUPT ptrace-stop. `__WALL` so a SEIZE'd task that is
/// not a direct child of THIS notifier thread is still waitable by the tracer.
fn wait_stop(pid: i32) -> io::Result<()> {
    let mut status: libc::c_int = 0;
    let rc = unsafe { libc::waitpid(pid, &mut status, libc::__WALL) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    if libc::WIFSTOPPED(status) {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "waitpid({pid}): not stopped (status={status:#x})"
        )))
    }
}

/// `PTRACE_GETREGSET(NT_PRSTATUS)` — read the aarch64 GP register file of a
/// SEIZEd thread.
fn getregset(pid: i32) -> io::Result<libc::user_regs_struct> {
    let mut regs: libc::user_regs_struct = unsafe { std::mem::zeroed() };
    let mut iov = libc::iovec {
        iov_base: std::ptr::addr_of_mut!(regs).cast::<c_void>(),
        iov_len: std::mem::size_of::<libc::user_regs_struct>(),
    };
    let rc = unsafe {
        libc::ptrace(
            libc::PTRACE_GETREGSET,
            pid,
            NT_PRSTATUS as *mut c_void,
            std::ptr::addr_of_mut!(iov).cast::<c_void>(),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(regs)
}

/// SEIZE + INTERRUPT the notified thread and read its registers.
fn seize_and_getregs(pid: i32) -> io::Result<libc::user_regs_struct> {
    let rc = unsafe {
        libc::ptrace(
            libc::PTRACE_SEIZE,
            pid,
            std::ptr::null_mut::<libc::c_void>(),
            std::ptr::null_mut::<libc::c_void>(),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    let rc = unsafe {
        libc::ptrace(
            libc::PTRACE_INTERRUPT,
            pid,
            std::ptr::null_mut::<libc::c_void>(),
            std::ptr::null_mut::<libc::c_void>(),
        )
    };
    if rc < 0 {
        let e = io::Error::last_os_error();
        let _ = ptrace_detach(pid);
        return Err(e);
    }
    if let Err(e) = wait_stop(pid) {
        let _ = ptrace_detach(pid);
        return Err(e);
    }
    match getregset(pid) {
        Ok(regs) => Ok(regs),
        Err(e) => {
            let _ = ptrace_detach(pid);
            Err(e)
        }
    }
}

/// `PTRACE_SETREGSET(NT_PRSTATUS)` — write the aarch64 GP register file.
fn ptrace_setregs(pid: i32, regs: &libc::user_regs_struct) -> io::Result<()> {
    let mut iov = libc::iovec {
        iov_base: (regs as *const libc::user_regs_struct as *mut libc::user_regs_struct)
            .cast::<c_void>(),
        iov_len: std::mem::size_of::<libc::user_regs_struct>(),
    };
    let rc = unsafe {
        libc::ptrace(
            libc::PTRACE_SETREGSET,
            pid,
            NT_PRSTATUS as *mut c_void,
            std::ptr::addr_of_mut!(iov).cast::<c_void>(),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn ptrace_detach(pid: i32) -> io::Result<()> {
    let rc = unsafe {
        libc::ptrace(
            libc::PTRACE_DETACH,
            pid,
            std::ptr::null_mut::<libc::c_void>(),
            std::ptr::null_mut::<libc::c_void>(),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Write `bytes` into the tracee at `addr` via `/proc/<pid>/mem`.
fn write_tracee_mem(pid: i32, addr: u64, bytes: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::FileExt as _;
    let mem = std::fs::OpenOptions::new().write(true).open(format!("/proc/{pid}/mem"))?;
    mem.write_all_at(bytes, addr)?;
    Ok(())
}

/// Stage a C string + return its tracee address, advancing the scratch cursor.
/// `cursor` points at the next free (higher) address; strings grow DOWNWARD so
/// we can pack the pointer array afterwards. Returns the string's start address.
fn stage_cstr(pid: i32, cursor: &mut u64, s: &str) -> io::Result<u64> {
    let mut bytes = s.as_bytes().to_vec();
    bytes.push(0);
    let addr = *cursor;
    write_tracee_mem(pid, addr, &bytes)?;
    *cursor = (*cursor + bytes.len() as u64 + 7) & !7; // keep 8-byte alignment
    Ok(addr)
}

/// aarch64 `svc #0` instruction word (little-endian bytes `01 00 00 d4`).
const SVC0_BYTES: [u8; 4] = [0x01, 0x00, 0x00, 0xd4];
/// aarch64 `ret` (branch to x30) instruction word (little-endian `c0 03 5f d6`).
const RET_BYTES: [u8; 4] = [0xc0, 0x03, 0x5f, 0xd6];

/// Find an allowlisted `svc #0; ret` (`01 00 00 d4  c0 03 5f d6`) gadget PC
/// inside the shim `.text` `[start, end)` by reading the tracee's memory and
/// scanning for the eight-byte sequence at a 4-byte (A64 instruction) boundary.
/// The `ret` lets a non-exec redirect return to the original caller. The shim's
/// `ah_h3_untraced_syscall` ends in exactly `svc #0; ret`, so this is always
/// present. Returns the PC of the `svc #0`.
fn find_syscall_gadget(pid: i32, start: u64, end: u64) -> io::Result<u64> {
    use std::os::unix::fs::FileExt as _;
    let len = (end - start) as usize;
    if len == 0 || len > 8 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bad shim text range",
        ));
    }
    let mem = std::fs::File::open(format!("/proc/{pid}/mem"))?;
    let mut buf = vec![0u8; len];
    let n = mem.read_at(&mut buf, start)?;
    let mut i = 0usize;
    while i + 8 <= n {
        if buf[i..i + 4] == SVC0_BYTES && buf[i + 4..i + 8] == RET_BYTES {
            return Ok(start + i as u64);
        }
        i += 4;
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no `svc #0; ret` gadget in the shim .text allowlist range",
    ))
}

/// F3 — rewrite a USER_NOTIF-blocked execve/execveat into `route_argv` (program
/// = route_argv[0]) via ptrace, then run it UN-FILTERED.
///
/// A USER_NOTIF `CONTINUE` re-issues the SAME syscall at the ORIGINAL (out-of-
/// allowlist) PC, which just re-notifies forever. So instead we:
///   1. SEIZE + INTERRUPT the thread,
///   2. stage the Route argv/path/envp below SP,
///   3. set `x8`=execve(221), `x0`=path, `x1`=argv, `x2`=envp, and REDIRECT `pc`
///      to a `svc #0` gadget inside the shim `.text` (ALLOWLISTED → RET_ALLOW),
///   4. respond to the notification with a plain RETURN (flags=0) to CANCEL the
///      original blocked execve without running it,
///   5. DETACH — the thread resumes at the gadget and executes execve
///      un-filtered.
fn rewrite_exec_via_ptrace(
    pid: i32,
    listener_fd: RawFd,
    id: u64,
    shim_text: &ShimTextBounds,
    route_argv: &[String],
    envp_ptr: u64,
) -> io::Result<()> {
    if route_argv.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty route argv",
        ));
    }
    let Some((text_start, text_end)) = shim_text.get() else {
        return Err(io::Error::other(
            "shim .text bounds not published — cannot find an allowlisted gadget",
        ));
    };
    // Re-validate the notif id: only SEIZE a thread still blocked on THIS notif.
    if !notif_id_is_valid(listener_fd, id) {
        return Err(io::Error::other("notif id no longer valid"));
    }

    let gadget = find_syscall_gadget(pid, text_start, text_end)?;
    let regs = seize_and_getregs(pid)?;

    let result = (|| -> io::Result<()> {
        // Stage strings + the argv pointer array in scratch below SP.
        let base = regs.sp.saturating_sub(SCRATCH_BELOW_RSP);
        let mut cursor = base;
        let mut arg_addrs = Vec::with_capacity(route_argv.len());
        for a in route_argv {
            arg_addrs.push(stage_cstr(pid, &mut cursor, a)?);
        }
        let prog_addr = arg_addrs[0];
        // Pointer array: [arg0, arg1, …, NULL].
        let argv_array_addr = cursor;
        let mut ptrs = Vec::with_capacity((arg_addrs.len() + 1) * 8);
        for a in &arg_addrs {
            ptrs.extend_from_slice(&a.to_le_bytes());
        }
        ptrs.extend_from_slice(&0u64.to_le_bytes());
        write_tracee_mem(pid, argv_array_addr, &ptrs)?;

        // Normalise to a plain execve run from the allowlisted gadget PC.
        // aarch64 syscall ABI: nr in x8 (regs[8]), args in x0..x2 (regs[0..3]).
        let mut new = regs;
        new.regs[8] = NR_EXECVE as u64;
        new.regs[0] = prog_addr;
        new.regs[1] = argv_array_addr;
        new.regs[2] = envp_ptr;
        new.pc = gadget;
        ptrace_setregs(pid, &new)?;
        Ok(())
    })();

    match result {
        Ok(()) => {
            // Release the ptrace-stop (DETACH resumes the thread at the gadget
            // pc), then respond to CANCEL the original notified execve with a
            // benign return so it does not run at the old PC. The thread then
            // executes the rewritten execve from the allowlisted gadget.
            let _ = ptrace_detach(pid);
            respond_cancel(listener_fd, id)?;
            Ok(())
        }
        Err(e) => {
            let _ = ptrace_detach(pid);
            Err(e)
        }
    }
}

#[cfg(test)]
mod missed_exec_tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<String> {
        pairs.iter().map(|(k, v)| format!("{k}={v}")).collect()
    }

    /// A routable missed exec builds the byte-identical supervisor/shim Route
    /// argv: real program = the exec PATHNAME (not the spoofed argv[0]),
    /// `--headless` present under remote routing, original argv[1..] preserved.
    #[test]
    fn missed_exec_routes_like_the_supervisor() {
        let path = "/usr/bin/bash";
        let argv = vec![
            "sh".to_string(),
            "-c".to_string(),
            "printf x > m; cat m".to_string(),
        ];
        let e = env(&[
            ("AH_CMDTRACE_ALLOWLIST_SOCKET", "/tmp/allow.sock"),
            ("AH_CMDTRACE_SESSION_SOCKET", "/tmp/sess.sock"),
            ("AH_CMDTRACE_AH_PATH", "/opt/ah"),
            ("AH_REMOTE_COMMAND_EXEC_SOCKET", "/tmp/cmd.sock"),
        ]);
        let d = build_missed_exec_decision(path, &argv, &e, |_, _| true);
        let MissedExecDecision::Route { cmd, route_argv } = d else {
            panic!("expected Route");
        };
        assert_eq!(
            route_argv,
            vec![
                "/opt/ah",
                "agent",
                "record",
                "--passthrough",
                "--cmd",
                &cmd,
                "--session-socket",
                "/tmp/sess.sock",
                "--headless",
                "--",
                "/usr/bin/bash", // real program, not "sh"
                "-c",
                "printf x > m; cat m",
            ]
        );
    }

    /// No allowlist socket ⇒ fail-safe Local (never route-everything).
    #[test]
    fn missed_exec_without_allowlist_is_local() {
        let e = env(&[("AH_CMDTRACE_SESSION_SOCKET", "/tmp/sess.sock")]);
        let d = build_missed_exec_decision("/bin/true", &["true".into()], &e, |_, _| true);
        assert!(matches!(d, MissedExecDecision::Local));
    }

    /// Allowlist present but the check returns false ⇒ Local (the exec runs
    /// unchanged, exactly like the supervisor/shim on a non-match).
    #[test]
    fn missed_exec_non_match_is_local() {
        let e = env(&[
            ("AH_CMDTRACE_ALLOWLIST_SOCKET", "/tmp/allow.sock"),
            ("AH_CMDTRACE_SESSION_SOCKET", "/tmp/sess.sock"),
        ]);
        let d =
            build_missed_exec_decision("/bin/echo", &["echo".into(), "hi".into()], &e, |_, _| {
                false
            });
        assert!(matches!(d, MissedExecDecision::Local));
    }

    /// A match but no session socket ⇒ Local (the Route cannot report without it).
    #[test]
    fn missed_exec_match_without_session_is_local() {
        let e = env(&[("AH_CMDTRACE_ALLOWLIST_SOCKET", "/tmp/allow.sock")]);
        let d = build_missed_exec_decision("/bin/echo", &["echo".into()], &e, |_, _| true);
        assert!(matches!(d, MissedExecDecision::Local));
    }
}

#[cfg(test)]
mod fu1_tests {
    use super::*;

    #[test]
    fn parse_ip_port_roundtrip() {
        assert_eq!(parse_ip_port("127.0.0.1:8080"), Some((0x7f00_0001, 8080)));
        assert_eq!(parse_ip_port("10.20.30.40:1"), Some((0x0a14_1e28, 1)));
        assert_eq!(
            parse_ip_port("255.255.255.255:65535"),
            Some((0xffff_ffff, 65535))
        );
    }

    #[test]
    fn parse_ip_port_rejects_malformed() {
        assert_eq!(parse_ip_port("127.0.0.1"), None); // no port
        assert_eq!(parse_ip_port("127.0.0:80"), None); // 3 octets
        assert_eq!(parse_ip_port("127.0.0.1.2:80"), None); // 5 octets
        assert_eq!(parse_ip_port("300.0.0.1:80"), None); // octet overflow
        assert_eq!(parse_ip_port("127.0.0.1:99999"), None); // port overflow
        assert_eq!(parse_ip_port(""), None);
    }

    /// The replacement bytes overwrite exactly sin_port (BE) + sin_addr (BE) at
    /// sockaddr offset 2, matching the in-`.text` `ah_h5_connect_policy` rewrite.
    #[test]
    fn connect_rewrite_bytes_match_wire_layout() {
        // Build what connect_redirect_target computes for TO=127.0.0.1:9999.
        let (tip, tport) = parse_ip_port("127.0.0.1:9999").unwrap();
        let bytes = vec![
            ((tport >> 8) & 0xff) as u8,
            (tport & 0xff) as u8,
            ((tip >> 24) & 0xff) as u8,
            ((tip >> 16) & 0xff) as u8,
            ((tip >> 8) & 0xff) as u8,
            (tip & 0xff) as u8,
        ];
        // 9999 = 0x270f BE → 0x27 0x0f; 127.0.0.1 → 7f 00 00 01.
        assert_eq!(bytes, vec![0x27, 0x0f, 0x7f, 0x00, 0x00, 0x01]);
    }

    /// The redirect target (`<prefix>.ah-interpose/…`) string-starts-with the
    /// prefix but must NOT be treated as under it (else the write redirect loops
    /// / breaks the F2 openat-ADDFD path whose fd names the redirect target).
    #[test]
    fn path_under_prefix_is_boundary_aware() {
        assert!(path_under_prefix("/tmp/ws/data.txt", "/tmp/ws"));
        assert!(path_under_prefix("/tmp/ws", "/tmp/ws"));
        assert!(path_under_prefix("/tmp/ws/data.txt", "/tmp/ws/"));
        // Sibling that merely shares a string prefix is NOT under it.
        assert!(!path_under_prefix(
            "/tmp/ws.ah-interpose/data.txt",
            "/tmp/ws"
        ));
        assert!(!path_under_prefix("/tmp/wsX/data.txt", "/tmp/ws"));
        assert!(!path_under_prefix("/other/data.txt", "/tmp/ws"));
    }
}
