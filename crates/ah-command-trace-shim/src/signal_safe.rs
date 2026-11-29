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
//! compare-and-swap, and a raw `write(2)` loop. Nothing in this module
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

/// Nanoseconds since the Unix epoch. `SystemTime::now` is `clock_gettime`,
/// which is async-signal-safe.
pub(crate) fn now_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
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
}

/// `write(2)` that no hook sees, neither the shim's nor any other library's:
/// the system call itself. Returns the byte count, or -1 with `errno` set.
///
/// On Linux that is `syscall(SYS_write, …)`: `LD_PRELOAD` interposes symbols,
/// and nobody interposes `syscall`.
///
/// On macOS `libc::write` is not enough. dyld skips an image's *own*
/// `__interpose` tuples for that image's calls, but it applies every other
/// image's tuples to them, so the shim's `write` enters the `write` hook of
/// any other inserted library. From a signal handler that is a deadlock when
/// the hook takes a lock the interrupted code holds (reprobuild's monitor
/// shim does: issue
/// `2026-11-28-on-macos-the-command-trace-shims-signal-context-write-reaches-other-libraries-write-hooks-and-deadlocks-them`).
/// `syscall(2)` is deprecated on macOS and is itself an interposable symbol,
/// so the trap is issued inline: no call leaves this function, and no
/// `__interpose` tuple can reach it. The BSD convention on both
/// architectures: the call number (`SYS_write` = 4, in the Unix class
/// `0x2000000` on x86_64) in `x16`/`rax`, arguments in the C argument
/// registers, and on failure the carry flag set with the errno value in
/// `x0`/`rax`
/// (https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/syscalls.master,
/// https://github.com/apple-oss-distributions/xnu/blob/main/libsyscall/custom/SYS.h).
unsafe fn raw_write(fd: i32, buf: &[u8]) -> isize {
    #[cfg(target_os = "linux")]
    {
        unsafe { libc::syscall(libc::SYS_write, fd, buf.as_ptr(), buf.len()) as isize }
    }
    #[cfg(target_os = "macos")]
    {
        const SYS_WRITE: usize = 4;
        let ret: usize;
        let failed: usize;
        #[cfg(target_arch = "aarch64")]
        // SAFETY: the write trap with a live buffer; the kernel reads only
        // `buf`. It returns a second value in x1, clobbered here, and sets
        // the flags, which `cset` reads.
        unsafe {
            std::arch::asm!(
                "svc #0x80",
                "cset {failed}, cs",
                failed = lateout(reg) failed,
                inlateout("x16") SYS_WRITE => _,
                inlateout("x0") fd as usize => ret,
                inlateout("x1") buf.as_ptr() => _,
                in("x2") buf.len(),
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
                inlateout("rax") 0x200_0000 | SYS_WRITE => ret,
                in("rdi") fd as usize,
                in("rsi") buf.as_ptr(),
                inlateout("rdx") buf.len() => _,
                lateout("rcx") _,
                lateout("r11") _,
                options(nostack),
            );
        }
        if failed != 0 {
            // SAFETY: this thread's errno slot.
            unsafe { *errno_location() = ret as libc::c_int };
            return -1;
        }
        ret as isize
    }
}

fn errno_location() -> *mut libc::c_int {
    #[cfg(target_os = "linux")]
    {
        unsafe { libc::__errno_location() }
    }
    #[cfg(not(target_os = "linux"))]
    {
        unsafe { libc::__error() }
    }
}

/// Restores the calling thread's `errno` when dropped. A hook that may run in
/// a signal handler holds one across all its own work: the handler
/// interrupted code that may be about to read `errno`, and a failure inside
/// the hook (an `fstat` on a descriptor the program closed) must not show
/// there.
pub(crate) struct ErrnoGuard(libc::c_int);

impl ErrnoGuard {
    pub(crate) fn save() -> Self {
        // SAFETY: this thread's errno slot.
        Self(unsafe { *errno_location() })
    }
}

impl Drop for ErrnoGuard {
    fn drop(&mut self) {
        // SAFETY: as in `save`.
        unsafe { *errno_location() = self.0 };
    }
}

/// Write one whole `CommandEnd` frame to `fd`, retrying on `EINTR` and short
/// writes. Async-signal-safe, and leaves `errno` as it found it: a signal
/// handler's caller may be about to read it.
pub(crate) fn write_frame(fd: i32, end: &CommandEnd) -> Result<(), FrameWriteError> {
    let frame: [u8; COMMAND_END_FRAME_LEN] = end.encode_request_frame();
    let errno = errno_location();
    // SAFETY: `errno` is this thread's errno slot.
    let saved_errno = unsafe { *errno };
    let mut written = 0usize;
    let result = loop {
        if written == frame.len() {
            break Ok(());
        }
        // SAFETY: writes from a live stack buffer.
        let n = unsafe { raw_write(fd, &frame[written..]) };
        if n > 0 {
            written += n as usize;
            continue;
        }
        // SAFETY: as above.
        if n < 0 && unsafe { *errno } == libc::EINTR {
            continue;
        }
        break Err(if written == 0 {
            FrameWriteError::NothingWritten
        } else {
            FrameWriteError::Torn
        });
    };
    // SAFETY: as above.
    unsafe { *errno = saved_errno };
    result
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

    #[test]
    fn a_frame_is_written_whole_and_a_closed_peer_reports_nothing_written() {
        let mut fds = [0; 2];
        // SAFETY: socketpair into a local array.
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) },
            0
        );
        let e = end(77, 3);
        assert_eq!(write_frame(fds[0], &e), Ok(()));
        let mut buf = [0u8; COMMAND_END_FRAME_LEN];
        // SAFETY: reads into a local buffer from a descriptor this test owns.
        let n = unsafe { libc::read(fds[1], buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        assert_eq!(n as usize, COMMAND_END_FRAME_LEN);
        assert_eq!(buf, e.encode_request_frame());

        // SAFETY: closes descriptors this test owns.
        unsafe { libc::close(fds[1]) };
        // SIGPIPE would end the test process; the shim's callers run inside
        // programs that decide that for themselves.
        // SAFETY: ignoring SIGPIPE for this test process only.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
        assert_eq!(
            write_frame(fds[0], &e),
            Err(FrameWriteError::NothingWritten)
        );
        // SAFETY: as above.
        unsafe { libc::close(fds[0]) };
    }
}
