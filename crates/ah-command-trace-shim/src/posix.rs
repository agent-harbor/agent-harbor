// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared POSIX functionality for command trace interposition

#![allow(clippy::too_many_arguments)] // libc interpose signatures exceed clippy thresholds

use crate::command_relay::{RelayConfig, spawner};
use crate::core::{self, ShimState};
#[cfg(target_os = "macos")]
use crate::hook_safe_io::HookSafeIO;
use crate::passthrough::{EnvBuffers, PassthroughConfig, RewriteBuffers, SudoInterceptConfig};
use crate::recorder_pause::RecorderPause;
use crate::signal_safe::{self, ChildTable, FrameWriteError, PendingEnds};
use ah_command_trace_client::{ClientConfig, CommandTraceClient};
use ah_command_trace_proto::{
    CommandChunk, CommandEnd, CommandStart, UNATTRIBUTED_COMMAND_ID, command_id_for_pid,
};
#[cfg(target_os = "linux")]
use ah_command_trace_proto::{REPORTS_END_SECCOMP_FILTER, ReportsEnd};
use std::cell::{Cell, RefCell};
use std::ffi::{CStr, OsString, c_void};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

/// Concrete `SocketIO` implementation the shim uses on this platform.
///
/// macOS uses a direct-`libc::write` adapter so the trace path stays inside
/// the hook-safe set of syscalls. Other Unixes use the stock client IO.
#[cfg(target_os = "macos")]
type ShimIO = HookSafeIO;
#[cfg(not(target_os = "macos"))]
type ShimIO = ah_command_trace_client::io_trait::StandardIO;

pub(crate) fn make_shim_io() -> ShimIO {
    #[cfg(target_os = "macos")]
    {
        HookSafeIO
    }
    #[cfg(not(target_os = "macos"))]
    {
        ah_command_trace_client::io_trait::StandardIO
    }
}

extern "C" {
    static mut environ: *mut *mut libc::c_char;
}

/// This process's environment block, `environ`, as the exec veto reads it
/// for an `execv`/`execvp`, which pass it on.
///
/// # Safety
///
/// The block must not be changed while the caller reads it.
pub unsafe fn environment_block() -> *const *const libc::c_char {
    // SAFETY: reading the pointer itself; the caller reads what it points to.
    unsafe { environ as *const *const libc::c_char }
}

// Macro to convert i32 to usize only on macOS to avoid unnecessary conversion warnings on Linux
#[cfg(target_os = "macos")]
macro_rules! macos_i32_to_usize {
    ($expr:expr) => {
        $expr as usize
    };
}

#[cfg(not(target_os = "macos"))]
macro_rules! macos_i32_to_usize {
    ($expr:expr) => {
        $expr
    };
}

thread_local! {
    static IN_TRACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// Per-thread connection to the command trace server.
    ///
    /// The shim deliberately avoids a process-wide `static Mutex<Option<
    /// CommandTraceClient<...>>>`. Two hazards motivate that:
    ///
    /// 1. **Fork-mutex deadlock.** Any thread holding such a mutex at the
    ///    moment of `fork()` leaves the child with a `pthread_mutex_t`
    ///    that is locked but ownerless. The child blocks forever on the
    ///    next `lock()`. A `thread_local` has no shared state to inherit
    ///    in a hazardous way: only the forking thread's slot survives
    ///    into the child, and we re-establish it on the next access by
    ///    detecting the PID mismatch.
    /// 2. **Concurrent-writer framing corruption.** The wire protocol is
    ///    `[u32 len][N body bytes]` over `AF_UNIX SOCK_STREAM`. The
    ///    kernel does not atomically deliver multi-byte writes from
    ///    concurrent writers on a stream socket; framing would interleave
    ///    without serialization. One connection per thread means exactly
    ///    one writer per fd, so serialization is implicit.
    static CLIENT: RefCell<ThreadClient> = const {
        RefCell::new(ThreadClient { owner_pid: 0, client: None, broken: false })
    };

    /// Whether this thread has accessed [`CLIENT`] (from [`with_client`] or
    /// [`adopt_connection_in_forked_child`]); see [`client_touched`].
    ///
    /// `CLIENT` has a destructor, so the first access on a thread registers
    /// it with the C library (`__cxa_thread_atexit_impl`), which allocates
    /// and takes the dynamic loader's lock. A hook that may run in a signal
    /// handler, or that runs on threads that never report anything, touches
    /// `CLIENT` only once this is set, i.e. once that registration is behind
    /// it. A `Cell<bool>` with a constant initialiser needs no registration
    /// of its own.
    static CLIENT_TOUCHED: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread's [`CLIENT`] slot has been accessed, so that its
/// destructor is registered already and another access registers nothing.
///
/// Until it is, the slot holds its initial value (no connection,
/// `owner_pid` 0), which is what the hooks that only *look* at it (`close`,
/// `dup2`, `dup3`, `close_range`, `closefrom`) can answer from without
/// touching it. They must not be the first access: glibc's
/// `__cxa_thread_atexit_impl` locks `GL(dl_load_lock)` to find the object
/// the destructor belongs to
/// (<https://sourceware.org/git/?p=glibc.git;a=blob;f=stdlib/cxa_thread_atexit_impl.c>,
/// `__rtld_lock_lock_recursive (GL(dl_load_lock))`), and `dlopen` holds that
/// lock for the whole of a library's constructors. A constructor that starts
/// a thread and waits for it (LTTng-UST's, loaded by CoreCLR, waits for its
/// listener threads, which `close` a socket first) then waits for ever on a
/// thread that waits for the loader lock. Threads that report something
/// connect, which needs the slot; only they pay the registration.
/// @spec specs/Command-Execution-Tracing.md § "2. Fail-Open Connection Strategy"
fn client_touched() -> bool {
    CLIENT_TOUCHED.try_with(Cell::get).unwrap_or(false)
}

/// Record that this thread has accessed [`CLIENT`] (see [`client_touched`]).
fn note_client_touched() {
    let _ = CLIENT_TOUCHED.try_with(|touched| touched.set(true));
}

struct ThreadClient {
    /// PID of the process that opened `client`. Zero before first use.
    /// If `getpid()` ever differs from this value we are in a forked
    /// child: the fd inside `client` is shared with the parent and unsafe
    /// to write to, so we drop it and reconnect from scratch.
    owner_pid: u32,
    client: Option<CommandTraceClient<ShimIO>>,
    /// A frame went out only in part (see [`FrameWriteError::Torn`]): the
    /// stream's framing is lost, so the connection must not carry anything
    /// more. Set where dropping the client is not allowed (a signal
    /// handler); the next [`with_client`] drops it and reconnects.
    broken: bool,
}

/// How long the program waits for a recorder that does nothing: to take a
/// connection, to answer its handshake, or to take one report. Long enough for
/// a recorder on an overloaded host, since a report given up on is a gap in the
/// recording.
/// @spec specs/Command-Execution-Tracing.md § "2. Fail-Open Connection Strategy"
const RECORDER_PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);

/// Begun when a wait of [`RECORDER_PATIENCE`] ran out; no thread connects
/// while it holds.
static RECORDER_PAUSE: RecorderPause = RecorderPause::new();

/// The same for [`connection_for_forked_child`], whose shorter wait says less
/// about the recorder and must not silence the threads' own connections.
static FORK_CONNECTION_PAUSE: RecorderPause = RecorderPause::new();

/// A handshake was answered.
fn recorder_answered() {
    RECORDER_PAUSE.end();
    FORK_CONNECTION_PAUSE.end();
}

/// Puts the program's `errno` back when dropped: a report that failed must not
/// change what the program reads after a call of its own that succeeded.
struct ProgramErrno(libc::c_int);

impl ProgramErrno {
    fn save() -> Self {
        Self(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }
}

impl Drop for ProgramErrno {
    fn drop(&mut self) {
        crate::exec_veto::fail_with(self.0);
    }
}

/// Where the recorder connection is moved once it is open, so that a
/// program's own descriptors (`exec 3>file`, the socket ssh opens right after
/// `closefrom(3)`) rarely land on it. Ownership does not rest on this: the
/// client checks what its descriptor names before every use.
const RECORDER_FD_FLOOR: i32 = 1000;

/// The program closed or replaced descriptors `first..=last` through a hooked
/// call. If this thread's recorder connection is among them, forget it: the
/// descriptor is already gone or the program's, so the client must not close
/// it (its `Drop` checks), and the next event reconnects. Other threads'
/// connections are caught by the same check when they next use them.
///
/// Only in the process that opened the connection. In a child forked or
/// vforked from it (CPython's `subprocess` closes inherited descriptors with
/// `close_range` in a `vfork` child) the client is the parent's: a vforked
/// child runs on the parent's memory, so dropping it there would take the
/// parent's connection away and leak its descriptor. A forked child's copy
/// is dropped by its first `with_client`, whose `Drop` checks the identity
/// first. What runs here is `getpid`, and at most `fstat` and `close` from
/// that `Drop`: nothing that locks or allocates.
///
/// A thread that never accessed `CLIENT` has no connection to forget, and
/// must not make this its first access ([`client_touched`]): the hook runs on
/// every thread that closes a descriptor, LTTng-UST's listener threads among
/// them, which close a socket while the thread that started them still holds
/// the loader lock.
fn forget_client_in(first: i32, last: i32) {
    // A silent process never uses its connection again.
    if crate::silence::is_silent() || !client_touched() {
        return;
    }
    let me = signal_safe::getpid();
    let _ = CLIENT.try_with(|cell| {
        // Borrowed further up this thread's stack means the call came from
        // the client itself (closing its own descriptor); nothing to forget.
        if let Ok(mut tc) = cell.try_borrow_mut() {
            if tc.owner_pid == me
                && tc.client.as_ref().is_some_and(|c| (first..=last).contains(&c.raw_handle()))
            {
                tc.client = None;
            }
        }
    });
}

/// `false` in a child forked or vforked from the process this thread's
/// connection belongs to, before the child connected itself. Such a child
/// must not change the shim's state: after `vfork` it is the parent's.
///
/// `true` on a thread that never accessed `CLIENT` ([`client_touched`]): its
/// slot still has `owner_pid` 0, and reading it would register the slot's
/// destructor (a `vfork` child runs on its parent's thread, so it sees that
/// thread's flag and slot alike).
#[cfg(target_os = "linux")]
fn in_connection_owning_process() -> bool {
    if crate::silence::is_silent() {
        return false;
    }
    if !client_touched() {
        return true;
    }
    let me = unsafe { libc::getpid() } as u32;
    CLIENT
        .try_with(|cell| {
            cell.try_borrow()
                .map(|tc| tc.owner_pid == 0 || tc.owner_pid == me)
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

/// PID of the process that already self-reported. Lets us send exactly
/// one self-`CommandStart` per process even though every thread maintains
/// its own connection. After fork the inherited value is the parent's pid,
/// so the first child thread loses the equality check and self-reports for
/// the child.
static SELF_REPORTED_PID: AtomicU32 = AtomicU32::new(0);

pub(crate) struct TraceGuard;

impl TraceGuard {
    pub(crate) fn try_enter() -> Option<Self> {
        // `try_with` instead of `with`: during thread shutdown the TLS slot
        // may already be destroyed. A hook firing then (e.g. from a
        // destructor that writes to stderr) would otherwise panic with
        // AccessError. `try_with` returns Err and we just fail open.
        let already_in_trace = IN_TRACE.try_with(|c| c.get()).unwrap_or(true);
        if already_in_trace {
            return None;
        }
        if IN_TRACE.try_with(|c| c.set(true)).is_err() {
            return None;
        }
        Some(Self)
    }
}

impl Drop for TraceGuard {
    fn drop(&mut self) {
        // Same reasoning as `try_enter`: ignore TLS-destroyed errors here so
        // a hook firing on a dying thread does not panic during unwind.
        let _ = IN_TRACE.try_with(|c| c.set(false));
    }
}

/// The children this process started (by `fork`, `posix_spawn` or
/// `posix_spawnp`) and has not reaped, with their start times, so the wait
/// hooks report the end of those only.
///
/// Lock-free and fixed-size (see [`ChildTable`]): the wait hooks run inside
/// `SIGCHLD` handlers, where neither a lock nor an allocation is allowed, and
/// the `fork` hook's child must not inherit a lock in a locked state.
/// @spec specs/Command-Execution-Tracing.md § "9. Signal-context safety"
static SPAWNED_CHILDREN: ChildTable = ChildTable::new();

/// `CommandEnd`s produced where they could not be sent: a wait hook on a
/// thread with no connection of its own, or one that interrupted this
/// thread's own trace traffic. Drained by the next hook that holds a usable
/// connection (see [`drain_pending_ends`]).
/// @spec specs/Command-Execution-Tracing.md § "9. Signal-context safety"
static PENDING_ENDS: PendingEnds = PendingEnds::new();

/// The recorder's socket path, or `None` if the shim is not Ready. Takes no
/// lock (`core::ready_socket_path`), so neither a state mutex left locked in
/// a forked child nor another thread's `fork` holding it keeps a thread from
/// connecting.
fn shim_socket_path() -> Option<&'static str> {
    crate::core::ready_socket_path()
}

/// Look up the stream type (stdout/stderr) for an fd. Returns `None` when
/// the fd is not traced or the shim is not Ready.
fn lookup_fd_stream(fd: i32) -> Option<crate::core::StreamType> {
    let state_mutex = crate::core::get_or_initialize_shim_state()?;
    let state = state_mutex.try_lock().ok()?;
    if let ShimState::Ready { fd_table, .. } = &*state {
        fd_table.get(&fd).copied()
    } else {
        None
    }
}

/// Snapshot a clone of the current shim state for diagnostic
/// `log_message` calls. Returns `None` when the state isn't accessible.
fn current_shim_state() -> Option<ShimState> {
    let state_mutex = crate::core::get_or_initialize_shim_state()?;
    let state = state_mutex.try_lock().ok()?;
    Some(state.clone())
}

/// Run `f` with this thread's connected client, establishing the
/// connection lazily on first use and after fork. No-ops (instead of
/// recursing or blocking) when the trace path is re-entered through our
/// own hooked syscalls, when the shim is not Ready, or when the
/// connection cannot be established.
///
/// When `f` could not send, the connection is dropped: its recorder is gone,
/// or a frame went out only in part. The failure is logged only when
/// `AH_CMDTRACE_LOG` asks for it: the program's stderr may be captured, reused
/// for a file, or a pipe nobody reads any more. The next event connects again,
/// unless the recorder did nothing for [`RECORDER_PATIENCE`]: then no event
/// connects until [`RECORDER_PAUSE`] ends.
/// @spec specs/Command-Execution-Tracing.md § "2. Fail-Open Connection Strategy"
fn with_client<F, E>(f: F)
where
    F: FnOnce(&mut CommandTraceClient<ShimIO>) -> Result<(), E>,
    E: Into<ah_command_trace_client::Error>,
{
    if crate::silence::is_silent() {
        return;
    }
    let _errno = ProgramErrno::save();
    // Recursion guard. Inner writes go through libc::write which is
    // hooked; without this every trace event would recurse infinitely.
    let _trace_guard = match TraceGuard::try_enter() {
        Some(g) => g,
        None => return,
    };

    // A thread that has no connection yet and would not open one (no
    // recorder, or the child of a multithreaded fork, both checked below in
    // the same order) does nothing here; it must not register `CLIENT`'s
    // destructor just to find that out (see `client_touched`).
    if !client_touched()
        && (crate::fork_window::in_child_of_threaded_parent() || shim_socket_path().is_none())
    {
        return;
    }

    // `try_with` instead of `with`: during thread shutdown the CLIENT
    // slot may already be destroyed, in which case any access panics with
    // AccessError. We treat that as "no client available" and fail open.
    let _ = CLIENT.try_with(|cell| {
        // If this thread is already inside the borrow further up the stack
        // (recursive call we didn't catch via TraceGuard for some reason),
        // bail rather than panicking on RefCell re-borrow.
        let mut tc = match cell.try_borrow_mut() {
            Ok(tc) => tc,
            Err(_) => return,
        };
        // From here on a hook in a signal handler on this thread may borrow
        // `CLIENT` without allocating (see `CLIENT_TOUCHED`).
        note_client_touched();

        // Detect post-fork. The inherited fd is shared with the parent;
        // writing to it would interleave with the parent's traffic at byte
        // granularity and corrupt the framed protocol. Dropping the client
        // closes the child's copy of the fd; the parent's fd is unaffected.
        let me = unsafe { libc::getpid() } as u32;
        if tc.owner_pid != me {
            tc.client = None;
            tc.owner_pid = me;
            tc.broken = false;
        }

        // The program may have closed the connection behind our back
        // (`closefrom`/`close_range`, which ssh and most daemons call at
        // startup, a raw syscall, a `dup2` over it) and reused the number
        // for its own socket. The client checks what the descriptor names;
        // a detached one is dropped without being touched, and the event
        // goes out on a fresh connection instead.
        if tc.client.as_mut().is_some_and(|c| !c.owns_connection()) {
            tc.client = None;
        }
        // A frame torn by a signal-context send (see `ThreadClient::broken`)
        // ended this connection's usefulness; drop it here, where that may
        // allocate and close.
        if tc.broken {
            tc.client = None;
            tc.broken = false;
        }

        // A child forked from a multithreaded process, before it execs, does
        // not connect: connecting builds a configuration and a self-report
        // from the environment, which is no place for a process that may have
        // inherited locks nothing will release. It uses the connection its
        // parent opened for it in `my_fork`, or sends nothing.
        // @spec specs/Command-Execution-Tracing.md § "1. Self-Reporting Shim Initialization"
        if tc.client.is_none() && crate::fork_window::in_child_of_threaded_parent() {
            return;
        }

        if tc.client.is_none() {
            let socket_path = match shim_socket_path() {
                Some(p) => p,
                None => return,
            };
            if RECORDER_PAUSE.holds(signal_safe::now_ns()) {
                return;
            }
            let config =
                match ClientConfig::builder("ah-command-trace-shim", env!("CARGO_PKG_VERSION"))
                    .descriptor_floor(RECORDER_FD_FLOOR)
                    .read_timeout(RECORDER_PATIENCE)
                    .write_timeout(RECORDER_PATIENCE)
                    .build()
                {
                    Ok(c) => c,
                    Err(_) => return,
                };
            let mut client = match CommandTraceClient::connect(
                Path::new(socket_path),
                &config,
                make_shim_io(),
            ) {
                Ok(c) => {
                    recorder_answered();
                    c
                }
                Err(e) => {
                    pause_after_timeout(&e);
                    if let Some(state) = current_shim_state() {
                        core::log_message(
                            &state,
                            &format!("Connection attempt failed (will retry): {}", e),
                        );
                    }
                    return;
                }
            };

            // Self-report exactly once per process. Loser of the CAS
            // observes its own pid and skips. After fork, the inherited
            // value is the parent's pid: the first child thread that
            // reaches here swaps to its own pid and self-reports.
            let prev = SELF_REPORTED_PID.swap(me, Ordering::Relaxed);
            if prev != me {
                if let Err(e) = client.send_command_start(build_self_command_start()) {
                    pause_after_timeout(&e);
                    if let Some(state) = current_shim_state() {
                        core::log_message(
                            &state,
                            &format!("Failed to self-report CommandStart: {}", e),
                        );
                    }
                    // The next connection reports it.
                    let _ = SELF_REPORTED_PID.compare_exchange(
                        me,
                        0,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    );
                    return;
                }
            }

            if let Some(state) = current_shim_state() {
                core::log_message(&state, "Command trace client initialized (self-reported)");
            }
            tc.client = Some(client);
        }

        // Ends a wait hook could not send where it ran go out first, on
        // whichever thread next holds a connection.
        drain_pending_ends(&mut tc, me);
        if tc.broken {
            tc.client = None;
            tc.broken = false;
            return;
        }

        let Some(client) = tc.client.as_mut() else {
            return;
        };
        if let Err(e) = f(client) {
            let e = e.into();
            tc.client = None;
            pause_after_timeout(&e);
            if let Some(state) = current_shim_state() {
                core::log_message(&state, &format!("Failed to send a report: {}", e));
            }
        }
    });
}

/// Leave the recorder alone for a while if `error` says that a wait of
/// [`RECORDER_PATIENCE`] ran out.
fn pause_after_timeout(error: &ah_command_trace_client::Error) {
    if ah_command_trace_client::recorder_timed_out(error) {
        RECORDER_PAUSE.begin(signal_safe::now_ns(), RECORDER_PATIENCE);
    }
}

/// Send every `CommandEnd` this process has queued in [`PENDING_ENDS`] over
/// `tc`'s connection, as stack-built frames sent without libc's `write`.
///
/// Async-signal-safe: it allocates nothing, takes no lock and never connects
/// (the ownership check is one `fstat`), and on macOS it makes no libc call,
/// so no other library's hook runs: the `fstat` and the `write` are traps
/// ([`signal_safe::descriptor_identity`], `signal_safe::write_frame`). The
/// caller holds `tc` mutably and is
/// inside a [`TraceGuard`], so no other frame on this connection is in
/// flight. A frame that went out only in part, or that the recorder did not
/// take in time, marks the connection broken; its end stays queued and is sent
/// again on the next connection.
fn drain_pending_ends(tc: &mut ThreadClient, me: u32) {
    if !PENDING_ENDS.any() || tc.broken || tc.owner_pid != me {
        return;
    }
    let Some(client) = tc.client.as_mut() else {
        return;
    };
    if !client.owns_connection_identified_by(signal_safe::descriptor_identity) {
        return;
    }
    let fd = client.raw_handle();
    let mut broken = None;
    PENDING_ENDS.drain(me, |end| {
        match signal_safe::write_frame(fd, end, RECORDER_PATIENCE) {
            Ok(()) => true,
            Err(FrameWriteError::NothingWritten) => false,
            Err(why @ (FrameWriteError::Torn | FrameWriteError::Stalled)) => {
                broken = Some(why);
                false
            }
        }
    });
    if let Some(why) = broken {
        tc.broken = true;
        if why == FrameWriteError::Stalled {
            RECORDER_PAUSE.begin(signal_safe::now_ns(), RECORDER_PATIENCE);
        }
    }
}

/// Run `f` with this thread's [`ThreadClient`], if a hook that may be running
/// in a signal handler may use it: never as the first access to `CLIENT`, and
/// never inside a trace operation on this thread. The signal-context
/// counterpart of [`with_client`]: it never connects, allocates, locks or
/// reads the environment. `f` gets the calling process's pid too.
/// @spec specs/Command-Execution-Tracing.md § "9. Signal-context safety"
fn with_client_signal_safe(f: impl FnOnce(&mut ThreadClient, u32)) {
    if crate::silence::is_silent() {
        return;
    }
    // Never the first access to `CLIENT` on this thread (it would register
    // the slot's destructor, which allocates).
    if !client_touched() {
        return;
    }
    // Inside a trace operation on this thread (the signal interrupted one, or
    // this is a nested hook), a frame may be half-written on this thread's
    // connection: leave the queue to the next trace operation, on any thread,
    // which drains it before its own event.
    let Some(_trace_guard) = TraceGuard::try_enter() else {
        return;
    };
    let me = signal_safe::getpid();
    let _ = CLIENT.try_with(|cell| {
        if let Ok(mut tc) = cell.try_borrow_mut() {
            f(&mut tc, me);
        }
    });
}

/// Send the queued `CommandEnd`s over this thread's existing connection, if
/// it has a usable one (see [`with_client_signal_safe`]), so the hooks of
/// async-signal-safe functions (the wait family, `_exit`) may call it from a
/// signal handler. Ends it cannot send stay queued for the next
/// [`with_client`] on any thread of this process.
/// @spec specs/Command-Execution-Tracing.md § "9. Signal-context safety"
fn flush_pending_ends_signal_safe() {
    if !PENDING_ENDS.any() {
        return;
    }
    with_client_signal_safe(drain_pending_ends);
}

/// Queue the end of process `pid` with wait status `status` and send it if
/// this thread can do so safely. Stopped/continued statuses are ignored.
/// Async-signal-safe.
fn queue_command_end(pid: libc::pid_t, status: libc::c_int) {
    let Some((exit_code, signal)) = decode_terminal_status(status) else {
        return;
    };
    let end = CommandEnd {
        command_id: u32::try_from(pid).map_or(UNATTRIBUTED_COMMAND_ID, command_id_for_pid),
        exit_code,
        signal,
        end_time_ns: signal_safe::now_ns(),
    };
    let me = signal_safe::getpid();
    // Lost only when the queue is full; `PendingEnds` counts the drop.
    let _ = PENDING_ENDS.push(me, &end);
    flush_pending_ends_signal_safe();
}

/// `(exit_code, signal)` of a terminal wait status, `None` for a stopped or
/// continued one.
fn decode_terminal_status(status: libc::c_int) -> Option<(u32, u32)> {
    if libc::WIFEXITED(status) {
        Some((libc::WEXITSTATUS(status) as u32, 0))
    } else if libc::WIFSIGNALED(status) {
        Some((0, libc::WTERMSIG(status) as u32))
    } else {
        None
    }
}

/// Register a spawned child process for later CommandEnd tracking.
///
/// Called from the `fork`, `posix_spawn` and `posix_spawnp` hooks after a
/// successful spawn. Async-signal-safe.
fn register_spawned_child(pid: libc::pid_t) {
    // A full table leaves this child's end unreported; nothing else breaks.
    let _ = SPAWNED_CHILDREN.register(pid, signal_safe::now_ns());
}

/// Eagerly establish the calling thread's connection to the trace server.
///
/// Called from platform init paths so the first hook event has a warm
/// socket. Per-thread design means other threads will still lazily
/// connect on their first hook call.
pub fn initialize_client() -> Result<(), Box<dyn std::error::Error>> {
    with_client(|_| Ok::<(), std::convert::Infallible>(()));
    Ok(())
}

/// Send a CommandStart message, establishing the per-thread connection
/// if needed.
pub fn send_command_start(
    pid: u32,
    ppid: u32,
    executable: &[u8],
    args: Vec<Vec<u8>>,
    env: Vec<Vec<u8>>,
    cwd: Vec<u8>,
) {
    with_client(|client| {
        let start_time_ns = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;

        let command_start = CommandStart {
            command_id: command_id_for_pid(pid),
            pid,
            ppid,
            cwd,
            executable: executable.to_vec(),
            args,
            env,
            start_time_ns,
        };

        client.send_command_start(command_start)
    });
}

/// Send a CommandChunk message for output captured on `fd`.
pub fn send_command_chunk(fd: i32, data: &[u8]) {
    if crate::silence::is_silent() {
        return;
    }
    let Some(stream_type) = lookup_fd_stream(fd) else {
        return;
    };

    with_client(|client| {
        let timestamp_ns = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;

        let chunk = CommandChunk {
            // The writer is this process: its output is attributed to it.
            command_id: command_id_for_pid(std::process::id()),
            stream_type: stream_type as u8,
            sequence_no: 0,
            data: data.to_vec(),
            pty_offset: None,
            timestamp_ns,
        };

        client.send_command_chunk(chunk)
    });
}

/// Send a CommandEnd message for process `pid`, connecting if needed.
///
/// Called from the `exit` hook (see [`send_self_command_end`]); `exit` is not
/// async-signal-safe, so this may allocate and connect like every other
/// event. The wait hooks and `_exit`, which a program may call from a signal
/// handler, use [`queue_command_end`] and [`send_self_end_signal_safe`]
/// instead. Decodes the wait status into
/// exit code or termination signal; stopped/continued statuses are skipped.
pub fn send_command_end(pid: libc::pid_t, status: libc::c_int) {
    let Some((exit_code, signal)) = decode_terminal_status(status) else {
        return;
    };

    with_client(|client| {
        let command_end = CommandEnd {
            // The message carries no pid; the id is what names the process
            // that ended.
            command_id: u32::try_from(pid).map_or(UNATTRIBUTED_COMMAND_ID, command_id_for_pid),
            exit_code,
            signal,
            end_time_ns: signal_safe::now_ns(),
        };

        client.send_command_end(command_end)
    });
}

/// The shim state for a change to the stdout/stderr map, never waited on
/// without a bound.
///
/// Tried once when the call came from inside the shim itself (a hooked
/// `close` made by the client, or by another library's fork handler while
/// `my_fork` holds the state across `fork`), so a hook never waits on a lock
/// its own thread holds, and in a forked child before it execs, in case
/// `my_fork` could not take the lock before forking ([`lock_for_fork`]).
/// Otherwise tried, sleeping between tries, for [`FORK_LOCK_PATIENCE`], the
/// same bound `my_fork` uses: `close`, `dup2` and `fcntl` are
/// async-signal-safe, so this may run in a signal handler that interrupted a
/// holder on its own thread, and a blocking `lock` would never return there.
/// @spec specs/Command-Execution-Tracing.md § "9. Signal-context safety"
fn lock_shim_state_for_update() -> Option<std::sync::MutexGuard<'static, ShimState>> {
    // Nothing is traced any more, so the map need not be kept.
    if crate::silence::is_silent() {
        return None;
    }
    let state = crate::core::get_or_initialize_shim_state()?;
    let patient =
        !(IN_TRACE.try_with(|c| c.get()).unwrap_or(true) || crate::fork_window::in_fork_window());
    lock_for_fork(state, patient)
}

/// Update FD mapping when a new FD is created from an old one.
///
/// May run in a signal handler (see [`lock_shim_state_for_update`]), so no
/// insertion that would grow the table either (the table is created with
/// spare capacity, `core::FD_TABLE_CAPACITY`). A mapping skipped either way
/// only leaves a duplicated stdout/stderr descriptor untraced.
/// @spec specs/Command-Execution-Tracing.md § "9. Signal-context safety"
fn update_fd_mapping(oldfd: i32, newfd: i32) {
    if let Some(ref mut state_guard) = lock_shim_state_for_update() {
        if let ShimState::Ready { fd_table, .. } = &mut **state_guard {
            if let Some(&stream_type) = fd_table.get(&oldfd) {
                if fd_table.len() < fd_table.capacity() || fd_table.contains_key(&newfd) {
                    fd_table.insert(newfd, stream_type);
                }
            }
        }
    }
}

/// Remove FD mapping when FD is closed. `close` is async-signal-safe:
/// `try_lock`, as in [`update_fd_mapping`]; removal never allocates. A
/// removal skipped leaves a stale entry, so a later descriptor at that number
/// may be traced as stdout or stderr.
fn remove_fd_mapping(fd: i32) {
    if let Some(ref mut state_guard) = lock_shim_state_for_update() {
        if let ShimState::Ready { fd_table, .. } = &mut **state_guard {
            fd_table.remove(&fd);
        }
    }
}

/// Remove the mappings of every FD in `first..=last` (`close_range`,
/// `closefrom`), so a descriptor the program opens at one of those numbers
/// later is not traced as stdout or stderr.
///
/// `try_lock`, not `lock`: these calls are typical in a forked child before
/// `exec` (Python's `subprocess` closes inherited descriptors with
/// `close_range`), where a state mutex another parent thread held at the fork
/// stays locked forever. A missed removal only leaves a stale entry. Skipped
/// in a child that shares or copies its parent's state (see
/// [`in_connection_owning_process`]): CPython calls `close_range` in a
/// `vfork` child, where removing entries would remove the parent's.
#[cfg(target_os = "linux")]
fn remove_fd_mappings_in(first: i32, last: i32) {
    if !in_connection_owning_process() {
        return;
    }
    if let Some(ref mut state_guard) =
        crate::core::get_or_initialize_shim_state().and_then(|s| s.try_lock().ok())
    {
        if let ShimState::Ready { fd_table, .. } = &mut **state_guard {
            fd_table.retain(|fd, _| !(first..=last).contains(fd));
        }
    }
}

/// Get current working directory as bytes
pub fn get_current_dir() -> Vec<u8> {
    std::env::current_dir()
        .ok()
        .map(|p| p.as_os_str().as_bytes().to_vec())
        .unwrap_or_else(|| b"<unknown>".to_vec())
}

fn build_self_command_start() -> CommandStart {
    let pid = std::process::id();
    let ppid = unsafe { libc::getppid() as u32 };
    let executable = get_current_executable();
    let args = collect_process_args();
    let env = collect_process_env();
    let cwd = get_current_dir();
    let start_time_ns = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;

    CommandStart {
        command_id: command_id_for_pid(pid),
        pid,
        ppid,
        cwd,
        executable,
        args,
        env,
        start_time_ns,
    }
}

fn get_current_executable() -> Vec<u8> {
    std::env::current_exe()
        .ok()
        .map(|p| p.as_os_str().as_bytes().to_vec())
        .unwrap_or_else(|| b"<unknown>".to_vec())
}

fn collect_process_args() -> Vec<Vec<u8>> {
    std::env::args_os().map(|s| s.into_vec()).collect()
}

fn collect_process_env() -> Vec<Vec<u8>> {
    std::env::vars_os().map(|(key, value)| encode_env_var(key, value)).collect()
}

fn encode_env_var(key: OsString, value: OsString) -> Vec<u8> {
    let mut encoded = key.into_vec();
    encoded.push(b'=');
    encoded.extend(value.into_vec());
    encoded
}

/// Get environment variables as key=value pairs
pub fn get_environment() -> Vec<Vec<u8>> {
    std::env::vars().map(|(k, v)| format!("{}={}", k, v).into_bytes()).collect()
}

/// Extract command information from exec arguments
/// # Safety
///
/// The caller must ensure that:
/// - `path`, if non-null, points to a valid C string (NUL-terminated) for the executable path.
/// - `argv` is either NULL or points to a NULL-terminated array of pointers, each pointing to a
///   valid NUL-terminated C string. Iteration stops at the first NULL pointer.
/// - `envp` is either NULL or points to a NULL-terminated array of pointers, each pointing to a
///   valid NUL-terminated C string representing an environment variable in `KEY=VALUE` form.
/// - All pointers remain valid for the duration of this function call; they must not be freed or
///   modified concurrently.
/// - Memory referenced is readable; no mutable aliasing rules are violated.
///
/// Undefined behavior may occur if any pointer is invalid, not properly NUL-terminated, or if the
/// arrays are not terminated by a NULL pointer.
pub type ExtractedCommandInfoParts = (Vec<u8>, Vec<Vec<u8>>, Vec<Vec<u8>>, Vec<u8>);

/// Extract executable path, argv list, environment variables and current working directory.
///
/// # Safety
///
/// The caller must ensure that the raw C pointers provided obey the following:
/// - `path` if non-null points to a valid NUL-terminated C string.
/// - `argv` is NULL or a NULL-terminated array of pointers to valid NUL-terminated C strings.
/// - `envp` is NULL or a NULL-terminated array of pointers to valid NUL-terminated C strings of the form `KEY=VALUE`.
/// - All memory regions referenced remain readable for the duration of the call and are not concurrently mutated.
/// - Pointers must not be invalid or dangling; violating these rules results in undefined behavior.
pub unsafe fn extract_command_info(
    path: *const libc::c_char,
    argv: *const *mut libc::c_char,
    envp: *const *mut libc::c_char,
) -> ExtractedCommandInfoParts {
    let executable = if !path.is_null() {
        CStr::from_ptr(path).to_bytes().to_vec()
    } else {
        b"<null>".to_vec()
    };

    let mut args = Vec::new();
    if !argv.is_null() {
        let mut i = 0;
        loop {
            let arg_ptr = *argv.offset(i);
            if arg_ptr.is_null() {
                break;
            }
            let arg = CStr::from_ptr(arg_ptr).to_bytes().to_vec();
            args.push(arg);
            i += 1;
        }
    }

    let mut env = Vec::new();
    if !envp.is_null() {
        let mut i = 0;
        loop {
            let env_ptr = *envp.offset(i);
            if env_ptr.is_null() {
                break;
            }
            let env_var = CStr::from_ptr(env_ptr).to_bytes().to_vec();
            env.push(env_var);
            i += 1;
        }
    }

    let cwd = get_current_dir();

    (executable, args, env, cwd)
}

// Common POSIX hooks using stackable-hooks

/// How long [`lock_for_fork`] keeps trying for a lock another thread holds.
/// The hooks hold the state mutex for microseconds and `my_fork` for one
/// `fork`; waiting longer means this thread holds the lock itself.
const FORK_LOCK_PATIENCE: std::time::Duration = std::time::Duration::from_millis(100);

/// The first and the longest pause between two tries of [`lock_for_fork`].
/// The pause doubles from the first to the longest, so a lock held for
/// microseconds is had almost at once and one held across a `fork` costs a
/// waiter a few dozen wake-ups, not a spin.
const FORK_LOCK_FIRST_PAUSE: std::time::Duration = std::time::Duration::from_micros(10);
const FORK_LOCK_LONGEST_PAUSE: std::time::Duration = std::time::Duration::from_millis(1);

/// `mutex`, for [`my_fork`] to hold across the real `fork`.
///
/// Not a blocking `lock`: it would wait forever when this thread already
/// holds the lock, which happens when `fork` is called from a signal handler
/// that interrupted a hook, or from inside the shim (`patient` is then
/// `false` and the lock is tried once). Otherwise it is tried, sleeping
/// between tries, for [`FORK_LOCK_PATIENCE`]. `None` (also for a poisoned
/// lock) means the fork goes ahead without it, and the child's hooks only try
/// it (`crate::fork_window::in_fork_window`).
///
/// The waiter sleeps (`nanosleep`, async-signal-safe like the rest of this
/// path) rather than `sched_yield`s. The holder may be `my_fork` in the real
/// `fork`, which in a multithreaded process takes as long as copying its
/// address space; every other thread that closes or duplicates a descriptor
/// meanwhile waits here. Yielding kept each of them runnable, so on a host
/// with no idle CPU they took CPU time from the forking thread and made every
/// `fork` slower: a multithreaded program forking in a loop under the shim
/// (`tests/fork_exec_window.rs`) took 18 to 20 s on a busy 8-CPU Linux VM
/// with yielding waiters and 10 to 11 s with sleeping ones.
fn lock_for_fork<T>(mutex: &Mutex<T>, patient: bool) -> Option<std::sync::MutexGuard<'_, T>> {
    let deadline = std::time::Instant::now() + FORK_LOCK_PATIENCE;
    let mut pause = FORK_LOCK_FIRST_PAUSE;
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(_)) => return None,
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        let now = std::time::Instant::now();
        if !patient || now >= deadline {
            return None;
        }
        let nap = pause.min(deadline - now);
        let request = libc::timespec {
            tv_sec: 0,
            // Below a second (`FORK_LOCK_LONGEST_PAUSE`), so it fits.
            tv_nsec: nap.subsec_nanos() as libc::c_long,
        };
        // SAFETY: `request` is a valid timespec and the remainder is not
        // asked for. An early wake-up (a signal) only means an earlier try.
        unsafe {
            libc::nanosleep(&request, std::ptr::null_mut());
        }
        pause = (pause * 2).min(FORK_LOCK_LONGEST_PAUSE);
    }
}

/// Open a recorder connection for a child about to be forked from a
/// multithreaded process, so that the child reports its exec without
/// connecting (see [`my_fork`]). `None` when the shim is not Ready or the
/// recorder cannot be reached; the child then reports nothing itself.
fn connection_for_forked_child() -> Option<CommandTraceClient<ShimIO>> {
    if crate::silence::is_silent() {
        return None;
    }
    if FORK_CONNECTION_PAUSE.holds(signal_safe::now_ns()) {
        return None;
    }
    let _errno = ProgramErrno::save();
    let _guard = TraceGuard::try_enter()?;
    bounded_connection()
}

/// A recorder connection of the caller's own, apart from [`CLIENT`], whose
/// handshake and writes wait at most [`FORKED_CHILD_CONNECTION_TIMEOUT`]. The
/// caller holds a [`TraceGuard`] for as long as it uses it.
fn bounded_connection() -> Option<CommandTraceClient<ShimIO>> {
    // No lock: another thread's `fork` holds the state mutex for as long as
    // its `fork` takes, which on a loaded host outlasts any bounded wait, and
    // a child without this connection cannot report its exec.
    let socket_path = shim_socket_path()?;
    if RECORDER_PAUSE.holds(signal_safe::now_ns()) {
        return None;
    }
    // Bounded more tightly than the per-thread connection: the parent waits
    // for this handshake before every fork, and the child keeps the timeouts
    // for the one start it sends.
    let config = ClientConfig::builder("ah-command-trace-shim", env!("CARGO_PKG_VERSION"))
        .descriptor_floor(RECORDER_FD_FLOOR)
        .read_timeout(FORKED_CHILD_CONNECTION_TIMEOUT)
        .write_timeout(FORKED_CHILD_CONNECTION_TIMEOUT)
        .build()
        .ok()?;
    match CommandTraceClient::connect(Path::new(socket_path), &config, make_shim_io()) {
        Ok(client) => {
            recorder_answered();
            Some(client)
        }
        Err(e) => {
            if ah_command_trace_client::recorder_timed_out(&e) {
                FORK_CONNECTION_PAUSE.begin(signal_safe::now_ns(), FORKED_CHILD_CONNECTION_TIMEOUT);
            }
            None
        }
    }
}

/// How long the connection [`bounded_connection`] opens may wait on
/// the recorder for its handshake, or for a write.
const FORKED_CHILD_CONNECTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// In the child of [`my_fork`]: make `client` (opened by the parent for this
/// child, or `None`) this thread's connection, and mark the process as
/// already reported, so nothing between here and the exec connects or reads
/// the environment for a self-report. The connection the parent's thread had
/// is the parent's; dropping the child's copy closes only the child's
/// descriptor.
///
/// With no connection to adopt on a thread that never accessed `CLIENT`
/// ([`client_touched`]) the slot already says "no connection", and
/// `owner_pid` 0 counts as this process everywhere it is read, so it is left
/// untouched rather than registered here.
fn adopt_connection_in_forked_child(client: Option<CommandTraceClient<ShimIO>>) {
    if crate::silence::is_silent() {
        return;
    }
    let me = unsafe { libc::getpid() } as u32;
    SELF_REPORTED_PID.store(me, Ordering::Relaxed);
    if client.is_none() && !client_touched() {
        return;
    }
    let _ = CLIENT.try_with(|cell| {
        if let Ok(mut tc) = cell.try_borrow_mut() {
            tc.client = client;
            tc.owner_pid = me;
            // Said of the parent's connection, not of this one.
            tc.broken = false;
        }
    });
    note_client_touched();
}

stackable_hooks::hook! {
    unsafe fn fork() -> libc::pid_t => my_fork {
        #[cfg(target_os = "linux")]
        if crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!();
        }
        // A child forked from a multithreaded process has only the forking
        // thread: a lock another thread held at the fork is never released
        // there, and the child keeps every descriptor it inherited (a build
        // lock among them) until it execs. cargo forks every rustc this way
        // (the jobserver's `pre_exec` closure rules out `posix_spawn`), and
        // the child then runs the `close`, `dup2` and exec hooks. So, as a
        // `pthread_atfork` prepare/parent/child triple would:
        //
        // - the shim's state mutex (the stdout/stderr map) is held across the
        //   real `fork` and released on both sides, so the child inherits it
        //   unlocked. It is taken without a blocking wait (`lock_for_fork`),
        //   since this thread may hold it itself (a `fork` from a signal
        //   handler); if it cannot be had, the child's hooks only try it.
        //   The spawned-child table and the pending-end queue have no lock
        //   (`signal_safe`); the child clears its copies below;
        // - for a multithreaded parent, the recorder connection the child
        //   will report its exec on is opened here, before the fork, so the
        //   child never connects, builds a configuration or reads the
        //   environment through the standard library (`fork_window`).
        //
        // Issue: issues/2026-11-04-a-cargo-child-deadlocks-under-the-command-trace-shim-while-holding-the-target-cargo-lock.org
        // @spec specs/Command-Execution-Tracing.md § "1. Self-Reporting Shim Initialization"
        let threaded = crate::fork_window::process_is_multithreaded();
        let mut for_child = if threaded { connection_for_forked_child() } else { None };
        // Re-entry through another library's fork handlers must not wait on
        // the locks held here (`lock_shim_state_for_update`).
        let trace_guard = TraceGuard::try_enter();
        let patient = trace_guard.is_some() && !crate::silence::is_silent();
        let state_guard =
            crate::core::get_or_initialize_shim_state().and_then(|s| lock_for_fork(s, patient));
        let pid = stackable_hooks::call_next!();
        drop(state_guard);
        drop(trace_guard);
        if pid == 0 {
            // The copies of the parent's children and queued ends are the
            // parent's to reap and send. Atomic stores only, which is all a
            // child of a multithreaded parent may do here.
            SPAWNED_CHILDREN.clear();
            PENDING_ENDS.clear();
            crate::fork_window::note_forked_child(threaded);
            if threaded {
                adopt_connection_in_forked_child(for_child.take());
            }
            return pid;
        }
        // The parent's copy of the child's connection.
        drop(for_child);
        // In the parent: the child is a process this one will reap, so its
        // end (and exit code) is reported from the wait hooks, as for a
        // `posix_spawn`ed child. That is the only report of it when the image
        // the child executes does not load the shim — a system shell on a
        // SIP-enabled Mac (dyld ignores `DYLD_*` there), or an image the
        // shim is withheld from — and the only way a command started with
        // fork+exec can be seen to end with its exit code.
        // `register_spawned_child` is lock- and allocation-free.
        if pid > 0 {
            register_spawned_child(pid);
        }
        pid
    }
}

/// Helper: send a CommandStart event for an exec-family call.
///
/// Called BEFORE the real exec replaces the process image. On macOS,
/// shells and the C library use fork()+exec() rather than posix_spawn(),
/// so we must capture CommandStart here to match the behaviour on Linux
/// where glibc routes simple subprocess launches through posix_spawn().
///
/// # Safety
///
/// `exec_path`, `exec_argv` and `exec_envp` must satisfy the same
/// validity invariants as the libc exec functions they originate from.
unsafe fn emit_exec_command_start(
    exec_path: *const libc::c_char,
    exec_argv: *const *mut libc::c_char,
    exec_envp: *const *mut libc::c_char,
) {
    if crate::silence::is_silent() {
        return;
    }
    // Short-circuit before `extract_command_info` / `get_current_dir` (`getcwd`)
    // whenever zero-syscall pass-through is active or the shim has no recorder
    // socket configured (including `node` and `sshd-auth` where state is Disabled).
    #[cfg(target_os = "linux")]
    if crate::core::zero_syscall_passthrough() || crate::core::ready_socket_path().is_none() {
        return;
    }
    let (executable, args, env, cwd) =
        unsafe { extract_command_info(exec_path, exec_argv, exec_envp) };
    // In exec context the *current* process is the child (post-fork),
    // so its PID is the "child PID" that the trace server expects.
    let child_pid = std::process::id();
    let parent_pid = unsafe { libc::getppid() } as u32;
    send_command_start(child_pid, parent_pid, &executable, args, env, cwd);
}

/// Resolve the passthrough rewrite config for a `posix_spawn`/`posix_spawnp`
/// hook. Unlike the `execve` family, these hooks run in the long-lived PARENT
/// process. Under SSH-Remote-Sessions in-place routing
/// (`AH_REMOTE_COMMAND_EXEC_SOCKET` set) we must NOT consume the one-shot
/// `AH_CMDTRACE_PASSTHROUGH` marker here: an agent (e.g. codex) that spawns
/// every tool command via `posix_spawn` from the same parent would otherwise
/// lose passthrough after its first spawn, and later commands would run locally
/// instead of being rewritten and forwarded to the remote command-exec service.
/// Without remote routing the historical consuming behaviour is preserved
/// byte-for-byte. @spec specs/SSH-Remote-Sessions.md §4.5
fn passthrough_config_for_spawn() -> Option<PassthroughConfig> {
    if crate::fork_window::var_os("AH_REMOTE_COMMAND_EXEC_SOCKET").is_some() {
        PassthroughConfig::from_env_keep_marker()
    } else {
        PassthroughConfig::from_env()
    }
}

stackable_hooks::hook! {
    unsafe fn execve(path: *const libc::c_char, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_execve {
        #[cfg(target_os = "linux")]
        if crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!(path, argv, envp);
        }
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_exec(path, argv, crate::exec_veto::Environment::Given(envp), crate::exec_veto::Lookup::AsGiven) } {
            return crate::exec_veto::eperm();
        }
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        if let Some(scfg) = SudoInterceptConfig::from_env() {
            if let Some(buffers) = unsafe { scfg.rewrite(argv, envp) } {
                return stackable_hooks::call_next!(
                    scfg.broker_client.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr()
                );
            }
        }
        // Check passthrough mode (command recording)
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(path, argv, envp) } {
                // Send CommandStart before exec replaces the process image
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    cfg.ah_path.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr()
                );
            } else if let Some(env_buffers) = unsafe { cfg.env_without_rewrite_skip(envp) } {
                unsafe { emit_exec_command_start(path, argv, env_buffers.env_ptr()) };
                return stackable_hooks::call_next!(path, argv, env_buffers.env_ptr());
            }
        } else if let Some(relay) = RelayConfig::from_env() {
            // The takeover transport: an agent's command runs under the relay.
            if let Some(buffers) = unsafe { relay.rewrite(path, argv, envp, false, spawner(true)) } {
                unsafe { emit_exec_command_start(relay.relay().as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    relay.relay().as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr()
                );
            }
        }
        // Send CommandStart before exec replaces the process image
        unsafe { emit_exec_command_start(path, argv, envp) };
        // Note: SIP path rewriting is handled by stackable-hooks propagation layer
        stackable_hooks::call_next!(path, argv, envp)
    }
}

stackable_hooks::hook! {
    unsafe fn execvp(file: *const libc::c_char, argv: *const *mut libc::c_char) -> libc::c_int => my_execvp {
        #[cfg(target_os = "linux")]
        if crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!(file, argv);
        }
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_exec(file, argv, crate::exec_veto::Environment::Inherited, crate::exec_veto::Lookup::Search { shell_fallback: true }) } {
            return crate::exec_veto::eperm();
        }
        let envp_ptr = environ as *const *mut libc::c_char;
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        if let Some(scfg) = SudoInterceptConfig::from_env() {
            if let Some(buffers) = unsafe { scfg.rewrite(argv, envp_ptr) } {
                return libc::execve(
                    scfg.broker_client.as_ptr(),
                    buffers.argv_ptr() as *const *const libc::c_char,
                    buffers.env_ptr() as *const *const libc::c_char,
                );
            }
        }
        // Check passthrough mode (command recording)
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(file, argv, envp_ptr) } {
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return libc::execve(
                    cfg.ah_path.as_ptr(),
                    buffers.argv_ptr() as *const *const libc::c_char,
                    buffers.env_ptr() as *const *const libc::c_char,
                );
            }
        } else if let Some(relay) = RelayConfig::from_env() {
            // The takeover transport: an agent's command runs under the relay.
            if let Some(buffers) = unsafe { relay.rewrite(file, argv, envp_ptr, true, spawner(true)) } {
                unsafe { emit_exec_command_start(relay.relay().as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return libc::execve(
                    relay.relay().as_ptr(),
                    buffers.argv_ptr() as *const *const libc::c_char,
                    buffers.env_ptr() as *const *const libc::c_char,
                );
            }
        }
        // Send CommandStart before exec replaces the process image
        unsafe { emit_exec_command_start(file, argv, envp_ptr) };
        // Note: SIP path rewriting is handled by stackable-hooks propagation layer
        stackable_hooks::call_next!(file, argv)
    }
}

stackable_hooks::hook! {
    unsafe fn execv(file: *const libc::c_char, argv: *const *mut libc::c_char) -> libc::c_int => my_execv {
        #[cfg(target_os = "linux")]
        if crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!(file, argv);
        }
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_exec(file, argv, crate::exec_veto::Environment::Inherited, crate::exec_veto::Lookup::AsGiven) } {
            return crate::exec_veto::eperm();
        }
        let envp_ptr = environ as *const *mut libc::c_char;
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        if let Some(scfg) = SudoInterceptConfig::from_env() {
            if let Some(buffers) = unsafe { scfg.rewrite(argv, envp_ptr) } {
                return libc::execve(
                    scfg.broker_client.as_ptr(),
                    buffers.argv_ptr() as *const *const libc::c_char,
                    buffers.env_ptr() as *const *const libc::c_char,
                );
            }
        }
        // Check passthrough mode (command recording)
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(file, argv, envp_ptr) } {
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return libc::execve(
                    cfg.ah_path.as_ptr(),
                    buffers.argv_ptr() as *const *const libc::c_char,
                    buffers.env_ptr() as *const *const libc::c_char,
                );
            }
        } else if let Some(relay) = RelayConfig::from_env() {
            // The takeover transport: an agent's command runs under the relay.
            if let Some(buffers) = unsafe { relay.rewrite(file, argv, envp_ptr, false, spawner(true)) } {
                unsafe { emit_exec_command_start(relay.relay().as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return libc::execve(
                    relay.relay().as_ptr(),
                    buffers.argv_ptr() as *const *const libc::c_char,
                    buffers.env_ptr() as *const *const libc::c_char,
                );
            }
        }
        // Send CommandStart before exec replaces the process image
        unsafe { emit_exec_command_start(file, argv, envp_ptr) };
        // Note: SIP path rewriting is handled by stackable-hooks propagation layer
        stackable_hooks::call_next!(file, argv)
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn execveat(dirfd: libc::c_int, pathname: *const libc::c_char, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char, flags: libc::c_int) -> libc::c_int => my_execveat {
        // glibc 2.34: reached on an older C library only through `dlsym`,
        // and answered as an absent entry point would be
        // (`stackable_hooks::ld_preload::real_exists`).
        if !stackable_hooks::real_exists!("execveat") {
            return crate::exec_veto::fail_with(libc::ENOSYS);
        }
        #[cfg(target_os = "linux")]
        if crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!(dirfd, pathname, argv, envp, flags);
        }
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_exec(pathname, argv, crate::exec_veto::Environment::Given(envp), crate::exec_veto::Lookup::At { dirfd, flags }) } {
            return crate::exec_veto::eperm();
        }
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        if let Some(scfg) = SudoInterceptConfig::from_env() {
            if let Some(buffers) = unsafe { scfg.rewrite(argv, envp) } {
                return stackable_hooks::call_next!(
                    dirfd,
                    scfg.broker_client.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr(),
                    flags
                );
            }
        }
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(pathname, argv, envp) } {
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    dirfd,
                    cfg.ah_path.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr(),
                    flags
                );
            } else if let Some(env_buffers) = unsafe { cfg.env_without_rewrite_skip(envp) } {
                unsafe { emit_exec_command_start(pathname, argv, env_buffers.env_ptr()) };
                return stackable_hooks::call_next!(dirfd, pathname, argv, env_buffers.env_ptr(), flags);
            }
        }
        unsafe { emit_exec_command_start(pathname, argv, envp) };
        stackable_hooks::call_next!(dirfd, pathname, argv, envp, flags)
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn execvpe(file: *const libc::c_char, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_execvpe {
        #[cfg(target_os = "linux")]
        if crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!(file, argv, envp);
        }
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_exec(file, argv, crate::exec_veto::Environment::Given(envp), crate::exec_veto::Lookup::Search { shell_fallback: true }) } {
            return crate::exec_veto::eperm();
        }
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        if let Some(scfg) = SudoInterceptConfig::from_env() {
            if let Some(buffers) = unsafe { scfg.rewrite(argv, envp) } {
                return stackable_hooks::call_next!(
                    scfg.broker_client.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr()
                );
            }
        }
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(file, argv, envp) } {
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    cfg.ah_path.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr()
                );
            } else if let Some(env_buffers) = unsafe { cfg.env_without_rewrite_skip(envp) } {
                unsafe { emit_exec_command_start(file, argv, env_buffers.env_ptr()) };
                return stackable_hooks::call_next!(file, argv, env_buffers.env_ptr());
            }
        } else if let Some(relay) = RelayConfig::from_env() {
            // The takeover transport: an agent's command runs under the relay.
            if let Some(buffers) = unsafe { relay.rewrite(file, argv, envp, true, spawner(true)) } {
                unsafe { emit_exec_command_start(relay.relay().as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    relay.relay().as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr()
                );
            }
        }
        unsafe { emit_exec_command_start(file, argv, envp) };
        stackable_hooks::call_next!(file, argv, envp)
    }
}

stackable_hooks::hook! {
    unsafe fn posix_spawn(pid: *mut libc::pid_t, path: *const libc::c_char, file_actions: *const libc::posix_spawn_file_actions_t, attrp: *const libc::posix_spawnattr_t, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_posix_spawn {
        #[cfg(target_os = "linux")]
        if crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!(pid, path, file_actions, attrp, argv, envp);
        }
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_spawn(path, argv, crate::exec_veto::Environment::Given(envp), file_actions, crate::exec_veto::Lookup::AsGiven) } {
            return libc::EPERM;
        }
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        let sudo_cfg = SudoInterceptConfig::from_env();
        let mut _sudo_buffers: Option<RewriteBuffers> = None;
        // Check passthrough mode (command recording). Parent-side spawn hooks
        // keep the one-shot passthrough marker under remote routing so a
        // long-lived agent's later commands stay rewritten (see
        // `passthrough_config_for_spawn`).
        let rewrite_cfg = passthrough_config_for_spawn();
        let mut _rewrite_buffers: Option<RewriteBuffers> = None;
        let mut _rewrite_env_buffers: Option<EnvBuffers> = None;
        // The takeover transport (when neither rewrite above applies): an
        // agent's command runs under the relay.
        let relay_cfg = if rewrite_cfg.is_none() { RelayConfig::from_env() } else { None };
        let mut _relay_buffers: Option<RewriteBuffers> = None;
        let mut relay_or_original = |p: *const libc::c_char, a: *const *mut libc::c_char, e: *const *mut libc::c_char| {
            if let Some(relay) = relay_cfg.as_ref() {
                if let Some(buffers) = unsafe { relay.rewrite(p, a, e, false, spawner(false)) } {
                    _relay_buffers = Some(buffers);
                    let buf_ref = _relay_buffers.as_ref().unwrap();
                    return (relay.relay().as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr());
                }
            }
            (p, a, e)
        };

        // Note: SIP path rewriting is handled by stackable-hooks propagation layer
        let (exec_path, exec_argv, exec_envp) = if let Some(cfg) = sudo_cfg.as_ref() {
            if let Some(buffers) = unsafe { cfg.rewrite(argv, envp) } {
                _sudo_buffers = Some(buffers);
                let buf_ref = _sudo_buffers.as_ref().unwrap();
                (cfg.broker_client.as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr())
            } else {
                relay_or_original(path, argv, envp)
            }
        } else if let Some(cfg) = rewrite_cfg.as_ref() {
            if let Some(buffers) = unsafe { cfg.rewrite(path, argv, envp) } {
                _rewrite_buffers = Some(buffers);
                let buf_ref = _rewrite_buffers.as_ref().unwrap();
                (cfg.ah_path.as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr())
            } else if let Some(env_buffers) = unsafe { cfg.env_without_rewrite_skip(envp) } {
                _rewrite_env_buffers = Some(env_buffers);
                let buf_ref = _rewrite_env_buffers.as_ref().unwrap();
                (path, argv, buf_ref.env_ptr())
            } else {
                (path, argv, envp)
            }
        } else {
            relay_or_original(path, argv, envp)
        };

        // Call the real posix_spawn first
        let result = stackable_hooks::call_next!(pid, exec_path, file_actions, attrp, exec_argv, exec_envp);

        // If spawn was successful and we have a PID, send CommandStart
        if result == 0 && !pid.is_null() && !crate::silence::is_silent() {
// Check if shim is ready (acquire and release lock immediately to avoid deadlock)
            let is_ready = if let Some(mutex) = crate::core::get_or_initialize_shim_state() {
                if let Ok(guard) = mutex.lock() {
                    matches!(*guard, ShimState::Ready { .. })
                } else {
                    false
                }
            } else {
                false
            };

            if is_ready {
                let child_pid = unsafe { *pid } as u32;
                let parent_pid = std::process::id();

                // Get executable path
                let executable = if !exec_path.is_null() {
                    unsafe { CStr::from_ptr(exec_path) }.to_bytes().to_vec()
                } else {
                    b"<null>".to_vec()
                };

                // Get arguments
                let mut args = Vec::new();
                if !exec_argv.is_null() {
                    let mut i = 0;
                    loop {
                        let arg_ptr = unsafe { *exec_argv.offset(i) };
                        if arg_ptr.is_null() {
                            break;
                        }
                        let arg = unsafe { CStr::from_ptr(arg_ptr) }.to_bytes().to_vec();
                        args.push(arg);
                        i += 1;
                    }
                }

                // Get environment
                let mut env = Vec::new();
                if !exec_envp.is_null() {
                    let mut i = 0;
                    loop {
                        let env_ptr = unsafe { *exec_envp.offset(i) };
                        if env_ptr.is_null() {
                            break;
                        }
                        let env_var = unsafe { CStr::from_ptr(env_ptr) }.to_bytes().to_vec();
                        env.push(env_var);
                        i += 1;
                    }
                }

                let cwd = get_current_dir();

                send_command_start(child_pid, parent_pid, &executable, args, env, cwd);

                // Register the child PID for CommandEnd tracking
                register_spawned_child(unsafe { *pid });
            }
        }

        result
    }
}

stackable_hooks::hook! {
    unsafe fn posix_spawnp(pid: *mut libc::pid_t, file: *const libc::c_char, file_actions: *const libc::posix_spawn_file_actions_t, attrp: *const libc::posix_spawnattr_t, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_posix_spawnp {
        #[cfg(target_os = "linux")]
        if crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!(pid, file, file_actions, attrp, argv, envp);
        }
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_spawn(file, argv, crate::exec_veto::Environment::Given(envp), file_actions, crate::exec_veto::Lookup::Search { shell_fallback: false }) } {
            return libc::EPERM;
        }
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        let sudo_cfg = SudoInterceptConfig::from_env();
        let mut _sudo_buffers: Option<RewriteBuffers> = None;
        // Check passthrough mode (command recording). Parent-side spawn hooks
        // keep the one-shot passthrough marker under remote routing so a
        // long-lived agent's later commands stay rewritten (see
        // `passthrough_config_for_spawn`).
        let rewrite_cfg = passthrough_config_for_spawn();
        let mut _rewrite_buffers: Option<RewriteBuffers> = None;
        let mut _rewrite_env_buffers: Option<EnvBuffers> = None;
        // The takeover transport (when neither rewrite above applies): an
        // agent's command runs under the relay.
        let relay_cfg = if rewrite_cfg.is_none() { RelayConfig::from_env() } else { None };
        let mut _relay_buffers: Option<RewriteBuffers> = None;
        let mut relay_or_original = |p: *const libc::c_char, a: *const *mut libc::c_char, e: *const *mut libc::c_char| {
            if let Some(relay) = relay_cfg.as_ref() {
                if let Some(buffers) = unsafe { relay.rewrite(p, a, e, true, spawner(false)) } {
                    _relay_buffers = Some(buffers);
                    let buf_ref = _relay_buffers.as_ref().unwrap();
                    return (relay.relay().as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr());
                }
            }
            (p, a, e)
        };

        // Note: SIP path rewriting is handled by stackable-hooks propagation layer
        let (exec_path, exec_argv, exec_envp) = if let Some(cfg) = sudo_cfg.as_ref() {
            if let Some(buffers) = unsafe { cfg.rewrite(argv, envp) } {
                _sudo_buffers = Some(buffers);
                let buf_ref = _sudo_buffers.as_ref().unwrap();
                (cfg.broker_client.as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr())
            } else {
                relay_or_original(file, argv, envp)
            }
        } else if let Some(cfg) = rewrite_cfg.as_ref() {
            if let Some(buffers) = unsafe { cfg.rewrite(file, argv, envp) } {
                _rewrite_buffers = Some(buffers);
                let buf_ref = _rewrite_buffers.as_ref().unwrap();
                (cfg.ah_path.as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr())
            } else if let Some(env_buffers) = unsafe { cfg.env_without_rewrite_skip(envp) } {
                _rewrite_env_buffers = Some(env_buffers);
                let buf_ref = _rewrite_env_buffers.as_ref().unwrap();
                (file, argv, buf_ref.env_ptr())
            } else {
                (file, argv, envp)
            }
        } else {
            relay_or_original(file, argv, envp)
        };

        // Call the real posix_spawnp first
        let result = stackable_hooks::call_next!(pid, exec_path, file_actions, attrp, exec_argv, exec_envp);

        // If spawn was successful and we have a PID, send CommandStart
        if result == 0 && !pid.is_null() && !crate::silence::is_silent() {
// Check if shim is ready (acquire and release lock immediately to avoid deadlock)
            let is_ready = if let Some(mutex) = crate::core::get_or_initialize_shim_state() {
                if let Ok(guard) = mutex.lock() {
                    matches!(*guard, ShimState::Ready { .. })
                } else {
                    false
                }
            } else {
                false
            };

            if is_ready {
                let child_pid = unsafe { *pid } as u32;
                let parent_pid = std::process::id();

                // Get executable path
                let executable = if !exec_path.is_null() {
                    unsafe { CStr::from_ptr(exec_path) }.to_bytes().to_vec()
                } else {
                    b"<null>".to_vec()
                };

                // Get arguments
                let mut args = Vec::new();
                if !exec_argv.is_null() {
                    let mut i = 0;
                    loop {
                        let arg_ptr = unsafe { *exec_argv.offset(i) };
                        if arg_ptr.is_null() {
                            break;
                        }
                        let arg = unsafe { CStr::from_ptr(arg_ptr) }.to_bytes().to_vec();
                        args.push(arg);
                        i += 1;
                    }
                }

                // Get environment
                let mut env = Vec::new();
                if !exec_envp.is_null() {
                    let mut i = 0;
                    loop {
                        let env_ptr = unsafe { *exec_envp.offset(i) };
                        if env_ptr.is_null() {
                            break;
                        }
                        let env_var = unsafe { CStr::from_ptr(env_ptr) }.to_bytes().to_vec();
                        env.push(env_var);
                        i += 1;
                    }
                }

                let cwd = get_current_dir();

                send_command_start(child_pid, parent_pid, &executable, args, env, cwd);

                // Register the child PID for CommandEnd tracking
                register_spawned_child(unsafe { *pid });
            }
        }

        result
    }
}

// FD Lifecycle and I/O Hooks

stackable_hooks::hook! {
    unsafe fn write(fd: libc::c_int, buf: *const c_void, count: libc::size_t) -> libc::ssize_t => my_write {
        #[cfg(target_os = "linux")]
        if crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!(fd, buf, count);
        }
        let result = stackable_hooks::call_next!(fd, buf, count);

        if result > 0 {
             let slice = std::slice::from_raw_parts(buf as *const u8, result as usize);
             send_command_chunk(fd, slice);
        }

        result
    }
}
stackable_hooks::hook! {
    unsafe fn writev(fd: libc::c_int, iov: *const libc::iovec, iovcnt: libc::c_int) -> libc::ssize_t => my_writev {
        #[cfg(target_os = "linux")]
        if crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!(fd, iov, iovcnt);
        }
        let result = stackable_hooks::call_next!(fd, iov, iovcnt);

        if result > 0 && !crate::silence::is_silent() {
             // Reconstruct written data from iov?
             // Or just iterate iov and append until we reach result size?
             let mut remaining = result as usize;
             let mut collected_data = Vec::with_capacity(remaining);

             for i in 0..iovcnt {
                 if remaining == 0 { break; }
                 let iov_ptr = iov.offset(i as isize);
                 let iov_base = (*iov_ptr).iov_base;
                 let iov_len = (*iov_ptr).iov_len;

                 let len = std::cmp::min(iov_len, remaining);
                 let slice = std::slice::from_raw_parts(iov_base as *const u8, len);
                 collected_data.extend_from_slice(slice);
                 remaining -= len;
             }

             send_command_chunk(fd, &collected_data);
        }

        result
    }
}

stackable_hooks::hook! {
    unsafe fn dup(oldfd: libc::c_int) -> libc::c_int => my_dup {
        let newfd = stackable_hooks::call_next!(oldfd);
        if newfd >= 0 {
            update_fd_mapping(oldfd, newfd);
        }
        newfd
    }
}

stackable_hooks::hook! {
    unsafe fn dup2(oldfd: libc::c_int, newfd: libc::c_int) -> libc::c_int => my_dup2 {
        // If newfd was open, it is closed. remove_fd_mapping(newfd) first?
        // dup2 closes newfd silently if open.
        // But we just overwrite mapping, so it is fine.
        let result = stackable_hooks::call_next!(oldfd, newfd);
        if result >= 0 {
            update_fd_mapping(oldfd, newfd);
            if oldfd != newfd {
                forget_client_in(newfd, newfd);
            }
        }
        result
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn dup3(oldfd: libc::c_int, newfd: libc::c_int, flags: libc::c_int) -> libc::c_int => my_dup3 {
        let result = stackable_hooks::call_next!(oldfd, newfd, flags);
        if result >= 0 {
            update_fd_mapping(oldfd, newfd);
            forget_client_in(newfd, newfd);
        }
        result
    }
}

stackable_hooks::hook! {
    unsafe fn close(fd: libc::c_int) -> libc::c_int => my_close {
        let result = stackable_hooks::call_next!(fd);
        if result == 0 {
            remove_fd_mapping(fd);
            forget_client_in(fd, fd);
        }
        result
    }
}

/// Clamp a `close_range` bound (an `unsigned int`, `~0U` meaning "to the
/// end") to the descriptor range.
#[cfg(target_os = "linux")]
fn fd_bound(bound: libc::c_uint) -> i32 {
    i32::try_from(bound).unwrap_or(i32::MAX)
}

// glibc's `closefrom` calls the `close_range` syscall directly, not through
// this hook, so each needs its own. Neither tells the recorder connection
// apart from the program's descriptors (ssh's `closefrom(STDERR_FILENO + 1)`
// closes it); these keep the stdout/stderr map and this thread's connection
// in step with what was closed.
//
// Exporting both means a program that probes for them at run time (a weak
// reference, `dlsym`) finds them even on a glibc older than 2.34, which has
// neither; forwarding there would abort the program, so the hooks forward
// only when a next definition exists and otherwise fall back to the system
// calls (`crate::fd_range_close`).
#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn close_range(first: libc::c_uint, last: libc::c_uint, flags: libc::c_int) -> libc::c_int => my_close_range {
        let result = if crate::fd_range_close::NEXT_CLOSE_RANGE.present() {
            stackable_hooks::call_next!(first, last, flags)
        } else {
            crate::fd_range_close::close_range_syscall(first, last, flags)
        };
        // CLOSE_RANGE_CLOEXEC only marks the range close-on-exec.
        if result == 0 && (flags as libc::c_uint & libc::CLOSE_RANGE_CLOEXEC) == 0 {
            remove_fd_mappings_in(fd_bound(first), fd_bound(last));
            forget_client_in(fd_bound(first), fd_bound(last));
        }
        result
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn closefrom(lowfd: libc::c_int) -> () => my_closefrom {
        if crate::fd_range_close::NEXT_CLOSEFROM.present() {
            stackable_hooks::call_next!(lowfd);
        } else {
            crate::fd_range_close::closefrom_fallback(lowfd);
        }
        remove_fd_mappings_in(lowfd.max(0), i32::MAX);
        forget_client_in(lowfd.max(0), i32::MAX);
    }
}

// `fcntl` is variadic, and its third argument is a pointer for the record
// lock commands (`F_SETLK`, `F_GETLK`, `F_OFD_*`) and `F_GETOWN_EX`: glibc
// reads it as `void *` (sysdeps/unix/sysv/linux/fcntl64.c). It is taken and
// forwarded pointer-sized, so a pointer reaches the next `fcntl` whole; an
// `int` argument travels in the same register.
#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn fcntl(fd: libc::c_int, cmd: libc::c_int, arg: libc::c_ulong) -> libc::c_int => my_fcntl {
        let result = stackable_hooks::call_next!(fd, cmd, arg);
        if result >= 0 && (cmd == libc::F_DUPFD || cmd == libc::F_DUPFD_CLOEXEC) {
            update_fd_mapping(fd, result);
        }
        result
    }
}

// sendmsg is often used for socket IO, but can be used for other things.
// For M2 we need to support it.
stackable_hooks::hook! {
    unsafe fn sendmsg(fd: libc::c_int, msg: *const libc::msghdr, flags: libc::c_int) -> libc::ssize_t => my_sendmsg {
        let result = stackable_hooks::call_next!(fd, msg, flags);

        if result > 0 && !crate::silence::is_silent() {
             // Extract data from msg.msg_iov
             if !msg.is_null() {
                 let iov = (*msg).msg_iov;
                 let iovcnt = (*msg).msg_iovlen; // size_t or int depending on platform?
                 // libc::msghdr field types vary.
                 // On Linux/macOS msg_iovlen is size_t or int?
                 // In libc crate, it is usually size_t (usize) or int.
                 // I'll cast to isize for offset.

                 let mut remaining = result as usize;
                 let mut collected_data = Vec::with_capacity(remaining);

                 for i in 0..iovcnt {
                     if remaining == 0 { break; }
                     let iov_ptr = iov.add(macos_i32_to_usize!(i));
                     let iov_base = (*iov_ptr).iov_base;
                     let iov_len = (*iov_ptr).iov_len;

                     let len = std::cmp::min(iov_len, remaining);
                     let slice = std::slice::from_raw_parts(iov_base as *const u8, len);
                     collected_data.extend_from_slice(slice);
                     remaining -= len;
                 }
                 send_command_chunk(fd, &collected_data);
             }
        }

        result
    }
}

stackable_hooks::hook! {
    unsafe fn connect(fd: libc::c_int, addr: *const libc::sockaddr, addrlen: libc::socklen_t) -> libc::c_int => my_connect {
        match unsafe { crate::net_redirect::connect_action(fd, addr, addrlen) } {
            crate::net_redirect::ConnectAction::Redirect(redirected, redirected_len) => {
                stackable_hooks::call_next!(
                    fd,
                    redirected.as_ptr() as *const libc::sockaddr,
                    redirected_len
                )
            }
            crate::net_redirect::ConnectAction::Refuse => {
                crate::net_redirect::set_errno(libc::ECONNREFUSED);
                -1
            }
            crate::net_redirect::ConnectAction::Proceed => {
                stackable_hooks::call_next!(fd, addr, addrlen)
            }
        }
    }
}

// Host rules of the connect redirection (`net_redirect`, module docs): the
// addresses a routed host resolves to in this process are recorded before
// the caller sees them, so its later connect to any of them is redirected.
// The hook only reads the answer of the process's own lookup; it never
// resolves anything itself. Node resolves on libuv's thread pool through
// this same call (`dns.lookup`, which `net`, `http(s)` and `fetch` use).
stackable_hooks::hook! {
    unsafe fn getaddrinfo(
        node: *const libc::c_char,
        service: *const libc::c_char,
        hints: *const libc::addrinfo,
        res: *mut *mut libc::addrinfo
    ) -> libc::c_int => my_getaddrinfo {
        let result = stackable_hooks::call_next!(node, service, hints, res);
        if result == 0 && !res.is_null() {
            // SAFETY: the call succeeded, so `*res` heads the list it built
            // for `node`, which the caller has not freed yet.
            unsafe { crate::net_redirect::record_resolved(node, *res) };
        }
        result
    }
}

#[cfg(target_os = "macos")]
stackable_hooks::hook! {
    unsafe fn connectx(
        socket: libc::c_int,
        endpoints: *const libc::sa_endpoints_t,
        associd: libc::sae_associd_t,
        flags: libc::c_uint,
        iov: *const libc::iovec,
        iovcnt: libc::c_uint,
        len: *mut libc::size_t,
        connid: *mut libc::sae_connid_t
    ) -> libc::c_int => my_connectx {
        if !endpoints.is_null() {
            let endpoints_ref = unsafe { &*endpoints };
            match unsafe {
                crate::net_redirect::connect_action(
                    socket,
                    endpoints_ref.sae_dstaddr,
                    endpoints_ref.sae_dstaddrlen,
                )
            } {
                crate::net_redirect::ConnectAction::Redirect(redirected, redirected_len) => {
                    let redirected_endpoints = libc::sa_endpoints_t {
                        sae_srcif: endpoints_ref.sae_srcif,
                        sae_srcaddr: endpoints_ref.sae_srcaddr,
                        sae_srcaddrlen: endpoints_ref.sae_srcaddrlen,
                        sae_dstaddr: redirected.as_ptr() as *const libc::sockaddr,
                        sae_dstaddrlen: redirected_len,
                    };

                    return stackable_hooks::call_next!(
                        socket,
                        &redirected_endpoints as *const libc::sa_endpoints_t,
                        associd,
                        flags,
                        iov,
                        iovcnt,
                        len,
                        connid
                    );
                }
                crate::net_redirect::ConnectAction::Refuse => {
                    crate::net_redirect::set_errno(libc::ECONNREFUSED);
                    return -1;
                }
                crate::net_redirect::ConnectAction::Proceed => {}
            }
        }

        stackable_hooks::call_next!(
            socket,
            endpoints,
            associd,
            flags,
            iov,
            iovcnt,
            len,
            connid
        )
    }
}

// Process wait hooks for CommandEnd event generation
//
// These hooks intercept wait/waitpid/wait4/waitid to detect when child processes
// exit and send CommandEnd events with exit code and signal information.
//
// Notes:
// - Only processes we explicitly track (via fork/posix_spawn/posix_spawnp) will trigger
//   CommandEnd events to avoid noise from unrelated wait calls
// - WNOHANG option is respected - if the call would not block, we still report if
//   a tracked process exited
// - Stopped/continued processes (WIFSTOPPED, WIFCONTINUED) are not reported

/// Report the end of a reaped child, if this process started it.
///
/// Called from every wait hook after a successful wait. The wait family is
/// async-signal-safe and bash calls `waitpid` from its `SIGCHLD` handler, so
/// this is too: the child table and the queue are lock-free atomics, the
/// frame is built on the stack, and it goes out only over a connection this
/// thread already has ([`queue_command_end`]). It never connects, allocates,
/// locks or reads the environment.
/// @spec specs/Command-Execution-Tracing.md § "9. Signal-context safety"
fn process_wait_result(pid: libc::pid_t, status: libc::c_int) {
    if crate::silence::is_silent() {
        return;
    }
    // Only actual terminations: a stopped child is still running and stays
    // tracked.
    if decode_terminal_status(status).is_none() {
        return;
    }
    let _errno = signal_safe::ErrnoGuard::save();
    if SPAWNED_CHILDREN.take(pid).is_some() {
        queue_command_end(pid, status);
    }
}

// Wait hooks for CommandEnd tracking.
// Note: These hooks interpose the wait family of syscalls to detect when
// child processes exit and send CommandEnd events. The hooks are defined
// at module scope (not in a submodule) because stackable_hooks::hook!
// generates symbols that must be visible to the dynamic linker.

// Hook for waitpid() - the most commonly used wait function.
// waitpid(pid, status, options) waits for a specific child or any child (pid=-1).
stackable_hooks::hook! {
    unsafe fn waitpid(pid: libc::pid_t, status: *mut libc::c_int, options: libc::c_int) -> libc::pid_t => my_waitpid {
        let result = stackable_hooks::call_next!(pid, status, options);

        // result > 0 means a child process was reaped
        // result == 0 with WNOHANG means no child was ready
        // result == -1 means error
        if result > 0 && !status.is_null() {
            let status_val = unsafe { *status };
            process_wait_result(result, status_val);
        }

        result
    }
}

// Hook for wait() - simple wrapper around waitpid(-1, status, 0).
stackable_hooks::hook! {
    unsafe fn wait(status: *mut libc::c_int) -> libc::pid_t => my_wait {
        let result = stackable_hooks::call_next!(status);

        if result > 0 && !status.is_null() {
            let status_val = unsafe { *status };
            process_wait_result(result, status_val);
        }

        result
    }
}

// Hook for wait4() - BSD-style wait with rusage, commonly used on Linux.
// wait4(pid, status, options, rusage) is similar to waitpid but also fills
// in resource usage information.
#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn wait4(pid: libc::pid_t, status: *mut libc::c_int, options: libc::c_int, rusage: *mut libc::rusage) -> libc::pid_t => my_wait4 {
        let result = stackable_hooks::call_next!(pid, status, options, rusage);

        if result > 0 && !status.is_null() {
            let status_val = unsafe { *status };
            process_wait_result(result, status_val);
        }

        result
    }
}

// Hook for wait4() on macOS.
#[cfg(target_os = "macos")]
stackable_hooks::hook! {
    unsafe fn wait4(pid: libc::pid_t, status: *mut libc::c_int, options: libc::c_int, rusage: *mut libc::rusage) -> libc::pid_t => my_wait4 {
        let result = stackable_hooks::call_next!(pid, status, options, rusage);

        if result > 0 && !status.is_null() {
            let status_val = unsafe { *status };
            process_wait_result(result, status_val);
        }

        result
    }
}

// Hook for waitid() - POSIX extended wait function.
// waitid(idtype, id, infop, options) provides more flexibility than waitpid.
// The result is in the siginfo_t structure rather than a simple status integer.
#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn waitid(idtype: libc::idtype_t, id: libc::id_t, infop: *mut libc::siginfo_t, options: libc::c_int) -> libc::c_int => my_waitid {
        let result = stackable_hooks::call_next!(idtype, id, infop, options);

        // waitid returns 0 on success, -1 on error
        // The actual information is in infop
        if result == 0 && !infop.is_null() {
            let info = unsafe { &*infop };

            // Only process if a child actually terminated
            // CLD_EXITED (1) = child called _exit()
            // CLD_KILLED (2) = child killed by signal
            // CLD_DUMPED (3) = child killed by signal and core dumped
            // CLD_STOPPED (5) = child stopped
            // CLD_CONTINUED (6) = child continued
            let si_code = info.si_code;
            let is_terminated = si_code == libc::CLD_EXITED
                || si_code == libc::CLD_KILLED
                || si_code == libc::CLD_DUMPED;

            if is_terminated {
                let pid = info.si_pid();

                // For waitid, we need to reconstruct a wait status from siginfo_t
                // This is a simplified reconstruction
                let status = if si_code == libc::CLD_EXITED {
                    // Child exited normally - construct WIFEXITED status
                    // Exit status is in si_status, shifted left by 8
                    (info.si_status() << 8) & 0xff00
                } else {
                    // Child killed by signal - construct WIFSIGNALED status
                    // Signal number is in si_status
                    info.si_status() & 0x7f
                };

                process_wait_result(pid, status);
            }
        }

        result
    }
}

// Exit hooks for self-reporting CommandEnd
//
// These hooks intercept exit/_exit/_Exit to send a CommandEnd event for the
// current process before it terminates. This is necessary because:
// 1. The wait hooks only capture when THIS process waits for its children
// 2. When THIS process exits, it's the parent that will call wait
// 3. If the parent doesn't have the shim injected, no CommandEnd would be sent
//
// By hooking exit, we can send CommandEnd for ourselves before termination.

/// Send a CommandEnd event for the current process with the given exit code.
///
/// From `exit`, which is not async-signal-safe: it may connect, like any
/// ordinary event.
fn send_self_command_end(exit_code: i32) {
    if crate::silence::is_silent() {
        return;
    }
    // The end is about this process: `send_command_end` names it by its pid.
    let pid = unsafe { libc::getpid() };
    send_command_end(pid, exit_status(exit_code));
}

/// The `_exit` hook's self-report: this process's queued ends, then its own,
/// over this thread's existing connection, or not at all. Async-signal-safe.
///
/// The own end is never queued: the process is about to end, so nothing would
/// drain it, and in a `vfork` child (CPython's `subprocess` calls `_exit` there
/// when `exec` fails) the queue is the parent's memory, where an entry owned
/// by the child would hold a slot for good.
/// @spec specs/Command-Execution-Tracing.md § "9. Signal-context safety"
fn send_self_end_signal_safe(exit_code: libc::c_int) {
    if crate::silence::is_silent() {
        return;
    }
    let _errno = signal_safe::ErrnoGuard::save();
    let pid = signal_safe::getpid();
    let Some((exit_code, signal)) = decode_terminal_status(exit_status(exit_code)) else {
        return;
    };
    let end = CommandEnd {
        command_id: command_id_for_pid(pid),
        exit_code,
        signal,
        end_time_ns: signal_safe::now_ns(),
    };
    with_client_signal_safe(|tc, me| {
        drain_pending_ends(tc, me);
        if tc.broken || tc.owner_pid != me {
            return;
        }
        let Some(client) = tc.client.as_mut() else {
            return;
        };
        if client.owns_connection_identified_by(signal_safe::descriptor_identity) {
            let _ = signal_safe::write_frame(client.raw_handle(), &end, RECORDER_PATIENCE);
        }
    });
}

/// A wait-style status in which `WIFEXITED` holds: `(exit_code << 8)`.
fn exit_status(exit_code: i32) -> libc::c_int {
    (exit_code << 8) & 0xff00
}

// Hook for exit() - standard library exit function
// This is the most commonly used exit function in C/C++ programs.
stackable_hooks::hook! {
    unsafe fn exit(status: libc::c_int) -> ! => my_exit {
        #[cfg(target_os = "linux")]
        if !crate::core::zero_syscall_passthrough() {
            // Send CommandEnd for ourselves before exiting
            send_self_command_end(status);
        }
        #[cfg(not(target_os = "linux"))]
        send_self_command_end(status);

        // Continue with the real exit
        stackable_hooks::call_next!(status)
    }
}

// Hook for _exit() - direct syscall exit (used by _Exit and some low-level code)
// This bypasses atexit handlers and is used by _Exit (C11) and _exit (POSIX).
//
// `_exit` is async-signal-safe, and programs call it from signal handlers
// (to end on SIGTERM) and in forked and vforked children: the self-report
// goes out only over this thread's existing connection, as the wait hooks'
// reports do (see `send_self_end_signal_safe`). A process with none (a forked
// child that never traced anything) is reported by its parent's wait hook
// instead.
// @spec specs/Command-Execution-Tracing.md § "9. Signal-context safety"
stackable_hooks::hook! {
    unsafe fn _exit(status: libc::c_int) -> ! => my_underscore_exit {
        #[cfg(target_os = "linux")]
        if !crate::core::zero_syscall_passthrough() {
            send_self_end_signal_safe(status);
        }
        #[cfg(not(target_os = "linux"))]
        send_self_end_signal_safe(status);

        // Continue with the real _exit
        stackable_hooks::call_next!(status)
    }
}

// ── A seccomp filter installed by this process (Linux) ────────────────────

/// Send what is queued and close this thread's recorder connection, while the
/// process may still make the syscalls that takes. Left open, the connection
/// would be closed by its thread-local destructor inside `exit`, under the
/// filter. A child forked through the hook drops its copy of the parent's; any
/// other child leaves it alone, since after `vfork` it is the parent's own.
#[cfg(target_os = "linux")]
fn release_connection_before_filter() {
    let _errno = signal_safe::ErrnoGuard::save();
    with_client_signal_safe(|tc, me| {
        drain_pending_ends(tc, me);
        if tc.owner_pid == me || crate::fork_window::in_forked_child() {
            tc.client = None;
        }
    });
}

/// Go silent ahead of a filter, and tell the recorder so while the shim still
/// may: the last thing a reader learns about this process from its own shim.
/// Best effort; with no recorder in reach the filter is installed all the same.
///
/// The report goes over a connection of its own, not this thread's: in a child
/// of `vfork` or of a raw `clone` that one is the parent's. It is opened first
/// and written last, so that the report's timestamp is later than any report
/// of another thread. The exception is the child of a multithreaded parent,
/// which has one thread, must not connect, and holds the connection its parent
/// opened for it (`fork_window`).
#[cfg(target_os = "linux")]
fn go_silent_before_filter() {
    // Under an earlier filter nothing may be asked or sent any more.
    if crate::silence::is_silent() {
        crate::silence::begin();
        return;
    }
    let _errno = signal_safe::ErrnoGuard::save();
    let pid = signal_safe::getpid();
    let mut report = ReportsEnd {
        command_id: command_id_for_pid(pid),
        pid,
        // SAFETY: getppid has no preconditions.
        ppid: unsafe { libc::getppid() } as u32,
        executable: get_current_executable(),
        cause: REPORTS_END_SECCOMP_FILTER,
        timestamp_ns: 0,
    };
    if crate::fork_window::in_child_of_threaded_parent() {
        with_client(|client| {
            report.timestamp_ns = signal_safe::now_ns();
            client.send_reports_end(report)
        });
        release_connection_before_filter();
        crate::silence::begin();
        return;
    }
    let connection = TraceGuard::try_enter().and_then(|_guard| bounded_connection());
    release_connection_before_filter();
    crate::silence::begin();
    // The hooks its write and close go through are silent by now.
    if let Some(mut client) = connection {
        report.timestamp_ns = signal_safe::now_ns();
        let _ = client.send_reports_end(report);
    }
}

// `prctl(PR_SET_SECCOMP)` is the one place where the shim learns that a filter
// is about to apply, and the last moment at which its own syscalls are safe.
// The variadic arguments are taken and forwarded as the four `unsigned long`s
// glibc reads (sysdeps/unix/sysv/linux/prctl.c).
// @spec specs/Command-Execution-Tracing.md § "10. Images that run under a seccomp filter (Linux)"
#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn prctl(option: libc::c_int, arg2: libc::c_ulong, arg3: libc::c_ulong, arg4: libc::c_ulong, arg5: libc::c_ulong) -> libc::c_int => my_prctl {
        // A debugger in pass-through reports nothing, so no report ends here.
        if option != libc::PR_SET_SECCOMP || crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!(option, arg2, arg3, arg4, arg5);
        }
        go_silent_before_filter();
        let result = stackable_hooks::call_next!(option, arg2, arg3, arg4, arg5);
        if result != 0 {
            // No filter was installed: go on recording.
            crate::silence::take_back();
        }
        result
    }
}

// ── The directory a spawn changes into (Linux) ────────────────────────────
//
// Recorded against the file-actions object so the veto judges the spawn's
// relative operands where the child will run (`crate::spawn_chdir`,
// specs/Command-Execution-Tracing.md § 8).

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_addchdir_np(file_actions: *mut libc::posix_spawn_file_actions_t, path: *const libc::c_char) -> libc::c_int => my_posix_spawn_file_actions_addchdir_np {
        let result = stackable_hooks::call_next!(file_actions, path);
        if result == 0 && !path.is_null() {
            // SAFETY: the caller passed a C string, which the real call accepted.
            let bytes = unsafe { std::ffi::CStr::from_ptr(path) }.to_bytes();
            crate::spawn_chdir::record_chdir(file_actions, bytes);
        }
        result
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_addfchdir_np(file_actions: *mut libc::posix_spawn_file_actions_t, fd: libc::c_int) -> libc::c_int => my_posix_spawn_file_actions_addfchdir_np {
        let result = stackable_hooks::call_next!(file_actions, fd);
        if result == 0 {
            crate::spawn_chdir::record_fchdir(file_actions, fd);
        }
        result
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_init(file_actions: *mut libc::posix_spawn_file_actions_t) -> libc::c_int => my_posix_spawn_file_actions_init {
        // Storage reused for a new object starts with no directory change.
        crate::spawn_chdir::forget(file_actions);
        stackable_hooks::call_next!(file_actions)
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_destroy(file_actions: *mut libc::posix_spawn_file_actions_t) -> libc::c_int => my_posix_spawn_file_actions_destroy {
        crate::spawn_chdir::forget(file_actions);
        stackable_hooks::call_next!(file_actions)
    }
}

// The file actions an `addfchdir_np` descriptor may have been given another
// file by, recorded in order with the directory changes above.

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_addopen(file_actions: *mut libc::posix_spawn_file_actions_t, fd: libc::c_int, path: *const libc::c_char, oflag: libc::c_int, mode: libc::mode_t) -> libc::c_int => my_posix_spawn_file_actions_addopen {
        let result = stackable_hooks::call_next!(file_actions, fd, path, oflag, mode);
        if result == 0 && !path.is_null() {
            // SAFETY: the caller passed a C string, which the real call accepted.
            let bytes = unsafe { std::ffi::CStr::from_ptr(path) }.to_bytes();
            crate::spawn_chdir::record_open(file_actions, fd, bytes);
        }
        result
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_adddup2(file_actions: *mut libc::posix_spawn_file_actions_t, fd: libc::c_int, newfd: libc::c_int) -> libc::c_int => my_posix_spawn_file_actions_adddup2 {
        let result = stackable_hooks::call_next!(file_actions, fd, newfd);
        if result == 0 {
            crate::spawn_chdir::record_dup2(file_actions, fd, newfd);
        }
        result
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_addclose(file_actions: *mut libc::posix_spawn_file_actions_t, fd: libc::c_int) -> libc::c_int => my_posix_spawn_file_actions_addclose {
        let result = stackable_hooks::call_next!(file_actions, fd);
        if result == 0 {
            crate::spawn_chdir::record_close(file_actions, fd);
        }
        result
    }
}

// glibc 2.34: https://man7.org/linux/man-pages/man3/posix_spawn_file_actions_addclosefrom_np.3.html
#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_addclosefrom_np(file_actions: *mut libc::posix_spawn_file_actions_t, from: libc::c_int) -> libc::c_int => my_posix_spawn_file_actions_addclosefrom_np {
        let result = stackable_hooks::call_next!(file_actions, from);
        if result == 0 {
            crate::spawn_chdir::record_close_from(file_actions, from);
        }
        result
    }
}

// ── pidfd_spawn / pidfd_spawnp (Linux, glibc 2.39) ────────────────────────
//
// https://man7.org/linux/man-pages/man3/pidfd_spawn.3.html: glibc runs them
// through its internal `__spawni`, which no `posix_spawn` hook sees, so the
// exec-time veto is applied here; the propagation layer supplies the rebuilt
// environment (Command-Execution-Tracing.md § 8). The started child is not
// reported as a `CommandStart` from here: it is hooked, and reports itself.

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn pidfd_spawn(pidfd: *mut libc::c_int, path: *const libc::c_char, file_actions: *const libc::posix_spawn_file_actions_t, attrp: *const libc::posix_spawnattr_t, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_pidfd_spawn {
        // glibc 2.39: reached on an older C library only through `dlsym`,
        // and answered as an absent entry point would be
        // (`stackable_hooks::ld_preload::real_exists`).
        if !stackable_hooks::real_exists!("pidfd_spawn") {
            return libc::ENOSYS;
        }
        #[cfg(target_os = "linux")]
        if crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!(pidfd, path, file_actions, attrp, argv, envp);
        }
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_spawn(path, argv, crate::exec_veto::Environment::Given(envp), file_actions, crate::exec_veto::Lookup::AsGiven) } {
            return libc::EPERM;
        }
        stackable_hooks::call_next!(pidfd, path, file_actions, attrp, argv, envp)
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn pidfd_spawnp(pidfd: *mut libc::c_int, file: *const libc::c_char, file_actions: *const libc::posix_spawn_file_actions_t, attrp: *const libc::posix_spawnattr_t, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_pidfd_spawnp {
        // glibc 2.39: reached on an older C library only through `dlsym`,
        // and answered as an absent entry point would be
        // (`stackable_hooks::ld_preload::real_exists`).
        if !stackable_hooks::real_exists!("pidfd_spawnp") {
            return libc::ENOSYS;
        }
        #[cfg(target_os = "linux")]
        if crate::core::zero_syscall_passthrough() {
            return stackable_hooks::call_next!(pidfd, file, file_actions, attrp, argv, envp);
        }
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_spawn(file, argv, crate::exec_veto::Environment::Given(envp), file_actions, crate::exec_veto::Lookup::Search { shell_fallback: false }) } {
            return libc::EPERM;
        }
        stackable_hooks::call_next!(pidfd, file, file_actions, attrp, argv, envp)
    }
}
