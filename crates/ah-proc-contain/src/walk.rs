// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared descendant signal delivery: the [`Guard`] every
//! signal passes through, and the process-tree walk that uses it.
//!
//! # The guard
//!
//! A guard is armed for one tree: every live descendant of an *anchor*
//! process (a dedicated command supervisor, plugin reaper or branch launcher).
//! It refuses — whatever list a caller hands it
//! — to signal:
//!
//! * PID 1 or anything at or below it (`kill(0, …)` and `kill(-1, …)` are
//!   unreachable: there is no "all processes" or "my group" form);
//! * the calling process, its current parent, and every process that was its
//!   ancestor when the guard was armed (the owner and the owner's ancestors,
//!   seen from the reaper), and the anchor itself;
//! * any process not *proven*, at signalling time, to descend from the
//!   anchor. The proof follows parent links upward from the target, re-reading
//!   each one, and requires every parent to be no younger than its child — a
//!   recycled PID is always younger than the process that once named it — and
//!   the anchor to still be the process the guard was armed for. A process
//!   proven once is remembered by identity (PID and start time) as a member of
//!   the tree, so it can still be killed after its parent died (the walk kills
//!   parents too), and so can descendants recorded before a graceful shutdown;
//! * a process whose start time is no longer the listed one (PID reuse).
//!
//! A process-group signal is allowed only for the group of the caller's own
//! *unreaped* child that is the anchor or proven to descend from it — an
//! unreaped child keeps its PID, and so its PGID, reserved — and never for the
//! caller's own group or a group of one of its recorded ancestors.
//!
//! Identity: on Linux the target is pinned with a `pidfd` *before* any check,
//! and the signal goes through that `pidfd` (kernel 5.3+, plain `kill` after
//! the same checks otherwise), so the process checked is the process
//! signalled. macOS has no `pidfd`: the start time is re-checked immediately
//! before `kill`, as `ah-proc-contain`'s macOS container does.
//!
//! That holds only while `/proc` describes the caller's own PID namespace:
//! `pidfd_open` and `kill` name a process in the caller's namespace, but every
//! check reads `/proc/<pid>`, which names a process in the namespace of
//! whoever mounted `/proc`. With a foreign `/proc` (`unshare --pid` without
//! `--mount-proc`, `bwrap --unshare-pid` with the host's `/proc`) the process
//! checked is not the process signalled. A guard therefore refuses to arm
//! unless [`proc_is_own`] holds, and an unarmed guard signals nothing.
//!
//! # The walk
//!
//! Lists the process table, marks every process whose parent chain reaches the
//! anchor, stops them all (`SIGSTOP`, so none can fork past the walk) pass by
//! pass, then kills them. A mis-marked listing can only waste checks: every
//! signal still goes through the guard. [`Walker::verify_dead`] is the proof
//! a kill is confirmed with: a *complete* listing that shows no live
//! descendant of the anchor, and every remembered member gone.
//!
//! # What the listing cannot see
//!
//! A listing is complete only if it shows every process that could be in the
//! tree. On Linux, a `/proc` mounted with `hidepid` (a hardened host's
//! `hidepid=2`, systemd's `ProtectProc=invisible`) hides every process this
//! user may not `ptrace`. That includes processes it **can** signal: a
//! set-user-ID program it started (real uid its own), and one of its own
//! processes that made itself non-dumpable, as `ssh-agent` does. Under
//! `hidepid=invisible` such a process is not even listed. So on Linux a
//! listing is [`Listing::Partial`] whenever this process's `/proc` mount
//! carries a `hidepid` option other than `off` ([`proc_restricted`]; the
//! mount table cannot be read: also partial), and whenever a listed process's
//! state cannot be read ([`Probe::Hidden`], as under `hidepid=noaccess` or an
//! LSM). A partial listing never proves a tree dead.
//!
//! macOS lists every process (`proc_listallpids`), and [`probe`] reads every
//! process's parent, start time and state — another user's too: a
//! set-user-ID helper the plugin started, a command it ran through `sudo`.
//! `proc_pidinfo(PROC_PIDTBSDINFO)` describes only processes of the caller's
//! own effective uid, so a process it refuses is read again through
//! `sysctl(KERN_PROC_PID)`, which has no such restriction (see [`probe`]).
//! A process the kernel refuses to describe even so (a sandbox or other MAC
//! policy) is [`Probe::Hidden`], and makes the listing partial there as on
//! Linux. There is no other proof: macOS has no child subreaper, so a hidden
//! member orphaned by the kill (its visible ancestors killed) is reparented to
//! `launchd`, and nothing below the anchor would show it any more.
//!
//! **Killing what the listing cannot see** (Linux, a child subreaper anchor):
//! a descendant that loses its parent becomes the anchor's own child, and a
//! process always knows its own children without `/proc` — `waitid(…,
//! WNOWAIT)` succeeds only for the caller's own child, whatever `hidepid`
//! hides. [`Walker::kill_children`] finds them (`/proc/self/task/*/children`
//! where the kernel has it, `CONFIG_PROC_CHILDREN`; otherwise a bounded sweep
//! of the PID space, one chunk per call) and [`Guard::signal_child`] kills each
//! one pinned by a `pidfd` after the kernel confirmed it is the caller's own
//! live child. The descendants of a killed hidden child become the anchor's
//! children in turn and are killed on the next call. What stays out of reach:
//! a hidden process whose parent is still alive and is not killable by this
//! user (it is never orphaned to the anchor), and any hidden process when the
//! anchor is not a child subreaper (macOS, or `PR_SET_CHILD_SUBREAPER`
//! refused). Neither is ever reported dead: a kill is confirmed — and,
//! without a subreaper, a retirement reported clean — only through a complete
//! listing, which a hidden process (or a restricted `/proc`) rules out; with a
//! subreaper a retirement is reported clean only once the anchor has no child
//! left at all, which a live member also rules out (it, or a live ancestor of
//! it, remains the anchor's child).
//!
//! The walk runs only in the reaper — a fresh, single-threaded program that
//! the owner `posix_spawn`s (never a fork of a multi-threaded owner, and never
//! the root between its `fork` and `execve`) — so it may allocate. Its buffers
//! start large ([`Walker::with_capacity`], [`Guard::unarmed`]) and grow when a
//! host has more processes than they hold, with *fallible* allocation
//! (`try_reserve`): a growth that fails leaves the listing (or the remembered
//! set) incomplete, which the walk reports — a kill is then never confirmed and
//! a retirement never reported clean — instead of aborting the reaper or
//! silently skipping processes. Nothing here locks, panics or uses `std` I/O;
//! every arithmetic step saturates and every index is checked.
//!
//! Sources: Linux `/proc/<pid>/stat` (`proc(5)`: field 4 `ppid`, field 22
//! `starttime`), macOS `proc_listallpids` / `proc_pidinfo(PROC_PIDTBSDINFO)`
//! and `sysctl(CTL_KERN, KERN_PROC, KERN_PROC_PID)` (`kinfo_proc`).
//!
//! # Observing a tree without listing the table
//!
//! A full listing reads every process on the host, so it costs the size of
//! the machine, not of the tree. The paths that go on to *signal* need it
//! (they must also see what a racing fork created). A periodic observer does
//! not: [`Walker::remember_tree`] proves the same members by descending the
//! anchor's `/proc/<pid>/task/<tid>/children` files (Linux) or by listing each
//! member's children with `proc_listchildpids` (macOS), which costs the size
//! of the tree. The command supervisor observes its tree that way between
//! signals on macOS. The anti-halt watchdog refreshes every taken-over tree's lease
//! members on each sampling tick, and doing that with full listings held idle
//! agent wrappers at a large share of a core on busy hosts
//! (`specs/Agent-Anti-Halting.md` § "Membership refresh cost").
//! [`process_table_listings`] counts full listings so tests can prove an
//! observer makes none.

/// How many full process-table listings [`Walker`] has made in this process
/// (see [`process_table_listings`]). An atomic add is async-signal-safe, so
/// counting does not change what the reaper may call.
static TABLE_LISTINGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The number of full process-table listings this process has made so far.
///
/// A diagnostic: it lets a test, or a status line, prove that a periodic
/// observer of a tree is not re-reading the whole machine.
#[must_use]
pub fn process_table_listings() -> u64 {
    TABLE_LISTINGS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Walk passes before giving up on a tree that keeps producing new members
/// (each pass stops every member it finds, so a well-behaved tree settles in
/// two).
const MAX_PASSES: usize = 16;

/// How many times the macOS listing doubles its buffer before giving up and
/// calling the listing partial (see [`Walker::list`]). Doubling stops as soon
/// as the table fits, so this bounds the *worst* case, not the usual one, and
/// the reaper's own walk is built with room for 32768 processes and never
/// grows at all. It has to be generous enough for a walk built small to still
/// reach a real process table: four doublings from a capacity of 2 reach 32,
/// and a workstation runs hundreds of processes (883 on the host this was
/// measured on), so such a walk could never report a complete listing -- and
/// a listing that is not complete never proves a tree dead, by design. Linux
/// has no equivalent bound: it reads `/proc` until the directory ends.
#[cfg(target_os = "macos")]
const MAX_LIST_GROWTHS: usize = 16;
/// Ancestors (with their process groups) a guard records when armed.
const MAX_EXCLUDED: usize = 64;
/// Parent links followed when proving that a process descends from the
/// anchor.
const MAX_DEPTH: usize = 4096;
/// Tree members a guard has room for before it grows its set.
const INITIAL_MEMBERS: usize = 4096;
/// PIDs one sweep step checks for the anchor's own children when the kernel
/// has no `/proc/<pid>/task/<tid>/children` (see [`Walker::kill_children`]).
#[cfg(target_os = "linux")]
const SWEEP_CHUNK: i32 = 32 * 1024;
/// Linux's largest possible PID (`PID_MAX_LIMIT` on 64-bit), the sweep's
/// bound when `/proc/sys/kernel/pid_max` cannot be read.
#[cfg(target_os = "linux")]
const PID_MAX_LIMIT: i32 = 4 * 1024 * 1024;

/// Make room for one more element in `vec` without ever aborting on a failed
/// allocation: a full vector grows (by its length, at least 64) unless it
/// already holds `limit` elements or the allocation fails. Returns whether
/// there is room.
fn room_for_one<T>(vec: &mut Vec<T>, limit: usize) -> bool {
    if vec.len() >= limit {
        return false;
    }
    if vec.len() < vec.capacity() {
        return true;
    }
    let more = vec.len().max(64).min(limit.saturating_sub(vec.len()));
    vec.try_reserve(more).is_ok()
}

/// How a listing of the process table went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listing {
    /// The process table could not be read at all.
    Unavailable,
    /// Some processes are missing from it: a buffer could not grow, a
    /// process's state could not be read (not merely gone), or reading the
    /// table failed part-way.
    Partial,
    /// Every process that existed throughout the listing is in it.
    Complete,
}

/// What reading one process's state showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// It exists (possibly as a zombie).
    Live(Stat),
    /// No process has that PID.
    Gone,
    /// It exists but this user may not read its state: on Linux a `/proc`
    /// with `hidepid=noaccess`, or an LSM; on macOS a process the kernel
    /// refuses to describe through both of [`probe`]'s reads (a sandbox or
    /// other MAC policy). It may still be a tree member, and one this user can
    /// signal (a set-user-ID child, a non-dumpable one), so a listing that
    /// holds one is partial on every platform: see the module docs.
    Hidden,
    /// Its state could not be read (a shortage of descriptors or memory, a
    /// malformed record): nothing is known.
    Unknown,
}

impl Probe {
    /// Whether the process identified by `pid` and `start` is known to have
    /// exited: it is gone, a zombie, or its PID names a younger process now.
    /// No information is still never taken for an exit.
    pub fn exited(self, pid: i32, start: u64) -> bool {
        match self {
            Self::Live(stat) => stat.zombie || stat.start != start,
            Self::Gone => true,
            // A state we may not read is NOT the same as a PID that does not
            // exist, and until this asked, the two were one answer. `kill(pid,
            // 0)` is the existence check a `hidepid` `/proc` does not hide, and
            // `ESRCH` from it is unambiguous: the kernel has no such PID, so
            // there is no younger process to mistake this for either, which is
            // the only thing `start` was guarding. `EPERM` and success both say
            // it is still there, so the conservative answer survives wherever
            // the kernel still has something to point at.
            //
            // Without it, a host whose `/proc` hides processes can never
            // conclude a teardown: every member stays "possibly alive", so
            // `Guard::members_have_exited` never holds, `Retirement` runs to
            // `abandon_at` and reports as survivors processes that exited at
            // once. Measured as 25.001242198s against a 15 s + 10 s budget on
            // agent-harbor-001 (`/proc` restricted: true), where every other
            // assertion in the test passed.
            Self::Hidden | Self::Unknown => pid_is_absent(pid),
        }
    }
}

/// Whether the kernel has no process with this PID.
///
/// `kill(pid, 0)` performs the permission check and delivers nothing. `ESRCH`
/// is the one answer that proves absence; `EPERM` proves the opposite (a
/// process exists, owned by somebody else), and any other errno says only that
/// the question could not be put, which is not absence.
fn pid_is_absent(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 checks for existence and permission, and delivers no
    // signal.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return false;
    }
    errno() == libc::ESRCH
}

/// One listed process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Entry {
    pid: i32,
    ppid: i32,
    start: u64,
    zombie: bool,
    marked: bool,
}

impl Entry {
    /// A process named by PID and start time.
    pub fn identified(pid: i32, start: u64) -> Self {
        Self {
            pid,
            start,
            ..Self::default()
        }
    }

    /// The PID.
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// The parent's PID, as listed (`0` for an entry made by
    /// [`Entry::identified`] of a process that could not be read).
    pub fn ppid(&self) -> i32 {
        self.ppid
    }

    /// The start time: with the PID, the process's identity.
    pub fn start(&self) -> u64 {
        self.start
    }

    /// `pid`'s entry as it reads now, if it is still the process that
    /// started at `start` (and has not exited).
    fn current(pid: i32, start: u64) -> Option<Self> {
        match probe(pid) {
            Probe::Live(stat) if stat.start == start && !stat.zombie => Some(Self {
                pid,
                ppid: stat.ppid,
                start,
                zombie: false,
                marked: false,
            }),
            _ => None,
        }
    }
}

/// Why the guard refused a signal (or could not deliver it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The guard is not armed (its anchor was not the expected process).
    Unarmed,
    /// PID or group 1 or below: `init`, "every process" or "my group".
    Reserved,
    /// The calling process, or its own process group.
    Caller,
    /// An ancestor of the caller (or its current parent), or one of their
    /// process groups.
    Ancestor,
    /// The anchor itself.
    Anchor,
    /// Not proven to descend from the anchor.
    NotDescendant,
    /// A group not led by the caller's own unreaped child.
    ForeignGroup,
    /// The process is gone, or its PID now names another process.
    Gone,
}

/// The safety boundary of every signal (see the module docs). Created with
/// [`Guard::unarmed`], then armed for one anchor.
pub struct Guard {
    anchor: i32,
    anchor_start: u64,
    excluded: [i32; MAX_EXCLUDED],
    excluded_groups: [i32; MAX_EXCLUDED],
    excluded_len: usize,
    /// Every process proven to belong to the tree, by identity.
    members: Vec<(i32, u64)>,
    /// The most members the set may hold (`usize::MAX`; tests lower it).
    member_limit: usize,
    /// A proven member could not be remembered (the set could not grow, or a
    /// listing it was taken from was partial): the set is incomplete, so the
    /// tree can never be proven dead through it.
    members_lost: bool,
}

impl Guard {
    /// A guard that refuses everything until [`Guard::arm`]ed.
    pub fn unarmed() -> Box<Self> {
        Self::unarmed_with_member_limit(usize::MAX)
    }

    /// [`Guard::unarmed`] that can remember at most `limit` members (tests:
    /// a set that cannot grow, as when memory runs out).
    pub fn unarmed_with_member_limit(limit: usize) -> Box<Self> {
        Box::new(Self {
            anchor: 0,
            anchor_start: 0,
            excluded: [0; MAX_EXCLUDED],
            excluded_groups: [0; MAX_EXCLUDED],
            excluded_len: 0,
            members: Vec::with_capacity(INITIAL_MEMBERS.min(limit)),
            member_limit: limit,
            members_lost: false,
        })
    }

    /// A guard armed for the tree below `anchor` (whose start time is
    /// `anchor_start`), or `None` if that process is not (any more) there.
    pub fn new(anchor: i32, anchor_start: u64) -> Option<Box<Self>> {
        let mut guard = Self::unarmed();
        guard.arm(anchor, anchor_start).then_some(guard)
    }

    /// Arm the guard for the tree below `anchor`, identified by its start
    /// time, and record the caller's ancestors. Returns `false` — leaving the
    /// guard refusing everything — if `/proc` is not this process's own (see
    /// [`proc_is_own`]), or `anchor` is reserved or is not that process (a
    /// recycled PID). Async-signal-safe.
    pub fn arm(&mut self, anchor: i32, anchor_start: u64) -> bool {
        self.anchor = 0;
        self.anchor_start = 0;
        self.excluded_len = 0;
        self.members.clear();
        self.members_lost = false;
        if !proc_is_own()
            || anchor <= 1
            || read_stat(anchor).is_none_or(|stat| stat.start != anchor_start)
        {
            return false;
        }
        // SAFETY: plain syscall.
        let mut pid = unsafe { libc::getpid() };
        while self.excluded_len < MAX_EXCLUDED {
            if let (Some(slot), Some(group)) = (
                self.excluded.get_mut(self.excluded_len),
                self.excluded_groups.get_mut(self.excluded_len),
            ) {
                *slot = pid;
                // SAFETY: plain syscall.
                *group = unsafe { libc::getpgid(pid) };
            }
            self.excluded_len += 1;
            if pid <= 1 {
                break;
            }
            match read_stat(pid) {
                Some(stat) => pid = stat.ppid,
                None => break,
            }
        }
        self.anchor = anchor;
        self.anchor_start = anchor_start;
        true
    }

    /// Whether the guard is armed.
    pub fn armed(&self) -> bool {
        self.anchor > 1
    }

    /// The anchor process.
    pub fn anchor(&self) -> i32 {
        self.anchor
    }

    fn is_excluded(&self, pid: i32) -> bool {
        self.excluded.iter().take(self.excluded_len).any(|excluded| *excluded == pid)
    }

    fn is_excluded_group(&self, pgid: i32) -> bool {
        self.excluded_groups.iter().take(self.excluded_len).any(|group| *group == pgid)
    }

    fn is_member(&self, pid: i32, start: u64) -> bool {
        self.members.contains(&(pid, start))
    }

    fn record(&mut self, pid: i32, start: u64) {
        if self.is_member(pid, start) {
            return;
        }
        if room_for_one(&mut self.members, self.member_limit) {
            self.members.push((pid, start));
        } else {
            self.members_lost = true;
        }
    }

    /// Whether every member proven so far is remembered (see
    /// [`Guard::members_have_exited`]).
    pub fn members_complete(&self) -> bool {
        !self.members_lost
    }

    /// Whether every remembered member is known to have exited (gone, a
    /// zombie, or its PID reused). Unknown state counts as alive.
    pub fn members_have_exited(&self) -> bool {
        self.members.iter().all(|(pid, start)| probe(*pid).exited(*pid, *start))
    }

    /// The checks every PID-addressed signal must pass (see the module docs);
    /// a process proven to descend from the anchor is remembered.
    fn admit(&mut self, entry: &Entry) -> Result<(), Refusal> {
        let pid = entry.pid;
        if pid <= 1 {
            return Err(Refusal::Reserved);
        }
        if !self.armed() {
            return Err(Refusal::Unarmed);
        }
        // SAFETY: plain syscalls.
        let (me, parent) = unsafe { (libc::getpid(), libc::getppid()) };
        if pid == me {
            return Err(Refusal::Caller);
        }
        if pid == parent || self.is_excluded(pid) {
            return Err(Refusal::Ancestor);
        }
        if pid == self.anchor {
            return Err(Refusal::Anchor);
        }
        let Some(now) = read_stat(pid) else {
            return Err(Refusal::Gone);
        };
        if now.start != entry.start {
            return Err(Refusal::Gone);
        }
        if self.is_member(pid, now.start) {
            return Ok(());
        }
        if !self.descends(now) {
            return Err(Refusal::NotDescendant);
        }
        self.record(pid, now.start);
        Ok(())
    }

    /// Whether the process described by `stat` descends from the anchor: its
    /// parent links, re-read one by one, reach the (still identical) anchor,
    /// and no parent is younger than its child.
    fn descends(&self, stat: Stat) -> bool {
        let (mut child_start, mut parent) = (stat.start, stat.ppid);
        for _ in 0..MAX_DEPTH {
            if parent == self.anchor {
                return read_stat(self.anchor).is_some_and(|anchor| {
                    anchor.start == self.anchor_start && anchor.start <= child_start
                });
            }
            if parent <= 1 || self.is_excluded(parent) {
                return false;
            }
            let Some(link) = read_stat(parent) else {
                return false;
            };
            if link.start > child_start {
                // A parent cannot be younger than its child: `parent` is a
                // recycled PID.
                return false;
            }
            child_start = link.start;
            parent = link.ppid;
        }
        false
    }

    /// Send `signal` to `entry` if the guard admits it.
    #[cfg(target_os = "linux")]
    pub fn send(&mut self, entry: &Entry, signal: libc::c_int) -> Result<(), Refusal> {
        self.send_with(entry, signal, None)
    }

    /// [`Guard::send`], marked as one signal of a stop sent to every member of
    /// the tree individually (see [`TREE_SIGNAL`]): a process that passes
    /// the signals it receives on to its child need not, as that child is
    /// sent its own.
    #[cfg(target_os = "linux")]
    pub fn send_to_tree(&mut self, entry: &Entry, signal: libc::c_int) -> Result<(), Refusal> {
        // SAFETY: plain syscalls.
        let (me, uid) = unsafe { (libc::getpid(), libc::getuid()) };
        let mut info = TreeSiginfo {
            signo: signal,
            errno: 0,
            code: libc::SI_QUEUE,
            #[cfg(target_pointer_width = "64")]
            pad: 0,
            pid: me,
            uid,
            value: TREE_SIGNAL as *mut libc::c_void,
            rest: [0; TREE_SIGINFO_REST],
        };
        let info = (&mut info as *mut TreeSiginfo).cast::<libc::siginfo_t>();
        self.send_with(entry, signal, Some(info))
    }

    #[cfg(target_os = "linux")]
    fn send_with(
        &mut self,
        entry: &Entry,
        signal: libc::c_int,
        info: Option<*mut libc::siginfo_t>,
    ) -> Result<(), Refusal> {
        let info = info.unwrap_or(std::ptr::null_mut());
        if entry.pid <= 1 {
            return Err(Refusal::Reserved);
        }
        // SAFETY: raw syscalls with valid arguments; the pidfd is owned here.
        unsafe {
            let pidfd = libc::syscall(libc::SYS_pidfd_open, entry.pid, 0);
            if pidfd < 0 {
                if *libc::__errno_location() != libc::ENOSYS {
                    return Err(Refusal::Gone);
                }
                // Kernels before 5.3: the same checks, then a plain kill
                // (or its queued form, for a marked signal).
                self.admit(entry)?;
                let sent = if info.is_null() {
                    libc::kill(entry.pid, signal)
                } else {
                    libc::syscall(libc::SYS_rt_sigqueueinfo, entry.pid, signal, info) as libc::c_int
                };
                return if sent == 0 {
                    Ok(())
                } else {
                    Err(Refusal::Gone)
                };
            }
            let pidfd = libc::c_int::try_from(pidfd).unwrap_or(-1);
            // The pidfd pins the process: what is checked is what is signalled.
            let sent = self.admit(entry).and_then(|()| {
                if libc::syscall(libc::SYS_pidfd_send_signal, pidfd, signal, info, 0) == 0 {
                    Ok(())
                } else {
                    Err(Refusal::Gone)
                }
            });
            libc::close(pidfd);
            sent
        }
    }

    /// [`Guard::send`]: Darwin has no queued signals to mark it with.
    #[cfg(target_os = "macos")]
    pub fn send_to_tree(&mut self, entry: &Entry, signal: libc::c_int) -> Result<(), Refusal> {
        self.send(entry, signal)
    }

    /// Send `signal` to `entry` if the guard admits it.
    #[cfg(target_os = "macos")]
    pub fn send(&mut self, entry: &Entry, signal: libc::c_int) -> Result<(), Refusal> {
        self.admit(entry)?;
        // SAFETY: plain syscall, issued right after the identity check.
        if unsafe { libc::kill(entry.pid, signal) } == 0 {
            Ok(())
        } else {
            Err(Refusal::Gone)
        }
    }

    /// Send `signal` to every remembered member (descendants recorded before a
    /// graceful shutdown request, and every process already proven). Returns
    /// how many were signalled.
    pub fn signal_members(&mut self, signal: libc::c_int) -> usize {
        self.signal_members_where(signal, |_| true)
    }

    /// Recheck an eligibility predicate immediately before each guarded signal.
    pub fn signal_members_where(
        &mut self,
        signal: libc::c_int,
        mut include: impl FnMut(&Entry) -> bool,
    ) -> usize {
        self.signal_members_matching(signal, |_, entry| include(entry), |_, _| {})
    }

    /// How many members are remembered. Members are only ever added (until
    /// the guard is armed again), so this is also the index the next one
    /// will have: see [`Guard::signal_members_matching`].
    pub fn member_count(&self) -> usize {
        self.members.len()
    }

    /// The remembered members' identities (PID, start time), in the order
    /// they were proven.
    pub fn members(&self) -> &[(i32, u64)] {
        &self.members
    }

    /// Send `signal` to each remembered member `include` takes, given its
    /// index (members are numbered in the order they were proven; see
    /// [`Guard::member_count`]) and its entry as it reads now — a member that
    /// has exited is skipped. Calls `sent` with the index and PID of each
    /// member signalled. Returns how many were.
    pub fn signal_members_matching(
        &mut self,
        signal: libc::c_int,
        include: impl FnMut(usize, &Entry) -> bool,
        sent: impl FnMut(usize, i32),
    ) -> usize {
        self.signal_members_marked(signal, false, include, sent)
    }

    /// [`Guard::signal_members_matching`]; with `tree`, each signal is marked
    /// as part of a stop sent to every member ([`Guard::send_to_tree`]).
    pub fn signal_members_marked(
        &mut self,
        signal: libc::c_int,
        tree: bool,
        mut include: impl FnMut(usize, &Entry) -> bool,
        mut sent: impl FnMut(usize, i32),
    ) -> usize {
        let mut signalled = 0usize;
        for index in 0..self.members.len() {
            let Some((pid, start)) = self.members.get(index).copied() else {
                break;
            };
            let Some(entry) = Entry::current(pid, start) else {
                continue;
            };
            if !include(index, &entry) {
                continue;
            }
            let delivered = if tree {
                self.send_to_tree(&entry, signal)
            } else {
                self.send(&entry, signal)
            };
            if delivered.is_ok() {
                signalled = signalled.saturating_add(1);
                sent(index, pid);
            }
        }
        signalled
    }

    /// Remembered identities not proven exited (including unreadable members).
    pub fn survivors(&self) -> Vec<i32> {
        self.members
            .iter()
            .filter_map(|&(pid, start)| (!probe(pid).exited(pid, start)).then_some(pid))
            .collect()
    }

    /// Signal the process group led by `leader` — only the group of the
    /// caller's own unreaped child that is the anchor or descends from it.
    pub fn signal_group(&self, leader: i32, signal: libc::c_int) -> Result<(), Refusal> {
        if leader <= 1 {
            return Err(Refusal::Reserved);
        }
        if !self.armed() {
            return Err(Refusal::Unarmed);
        }
        // SAFETY: plain syscalls.
        let (me, own_group, parent) = unsafe { (libc::getpid(), libc::getpgrp(), libc::getppid()) };
        if leader == me || leader == own_group {
            return Err(Refusal::Caller);
        }
        if leader == parent || self.is_excluded(leader) || self.is_excluded_group(leader) {
            return Err(Refusal::Ancestor);
        }
        // SAFETY: siginfo_t is plain data; waitid with WNOWAIT changes nothing.
        // It succeeds only for this process's own child that it has not
        // reaped, whose PID (and so PGID) therefore cannot be recycled.
        let own_child = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(
                libc::P_PID,
                leader as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) == 0
        };
        if !own_child {
            return Err(Refusal::ForeignGroup);
        }
        if leader != self.anchor && !read_stat(leader).is_some_and(|stat| self.descends(stat)) {
            return Err(Refusal::NotDescendant);
        }
        // SAFETY: plain syscall on the reserved group checked above.
        if unsafe { libc::kill(-leader, signal) } == 0 {
            Ok(())
        } else {
            Err(Refusal::Gone)
        }
    }

    /// Send `signal` to `pid` if it is a live child of the calling process
    /// *and* the caller is the anchor (so its children are, by the kernel's
    /// own record, descendants of the anchor) — whether or not `/proc` shows
    /// it (see the module docs). The process is pinned with a `pidfd` first;
    /// the kernel then confirms that the pinned process is the caller's own
    /// child that has not exited (`waitid(P_PIDFD, …, WNOWAIT)`, Linux 5.4+;
    /// before that `waitid(P_PID, …)`: a live process holds its PID, so a
    /// pinned process that is still alive when the PID names the caller's
    /// child is that child), and the signal goes through the `pidfd`.
    /// Kernels without `pidfd_open` (before 5.3): the same check, then a
    /// plain `kill` — the caller's own unreaped child cannot be recycled, and
    /// only the caller reaps it.
    #[cfg(target_os = "linux")]
    pub fn signal_child(&self, pid: i32, signal: libc::c_int) -> Result<(), Refusal> {
        if pid <= 1 {
            return Err(Refusal::Reserved);
        }
        if !self.armed() {
            return Err(Refusal::Unarmed);
        }
        // SAFETY: plain syscalls.
        let (me, parent) = unsafe { (libc::getpid(), libc::getppid()) };
        if pid == me {
            return Err(Refusal::Caller);
        }
        if pid == parent || self.is_excluded(pid) {
            return Err(Refusal::Ancestor);
        }
        if self.anchor != me {
            // Only the anchor's own children are proven by being children.
            return Err(Refusal::NotDescendant);
        }
        // SAFETY: raw syscalls with valid arguments; the pidfd is owned here.
        unsafe {
            let pidfd = libc::syscall(libc::SYS_pidfd_open, pid, 0);
            if pidfd < 0 {
                if *libc::__errno_location() != libc::ENOSYS {
                    return Err(Refusal::Gone);
                }
                if child_state(libc::P_PID, pid as libc::id_t) != ChildState::Live {
                    return Err(Refusal::NotDescendant);
                }
                return if libc::kill(pid, signal) == 0 {
                    Ok(())
                } else {
                    Err(Refusal::Gone)
                };
            }
            let pidfd = libc::c_int::try_from(pidfd).unwrap_or(-1);
            let state = match child_state(libc::P_PIDFD, pidfd as libc::id_t) {
                ChildState::Unsupported => child_state(libc::P_PID, pid as libc::id_t),
                state => state,
            };
            let sent = match state {
                ChildState::Live => Ok(()),
                ChildState::Exited => Err(Refusal::Gone),
                ChildState::NotChild | ChildState::Unsupported => Err(Refusal::NotDescendant),
            }
            .and_then(|()| {
                if libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    pidfd,
                    signal,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                ) == 0
                {
                    Ok(())
                } else {
                    Err(Refusal::Gone)
                }
            });
            libc::close(pidfd);
            sent
        }
    }
}

/// The `si_value` of a signal sent with [`Guard::send_to_tree`] (its
/// `si_code` is `SI_QUEUE`): "AHTR". A process that forwards the termination
/// signals it receives to its child — `sandbox-core`'s launcher — does not
/// forward one so marked, because whoever sent it sends the same signal to
/// every process of the tree, that child included. Linux only: Darwin has no
/// queued signals.
///
/// The mark is **advisory**. `rt_sigqueueinfo(2)` lets any process allowed to
/// signal the receiver choose `si_value`, and `si_pid`/`si_uid` too, so a
/// same-user process can send a marked signal to suppress one forward. That
/// grants it nothing it lacks: it could signal or ignore the child directly,
/// and a stop's `SIGKILL` escalation does not depend on the mark.
pub const TREE_SIGNAL: usize = 0x4148_5452;

/// The environment variable through which the command supervisor
/// (`crate::command_supervisor`) tells the command it runs its own pid, on
/// macOS. Darwin has no queued signals, so the supervisor's stop of the tree
/// cannot carry [`TREE_SIGNAL`]; it is a plain `kill(2)` instead, whose
/// `si_pid` the kernel fills in. Every signal the supervisor sends its tree is
/// one of a stop sent to every member individually, so a forwarding launcher
/// in the tree reads a `kill(2)` from this pid as tree-wide
/// ([`tree_signal_sender`]).
///
/// Like the mark, it is advisory: a process that can set a launcher's
/// environment could only make it skip a forward from one pid, which grants
/// nothing it lacks (it could signal or ignore the command directly).
pub const TREE_SIGNAL_SENDER_ENV: &str = "AH_TREE_SIGNAL_SENDER";

/// The pid [`TREE_SIGNAL_SENDER_ENV`] names: the command supervisor this
/// process runs under, whose every signal is tree-wide. `None` when it is
/// unset or not a pid above 1. Read it once, before signals are handled (a
/// signal handler cannot read the environment).
#[must_use]
pub fn tree_signal_sender() -> Option<libc::pid_t> {
    parse_tree_signal_sender(std::env::var_os(TREE_SIGNAL_SENDER_ENV)?.to_str()?)
}

/// [`tree_signal_sender`] of a value.
fn parse_tree_signal_sender(value: &str) -> Option<libc::pid_t> {
    value.trim().parse::<libc::pid_t>().ok().filter(|pid| *pid > 1)
}

/// Whether a *forwarding launcher* — a process that waits for the command it
/// started and passes the termination signals it receives (`SIGHUP`,
/// `SIGINT`, `SIGTERM`) on to it — must **not** pass this one on, because the
/// command received it itself, so that a second copy would turn one request
/// into two (one Ctrl-C into two, enough for an interactive agent to exit; a
/// `SIGTERM` into a second one that cuts its clean-up short).
///
/// The signal is `signal`, with the `si_code` and (for `SI_QUEUE`) the
/// `si_value` of its `siginfo_t`; the command is in process group
/// `command_group` (`-1` once gone), the launcher in `own_group`, leading its
/// session when `session_leader`. Pure and async-signal-safe, so a signal
/// handler can call it. Two cases can be told apart:
///
/// - a signal the **kernel** generated (`SI_KERNEL`: Ctrl-C, Ctrl-\) went to
///   the terminal's foreground process group, which the launcher is in (it
///   received it): the command received it too unless it has left the
///   launcher's process group. A terminal **hangup** is the exception: the
///   kernel sends its `SIGHUP` to the session leader alone
///   (`tty_signal_session_leader`), so a launcher that leads its session
///   always passes it on;
/// - a signal marked as one of a stop sent to **every process of a tree**
///   individually (`SI_QUEUE` with the value [`TREE_SIGNAL`]: the command
///   supervisor's retirement, or a launcher's stop of what a session left
///   behind) reached the command from its sender as well.
///
/// One sent with `kill(2)` (`SI_USER`) is passed on: it may have been
/// addressed to the launcher's process group, but the kernel records nothing
/// that tells that apart from one addressed to its PID. See
/// <https://man7.org/linux/man-pages/man2/sigaction.2.html> ("The siginfo_t
/// argument to a SA_SIGINFO handler") and
/// <https://man7.org/linux/man-pages/man2/rt_sigqueueinfo.2.html>.
#[cfg(target_os = "linux")]
#[must_use]
pub fn command_received_forwarded_signal(
    signal: libc::c_int,
    si_code: libc::c_int,
    si_value: usize,
    command_group: libc::pid_t,
    own_group: libc::pid_t,
    session_leader: bool,
) -> bool {
    match si_code {
        libc::SI_KERNEL if signal == libc::SIGHUP && session_leader => false,
        libc::SI_KERNEL => command_group == own_group,
        libc::SI_QUEUE => si_value == TREE_SIGNAL,
        _ => false,
    }
}

/// [`command_received_forwarded_signal`] on Darwin, which reports no origin
/// for any of these signals: a `kill(2)`, the terminal's Ctrl-C and its
/// hangup all arrive with `si_code` 0 and `si_pid` set (to the sender, or to
/// the process that wrote the `^C` or closed the terminal; measured on
/// Darwin 25.5, `specs/CLI/server.md` § Signals and exit status).
/// So the rule reads what it can:
///
/// - a signal from `tree_sender` (the command supervisor the launcher runs
///   under, [`tree_signal_sender`]; 0 for none) is one of a stop sent to
///   every process of the tree, the command included;
/// - a `SIGINT` is read as the terminal's Ctrl-C, which reached the command
///   when it shares the launcher's process group (the terminal sends it to
///   the whole foreground group), as it almost always is;
/// - a `SIGTERM` or `SIGHUP` is read as sent to the launcher alone: a stop
///   addressed to its PID, or a hangup, which Darwin sends to the session
///   leader.
///
/// Pure and async-signal-safe.
#[cfg(unix)]
#[must_use]
pub fn darwin_command_received_forwarded_signal(
    signal: libc::c_int,
    sender: libc::pid_t,
    tree_sender: libc::pid_t,
    command_group: libc::pid_t,
    own_group: libc::pid_t,
) -> bool {
    if tree_sender > 0 && sender == tree_sender {
        return true;
    }
    signal == libc::SIGINT && command_group == own_group
}

/// A `siginfo_t` as a queued signal's sender fills it in
/// (`rt_sigqueueinfo(2)`): the common header, then `_rt`'s `si_pid`,
/// `si_uid` and `si_value` (8-byte aligned on 64-bit targets).
#[cfg(target_os = "linux")]
#[repr(C)]
struct TreeSiginfo {
    signo: libc::c_int,
    errno: libc::c_int,
    code: libc::c_int,
    #[cfg(target_pointer_width = "64")]
    pad: libc::c_int,
    pid: libc::pid_t,
    uid: libc::uid_t,
    value: *mut libc::c_void,
    rest: [u8; TREE_SIGINFO_REST],
}

#[cfg(target_os = "linux")]
const TREE_SIGINFO_REST: usize = std::mem::size_of::<libc::siginfo_t>()
    - 5 * std::mem::size_of::<libc::c_int>()
    - std::mem::size_of::<*mut libc::c_void>()
    - if cfg!(target_pointer_width = "64") {
        4
    } else {
        0
    };

#[cfg(target_os = "linux")]
const _: () = assert!(std::mem::size_of::<TreeSiginfo>() == std::mem::size_of::<libc::siginfo_t>());

/// What `waitid` says about the process `id` names (`P_PID`: a PID;
/// `P_PIDFD`: a pidfd) as a child of the calling process.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildState {
    /// The caller's own child, still running.
    Live,
    /// The caller's own child, exited (a zombie until the caller reaps it).
    Exited,
    /// Not the caller's child (or no such process).
    NotChild,
    /// This kernel cannot tell: it does not know `P_PIDFD` (before 5.4).
    Unsupported,
}

/// See [`ChildState`]. Changes nothing: `WNOWAIT` leaves an exited child
/// unreaped, `WNOHANG` never blocks.
#[cfg(target_os = "linux")]
fn child_state(kind: libc::idtype_t, id: libc::id_t) -> ChildState {
    // SAFETY: siginfo_t is plain data, filled by the kernel.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        if libc::waitid(
            kind,
            id,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) != 0
        {
            return if kind == libc::P_PIDFD && errno() == libc::EINVAL {
                ChildState::Unsupported
            } else {
                ChildState::NotChild
            };
        }
        if info.si_pid() == 0 {
            ChildState::Live
        } else {
            ChildState::Exited
        }
    }
}

/// The walk's buffers: they start at a given capacity and grow (fallibly)
/// as far as the process table needs (see the module docs).
pub struct Walker {
    entries: Vec<Entry>,
    signalled: Vec<Entry>,
    #[cfg(target_os = "macos")]
    pids: Vec<libc::c_int>,
    /// The most processes either buffer may hold (`usize::MAX`; tests lower
    /// it to stand for a host with more processes than memory allows).
    limit: usize,
    /// Where the next sweep step for the anchor's children starts (0: just
    /// above the caller's own PID; see [`Walker::kill_children`]).
    #[cfg(target_os = "linux")]
    sweep_next: i32,
    /// The children [`Walker::remember_tree`] read from one member's
    /// `children` files (Linux) or `proc_listchildpids` (macOS), before they
    /// are admitted (reused, fallibly grown).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    listed_children: Vec<i32>,
}

impl Walker {
    /// Buffers with room for `capacity` processes before they grow.
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_limit(capacity, usize::MAX)
    }

    /// [`Walker::with_capacity`] that never holds more than `limit`
    /// processes (tests: a process table that outgrows the memory available).
    pub fn with_limit(capacity: usize, limit: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity.min(limit)),
            signalled: Vec::with_capacity(capacity.min(limit)),
            #[cfg(target_os = "macos")]
            pids: vec![0; capacity.min(limit).max(1)],
            limit,
            #[cfg(target_os = "linux")]
            sweep_next: 0,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            listed_children: Vec::new(),
        }
    }

    /// Stop every live descendant of the guard's anchor (pass by pass, so none
    /// can fork past the walk), then kill each of them. Returns how many were
    /// killed. A walk that cannot see or hold everything (a partial listing,
    /// a buffer that cannot grow) kills what it can; whether anything is left
    /// is for [`Walker::verify_dead`] to prove.
    pub fn kill_tree(&mut self, guard: &mut Guard) -> usize {
        self.kill_tree_where(guard, |_| true, |_| {})
    }

    /// Stop and kill only eligible descendants, using the same guarded,
    /// bounded-pass walk as [`Self::kill_tree`], calling `killed` with each
    /// PID killed. Rechecks eligibility at every signal. The predicate must
    /// be nonblocking and stable during retirement.
    pub fn kill_tree_where(
        &mut self,
        guard: &mut Guard,
        mut include: impl FnMut(&Entry) -> bool,
        mut killed_pid: impl FnMut(i32),
    ) -> usize {
        self.signalled.clear();
        if !guard.armed() {
            return 0;
        }
        for _ in 0..MAX_PASSES {
            if self.list() == Listing::Unavailable {
                break;
            }
            self.mark_descendants(guard.anchor());
            if self.signal_marked_where(guard, libc::SIGSTOP, &mut include) == 0 {
                break;
            }
        }
        let mut killed = 0usize;
        for index in 0..self.signalled.len() {
            let Some(entry) = self.signalled.get(index).copied() else {
                break;
            };
            if include(&entry) && guard.send(&entry, libc::SIGKILL).is_ok() {
                killed = killed.saturating_add(1);
                killed_pid(entry.pid);
            }
        }
        killed
    }

    /// Send `signal` to every marked, live entry not signalled yet in this
    /// walk, through the guard; record the ones it reached. Returns how many.
    /// An entry is signalled only once there is room to record it, so nothing
    /// is stopped that this walk would not kill.
    #[cfg(test)]
    fn signal_marked(&mut self, guard: &mut Guard, signal: libc::c_int) -> usize {
        self.signal_marked_where(guard, signal, &mut |_| true)
    }

    fn signal_marked_where(
        &mut self,
        guard: &mut Guard,
        signal: libc::c_int,
        include: &mut impl FnMut(&Entry) -> bool,
    ) -> usize {
        let mut reached = 0usize;
        for index in 0..self.entries.len() {
            let Some(entry) = self.entries.get(index).copied() else {
                break;
            };
            if !entry.marked || entry.zombie || self.was_signalled(&entry) || !include(&entry) {
                continue;
            }
            if !room_for_one(&mut self.signalled, self.limit) {
                break;
            }
            if guard.send(&entry, signal).is_ok() {
                self.signalled.push(entry);
                reached = reached.saturating_add(1);
            }
        }
        reached
    }

    /// Prove and remember every live descendant of the guard's anchor (before
    /// the root is asked to exit, which orphans them). Returns how many are
    /// remembered. A listing that is not complete marks the guard's set
    /// incomplete (see [`Guard::members_complete`]).
    pub fn remember(&mut self, guard: &mut Guard) -> usize {
        self.remember_where(guard, |_| true)
    }

    /// Remember only descendants accepted by `include`. The predicate is an
    /// additional restriction, never a substitute for the identity and ancestry
    /// checks. It may inspect `/proc/<pid>/ns/mnt` for a branch namespace.
    pub fn remember_where(
        &mut self,
        guard: &mut Guard,
        mut include: impl FnMut(&Entry) -> bool,
    ) -> usize {
        if !guard.armed() {
            return 0;
        }
        match self.list() {
            Listing::Unavailable => {
                guard.members_lost = true;
                return 0;
            }
            Listing::Partial => guard.members_lost = true,
            Listing::Complete => {}
        }
        self.mark_descendants(guard.anchor());
        let mut remembered = 0usize;
        for index in 0..self.entries.len() {
            let Some(entry) = self.entries.get(index).copied() else {
                break;
            };
            if entry.marked && !entry.zombie && include(&entry) && guard.admit(&entry).is_ok() {
                remembered = remembered.saturating_add(1);
            }
        }
        remembered
    }

    /// [`Walker::remember`] without listing the process table: prove and
    /// remember every live descendant of the guard's anchor by descending its
    /// `/proc/<pid>/task/<tid>/children` files (Linux) or by asking the kernel
    /// for each member's children (`proc_listchildpids`, macOS; see the module
    /// docs, "Observing a tree without listing the table"). Costs the size of
    /// the tree, not of the host.
    ///
    /// On macOS that difference is what keeps the command supervisor
    /// responsive: a table walk reads every process on the host (one or two
    /// kernel calls each), and on a loaded host (load average above 100 on
    /// m3, 2026-11-19) one walk was measured taking up to 13.6 s, during
    /// which the supervisor read no stop request.
    ///
    /// Each child found is admitted exactly as a listed one is
    /// ([`Guard::admit`]: identity read now, parent links re-read up to the
    /// still-identical anchor), and only an admitted child is descended into,
    /// so the set proven is the one a complete listing would prove. A child
    /// whose state cannot be read (`hidepid`, an LSM) or that cannot be
    /// remembered marks the set incomplete, as a partial listing does.
    ///
    /// The children files are a live list read without a snapshot (proc(5):
    /// a child forked during the read may be missed). That is the right trade
    /// for an observer that only ever adds to what it knows and runs again;
    /// the paths that signal keep the table walk.
    ///
    /// Returns how many members were proven, or `None` when this kernel has
    /// no children files (`CONFIG_PROC_CHILDREN` unset; see
    /// [`children_files_available`]): the caller falls back to
    /// [`Walker::remember`]. Linux and macOS (where it is never `None`); no
    /// listing is made, so [`process_table_listings`] does not move.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn remember_tree(&mut self, guard: &mut Guard) -> Option<usize> {
        if !guard.armed() {
            return Some(0);
        }
        #[cfg(target_os = "linux")]
        if proc_restricted() {
            // What a listing of a restricted `/proc` reports as partial.
            guard.members_lost = true;
        }
        let anchor = guard.anchor();
        let mut remembered = 0usize;
        // The processes whose children are still to be listed: the anchor,
        // then every member admitted below it. `self.entries` is the walk's
        // scratch buffer; this call leaves it holding the tree it proved.
        self.entries.clear();
        #[cfg(target_os = "linux")]
        if !children_files_available() {
            return None;
        }
        let mut next = 0usize;
        let mut parent = anchor;
        loop {
            let mut listed = std::mem::take(&mut self.listed_children);
            listed.clear();
            let limit = self.limit;
            let mut overflow = false;
            let readable = for_each_listed_child_of(parent, &mut |pid| {
                if room_for_one(&mut listed, limit) {
                    listed.push(pid);
                } else {
                    overflow = true;
                }
            });
            // A process that exited meanwhile (its children went with it, to
            // a reaper) is the ordinary failure. Anything else — the process
            // is still there or its state cannot be read (a shortage of
            // descriptors or memory) — leaves its subtree unproven, which
            // is what a partial listing reports too.
            if overflow
                || (!readable
                    && !matches!(
                        probe(parent),
                        Probe::Gone | Probe::Live(Stat { zombie: true, .. })
                    ))
            {
                guard.members_lost = true;
            }
            for pid in listed.iter().copied() {
                if pid <= 1 || pid == anchor || self.entries.iter().any(|entry| entry.pid == pid) {
                    continue;
                }
                let stat = match probe(pid) {
                    Probe::Live(stat) => stat,
                    Probe::Gone => continue,
                    Probe::Hidden | Probe::Unknown => {
                        guard.members_lost = true;
                        continue;
                    }
                };
                // A zombie has exited; its children were reparented when it
                // did, so there is nothing below it either.
                if stat.zombie {
                    continue;
                }
                let entry = Entry {
                    pid,
                    ppid: stat.ppid,
                    start: stat.start,
                    zombie: false,
                    marked: true,
                };
                if guard.admit(&entry).is_err() {
                    continue;
                }
                if !room_for_one(&mut self.entries, self.limit) {
                    // Proven, but its subtree cannot be followed.
                    guard.members_lost = true;
                    continue;
                }
                self.entries.push(entry);
                remembered = remembered.saturating_add(1);
            }
            self.listed_children = listed;
            let Some(entry) = self.entries.get(next) else {
                break;
            };
            parent = entry.pid;
            next = next.saturating_add(1);
        }
        self.entries.sort_unstable_by_key(|entry| entry.pid);
        Some(remembered)
    }

    /// How a fresh listing of the process table went (the namespace tests
    /// compare a plain and a `hidepid` `/proc`).
    pub fn listing(&mut self) -> Listing {
        self.list()
    }

    /// The live descendants of `root` right now (a fresh allocation: not for
    /// the reaper's allocation-bounded paths), in PID order. A process whose
    /// main thread has exited while another thread runs is live (see
    /// [`living_task`]); the children of an exited, unreaped process are
    /// still descendants.
    pub fn descendants(&mut self, root: i32) -> Vec<Entry> {
        if self.list() == Listing::Unavailable {
            return Vec::new();
        }
        self.mark_descendants(root);
        self.entries
            .iter()
            .filter(|entry| entry.marked && !entry.zombie)
            .copied()
            .collect()
    }

    /// Whether every process the last [`Walker::kill_tree`] signalled is
    /// known to have exited (gone, a zombie, or its PID names another process
    /// now). Unknown state counts as alive.
    pub fn signalled_have_exited(&self) -> bool {
        self.signalled
            .iter()
            .all(|entry| probe(entry.pid).exited(entry.pid, entry.start))
    }

    /// Whether the guard's tree is proven dead right now: the guard is armed
    /// and remembers every member it proved, a *complete* listing shows no
    /// live (non-zombie) descendant of its anchor, and every remembered
    /// member has exited. Anything that cannot be seen — a partial listing,
    /// unreadable process state, a lost member — means "not proven". A
    /// complete listing holds no [`Probe::Hidden`] process, on macOS as on
    /// Linux (see the module docs).
    pub fn verify_dead(&mut self, guard: &Guard) -> bool {
        if !guard.armed() || !guard.members_complete() || self.list() != Listing::Complete {
            return false;
        }
        self.mark_descendants(guard.anchor());
        let live = self.entries.iter().any(|entry| entry.marked && !entry.zombie);
        !live && guard.members_have_exited()
    }

    /// Send `signal` to every live child of the calling process when the
    /// guard's anchor is the caller (a child subreaper: see the module docs),
    /// through [`Guard::signal_child`] — including children `/proc` does not
    /// show. Children come from `/proc/self/task/*/children`; on a kernel
    /// without that file, one [`SWEEP_CHUNK`] of the PID space is checked per
    /// call (`waitid(P_PID, …, WNOWAIT)`, which succeeds only for the caller's
    /// own child), starting just above the caller's PID and wrapping at
    /// `pid_max`, so repeated calls cover the whole space. Returns how many
    /// were signalled.
    #[cfg(target_os = "linux")]
    pub fn kill_children(&mut self, guard: &Guard, signal: libc::c_int) -> usize {
        if !guard.armed() {
            return 0;
        }
        let mut signalled = 0usize;
        let listed = for_each_listed_child(&mut |pid| {
            if guard.signal_child(pid, signal).is_ok() {
                signalled = signalled.saturating_add(1);
            }
        });
        if listed {
            return signalled;
        }
        signalled.saturating_add(self.sweep_children(guard, signal))
    }

    /// One [`SWEEP_CHUNK`] step of [`Walker::kill_children`]'s fallback: check
    /// the next PIDs for live children of the caller (`waitid(P_PID, …,
    /// WNOWAIT)`) and signal each through [`Guard::signal_child`]. The first
    /// step starts just above the caller's PID (where its children usually
    /// are); the sweep wraps at `pid_max` to 2, so repeated calls cover the
    /// whole PID space. Returns how many were signalled.
    #[cfg(target_os = "linux")]
    pub fn sweep_children(&mut self, guard: &Guard, signal: libc::c_int) -> usize {
        let mut signalled = 0usize;
        let max = pid_max();
        // SAFETY: plain syscall.
        let me = unsafe { libc::getpid() };
        if self.sweep_next == 0 {
            self.sweep_next = me.saturating_add(1);
        }
        if self.sweep_next < 2 || self.sweep_next >= max {
            self.sweep_next = 2;
        }
        let start = self.sweep_next;
        let end = start.saturating_add(SWEEP_CHUNK).min(max);
        for pid in start..end {
            if child_state(libc::P_PID, pid as libc::id_t) == ChildState::Live
                && guard.signal_child(pid, signal).is_ok()
            {
                signalled = signalled.saturating_add(1);
            }
        }
        self.sweep_next = if end >= max { 2 } else { end };
        signalled
    }

    fn was_signalled(&self, entry: &Entry) -> bool {
        self.signalled
            .iter()
            .any(|signalled| signalled.pid == entry.pid && signalled.start == entry.start)
    }

    /// Mark every listed process whose parent chain reaches `root`.
    fn mark_descendants(&mut self, root: i32) {
        for entry in &mut self.entries {
            entry.marked = false;
        }
        // Each round marks at least one more process or stops; a chain is at
        // most `len` long.
        for _ in 0..=self.entries.len() {
            let mut changed = false;
            for index in 0..self.entries.len() {
                let Some(entry) = self.entries.get(index).copied() else {
                    break;
                };
                if entry.marked || entry.pid == root {
                    continue;
                }
                let parent_marked = entry.ppid == root
                    || self
                        .entries
                        .binary_search_by_key(&entry.ppid, |candidate| candidate.pid)
                        .ok()
                        .and_then(|parent| self.entries.get(parent))
                        .is_some_and(|parent| parent.marked);
                if parent_marked {
                    if let Some(entry) = self.entries.get_mut(index) {
                        entry.marked = true;
                    }
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// Add one listed process (if there is room; otherwise the listing is
    /// partial). Returns whether it was added.
    fn push_listed(&mut self, pid: i32, probed: Probe) -> bool {
        match probed {
            Probe::Live(stat) if room_for_one(&mut self.entries, self.limit) => {
                self.entries.push(Entry {
                    pid,
                    ppid: stat.ppid,
                    start: stat.start,
                    zombie: stat.zombie,
                    marked: false,
                });
                true
            }
            // Exited since it was listed: it is not part of the table.
            Probe::Gone => true,
            // It exists and may be a tree member (Linux: `hidepid`, an LSM;
            // macOS: a MAC policy refused both reads): partial, everywhere.
            // A process orphaned by the kill leaves the anchor's subtree
            // (macOS has no subreaper), so nothing else could vouch for it.
            Probe::Hidden | Probe::Live(_) | Probe::Unknown => false,
        }
    }

    /// Snapshot the process table into `entries`, sorted by PID.
    /// Partial whenever `/proc` is restricted ([`proc_restricted`]).
    #[cfg(target_os = "linux")]
    fn list(&mut self) -> Listing {
        self.entries.clear();
        TABLE_LISTINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let restricted = proc_restricted();
        // SAFETY: NUL-terminated literal path; plain syscalls on an owned fd.
        let fd = unsafe {
            libc::open(
                c"/proc".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Listing::Unavailable;
        }
        let mut complete = true;
        let mut buffer = [0u8; 4096];
        loop {
            // SAFETY: the buffer is valid for its length.
            let read = unsafe {
                libc::syscall(libc::SYS_getdents64, fd, buffer.as_mut_ptr(), buffer.len())
            };
            if read < 0 {
                // The rest of the table cannot be read.
                complete = false;
                break;
            }
            if read == 0 {
                break;
            }
            let read = usize::try_from(read).unwrap_or(0).min(buffer.len());
            // linux_dirent64: d_ino u64, d_off i64, d_reclen u16, d_type u8,
            // then the NUL-terminated name at offset 19.
            let mut offset = 0usize;
            while offset.saturating_add(19) < read {
                let reclen = match (buffer.get(offset + 16), buffer.get(offset + 17)) {
                    (Some(low), Some(high)) => usize::from(u16::from_ne_bytes([*low, *high])),
                    _ => break,
                };
                if reclen == 0 {
                    break;
                }
                let end = offset.saturating_add(reclen).min(read);
                if let Some(name) = buffer.get(offset + 19..end) {
                    if let Some(pid) = parse_pid(name) {
                        if !self.push_listed(pid, probe(pid)) {
                            complete = false;
                        }
                    }
                }
                offset = offset.saturating_add(reclen);
            }
        }
        // SAFETY: owned fd.
        unsafe { libc::close(fd) };
        // In place (a `core` algorithm).
        self.entries.sort_unstable_by_key(|entry| entry.pid);
        if complete && !restricted {
            Listing::Complete
        } else {
            Listing::Partial
        }
    }

    /// Snapshot the process table into `entries`, sorted by PID.
    /// `proc_listallpids` fills at most the buffer it is given and cannot say
    /// whether more would have fitted, so a full buffer is doubled and the
    /// call repeated, up to [`MAX_LIST_GROWTHS`] times (a table that keeps
    /// outgrowing it, a buffer that cannot grow, or a `limit` reached makes
    /// the listing partial).
    #[cfg(target_os = "macos")]
    fn list(&mut self) -> Listing {
        self.entries.clear();
        TABLE_LISTINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut complete = false;
        let mut count = 0usize;
        for _ in 0..MAX_LIST_GROWTHS {
            let bytes = libc::c_int::try_from(self.pids.len().saturating_mul(4))
                .unwrap_or(libc::c_int::MAX);
            // SAFETY: the buffer is valid for `bytes`.
            let listed = unsafe { libc::proc_listallpids(self.pids.as_mut_ptr().cast(), bytes) };
            if listed <= 0 {
                return Listing::Unavailable;
            }
            count = usize::try_from(listed).unwrap_or(0).min(self.pids.len());
            if count < self.pids.len() {
                complete = true;
                break;
            }
            // Possibly cut off: grow and list again.
            let want = self.pids.len().saturating_mul(2).min(self.limit.max(1));
            let more = want.saturating_sub(self.pids.len());
            if more == 0 || self.pids.try_reserve(more).is_err() {
                break;
            }
            self.pids.resize(want, 0);
        }
        for index in 0..count {
            let Some(pid) = self.pids.get(index).copied() else {
                break;
            };
            if pid <= 0 {
                continue;
            }
            if !self.push_listed(pid, probe(pid)) {
                complete = false;
            }
        }
        self.entries.sort_unstable_by_key(|entry| entry.pid);
        if complete {
            Listing::Complete
        } else {
            Listing::Partial
        }
    }
}

/// The parent, start time and zombie state of one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub ppid: i32,
    pub start: u64,
    pub zombie: bool,
}

/// The start time of `pid` (an identity component), if it exists.
pub fn start_time(pid: i32) -> Option<u64> {
    read_stat(pid).map(|stat| stat.start)
}

/// What [`proc_check`] found. (macOS has no PID namespaces and no `/proc`:
/// there it is always [`ProcCheck::Own`].)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum ProcCheck {
    /// `/proc` describes this process's PID namespace.
    Own,
    /// It does not: it belongs to another PID namespace, or there is no
    /// `/proc/self` at all (no `/proc`, or one of an unrelated namespace). A
    /// property of how the owner was started; retrying cannot change it.
    Foreign,
    /// `/proc/self/status` exists but could not be read (`errno`: a passing
    /// shortage of descriptors or memory, most likely), so nothing was
    /// decided; a later check may succeed.
    Unreadable(i32),
}

/// Whether `/proc` describes this process's own PID namespace (see
/// [`proc_check`]).
pub fn proc_is_own() -> bool {
    proc_check() == ProcCheck::Own
}

/// Whether `/proc` describes this process's own PID namespace: its
/// `/proc/self/status` lists exactly one namespace PID (`NSpid`, Linux 4.1+;
/// the leftmost entry is the PID in the namespace of whoever mounted `/proc`,
/// followed by one per nested namespace down to the caller's) and that PID is
/// `getpid()`. A `/proc` of an ancestor namespace lists two or more; one of
/// an unrelated or descendant namespace has no `/proc/self` at all. Kernels
/// without `NSpid` fall back to `/proc/self` naming `getpid()`. A status file
/// that exists but cannot be read is [`ProcCheck::Unreadable`], never taken
/// for a foreign `/proc`.
#[cfg(target_os = "linux")]
pub fn proc_check() -> ProcCheck {
    // SAFETY: plain syscall.
    let me = unsafe { libc::getpid() };
    let mut status = [0u8; 8192];
    let unreadable = |error: i32| match error {
        // No `/proc/self`: not this process's `/proc` (or none at all).
        libc::ENOENT | libc::ENOTDIR => ProcCheck::Foreign,
        error => ProcCheck::Unreadable(error),
    };
    // SAFETY: NUL-terminated literal path; valid buffer; owned fd.
    let read = unsafe {
        let fd = libc::open(
            c"/proc/self/status".as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        );
        if fd < 0 {
            return unreadable(errno());
        }
        let read = libc::read(fd, status.as_mut_ptr().cast(), status.len());
        let error = errno();
        libc::close(fd);
        if read < 0 {
            return ProcCheck::Unreadable(error);
        }
        read
    };
    let Some(status) = usize::try_from(read).ok().and_then(|read| status.get(..read)) else {
        return ProcCheck::Foreign;
    };
    let mut link = [0u8; 32];
    // SAFETY: NUL-terminated literal path; valid buffer.
    let linked =
        unsafe { libc::readlink(c"/proc/self".as_ptr(), link.as_mut_ptr().cast(), link.len()) };
    if linked < 0 && !matches!(errno(), libc::ENOENT | libc::ENOTDIR | libc::EINVAL) {
        return ProcCheck::Unreadable(errno());
    }
    let link = usize::try_from(linked).ok().and_then(|linked| link.get(..linked));
    if own_namespace(status, link, me) {
        ProcCheck::Own
    } else {
        ProcCheck::Foreign
    }
}

/// macOS has no PID namespaces: the process table is always the caller's.
#[cfg(target_os = "macos")]
pub fn proc_check() -> ProcCheck {
    ProcCheck::Own
}

/// The calling thread's `errno`.
fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// The decision of [`proc_is_own`] from the contents of `/proc/self/status`,
/// the target of the `/proc/self` link and `getpid()`.
#[cfg(target_os = "linux")]
pub(crate) fn own_namespace(status: &[u8], link: Option<&[u8]>, me: i32) -> bool {
    if link.and_then(parse_pid) != Some(me) {
        return false;
    }
    let Some(nspid) = status
        .split(|byte| *byte == b'\n')
        .find_map(|line| line.strip_prefix(b"NSpid:"))
    else {
        // No `NSpid` (Linux before 4.1): `/proc/self` naming `getpid()` is
        // the remaining evidence.
        return true;
    };
    let mut pids = nspid
        .split(|byte| *byte == b' ' || *byte == b'\t')
        .filter(|token| !token.is_empty());
    pids.next().and_then(parse_pid) == Some(me) && pids.next().is_none()
}

/// Whether this process's `/proc` may hide processes from it: a `proc` mount
/// at `/proc` carries a `hidepid` option other than `0`/`off` (`proc(5)`;
/// per mount since Linux 5.8, per PID namespace before — shown in the mount
/// options either way), the mount table cannot be read, or the line of a
/// `/proc` mount is too long to judge. Reads `/proc/self/mountinfo`, which
/// `hidepid` never hides from the process itself; allocates nothing.
#[cfg(target_os = "linux")]
pub fn proc_restricted() -> bool {
    // SAFETY: NUL-terminated literal path.
    let fd = unsafe {
        libc::open(
            c"/proc/self/mountinfo".as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return true;
    }
    let mut chunk = [0u8; 4096];
    let mut line = [0u8; 1024];
    let mut length = 0usize;
    let mut truncated = false;
    let mut restricted = false;
    loop {
        // SAFETY: valid buffer; owned fd.
        let read = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
        if read < 0 {
            if errno() == libc::EINTR {
                continue;
            }
            restricted = true;
            break;
        }
        if read == 0 {
            break;
        }
        let read = usize::try_from(read).unwrap_or(0).min(chunk.len());
        for byte in chunk.get(..read).unwrap_or_default() {
            if *byte == b'\n' {
                restricted |= mount_restricts(line.get(..length).unwrap_or_default(), truncated);
                length = 0;
                truncated = false;
            } else if let Some(slot) = line.get_mut(length) {
                *slot = *byte;
                length += 1;
            } else {
                truncated = true;
            }
        }
    }
    if length > 0 {
        restricted |= mount_restricts(line.get(..length).unwrap_or_default(), truncated);
    }
    // SAFETY: owned fd.
    unsafe { libc::close(fd) };
    restricted
}

/// Whether one `/proc/self/mountinfo` line (`id parent major:minor root
/// mount-point options [optional…] - type source super-options`; only its
/// first bytes when `truncated`) is a mount at `/proc` that may hide
/// processes: a `hidepid` option other than `0`/`off` anywhere in its
/// options, a line too long to read whole, or a file system other than `proc`
/// mounted there.
#[cfg(target_os = "linux")]
pub(crate) fn mount_restricts(line: &[u8], truncated: bool) -> bool {
    let mut fields = line.split(|byte| *byte == b' ');
    if fields.nth(4) != Some(b"/proc".as_slice()) {
        return false;
    }
    if truncated {
        return true;
    }
    let mut after_separator = fields.skip_while(|field| *field != b"-");
    let _separator = after_separator.next();
    if after_separator.next() != Some(b"proc".as_slice()) {
        return true;
    }
    line.split(|byte| *byte == b' ' || *byte == b',').any(|option| {
        option
            .strip_prefix(b"hidepid=")
            .is_some_and(|value| value != b"0" && value != b"off")
    })
}

/// Call `each` with every PID listed in `/proc/self/task/<tid>/children` for
/// every thread of this process (the threads' children together are the
/// process's children). Returns `false` — the caller sweeps instead — when
/// the kernel has no such file (`CONFIG_PROC_CHILDREN` unset) or the task
/// list cannot be read.
#[cfg(target_os = "linux")]
pub(crate) fn for_each_listed_child(each: &mut dyn FnMut(i32)) -> bool {
    for_each_listed_child_of(0, each)
}

/// Append `value` in decimal to `path` at `*length` (no allocation: the
/// reaper calls this). Bytes past the buffer are dropped, which the callers
/// detect as a path that filled the buffer.
#[cfg(target_os = "linux")]
fn push_decimal(path: &mut [u8], length: &mut usize, value: u32) {
    let mut digits = [0u8; 12];
    let mut count = 0usize;
    let mut value = value;
    loop {
        if let Some(slot) = digits.get_mut(count) {
            *slot = b'0' + u8::try_from(value % 10).unwrap_or(0);
            count += 1;
        }
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for index in (0..count).rev() {
        if let (Some(slot), Some(digit)) = (path.get_mut(*length), digits.get(index)) {
            *slot = *digit;
            *length += 1;
        }
    }
}

/// Append `bytes` to `path` at `*length`; see [`push_decimal`].
#[cfg(target_os = "linux")]
fn push_bytes(path: &mut [u8], length: &mut usize, bytes: &[u8]) {
    for byte in bytes {
        if let Some(slot) = path.get_mut(*length) {
            *slot = *byte;
            *length += 1;
        }
    }
}

/// `/proc/self` (`owner` 0) or `/proc/<owner>`, then `rest`, NUL-terminated,
/// in `path`. `false` if it does not fit.
#[cfg(target_os = "linux")]
fn proc_path(path: &mut [u8; 64], owner: i32, rest: &[u8]) -> bool {
    let mut length = 0usize;
    push_bytes(path, &mut length, b"/proc/");
    if owner == 0 {
        push_bytes(path, &mut length, b"self");
    } else {
        push_decimal(path, &mut length, u32::try_from(owner).unwrap_or(0));
    }
    push_bytes(path, &mut length, rest);
    push_bytes(path, &mut length, b"\0");
    length < path.len()
}

/// Whether this kernel has `/proc/<pid>/task/<tid>/children`
/// (`CONFIG_PROC_CHILDREN`), asked of the calling thread's own file: one
/// `access` call, async-signal-safe.
#[cfg(target_os = "linux")]
pub(crate) fn children_files_available() -> bool {
    let mut rest = [0u8; 32];
    let mut length = 0usize;
    push_bytes(&mut rest, &mut length, b"/task/");
    // SAFETY: plain syscall.
    let tid = unsafe { libc::syscall(libc::SYS_gettid) };
    push_decimal(&mut rest, &mut length, u32::try_from(tid).unwrap_or(0));
    push_bytes(&mut rest, &mut length, b"/children");
    let mut path = [0u8; 64];
    if length >= rest.len() || !proc_path(&mut path, 0, rest.get(..length).unwrap_or_default()) {
        return false;
    }
    // SAFETY: NUL-terminated path in a local buffer.
    unsafe { libc::access(path.as_ptr().cast(), libc::R_OK) == 0 }
}

/// macOS: every PID whose parent is `owner` right now, as
/// `proc_listchildpids` (libproc: `proc_listpids(PROC_PPID_ONLY, owner)`)
/// reports them — one kernel call, repeated with a larger buffer while a
/// full buffer may have cut the list off. Like a Linux children file it is a
/// live list, not a snapshot. `false` when the call fails or the list keeps
/// outgrowing the buffer; an `owner` with no children (or that has exited)
/// lists none.
#[cfg(target_os = "macos")]
pub(crate) fn for_each_listed_child_of(owner: i32, each: &mut dyn FnMut(i32)) -> bool {
    if owner <= 0 {
        return false;
    }
    let mut pids: Vec<libc::c_int> = Vec::new();
    let mut capacity = 64usize;
    for _ in 0..MAX_LIST_GROWTHS {
        if pids.try_reserve(capacity.saturating_sub(pids.len())).is_err() {
            return false;
        }
        pids.resize(capacity, 0);
        let Ok(bytes) = libc::c_int::try_from(capacity.saturating_mul(4)) else {
            return false;
        };
        // SAFETY: the buffer is valid for `bytes`; the call returns how many
        // PIDs it wrote, or -1.
        let listed = unsafe { libc::proc_listchildpids(owner, pids.as_mut_ptr().cast(), bytes) };
        let Ok(count) = usize::try_from(listed) else {
            return false;
        };
        if count < capacity {
            for pid in pids.iter().take(count).copied() {
                if pid > 0 {
                    each(pid);
                }
            }
            return true;
        }
        // Possibly cut off: list again into a larger buffer.
        capacity = capacity.saturating_mul(2);
    }
    false
}

/// [`for_each_listed_child`] for any process: every PID in
/// `/proc/<owner>/task/<tid>/children` for every thread of `owner` (`0`:
/// this process). A thread that exits between the task listing and its
/// children file is skipped. `false` when the task list or a children file
/// cannot be read for another reason — the kernel has no such files, `owner`
/// exited meanwhile, or a read failed.
#[cfg(target_os = "linux")]
pub(crate) fn for_each_listed_child_of(owner: i32, each: &mut dyn FnMut(i32)) -> bool {
    let mut path = [0u8; 64];
    if owner < 0 || !proc_path(&mut path, owner, b"/task") {
        return false;
    }
    // SAFETY: NUL-terminated path in a local buffer.
    let tasks = unsafe {
        libc::open(
            path.as_ptr().cast(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if tasks < 0 {
        return false;
    }
    let mut listed = true;
    let mut buffer = [0u8; 4096];
    'tasks: loop {
        // SAFETY: the buffer is valid for its length.
        let read = unsafe {
            libc::syscall(
                libc::SYS_getdents64,
                tasks,
                buffer.as_mut_ptr(),
                buffer.len(),
            )
        };
        if read <= 0 {
            listed &= read == 0;
            break;
        }
        let read = usize::try_from(read).unwrap_or(0).min(buffer.len());
        // linux_dirent64, as in `Walker::list`.
        let mut offset = 0usize;
        while offset.saturating_add(19) < read {
            let reclen = match (buffer.get(offset + 16), buffer.get(offset + 17)) {
                (Some(low), Some(high)) => usize::from(u16::from_ne_bytes([*low, *high])),
                _ => break,
            };
            if reclen == 0 {
                break;
            }
            let end = offset.saturating_add(reclen).min(read);
            if let Some(tid) = buffer.get(offset + 19..end).and_then(parse_pid) {
                match read_children(owner, tid, each) {
                    Ok(()) => {}
                    // The thread exited after the task list was read: it has
                    // no children left to list (the kernel handed them to
                    // another thread of the group, or the whole process is
                    // gone). Not a failure — a busy multi-threaded process
                    // would otherwise read as unlistable.
                    Err(libc::ENOENT | libc::ESRCH) if children_files_available() => {}
                    Err(_) => {
                        listed = false;
                        break 'tasks;
                    }
                }
            }
            offset = offset.saturating_add(reclen);
        }
    }
    // SAFETY: owned fd.
    unsafe { libc::close(tasks) };
    listed
}

/// Call `each` with every PID in `/proc/<owner>/task/<tid>/children` (`owner`
/// 0: `/proc/self`; space-separated decimals). The `errno` of the open or
/// read that failed, if one did.
#[cfg(target_os = "linux")]
fn read_children(owner: i32, tid: i32, each: &mut dyn FnMut(i32)) -> Result<(), i32> {
    let mut rest = [0u8; 32];
    let mut length = 0usize;
    push_bytes(&mut rest, &mut length, b"/task/");
    push_decimal(&mut rest, &mut length, u32::try_from(tid).unwrap_or(0));
    push_bytes(&mut rest, &mut length, b"/children");
    let mut path = [0u8; 64];
    if length >= rest.len() || !proc_path(&mut path, owner, rest.get(..length).unwrap_or_default())
    {
        return Err(libc::ENAMETOOLONG);
    }
    // SAFETY: NUL-terminated path in a local buffer.
    let fd = unsafe { libc::open(path.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(errno());
    }
    let mut buffer = [0u8; 4096];
    let mut pid: i32 = 0;
    let mut digits_seen = false;
    let mut failed = None;
    loop {
        // SAFETY: valid buffer; owned fd.
        let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read < 0 {
            if errno() == libc::EINTR {
                continue;
            }
            failed = Some(errno());
            break;
        }
        if read == 0 {
            break;
        }
        let read = usize::try_from(read).unwrap_or(0).min(buffer.len());
        for byte in buffer.get(..read).unwrap_or_default() {
            if byte.is_ascii_digit() {
                pid = pid.saturating_mul(10).saturating_add(i32::from(byte - b'0'));
                digits_seen = true;
            } else {
                if digits_seen {
                    each(pid);
                }
                pid = 0;
                digits_seen = false;
            }
        }
    }
    if digits_seen {
        each(pid);
    }
    // SAFETY: owned fd.
    unsafe { libc::close(fd) };
    failed.map_or(Ok(()), Err)
}

/// The PID space's bound (`/proc/sys/kernel/pid_max`, at most
/// [`PID_MAX_LIMIT`]; that limit if it cannot be read).
#[cfg(target_os = "linux")]
fn pid_max() -> i32 {
    let mut buffer = [0u8; 32];
    // SAFETY: NUL-terminated literal path; valid buffer; owned fd.
    let read = unsafe {
        let fd = libc::open(
            c"/proc/sys/kernel/pid_max".as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        );
        if fd < 0 {
            return PID_MAX_LIMIT;
        }
        let read = libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len());
        libc::close(fd);
        read
    };
    usize::try_from(read)
        .ok()
        .and_then(|read| buffer.get(..read))
        .and_then(|text| text.split(|byte| *byte == b'\n').next())
        .and_then(parse_pid)
        .map_or(PID_MAX_LIMIT, |max| max.min(PID_MAX_LIMIT))
}

/// Decimal PID from a `/proc` entry name (NUL-terminated or not).
#[cfg(target_os = "linux")]
fn parse_pid(name: &[u8]) -> Option<i32> {
    let mut value: i32 = 0;
    let mut digits = 0usize;
    for byte in name {
        match byte {
            b'0'..=b'9' => {
                value = value.checked_mul(10)?.checked_add(i32::from(byte - b'0'))?;
                digits += 1;
            }
            0 => break,
            _ => return None,
        }
    }
    (digits > 0 && value > 0).then_some(value)
}

/// Read `/proc/<pid>/stat` without allocating; `None` unless it shows a
/// process (see [`probe`] for why it may not).
#[cfg(target_os = "linux")]
pub fn read_stat(pid: i32) -> Option<Stat> {
    match probe(pid) {
        Probe::Live(stat) => Some(stat),
        Probe::Gone | Probe::Hidden | Probe::Unknown => None,
    }
}

/// Read `/proc/<pid>/stat` without allocating, telling a process that is
/// gone (`ENOENT` / `ESRCH`) from one whose state could not be read.
#[cfg(target_os = "linux")]
pub fn probe(pid: i32) -> Probe {
    let mut path = [0u8; 32];
    let mut length = 0usize;
    let mut push = |bytes: &[u8]| {
        for byte in bytes {
            if let Some(slot) = path.get_mut(length) {
                *slot = *byte;
                length += 1;
            }
        }
    };
    push(b"/proc/");
    let mut digits = [0u8; 12];
    let mut count = 0usize;
    let Ok(mut value) = u32::try_from(pid) else {
        return Probe::Gone;
    };
    loop {
        let (Some(slot), Ok(digit)) = (digits.get_mut(count), u8::try_from(value % 10)) else {
            return Probe::Unknown;
        };
        *slot = b'0' + digit;
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for index in (0..count).rev() {
        let Some(digit) = digits.get(index) else {
            return Probe::Unknown;
        };
        push(&[*digit]);
    }
    push(b"/stat\0");
    if length >= path.len() {
        return Probe::Unknown;
    }
    let gone = |error: i32| match error {
        libc::ENOENT | libc::ESRCH => Probe::Gone,
        libc::EACCES | libc::EPERM => Probe::Hidden,
        _ => Probe::Unknown,
    };
    // SAFETY: NUL-terminated path in a local buffer.
    let fd = unsafe { libc::open(path.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return gone(errno());
    }
    let mut buffer = [0u8; 1024];
    // SAFETY: valid buffer; owned fd.
    let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
    let error = errno();
    // SAFETY: owned fd.
    unsafe { libc::close(fd) };
    if read < 0 {
        return gone(error);
    }
    let read = usize::try_from(read).unwrap_or(0).min(buffer.len());
    match buffer.get(..read).and_then(parse_stat) {
        // A zombie leader whose other threads run is a running process.
        Some(stat) if stat.zombie && living_task(pid).is_some() => Probe::Live(Stat {
            zombie: false,
            ..stat
        }),
        Some(stat) => Probe::Live(stat),
        // An empty read: the process was reaped between open and read.
        None if read == 0 => Probe::Gone,
        None => Probe::Unknown,
    }
}

/// A path under `/proc` built without allocating (see the module docs).
#[cfg(target_os = "linux")]
struct ProcPath {
    bytes: [u8; 64],
    length: usize,
    overflow: bool,
}

#[cfg(target_os = "linux")]
impl ProcPath {
    fn new() -> Self {
        Self {
            bytes: [0; 64],
            length: 0,
            overflow: false,
        }
    }

    fn text(mut self, text: &[u8]) -> Self {
        for byte in text {
            match self.bytes.get_mut(self.length) {
                Some(slot) => {
                    *slot = *byte;
                    self.length += 1;
                }
                None => self.overflow = true,
            }
        }
        self
    }

    fn number(self, value: i32) -> Self {
        let mut digits = [0u8; 12];
        let mut count = 0usize;
        let mut value = u32::try_from(value).unwrap_or(0);
        loop {
            if let (Some(slot), Ok(digit)) = (digits.get_mut(count), u8::try_from(value % 10)) {
                *slot = b'0' + digit;
                count += 1;
            }
            value /= 10;
            if value == 0 {
                break;
            }
        }
        digits.get_mut(..count).unwrap_or_default().reverse();
        self.text(digits.get(..count).unwrap_or_default())
    }

    /// The NUL-terminated path, or `None` if it did not fit.
    fn finish(mut self) -> Option<([u8; 64], usize)> {
        self = self.text(b"\0");
        (!self.overflow).then_some((self.bytes, self.length))
    }
}

/// Open a [`ProcPath`] read-only; `-1` when it did not fit or cannot be opened.
#[cfg(target_os = "linux")]
fn open_proc(path: ProcPath, flags: libc::c_int) -> libc::c_int {
    let Some((bytes, _)) = path.finish() else {
        return -1;
    };
    // SAFETY: a NUL-terminated path in a local buffer.
    unsafe { libc::open(bytes.as_ptr().cast(), flags | libc::O_CLOEXEC) }
}

/// A thread of process `pid` that has not exited: `pid` itself while its
/// main thread runs. A process whose main thread has exited (it called
/// `pthread_exit`, or the `exit` system call) while other threads run is
/// still running — `/proc/<pid>/stat` shows the zombie leader (`Z`), but the
/// process holds everything a process holds, its mount namespace included,
/// and can be signalled — so one of those threads is returned; its
/// namespaces are read through `/proc/<pid>/task/<tid>/`. `None` once every
/// thread has exited, or when the threads cannot be read. Allocates nothing.
#[cfg(target_os = "linux")]
pub fn living_task(pid: i32) -> Option<i32> {
    let task_alive = |tid: i32| {
        let fd = open_proc(
            ProcPath::new()
                .text(b"/proc/")
                .number(pid)
                .text(b"/task/")
                .number(tid)
                .text(b"/stat"),
            libc::O_RDONLY,
        );
        if fd < 0 {
            return false;
        }
        let mut buffer = [0u8; 1024];
        // SAFETY: valid buffer; owned fd.
        let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        // SAFETY: owned fd.
        unsafe { libc::close(fd) };
        let read = usize::try_from(read).unwrap_or(0).min(buffer.len());
        buffer
            .get(..read)
            .and_then(parse_state)
            .is_some_and(|state| !matches!(state, b'Z' | b'X' | b'x'))
    };
    if task_alive(pid) {
        return Some(pid);
    }
    let tasks = open_proc(
        ProcPath::new().text(b"/proc/").number(pid).text(b"/task"),
        libc::O_RDONLY | libc::O_DIRECTORY,
    );
    if tasks < 0 {
        return None;
    }
    let mut found = None;
    let mut buffer = [0u8; 4096];
    'tasks: loop {
        // SAFETY: the buffer is valid for its length.
        let read = unsafe {
            libc::syscall(
                libc::SYS_getdents64,
                tasks,
                buffer.as_mut_ptr(),
                buffer.len(),
            )
        };
        if read <= 0 {
            break;
        }
        let read = usize::try_from(read).unwrap_or(0).min(buffer.len());
        // linux_dirent64, as in `Walker::list`.
        let mut offset = 0usize;
        while offset.saturating_add(19) < read {
            let reclen = match (buffer.get(offset + 16), buffer.get(offset + 17)) {
                (Some(low), Some(high)) => usize::from(u16::from_ne_bytes([*low, *high])),
                _ => break,
            };
            if reclen == 0 {
                break;
            }
            let end = offset.saturating_add(reclen).min(read);
            if let Some(tid) = buffer.get(offset + 19..end).and_then(parse_pid) {
                if tid != pid && task_alive(tid) {
                    found = Some(tid);
                    break 'tasks;
                }
            }
            offset = offset.saturating_add(reclen);
        }
    }
    // SAFETY: owned fd.
    unsafe { libc::close(tasks) };
    found
}

/// The state letter (field 3) of a `/proc/<pid>/stat` line.
#[cfg(target_os = "linux")]
fn parse_state(line: &[u8]) -> Option<u8> {
    let close = line.iter().rposition(|byte| *byte == b')')?;
    line.get(close + 1..)?
        .split(|byte| *byte == b' ')
        .find(|t| !t.is_empty())?
        .first()
        .copied()
}

/// Parse a `/proc/<pid>/stat` line: `pid (comm) state ppid … starttime …`.
/// `comm` may contain spaces and parentheses, so fields are counted after the
/// last `)`.
#[cfg(target_os = "linux")]
pub(crate) fn parse_stat(line: &[u8]) -> Option<Stat> {
    let close = line.iter().rposition(|byte| *byte == b')')?;
    let rest = line.get(close + 1..)?;
    let mut state = None;
    let mut ppid = None;
    let mut start = None;
    // Field 3 (`state`) is token 0 after `)`, field 4 (`ppid`) token 1, field
    // 22 (`starttime`) token 19.
    for (index, token) in rest.split(|byte| *byte == b' ').filter(|t| !t.is_empty()).enumerate() {
        match index {
            0 => state = token.first().copied(),
            1 => ppid = parse_signed(token),
            19 => {
                start = parse_unsigned(token);
                break;
            }
            _ => {}
        }
    }
    Some(Stat {
        ppid: ppid?,
        start: start?,
        zombie: state? == b'Z',
    })
}

#[cfg(target_os = "linux")]
fn parse_unsigned(token: &[u8]) -> Option<u64> {
    let mut value: u64 = 0;
    if token.is_empty() {
        return None;
    }
    for byte in token {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u64::from(byte - b'0'))?;
    }
    Some(value)
}

#[cfg(target_os = "linux")]
fn parse_signed(token: &[u8]) -> Option<i32> {
    match token.split_first() {
        Some((b'-', digits)) => i32::try_from(parse_unsigned(digits)?).ok().map(|v| -v),
        _ => i32::try_from(parse_unsigned(token)?).ok(),
    }
}

/// Read one process's parent, start time and state (see [`probe`]); `None`
/// unless it shows a process.
#[cfg(target_os = "macos")]
pub fn read_stat(pid: i32) -> Option<Stat> {
    match probe(pid) {
        Probe::Live(stat) => Some(stat),
        Probe::Gone | Probe::Hidden | Probe::Unknown => None,
    }
}

/// Read one process's parent, start time and state, telling a process that
/// is gone from one whose state could not be read — for a process of any
/// user (macOS).
///
/// `proc_pidinfo(PROC_PIDTBSDINFO)` comes first: it answers in constant time,
/// but only for a process of the caller's own effective uid (XNU's
/// `proc_pidinfo_internal` requires that for every flavour but
/// `PROC_PIDT_SHORTBSDINFO`, `PROC_PIDUNIQIDENTIFIERINFO` and the path,
/// coalition and platform ones, unless the caller holds
/// `PRIV_GLOBAL_PROC_INFO`, i.e. is root). Another user's process — a
/// set-user-ID helper the plugin started, a command it ran through `sudo` —
/// is refused with `EPERM`, and is read again through `sysctl(CTL_KERN,
/// KERN_PROC, KERN_PROC_PID, pid)`, what `ps` uses for every user: XNU's
/// `sysctl_prochandle` checks no uid, and fills `kinfo_proc` from the same
/// `p_start`, `p_ppid` and `p_stat` that `PROC_PIDTBSDINFO` reports, so the
/// identity (PID, start time) is the same either way. `sysctl` is only the
/// fallback because each call walks the whole process list (`proc_iterate`
/// with a PID filter). `PROC_PIDT_SHORTBSDINFO` (no uid check either) was not
/// chosen: it carries no start time, so identity would need a second call
/// (`PROC_PIDUNIQIDENTIFIERINFO`), not atomic with the first, and a unique id
/// in place of the start time every other check compares. Only a process the
/// kernel refuses to describe even through `sysctl` (a sandbox or other MAC
/// policy) is [`Probe::Hidden`]. The decision is [`decide_probe`].
#[cfg(target_os = "macos")]
pub fn probe(pid: i32) -> Probe {
    decide_probe(bsd_info(pid), || kinfo(pid))
}

/// `proc_pidinfo(PROC_PIDTBSDINFO)` for `pid` (same effective uid only).
#[cfg(target_os = "macos")]
fn bsd_info(pid: i32) -> StateRead {
    // SAFETY: plain data, filled by the kernel.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let Ok(size) = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()) else {
        return StateRead::Malformed;
    };
    // SAFETY: the buffer is valid for `size` bytes.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if written <= 0 {
        return StateRead::Failed(errno());
    }
    if written != size {
        return StateRead::Malformed;
    }
    let Ok(ppid) = i32::try_from(info.pbi_ppid) else {
        return StateRead::Malformed;
    };
    StateRead::Read(Stat {
        ppid,
        start: info
            .pbi_start_tvsec
            .saturating_mul(1_000_000)
            .saturating_add(info.pbi_start_tvusec),
        zombie: info.pbi_status == libc::SZOMB,
    })
}

/// `sysctl(CTL_KERN, KERN_PROC, KERN_PROC_PID, pid)` for `pid` (any user).
#[cfg(target_os = "macos")]
fn kinfo(pid: i32) -> StateRead {
    // SAFETY: integers and byte arrays only: all-zero is a valid value.
    let mut info: KinfoProc = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<KinfoProc>();
    let mut name = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    // SAFETY: `name` holds the 4 integers named; the buffer is valid for
    // `size` bytes, which the kernel updates to what it wrote.
    let code = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            4,
            (&mut info as *mut KinfoProc).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if code != 0 {
        return StateRead::Failed(errno());
    }
    if size == 0 {
        return StateRead::Empty;
    }
    if size != std::mem::size_of::<KinfoProc>() {
        return StateRead::Malformed;
    }
    kinfo_stat(&info).map_or(StateRead::Malformed, StateRead::Read)
}

/// What one read of a process's state returned: macOS [`probe`]'s inputs, a
/// type of their own (compiled into every unix test build) so its decision is
/// tested on Linux too.
#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StateRead {
    /// A complete record.
    Read(Stat),
    /// The call succeeded and returned no record (`sysctl`: no such process,
    /// not even a zombie).
    Empty,
    /// A record of another size, or one that does not decode.
    Malformed,
    /// The call failed with this `errno`.
    Failed(i32),
}

/// macOS [`probe`]'s decision from its `PROC_PIDTBSDINFO` read and — only
/// when that is refused — its `sysctl(KERN_PROC_PID)` read. A process refused
/// by both is [`Probe::Hidden`]; one neither read can describe for another
/// reason is [`Probe::Unknown`]. Either makes a listing partial.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn decide_probe(bsd_info: StateRead, kinfo: impl FnOnce() -> StateRead) -> Probe {
    match bsd_info {
        StateRead::Read(stat) => Probe::Live(stat),
        // `proc_pidinfo` refuses two kinds of process that do exist: another
        // user's (`EPERM`/`EACCES`) and a ZOMBIE of any user, including the
        // caller's own unreaped child, which XNU reports as `ESRCH`. Both are
        // read without the same-user check through `sysctl(KERN_PROC_PID)`,
        // which serves every user and keeps serving a zombie (its `p_stat` is
        // `SZOMB` -- the `Z` that `ps` shows). So `ESRCH` here means "not
        // readable this way", never "gone": only `sysctl` agreeing that the
        // PID is unknown makes it [`Probe::Gone`].
        //
        // Treating `ESRCH` as gone outright lost the parent of every zombie,
        // and with it the proof that a dying tree's root descends from the
        // reaper -- so `Guard::signal_group` refused the macOS process-group
        // kill (`Refusal::NotDescendant`) exactly when the root had already
        // exited. That kill is the only containment that reaches a descendant
        // the walk cannot attribute (its own parent exited, so macOS
        // reparented it to `launchd` while it kept the root's process group),
        // and its refusal is discarded by the caller, so the descendant
        // silently survived its tree.
        StateRead::Failed(libc::ESRCH | libc::EPERM | libc::EACCES) => match kinfo() {
            StateRead::Read(stat) => Probe::Live(stat),
            // Exited in between.
            StateRead::Empty | StateRead::Failed(libc::ESRCH) => Probe::Gone,
            StateRead::Failed(libc::EPERM | libc::EACCES) => Probe::Hidden,
            StateRead::Malformed | StateRead::Failed(_) => Probe::Unknown,
        },
        StateRead::Empty | StateRead::Malformed | StateRead::Failed(_) => Probe::Unknown,
    }
}

/// `p_stat` of a zombie (`SZOMB`, `<sys/proc.h>`).
#[cfg(any(target_os = "macos", test))]
const SZOMB: i8 = 5;

#[cfg(target_os = "macos")]
const _: () = assert!(SZOMB as u32 == libc::SZOMB);

/// XNU's `struct kinfo_proc` as `sysctl(KERN_PROC_PID)` returns it to a
/// 64-bit process (the kernel's `user64_kinfo_proc`: `struct extern_proc`
/// from `<sys/proc.h>`, then `struct eproc` from `<sys/sysctl.h>`), which
/// `libc` does not define for Apple targets. Only the fields read are named;
/// the rest is opaque, with the layout pinned below: 648 bytes, `p_starttime`
/// at 0 (`tv_sec` an `i64`, `tv_usec` an `i32`), `p_stat` at 36, `kp_eproc`
/// at 296 and its `e_ppid` 264 bytes into it — computed from the XNU headers
/// field by field (every Apple Rust target is LP64), and matching
/// `golang.org/x/sys/unix`'s cgo-generated `SizeofKinfoProc = 0x288`.
#[cfg(any(target_os = "macos", test))]
#[repr(C)]
pub(crate) struct KinfoProc {
    /// `kp_proc.p_starttime.tv_sec`.
    pub start_sec: i64,
    /// `kp_proc.p_starttime.tv_usec`.
    pub start_usec: i32,
    /// Padding, `p_vmspace`, `p_sigacts`, `p_flag`.
    pub before_stat: [u8; 24],
    /// `kp_proc.p_stat` (`SIDL`, `SRUN`, `SSLEEP`, `SSTOP` or `SZOMB`).
    pub stat: i8,
    /// The rest of `kp_proc`, then `kp_eproc` up to `e_ppid`.
    pub before_ppid: [u8; 523],
    /// `kp_eproc.e_ppid`.
    pub ppid: i32,
    /// The rest of `kp_eproc`.
    pub after_ppid: [u8; 84],
}

#[cfg(any(target_os = "macos", test))]
const _: () = {
    assert!(std::mem::size_of::<KinfoProc>() == 648);
    assert!(std::mem::offset_of!(KinfoProc, start_sec) == 0);
    assert!(std::mem::offset_of!(KinfoProc, start_usec) == 8);
    assert!(std::mem::offset_of!(KinfoProc, stat) == 36);
    assert!(std::mem::offset_of!(KinfoProc, ppid) == 296 + 264);
};

/// The [`Stat`] in a `kinfo_proc`: the start time in microseconds, as
/// `PROC_PIDTBSDINFO`'s is read (`None` for a negative one, which no process
/// has).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn kinfo_stat(info: &KinfoProc) -> Option<Stat> {
    let seconds = u64::try_from(info.start_sec).ok()?;
    let micros = u64::try_from(info.start_usec).ok()?;
    Some(Stat {
        ppid: info.ppid,
        start: seconds.saturating_mul(1_000_000).saturating_add(micros),
        zombie: info.stat == SZOMB,
    })
}

#[cfg(test)]
mod tests;
