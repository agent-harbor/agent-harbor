// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! State the hooks of async-signal-safe functions may touch from inside a
//! signal handler.
//!
//! A program may call `waitpid`, `wait4`, `waitid`, `_exit` and the other
//! async-signal-safe functions from a signal handler (bash reaps its children
//! from its `SIGCHLD` handler), and the handler may have interrupted the
//! program anywhere, including inside `malloc` or while it holds a lock. A hook
//! on such a function may therefore do only async-signal-safe work: no heap
//! allocation, no blocking lock, no lazy connection, no environment read
//! (signal-safety(7),
//! https://man7.org/linux/man-pages/man7/signal-safety.7.html).
//!
//! What lives here meets that bar: fixed-size tables of atomics, updated with
//! compare-and-swap, and a raw send loop. Nothing in this module
//! allocates, locks or blocks.
//!
//! - [`ChildTable`] remembers the children this process started (by `fork`
//!   or `posix_spawn`), so a wait hook reports the end of those only.
//! - [`PendingEnds`] holds a `CommandEnd` that could not be sent where it was
//!   produced, until a context that may send it drains it.
//!
//! @spec specs/Command-Execution-Tracing.md § "9. Signal-context safety"

use ah_command_trace_proto::{COMMAND_END_FRAME_LEN, CommandEnd};
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Nanoseconds since the Unix epoch, from a context that may be a signal
/// handler. On Linux `SystemTime::now`, which is `clock_gettime`
/// (async-signal-safe). On macOS the `gettimeofday` trap ([`trap`]), since
/// `clock_gettime` is a libc symbol another library may interpose; it has
/// microsecond resolution, and every start and end time comes from here, so
/// they stay comparable.
pub(crate) fn now_ns() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut tv = libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        };
        // SAFETY: the kernel writes one `timeval` into the local; no time
        // zone, no absolute time.
        match unsafe {
            trap::call3(
                trap::SYS_GETTIMEOFDAY,
                &mut tv as *mut libc::timeval as usize,
                0,
                0,
            )
        } {
            Ok(_) => (tv.tv_sec as u64).saturating_mul(1_000_000_000) + tv.tv_usec as u64 * 1_000,
            Err(_) => 0,
        }
    }
    #[cfg(target_os = "linux")]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64
    }
}

/// How many children a process can have started and not yet reaped through a
/// hooked wait for their ends still to be reported. A child registered while
/// the table is full is not tracked: its end goes unreported, which is the
/// table's only failure mode.
pub(crate) const CHILD_SLOTS: usize = 4096;

/// A slot's `pid` while a registration or removal owns it.
const SLOT_BUSY: i32 = -1;
/// A free slot's `pid`.
const SLOT_FREE: i32 = 0;

struct ChildSlot {
    pid: AtomicI32,
    start_ns: AtomicU64,
}

/// The children this process started and has not reaped, with their start
/// times: a lock-free open-addressed table, safe to use from a signal handler
/// and in a forked child (there is no lock to inherit in a locked state).
pub(crate) struct ChildTable {
    slots: [ChildSlot; CHILD_SLOTS],
}

impl ChildTable {
    pub(crate) const fn new() -> Self {
        Self {
            slots: [const {
                ChildSlot {
                    pid: AtomicI32::new(SLOT_FREE),
                    start_ns: AtomicU64::new(0),
                }
            }; CHILD_SLOTS],
        }
    }

    fn home(pid: libc::pid_t) -> usize {
        (pid as u32 as usize) % CHILD_SLOTS
    }

    /// Track `pid`, started at `start_ns`. Returns `false` when the table is
    /// full. A recycled pid that is still tracked (its earlier owner was
    /// reaped by something the hooks do not see) has its entry reused.
    pub(crate) fn register(&self, pid: libc::pid_t, start_ns: u64) -> bool {
        if pid <= 0 {
            return false;
        }
        let home = Self::home(pid);
        // A recycled pid first: removals leave holes, so the entry may lie
        // past a free slot, and a second entry for it would never be taken.
        for step in 0..CHILD_SLOTS {
            let slot = &self.slots[(home + step) % CHILD_SLOTS];
            if slot.pid.load(Ordering::Acquire) == pid {
                slot.start_ns.store(start_ns, Ordering::Release);
                return true;
            }
        }
        for step in 0..CHILD_SLOTS {
            let slot = &self.slots[(home + step) % CHILD_SLOTS];
            if slot.pid.load(Ordering::Relaxed) == SLOT_FREE
                && slot
                    .pid
                    .compare_exchange(SLOT_FREE, SLOT_BUSY, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                slot.start_ns.store(start_ns, Ordering::Relaxed);
                slot.pid.store(pid, Ordering::Release);
                return true;
            }
        }
        false
    }

    /// Stop tracking `pid`, returning its start time if it was tracked.
    pub(crate) fn take(&self, pid: libc::pid_t) -> Option<u64> {
        if pid <= 0 {
            return None;
        }
        let home = Self::home(pid);
        // Every slot is examined: a removal leaves a hole, so the first free
        // slot does not end a probe sequence.
        for step in 0..CHILD_SLOTS {
            let slot = &self.slots[(home + step) % CHILD_SLOTS];
            if slot.pid.load(Ordering::Acquire) == pid
                && slot
                    .pid
                    .compare_exchange(pid, SLOT_BUSY, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                let start_ns = slot.start_ns.load(Ordering::Relaxed);
                slot.pid.store(SLOT_FREE, Ordering::Release);
                return Some(start_ns);
            }
        }
        None
    }

    /// Forget every entry. For a forked child: its parent's children are not
    /// its own to reap.
    pub(crate) fn clear(&self) {
        for slot in &self.slots {
            slot.pid.store(SLOT_FREE, Ordering::Release);
        }
    }
}

/// How many undelivered `CommandEnd`s a process can hold. One produced while
/// every slot is taken is dropped (and counted in [`PendingEnds::dropped`]).
pub(crate) const PENDING_SLOTS: usize = 256;

const PENDING_FREE: u8 = 0;
const PENDING_WRITING: u8 = 1;
const PENDING_READY: u8 = 2;
const PENDING_SENDING: u8 = 3;

struct PendingSlot {
    state: AtomicU8,
    /// The process that queued the end. A forked child inherits a copy of its
    /// parent's queue, and a `vfork` child runs on its parent's memory; only
    /// the owner sends or frees an entry.
    owner: AtomicU32,
    command_id: AtomicU64,
    exit_code: AtomicU32,
    signal: AtomicU32,
    end_time_ns: AtomicU64,
}

/// `CommandEnd`s waiting for a context that may send them: a lock-free set
/// of fixed slots (multi-producer, multi-consumer), drained in no particular
/// order. The recorder pairs an end with its start by `command_id`, so order
/// does not matter.
pub(crate) struct PendingEnds {
    slots: [PendingSlot; PENDING_SLOTS],
    /// Entries in `PENDING_READY` or `PENDING_SENDING`, so the common case
    /// (nothing pending) costs one load.
    queued: AtomicUsize,
    dropped: AtomicUsize,
}

impl PendingEnds {
    pub(crate) const fn new() -> Self {
        Self {
            slots: [const {
                PendingSlot {
                    state: AtomicU8::new(PENDING_FREE),
                    owner: AtomicU32::new(0),
                    command_id: AtomicU64::new(0),
                    exit_code: AtomicU32::new(0),
                    signal: AtomicU32::new(0),
                    end_time_ns: AtomicU64::new(0),
                }
            }; PENDING_SLOTS],
            queued: AtomicUsize::new(0),
            dropped: AtomicUsize::new(0),
        }
    }

    /// Queue `end` on behalf of process `owner`. Returns `false` (and counts
    /// a drop) when every slot is taken.
    pub(crate) fn push(&self, owner: u32, end: &CommandEnd) -> bool {
        for slot in &self.slots {
            if slot.state.load(Ordering::Relaxed) == PENDING_FREE
                && slot
                    .state
                    .compare_exchange(
                        PENDING_FREE,
                        PENDING_WRITING,
                        Ordering::Acquire,
                        Ordering::Relaxed,
                    )
                    .is_ok()
            {
                slot.owner.store(owner, Ordering::Relaxed);
                slot.command_id.store(end.command_id, Ordering::Relaxed);
                slot.exit_code.store(end.exit_code, Ordering::Relaxed);
                slot.signal.store(end.signal, Ordering::Relaxed);
                slot.end_time_ns.store(end.end_time_ns, Ordering::Relaxed);
                self.queued.fetch_add(1, Ordering::AcqRel);
                slot.state.store(PENDING_READY, Ordering::Release);
                return true;
            }
        }
        self.dropped.fetch_add(1, Ordering::Relaxed);
        false
    }

    /// Whether any entry may be waiting.
    pub(crate) fn any(&self) -> bool {
        self.queued.load(Ordering::Acquire) > 0
    }

    /// Ends dropped because the queue was full.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn dropped(&self) -> usize {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Hand every entry `owner` queued to `send`, freeing those it accepts.
    /// Stops at the first one it refuses (the connection failed), which stays
    /// queued. Returns how many were sent.
    pub(crate) fn drain(&self, owner: u32, mut send: impl FnMut(&CommandEnd) -> bool) -> usize {
        let mut sent = 0;
        if !self.any() {
            return sent;
        }
        for slot in &self.slots {
            if slot.state.load(Ordering::Acquire) != PENDING_READY
                || slot.owner.load(Ordering::Relaxed) != owner
                || slot
                    .state
                    .compare_exchange(
                        PENDING_READY,
                        PENDING_SENDING,
                        Ordering::Acquire,
                        Ordering::Relaxed,
                    )
                    .is_err()
            {
                continue;
            }
            let end = CommandEnd {
                command_id: slot.command_id.load(Ordering::Relaxed),
                exit_code: slot.exit_code.load(Ordering::Relaxed),
                signal: slot.signal.load(Ordering::Relaxed),
                end_time_ns: slot.end_time_ns.load(Ordering::Relaxed),
            };
            if !send(&end) {
                slot.state.store(PENDING_READY, Ordering::Release);
                break;
            }
            self.queued.fetch_sub(1, Ordering::AcqRel);
            slot.state.store(PENDING_FREE, Ordering::Release);
            sent += 1;
        }
        sent
    }

    /// Forget every entry. For a forked child: its copy of the parent's
    /// queue holds the parent's ends, which the parent still sends.
    pub(crate) fn clear(&self) {
        for slot in &self.slots {
            slot.state.store(PENDING_FREE, Ordering::Release);
        }
        self.queued.store(0, Ordering::Release);
    }
}

/// Why [`write_frame`] failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameWriteError {
    /// Nothing was written: the stream is intact and the frame can be retried.
    NothingWritten,
    /// Part of the frame went out: the stream's framing is broken and the
    /// connection must not carry another frame.
    Torn,
    /// Nothing was written, because the recorder took nothing for the time
    /// given. The connection must not carry another
    /// frame either: each would wait as long again.
    Stalled,
}

/// System calls issued as traps, which no interposer can reach (macOS).
///
/// dyld skips an image's *own* `__interpose` tuples for that image's calls,
/// but it applies every other image's tuples to them, so a call the shim
/// makes through a libc symbol (`write`, `getpid`, `fstat`, `clock_gettime`,
/// and `__error` for `errno`) enters the hook of any other inserted library
/// that interposes it. From a signal handler that is a deadlock when the hook
/// takes a lock the interrupted code holds: reprobuild's monitor shim takes
/// one in its `write` hook (issue
/// `2026-11-28-on-macos-the-command-trace-shims-signal-context-write-reaches-other-libraries-write-hooks-and-deadlocks-them`).
/// The signal path therefore makes no libc call at all: each system call is
/// issued inline, and its error comes back as the trap's return value, never
/// through `errno`. `syscall(2)` would not do: it is deprecated on macOS and
/// is itself a symbol another library can interpose.
///
/// The BSD convention on both architectures: the call number in `x16` (arm64,
/// `svc #0x80`) or in `rax` within the Unix class `0x2000000` (x86_64,
/// `syscall`), arguments in the C argument registers, and on failure the
/// carry flag set with the errno value in `x0`/`rax`
/// (https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/syscalls.master,
/// https://github.com/apple-oss-distributions/xnu/blob/main/libsyscall/custom/SYS.h).
#[cfg(target_os = "macos")]
mod trap {
    /// `write(int fd, user_addr_t cbuf, user_size_t nbyte)`.
    pub(super) const SYS_WRITE: usize = 4;
    /// `getpid(void)`.
    pub(super) const SYS_GETPID: usize = 20;
    /// `gettimeofday(struct timeval *tp, struct timezone *tzp, uint64_t
    /// *mach_absolute_time)`: the kernel fills `tp` itself
    /// (`bsd/kern/kern_time.c`).
    pub(super) const SYS_GETTIMEOFDAY: usize = 116;
    /// `poll(struct pollfd *fds, u_int nfds, int timeout)`.
    pub(super) const SYS_POLL: usize = 230;
    /// `fstat64(int fd, user_addr_t ub)`: a `struct stat` with 64-bit inode
    /// numbers, the layout `libc::stat` has on this platform.
    pub(super) const SYS_FSTAT64: usize = 339;

    /// Issue system call `nr` with three arguments: `Ok` with its first
    /// return value, or `Err` with the errno value it failed with. Touches no
    /// memory but what the call itself reads or writes, and never `errno`.
    ///
    /// # Safety
    ///
    /// The arguments must be valid for system call `nr`; a pointer argument
    /// must point to memory the call may read or write.
    #[inline(always)]
    pub(super) unsafe fn call3(nr: usize, a0: usize, a1: usize, a2: usize) -> Result<usize, i32> {
        let ret: usize;
        let failed: usize;
        #[cfg(target_arch = "aarch64")]
        // SAFETY: the caller's contract. The kernel returns a second value in
        // x1 and may change x16; both are clobbered here. It sets the carry
        // flag on failure, which `cset` reads.
        unsafe {
            std::arch::asm!(
                "svc #0x80",
                "cset {failed}, cs",
                failed = lateout(reg) failed,
                inlateout("x16") nr => _,
                inlateout("x0") a0 => ret,
                inlateout("x1") a1 => _,
                in("x2") a2,
                options(nostack),
            );
        }
        #[cfg(target_arch = "x86_64")]
        // SAFETY: as above; `syscall` clobbers rcx and r11, and the kernel
        // returns a second value in rdx.
        unsafe {
            std::arch::asm!(
                "syscall",
                "setc {failed:l}",
                "movzx {failed:e}, {failed:l}",
                failed = lateout(reg) failed,
                inlateout("rax") 0x200_0000 | nr => ret,
                in("rdi") a0,
                in("rsi") a1,
                inlateout("rdx") a2 => _,
                lateout("rcx") _,
                lateout("r11") _,
                options(nostack),
            );
        }
        if failed != 0 {
            Err(ret as i32)
        } else {
            Ok(ret)
        }
    }
}

/// A write to the recorder's socket that no hook sees, neither the shim's nor
/// any other library's: the byte count, or the errno value it failed with. On
/// macOS `write(2)` by the trap ([`trap`]); on Linux `syscall(SYS_sendto, …)`,
/// since `LD_PRELOAD` interposes symbols and nobody interposes `syscall`. The
/// Linux call sets `errno`, which is read here and put back as it was.
///
/// Neither raises `SIGPIPE` when the recorder is gone: Linux is asked here,
/// and on macOS the socket was when it connected
/// ([`ah_command_trace_client::io_trait::write_without_sigpipe`]).
unsafe fn raw_send(fd: i32, buf: &[u8]) -> Result<usize, i32> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: a live buffer the kernel only reads.
        unsafe {
            trap::call3(
                trap::SYS_WRITE,
                fd as usize,
                buf.as_ptr() as usize,
                buf.len(),
            )
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _errno = ErrnoGuard::save();
        // SAFETY: a live buffer the kernel only reads.
        let n = unsafe {
            libc::syscall(
                libc::SYS_sendto,
                fd,
                buf.as_ptr(),
                buf.len(),
                libc::MSG_NOSIGNAL,
                std::ptr::null::<libc::sockaddr>(),
                0 as libc::socklen_t,
            )
        };
        if n < 0 {
            // SAFETY: this thread's errno slot.
            Err(unsafe { *errno_location() })
        } else {
            Ok(n as usize)
        }
    }
}

/// This process's pid, from a context that may be a signal handler: the
/// trap on macOS ([`trap`]), `getpid` on Linux.
pub(crate) fn getpid() -> u32 {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: getpid takes no arguments and cannot fail.
        unsafe { trap::call3(trap::SYS_GETPID, 0, 0, 0) }.map_or(0, |pid| pid as u32)
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: getpid cannot fail.
        unsafe { libc::getpid() as u32 }
    }
}

/// `(st_dev, st_ino)` of descriptor `fd`, or `None` when it is not open: what
/// [`ah_command_trace_client::CommandTraceClient::owns_connection_identified_by`]
/// compares, learned from a context that may be a signal handler (the trap
/// on macOS, [`trap`]; `fstat` on Linux, with `errno` put back).
// `dev_t` is `i32` on macOS and `u64` on 64-bit Linux, so the casts are
// needed on one and redundant on the other.
#[allow(clippy::unnecessary_cast)]
pub(crate) fn descriptor_identity(fd: i32) -> Option<(u64, u64)> {
    // SAFETY: an all-zero `stat` is a valid value of the plain C struct.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    #[cfg(target_os = "macos")]
    // SAFETY: the kernel writes one `struct stat` (64-bit inodes) into the
    // local buffer.
    let ok = unsafe {
        trap::call3(
            trap::SYS_FSTAT64,
            fd as usize,
            &mut stat as *mut libc::stat as usize,
            0,
        )
    }
    .is_ok();
    #[cfg(target_os = "linux")]
    let ok = {
        let _errno = ErrnoGuard::save();
        // SAFETY: fstat writes into the local, correctly sized buffer.
        unsafe { libc::fstat(fd, &mut stat) == 0 }
    };
    ok.then_some((stat.st_dev as u64, stat.st_ino as u64))
}

#[cfg(target_os = "linux")]
fn errno_location() -> *mut libc::c_int {
    // SAFETY: glibc's accessor for this thread's errno slot.
    unsafe { libc::__errno_location() }
}

/// Restores the calling thread's `errno` when dropped. A hook that may run in
/// a signal handler holds one across all its own work: the handler
/// interrupted code that may be about to read `errno`, and a failure inside
/// the hook (an `fstat` on a descriptor the program closed) must not show
/// there.
///
/// On macOS it saves nothing: the signal path makes no libc call there
/// ([`trap`]), so nothing it does changes `errno`, and reading it would mean
/// calling `__error`, which another library may interpose.
pub(crate) struct ErrnoGuard(#[cfg(target_os = "linux")] libc::c_int);

impl ErrnoGuard {
    pub(crate) fn save() -> Self {
        #[cfg(target_os = "linux")]
        {
            // SAFETY: this thread's errno slot.
            Self(unsafe { *errno_location() })
        }
        #[cfg(target_os = "macos")]
        {
            Self()
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for ErrnoGuard {
    fn drop(&mut self) {
        // SAFETY: as in `save`.
        unsafe { *errno_location() = self.0 };
    }
}

/// Write one whole `CommandEnd` frame to the non-blocking socket `fd`, waiting
/// at most about `limit` in all for the recorder to take it, however many
/// signals arrive. Nothing more is written once `fd` names something else,
/// because the program closed it during a wait and reused its number. Async-signal-safe, and leaves `errno` as it found it: a
/// signal handler's caller may be about to read it.
pub(crate) fn write_frame(
    fd: i32,
    end: &CommandEnd,
    limit: std::time::Duration,
) -> Result<(), FrameWriteError> {
    let frame: [u8; COMMAND_END_FRAME_LEN] = end.encode_request_frame();
    let mut written = 0usize;
    let mut patience = Patience::new(limit);
    let mut socket = None;
    let mut stalled = false;
    while written != frame.len() {
        // SAFETY: writes from a live stack buffer.
        match unsafe { raw_send(fd, &frame[written..]) } {
            Ok(n) if n != 0 => written += n,
            Err(libc::EINTR) => {}
            Err(libc::EAGAIN) if patience.has_time() => {
                let socket = socket.get_or_insert_with(|| descriptor_identity(fd));
                patience.wait_for_room(fd);
                if descriptor_identity(fd) != *socket {
                    break;
                }
            }
            failed => {
                stalled = failed == Err(libc::EAGAIN);
                break;
            }
        }
    }
    if written == frame.len() {
        Ok(())
    } else if written != 0 {
        Err(FrameWriteError::Torn)
    } else if stalled {
        Err(FrameWriteError::Stalled)
    } else {
        Err(FrameWriteError::NothingWritten)
    }
}

/// How long [`write_frame`] goes on waiting.
///
/// It adds up the time its short waits took by [`now_ns`], the only clock this
/// path has on macOS. That one can be set, so one wait never counts for more
/// than [`LONGEST_COUNTED_NS`], nor for less than nothing.
struct Patience {
    left_ns: u64,
}

const ONE_WAIT_MS: i32 = 100;
const LONGEST_COUNTED_NS: u64 = 1_000_000_000;

impl Patience {
    fn new(limit: std::time::Duration) -> Self {
        Self {
            left_ns: u64::try_from(limit.as_nanos()).unwrap_or(u64::MAX),
        }
    }

    fn has_time(&self) -> bool {
        self.left_ns != 0
    }

    /// Wait a little until `fd` can be written to.
    fn wait_for_room(&mut self, fd: i32) {
        let before = now_ns();
        raw_poll_writable(fd, ONE_WAIT_MS);
        // At least a microsecond, the resolution of the clock on macOS, so
        // that the waits end whatever it says.
        let waited = now_ns().saturating_sub(before).clamp(1_000, LONGEST_COUNTED_NS);
        self.left_ns = self.left_ns.saturating_sub(waited);
    }
}

/// Wait at most `wait_ms` until `fd` can be written to or a signal arrives,
/// by a system call no hook sees ([`raw_send`]).
fn raw_poll_writable(fd: i32, wait_ms: i32) {
    let mut watched = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    #[cfg(target_os = "macos")]
    {
        // SAFETY: one live pollfd, which the kernel fills in.
        let _ = unsafe {
            trap::call3(
                trap::SYS_POLL,
                &raw mut watched as usize,
                1,
                wait_ms as usize,
            )
        };
    }
    #[cfg(target_os = "linux")]
    {
        let _errno = ErrnoGuard::save();
        let mut wait = libc::timespec {
            tv_sec: libc::time_t::from(wait_ms / 1000),
            tv_nsec: libc::c_long::from(wait_ms % 1000) * 1_000_000,
        };
        // SAFETY: one live pollfd and a live timespec, both of which the
        // kernel writes to, and no signal mask.
        unsafe {
            libc::syscall(
                libc::SYS_ppoll,
                &raw mut watched,
                1 as libc::nfds_t,
                &raw mut wait,
                std::ptr::null::<libc::sigset_t>(),
                0usize,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(id: u64, code: u32) -> CommandEnd {
        CommandEnd {
            command_id: id,
            exit_code: code,
            signal: 0,
            end_time_ns: id * 10,
        }
    }

    #[test]
    fn a_child_is_taken_once_with_its_start_time() {
        let table = Box::new(ChildTable::new());
        assert!(table.register(4242, 7));
        assert_eq!(table.take(4242), Some(7));
        assert_eq!(table.take(4242), None);
        assert_eq!(table.take(-1), None);
        assert!(!table.register(0, 1));
    }

    #[test]
    fn colliding_pids_and_holes_are_all_found() {
        let table = Box::new(ChildTable::new());
        let pids: Vec<i32> = (1..=5).map(|k| k * CHILD_SLOTS as i32 + 3).collect();
        for (i, &pid) in pids.iter().enumerate() {
            assert!(table.register(pid, i as u64));
        }
        // A hole in the middle of the probe sequence does not hide later
        // entries.
        assert_eq!(table.take(pids[1]), Some(1));
        assert_eq!(table.take(pids[4]), Some(4));
        assert_eq!(table.take(pids[0]), Some(0));
        // A recycled pid reuses its entry instead of taking a second one.
        assert!(table.register(pids[2], 99));
        assert_eq!(table.take(pids[2]), Some(99));
        assert_eq!(table.take(pids[2]), None);
        assert_eq!(table.take(pids[3]), Some(3));
    }

    #[test]
    fn a_full_child_table_refuses_and_clear_empties_it() {
        let table = Box::new(ChildTable::new());
        for pid in 1..=CHILD_SLOTS as i32 {
            assert!(table.register(pid, 0));
        }
        assert!(!table.register(CHILD_SLOTS as i32 + 1, 0));
        table.clear();
        assert_eq!(table.take(1), None);
        assert!(table.register(CHILD_SLOTS as i32 + 1, 5));
    }

    #[test]
    fn pending_ends_drain_to_their_owner_only_and_stop_at_a_refusal() {
        let pending = Box::new(PendingEnds::new());
        assert!(!pending.any());
        assert!(pending.push(10, &end(1, 1)));
        assert!(pending.push(10, &end(2, 2)));
        assert!(pending.push(20, &end(3, 3)));

        // Another process (a forked child's view) sends nothing.
        assert_eq!(pending.drain(30, |_| true), 0);

        // A refusal keeps the entry queued.
        let mut seen = Vec::new();
        assert_eq!(
            pending.drain(10, |e| {
                seen.push(e.command_id);
                false
            }),
            0
        );
        assert_eq!(seen.len(), 1);

        let mut sent = Vec::new();
        assert_eq!(
            pending.drain(10, |e| {
                sent.push((e.command_id, e.exit_code, e.end_time_ns));
                true
            }),
            2
        );
        sent.sort();
        assert_eq!(sent, vec![(1, 1, 10), (2, 2, 20)]);
        assert!(pending.any(), "process 20's end is still queued");
        assert_eq!(pending.drain(20, |_| true), 1);
        assert!(!pending.any());
    }

    #[test]
    fn a_full_pending_queue_counts_its_drops() {
        let pending = Box::new(PendingEnds::new());
        for i in 0..PENDING_SLOTS as u64 {
            assert!(pending.push(1, &end(i, 0)));
        }
        assert!(!pending.push(1, &end(999, 0)));
        assert_eq!(pending.dropped(), 1);
        pending.clear();
        assert!(!pending.any());
        assert!(pending.push(1, &end(999, 0)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_errno_guard_restores_errno() {
        // SAFETY: this thread's errno slot.
        unsafe { *errno_location() = libc::EAGAIN };
        {
            let _guard = ErrnoGuard::save();
            // SAFETY: fstat of a descriptor that is not open fails with EBADF.
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            assert_ne!(unsafe { libc::fstat(-1, &mut stat) }, 0);
            assert_eq!(unsafe { *errno_location() }, libc::EBADF);
        }
        assert_eq!(unsafe { *errno_location() }, libc::EAGAIN);
    }

    const PATIENT: std::time::Duration = std::time::Duration::from_secs(10);

    extern "C" fn on_signal(_: libc::c_int) {}

    /// A recorder that reads nothing is given up on, also while signals
    /// interrupt the wait: they end after 20 s, and with them a wait that only
    /// they prolong.
    #[test]
    fn signals_do_not_prolong_the_wait_for_room() {
        use std::os::fd::AsRawFd as _;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::time::{Duration, Instant};

        let (ours, _theirs) = std::os::unix::net::UnixStream::pair().expect("socket pair");
        ours.set_nonblocking(true).expect("nonblocking");
        while std::io::Write::write(&mut &ours, &[0; COMMAND_END_FRAME_LEN]).is_ok() {}
        while std::io::Write::write(&mut &ours, &[0]).is_ok() {}
        // SAFETY: installs a handler that does nothing, for a signal nothing
        // else in this test binary uses.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            assert_eq!(
                libc::sigaction(libc::SIGUSR2, &raw const action, std::ptr::null_mut()),
                0
            );
        }
        let done = Arc::new(AtomicBool::new(false));
        let signals_done = Arc::clone(&done);
        // SAFETY: names the calling thread, which outlives the one below.
        let waiting = unsafe { libc::pthread_self() } as usize;
        let signals_end = Duration::from_secs(20);
        let signals = std::thread::spawn(move || {
            let end = Instant::now() + signals_end;
            while !signals_done.load(Ordering::Relaxed) && Instant::now() < end {
                // SAFETY: the thread is alive until this one is joined.
                unsafe { libc::pthread_kill(waiting as libc::pthread_t, libc::SIGUSR2) };
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let limit = Duration::from_millis(500);
        let start = Instant::now();
        let result = write_frame(ours.as_raw_fd(), &end(1, 0), limit);
        let waited = start.elapsed();
        done.store(true, Ordering::Relaxed);
        signals.join().expect("the signalling thread");
        assert_eq!(result, Err(FrameWriteError::Stalled));
        assert!(
            waited < signals_end,
            "signals prolonged the wait to {waited:?}"
        );
        assert!(waited >= limit / 2, "gave up after {waited:?}");
    }

    /// The program closes the connection during the wait and opens a file that
    /// gets its number: the frame is not written there.
    #[test]
    fn a_descriptor_replaced_during_the_wait_is_left_alone() {
        use std::os::fd::{AsRawFd as _, IntoRawFd as _};
        use std::time::Duration;

        let (ours, _theirs) = std::os::unix::net::UnixStream::pair().expect("socket pair");
        ours.set_nonblocking(true).expect("nonblocking");
        while std::io::Write::write(&mut &ours, &[0; COMMAND_END_FRAME_LEN]).is_ok() {}
        while std::io::Write::write(&mut &ours, &[0]).is_ok() {}
        let ours = ours.into_raw_fd();
        let file = tempfile::tempfile().expect("the program's file");
        let descriptor = file.as_raw_fd();
        let program = std::thread::spawn(move || {
            // The buffer is full, so the first attempt finds no room; a second
            // is ample for it, also on a busy host.
            std::thread::sleep(Duration::from_secs(1));
            // SAFETY: replaces a descriptor this test owns.
            assert_eq!(unsafe { libc::dup2(descriptor, ours) }, ours);
        });
        let result = write_frame(ours, &end(1, 0), PATIENT);
        program.join().expect("the program's thread");
        assert_eq!(result, Err(FrameWriteError::NothingWritten));
        assert_eq!(file.metadata().expect("the file").len(), 0);
        // SAFETY: closes a descriptor this test owns.
        unsafe { libc::close(ours) };
    }

    #[test]
    fn a_frame_is_written_whole_and_a_closed_peer_reports_nothing_written() {
        let mut fds = [0; 2];
        // SAFETY: socketpair into a local array.
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) },
            0
        );
        let e = end(77, 3);
        assert_eq!(write_frame(fds[0], &e, PATIENT), Ok(()));
        let mut buf = [0u8; COMMAND_END_FRAME_LEN];
        // SAFETY: reads into a local buffer from a descriptor this test owns.
        let n = unsafe { libc::read(fds[1], buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        assert_eq!(n as usize, COMMAND_END_FRAME_LEN);
        assert_eq!(buf, e.encode_request_frame());

        // SAFETY: closes descriptors this test owns.
        unsafe { libc::close(fds[1]) };
        // Rust's runtime ignores SIGPIPE, so this says nothing about the
        // signal; tests/recorder_ends_first.rs does.
        assert_eq!(
            write_frame(fds[0], &e, PATIENT),
            Err(FrameWriteError::NothingWritten)
        );
        // SAFETY: as above.
        unsafe { libc::close(fds[0]) };
    }

    /// The signal-path helpers agree with the libc calls they replace.
    #[test]
    fn the_signal_path_helpers_agree_with_libc() {
        // SAFETY: getpid cannot fail.
        assert_eq!(getpid(), unsafe { libc::getpid() } as u32);

        let wall = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let ours = now_ns();
        assert!(
            ours.abs_diff(wall) < 1_000_000_000,
            "now_ns {ours} is not within 1 s of SystemTime::now {wall}"
        );

        let file = tempfile::tempfile().expect("a temporary file");
        let fd = std::os::unix::io::AsRawFd::as_raw_fd(&file);
        // SAFETY: fstat into a local buffer, of a descriptor this test owns.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::fstat(fd, &mut stat) }, 0);
        #[allow(clippy::unnecessary_cast)]
        let expected = (stat.st_dev as u64, stat.st_ino as u64);
        assert_eq!(descriptor_identity(fd), Some(expected));
        assert_eq!(descriptor_identity(-1), None);
    }

    /// A failed write reports its errno value and leaves `errno` as it was.
    #[test]
    fn a_failed_raw_send_returns_its_errno_and_leaves_errno_alone() {
        // SAFETY: this thread's errno slot.
        #[cfg(target_os = "macos")]
        let errno = unsafe { libc::__error() };
        #[cfg(target_os = "linux")]
        let errno = errno_location();
        // SAFETY: as above.
        unsafe { *errno = libc::EAGAIN };
        // SAFETY: a write to a descriptor that is not open.
        assert_eq!(unsafe { raw_send(-1, b"x") }, Err(libc::EBADF));
        assert_eq!(descriptor_identity(-1), None);
        // SAFETY: as above.
        assert_eq!(unsafe { *errno }, libc::EAGAIN);
    }
}
