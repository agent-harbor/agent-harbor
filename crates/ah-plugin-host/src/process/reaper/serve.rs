// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reaper process itself: what an executable runs once
//! [`crate::reaper::main_if_requested`] found [`crate::reaper::REAPER_ARGUMENT`].
//!
//! It is a fresh, single-threaded program (started by the owner with
//! `posix_spawn`), so its memory is its own and it may allocate (the walk's
//! buffers grow fallibly as the process table needs). It keeps the discipline
//! of a post-fork child only where that applies: the root it forks runs only
//! async-signal-safe calls until it executes the plugin.

#[cfg(target_os = "linux")]
use std::ffi::CStr;
use std::ffi::CString;
use std::os::fd::RawFd;
use std::time::{Duration, Instant};

use super::super::walk::{self, Guard, ProcCheck, Walker};
#[cfg(target_os = "linux")]
use super::STAGE_JOIN;
use super::wire::{Launch, MAX_PLAN};
use super::{
    EXITED, FAILED, FD_CHILD_STDIO, FD_CONTROL, FD_EVENTS, FD_IMAGE, FD_JOIN, FD_OWNER_STDIO,
    FileIdentity, HELLO, KILL, KILL_UNCONFIRMED, KILLED, MAGIC, PROTOCOL, REMEMBER, REMEMBERED,
    RETIRED, SEND_FLAGS, STAGE_CHANGED, STAGE_EXEC, STAGE_PLAN, STAGE_PROC, STAGE_PROC_UNREADABLE,
    STAGE_SETUP, STARTED, errno, report,
};

/// How often the reaper checks the root and reaps adopted orphans while it
/// waits for a command.
const POLL_MS: libc::c_int = 20;
/// Retirement reaping rounds of 10 ms.
pub(super) const RETIRE_ROUNDS: u32 = 1000;
/// How long the reaper keeps trying, after a kill, to prove the tree dead
/// before it answers the kill as unconfirmed (it must stay well below the
/// owner's [`super::COMMAND_TIMEOUT`]).
///
/// CAREFUL: this is the safety valve on a *synchronous* guarantee, so it is
/// deliberately generous. `PluginHost`'s drop promises that every tree is
/// dead when it returns, and keeps that promise by waiting here; when this
/// bound expires the kill is answered `Unconfirmed`, drop returns anyway,
/// and processes outlive their owner. Two seconds was not enough on a
/// runner finishing 21194 tests: the drop returned with `[15137, 15138]`
/// still running and the companion test saw `unconfirmed` true on a host
/// whose `/proc` is provable (run 44410708418, job 135556058920 -- one
/// event, two failures). Ten seconds, which is still well below the owner's
/// bound, and in the same spirit as `HELLO_TIMEOUT`'s 30 s and
/// `START_TIMEOUT`'s 120 s, both already generous for exactly this reason.
/// The cost is a drop that can block longer on a thrashing host, which is
/// what "synchronous" means; the alternative is a guarantee that quietly
/// does not hold when the machine is busy.
pub(super) const SETTLE: Duration = Duration::from_secs(10);
/// Processes the reaper's walk has room for before its buffers grow.
const WALK_CAPACITY: usize = 32 * 1024;
/// Exit status of an executable started with the reaper argument by anyone
/// but an owner (descriptors 3 and 4 are not a control socket and an event
/// pipe): it does nothing at all.
const EXIT_NOT_STARTED_BY_OWNER: libc::c_int = 125;

/// Every descriptor the reaper inherits (and keeps): the fixed layout.
const INHERITED: [RawFd; 10] = [
    FD_CONTROL,
    FD_EVENTS,
    FD_IMAGE,
    FD_CHILD_STDIO[0],
    FD_CHILD_STDIO[1],
    FD_CHILD_STDIO[2],
    FD_OWNER_STDIO[0],
    FD_OWNER_STDIO[1],
    FD_OWNER_STDIO[2],
    FD_JOIN,
];

/// Cgroup file paths (Linux).
#[cfg(target_os = "linux")]
struct CgroupPaths {
    dir: CString,
    kill: CString,
    events: CString,
}

/// What the root executes, decoded from the owner's plan.
pub(super) struct Program {
    identity: FileIdentity,
    /// The image starts with `#!`: it is executed by path (see `exec_image`;
    /// macOS executes every image by path).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    script: bool,
    path: CString,
    #[cfg(target_os = "linux")]
    proc_fd_path: CString,
    _argv: Vec<CString>,
    argv: Vec<*const libc::c_char>,
    _envp: Vec<CString>,
    envp: Vec<*const libc::c_char>,
    cwd: CString,
    /// `RLIMIT_DATA` (Linux; macOS enforces no memory ceiling).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    data_limit: Option<u64>,
    /// `cgroup.procs` of the generation's cgroup, written by the root.
    #[cfg(target_os = "linux")]
    join: Option<RawFd>,
    #[cfg(target_os = "linux")]
    cgroup: Option<CgroupPaths>,
}

impl Program {
    /// `None` if any string carries a NUL byte (the owner never sends one).
    pub(super) fn new(launch: Launch) -> Option<Self> {
        let string = |bytes: Vec<u8>| CString::new(bytes).ok();
        let strings = |list: Vec<Vec<u8>>| list.into_iter().map(string).collect::<Option<Vec<_>>>();
        let pointers = |owned: &[CString]| {
            owned
                .iter()
                .map(|value| value.as_ptr())
                .chain(std::iter::once(std::ptr::null()))
                .collect::<Vec<_>>()
        };
        let argv_owned = strings(launch.argv)?;
        let envp_owned = strings(launch.envp)?;
        #[cfg(target_os = "linux")]
        let cgroup = match launch.cgroup {
            Some(dir) => {
                let file = |name: &str| {
                    let mut path = dir.clone();
                    path.push(b'/');
                    path.extend_from_slice(name.as_bytes());
                    string(path)
                };
                Some(CgroupPaths {
                    kill: file("cgroup.kill")?,
                    events: file("cgroup.events")?,
                    dir: string(dir)?,
                })
            }
            None => None,
        };
        #[cfg(not(target_os = "linux"))]
        let _ = launch.cgroup;
        Some(Self {
            identity: launch.identity,
            script: launch.script,
            path: string(launch.path)?,
            #[cfg(target_os = "linux")]
            proc_fd_path: string(format!("/proc/self/fd/{FD_IMAGE}").into_bytes())?,
            argv: pointers(&argv_owned),
            _argv: argv_owned,
            envp: pointers(&envp_owned),
            _envp: envp_owned,
            cwd: string(launch.cwd)?,
            data_limit: launch.data_limit,
            #[cfg(target_os = "linux")]
            join: cgroup.as_ref().map(|_| FD_JOIN),
            #[cfg(target_os = "linux")]
            cgroup,
        })
    }
}

/// Exits the process if it is dropped — i.e. if a panic unwinds through the
/// frame that holds it. Held by code running between `fork` and `exec`, where
/// unwinding would return into the parent's logic in the child.
struct ExitOnUnwind;

impl Drop for ExitOnUnwind {
    fn drop(&mut self) {
        // SAFETY: `_exit` is async-signal-safe and never returns.
        unsafe { libc::_exit(127) }
    }
}

/// Serve as the reaper of one generation. Never returns.
pub(in crate::process) fn serve_as_reaper() -> ! {
    // SAFETY: raw system calls on this process's own descriptors and
    // children; see the module docs.
    unsafe { become_reaper() }
}

/// # Safety
///
/// Called once, first thing, by a freshly executed reaper.
unsafe fn become_reaper() -> ! {
    // SAFETY: raw system calls throughout.
    unsafe {
        if !is_kind(FD_CONTROL, libc::S_IFSOCK) || !is_kind(FD_EVENTS, libc::S_IFIFO) {
            libc::_exit(EXIT_NOT_STARTED_BY_OWNER);
        }
        // The owner started it with every signal blocked and `SIGCHLD` /
        // `SIGPIPE` at their defaults (`posix_spawn` attributes); make sure
        // of both whatever started it. An ignored `SIGCHLD` would have the
        // kernel auto-reap the root, releasing its PID while its group is
        // still addressed.
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::sigprocmask(libc::SIG_SETMASK, &all, std::ptr::null_mut());
        default_disposition(libc::SIGCHLD);
        default_disposition(libc::SIGPIPE);
        libc::setsid();
        #[cfg(target_os = "linux")]
        let subreaper = {
            let (on, unused): (libc::c_ulong, libc::c_ulong) = (1, 0);
            // A recognisable name in `ps` (at most 15 bytes).
            libc::prctl(
                libc::PR_SET_NAME,
                c"ah-plugin-reap".as_ptr() as libc::c_ulong,
                unused,
                unused,
                unused,
            );
            libc::prctl(libc::PR_SET_CHILD_SUBREAPER, on, unused, unused, unused) == 0
        };
        #[cfg(not(target_os = "linux"))]
        let subreaper = false;
        // Anything else inherited (a descriptor some library left without
        // close-on-exec) is closed; the layout itself must not reach the
        // root's `execve`.
        close_all_except(&INHERITED);
        for fd in INHERITED {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        report(FD_EVENTS, HELLO, PROTOCOL, MAGIC);
        let Some(program) = read_plan().and_then(Program::new) else {
            report(FD_EVENTS, FAILED, STAGE_PLAN, libc::EINVAL);
            libc::_exit(1);
        };
        match walk::proc_check() {
            ProcCheck::Own => {}
            ProcCheck::Foreign => {
                report(FD_EVENTS, FAILED, STAGE_PROC, 0);
                libc::_exit(1);
            }
            // Nothing decided (a passing shortage): the owner retries later.
            ProcCheck::Unreadable(error) => {
                report(FD_EVENTS, FAILED, STAGE_PROC_UNREADABLE, error);
                libc::_exit(1);
            }
        }
        let mut guard = Guard::unarmed();
        let mut walker = Walker::with_capacity(WALK_CAPACITY);
        let me = libc::getpid();
        if !guard.arm(me, walk::start_time(me).unwrap_or(0)) {
            report(FD_EVENTS, FAILED, STAGE_SETUP, libc::EPERM);
            libc::_exit(1);
        }
        let mut failure_pipe = [-1 as libc::c_int; 2];
        if libc::pipe(failure_pipe.as_mut_ptr()) != 0 {
            report(FD_EVENTS, FAILED, STAGE_SETUP, errno());
            libc::_exit(1);
        }
        let [failure_read, failure_write] = failure_pipe;
        libc::fcntl(failure_read, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(failure_write, libc::F_SETFD, libc::FD_CLOEXEC);
        let root = libc::fork();
        if root == 0 {
            libc::close(failure_read);
            root_main(&program, me, failure_write);
        }
        let fork_errno = errno();
        libc::close(failure_write);
        if root < 0 {
            report(FD_EVENTS, FAILED, STAGE_SETUP, fork_errno);
            libc::_exit(1);
        }
        // The root reports a failure before it executes; a successful
        // `execve` closes the pipe (close-on-exec) without a byte.
        let mut failure = [0u8; 8];
        let mut got = 0usize;
        while got < failure.len() {
            let Some(rest) = failure.get_mut(got..) else {
                break;
            };
            let read = libc::read(failure_read, rest.as_mut_ptr().cast(), rest.len());
            if read > 0 {
                got = got.saturating_add(usize::try_from(read).unwrap_or(0));
            } else if read == 0 || errno() != libc::EINTR {
                break;
            }
        }
        libc::close(failure_read);
        if got == failure.len() {
            let mut status = 0;
            libc::waitpid(root, &mut status, 0);
            let stage = i32::from_ne_bytes([failure[0], failure[1], failure[2], failure[3]]);
            let error = i32::from_ne_bytes([failure[4], failure[5], failure[6], failure[7]]);
            report(FD_EVENTS, FAILED, stage, error);
            libc::_exit(1);
        }
        report(FD_EVENTS, STARTED, root, i32::from(subreaper));
        // The child's stdio ends, the image and the cgroup join belong to the
        // root now.
        for fd in FD_CHILD_STDIO {
            libc::close(fd);
        }
        libc::close(FD_IMAGE);
        libc::close(FD_JOIN);
        serve(&program, &mut guard, &mut walker, root, subreaper)
    }
}

/// Whether `fd` is open and of file type `kind` (`S_IF*`).
fn is_kind(fd: RawFd, kind: libc::mode_t) -> bool {
    // SAFETY: plain data, filled by the kernel.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointer.
    (unsafe { libc::fstat(fd, &mut stat) } == 0) && (stat.st_mode & libc::S_IFMT) == kind
}

/// Read the owner's plan: a little-endian `u32` length, then that many bytes
/// (blocking; the owner sends it right after the hello).
fn read_plan() -> Option<Launch> {
    let mut length = [0u8; 4];
    read_exact(FD_CONTROL, &mut length)?;
    let length = usize::try_from(u32::from_le_bytes(length)).ok()?;
    if length > MAX_PLAN {
        return None;
    }
    let mut plan = vec![0u8; length];
    read_exact(FD_CONTROL, &mut plan)?;
    Launch::decode(&plan)
}

fn read_exact(fd: RawFd, buffer: &mut [u8]) -> Option<()> {
    let mut got = 0usize;
    while got < buffer.len() {
        let rest = buffer.get_mut(got..)?;
        // SAFETY: the slice is valid for its length.
        let read = unsafe { libc::recv(fd, rest.as_mut_ptr().cast(), rest.len(), 0) };
        if read > 0 {
            got = got.saturating_add(usize::try_from(read).ok()?);
        } else if read == 0 || errno() != libc::EINTR {
            return None;
        }
    }
    Some(())
}

/// Reset `signal` to its default disposition. Async-signal-safe.
///
/// # Safety
///
/// Plain syscalls.
unsafe fn default_disposition(signal: libc::c_int) {
    // SAFETY: plain data and syscalls.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(signal, &action, std::ptr::null_mut());
    }
}

/// The reaper's life after the root started: answer commands, report the
/// root's exit, reap adopted orphans; retire at end-of-file.
fn serve(
    program: &Program,
    guard: &mut Guard,
    walker: &mut Walker,
    root: libc::pid_t,
    subreaper: bool,
) -> ! {
    let mut root_reported = false;
    loop {
        let mut poll = libc::pollfd {
            fd: FD_CONTROL,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut poll, 1, POLL_MS) };
        if ready > 0 {
            let mut byte = 0u8;
            // SAFETY: one-byte buffer; the inherited control socket.
            let read = unsafe { libc::recv(FD_CONTROL, (&mut byte as *mut u8).cast(), 1, 0) };
            if read == 1 {
                if let Some(reply) = answer(byte, program, guard, walker, root, subreaper, SETTLE) {
                    // SAFETY: one byte from a local; the control socket.
                    unsafe { libc::send(FD_CONTROL, (&reply as *const u8).cast(), 1, SEND_FLAGS) };
                }
            } else if read == 0 || !matches!(errno(), libc::EINTR | libc::EAGAIN) {
                // End of file: the owner retired the generation or died.
                break;
            }
        } else if ready < 0 && errno() != libc::EINTR {
            break;
        }
        if !root_reported {
            if let Some((code, status)) = exit_of(root) {
                // SAFETY: one atomic pipe write.
                unsafe { report(FD_EVENTS, EXITED, code, status) };
                root_reported = true;
            }
        }
        reap_adopted(root);
    }
    let (clean, reaped) = retire(program, guard, walker, root, subreaper, RETIRE_ROUNDS);
    // SAFETY: one atomic pipe write, then exit without running destructors.
    unsafe {
        report(FD_EVENTS, RETIRED, i32::from(clean), reaped);
        libc::_exit(if clean { 0 } else { 1 })
    }
}

/// The reply to one owner command (`None`: not a command). `subreaper`: this
/// process is a child subreaper, so its own children may be killed directly
/// (see [`kill_tree`]).
pub(super) fn answer(
    command: u8,
    program: &Program,
    guard: &mut Guard,
    walker: &mut Walker,
    root: libc::pid_t,
    subreaper: bool,
    settle: Duration,
) -> Option<u8> {
    match command {
        REMEMBER => {
            walker.remember(guard);
            Some(REMEMBERED)
        }
        KILL => Some(
            if kill_and_confirm(program, guard, walker, root, subreaper, settle) {
                KILLED
            } else {
                KILL_UNCONFIRMED
            },
        ),
        _ => None,
    }
}

/// Kill everything: the cgroup (Linux), every descendant (walk), every
/// remembered member, the root's process group while the root is unreaped,
/// and — when this process is a child subreaper (Linux) — every live child of
/// its own, which includes orphaned descendants `/proc` does not show (a
/// `hidepid` mount; see the walk's module docs). All but the cgroup through
/// the guard. Without a subreaper a child is never killed this way: its
/// descendants would be orphaned to `init`, out of reach.
fn kill_tree(
    program: &Program,
    guard: &mut Guard,
    walker: &mut Walker,
    root: libc::pid_t,
    subreaper: bool,
) {
    #[cfg(target_os = "linux")]
    kill_cgroup(program);
    #[cfg(not(target_os = "linux"))]
    let _ = program;
    walker.kill_tree(guard);
    guard.signal_members(libc::SIGKILL);
    let _ = guard.signal_group(root, libc::SIGKILL);
    kill_children(guard, walker, subreaper);
}

/// The subreaper's own live children (Linux; see [`kill_tree`]).
#[cfg(target_os = "linux")]
fn kill_children(guard: &Guard, walker: &mut Walker, subreaper: bool) {
    if subreaper {
        walker.kill_children(guard, libc::SIGKILL);
    }
}

/// No child subreaper outside Linux.
#[cfg(not(target_os = "linux"))]
fn kill_children(_guard: &Guard, _walker: &mut Walker, _subreaper: bool) {}

/// Kill the tree, then try for up to `settle` to prove it dead: the root has
/// exited, so has every process the walk signalled and every remembered
/// member, a complete walk finds no live descendant (anything it does find is
/// killed again), and on Linux the generation's cgroup, if any, holds no live
/// process. Returns whether that was proven — the only case in which the
/// owner hears the kill confirmed. Under a restricted `/proc` (`hidepid`) the
/// walk's listing is never complete, so the answer is always "unconfirmed",
/// even when every member is in fact killed.
fn kill_and_confirm(
    program: &Program,
    guard: &mut Guard,
    walker: &mut Walker,
    root: libc::pid_t,
    subreaper: bool,
    settle: Duration,
) -> bool {
    kill_tree(program, guard, walker, root, subreaper);
    let deadline = Instant::now() + settle;
    loop {
        if exit_of(root).is_some() && walker.signalled_have_exited() && guard.members_have_exited()
        {
            if walker.verify_dead(guard) && cgroup_emptied(program) {
                return true;
            }
            // A live member the last walk missed (or that it could not see):
            // kill again, then keep checking until the deadline.
            kill_tree(program, guard, walker, root, subreaper);
        }
        if Instant::now() >= deadline {
            return false;
        }
        sleep_millis(1);
    }
}

/// Whether the generation's cgroup (Linux, when there is one) holds no live
/// process (`cgroup.events`); unreadable counts as populated.
#[cfg(target_os = "linux")]
fn cgroup_emptied(program: &Program) -> bool {
    let Some(paths) = &program.cgroup else {
        return true;
    };
    let mut events = [0u8; 256];
    read_file(&paths.events, &mut events).is_some_and(|read| {
        !events
            .get(..read)
            .unwrap_or_default()
            .windows(11)
            .any(|window| window == b"populated 1")
    })
}

/// No cgroups outside Linux.
#[cfg(not(target_os = "linux"))]
fn cgroup_emptied(_program: &Program) -> bool {
    true
}

/// Kill the tree, reap every child until none is left (at most `rounds` of
/// 10 ms), remove the cgroup. Returns whether all of that was confirmed, and
/// how many children were reaped. With a child subreaper, having no child
/// left proves every descendant dead (an orphan would have become the
/// reaper's child — whether or not `/proc` shows it — and every round in
/// which a child remains kills the reaper's live children again); without one
/// (macOS) a complete walk must also find no live descendant and every
/// remembered member gone.
pub(super) fn retire(
    program: &Program,
    guard: &mut Guard,
    walker: &mut Walker,
    root: libc::pid_t,
    subreaper: bool,
    rounds: u32,
) -> (bool, i32) {
    kill_tree(program, guard, walker, root, subreaper);
    let mut proven = false;
    let mut count = 0i32;
    for round in 0..rounds {
        let reaped_all = loop {
            let mut status = 0;
            // SAFETY: plain syscall.
            let reaped = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if reaped > 0 {
                count = count.saturating_add(1);
                continue;
            }
            let error = errno();
            if reaped < 0 && error == libc::EINTR {
                continue;
            }
            break reaped < 0 && error == libc::ECHILD;
        };
        if reaped_all {
            proven = subreaper || walker.verify_dead(guard);
            if proven {
                break;
            }
        } else {
            // A child is left (one the walk cannot see, or adopted since).
            kill_children(guard, walker, subreaper);
        }
        if round % 10 == 9 {
            // Something survived (or was adopted since): once more. The group
            // is refused once the root is reaped.
            kill_tree(program, guard, walker, root, subreaper);
        }
        sleep_millis(10);
    }
    #[cfg(target_os = "linux")]
    let cgroup_removed = remove_cgroup(program);
    #[cfg(not(target_os = "linux"))]
    let cgroup_removed = true;
    (proven && cgroup_removed, count)
}

/// The root's exit (`si_code`, `si_status`), observed without reaping it.
fn exit_of(root: libc::pid_t) -> Option<(i32, i32)> {
    // SAFETY: plain data; WNOWAIT leaves the zombie (and its PID) in place.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let observed = libc::waitid(
            libc::P_PID,
            root as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        );
        (observed == 0 && info.si_pid() == root).then(|| (info.si_code, info.si_status()))
    }
}

/// Reap exited children other than the root (descendants adopted by the
/// subreaper), so they do not accumulate as zombies.
fn reap_adopted(root: libc::pid_t) {
    for _ in 0..64 {
        // SAFETY: plain data and syscalls.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            if libc::waitid(
                libc::P_ALL,
                0,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) != 0
            {
                return;
            }
            let pid = info.si_pid();
            if pid <= 0 || pid == root {
                return;
            }
            let mut status = 0;
            libc::waitpid(pid, &mut status, libc::WNOHANG);
        }
    }
}

/// The root, between `fork` and `execve`. Never returns.
///
/// # Safety
///
/// Async-signal-safe only.
unsafe fn root_main(program: &Program, reaper: libc::pid_t, failure: RawFd) -> ! {
    let _unwind = ExitOnUnwind;
    // SAFETY: raw, async-signal-safe system calls throughout.
    unsafe {
        // Nothing of the owner's or the reaper's channels reaches the plugin.
        for fd in [FD_CONTROL, FD_EVENTS] {
            libc::close(fd);
        }
        for fd in FD_OWNER_STDIO {
            libc::close(fd);
        }
        // A fresh signal state: nothing blocked, `SIGPIPE` at its default (as
        // `std::process::Command` does).
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
        default_disposition(libc::SIGPIPE);
        default_disposition(libc::SIGCHLD);
        if libc::setpgid(0, 0) != 0 {
            fail(failure, STAGE_SETUP, errno());
        }
        #[cfg(target_os = "linux")]
        {
            // The kernel kills the root when its reaper dies (by `SIGKILL`,
            // the OOM killer, a crash), so a reaper's death never leaves the
            // root running; it survives `execve`. A reaper that died before
            // this call is noticed by the parent check that follows.
            let unused: libc::c_ulong = 0;
            if libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_ulong,
                unused,
                unused,
                unused,
            ) != 0
            {
                fail(failure, STAGE_SETUP, errno());
            }
            if libc::getppid() != reaper {
                libc::_exit(127);
            }
            // "0" moves the writing process into the cgroup, so every later
            // descendant is born inside it.
            if let Some(join) = program.join {
                if libc::write(join, b"0".as_ptr().cast(), 1) != 1 {
                    fail(failure, STAGE_JOIN, errno());
                }
            }
            if let Some(limit) = program.data_limit {
                let limit = libc::rlimit {
                    rlim_cur: limit as libc::rlim_t,
                    rlim_max: limit as libc::rlim_t,
                };
                if libc::setrlimit(libc::RLIMIT_DATA, &limit) != 0 {
                    fail(failure, STAGE_SETUP, errno());
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = reaper;
        for (target, source) in (0..3).zip(FD_CHILD_STDIO) {
            if libc::dup2(source, target) < 0 {
                fail(failure, STAGE_SETUP, errno());
            }
        }
        if libc::chdir(program.cwd.as_ptr()) != 0 {
            fail(failure, STAGE_SETUP, errno());
        }
        let stage = exec_image(program);
        fail(failure, stage, errno())
    }
}

/// Execute the verified image; returns (the failing stage) only on failure.
///
/// The image's identity is re-checked first. Native images on Linux are
/// executed *through the verified descriptor* (`execveat(…, AT_EMPTY_PATH)`),
/// so a path swapped after verification cannot substitute other bytes, while
/// the kernel still reports the real path as `/proc/self/exe`. A `#!` script
/// is executed by its real path — the kernel would otherwise hand the
/// interpreter `/dev/fd/N`, breaking every script-relative lookup — after
/// checking that the path still names the verified file; the interpreter then
/// opens that path itself (see `specs/Plugin-Framework.md` for this residual
/// window). macOS has no `execveat`: every image is executed by path after the
/// same check.
///
/// # Safety
///
/// Async-signal-safe only.
unsafe fn exec_image(program: &Program) -> i32 {
    if FileIdentity::of_fd(FD_IMAGE) != Some(program.identity) {
        return STAGE_CHANGED;
    }
    // SAFETY: NUL-terminated strings and NULL-terminated pointer arrays
    // prepared before the fork.
    unsafe {
        #[cfg(target_os = "linux")]
        if !program.script {
            libc::syscall(
                libc::SYS_execveat,
                FD_IMAGE,
                c"".as_ptr(),
                program.argv.as_ptr(),
                program.envp.as_ptr(),
                libc::AT_EMPTY_PATH,
            );
            if errno() != libc::ENOSYS {
                return STAGE_EXEC;
            }
            // Kernels before 3.19: the same open file through /proc.
            libc::execve(
                program.proc_fd_path.as_ptr(),
                program.argv.as_ptr(),
                program.envp.as_ptr(),
            );
            return STAGE_EXEC;
        }
        if FileIdentity::of_path(&program.path) != Some(program.identity) {
            return STAGE_CHANGED;
        }
        libc::execve(
            program.path.as_ptr(),
            program.argv.as_ptr(),
            program.envp.as_ptr(),
        );
    }
    STAGE_EXEC
}

/// Report a start-up failure to the reaper and exit.
///
/// # Safety
///
/// Async-signal-safe only.
unsafe fn fail(failure: RawFd, stage: i32, error: i32) -> ! {
    let mut record = [0u8; 8];
    record[..4].copy_from_slice(&stage.to_ne_bytes());
    record[4..].copy_from_slice(&error.to_ne_bytes());
    // SAFETY: valid buffer; then exit without running any destructor.
    unsafe {
        libc::write(failure, record.as_ptr().cast(), record.len());
        libc::_exit(127)
    }
}

/// Close every descriptor from 3 up, except those in `keep`.
///
/// # Safety
///
/// Async-signal-safe.
pub(super) unsafe fn close_all_except(keep: &[RawFd]) {
    let mut sorted = [libc::c_int::MAX; INHERITED.len() + 1];
    for (slot, fd) in sorted.iter_mut().zip(keep) {
        if *fd >= 0 {
            *slot = *fd;
        }
    }
    sorted.sort_unstable();
    // SAFETY: plain syscalls.
    unsafe {
        #[cfg(target_os = "linux")]
        {
            // close_range(2) (5.9+) closes whole ranges in one call; the loop
            // below is the fallback. The trailing MAX is the sentinel that
            // closes the last range.
            let mut low: libc::c_int = 3;
            let mut ranged = true;
            for fd in sorted {
                if fd < low {
                    continue;
                }
                let high = if fd == libc::c_int::MAX {
                    libc::c_int::MAX
                } else {
                    fd - 1
                };
                if high >= low
                    && libc::syscall(
                        libc::SYS_close_range,
                        low as libc::c_uint,
                        high as libc::c_uint,
                        0,
                    ) != 0
                {
                    ranged = false;
                    break;
                }
                if fd == libc::c_int::MAX {
                    break;
                }
                low = fd.saturating_add(1);
            }
            if ranged {
                return;
            }
        }
        let mut limit: libc::rlimit = std::mem::zeroed();
        let max = if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            libc::c_int::try_from(limit.rlim_cur.min(1 << 20)).unwrap_or(1 << 20)
        } else {
            4096
        };
        for fd in 3..max {
            if !sorted.contains(&fd) {
                libc::close(fd);
            }
        }
    }
}

fn sleep_millis(millis: i64) {
    let time = libc::timespec {
        tv_sec: 0,
        tv_nsec: millis.saturating_mul(1_000_000) as _,
    };
    // SAFETY: valid timespec; nanosleep is async-signal-safe.
    unsafe { libc::nanosleep(&time, std::ptr::null_mut()) };
}

/// Whether the reaper may kill the cgroup at `target` given its own
/// `/proc/self/cgroup` contents: only a plugin cgroup
/// (`…/ah-plugin-host.<pid>.<n>`) directly below the reaper's own cgroup — so
/// never the reaper's (the owner's) own cgroup or one of its ancestors, whose
/// `cgroup.kill` would take the owner (and everything beside it) down.
#[cfg(target_os = "linux")]
pub(super) fn cgroup_target_permitted(membership: &[u8], target: &[u8]) -> bool {
    const ROOT: &[u8] = b"/sys/fs/cgroup";
    let Some(own) = membership
        .split(|byte| *byte == b'\n')
        .find_map(|line| line.strip_prefix(b"0::"))
    else {
        return false;
    };
    let own = own.strip_suffix(b"/").unwrap_or(own);
    let Some(below_root) = target.strip_prefix(ROOT) else {
        return false;
    };
    let Some(name_at) = below_root.iter().rposition(|byte| *byte == b'/') else {
        return false;
    };
    let (parent, name) = below_root.split_at(name_at);
    let name = name.get(1..).unwrap_or_default();
    parent == own
        && name.starts_with(b"ah-plugin-host.")
        && !name.contains(&b'/')
        && name.len() > b"ah-plugin-host.".len()
}

/// Kill the generation's cgroup with `cgroup.kill` (kernels 5.14+): every
/// member at once, wherever it is in the process tree (on older kernels the
/// walk alone kills the tree). Refused for any cgroup that
/// [`cgroup_target_permitted`] rejects.
#[cfg(target_os = "linux")]
fn kill_cgroup(program: &Program) {
    let Some(paths) = &program.cgroup else {
        return;
    };
    let mut membership = [0u8; 4096];
    let Some(read) = read_file(c"/proc/self/cgroup", &mut membership) else {
        return;
    };
    let membership = membership.get(..read).unwrap_or_default();
    if cgroup_target_permitted(membership, paths.dir.as_bytes()) {
        write_file(&paths.kill, b"1");
    }
}

/// Wait (bounded) until the cgroup is empty, then remove it.
#[cfg(target_os = "linux")]
fn remove_cgroup(program: &Program) -> bool {
    let Some(paths) = &program.cgroup else {
        return true;
    };
    for _ in 0..500 {
        let mut events = [0u8; 256];
        let populated = read_file(&paths.events, &mut events).is_some_and(|read| {
            events
                .get(..read)
                .unwrap_or_default()
                .windows(11)
                .any(|window| window == b"populated 1")
        });
        if !populated {
            // SAFETY: NUL-terminated path.
            let removed = unsafe { libc::rmdir(paths.dir.as_ptr()) } == 0;
            return removed || errno() == libc::ENOENT;
        }
        sleep_millis(10);
    }
    false
}

/// Read a small file into `buffer`. Async-signal-safe.
#[cfg(target_os = "linux")]
fn read_file(path: &CStr, buffer: &mut [u8]) -> Option<usize> {
    // SAFETY: NUL-terminated path; valid buffer; owned fd.
    unsafe {
        let fd = libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return None;
        }
        let read = libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len());
        libc::close(fd);
        usize::try_from(read).ok().map(|read| read.min(buffer.len()))
    }
}

/// Write `bytes` to a file. Async-signal-safe.
#[cfg(target_os = "linux")]
fn write_file(path: &CStr, bytes: &[u8]) -> bool {
    // SAFETY: NUL-terminated path; valid buffer; owned fd.
    unsafe {
        let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return false;
        }
        let written = libc::write(fd, bytes.as_ptr().cast(), bytes.len());
        libc::close(fd);
        usize::try_from(written).is_ok_and(|written| written == bytes.len())
    }
}
