// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! # SBI-M4a — external ptrace execve-supervisor
//!
//! A production, reusable [`ExecSupervisor`] that stays attached as the tracer
//! of a static (LD_PRELOAD-immune) target and, at each `execve`/`execveat`
//! syscall-entry stop, asks a caller-supplied policy whether to let the exec
//! proceed unchanged ([`ExecDecision::Local`]) or to substitute a different
//! program image with a forwarded argv ([`ExecDecision::Route`]). This is the
//! mechanism SBI-M4b will wire to the M20 allowlist + `ah agent record
//! --passthrough` — here the decision callback is pluggable and the crate stays
//! free of the real allowlist / launch plumbing.
//!
//! ## Why ptrace (Spike A)
//!
//! A static binary jumps straight to `_start`; `ld.so` never runs, so the shim
//! `.so` never loads and cannot symbol-hook `execve`. Catching the exec needs a
//! syscall-level trap. The head-to-head spike (`spikes/sbi-m4a/`) showed the
//! external ptrace supervisor wins decisively over an in-process seccomp
//! `SIGSYS` handler: the seccomp filter is inherited across the rewritten exec
//! but its handler is reset to `SIG_DFL` and its baked-in PC-allowlist belongs
//! to the ORIGINAL image, so the substitute either dies on `SIGSYS` or re-traps
//! forever. The ptrace tracer, by contrast, *stays attached across execs*
//! natively — which is exactly the property M4a needs.
//!
//! ## Mechanics
//!
//! 1. **Spawn** via SBI-M2 [`TraceeSession::spawn_suspended`] (fork +
//!    `PTRACE_TRACEME` + `execve`, stop at the post-exec `SIGTRAP`). Set
//!    `PTRACE_O_TRACESYSGOOD | TRACEEXEC | TRACECLONE | TRACEFORK | TRACEVFORK |
//!    EXITKILL`, then **pre-mmap a fixed scratch region** at the clean entry stop
//!    (NOT while an execve is mid-flight). Every successful exec gets a
//!    replacement region before the new image reaches `_start`; clone/fork
//!    children inherit the current mapping and metadata without syscall
//!    injection at thread startup.
//! 2. **Supervise loop** driven by `PTRACE_SYSCALL`, multiplexing over ALL
//!    traced tasks via `waitpid(-1, __WALL)`. New children from
//!    clone/fork/vfork announced via `PTRACE_EVENT_*` are tracked per-pid and
//!    `PTRACE_SYSCALL`-continued.
//! 3. **Entry vs exit disambiguation.** `PTRACE_SYSCALL` alternates between the
//!    syscall-entry and syscall-exit stops, but a naive toggle desynchronises
//!    around `execve` (which, under `PTRACE_O_TRACEEXEC`, yields entry →
//!    `PTRACE_EVENT_EXEC` → a phantom exit stop). Instead we ask the kernel for
//!    `PTRACE_GET_SYSCALL_INFO`, whose `op` field distinguishes entry from exit
//!    without confusing a genuine `-ENOSYS` syscall result for an entry stop.
//!    We only inspect `execve` at ENTRY, where the argument registers still hold
//!    the user's pointers.
//!    `TRACESYSGOOD` marks syscall stops as `SIGTRAP|0x80` (surfaced as
//!    `WaitStatus::PtraceSyscall`), distinguishing them from ordinary
//!    `SIGTRAP`s.
//! 4. **Rewrite.** On `Route`, serialize `[program, forwarded argv…]` (NUL
//!    strings + NULL-terminated pointer array) into the tracee scratch region
//!    and repoint the syscall arg registers (`rdi/rsi` for execve; `rsi/rdx` for
//!    execveat). The eager mapping is larger than Linux's maximum accepted exec
//!    argument footprint. Missing or oversized scratch fails closed; the
//!    supervisor never injects a syscall while an exec is pending.
//! 5. **Exit code.** The supervisor returns the *top-level target's* exit code.
//! 6. **Loud failures.** Any ptrace/permission failure returns the SBI-M2
//!    [`StaticInjectError::PermissionDenied`] (or another loud variant) so the
//!    caller falls back to ACP — the target is never silently run un-supervised.
//! 7. **Teardown.** `PTRACE_O_EXITKILL` guarantees the whole tracee tree dies if
//!    the supervisor process dies; on normal completion every task is reaped, so
//!    no zombies/leaks.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CString, c_void};
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ah_proc_contain::linux::pidfd::{PidFd, PidFdError};
use nix::errno::Errno;
use nix::sys::ptrace;
use nix::sys::signal::Signal;
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::Pid;

use crate::error::StaticInjectError;
use crate::{PROT_READ, PROT_WRITE, TraceeSession};

/// `execve(2)` syscall number on x86_64-linux.
#[cfg(target_arch = "x86_64")]
const SYS_EXECVE: u64 = 59;
/// `execveat(2)` syscall number on x86_64-linux.
#[cfg(target_arch = "x86_64")]
const SYS_EXECVEAT: u64 = 322;
/// `execve(2)` syscall number on aarch64-linux (asm-generic).
#[cfg(target_arch = "aarch64")]
const SYS_EXECVE: u64 = 221;
/// `execveat(2)` syscall number on aarch64-linux (asm-generic).
#[cfg(target_arch = "aarch64")]
const SYS_EXECVEAT: u64 = 281;

/// Eager scratch capacity for every executable image.
///
/// Linux caps the combined exec argument/environment footprint at three
/// quarters of the 8 MiB `_STK_LIM` (and may lower it from `RLIMIT_STACK`). An
/// 8 MiB virtual mapping therefore covers every kernel-acceptable argv plus the
/// substitute path and pointer array without allocating at a pending syscall
/// entry. The mapping is private and anonymous, so untouched pages consume no
/// physical memory.
///
/// <https://github.com/torvalds/linux/blob/master/fs/exec.c>
const SCRATCH_LEN: u64 = 8 * 1024 * 1024;

/// A caught `execve`/`execveat` at a syscall-ENTRY stop, presented to the
/// policy callback so it can decide route-vs-local.
#[derive(Debug, Clone)]
pub struct ExecEvent {
    /// The pid of the task performing the exec.
    pub pid: i32,
    /// `true` for `execveat`, `false` for `execve`.
    pub is_execveat: bool,
    /// The program path the tracee is about to exec (from the syscall's path
    /// argument, read out of tracee memory).
    pub path: String,
    /// The argv the tracee passed, read out of tracee memory.
    pub argv: Vec<String>,
}

/// The policy decision for a caught exec.
#[derive(Debug, Clone)]
pub enum ExecDecision {
    /// Let the exec proceed unchanged (the original program runs).
    Local,
    /// Substitute `program` for the image, running it with `argv`. In M4b
    /// `program` is `ah` and `argv` is `["ah","agent","record","--passthrough",
    /// "--", <original argv…>]`; here it is any caller-chosen substitute. `argv`
    /// must include argv[0].
    Route {
        /// The substitute program path to exec instead.
        program: PathBuf,
        /// The full argv (including argv[0]) to hand the substitute.
        argv: Vec<String>,
    },
}

/// A pluggable, side-effect-free (w.r.t. this crate) exec policy. SBI-M4b
/// implements this over the M20 allowlist `match_and_consume`; M4a tests use a
/// mock.
pub trait ExecPolicy {
    /// Decide what to do with a caught exec.
    fn decide(&mut self, event: &ExecEvent) -> ExecDecision;
}

impl<F: FnMut(&ExecEvent) -> ExecDecision> ExecPolicy for F {
    fn decide(&mut self, event: &ExecEvent) -> ExecDecision {
        self(event)
    }
}

/// The result of a completed supervise run.
#[derive(Debug, Clone, Copy)]
pub struct SuperviseOutcome {
    /// The exit code of the top-level target (its `_start`'s `exit`), or
    /// `128 + signo` if it was terminated by a signal.
    pub exit_code: i32,
    /// How many `Route` decisions were applied over the whole run.
    pub routes_applied: u32,
    /// How many exec entry stops were seen (route + local).
    pub execs_seen: u32,
    /// How many obsolete sibling-thread records were pruned while normalizing
    /// successful execs to their single surviving process leader.
    pub exec_thread_records_pruned: u32,
}

/// Per-tracee bookkeeping. A root or successfully exec'd image gets a scratch
/// mapping at a clean instruction boundary. Clone children share that mapping
/// and fork children COW-inherit it; both receive matching metadata. An exec
/// replaces the address space and establishes a fresh mapping.
struct Tracee {
    /// Linux thread-group ID. This identifies obsolete siblings after a
    /// non-leader thread successfully execs.
    tgid: Pid,
    /// `/proc/<pid>/mem` opened O_RDWR for bulk transfers.
    mem: OwnedFd,
    /// Base address of this tracee's scratch region (pre-mmap'd at entry), or
    /// `None` until allocated / after an exec wiped it.
    scratch: Option<u64>,
    /// Current size in bytes of the scratch region.
    scratch_len: u64,
    /// x86_64 reports one synthetic syscall-exit stop after `PTRACE_EVENT_EXEC`.
    /// Scratch allocation is deferred to that stop because single-stepping at
    /// the event itself can consume the synthetic stop without running mmap.
    #[cfg(target_arch = "x86_64")]
    post_exec_scratch_pending: bool,
}

/// One exact process identity transferred to the pre-created cleanup worker.
///
/// Cleanup is intentionally process-group based. A regular pidfd is available
/// since Linux 5.3 and SIGKILL sent through it terminates every thread. This
/// avoids both the Linux 6.9-only `PIDFD_THREAD` flag and any raw-TID operation
/// after a task can have disappeared.
struct CleanupProcess {
    tgid: Pid,
    pidfd: PidFd,
}

/// Bounded cleanup work sent to the worker that is created before ownership
/// transfers from [`TraceeSession`].
struct CleanupRequest {
    processes: Vec<CleanupProcess>,
    deadline: Instant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TraceeDeparture {
    Reaped,
    Vanished,
}

#[derive(Debug)]
struct ExecPayload {
    argv_ptr_bytes: u64,
    prog_bytes: Vec<u8>,
    argv_strings: Vec<Vec<u8>>,
    need: u64,
}

#[derive(Debug)]
struct DeferredExecRoute {
    regs: libc::user_regs_struct,
    is_execveat: bool,
    scratch_base: u64,
    payload: ExecPayload,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ScratchRouteGrant {
    pid: Pid,
    scratch_base: u64,
}

/// Exclusive write ownership for scratch mappings shared by `CLONE_VM` tasks.
///
/// ptrace serializes each task's stops, not stops across a thread group. Two
/// threads can therefore both be waiting at exec syscall entry while the tracer
/// processes their statuses in either order. Continuing the first thread does
/// not prove the kernel consumed its pointers before the tracer handles a stop
/// already queued for the second thread. Ownership consequently lasts through
/// the first route's TRACEEXEC or failed syscall-exit stop.
///
/// The key is the mapping's virtual base. Distinct COW address spaces can reuse
/// the same address, so this can serialize more work than strictly necessary,
/// but it can never admit two writers to genuinely shared memory.
#[derive(Default)]
struct ScratchRouteGate {
    owners: HashMap<u64, Pid>,
    waiters: VecDeque<ScratchRouteGrant>,
}

impl ScratchRouteGate {
    fn request(&mut self, pid: Pid, scratch_base: u64) -> Result<bool, StaticInjectError> {
        if self.owners.values().any(|owner| *owner == pid)
            || self.waiters.iter().any(|waiter| waiter.pid == pid)
        {
            return Err(StaticInjectError::SupervisorLifecycle(format!(
                "tracee {pid} requested overlapping routed exec scratch ownership"
            )));
        }
        if let std::collections::hash_map::Entry::Vacant(entry) = self.owners.entry(scratch_base) {
            entry.insert(pid);
            return Ok(true);
        }
        self.waiters.push_back(ScratchRouteGrant { pid, scratch_base });
        Ok(false)
    }

    fn remove_waiter(&mut self, pid: Pid) {
        self.waiters.retain(|waiter| waiter.pid != pid);
    }

    fn release(&mut self, pid: Pid) -> Option<ScratchRouteGrant> {
        let scratch_base =
            self.owners.iter().find_map(|(base, owner)| (*owner == pid).then_some(*base))?;
        self.owners.remove(&scratch_base);

        let next_index =
            self.waiters.iter().position(|waiter| waiter.scratch_base == scratch_base)?;
        let next = self.waiters.remove(next_index).expect("known waiter index");
        self.owners.insert(scratch_base, next.pid);
        Some(next)
    }

    #[cfg(test)]
    fn owner(&self, scratch_base: u64) -> Option<Pid> {
        self.owners.get(&scratch_base).copied()
    }
}

impl ExecPayload {
    fn new(program: &Path, argv: &[String]) -> Result<Self, StaticInjectError> {
        let prog = program.to_string_lossy().into_owned();
        let argv_ptr_bytes = argv
            .len()
            .checked_add(1)
            .and_then(|count| count.checked_mul(std::mem::size_of::<u64>()))
            .ok_or_else(|| {
                StaticInjectError::SupervisorLifecycle(
                    "routed exec argv pointer array size overflow".into(),
                )
            })?;
        let mut strings_bytes = prog.len().checked_add(1).ok_or_else(|| {
            StaticInjectError::SupervisorLifecycle("routed exec path size overflow".into())
        })?;
        for argument in argv {
            strings_bytes = strings_bytes
                .checked_add(argument.len())
                .and_then(|size| size.checked_add(1))
                .ok_or_else(|| {
                    StaticInjectError::SupervisorLifecycle(
                        "routed exec argument size overflow".into(),
                    )
                })?;
        }
        let need = argv_ptr_bytes.checked_add(strings_bytes).ok_or_else(|| {
            StaticInjectError::SupervisorLifecycle("routed exec payload size overflow".into())
        })?;

        Ok(Self {
            argv_ptr_bytes: u64::try_from(argv_ptr_bytes).map_err(|_| {
                StaticInjectError::SupervisorLifecycle(
                    "routed exec pointer array exceeds addressable scratch".into(),
                )
            })?,
            prog_bytes: cbytes(&prog),
            argv_strings: argv.iter().map(|argument| cbytes(argument)).collect(),
            need: u64::try_from(need).map_err(|_| {
                StaticInjectError::SupervisorLifecycle(
                    "routed exec payload exceeds addressable scratch".into(),
                )
            })?,
        })
    }
}

/// The external ptrace execve-supervisor.
///
/// Construct with [`ExecSupervisor::spawn`], then drive to completion with
/// [`ExecSupervisor::run`], passing a policy. See the module docs for the full
/// mechanism.
pub struct ExecSupervisor {
    /// The top-level (root) tracee pid; its exit code is the supervise result.
    root: Pid,
    /// Per-pid tracee state for the whole traced tree.
    tracees: HashMap<Pid, Tracee>,
    /// Children announced by ptrace but not yet fully registered at their own
    /// stop. The value is their thread-group ID, whose stable pidfd is already
    /// present in `process_pidfds`.
    pending_tracees: HashMap<Pid, Pid>,
    /// Scratch mappings inherited at a parent clone/fork event but not yet
    /// attached because the child's `/proc/<pid>/mem` record was transiently
    /// unavailable. The child's own stop consumes this entry.
    pending_inherited_scratch: HashMap<Pid, (u64, u64)>,
    /// Stable correlations for children whose own initial stop arrived before
    /// the parent's clone/fork event. Keep these tombstones until that event is
    /// consumed so its numeric child ID is never reopened after PID reuse.
    child_first_events: HashMap<Pid, Pid>,
    /// Child-first signal stops already consumed from waitpid but deliberately
    /// not continued until their matching parent event removes the tombstone.
    deferred_child_stops: HashMap<Pid, Signal>,
    /// Routed execs held at syscall entry while another tracee owns the same
    /// inherited scratch mapping.
    deferred_exec_routes: HashMap<Pid, DeferredExecRoute>,
    /// Serializes writes to scratch mappings shared by `CLONE_VM` tasks.
    scratch_route_gate: ScratchRouteGate,
    /// Stable process identities retained independently from per-thread wait
    /// records, so a leader thread exiting cannot remove cleanup ownership for
    /// the rest of its thread group.
    process_pidfds: HashMap<Pid, PidFd>,
    /// Thread groups whose last observed task vanished before wait/reap
    /// confirmation. Their exact pidfds move to `retired_processes` instead of
    /// being discarded when the last task record disappears.
    uncertain_processes: HashSet<Pid>,
    /// Exact identities no longer addressable through `process_pidfds`.
    /// Drop still terminates and reaps them through their retained pidfds.
    retired_processes: Vec<CleanupProcess>,
    /// Set only while a child-creation event has announced an identity that has
    /// not yet been secured by a process pidfd. If that invariant-building path
    /// errors, Drop aborts so `PTRACE_O_EXITKILL` covers the unknown child.
    unowned_child_event: bool,
    routes_applied: u32,
    execs_seen: u32,
    exec_thread_records_pruned: u32,
    cleanup_sender: Option<Sender<CleanupRequest>>,
    cleanup_worker: Option<JoinHandle<()>>,
    drop_reap_timeout: Duration,
    cleanup_worker_timeout: Duration,
    #[cfg(test)]
    fail_after_child_registration: bool,
    #[cfg(test)]
    last_registered_child: Option<Pid>,
}

impl ExecSupervisor {
    /// **Spawn** the target under ptrace (SBI-M2 suspended start), set the
    /// supervise options, and pre-mmap the root tracee's scratch region at the
    /// clean entry stop.
    ///
    /// `argv` must include argv[0]; `envp` is the full environment.
    pub fn spawn(
        target: &Path,
        argv: &[CString],
        envp: &[CString],
    ) -> Result<Self, StaticInjectError> {
        let mut session = TraceeSession::spawn_suspended(target, argv, envp, None)?;
        let root = Pid::from_raw(session.pid());

        // Ask for TRACESYSGOOD (syscall stops flagged as SIGTRAP|0x80) plus
        // exec/clone/fork/vfork events and EXITKILL (whole tree dies with us).
        let opts = ptrace::Options::PTRACE_O_TRACESYSGOOD
            | ptrace::Options::PTRACE_O_TRACEEXEC
            | ptrace::Options::PTRACE_O_TRACECLONE
            | ptrace::Options::PTRACE_O_TRACEFORK
            | ptrace::Options::PTRACE_O_TRACEVFORK
            | ptrace::Options::PTRACE_O_EXITKILL;
        ptrace::setoptions(root, opts).map_err(|e| classify("PTRACE_SETOPTIONS", e))?;

        // Pre-mmap scratch NOW, at the clean entry stop, via the M2
        // syscall-injection path (single-steps a poked `0f 05` at RIP). Doing
        // this while an execve is mid-flight would corrupt the pending syscall.
        let scratch = session.mmap_scratch(SCRATCH_LEN, PROT_READ | PROT_WRITE)?;

        let mem = open_proc_mem(root)?;
        let pidfd = open_process_pidfd(root)?;
        ensure_pidfd_wait_supported(&pidfd)?;
        let mut tracees = HashMap::new();
        tracees.insert(
            root,
            Tracee {
                tgid: root,
                mem,
                scratch: Some(scratch),
                scratch_len: SCRATCH_LEN,
                #[cfg(target_arch = "x86_64")]
                post_exec_scratch_pending: false,
            },
        );
        let mut process_pidfds = HashMap::new();
        process_pidfds.insert(root, pidfd);
        let (cleanup_sender, cleanup_worker) = spawn_cleanup_worker()?;

        // From this point the supervisor owns teardown for the entire tree.
        // Drop the one-tracee injection handle without letting its blocking
        // fallback race the supervisor's bounded multi-tracee cleanup.
        session.relinquish_teardown_ownership();
        drop(session);

        Ok(Self {
            root,
            tracees,
            pending_tracees: HashMap::new(),
            pending_inherited_scratch: HashMap::new(),
            child_first_events: HashMap::new(),
            deferred_child_stops: HashMap::new(),
            deferred_exec_routes: HashMap::new(),
            scratch_route_gate: ScratchRouteGate::default(),
            process_pidfds,
            uncertain_processes: HashSet::new(),
            retired_processes: Vec::new(),
            unowned_child_event: false,
            routes_applied: 0,
            execs_seen: 0,
            exec_thread_records_pruned: 0,
            cleanup_sender: Some(cleanup_sender),
            cleanup_worker: Some(cleanup_worker),
            drop_reap_timeout: Duration::from_secs(2),
            cleanup_worker_timeout: Duration::from_secs(30),
            #[cfg(test)]
            fail_after_child_registration: false,
            #[cfg(test)]
            last_registered_child: None,
        })
    }

    /// The root tracee pid.
    #[must_use]
    pub fn root_pid(&self) -> i32 {
        self.root.as_raw()
    }

    /// **Run the supervise loop to completion**, multiplexing over every traced
    /// task. Returns the root target's exit code plus counters.
    ///
    /// Correctness across execs is the whole point: after the root (or a routed
    /// substitute) execs, the tracer stays attached and the *next* exec is
    /// caught again. Children from clone/fork/vfork are tracked and continued so
    /// the supervisor never deadlocks waiting on a task it forgot to resume.
    pub fn run<P: ExecPolicy>(
        &mut self,
        policy: &mut P,
    ) -> Result<SuperviseOutcome, StaticInjectError> {
        // Kick off the root: PTRACE_SYSCALL to its first syscall-entry stop.
        // The initial session left the root stopped at its post-exec SIGTRAP.
        // Teardown ownership has already moved to this multi-tracee supervisor.
        ptrace::syscall(self.root, None).map_err(|e| classify("PTRACE_SYSCALL", e))?;

        let mut root_exit: Option<i32> = None;

        loop {
            // Wait for ANY traced task. __WALL reaps both "clone children"
            // (thread-like) and ordinary children uniformly.
            let status = match waitpid(Pid::from_raw(-1), Some(WaitPidFlag::__WALL)) {
                Ok(s) => s,
                Err(Errno::ECHILD) => break, // no tracees left
                Err(Errno::EPERM) | Err(Errno::EACCES) => {
                    return Err(StaticInjectError::PermissionDenied {
                        context: "waitpid on tracee tree".into(),
                        errno: Errno::last() as i32,
                        detail: "ptrace wait denied".into(),
                    });
                }
                Err(e) => {
                    return Err(StaticInjectError::Ptrace {
                        op: "waitpid",
                        source: e,
                    });
                }
            };

            match status {
                WaitStatus::PtraceSyscall(pid) => {
                    self.on_syscall_stop(pid, policy)?;
                }
                WaitStatus::PtraceEvent(pid, _sig, event) => {
                    self.on_ptrace_event(pid, event)?;
                }
                WaitStatus::Stopped(pid, sig) => {
                    // A genuine signal-delivery-stop (not a syscall stop). For a
                    // new clone/fork child we see its initial SIGSTOP here.
                    self.ensure_tracked(pid)?;
                    if self.child_first_events.contains_key(&pid) {
                        if self.deferred_child_stops.insert(pid, sig).is_some() {
                            return Err(StaticInjectError::SupervisorLifecycle(format!(
                                "task {pid} reported a duplicate deferred child stop"
                            )));
                        }
                    } else {
                        self.resume_stopped_tracee(pid, sig)?;
                    }
                }
                WaitStatus::Exited(pid, code) => {
                    let grant = self.forget_tracee(pid, TraceeDeparture::Reaped);
                    self.resume_granted_route(grant)?;
                    if pid == self.root {
                        root_exit = Some(code);
                    }
                    if !self.has_tracees() {
                        break;
                    }
                }
                WaitStatus::Signaled(pid, sig, _core) => {
                    let grant = self.forget_tracee(pid, TraceeDeparture::Reaped);
                    self.resume_granted_route(grant)?;
                    if pid == self.root {
                        root_exit = Some(128 + sig as i32);
                    }
                    if !self.has_tracees() {
                        break;
                    }
                }
                WaitStatus::Continued(_) | WaitStatus::StillAlive => {}
            }
        }

        let exit_code = root_exit.ok_or_else(|| {
            StaticInjectError::ChildAbnormalExit("root tracee never reported an exit status".into())
        })?;

        Ok(SuperviseOutcome {
            exit_code,
            routes_applied: self.routes_applied,
            execs_seen: self.execs_seen,
            exec_thread_records_pruned: self.exec_thread_records_pruned,
        })
    }

    /// Remove one task's active and pending wait records.
    ///
    /// A child-first correlation tombstone intentionally survives until the
    /// matching parent event. If a task vanished before wait/reap confirmation,
    /// its exact process identity remains queued for bounded Drop cleanup.
    fn forget_tracee(&mut self, pid: Pid, departure: TraceeDeparture) -> Option<ScratchRouteGrant> {
        self.deferred_exec_routes.remove(&pid);
        self.scratch_route_gate.remove_waiter(pid);
        let grant = self.scratch_route_gate.release(pid);
        let active_tgid = self.tracees.remove(&pid).map(|tracee| tracee.tgid);
        let pending_tgid = self.pending_tracees.remove(&pid);
        self.pending_inherited_scratch.remove(&pid);
        let child_first_tgid = self.child_first_events.get(&pid).copied();
        debug_assert!(
            active_tgid.is_none() || pending_tgid.is_none() || active_tgid == pending_tgid,
            "active and pending records disagree for task {pid}"
        );
        let tgid = active_tgid.or(pending_tgid).or(child_first_tgid);
        let Some(tgid) = tgid else {
            return grant;
        };
        if departure == TraceeDeparture::Vanished {
            self.uncertain_processes.insert(tgid);
        }
        self.release_process_if_untracked(tgid);
        grant
    }

    fn resume_granted_route(
        &mut self,
        mut grant: Option<ScratchRouteGrant>,
    ) -> Result<(), StaticInjectError> {
        while let Some(current) = grant {
            let Some(route) = self.deferred_exec_routes.remove(&current.pid) else {
                grant = self.scratch_route_gate.release(current.pid);
                continue;
            };
            if !self.tracees.contains_key(&current.pid) {
                grant = self.scratch_route_gate.release(current.pid);
                continue;
            }
            if route.scratch_base != current.scratch_base {
                return Err(StaticInjectError::SupervisorLifecycle(format!(
                    "tracee {} was granted scratch {:#x} for a route queued on {:#x}",
                    current.pid, current.scratch_base, route.scratch_base
                )));
            }
            self.rewrite_exec(current.pid, &route)?;
            self.routes_applied += 1;
            self.cont_syscall(current.pid, None)?;
            return Ok(());
        }
        Ok(())
    }

    fn has_tracees(&self) -> bool {
        !self.tracees.is_empty()
            || !self.pending_tracees.is_empty()
            || !self.child_first_events.is_empty()
    }

    /// Prepare and continue a genuine signal-delivery stop.
    fn resume_stopped_tracee(&mut self, pid: Pid, sig: Signal) -> Result<(), StaticInjectError> {
        self.ensure_tracked(pid)?;

        let deliver = match sig {
            Signal::SIGTRAP | Signal::SIGSTOP => None,
            other => Some(other),
        };
        self.cont_syscall(pid, deliver)
    }

    fn release_process_if_untracked(&mut self, tgid: Pid) {
        let still_tracked = self.tracees.values().any(|tracee| tracee.tgid == tgid)
            || self.pending_tracees.values().any(|pending_tgid| *pending_tgid == tgid)
            || self.child_first_events.values().any(|event_tgid| *event_tgid == tgid);
        if still_tracked {
            return;
        }
        let Some(pidfd) = self.process_pidfds.remove(&tgid) else {
            return;
        };
        if self.uncertain_processes.remove(&tgid) {
            self.retired_processes.push(CleanupProcess { tgid, pidfd });
        }
    }

    /// `PTRACE_SYSCALL`-continue `pid`, tolerating an already-vanished task.
    ///
    /// On both supported architectures a sibling's `execve` de-threading or a
    /// group exit can remove a task between its wait status and this continue.
    /// The vanished identity is removed immediately; treating this expected
    /// `ESRCH` as a supervisor failure can strand the remaining traced wrapper
    /// and its zombie child in a mutual wait.
    fn cont_syscall(&mut self, pid: Pid, sig: Option<Signal>) -> Result<(), StaticInjectError> {
        match ptrace::syscall(pid, sig) {
            Ok(()) => Ok(()),
            Err(Errno::ESRCH) => {
                let grant = self.forget_tracee(pid, TraceeDeparture::Vanished);
                self.resume_granted_route(grant)
            }
            Err(e) => Err(classify("PTRACE_SYSCALL", e)),
        }
    }

    /// Handle a `PTRACE_SYSCALL` stop for `pid`: disambiguate entry vs exit,
    /// inspect execs at entry, then PTRACE_SYSCALL-continue.
    ///
    /// Entry/exit disambiguation uses `PTRACE_GET_SYSCALL_INFO` rather than a
    /// fragile alternation toggle or x86's ambiguous `rax == -ENOSYS` heuristic.
    /// This remains synchronized across `PTRACE_EVENT_EXEC` and correctly treats
    /// a failed exec whose real return value is `-ENOSYS` as a syscall exit.
    fn on_syscall_stop<P: ExecPolicy>(
        &mut self,
        pid: Pid,
        policy: &mut P,
    ) -> Result<(), StaticInjectError> {
        self.ensure_tracked(pid)?;

        // A sibling's execve de-threading / group exit can zap a task between
        // dequeuing its stop and reading its registers on either architecture.
        // Remove that vanished identity so teardown can never target a reused
        // TID.
        let regs = match self.get_regs(pid) {
            Ok(r) => r,
            Err(e) if is_task_gone(&e) => {
                let grant = self.forget_tracee(pid, TraceeDeparture::Vanished);
                self.resume_granted_route(grant)?;
                return Ok(());
            }
            Err(e) => return Err(e),
        };

        let is_entry = match syscall_is_entry(pid) {
            Ok(entry) => entry,
            Err(error) if is_task_gone(&error) => {
                let grant = self.forget_tracee(pid, TraceeDeparture::Vanished);
                self.resume_granted_route(grant)?;
                return Ok(());
            }
            Err(error) => return Err(error),
        };

        #[cfg(target_arch = "x86_64")]
        let nr = regs.orig_rax;
        #[cfg(target_arch = "aarch64")]
        let nr = regs.regs[8];

        #[cfg(target_arch = "x86_64")]
        if self.tracees.get(&pid).is_some_and(|tracee| tracee.post_exec_scratch_pending) {
            if is_entry {
                return Err(StaticInjectError::SupervisorLifecycle(format!(
                    "tracee {pid} reached a syscall entry before its post-exec scratch allocation"
                )));
            }
            // Under TRACEEXEC, this is the synthetic exec syscall-exit stop. The
            // old syscall has completed but `_start` has not run, making it the
            // first safe x86_64 injection point in the new image. Injecting at
            // PTRACE_EVENT_EXEC itself can merely consume this stop and return a
            // stale register value.
            let base = self.inject_mmap(pid, SCRATCH_LEN, PROT_READ | PROT_WRITE)?;
            let tracee = self.tracees.get_mut(&pid).expect("tracked");
            tracee.scratch = Some(base);
            tracee.scratch_len = SCRATCH_LEN;
            tracee.post_exec_scratch_pending = false;
        }

        let is_exec = nr == SYS_EXECVE || nr == SYS_EXECVEAT;
        if !is_entry && is_exec {
            // A failed exec returns through a syscall-exit stop. At that point
            // the kernel has finished consuming the rewritten path and argv,
            // so another tracee may safely reuse the shared mapping. Successful
            // execs release at TRACEEXEC instead.
            let grant = self.scratch_route_gate.release(pid);
            self.resume_granted_route(grant)?;
        }

        if is_entry && is_exec && !self.handle_exec_entry(pid, &regs, nr == SYS_EXECVEAT, policy)? {
            // A queued route remains ptrace-stopped at its untouched exec entry.
            // `resume_granted_route` rewrites and continues it after ownership
            // of the inherited scratch address transfers.
            return Ok(());
        }

        // Continue to the next syscall stop. A rewritten execve that succeeds
        // surfaces as PTRACE_EVENT_EXEC (handled in on_ptrace_event) before its
        // phantom exit stop.
        self.cont_syscall(pid, None)?;
        Ok(())
    }

    /// At an `execve`/`execveat` syscall-ENTRY stop: read path+argv, ask the
    /// policy, and on `Route` rewrite the tracee's argument registers to point
    /// at a substitute image + forwarded argv written into the scratch region.
    fn handle_exec_entry<P: ExecPolicy>(
        &mut self,
        pid: Pid,
        regs: &libc::user_regs_struct,
        is_execveat: bool,
        policy: &mut P,
    ) -> Result<bool, StaticInjectError> {
        // x86_64: execve(rdi=path, rsi=argv, rdx=envp);
        //          execveat(rdi=dirfd, rsi=path, rdx=argv, r10=envp, r8=flags).
        #[cfg(target_arch = "x86_64")]
        let (path_ptr, argv_ptr) = if is_execveat {
            (regs.rsi, regs.rdx)
        } else {
            (regs.rdi, regs.rsi)
        };

        // aarch64: execve(x0=path, x1=argv, x2=envp);
        //          execveat(x0=dirfd, x1=path, x2=argv, x3=envp, x4=flags).
        #[cfg(target_arch = "aarch64")]
        let (path_ptr, argv_ptr) = if is_execveat {
            (regs.regs[1], regs.regs[2])
        } else {
            (regs.regs[0], regs.regs[1])
        };

        let path = self.read_cstr(pid, path_ptr)?;
        let argv = self.read_argv(pid, argv_ptr)?;
        self.execs_seen += 1;

        let event = ExecEvent {
            pid: pid.as_raw(),
            is_execveat,
            path,
            argv,
        };

        match policy.decide(&event) {
            ExecDecision::Local => Ok(true),
            ExecDecision::Route { program, argv } => {
                let payload = ExecPayload::new(&program, &argv)?;
                let scratch_base = self.ensure_scratch(pid, payload.need)?;
                let route = DeferredExecRoute {
                    regs: *regs,
                    is_execveat,
                    scratch_base,
                    payload,
                };
                if !self.scratch_route_gate.request(pid, scratch_base)? {
                    if self.deferred_exec_routes.insert(pid, route).is_some() {
                        self.scratch_route_gate.remove_waiter(pid);
                        return Err(StaticInjectError::SupervisorLifecycle(format!(
                            "tracee {pid} replaced an existing deferred routed exec"
                        )));
                    }
                    return Ok(false);
                }

                if let Err(error) = self.rewrite_exec(pid, &route) {
                    let _ = self.scratch_route_gate.release(pid);
                    return Err(error);
                }
                self.routes_applied += 1;
                Ok(true)
            }
        }
    }

    /// Rewrite the pending exec so `program` runs with `argv`. Serializes the
    /// program path string, each argv string, and a NULL-terminated pointer
    /// array into the tracee scratch region, then repoints the syscall's
    /// path/argv registers.
    fn rewrite_exec(
        &mut self,
        pid: Pid,
        route: &DeferredExecRoute,
    ) -> Result<(), StaticInjectError> {
        // The exec has two independent pointer arguments we rewrite:
        //   * the PATH string (`program`) — the image the kernel loads;
        //   * the ARGV pointer array — `argv` verbatim (the caller supplies the
        //     full argv INCLUDING argv[0]; we do NOT synthesise argv[0] from the
        //     path, so a caller can present a different argv[0] than the path,
        //     exactly like `execve` allows).
        //
        // Memory layout in the scratch region:
        //   [argv ptr array: (argv.len()+1) * 8]  ← NULL-terminated
        //   [program path string\0]
        //   [argv[0]\0][argv[1]\0]...
        let payload = &route.payload;
        let base = self.ensure_scratch(pid, payload.need)?;
        if base != route.scratch_base {
            return Err(StaticInjectError::SupervisorLifecycle(format!(
                "tracee {pid} scratch mapping changed while its routed exec was deferred"
            )));
        }

        // Strings live after the argv pointer array. Write the program path
        // string first, then each argv string; record the argv string addrs.
        let mut str_addr = base + payload.argv_ptr_bytes;
        let prog_path_addr = str_addr;
        self.write_mem_all(pid, str_addr, &payload.prog_bytes)?;
        str_addr += payload.prog_bytes.len() as u64;

        let mut argv_ptrs: Vec<u64> = Vec::with_capacity(payload.argv_strings.len() + 1);
        for s in &payload.argv_strings {
            self.write_mem_all(pid, str_addr, s)?;
            argv_ptrs.push(str_addr);
            str_addr += s.len() as u64;
        }
        argv_ptrs.push(0); // NULL terminator

        // Write the argv pointer array at the base of the scratch region.
        let mut pa = Vec::with_capacity(payload.argv_ptr_bytes as usize);
        for p in &argv_ptrs {
            pa.extend_from_slice(&p.to_le_bytes());
        }
        self.write_mem_all(pid, base, &pa)?;

        // Repoint the argument registers; keep the same syscall nr. For
        // execveat we leave dirfd (rdi/x0) as-is because the substitute path is
        // absolute (AT_FDCWD is irrelevant for an absolute path).
        let mut new = route.regs;
        #[cfg(target_arch = "x86_64")]
        {
            if route.is_execveat {
                new.rsi = prog_path_addr; // path
                new.rdx = base; // argv
            } else {
                new.rdi = prog_path_addr; // path
                new.rsi = base; // argv
            }
        }
        // aarch64: execve path=x0/argv=x1; execveat path=x1/argv=x2.
        #[cfg(target_arch = "aarch64")]
        {
            if route.is_execveat {
                new.regs[1] = prog_path_addr; // path (x1)
                new.regs[2] = base; // argv (x2)
            } else {
                new.regs[0] = prog_path_addr; // path (x0)
                new.regs[1] = base; // argv (x1)
            }
        }
        self.set_regs(pid, new)?;
        Ok(())
    }

    /// Validate that the eager scratch mapping can hold one routed exec.
    ///
    /// This runs at a pending exec syscall entry and therefore must never inject
    /// a syscall on either architecture. Missing or oversized scratch fails
    /// closed before tracee memory or registers are modified.
    fn ensure_scratch(&self, pid: Pid, need: u64) -> Result<u64, StaticInjectError> {
        let tracee = self.tracees.get(&pid).expect("tracked");
        match tracee.scratch {
            Some(base) if need <= tracee.scratch_len => Ok(base),
            Some(_) => Err(StaticInjectError::SupervisorLifecycle(format!(
                "tracee {pid} routed exec requires {need} scratch bytes but only {} were eagerly allocated; refusing pending-entry mmap injection",
                tracee.scratch_len
            ))),
            None => Err(StaticInjectError::SupervisorLifecycle(format!(
                "tracee {pid} has no eager scratch mapping; refusing pending-entry mmap injection"
            ))),
        }
    }

    // --- per-pid memory / register helpers -----------------------------------
    //
    // Spawn-time scratch allocation uses the proven M2 `TraceeSession` path.
    // After ownership transfers, every task uses its own `/proc/<pid>/mem` fd
    // in `Tracee`, and register access goes through ptrace directly.

    #[cfg(target_arch = "x86_64")]
    fn get_regs(&self, pid: Pid) -> Result<libc::user_regs_struct, StaticInjectError> {
        ptrace::getregs(pid).map_err(|e| classify("GETREGS", e))
    }

    #[cfg(target_arch = "x86_64")]
    fn set_regs(&self, pid: Pid, regs: libc::user_regs_struct) -> Result<(), StaticInjectError> {
        ptrace::setregs(pid, regs).map_err(|e| classify("SETREGS", e))
    }

    /// aarch64: nix `getregs`/`setregs` are x86-only, so registers go through
    /// `PTRACE_GETREGSET`/`SETREGSET` over the `NT_PRSTATUS` regset (same as the
    /// aarch64 driver / notifier). The `user_regs_struct` is
    /// `{ regs:[u64;31], sp, pc, pstate }`.
    #[cfg(target_arch = "aarch64")]
    fn get_regs(&self, pid: Pid) -> Result<libc::user_regs_struct, StaticInjectError> {
        getregset(pid)
    }

    #[cfg(target_arch = "aarch64")]
    fn set_regs(&self, pid: Pid, regs: libc::user_regs_struct) -> Result<(), StaticInjectError> {
        setregset(pid, &regs)
    }

    /// Inject `mmap(NULL, len, prot, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0)` into a
    /// stopped tracee via the M2 PEEK/POKE/SETREGS/SINGLESTEP dance. Works for
    /// ANY tracee (root or clone/fork child) and, unlike the M2 session helper,
    /// reads the CURRENT registers (so it is correct even after the root has
    /// execed and its M2-captured entry regs are stale).
    fn inject_mmap(&self, pid: Pid, len: u64, prot: u64) -> Result<u64, StaticInjectError> {
        let (nr, args) = crate::mmap_anon_args(len, prot);
        let ret = inject_syscall_for(pid, nr, args)?;
        if (-4095..0).contains(&ret) {
            let errno = (-ret) as i32;
            return Err(StaticInjectError::InjectedSyscall {
                nr,
                errno,
                detail: Errno::from_raw(errno).desc().to_string(),
            });
        }
        Ok(ret as u64)
    }

    fn read_mem(&self, pid: Pid, addr: u64, buf: &mut [u8]) -> Result<usize, StaticInjectError> {
        if buf.is_empty() {
            return Ok(0);
        }
        // Always go through the per-pid `/proc/<pid>/mem` fd in `Tracee`, which
        // is (re)opened at spawn AND after every `PTRACE_EVENT_EXEC`. A fd
        // opened before an execve reads/writes the OLD address space's page
        // cache on this kernel, so it must be refreshed across the exec — the
        // spawn-time session handle is no longer retained or used by the
        // supervise loop for exactly this reason.
        let t = self.tracees.get(&pid).expect("tracked");
        let n = unsafe {
            libc::pread(
                t.mem.as_raw_fd(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                addr as libc::off_t,
            )
        };
        if n < 0 {
            return Err(proc_mem_error("pread", "reading child memory"));
        }
        Ok(n as usize)
    }

    fn write_mem_all(&self, pid: Pid, addr: u64, buf: &[u8]) -> Result<(), StaticInjectError> {
        let t = self.tracees.get(&pid).expect("tracked");
        let n = unsafe {
            libc::pwrite(
                t.mem.as_raw_fd(),
                buf.as_ptr().cast(),
                buf.len(),
                addr as libc::off_t,
            )
        };
        if n < 0 {
            return Err(proc_mem_error("pwrite", "writing child memory"));
        }
        if n as usize != buf.len() {
            return Err(StaticInjectError::ProcMem {
                op: "pwrite",
                detail: format!("short write: {n} of {}", buf.len()),
            });
        }
        Ok(())
    }

    /// Read a NUL-terminated C string from tracee memory.
    fn read_cstr(&self, pid: Pid, addr: u64) -> Result<String, StaticInjectError> {
        if addr == 0 {
            return Ok(String::new());
        }
        let mut out = Vec::new();
        let mut buf = [0u8; 256];
        let mut off = 0u64;
        loop {
            let n = self.read_mem(pid, addr + off, &mut buf)?;
            if n == 0 {
                break;
            }
            if let Some(p) = buf[..n].iter().position(|&b| b == 0) {
                out.extend_from_slice(&buf[..p]);
                break;
            }
            out.extend_from_slice(&buf[..n]);
            off += n as u64;
            if out.len() > 64 * 1024 {
                break; // pathological / unterminated
            }
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Read a NULL-terminated argv pointer array from tracee memory.
    fn read_argv(&self, pid: Pid, addr: u64) -> Result<Vec<String>, StaticInjectError> {
        if addr == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut i = 0u64;
        loop {
            let mut p = [0u8; 8];
            if self.read_mem(pid, addr + i * 8, &mut p)? != 8 {
                break;
            }
            let ptr = u64::from_le_bytes(p);
            if ptr == 0 {
                break;
            }
            out.push(self.read_cstr(pid, ptr)?);
            i += 1;
            if i > 4096 {
                break; // pathological
            }
        }
        Ok(out)
    }

    // --- event / lifecycle handling ------------------------------------------

    /// Handle a `PTRACE_EVENT_*` stop.
    fn on_ptrace_event(&mut self, pid: Pid, event: i32) -> Result<(), StaticInjectError> {
        self.ensure_event_tracee(pid)?;
        match event {
            libc::PTRACE_EVENT_EXEC => {
                // A non-leader thread that successfully execs assumes the
                // thread-group leader's PID. PTRACE_GETEVENTMSG reports its
                // former TID. The kernel guarantees all sibling threads are
                // dead at this stop, so retain only the new leader identity.
                // Keeping an old TID risks later signaling an unrelated process
                // after PID reuse during teardown.
                //
                // https://man7.org/linux/man-pages/man2/ptrace.2.html
                let former_tid = ptrace::getevent(pid)
                    .map(|tid| Pid::from_raw(tid as i32))
                    .map_err(|e| classify("PTRACE_GETEVENTMSG(exec)", e))?;
                let (pruned, mut grants) = self.prune_exec_sibling_records(pid, former_tid);
                self.exec_thread_records_pruned =
                    self.exec_thread_records_pruned.saturating_add(pruned as u32);

                // The successful exec has consumed the route owner's scratch
                // pointers. A leader exec owns under `pid`. A non-leader exec
                // owned under `former_tid`; pruning also retired route state
                // keyed by `pid` that belonged to the replaced leader.
                if former_tid == pid {
                    if let Some(grant) = self.scratch_route_gate.release(pid) {
                        grants.push(grant);
                    }
                }

                // A successful execve completed. The old address space (and our
                // scratch mapping) is gone, so drop the stale scratch before
                // establishing one in the fresh image. The `rax == -ENOSYS`
                // entry test in `on_syscall_stop` distinguishes the phantom
                // exit stop that follows; x86_64 also uses that stop for the
                // pending scratch allocation recorded below.
                //
                // Critically, REOPEN `/proc/<pid>/mem`: the fd opened before
                // this execve reads/writes the OLD address space, so reads of
                // the new image's argv (for a subsequent exec) would come back
                // empty and writes would short-write. A fresh fd binds to the
                // new mm.
                let fresh = open_proc_mem(pid)?;
                {
                    let t = self.tracees.get_mut(&pid).expect("tracked");
                    t.tgid = pid;
                    t.mem = fresh;
                    t.scratch = None;
                    t.scratch_len = 0;

                    // Injecting at a new thread's initial SIGSTOP can corrupt
                    // libc's clone/rseq startup state; on x86_64 this manifested
                    // as SIGBUS while a routed Tokio process created its runtime.
                    // x86_64 must first consume the synthetic exec syscall-exit,
                    // so `on_syscall_stop` allocates there before `_start` runs.
                    #[cfg(target_arch = "x86_64")]
                    {
                        t.post_exec_scratch_pending = true;
                    }
                }

                // aarch64 has no equivalent x86 synthetic-stop requirement and
                // cannot safely inject at a pending execve entry because
                // changing x8 through NT_PRSTATUS does not re-select the
                // latched syscall. Allocate directly at the exec event, as the
                // established aarch64 path does.
                #[cfg(target_arch = "aarch64")]
                {
                    let base = self.inject_mmap(pid, SCRATCH_LEN, PROT_READ | PROT_WRITE)?;
                    let t = self.tracees.get_mut(&pid).expect("tracked");
                    t.scratch = Some(base);
                    t.scratch_len = SCRATCH_LEN;
                }

                for grant in grants {
                    self.resume_granted_route(Some(grant))?;
                }
                self.cont_syscall(pid, None)?;
            }
            libc::PTRACE_EVENT_CLONE | libc::PTRACE_EVENT_FORK | libc::PTRACE_EVENT_VFORK => {
                // The new child's pid is available via PTRACE_GETEVENTMSG. The
                // child is auto-traced and reports its own initial stop. Secure
                // cleanup ownership for its entire thread group before
                // continuing the parent; `/proc/<child>/mem` may still be
                // transiently unavailable until the child's own stop.
                self.unowned_child_event = true;
                let msg = ptrace::getevent(pid)
                    .map_err(|error| classify("PTRACE_GETEVENTMSG(child)", error))?;
                let child = Pid::from_raw(msg as i32);
                self.register_announced_child(child)?;
                self.unowned_child_event = false;

                #[cfg(test)]
                {
                    self.last_registered_child = Some(child);
                    if self.fail_after_child_registration {
                        return Err(StaticInjectError::SupervisorLifecycle(
                            "forced failure after child identity registration".into(),
                        ));
                    }
                }

                // A clone child shares the parent's mapping, a fork child
                // COW-inherits it, and a vfork child shares it while the parent
                // remains suspended. Preserve that kernel-provided mapping in
                // metadata instead of injecting a syscall at child startup or
                // at a pending exec entry.
                let parent_scratch =
                    self.tracees.get(&pid).and_then(|t| t.scratch.map(|b| (b, t.scratch_len)));
                if let Some(scratch) = parent_scratch {
                    self.pending_inherited_scratch.insert(child, scratch);
                }

                // Best-effort pre-registration makes the memory fd ready before
                // the child's stop. Any error is retried and propagated at that
                // stop; inherited scratch remains pending until registration.
                let _ = self.ensure_tracked(child);

                if let Some(signal) = self.deferred_child_stops.remove(&child) {
                    self.resume_stopped_tracee(child, signal)?;
                }
                self.cont_syscall(pid, None)?;
            }
            _ => {
                // Any other event (e.g. VFORK_DONE if ever enabled): just
                // continue.
                self.cont_syscall(pid, None)?;
            }
        }
        Ok(())
    }

    /// Remove every obsolete task identity after successful exec de-threading.
    ///
    /// `kernel_clone()` holds a `struct pid` reference across
    /// `ptrace_event_pid()`, so an unmatched child ID cannot be reused while
    /// its parent event remains stopped. If a sibling execs first, de-threading
    /// kills that stopped parent and its deferred child; neither stop can later
    /// be resumed, so their correlation records must be removed together.
    ///
    /// https://github.com/torvalds/linux/blob/master/kernel/fork.c#L2597-L2625
    fn prune_exec_sibling_records(
        &mut self,
        pid: Pid,
        former_tid: Pid,
    ) -> (usize, Vec<ScratchRouteGrant>) {
        let mut obsolete = HashSet::new();
        obsolete.extend(
            self.tracees
                .iter()
                .filter_map(|(task, tracee)| (*task != pid && tracee.tgid == pid).then_some(*task)),
        );
        obsolete.extend(
            self.pending_tracees
                .iter()
                .filter_map(|(task, tgid)| (*task != pid && *tgid == pid).then_some(*task)),
        );
        obsolete.extend(
            self.child_first_events
                .iter()
                .filter_map(|(task, tgid)| (*task != pid && *tgid == pid).then_some(*task)),
        );
        if former_tid != pid
            && (self.tracees.contains_key(&former_tid)
                || self.pending_tracees.contains_key(&former_tid)
                || self.child_first_events.contains_key(&former_tid))
        {
            obsolete.insert(former_tid);
        }

        // A non-leader exec reuses the old leader's numeric PID for the
        // survivor. Route state already keyed by `pid` belongs to that dead
        // leader, while the successful exec route is keyed by `former_tid`.
        // Retire both generations before any owner release can promote a dead
        // waiter under the reused PID.
        let mut obsolete_routes = obsolete.clone();
        if former_tid != pid {
            obsolete_routes.insert(pid);
        }

        // Remove all dead waiters before releasing any dead owner. Otherwise a
        // killed sibling could be promoted and resumed after exec de-threading.
        for task in &obsolete_routes {
            self.deferred_exec_routes.remove(task);
            self.scratch_route_gate.remove_waiter(*task);
        }
        let mut grants = Vec::new();
        for task in &obsolete_routes {
            if let Some(grant) = self.scratch_route_gate.release(*task) {
                grants.push(grant);
            }
        }
        for task in &obsolete {
            self.tracees.remove(task);
            self.pending_tracees.remove(task);
            self.pending_inherited_scratch.remove(task);
            self.child_first_events.remove(task);
            self.deferred_child_stops.remove(task);
        }
        (obsolete.len(), grants)
    }

    /// Restore bookkeeping for a task that has itself reported a ptrace event.
    ///
    /// Unlike an unknown signal stop, this task is not an uncorrelated new
    /// child. In particular, an exec survivor may have lost its old task record
    /// to an expected ESRCH de-thread race. Re-register it without creating a
    /// child-first tombstone that would wait for a parent event that cannot
    /// exist.
    fn ensure_event_tracee(&mut self, pid: Pid) -> Result<(), StaticInjectError> {
        if self.tracees.contains_key(&pid) {
            self.apply_pending_inherited_scratch(pid);
            self.pending_tracees.remove(&pid);
            return Ok(());
        }
        let tgid = self.pending_tracees.get(&pid).copied().map_or_else(|| read_tgid(pid), Ok)?;
        self.ensure_process_pidfd(tgid)?;
        let mem = open_proc_mem(pid)?;
        let inherited = self.pending_inherited_scratch.remove(&pid);
        self.tracees.insert(
            pid,
            Tracee {
                tgid,
                mem,
                scratch: inherited.map(|(base, _)| base),
                scratch_len: inherited.map_or(0, |(_, len)| len),
                #[cfg(target_arch = "x86_64")]
                post_exec_scratch_pending: false,
            },
        );
        self.pending_tracees.remove(&pid);
        self.uncertain_processes.remove(&tgid);
        Ok(())
    }

    /// Ensure `pid` has a complete `Tracee` entry.
    ///
    /// Clone/fork event handling may call this speculatively after first
    /// recording the child's process pidfd. Callers handling an actual stop
    /// must propagate every error: continuing a live tracee without its memory
    /// fd would violate exec interception.
    fn ensure_tracked(&mut self, pid: Pid) -> Result<(), StaticInjectError> {
        if self.tracees.contains_key(&pid) {
            self.apply_pending_inherited_scratch(pid);
            // A child's own stop can race ahead of its parent's clone event.
            // The later event may transiently add the already-complete task to
            // `pending_tracees`; normalize that duplicate before continuing.
            self.pending_tracees.remove(&pid);
            return Ok(());
        }
        let tgid = if let Some(tgid) = self.pending_tracees.get(&pid).copied() {
            tgid
        } else {
            // The kernel may report the child's initial stop before the
            // parent's clone/fork event. Until a process pidfd is secured, an
            // error must make Drop abort so PTRACE_O_EXITKILL covers that child.
            self.unowned_child_event = true;
            if self.child_first_events.contains_key(&pid) {
                return Err(StaticInjectError::SupervisorLifecycle(format!(
                    "numeric task ID {pid} was reused before its parent event was consumed"
                )));
            }
            let tgid = read_tgid(pid)?;
            self.ensure_process_pidfd(tgid)?;
            self.pending_tracees.insert(pid, tgid);
            if self.child_first_events.insert(pid, tgid).is_some() {
                return Err(StaticInjectError::SupervisorLifecycle(format!(
                    "numeric task ID {pid} produced overlapping child-first generations"
                )));
            }
            self.unowned_child_event = false;
            tgid
        };
        let mem = open_proc_mem(pid)?;
        let inherited = self.pending_inherited_scratch.remove(&pid);
        self.tracees.insert(
            pid,
            Tracee {
                tgid,
                mem,
                scratch: inherited.map(|(base, _)| base),
                scratch_len: inherited.map_or(0, |(_, len)| len),
                #[cfg(target_arch = "x86_64")]
                post_exec_scratch_pending: false,
            },
        );
        self.pending_tracees.remove(&pid);
        Ok(())
    }

    fn apply_pending_inherited_scratch(&mut self, pid: Pid) {
        let Some((base, len)) = self.pending_inherited_scratch.remove(&pid) else {
            return;
        };
        let tracee = self.tracees.get_mut(&pid).expect("pending scratch requires a tracee");
        if tracee.scratch.is_none() {
            tracee.scratch = Some(base);
            tracee.scratch_len = len;
        }
    }

    /// Correlate a parent clone/fork event with its exact child identity.
    ///
    /// If the child's own stop arrived first, use the retained tombstone and
    /// pidfd rather than reopening `/proc/<numeric-pid>` after that child may
    /// already have exited and been reaped.
    fn register_announced_child(&mut self, child: Pid) -> Result<Pid, StaticInjectError> {
        if let Some(tgid) = self.child_first_events.remove(&child) {
            if !self.process_pidfds.contains_key(&tgid) {
                return Err(StaticInjectError::SupervisorLifecycle(format!(
                    "child-first event for task {child} lost process identity {tgid}"
                )));
            }
            self.release_process_if_untracked(tgid);
            return Ok(tgid);
        }

        let tgid = read_tgid(child)?;
        self.ensure_process_pidfd(tgid)?;
        self.pending_tracees.insert(child, tgid);
        Ok(tgid)
    }

    /// Retain one regular process pidfd per thread group.
    ///
    /// A process pidfd is sufficient for SIGKILL and remains valid even if the
    /// original leader thread exits while sibling threads continue.
    fn ensure_process_pidfd(&mut self, tgid: Pid) -> Result<(), StaticInjectError> {
        if self.process_pidfds.contains_key(&tgid) {
            return Ok(());
        }
        let pidfd = open_process_pidfd(tgid)?;
        self.process_pidfds.insert(tgid, pidfd);
        Ok(())
    }
}

impl Drop for ExecSupervisor {
    fn drop(&mut self) {
        if self.unowned_child_event {
            // A child-creation event was observed but its process identity could
            // not be secured. Exiting this supervisor process is the only
            // race-free way to make PTRACE_O_EXITKILL cover that unknown child.
            std::process::abort();
        }

        // Belt and braces: EXITKILL already guarantees the tree dies with us if
        // we crash. On a normal early drop, signal every process group before
        // reaping anything: parents and children may otherwise be waiting on
        // one another. Per-thread records are deliberately not signaled.
        self.tracees.clear();
        self.pending_tracees.clear();
        self.pending_inherited_scratch.clear();
        self.child_first_events.clear();
        self.deferred_child_stops.clear();
        self.deferred_exec_routes.clear();
        self.scratch_route_gate = ScratchRouteGate::default();
        self.uncertain_processes.clear();
        let mut remaining: Vec<CleanupProcess> = self
            .process_pidfds
            .drain()
            .map(|(tgid, pidfd)| CleanupProcess { tgid, pidfd })
            .collect();
        remaining.append(&mut self.retired_processes);
        for process in &remaining {
            if let Err(error) = terminate_process(process) {
                abort_cleanup(format!(
                    "failed to terminate process {}: {error}",
                    process.tgid
                ));
            }
        }

        let deadline = Instant::now() + self.drop_reap_timeout;
        while !remaining.is_empty() && Instant::now() < deadline {
            remaining = retain_pending_processes(remaining);
            if !remaining.is_empty() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        let handed_off = !remaining.is_empty();
        let Some(sender) = self.cleanup_sender.take() else {
            // A constructed supervisor always owns exactly one sender. Abort
            // instead of panicking from Drop, which could double-panic while an
            // earlier supervision error is already unwinding.
            std::process::abort();
        };
        let request = CleanupRequest {
            processes: remaining,
            deadline: Instant::now() + self.cleanup_worker_timeout,
        };
        if sender.send(request).is_err() {
            // The worker is created before teardown ownership transfers and
            // cannot exit before receiving this one request. Violating that
            // invariant leaves no safe bounded cleanup path; fail closed so
            // PTRACE_O_EXITKILL terminates every tracee.
            std::process::abort();
        }
        drop(sender);

        if handed_off {
            // The pre-created worker now owns every pidfd and all reaping.
            drop(self.cleanup_worker.take());
        } else if let Some(worker) = self.cleanup_worker.take() {
            let _ = worker.join();
        }
    }
}

// --- free helpers ------------------------------------------------------------

/// `true` iff `e` is a ptrace error whose errno is `ESRCH` — i.e. the target
/// task vanished between its stop and the ptrace operation. This is an expected
/// race in a multi-threaded tracee on both supported architectures.
fn is_task_gone(e: &StaticInjectError) -> bool {
    matches!(
        e,
        StaticInjectError::Ptrace {
            source: Errno::ESRCH,
            ..
        }
    )
}

/// Deliver SIGKILL to one exact process identity.
fn terminate_process(process: &CleanupProcess) -> Result<(), PidFdError> {
    match process.pidfd.kill() {
        Ok(()) | Err(PidFdError::ProcessNotFound) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Create the lifecycle worker before the supervisor assumes teardown
/// ownership. Thread-creation failure is therefore a normal spawn error, not a
/// destructor-time choice between blocking and abandoning tracees.
fn spawn_cleanup_worker() -> Result<(Sender<CleanupRequest>, JoinHandle<()>), StaticInjectError> {
    let (sender, receiver) = channel();
    let worker = std::thread::Builder::new()
        .name("static-supervisor-reaper".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            if let Ok(request) = receiver.recv() {
                reap_terminated_processes(request);
            }
        })
        .map_err(|error| {
            StaticInjectError::SupervisorLifecycle(format!(
                "failed to create cleanup worker: {error}"
            ))
        })?;
    Ok((sender, worker))
}

/// Poll every outstanding process in rounds so one delayed exit cannot prevent
/// ready siblings from being reaped. Permanent kernel errors and the hard
/// deadline abort the supervisor process, activating PTRACE_O_EXITKILL instead
/// of leaking a detached worker.
fn reap_terminated_processes(mut request: CleanupRequest) {
    while !request.processes.is_empty() {
        if Instant::now() >= request.deadline {
            abort_cleanup("static supervisor cleanup worker exceeded its hard deadline");
        }
        request.processes = retain_pending_processes(request.processes);
        if !request.processes.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn retain_pending_processes(processes: Vec<CleanupProcess>) -> Vec<CleanupProcess> {
    let mut pending = Vec::with_capacity(processes.len());
    for process in processes {
        match reap_process_nonblocking(&process) {
            Ok(true) => {}
            Ok(false) => pending.push(process),
            Err(error) => {
                abort_cleanup(format!(
                    "failed to reap process {} through pidfd: {error}",
                    process.tgid
                ));
            }
        }
    }
    pending
}

/// Reap one exact process identity with `waitid(P_PIDFD, ..., WNOHANG)`.
fn reap_process_nonblocking(process: &CleanupProcess) -> Result<bool, String> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | WaitPidFlag::__WALL.bits();
    let result = unsafe {
        libc::waitid(
            libc::P_PIDFD,
            process.pidfd.as_raw_fd() as libc::id_t,
            &mut info,
            options,
        )
    };
    if result < 0 {
        match Errno::last() {
            Errno::ECHILD | Errno::ESRCH => Ok(true),
            Errno::EINTR => Ok(false),
            error => Err(error.to_string()),
        }
    } else {
        Ok(unsafe { info.si_pid() } != 0)
    }
}

fn abort_cleanup(error: impl std::fmt::Display) -> ! {
    tracing::error!(error = %error, "static supervisor cleanup failed closed");
    std::process::abort();
}

/// Verify Linux supports waiting by pidfd before teardown ownership transfers.
///
/// `pidfd_open` arrived in Linux 5.3, while `waitid(P_PIDFD)` arrived in 5.4.
/// Supporting 5.3 would require a raw numeric wait after exit, reintroducing a
/// PID-reuse race. Fail safely while the original `TraceeSession` still owns
/// cleanup instead.
fn ensure_pidfd_wait_supported(pidfd: &PidFd) -> Result<(), StaticInjectError> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | WaitPidFlag::__WALL.bits();
    let result = unsafe {
        libc::waitid(
            libc::P_PIDFD,
            pidfd.as_raw_fd() as libc::id_t,
            &mut info,
            options,
        )
    };
    if result == 0 {
        return Ok(());
    }
    Err(classify_pidfd_wait_probe_error(Errno::last()))
}

fn classify_pidfd_wait_probe_error(error: Errno) -> StaticInjectError {
    match error {
        Errno::EINVAL => StaticInjectError::SupervisorLifecycle(
            "waitid(P_PIDFD) requires Linux 5.4 or newer".into(),
        ),
        Errno::EPERM | Errno::EACCES => StaticInjectError::PermissionDenied {
            context: "probing waitid(P_PIDFD) support".into(),
            errno: error as i32,
            detail: error.desc().to_string(),
        },
        error => StaticInjectError::SupervisorLifecycle(format!(
            "failed to probe waitid(P_PIDFD) support: {error}"
        )),
    }
}

/// Open a stable pidfd for one thread-group leader.
fn open_process_pidfd(tgid: Pid) -> Result<PidFd, StaticInjectError> {
    match PidFd::open(tgid.as_raw() as u32) {
        Ok(pidfd) => Ok(pidfd),
        Err(PidFdError::ProcessNotFound) => Err(StaticInjectError::SupervisorLifecycle(format!(
            "process {tgid} disappeared before its pidfd was opened"
        ))),
        Err(PidFdError::PermissionDenied) => Err(StaticInjectError::PermissionDenied {
            context: format!("opening pidfd for process {tgid}"),
            errno: libc::EACCES,
            detail: "pidfd_open permission denied".into(),
        }),
        Err(error) => Err(StaticInjectError::SupervisorLifecycle(format!(
            "failed to open pidfd for process {tgid}: {error}"
        ))),
    }
}

/// Classify an errno into the loud [`StaticInjectError::PermissionDenied`] when
/// it is `EPERM`/`EACCES`, otherwise a generic ptrace error. Mirrors the M2
/// driver's `classify_ptrace` (kept local so we don't widen the M2 module's
/// public surface).
fn classify(op: &'static str, errno: Errno) -> StaticInjectError {
    match errno {
        Errno::EPERM | Errno::EACCES => StaticInjectError::PermissionDenied {
            context: format!("ptrace {op}"),
            errno: errno as i32,
            detail: errno.desc().to_string(),
        },
        other => StaticInjectError::Ptrace { op, source: other },
    }
}

/// Read the Linux thread-group ID for a tracked task.
///
/// `/proc/<tid>/status` exposes `Tgid` for both leaders and non-leader threads,
/// allowing exec de-thread cleanup to distinguish siblings from forked
/// descendants.
fn read_tgid(pid: Pid) -> Result<Pid, StaticInjectError> {
    let path = format!("/proc/{}/status", pid.as_raw());
    let status = fs::read_to_string(&path).map_err(|error| {
        match error.raw_os_error().map(Errno::from_raw) {
            Some(Errno::EPERM | Errno::EACCES) => StaticInjectError::PermissionDenied {
                context: format!("reading {path}"),
                errno: error.raw_os_error().unwrap_or(libc::EACCES),
                detail: error.to_string(),
            },
            _ => StaticInjectError::ProcMem {
                op: "read process status",
                detail: format!("{path}: {error}"),
            },
        }
    })?;
    let raw = status
        .lines()
        .find_map(|line| line.strip_prefix("Tgid:"))
        .map(str::trim)
        .ok_or_else(|| StaticInjectError::ProcMem {
            op: "parse process status",
            detail: format!("{path}: missing Tgid field"),
        })?;
    let tgid = raw.parse::<i32>().ok().filter(|tgid| *tgid > 0).ok_or_else(|| {
        StaticInjectError::ProcMem {
            op: "parse process status",
            detail: format!("{path}: invalid Tgid {raw:?}"),
        }
    })?;
    Ok(Pid::from_raw(tgid))
}

/// Open `/proc/<pid>/mem` O_RDWR, classifying EPERM/EACCES loudly.
fn open_proc_mem(pid: Pid) -> Result<OwnedFd, StaticInjectError> {
    let path = format!("/proc/{}/mem\0", pid.as_raw());
    let fd = unsafe { libc::open(path.as_ptr().cast(), libc::O_RDWR) };
    if fd < 0 {
        let errno = Errno::last();
        return match errno {
            Errno::EPERM | Errno::EACCES => Err(StaticInjectError::PermissionDenied {
                context: format!("opening /proc/{}/mem", pid.as_raw()),
                errno: errno as i32,
                detail: errno.desc().to_string(),
            }),
            other => Err(StaticInjectError::ProcMem {
                op: "open",
                detail: other.desc().to_string(),
            }),
        };
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Build a proc-mem error from the current errno, classifying denials loudly.
fn proc_mem_error(op: &'static str, context: &str) -> StaticInjectError {
    let errno = Errno::last();
    match errno {
        Errno::EPERM | Errno::EACCES => StaticInjectError::PermissionDenied {
            context: context.to_string(),
            errno: errno as i32,
            detail: errno.desc().to_string(),
        },
        other => StaticInjectError::ProcMem {
            op,
            detail: other.desc().to_string(),
        },
    }
}

/// x86_64 `syscall` opcode, little-endian.
#[cfg(target_arch = "x86_64")]
const SYSCALL_OPCODE_LE: u16 = 0x050F;

/// Inject an arbitrary syscall into a stopped tracee `pid` (any task, not just
/// the M2 root session). Save regs + the word at RIP, poke a `0f 05`, single-
/// step, read `rax`, restore. Returns the raw `rax` (may be a negative errno).
#[cfg(target_arch = "x86_64")]
fn inject_syscall_for(pid: Pid, nr: u64, args: [u64; 6]) -> Result<i64, StaticInjectError> {
    let orig_regs = ptrace::getregs(pid).map_err(|e| classify("GETREGS", e))?;
    let rip = orig_regs.rip;

    let orig_word = ptrace::read(pid, rip as ptrace::AddressType)
        .map(|v| v as u64)
        .map_err(|e| classify("PEEKTEXT", e))?;
    let patched = (orig_word & !0xFFFF_u64) | u64::from(SYSCALL_OPCODE_LE);

    let restore = |_: ()| {
        let _ = ptrace::write(pid, rip as ptrace::AddressType, orig_word as libc::c_long);
        let _ = ptrace::setregs(pid, orig_regs);
    };

    ptrace::write(pid, rip as ptrace::AddressType, patched as libc::c_long)
        .map_err(|e| classify("POKETEXT", e))?;

    let mut inj = orig_regs;
    inj.rax = nr;
    inj.orig_rax = nr;
    inj.rdi = args[0];
    inj.rsi = args[1];
    inj.rdx = args[2];
    inj.r10 = args[3];
    inj.r8 = args[4];
    inj.r9 = args[5];

    if let Err(e) = ptrace::setregs(pid, inj) {
        restore(());
        return Err(classify("SETREGS", e));
    }

    if let Err(e) = ptrace::step(pid, None) {
        restore(());
        return Err(classify("SINGLESTEP", e));
    }

    match waitpid(pid, None) {
        Ok(WaitStatus::Stopped(_, Signal::SIGTRAP)) => {}
        Ok(other) => {
            restore(());
            return Err(StaticInjectError::UnexpectedStop {
                context: "single-stepping injected syscall in child".into(),
                detail: format!("unexpected status {other:?}, expected SIGTRAP"),
            });
        }
        Err(e) => {
            restore(());
            return Err(classify("waitpid", e));
        }
    }

    let post = ptrace::getregs(pid).map_err(|e| classify("GETREGS", e))?;
    let rax = post.rax as i64;

    ptrace::write(pid, rip as ptrace::AddressType, orig_word as libc::c_long)
        .map_err(|e| classify("POKETEXT", e))?;
    ptrace::setregs(pid, orig_regs).map_err(|e| classify("SETREGS", e))?;

    Ok(rax)
}

fn cbytes(s: &str) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.push(0);
    v
}

// ===========================================================================
// Architecture-specific ptrace primitives.
//
// The supervise loop is arch-agnostic; only the register file, syscall
// numbers, and entry/exit disambiguation differ (see the arch-gated blocks in
// `on_syscall_stop`/`handle_exec_entry`/`rewrite_exec` and `get_regs`/
// `set_regs`). These free helpers mirror `crate::driver_aarch64` (private
// there) so the supervisor stays self-contained without widening the driver's
// surface.
// ===========================================================================

/// aarch64 `svc #0` instruction word (little-endian bytes `01 00 00 d4`).
#[cfg(target_arch = "aarch64")]
const SVC0_WORD: u32 = 0xD400_0001;

/// `PTRACE_GET_SYSCALL_INFO` request (not exposed by every libc). Fills a
/// `struct ptrace_syscall_info` whose leading `op` byte is
/// `PTRACE_SYSCALL_INFO_ENTRY(1)` / `EXIT(2)` / `SECCOMP(3)` / `NONE(0)`.
#[cfg(target_env = "musl")]
const PTRACE_GET_SYSCALL_INFO: libc::c_int = 0x420e;
#[cfg(not(target_env = "musl"))]
const PTRACE_GET_SYSCALL_INFO: libc::c_uint = 0x420e;

/// `op` byte value marking a syscall-ENTRY stop.
const PTRACE_SYSCALL_INFO_ENTRY: u8 = 1;

/// `struct ptrace_syscall_info` (uapi). We only read the leading `op` byte, but
/// the whole layout is declared so the kernel's `size` check passes and the
/// pointed-at buffer is large enough for the widest (seccomp) union arm.
#[repr(C)]
#[allow(dead_code)]
struct PtraceSyscallInfo {
    op: u8,
    pad: [u8; 3],
    arch: u32,
    instruction_pointer: u64,
    stack_pointer: u64,
    nr: u64,
    args: [u64; 6],
    ret_data: u32,
}

/// Entry/exit disambiguation via `PTRACE_GET_SYSCALL_INFO`. Returns `true` iff
/// the current syscall-stop is a syscall-ENTRY stop (`op == ENTRY`). Unlike the
/// x86 `rax == -ENOSYS` heuristic, this cannot misclassify a real `-ENOSYS`
/// syscall result as entry. Linux 5.3 introduced this request; the supervisor
/// already requires Linux 5.4 for race-free pidfd reaping.
fn syscall_is_entry(pid: Pid) -> Result<bool, StaticInjectError> {
    let mut info: PtraceSyscallInfo = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::ptrace(
            PTRACE_GET_SYSCALL_INFO as _,
            pid.as_raw(),
            std::mem::size_of::<PtraceSyscallInfo>() as *mut c_void,
            (&mut info as *mut PtraceSyscallInfo).cast::<c_void>(),
        )
    };
    if rc < 0 {
        return Err(classify("GET_SYSCALL_INFO", Errno::last()));
    }
    Ok(info.op == PTRACE_SYSCALL_INFO_ENTRY)
}

/// `PTRACE_GETREGSET(NT_PRSTATUS)` — read the aarch64 GP register file.
#[cfg(target_arch = "aarch64")]
fn getregset(pid: Pid) -> Result<libc::user_regs_struct, StaticInjectError> {
    let mut regs: libc::user_regs_struct = unsafe { std::mem::zeroed() };
    let mut iov = libc::iovec {
        iov_base: (&mut regs as *mut libc::user_regs_struct).cast::<c_void>(),
        iov_len: std::mem::size_of::<libc::user_regs_struct>(),
    };
    let rc = unsafe {
        libc::ptrace(
            libc::PTRACE_GETREGSET,
            pid.as_raw(),
            libc::NT_PRSTATUS as *mut c_void,
            (&mut iov as *mut libc::iovec).cast::<c_void>(),
        )
    };
    if rc < 0 {
        return Err(classify("GETREGSET", Errno::last()));
    }
    Ok(regs)
}

/// `PTRACE_SETREGSET(NT_PRSTATUS)` — write the aarch64 GP register file.
#[cfg(target_arch = "aarch64")]
fn setregset(pid: Pid, regs: &libc::user_regs_struct) -> Result<(), StaticInjectError> {
    let mut iov = libc::iovec {
        iov_base: (regs as *const libc::user_regs_struct as *mut libc::user_regs_struct)
            .cast::<c_void>(),
        iov_len: std::mem::size_of::<libc::user_regs_struct>(),
    };
    let rc = unsafe {
        libc::ptrace(
            libc::PTRACE_SETREGSET,
            pid.as_raw(),
            libc::NT_PRSTATUS as *mut c_void,
            (&mut iov as *mut libc::iovec).cast::<c_void>(),
        )
    };
    if rc < 0 {
        return Err(classify("SETREGSET", Errno::last()));
    }
    Ok(())
}

/// aarch64 sibling of the x86_64 [`inject_syscall_for`]. Save regs + the word at
/// `pc`, poke an `svc #0` (`0xD4000001`) into the low 32 bits, set `x8 = nr` and
/// `x0..x5 = args`, single-step (executes the `svc`), read `x0`, restore. Returns
/// the raw `x0` (may be a negative errno). Works for ANY tracee and reads the
/// CURRENT registers, so it is correct even after the root has execed.
#[cfg(target_arch = "aarch64")]
fn inject_syscall_for(pid: Pid, nr: u64, args: [u64; 6]) -> Result<i64, StaticInjectError> {
    let orig_regs = getregset(pid)?;
    let pc = orig_regs.pc;

    let orig_word = ptrace::read(pid, pc as ptrace::AddressType)
        .map(|v| v as u64)
        .map_err(|e| classify("PEEKTEXT", e))?;
    let patched = (orig_word & !0xFFFF_FFFF_u64) | u64::from(SVC0_WORD);

    let restore = |_: ()| {
        let _ = ptrace::write(pid, pc as ptrace::AddressType, orig_word as libc::c_long);
        let _ = setregset(pid, &orig_regs);
    };

    ptrace::write(pid, pc as ptrace::AddressType, patched as libc::c_long)
        .map_err(|e| classify("POKETEXT", e))?;

    let mut inj = orig_regs;
    inj.regs[8] = nr; // x8 = syscall number
    inj.regs[0] = args[0];
    inj.regs[1] = args[1];
    inj.regs[2] = args[2];
    inj.regs[3] = args[3];
    inj.regs[4] = args[4];
    inj.regs[5] = args[5];

    if let Err(e) = setregset(pid, &inj) {
        restore(());
        return Err(e);
    }

    if let Err(e) = ptrace::step(pid, None) {
        restore(());
        return Err(classify("SINGLESTEP", e));
    }

    match waitpid(pid, None) {
        Ok(WaitStatus::Stopped(_, Signal::SIGTRAP)) => {}
        Ok(other) => {
            restore(());
            return Err(StaticInjectError::UnexpectedStop {
                context: "single-stepping injected syscall in child".into(),
                detail: format!("unexpected status {other:?}, expected SIGTRAP"),
            });
        }
        Err(e) => {
            restore(());
            return Err(classify("waitpid", e));
        }
    }

    let post = getregset(pid)?;
    let rax = post.regs[0] as i64;

    ptrace::write(pid, pc as ptrace::AddressType, orig_word as libc::c_long)
        .map_err(|e| classify("POKETEXT", e))?;
    setregset(pid, &orig_regs)?;

    Ok(rax)
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    fn spawn_exit_after(delay: Duration) -> Pid {
        let request = libc::timespec {
            tv_sec: delay.as_secs() as libc::time_t,
            tv_nsec: i64::from(delay.subsec_nanos()) as libc::c_long,
        };
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork cleanup-reaper fixture");
        if pid == 0 {
            if !delay.is_zero() {
                unsafe {
                    libc::nanosleep(&request, std::ptr::null_mut());
                }
            }
            unsafe {
                libc::_exit(0);
            }
        }
        Pid::from_raw(pid)
    }

    fn unique_cleanup_log(name: &str) -> PathBuf {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after epoch")
            .as_nanos();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-static-inject");
        fs::create_dir_all(&dir).expect("create ah-static-inject test log directory");
        dir.join(format!("{name}-{}-{timestamp}.log", std::process::id()))
    }

    #[test]
    fn clone_vm_shared_scratch_routes_are_exclusive_until_kernel_consumption() {
        let first = Pid::from_raw(101);
        let second = Pid::from_raw(102);
        let third = Pid::from_raw(103);
        let independent = Pid::from_raw(104);
        let shared_base = 0x1000;
        let independent_base = 0x2000;
        let mut gate = ScratchRouteGate::default();

        let first_acquired = gate.request(first, shared_base).expect("first shared route");
        let third_deferred = !gate.request(third, shared_base).expect("third shared route");
        let second_deferred = !gate.request(second, shared_base).expect("second shared route");
        let independent_acquired =
            gate.request(independent, independent_base).expect("independent route");
        let first_grant = gate.release(first);
        let second_grant = gate.release(third);

        let log = unique_cleanup_log("clone-vm-shared-scratch-route-gate");
        fs::write(
            &log,
            format!(
                "first_acquired={first_acquired}\nsecond_deferred={second_deferred}\nthird_deferred={third_deferred}\nindependent_acquired={independent_acquired}\nfirst_grant={first_grant:?}\nsecond_grant={second_grant:?}\nshared_owner={:?}\nindependent_owner={:?}\n",
                gate.owner(shared_base),
                gate.owner(independent_base)
            ),
        )
        .expect("write shared scratch route gate log");

        assert!(
            first_acquired && second_deferred && third_deferred && independent_acquired,
            "shared routes were not exclusive or independent routes were blocked; log={}",
            log.display()
        );
        assert_eq!(
            first_grant,
            Some(ScratchRouteGrant {
                pid: third,
                scratch_base: shared_base,
            }),
            "release bypassed the first queued waiter; log={}",
            log.display()
        );
        assert_eq!(
            second_grant,
            Some(ScratchRouteGrant {
                pid: second,
                scratch_base: shared_base,
            }),
            "second release did not preserve FIFO handoff; log={}",
            log.display()
        );
        assert_eq!(
            gate.owner(shared_base),
            Some(second),
            "shared mapping has the wrong final owner; log={}",
            log.display()
        );
        assert_eq!(
            gate.owner(independent_base),
            Some(independent),
            "independent mapping ownership was disturbed; log={}",
            log.display()
        );
    }

    #[test]
    fn routed_exec_without_eager_capacity_fails_before_memory_or_register_changes() {
        let target =
            std::env::split_paths(&std::env::var_os("PATH").expect("test PATH must be configured"))
                .map(|directory| directory.join("true"))
                .find(|candidate| candidate.is_file())
                .expect("coreutils true fixture must be available in PATH");
        let argv = [CString::new(target.as_os_str().as_encoded_bytes()).unwrap()];
        let mut supervisor =
            ExecSupervisor::spawn(&target, &argv, &[]).expect("spawn eager scratch fixture");
        let root = Pid::from_raw(supervisor.root_pid());
        let scratch_base = supervisor
            .tracees
            .get(&root)
            .and_then(|tracee| tracee.scratch)
            .expect("root eager scratch mapping");
        let regs_before = supervisor.get_regs(root).expect("read registers before rejection");
        let mut memory_before = [0u8; 16];
        supervisor
            .read_mem(root, scratch_base, &mut memory_before)
            .expect("read scratch before rejection");

        let oversized = DeferredExecRoute {
            regs: regs_before,
            is_execveat: false,
            scratch_base,
            payload: ExecPayload {
                argv_ptr_bytes: 8,
                prog_bytes: Vec::new(),
                argv_strings: Vec::new(),
                need: SCRATCH_LEN + 1,
            },
        };
        let oversized_error = supervisor.rewrite_exec(root, &oversized);
        let regs_after = supervisor.get_regs(root).expect("read registers after rejection");
        let mut memory_after = [0u8; 16];
        supervisor
            .read_mem(root, scratch_base, &mut memory_after)
            .expect("read scratch after rejection");

        supervisor.tracees.get_mut(&root).expect("tracked root").scratch = None;
        let missing_error = supervisor.ensure_scratch(root, 1);

        #[cfg(target_arch = "x86_64")]
        let registers_unchanged = regs_before.rip == regs_after.rip
            && regs_before.rsp == regs_after.rsp
            && regs_before.rax == regs_after.rax
            && regs_before.orig_rax == regs_after.orig_rax
            && regs_before.rdi == regs_after.rdi
            && regs_before.rsi == regs_after.rsi
            && regs_before.rdx == regs_after.rdx
            && regs_before.r10 == regs_after.r10
            && regs_before.r8 == regs_after.r8
            && regs_before.r9 == regs_after.r9;
        #[cfg(target_arch = "aarch64")]
        let registers_unchanged = regs_before.regs == regs_after.regs
            && regs_before.sp == regs_after.sp
            && regs_before.pc == regs_after.pc
            && regs_before.pstate == regs_after.pstate;

        let log = unique_cleanup_log("routed-exec-eager-scratch-fail-closed");
        fs::write(
            &log,
            format!(
                "scratch_base={scratch_base:#x}\nscratch_len={SCRATCH_LEN}\noversized_error={oversized_error:?}\nmissing_error={missing_error:?}\nregisters_unchanged={registers_unchanged}\nmemory_before={memory_before:?}\nmemory_after={memory_after:?}\n"
            ),
        )
        .expect("write eager scratch rejection log");

        assert!(
            matches!(
                oversized_error,
                Err(StaticInjectError::SupervisorLifecycle(ref detail))
                    if detail.contains("refusing pending-entry mmap injection")
            ),
            "oversized route did not fail closed; log={}",
            log.display()
        );
        assert!(
            matches!(
                missing_error,
                Err(StaticInjectError::SupervisorLifecycle(ref detail))
                    if detail.contains("no eager scratch mapping")
                        && detail.contains("refusing pending-entry mmap injection")
            ),
            "missing eager mapping did not fail closed; log={}",
            log.display()
        );
        assert!(
            registers_unchanged && memory_before == memory_after,
            "scratch rejection changed tracee memory or registers; log={}",
            log.display()
        );
    }

    #[test]
    fn cleanup_reaper_does_not_block_ready_siblings_behind_delayed_pid() {
        let delayed = spawn_exit_after(Duration::from_secs(1));
        let ready = spawn_exit_after(Duration::ZERO);
        let delayed_pidfd = PidFd::open(delayed.as_raw() as u32).expect("open delayed child pidfd");
        let delayed_killer =
            PidFd::open(delayed.as_raw() as u32).expect("open delayed child killer pidfd");
        let ready_pidfd = PidFd::open(ready.as_raw() as u32).expect("open ready child pidfd");
        let delayed_path = PathBuf::from(format!("/proc/{delayed}"));
        let ready_path = PathBuf::from(format!("/proc/{ready}"));
        let (sender, worker) = spawn_cleanup_worker().expect("create cleanup worker");

        let handoff_started = Instant::now();
        sender
            .send(CleanupRequest {
                processes: vec![
                    CleanupProcess {
                        tgid: delayed,
                        pidfd: delayed_pidfd,
                    },
                    CleanupProcess {
                        tgid: ready,
                        pidfd: ready_pidfd,
                    },
                ],
                deadline: Instant::now() + Duration::from_secs(2),
            })
            .expect("handoff cleanup fixtures");
        drop(sender);
        let handoff_elapsed = handoff_started.elapsed();

        let ready_deadline = Instant::now() + Duration::from_millis(250);
        while ready_path.exists() && Instant::now() < ready_deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        let ready_reaped = !ready_path.exists();
        let delayed_still_alive = delayed_path.exists();

        delayed_killer.kill().expect("kill delayed fixture");
        let cleanup_deadline = Instant::now() + Duration::from_secs(1);
        while delayed_path.exists() && Instant::now() < cleanup_deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        let delayed_reaped = !delayed_path.exists();
        worker.join().expect("join cleanup worker");

        let log = unique_cleanup_log("cleanup-reaper-round-robin");
        fs::write(
            &log,
            format!(
                "delayed_pid={delayed}\nready_pid={ready}\nhandoff_elapsed={handoff_elapsed:?}\nready_reaped={ready_reaped}\ndelayed_still_alive={delayed_still_alive}\ndelayed_reaped={delayed_reaped}\n"
            ),
        )
        .expect("write cleanup reaper log");

        assert!(
            handoff_elapsed < Duration::from_millis(100),
            "cleanup handoff blocked the caller; log={}",
            log.display()
        );
        assert!(
            ready_reaped,
            "ready child was stranded behind delayed PID; log={}",
            log.display()
        );
        assert!(
            delayed_still_alive,
            "fixture did not preserve the delayed first PID; log={}",
            log.display()
        );
        assert!(
            delayed_reaped,
            "delayed fixture was not eventually reaped; log={}",
            log.display()
        );
    }

    #[test]
    fn linux_5_3_pidfd_wait_gap_is_rejected_without_a_raw_pid_fallback() {
        let error = classify_pidfd_wait_probe_error(Errno::EINVAL);
        let detail = error.to_string();
        let log = unique_cleanup_log("pidfd-linux-5-3-safe-rejection");
        fs::write(&log, format!("error={error:?}\ndisplay={detail}\n"))
            .expect("write pidfd wait support rejection log");

        assert!(
            matches!(error, StaticInjectError::SupervisorLifecycle(_)),
            "missing P_PIDFD support must be a lifecycle setup failure; log={}",
            log.display()
        );
        assert!(
            detail.contains("Linux 5.4 or newer"),
            "error must explain the safe minimum kernel; log={}",
            log.display()
        );
    }

    #[test]
    fn registered_fork_child_is_cleaned_when_supervision_fails_before_its_stop() {
        let ptrace_scope = fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
            .expect("read ptrace_scope")
            .trim()
            .parse::<i32>()
            .expect("parse ptrace_scope");
        assert!(
            ptrace_scope < 2,
            "ptrace_scope={ptrace_scope} prevents pending-child cleanup regression"
        );

        let find_command = |name: &str| {
            std::env::split_paths(&std::env::var_os("PATH").expect("test PATH must be configured"))
                .map(|directory| directory.join(name))
                .find(|candidate| candidate.is_file())
                .unwrap_or_else(|| panic!("{name} fixture must be available in PATH"))
        };
        let shell = find_command("sh");
        let sleep = find_command("sleep");
        let script = format!("{} 30 & wait", sleep.display());
        let argv = [
            CString::new(shell.as_os_str().as_encoded_bytes()).unwrap(),
            CString::new("-c").unwrap(),
            CString::new(script).unwrap(),
        ];
        let mut supervisor =
            ExecSupervisor::spawn(&shell, &argv, &[]).expect("spawn shell fork fixture");
        supervisor.fail_after_child_registration = true;
        let root = Pid::from_raw(supervisor.root_pid());
        let mut local = |_: &ExecEvent| ExecDecision::Local;
        let result = supervisor.run(&mut local);
        let child = supervisor
            .last_registered_child
            .expect("fork event must register a child before forced failure");
        let root_path = PathBuf::from(format!("/proc/{root}"));
        let child_path = PathBuf::from(format!("/proc/{child}"));

        let drop_started = Instant::now();
        drop(supervisor);
        let drop_elapsed = drop_started.elapsed();
        let cleanup_deadline = Instant::now() + Duration::from_secs(1);
        while (root_path.exists() || child_path.exists()) && Instant::now() < cleanup_deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        let root_reaped = !root_path.exists();
        let child_reaped = !child_path.exists();

        let log = unique_cleanup_log("pending-fork-child-cleanup");
        fs::write(
            &log,
            format!(
                "root_pid={root}\nchild_pid={child}\nrun_result={result:?}\ndrop_elapsed={drop_elapsed:?}\nroot_reaped={root_reaped}\nchild_reaped={child_reaped}\n"
            ),
        )
        .expect("write pending fork child cleanup log");
        assert!(
            matches!(
                result,
                Err(StaticInjectError::SupervisorLifecycle(ref detail))
                    if detail.contains("forced failure")
            ),
            "fixture must fail after child identity registration; log={}",
            log.display()
        );
        assert!(
            root_reaped && child_reaped,
            "supervisor teardown left a registered process alive; log={}",
            log.display()
        );
        assert!(
            drop_elapsed < Duration::from_secs(1),
            "registered-child teardown blocked too long; log={}",
            log.display()
        );
    }

    #[test]
    fn child_first_registration_failure_aborts_and_exitkills_owned_tracees() {
        use std::os::unix::process::ExitStatusExt;

        const CHILD_MODE: &str = "AH_STATIC_INJECT_CHILD_FIRST_ABORT";
        if let Some(root_record) = std::env::var_os(CHILD_MODE) {
            let target = std::env::split_paths(
                &std::env::var_os("PATH").expect("test PATH must be configured"),
            )
            .map(|directory| directory.join("true"))
            .find(|candidate| candidate.is_file())
            .expect("coreutils true fixture must be available in PATH");
            let argv = [CString::new(target.as_os_str().as_encoded_bytes()).unwrap()];
            let mut supervisor =
                ExecSupervisor::spawn(&target, &argv, &[]).expect("spawn abort fixture");
            fs::write(root_record, supervisor.root_pid().to_string())
                .expect("record abort fixture root pid");
            let result = supervisor.ensure_tracked(Pid::from_raw(i32::MAX));
            assert!(
                result.is_err(),
                "missing child identity must fail registration"
            );
            drop(supervisor);
            unreachable!("unowned child registration must abort from Drop");
        }

        let root_record = unique_cleanup_log("child-first-abort-root");
        let test_name = "supervisor::cleanup_tests::child_first_registration_failure_aborts_and_exitkills_owned_tracees";
        let status = std::process::Command::new(
            std::env::current_exe().expect("locate ah-static-inject unit test binary"),
        )
        .args(["--exact", test_name, "--nocapture"])
        .env(CHILD_MODE, &root_record)
        .status()
        .expect("run child-first abort subprocess");
        let root_pid = fs::read_to_string(&root_record)
            .expect("read abort fixture root pid")
            .trim()
            .parse::<i32>()
            .expect("parse abort fixture root pid");
        let root_path = PathBuf::from(format!("/proc/{root_pid}"));
        let deadline = Instant::now() + Duration::from_secs(1);
        while root_path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        let root_reaped = !root_path.exists();
        let signal = status.signal();
        fs::write(
            &root_record,
            format!(
                "root_pid={root_pid}\nstatus={status:?}\nsignal={signal:?}\nroot_reaped={root_reaped}\n"
            ),
        )
        .expect("write child-first abort regression log");

        assert_eq!(
            signal,
            Some(libc::SIGABRT),
            "unsafe pre-registration failure must abort; log={}",
            root_record.display()
        );
        assert!(
            root_reaped,
            "PTRACE_O_EXITKILL did not clean the owned tracee; log={}",
            root_record.display()
        );
    }

    #[test]
    fn child_first_generation_is_deferred_and_rejects_numeric_pid_reuse() {
        let target =
            std::env::split_paths(&std::env::var_os("PATH").expect("test PATH must be configured"))
                .map(|directory| directory.join("true"))
                .find(|candidate| candidate.is_file())
                .expect("coreutils true fixture must be available in PATH");
        let argv = [CString::new(target.as_os_str().as_encoded_bytes()).unwrap()];
        let mut supervisor =
            ExecSupervisor::spawn(&target, &argv, &[]).expect("spawn child-first fixture");
        let root = Pid::from_raw(supervisor.root_pid());
        let synthetic_event_pid = Pid::from_raw(i32::MAX);
        let original_fd =
            supervisor.process_pidfds.get(&root).expect("root process pidfd").as_raw_fd();
        supervisor.child_first_events.insert(synthetic_event_pid, root);
        supervisor.deferred_child_stops.insert(synthetic_event_pid, Signal::SIGSTOP);

        // Model a newer traced child receiving the same numeric TID before the
        // older parent event is consumed. Production fails closed instead of
        // overwriting the stable correlation or reopening /proc/<tid>.
        let overlap = supervisor.ensure_tracked(synthetic_event_pid);
        let overlap_failed_closed = supervisor.unowned_child_event;
        supervisor.unowned_child_event = false;

        let registered_tgid = supervisor
            .register_announced_child(synthetic_event_pid)
            .expect("consume child-first identity without reopening its numeric pid");
        let deferred_signal = supervisor.deferred_child_stops.remove(&synthetic_event_pid);
        let retained_fd = supervisor
            .process_pidfds
            .get(&root)
            .expect("stable process pidfd must remain")
            .as_raw_fd();
        let tombstone_consumed = !supervisor.child_first_events.contains_key(&synthetic_event_pid);
        let numeric_pid_not_registered =
            !supervisor.pending_tracees.contains_key(&synthetic_event_pid);

        let log = unique_cleanup_log("child-first-event-tombstone");
        fs::write(
            &log,
            format!(
                "synthetic_event_pid={synthetic_event_pid}\noverlap={overlap:?}\noverlap_failed_closed={overlap_failed_closed}\nregistered_tgid={registered_tgid}\ndeferred_signal={deferred_signal:?}\noriginal_fd={original_fd}\nretained_fd={retained_fd}\ntombstone_consumed={tombstone_consumed}\nnumeric_pid_not_registered={numeric_pid_not_registered}\n"
            ),
        )
        .expect("write child-first tombstone log");
        assert!(
            matches!(
                overlap,
                Err(StaticInjectError::SupervisorLifecycle(ref detail))
                    if detail.contains("reused")
            ) && overlap_failed_closed,
            "overlapping PID generation did not fail closed; log={}",
            log.display()
        );
        assert_eq!(
            registered_tgid,
            root,
            "event must resolve to its pre-secured process identity; log={}",
            log.display()
        );
        assert_eq!(
            retained_fd,
            original_fd,
            "event handling reopened a different process identity; log={}",
            log.display()
        );
        assert_eq!(
            deferred_signal,
            Some(Signal::SIGSTOP),
            "child-first stop was not held until its parent event; log={}",
            log.display()
        );
        assert!(
            tombstone_consumed && numeric_pid_not_registered,
            "event handling retained or rebound the numeric child PID; log={}",
            log.display()
        );
    }

    #[test]
    fn deferred_child_registration_retains_inherited_scratch() {
        let target =
            std::env::split_paths(&std::env::var_os("PATH").expect("test PATH must be configured"))
                .map(|directory| directory.join("true"))
                .find(|candidate| candidate.is_file())
                .expect("coreutils true fixture must be available in PATH");
        let argv = [CString::new(target.as_os_str().as_encoded_bytes()).unwrap()];
        let mut supervisor =
            ExecSupervisor::spawn(&target, &argv, &[]).expect("spawn deferred scratch fixture");
        let root = Pid::from_raw(supervisor.root_pid());
        let inherited = supervisor
            .tracees
            .get(&root)
            .and_then(|tracee| tracee.scratch.map(|base| (base, tracee.scratch_len)))
            .expect("root scratch must be allocated");
        let synthetic_child = Pid::from_raw(i32::MAX);

        // Model parent-event registration retaining scratch while opening the
        // child memory record is transiently unavailable, followed by the
        // child's own stop completing that record.
        supervisor.pending_inherited_scratch.insert(synthetic_child, inherited);
        supervisor.tracees.insert(
            synthetic_child,
            Tracee {
                tgid: root,
                mem: open_proc_mem(root).expect("open synthetic child memory record"),
                scratch: None,
                scratch_len: 0,
                #[cfg(target_arch = "x86_64")]
                post_exec_scratch_pending: false,
            },
        );
        supervisor
            .ensure_tracked(synthetic_child)
            .expect("complete deferred child registration");

        let attached = supervisor
            .tracees
            .get(&synthetic_child)
            .map(|tracee| (tracee.scratch, tracee.scratch_len));
        let pending_consumed = !supervisor.pending_inherited_scratch.contains_key(&synthetic_child);
        supervisor.tracees.remove(&synthetic_child);

        let log = unique_cleanup_log("deferred-child-inherited-scratch");
        fs::write(
            &log,
            format!(
                "root={root}\nsynthetic_child={synthetic_child}\ninherited={inherited:?}\nattached={attached:?}\npending_consumed={pending_consumed}\n"
            ),
        )
        .expect("write deferred child scratch log");
        assert_eq!(
            attached,
            Some((Some(inherited.0), inherited.1)),
            "deferred child registration lost inherited scratch; log={}",
            log.display()
        );
        assert!(
            pending_consumed,
            "deferred child scratch metadata was not consumed; log={}",
            log.display()
        );
    }

    #[test]
    fn exec_dethread_prunes_deferred_child_first_siblings() {
        let target =
            std::env::split_paths(&std::env::var_os("PATH").expect("test PATH must be configured"))
                .map(|directory| directory.join("true"))
                .find(|candidate| candidate.is_file())
                .expect("coreutils true fixture must be available in PATH");
        let argv = [CString::new(target.as_os_str().as_encoded_bytes()).unwrap()];
        let mut supervisor =
            ExecSupervisor::spawn(&target, &argv, &[]).expect("spawn de-thread fixture");
        let root = Pid::from_raw(supervisor.root_pid());
        let deferred_sibling = Pid::from_raw(i32::MAX);
        supervisor.tracees.insert(
            deferred_sibling,
            Tracee {
                tgid: root,
                mem: open_proc_mem(root).expect("open fixture process memory"),
                scratch: None,
                scratch_len: 0,
                #[cfg(target_arch = "x86_64")]
                post_exec_scratch_pending: false,
            },
        );
        supervisor.child_first_events.insert(deferred_sibling, root);
        supervisor.deferred_child_stops.insert(deferred_sibling, Signal::SIGSTOP);

        let scratch_base = 0x1000;
        assert!(
            supervisor
                .scratch_route_gate
                .request(deferred_sibling, scratch_base)
                .expect("register obsolete route owner")
        );
        assert!(
            !supervisor
                .scratch_route_gate
                .request(root, scratch_base)
                .expect("register replaced leader route waiter")
        );
        let (pruned, grants) = supervisor.prune_exec_sibling_records(root, deferred_sibling);
        let active_removed = !supervisor.tracees.contains_key(&deferred_sibling);
        let tombstone_removed = !supervisor.child_first_events.contains_key(&deferred_sibling);
        let deferred_stop_removed =
            !supervisor.deferred_child_stops.contains_key(&deferred_sibling);
        let process_identity_retained = supervisor.process_pidfds.contains_key(&root);
        let scratch_owner_removed = supervisor.scratch_route_gate.owner(scratch_base).is_none();

        let log = unique_cleanup_log("exec-dethread-child-first-prune");
        fs::write(
            &log,
            format!(
                "root={root}\ndeferred_sibling={deferred_sibling}\npruned={pruned}\ngrants={grants:?}\nactive_removed={active_removed}\ntombstone_removed={tombstone_removed}\ndeferred_stop_removed={deferred_stop_removed}\nprocess_identity_retained={process_identity_retained}\nscratch_owner_removed={scratch_owner_removed}\n"
            ),
        )
        .expect("write exec de-thread prune log");
        assert_eq!(
            pruned,
            1,
            "one obsolete sibling identity must be counted exactly once; log={}",
            log.display()
        );
        assert!(
            active_removed
                && tombstone_removed
                && deferred_stop_removed
                && process_identity_retained
                && scratch_owner_removed
                && grants.is_empty(),
            "exec de-threading retained stale sibling state or lost the surviving process identity; log={}",
            log.display()
        );
    }

    #[test]
    fn exec_event_recovery_does_not_create_a_child_first_tombstone() {
        let target =
            std::env::split_paths(&std::env::var_os("PATH").expect("test PATH must be configured"))
                .map(|directory| directory.join("true"))
                .find(|candidate| candidate.is_file())
                .expect("coreutils true fixture must be available in PATH");
        let argv = [CString::new(target.as_os_str().as_encoded_bytes()).unwrap()];
        let mut supervisor =
            ExecSupervisor::spawn(&target, &argv, &[]).expect("spawn exec recovery fixture");
        let root = Pid::from_raw(supervisor.root_pid());

        let _ = supervisor.forget_tracee(root, TraceeDeparture::Vanished);
        let identity_retired =
            supervisor.retired_processes.iter().any(|process| process.tgid == root);
        supervisor.ensure_event_tracee(root).expect("restore known ptrace event task");

        let survivor_restored =
            supervisor.tracees.get(&root).map(|tracee| tracee.tgid) == Some(root);
        let active_identity_present = supervisor.process_pidfds.contains_key(&root);
        let no_false_tombstone = !supervisor.child_first_events.contains_key(&root)
            && !supervisor.deferred_child_stops.contains_key(&root);

        let log = unique_cleanup_log("exec-event-survivor-recovery");
        fs::write(
            &log,
            format!(
                "root={root}\nidentity_retired={identity_retired}\nsurvivor_restored={survivor_restored}\nactive_identity_present={active_identity_present}\nno_false_tombstone={no_false_tombstone}\n"
            ),
        )
        .expect("write exec event survivor recovery log");
        assert!(
            identity_retired,
            "fixture did not model the ESRCH identity-retirement path; log={}",
            log.display()
        );
        assert!(
            survivor_restored && active_identity_present && no_false_tombstone,
            "ptrace event recovery misclassified the exec survivor as child-first; log={}",
            log.display()
        );
    }

    #[test]
    fn forgetting_last_task_releases_the_tgid_identity_before_pid_reuse() {
        let target =
            std::env::split_paths(&std::env::var_os("PATH").expect("test PATH must be configured"))
                .map(|directory| directory.join("true"))
                .find(|candidate| candidate.is_file())
                .expect("coreutils true fixture must be available in PATH");
        let argv = [CString::new(target.as_os_str().as_encoded_bytes()).unwrap()];
        let mut supervisor =
            ExecSupervisor::spawn(&target, &argv, &[]).expect("spawn TGID release fixture");
        let root = Pid::from_raw(supervisor.root_pid());
        let root_path = PathBuf::from(format!("/proc/{root}"));
        supervisor.pending_tracees.insert(root, root);

        let _ = supervisor.forget_tracee(root, TraceeDeparture::Vanished);
        let task_removed = !supervisor.has_tracees();
        let pending_removed = !supervisor.pending_tracees.contains_key(&root);
        let pidfd_removed = !supervisor.process_pidfds.contains_key(&root);
        let exact_identity_retired =
            supervisor.retired_processes.iter().any(|process| process.tgid == root);

        let drop_started = Instant::now();
        drop(supervisor);
        let deadline = Instant::now() + Duration::from_secs(1);
        while root_path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        let root_reaped = !root_path.exists();
        let drop_elapsed = drop_started.elapsed();

        let log = unique_cleanup_log("last-task-tgid-release");
        fs::write(
            &log,
            format!(
                "root_pid={root}\ntask_removed={task_removed}\npending_removed={pending_removed}\npidfd_removed={pidfd_removed}\nexact_identity_retired={exact_identity_retired}\nroot_reaped={root_reaped}\ndrop_elapsed={drop_elapsed:?}\n"
            ),
        )
        .expect("write TGID release log");
        assert!(
            task_removed && pending_removed && pidfd_removed && exact_identity_retired,
            "last task removal lost its exact cleanup identity or retained a reusable numeric key; log={}",
            log.display()
        );
        assert!(
            root_reaped && drop_elapsed < Duration::from_secs(3),
            "production Drop cleanup did not reap the retired identity within its bound; log={}",
            log.display()
        );
    }

    #[test]
    fn zero_deadline_handoff_reaps_ptraced_root_via_pidfd_worker() {
        let ptrace_scope = fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
            .expect("read ptrace_scope")
            .trim()
            .parse::<i32>()
            .expect("parse ptrace_scope");
        assert!(
            ptrace_scope < 2,
            "ptrace_scope={ptrace_scope} prevents cleanup handoff regression"
        );

        let target =
            std::env::split_paths(&std::env::var_os("PATH").expect("test PATH must be configured"))
                .map(|directory| directory.join("true"))
                .find(|candidate| candidate.is_file())
                .expect("coreutils true fixture must be available in PATH");
        let argv = [CString::new(target.as_os_str().as_encoded_bytes()).unwrap()];
        let mut supervisor =
            ExecSupervisor::spawn(&target, &argv, &[]).expect("spawn traced true fixture");
        supervisor.drop_reap_timeout = Duration::ZERO;
        let root_pid = supervisor.root_pid();
        let root_path = PathBuf::from(format!("/proc/{root_pid}"));

        let drop_started = Instant::now();
        drop(supervisor);
        let drop_elapsed = drop_started.elapsed();
        let reap_deadline = Instant::now() + Duration::from_secs(1);
        while root_path.exists() && Instant::now() < reap_deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        let root_reaped = !root_path.exists();

        let log = unique_cleanup_log("cleanup-worker-ptrace-handoff");
        fs::write(
            &log,
            format!(
                "root_pid={root_pid}\ndrop_elapsed={drop_elapsed:?}\nroot_reaped={root_reaped}\n"
            ),
        )
        .expect("write ptrace handoff log");
        assert!(
            drop_elapsed < Duration::from_millis(100),
            "zero-deadline handoff blocked Drop; log={}",
            log.display()
        );
        assert!(
            root_reaped,
            "pidfd worker did not reap ptraced root; log={}",
            log.display()
        );
    }

    #[test]
    fn disappeared_tracee_cannot_be_registered_without_a_pidfd() {
        let missing = Pid::from_raw(i32::MAX);
        let result = open_process_pidfd(missing);
        let log = unique_cleanup_log("missing-tracee-pidfd-registration");
        fs::write(&log, format!("pid={missing}\nresult={result:?}\n"))
            .expect("write missing tracee pidfd log");

        assert!(
            matches!(
                result,
                Err(StaticInjectError::SupervisorLifecycle(ref detail))
                    if detail.contains("disappeared")
            ),
            "a missing tracee must fail lifecycle registration; log={}",
            log.display()
        );
    }
}
