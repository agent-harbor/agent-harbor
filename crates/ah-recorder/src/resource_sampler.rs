// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's CPU and I/O sampler: the producer of a session's
//! `ah.session.cpu.utilization` and `ah.session.io.bytes`
//! (`specs/OpenTelemetry-Observability-Export.md` § "OpenTelemetry Metrics",
//! "The session resource sampler").
//!
//! While a recording exports telemetry, a [`ResourceSampler`] samples the
//! recorded process and every process below it once per [`SAMPLE_INTERVAL`],
//! on a thread of its own (never the PTY or event loop), and hands each
//! window — two consecutive cumulative [`ResourceSample`]s — to
//! [`RecorderTelemetry::observe_resource_window`], which feeds the metric
//! bridge. A recording that exports nothing starts no sampler
//! ([`ResourceSampler::for_session`]).
//!
//! # What one sample is
//!
//! The session's cumulative CPU time and file bytes read and written: the
//! sum over the members of the tree of each one's counters, plus what
//! members that left the tree alive had been seen to use (below). Per
//! process, on Linux:
//!
//! - CPU: `/proc/<pid>/stat` `utime + stime + cutime + cstime`
//!   ([`ah_proc_inspect::linux::procfs::stat`]). `cutime` / `cstime` are the
//!   children the process waited for: the kernel adds a child's time to its
//!   parent's in `wait(2)`.
//! - Bytes: `/proc/<pid>/io` `read_bytes` / `write_bytes`
//!   ([`ah_hang_diag::progress::linux::IoSampler`]), which the kernel also
//!   folds into the reaping parent's.
//!
//! To the write bytes the session adds its tmpfs write bytes, the growth of
//! the tmpfs and ramfs files it holds open for writing (below), which
//! `write_bytes` never charges, so the two never overlap.
//!
//! # tmpfs writes: the growth of the files the session holds for writing
//!
//! The session's tmpfs write bytes are defined per *file*, not per process
//! or descriptor (the spec's tmpfs item states the definition). A tmpfs or
//! ramfs regular file is *held* at a tick when that tick's scan
//! ([`ah_hang_diag::progress::linux::TmpfsFileScan`]) finds a listed process
//! holding it on a descriptor open for writing; it is identified by its
//! device and inode. Its *content extent* is its size, capped on tmpfs by
//! the memory allocated to it
//! ([`ah_hang_diag::progress::linux::OpenTmpfsFile::content_extent`]). The
//! session's tmpfs write bytes are the sum, over files and over each pair of
//! consecutive ticks at which a file is held, of the rise of its content
//! extent (nothing for a fall), whoever made the content: a member or a
//! process outside the tree. A session-wide table keeps each held file's
//! extent as last seen (`TmpfsGrowth`). So:
//!
//! - a file held by several processes or descriptors (a parent and the
//!   child writing through the descriptor it inherited, `script > log` at
//!   every level of a tree) is counted once, at the largest extent seen;
//! - several appenders to one file add up to its growth;
//! - whatever allocates content counts — `write(2)`, stores and read faults
//!   of never-written pages through a shared mapping, `fallocate(2)` —
//!   while on tmpfs an extension that allocates nothing (`ftruncate`) does
//!   not, until its pages are allocated;
//! - reads through a descriptor, seeks and position moves add nothing, nor
//!   do rewrites inside the extent; a fall (truncation) adds nothing, and
//!   the file is measured from the lower extent on, so a rewrite counts;
//! - the extent a file has at the first tick that finds it held is its
//!   baseline, whether at the session's first sample or later;
//! - a file no tick finds held leaves the table, its counted bytes kept;
//!   found held again, it counts from then.
//!
//! # A consistent snapshot
//!
//! A reaped child's use moves into its parent's counters, so a sample that
//! reads the parent after the reap and the child before it counts the child
//! twice, and one that reads them the other way round counts it not at
//! all. One sample is therefore taken in phases:
//!
//! 1. list the tree;
//! 2. check every tracked process the listing does not contain: one whose
//!    pid is gone (or belongs to a later process) has been reaped, and the
//!    kernel moves a reaped process's use into its parent before it
//!    removes the pid, so its use is already in whatever counters phase 3
//!    reads;
//! 3. read every listed process's counters (a fresh `stat` with the
//!    listing's start time, then `io`);
//! 4. verify that every listed process still exists with the same start
//!    time — a zombie exists, a process being reaped (`X`) does not — and
//!    re-check the unlisted ones phase 2 found still there.
//!
//! The kernel marks a child `X` before it adds the child's use to the
//! parent's counters, and removes the pid only after. So when phase 4 finds
//! every listed process existing, none was reaped before any phase 3 read
//! finished, and no reading includes another's use: the snapshot is
//! consistent whatever the order of the reads. A sample in which a listed
//! process vanished or was replaced, a read failed, or an unlisted tracked
//! process died during phases 3–4 is *torn*: it is discarded (the totals do
//! not move, no window is emitted) and the next tick tries again. After
//! [`MAX_CONSECUTIVE_DISCARDS`] torn samples in a row, and for the last
//! sample at [`ResourceSampler::stop`], a torn sample is taken anyway, its
//! ambiguity resolved downwards (below), so busy trees still get windows.
//!
//! tmpfs bytes are read after phase 4, outside the snapshot, on every tick,
//! taken or discarded. A content extent is a property of the file, not of
//! any process: a reap moves CPU time and `/proc` bytes into the reaper's
//! counters but never a file's size or allocation, so no reap, and no order
//! of reads around one, can make an extent count twice. Within one tick
//! every sighting of a file collapses to one entry (the largest extent
//! seen), and across ticks each file's rise is measured against its own
//! last extent, never against a process's. The descriptor walk (up to
//! 50 ms a process) would also widen the window in which a reap tears the
//! snapshot from microseconds to seconds.
//!
//! # A process that leaves the tree
//!
//! Between two samples:
//!
//! - A tracked process that was reaped (its pid is gone) is counted no
//!   further *itself*: its use is in its reaper's counters. When the reaper
//!   is a member — the usual case — the sum stays level across the reap,
//!   and what the process did after the last sample that saw it is counted
//!   through the reaper.
//! - A tracked process still running, or a zombie, outside the tree
//!   (orphaned and re-parented to `init` or a subreaper above the recorded
//!   process) keeps the counts it was last seen with and is not sampled
//!   again.
//! - tmpfs bytes once counted always stay; a file only that process held
//!   leaves the tmpfs table, and its later growth is not counted.
//!
//! The reported totals advance by the rise of that sum over a *mark*. After
//! a *clean* sample (consistent, the listing complete, every tracked
//! process accounted for) the mark is the sum itself: a drop (a process
//! reaped by a non-member, so its use left the session) holds the totals
//! still for that window, and later growth counts again. After any other
//! taken sample the mark stays the highest sum since the last clean one,
//! because there a drop may come back: a process reaped after its reaper
//! was read (a torn sample taken anyway), or by a process the capped
//! listing did not reach. Such a drop is repaid before the totals move,
//! never counted twice.
//!
//! Invariant: the reported totals never decrease, and never exceed the use
//! of the tree's current members (which includes their reaped descendants)
//! plus the last observed use of the processes that left the tree alive
//! (for tmpfs, the quantity defined above). No use is counted twice. A
//! taken torn sample keeps it because it never adds what might be counted
//! elsewhere: a listed process that vanished is left out of the sum, one
//! whose read failed but which still exists keeps its last counts, and a
//! process's counted value is never below what it was last counted with
//! while it exists (`/proc` counters only grow; a read that drops, such as
//! a zombie's unreadable `io`, keeps the last counts).
//!
//! # Bounds
//!
//! - At most [`MAX_PROCESSES_PER_SAMPLE`] processes are listed and read per
//!   sample, in breadth-first order from the recorded process (so the same
//!   ones each time); a listing cut short is reported
//!   ([`SamplerReport::truncated_samples`]), the tracked processes it did
//!   not reach keep their last counts while they exist, and the sample is
//!   not clean.
//! - The tree is walked down the kernel's per-thread `children` lists
//!   (`CONFIG_PROC_CHILDREN`), reading only the session's processes; on a
//!   kernel without them, by one scan of `/proc` per sample, of at most
//!   [`MAX_SCANNED_PROCESSES`] entries.
//! - Ticks are fixed: a sample that runs past the next tick skips the ticks
//!   it overran ([`SamplerReport::skipped_ticks`]) instead of queueing them,
//!   so a slow `/proc` never makes samples pile up. A discarded sample is
//!   retried at the next tick, not at once
//!   ([`SamplerReport::discarded_samples`],
//!   [`SamplerReport::forced_samples`]).
//! - tmpfs: one tick examines at most [`MAX_TMPFS_FDS_PER_SAMPLE`]
//!   descriptors over all the listed processes, and begins none after
//!   [`TMPFS_SAMPLE_BUDGET`] (and at most 4096 descriptors and 50 ms per
//!   process); the processes and descriptors past the budget are not read
//!   that tick, and their files, dropped from the table, count again from
//!   their next sighting. The table holds only the files seen on the last
//!   tick, so it never exceeds the descriptor cap.
//! - [`ResourceSampler::stop`] (and dropping the sampler) takes the last
//!   sample, emits its window and waits for the thread at most
//!   [`STOP_TIMEOUT`]; a thread still busy then is left to finish on its own,
//!   and the recording's end never waits longer.
//!
//! # Platforms
//!
//! Linux only. On every other platform [`ResourceSampler::for_session`]
//! starts nothing and the session exports neither metric (never a zero for a
//! quantity that was not measured).
//!
//! # References
//!
//! - proc(5), `/proc/<pid>/stat`, `/proc/<pid>/io` and
//!   `/proc/<pid>/task/<tid>/children`:
//!   <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - wait4(2) / getrusage(2) (a waited-for child's resource use is added to
//!   its parent's): <https://man7.org/linux/man-pages/man2/getrusage.2.html>
//! - The order in which the kernel reaps a child (`wait_task_zombie`: the
//!   child is marked `EXIT_DEAD`, its use added to the parent's, and only
//!   then `release_task` removes its pid):
//!   <https://github.com/torvalds/linux/blob/master/kernel/exit.c>

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ah_analytics::ResourceSample;

use crate::telemetry::RecorderTelemetry;

/// How often the sampler samples the session's process tree.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// The most processes one sample lists and reads.
pub const MAX_PROCESSES_PER_SAMPLE: usize = 256;

/// On a kernel without per-thread `children` lists, the most `/proc`
/// entries one sample's scan examines.
pub const MAX_SCANNED_PROCESSES: usize = 65_536;

/// The longest [`ResourceSampler::stop`] waits for the last sample.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(2);

/// The most descriptors one tick examines for tmpfs files, over all the
/// listed processes; also the most files the tmpfs table holds.
pub const MAX_TMPFS_FDS_PER_SAMPLE: usize = 16_384;

/// The wall-clock budget of one tick's tmpfs scan: no process is begun
/// after it (and each is held to 50 ms), so the scan stays well within
/// [`STOP_TIMEOUT`].
pub const TMPFS_SAMPLE_BUDGET: Duration = Duration::from_millis(250);

/// The most torn samples discarded in a row: the next torn one is taken
/// anyway (see the module documentation, "A consistent snapshot"), so a
/// window is emitted at least every `MAX_CONSECUTIVE_DISCARDS + 1` ticks
/// while the recorded process runs.
pub const MAX_CONSECUTIVE_DISCARDS: u32 = 4;

/// How far up a process's parents the sampler looks to decide whether an
/// unlisted process is still below the recorded process.
const MAX_ANCESTRY_HOPS: usize = 1024;

/// How a [`ResourceSampler`] samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SamplerConfig {
    /// The fixed tick.
    pub interval: Duration,
    /// The most processes listed and read per sample (at least 1).
    pub max_processes: usize,
}

impl Default for SamplerConfig {
    fn default() -> Self {
        Self {
            interval: SAMPLE_INTERVAL,
            max_processes: MAX_PROCESSES_PER_SAMPLE,
        }
    }
}

/// One process of a listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListedProcess {
    /// Its pid.
    pub pid: u32,
    /// Its parent's pid, when listed.
    pub ppid: u32,
    /// Its start time, in any unit that orders processes by start; with the
    /// pid it is the process's identity (a recycled pid starts later).
    pub start: u64,
}

impl ListedProcess {
    fn identity(&self) -> Identity {
        (self.pid, self.start)
    }
}

/// A process's identity: its pid and start time.
type Identity = (u32, u64);

/// One tmpfs or ramfs regular file a listed process holds open for writing,
/// as one descriptor showed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TmpfsFile {
    /// The process holding it.
    pub pid: u32,
    /// The descriptor it was seen through.
    pub fd: u32,
    /// The file's device; with `ino`, the file's identity.
    pub dev: u64,
    /// The file's inode number.
    pub ino: u64,
    /// Its content extent, as one look saw it (its size, capped on tmpfs by
    /// its allocation).
    pub extent: u64,
}

/// A listing of the recorded process's tree: the recorded process first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeListing {
    /// The listed processes, the root first, breadth-first.
    pub processes: Vec<ListedProcess>,
    /// Whether the tree had more processes than the listing holds.
    pub truncated: bool,
}

/// One process's cumulative counters, as the kernel folds them: each
/// includes the children the process waited for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessCounters {
    /// CPU time with that of the children it waited for, microseconds.
    pub cpu_time_us: u64,
    /// File bytes read from storage (with the waited-for children's).
    pub read_bytes: u64,
    /// File bytes written to storage (with the waited-for children's).
    pub write_bytes: u64,
}

impl ProcessCounters {
    /// Field by field, the larger of the two.
    fn max(self, other: Self) -> Self {
        Self {
            cpu_time_us: self.cpu_time_us.max(other.cpu_time_us),
            read_bytes: self.read_bytes.max(other.read_bytes),
            write_bytes: self.write_bytes.max(other.write_bytes),
        }
    }

    fn saturating_add(self, other: Self) -> Self {
        Self {
            cpu_time_us: self.cpu_time_us.saturating_add(other.cpu_time_us),
            read_bytes: self.read_bytes.saturating_add(other.read_bytes),
            write_bytes: self.write_bytes.saturating_add(other.write_bytes),
        }
    }

    /// Field by field, `self - other`, never below zero.
    fn saturating_sub(self, other: Self) -> Self {
        Self {
            cpu_time_us: self.cpu_time_us.saturating_sub(other.cpu_time_us),
            read_bytes: self.read_bytes.saturating_sub(other.read_bytes),
            write_bytes: self.write_bytes.saturating_sub(other.write_bytes),
        }
    }
}

/// Whether a process with a given identity still exists, as of one look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// It runs or is a zombie (not yet reaped), with this parent.
    Present {
        /// Its parent's pid now.
        ppid: u32,
    },
    /// Its pid is gone or belongs to a later process: it was reaped, and
    /// the kernel had finished moving its use into its reaper's counters.
    Released,
    /// It is being reaped (`X`), or it could not be told: its use may or may
    /// not be in its reaper's counters yet.
    Uncertain,
}

/// Where the sampler reads processes from. [`LinuxProcessReader`] is the
/// production reader. The trait is the seam the tests use: one wraps the
/// production reader to slow chosen reads down (an overrun must happen on
/// purpose), and one replaces `/proc` with a scripted process table, because
/// a reap that lands between two particular reads of one sample cannot be
/// produced on demand by real processes.
pub trait ProcessReader: Send {
    /// The tree below `root` (its pid), `root` first, breadth-first, at most
    /// `max` processes. `None` when `root` is gone.
    fn list_tree(&mut self, root: u32, max: usize) -> Option<TreeListing>;
    /// The current counters of one listed process. `None` when they cannot
    /// be read for that process: it is gone, its pid belongs to another
    /// process (another start time), or it is being reaped (`X`).
    fn read(&mut self, process: &ListedProcess) -> Option<ProcessCounters>;
    /// Whether the process `pid` that started at `start` still exists.
    fn presence(&mut self, pid: u32, start: u64) -> Presence;
    /// The parent of whatever process has the pid `pid` now, if any.
    fn parent_of(&mut self, pid: u32) -> Option<u32>;
    /// The tmpfs and ramfs regular files the `processes` hold open for
    /// writing, one entry per descriptor (the same file may appear many
    /// times), examining at most [`MAX_TMPFS_FDS_PER_SAMPLE`] descriptors in
    /// all within [`TMPFS_SAMPLE_BUDGET`]. A process that cannot be read, or
    /// that the budget does not reach, contributes nothing.
    fn read_tmpfs(&mut self, processes: &[ListedProcess]) -> Vec<TmpfsFile>;
}

/// Where a sampler hands its windows: called on the sampler's thread, once
/// per window.
pub type WindowSink = Box<dyn FnMut(&SampleWindow) + Send>;

/// One window the sampler emits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleWindow {
    /// The earlier cumulative sample.
    pub previous: ResourceSample,
    /// The later cumulative sample.
    pub current: ResourceSample,
    /// The processes read for `current`.
    pub processes_read: usize,
    /// Whether `current`'s listing was cut at the cap.
    pub truncated: bool,
}

/// What a sampler did, for diagnostics and tests.
#[derive(Debug, Default)]
pub struct SamplerStats {
    samples: AtomicU64,
    windows: AtomicU64,
    skipped_ticks: AtomicU64,
    truncated_samples: AtomicU64,
    discarded_samples: AtomicU64,
    forced_samples: AtomicU64,
    processes_read: AtomicU64,
    max_processes_read: AtomicU64,
    tmpfs_write_bytes: AtomicU64,
    tmpfs_files: AtomicU64,
}

impl SamplerStats {
    /// A snapshot of the counters.
    pub fn report(&self) -> SamplerReport {
        SamplerReport {
            samples: self.samples.load(Ordering::Relaxed),
            windows: self.windows.load(Ordering::Relaxed),
            skipped_ticks: self.skipped_ticks.load(Ordering::Relaxed),
            truncated_samples: self.truncated_samples.load(Ordering::Relaxed),
            discarded_samples: self.discarded_samples.load(Ordering::Relaxed),
            forced_samples: self.forced_samples.load(Ordering::Relaxed),
            processes_read: self.processes_read.load(Ordering::Relaxed),
            max_processes_read: self.max_processes_read.load(Ordering::Relaxed),
            tmpfs_write_bytes: self.tmpfs_write_bytes.load(Ordering::Relaxed),
            tmpfs_files: self.tmpfs_files.load(Ordering::Relaxed),
        }
    }
}

/// A snapshot of [`SamplerStats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SamplerReport {
    /// Samples taken (that advanced the totals).
    pub samples: u64,
    /// Windows handed to the sink.
    pub windows: u64,
    /// Ticks skipped because a sample overran them.
    pub skipped_ticks: u64,
    /// Samples taken whose listing was cut at the cap.
    pub truncated_samples: u64,
    /// Torn samples discarded.
    pub discarded_samples: u64,
    /// Torn samples taken anyway: after [`MAX_CONSECUTIVE_DISCARDS`]
    /// discards in a row, or as the last sample.
    pub forced_samples: u64,
    /// Processes read, over the samples taken.
    pub processes_read: u64,
    /// The most processes one taken sample read.
    pub max_processes_read: u64,
    /// The session's cumulative tmpfs / ramfs file writes (part of its
    /// write bytes).
    pub tmpfs_write_bytes: u64,
    /// The tmpfs / ramfs files the members held open for writing at the
    /// last sample taken.
    pub tmpfs_files: u64,
}

/// Session totals: CPU and `/proc` bytes, and tmpfs bytes apart.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Totals {
    counters: ProcessCounters,
    tmpfs_write_bytes: u64,
}

impl Totals {
    fn sample(&self, at: Instant) -> ResourceSample {
        ResourceSample {
            at,
            cpu_time_us: self.counters.cpu_time_us,
            read_bytes: self.counters.read_bytes,
            // `ah.session.io.bytes` `write` counts tmpfs file writes too.
            write_bytes: self.counters.write_bytes.saturating_add(self.tmpfs_write_bytes),
        }
    }
}

/// One listed process, as one sample saw it.
#[derive(Debug, Clone, Copy)]
struct Member {
    process: ListedProcess,
    /// Its counters (phase 3), `None` when the read failed.
    counters: Option<ProcessCounters>,
    /// Whether phase 4 found it still existing.
    present: bool,
}

/// What became of a tracked process that a sample's listing did not
/// contain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Departure {
    /// Its pid was gone before the counters were read: its use is in its
    /// reaper's counters (read in this sample, when the reaper is listed).
    Released,
    /// It still existed after the listing but not at verification (or
    /// could not be told): it was reaped during the reads, so its use may
    /// or may not be in its reaper's reading. Tears the sample.
    DiedDuringSample,
    /// It still exists and is still below the recorded process: the
    /// listing did not reach it (the cap) or missed it (it was re-parented
    /// within the tree while the listing ran). It keeps its last counts.
    Unreached,
    /// It still exists outside the tree: it keeps its last counts for good.
    LeftAlive,
}

/// One sample's snapshot of the tree (see the module documentation, "A
/// consistent snapshot").
#[derive(Debug, Clone, Default)]
struct Snapshot {
    truncated: bool,
    members: Vec<Member>,
    departed: Vec<(Identity, Departure)>,
}

impl Snapshot {
    /// Whether the snapshot is torn: a listed process vanished or was
    /// replaced, a read failed, or a tracked process died during the reads.
    fn torn(&self) -> bool {
        self.members.iter().any(|member| !member.present || member.counters.is_none())
            || self
                .departed
                .iter()
                .any(|(_, departure)| *departure == Departure::DiedDuringSample)
    }
}

/// A file's identity: its device and inode number.
type FileId = (u64, u64);

/// The session's tmpfs writes, counted per file (see the module
/// documentation, "tmpfs writes: each file's growth, once per session"):
/// kept apart from the snapshot, because a file's extent belongs to no
/// process and no reap moves it.
#[derive(Debug, Default)]
struct TmpfsGrowth {
    /// Per file the members held open for writing at the last tick, its
    /// content extent then.
    last: HashMap<FileId, u64>,
    /// The bytes counted so far: only ever grows.
    counted: u64,
}

impl TmpfsGrowth {
    /// Fold in one tick's sightings (one per descriptor) and return the
    /// session's tmpfs bytes. Each file counts once, at the largest extent
    /// any sighting showed: by how far that rose above its last extent. A
    /// file first seen counts nothing (its extent is the baseline); one
    /// whose extent fell counts nothing and is measured from the lower
    /// extent on; one not seen this tick leaves the table. At most
    /// [`MAX_TMPFS_FDS_PER_SAMPLE`] sightings are taken, so the table is
    /// bounded whatever the reader returns.
    fn update(&mut self, sightings: &[TmpfsFile]) -> u64 {
        let mut now: HashMap<FileId, u64> = HashMap::new();
        for file in sightings.iter().take(MAX_TMPFS_FDS_PER_SAMPLE) {
            let extent = now.entry((file.dev, file.ino)).or_insert(0);
            *extent = (*extent).max(file.extent);
        }
        for (file, extent) in &now {
            if let Some(last) = self.last.get(file) {
                self.counted = self.counted.saturating_add(extent.saturating_sub(*last));
            }
        }
        self.last = now;
        self.counted
    }

    /// The files the table holds.
    fn files(&self) -> usize {
        self.last.len()
    }
}

/// Turns snapshots into monotonic session totals (see the module
/// documentation, "A process that leaves the tree").
#[derive(Debug, Default)]
struct Accumulator {
    root: Option<Identity>,
    /// Per tracked identity, the counts it is counted with.
    tracked: HashMap<Identity, ProcessCounters>,
    /// What processes that left the tree alive were last counted with.
    retired: ProcessCounters,
    /// The sum the next sample must rise above to advance the totals:
    /// after a clean sample its sum, otherwise the highest sum since the
    /// last clean one. `None` before the first sample.
    mark: Option<ProcessCounters>,
    /// The reported CPU and `/proc` byte totals.
    reported: ProcessCounters,
    tmpfs: TmpfsGrowth,
}

impl Accumulator {
    /// Whether a listing whose root is `root` is of the tree first seen; the
    /// first call adopts it.
    fn adopt_root(&mut self, root: Identity) -> bool {
        *self.root.get_or_insert(root) == root
    }

    /// The identities whose counts the totals carry.
    fn tracked(&self) -> impl Iterator<Item = Identity> + '_ {
        self.tracked.keys().copied()
    }

    /// Fold one snapshot in: one that is consistent, or a torn one taken
    /// anyway. Returns the new reported totals.
    fn fold(&mut self, snapshot: &Snapshot) -> ProcessCounters {
        let mut clean = !snapshot.truncated;
        let mut tracked = HashMap::with_capacity(snapshot.members.len());
        for member in &snapshot.members {
            let identity = member.process.identity();
            let previous = self.tracked.get(&identity).copied();
            match (member.present, member.counters) {
                // Existing at verification: no reading includes its use, and
                // its counters only grow, so its last counts are a floor.
                (true, Some(counters)) => {
                    tracked.insert(
                        identity,
                        previous.map_or(counters, |last| last.max(counters)),
                    );
                }
                // Torn, taken anyway: it still exists, so its use is in no
                // other reading; it keeps its last counts.
                (true, None) => {
                    clean = false;
                    if let Some(last) = previous {
                        tracked.insert(identity, last);
                    }
                }
                // Torn, taken anyway: it was reaped during the sample, and
                // its use may already be in its reaper's reading. Left out;
                // the mark holds until it shows up there.
                (false, _) => clean = false,
            }
        }
        for (identity, departure) in &snapshot.departed {
            let Some(last) = self.tracked.get(identity).copied() else {
                continue;
            };
            match departure {
                Departure::Released => {}
                Departure::DiedDuringSample => clean = false,
                Departure::Unreached => {
                    clean = false;
                    tracked.insert(*identity, last);
                }
                Departure::LeftAlive => self.retired = self.retired.saturating_add(last),
            }
        }
        self.tracked = tracked;
        let raw = self
            .tracked
            .values()
            .fold(self.retired, |sum, counters| sum.saturating_add(*counters));
        match self.mark {
            None => {
                self.reported = raw;
                self.mark = Some(raw);
            }
            Some(mark) => {
                self.reported = self.reported.saturating_add(raw.saturating_sub(mark));
                self.mark = Some(if clean { raw } else { mark.max(raw) });
            }
        }
        self.reported
    }
}

/// What one taken sample measured.
struct Measured {
    totals: Totals,
    tmpfs_files: usize,
    processes_read: usize,
    truncated: bool,
    torn: bool,
}

/// The outcome of one attempt at a sample.
enum Attempt {
    /// The recorded process is gone, or its pid is another process's.
    NoTree,
    /// The snapshot was torn and discarded.
    Discarded,
    /// The sample was taken.
    Taken(Measured),
}

/// The state the sampling thread owns.
struct Sampling<R: ProcessReader> {
    root: u32,
    config: SamplerConfig,
    reader: R,
    accumulator: Accumulator,
    stats: Arc<SamplerStats>,
    previous: Option<ResourceSample>,
    /// Torn samples discarded since the last one taken.
    consecutive_discards: u32,
    sink: WindowSink,
}

impl<R: ProcessReader> Sampling<R> {
    /// Whether the process whose parent is `ppid` is below the recorded
    /// process. A parent chain that cannot be followed to its end counts as
    /// below (the process then keeps its last counts and stays tracked,
    /// which is safe either way; leaving for good is decided only when the
    /// chain ends outside).
    fn below_root(&mut self, ppid: u32) -> bool {
        let mut pid = ppid;
        for _ in 0..MAX_ANCESTRY_HOPS {
            if pid == self.root {
                return true;
            }
            if pid <= 1 {
                return false;
            }
            match self.reader.parent_of(pid) {
                Some(parent) => pid = parent,
                None => return true,
            }
        }
        true
    }

    /// Phases 1–4 of a sample, and the tick's tmpfs reads.
    fn snapshot(&mut self) -> Option<Snapshot> {
        let max = self.config.max_processes.max(1);
        // Phase 1: the listing.
        let listing = self.reader.list_tree(self.root, max)?;
        let processes: Vec<ListedProcess> = listing.processes.iter().take(max).copied().collect();
        let root = processes.first()?;
        if !self.accumulator.adopt_root(root.identity()) {
            return None;
        }
        // Phase 2: the tracked processes the listing does not contain.
        let listed: HashSet<Identity> = processes.iter().map(ListedProcess::identity).collect();
        let unlisted: Vec<Identity> = self
            .accumulator
            .tracked()
            .filter(|identity| !listed.contains(identity))
            .collect();
        let mut departed = Vec::with_capacity(unlisted.len());
        let mut still_there = Vec::new();
        for identity in unlisted {
            match self.reader.presence(identity.0, identity.1) {
                Presence::Released => departed.push((identity, Departure::Released)),
                Presence::Present { .. } | Presence::Uncertain => still_there.push(identity),
            }
        }
        // Phase 3: the counters.
        let counters: Vec<Option<ProcessCounters>> =
            processes.iter().map(|process| self.reader.read(process)).collect();
        // Phase 4: verification, after every read.
        let mut members = Vec::with_capacity(processes.len());
        for (process, counters) in processes.iter().zip(counters) {
            let present = matches!(
                self.reader.presence(process.pid, process.start),
                Presence::Present { .. }
            );
            members.push(Member {
                process: *process,
                counters,
                present,
            });
        }
        for identity in still_there {
            let departure = match self.reader.presence(identity.0, identity.1) {
                Presence::Present { ppid } if self.below_root(ppid) => Departure::Unreached,
                Presence::Present { .. } => Departure::LeftAlive,
                Presence::Released | Presence::Uncertain => Departure::DiedDuringSample,
            };
            departed.push((identity, departure));
        }
        // tmpfs, outside the snapshot, on every tick: the files of the
        // members still there, each counted once however many hold it.
        let present: Vec<ListedProcess> = members
            .iter()
            .filter(|member| member.present)
            .map(|member| member.process)
            .collect();
        let sightings = self.reader.read_tmpfs(&present);
        self.accumulator.tmpfs.update(&sightings);
        Some(Snapshot {
            truncated: listing.truncated,
            members,
            departed,
        })
    }

    /// One attempt at a sample; a torn one is taken only when `force`d.
    fn attempt(&mut self, force: bool) -> Attempt {
        let Some(snapshot) = self.snapshot() else {
            return Attempt::NoTree;
        };
        let torn = snapshot.torn();
        if torn && !force {
            return Attempt::Discarded;
        }
        let counters = self.accumulator.fold(&snapshot);
        Attempt::Taken(Measured {
            totals: Totals {
                counters,
                tmpfs_write_bytes: self.accumulator.tmpfs.counted,
            },
            tmpfs_files: self.accumulator.tmpfs.files(),
            processes_read: snapshot.members.len(),
            truncated: snapshot.truncated,
            torn,
        })
    }

    /// Try a sample and emit the window it closes. A torn sample is
    /// discarded unless it is the `last` or [`MAX_CONSECUTIVE_DISCARDS`]
    /// were discarded before it. A sample that found no tree (the recorded
    /// process is gone) measures nothing and emits nothing.
    fn tick(&mut self, last: bool) {
        let force = last || self.consecutive_discards >= MAX_CONSECUTIVE_DISCARDS;
        let measured = match self.attempt(force) {
            Attempt::NoTree => return,
            Attempt::Discarded => {
                self.consecutive_discards = self.consecutive_discards.saturating_add(1);
                self.stats.discarded_samples.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Attempt::Taken(measured) => measured,
        };
        self.consecutive_discards = 0;
        let current = measured.totals.sample(Instant::now());
        let stats = &self.stats;
        stats.samples.fetch_add(1, Ordering::Relaxed);
        if measured.torn {
            stats.forced_samples.fetch_add(1, Ordering::Relaxed);
        }
        let read = measured.processes_read as u64;
        stats.processes_read.fetch_add(read, Ordering::Relaxed);
        stats.max_processes_read.fetch_max(read, Ordering::Relaxed);
        stats
            .tmpfs_write_bytes
            .store(measured.totals.tmpfs_write_bytes, Ordering::Relaxed);
        stats.tmpfs_files.store(measured.tmpfs_files as u64, Ordering::Relaxed);
        if measured.truncated {
            stats.truncated_samples.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(previous) = self.previous {
            (self.sink)(&SampleWindow {
                previous,
                current,
                processes_read: measured.processes_read,
                truncated: measured.truncated,
            });
            stats.windows.fetch_add(1, Ordering::Relaxed);
        }
        self.previous = Some(current);
    }

    /// Sample now and then on every tick until told to stop; then take the
    /// last sample.
    fn run(mut self, stop: mpsc::Receiver<()>) {
        let interval = self.config.interval.max(Duration::from_millis(1));
        let mut next = Instant::now();
        loop {
            let wait = next.saturating_duration_since(Instant::now());
            match stop.recv_timeout(wait) {
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            self.tick(false);
            next += interval;
            let now = Instant::now();
            if now > next {
                // Skip every tick the sample overran; never queue them.
                let behind = now.duration_since(next).as_nanos() / interval.as_nanos();
                let missed = u32::try_from(behind).unwrap_or(u32::MAX).saturating_add(1);
                self.stats.skipped_ticks.fetch_add(u64::from(missed), Ordering::Relaxed);
                next += interval.saturating_mul(missed);
            }
        }
        // The session's last window.
        self.tick(true);
    }
}

/// A running sampler of one recording's process tree. Stopped, with its last
/// window emitted, by [`Self::stop`] or when dropped.
pub struct ResourceSampler {
    stop: Option<mpsc::Sender<()>>,
    done: mpsc::Receiver<()>,
    thread: Option<std::thread::JoinHandle<()>>,
    stats: Arc<SamplerStats>,
}

impl std::fmt::Debug for ResourceSampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResourceSampler").field("stats", &self.stats.report()).finish()
    }
}

impl ResourceSampler {
    /// Start sampling the tree of the recorded process `root_pid` for the
    /// session `telemetry` exports, with the production reader and
    /// [`SamplerConfig::default`]. `None` — and no thread, no `/proc` read
    /// — when the session exports no telemetry, when the platform has no
    /// sampler (anything but Linux), or when the thread cannot start
    /// (logged; the recording goes on without the metrics).
    pub fn for_session(telemetry: &RecorderTelemetry, root_pid: u32) -> Option<Self> {
        if !telemetry.exports() {
            return None;
        }
        #[cfg(target_os = "linux")]
        {
            let sink_telemetry = telemetry.clone();
            let sampler = Self::start(
                root_pid,
                SamplerConfig::default(),
                LinuxProcessReader::new(),
                Box::new(move |window: &SampleWindow| {
                    sink_telemetry.observe_resource_window(&window.previous, &window.current);
                }),
            );
            match sampler {
                Ok(sampler) => {
                    #[cfg(feature = "test-support")]
                    test_support::register(root_pid, &sampler.stats);
                    Some(sampler)
                }
                Err(error) => {
                    tracing::warn!(%error, "the session's CPU and I/O are not sampled");
                    None
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = root_pid;
            None
        }
    }

    /// Start sampling the tree of `root` with `reader`, handing every window
    /// to `sink`, on a thread of its own. The first sample is taken at once.
    pub fn start<R: ProcessReader + 'static>(
        root: u32,
        config: SamplerConfig,
        reader: R,
        sink: WindowSink,
    ) -> std::io::Result<Self> {
        let stats = Arc::new(SamplerStats::default());
        let (stop_tx, stop_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let sampling = Sampling {
            root,
            config,
            reader,
            accumulator: Accumulator::default(),
            stats: Arc::clone(&stats),
            previous: None,
            consecutive_discards: 0,
            sink,
        };
        let thread =
            std::thread::Builder::new().name("ah-resource-sampler".into()).spawn(move || {
                sampling.run(stop_rx);
                let _ = done_tx.send(());
            })?;
        Ok(Self {
            stop: Some(stop_tx),
            done: done_rx,
            thread: Some(thread),
            stats,
        })
    }

    /// The sampler's counters so far.
    pub fn stats(&self) -> Arc<SamplerStats> {
        Arc::clone(&self.stats)
    }

    /// Stop: take the last sample, emit its window, and wait for the thread
    /// at most [`STOP_TIMEOUT`]. Returns what the sampler did.
    pub fn stop(mut self) -> SamplerReport {
        self.shut_down();
        self.stats.report()
    }

    fn shut_down(&mut self) {
        let Some(stop) = self.stop.take() else {
            return;
        };
        let _ = stop.send(());
        match self.done.recv_timeout(STOP_TIMEOUT) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(thread) = self.thread.take() {
                    let _ = thread.join();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Still in a sample: let it finish on its own. Its window,
                // if it comes after the session ended, is ignored.
                tracing::warn!("the resource sampler's last sample did not finish in time");
                self.thread.take();
            }
        }
    }
}

impl Drop for ResourceSampler {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// The production reader, over `/proc`.
#[cfg(target_os = "linux")]
pub struct LinuxProcessReader {
    clock_ticks_per_sec: u64,
    io: ah_hang_diag::progress::linux::IoSampler,
    /// Whether the kernel has per-thread `children` lists; decided on the
    /// first listing.
    children_lists: Option<bool>,
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for LinuxProcessReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinuxProcessReader")
            .field("children_lists", &self.children_lists)
            .finish_non_exhaustive()
    }
}

#[cfg(target_os = "linux")]
impl Default for LinuxProcessReader {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a `/proc/<pid>/stat` state is a process being reaped
/// (`EXIT_DEAD`; `x` on kernels before 3.13): its use may already be in its
/// parent's counters, or about to be.
#[cfg(target_os = "linux")]
fn is_being_reaped(state: char) -> bool {
    matches!(state, 'X' | 'x')
}

#[cfg(target_os = "linux")]
impl LinuxProcessReader {
    /// A reader with no history.
    pub fn new() -> Self {
        Self {
            clock_ticks_per_sec: ah_proc_inspect::linux::procfs::stat::clock_ticks_per_sec(),
            io: ah_hang_diag::progress::linux::IoSampler::new(),
            children_lists: None,
        }
    }

    fn listed(pid: u32) -> Option<ListedProcess> {
        let stat = ah_proc_inspect::linux::procfs::stat::read_stat(pid).ok()?;
        Some(ListedProcess {
            pid,
            ppid: stat.ppid,
            start: stat.starttime,
        })
    }

    /// The children of `pid`: the union of its threads' `children` lists.
    /// `None` when the lists do not exist (or `pid` is gone).
    fn children_of(pid: u32) -> Option<Vec<u32>> {
        let mut children = Vec::new();
        let mut any = false;
        for task in std::fs::read_dir(format!("/proc/{pid}/task")).ok()?.flatten() {
            let Ok(list) = std::fs::read_to_string(task.path().join("children")) else {
                continue;
            };
            any = true;
            children.extend(list.split_whitespace().filter_map(|child| child.parse::<u32>().ok()));
        }
        any.then_some(children)
    }

    /// Every process's parent, by one bounded scan of `/proc`.
    fn scan_parents() -> HashMap<u32, Vec<ListedProcess>> {
        let mut by_parent: HashMap<u32, Vec<ListedProcess>> = HashMap::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return by_parent;
        };
        for entry in entries.flatten().take(MAX_SCANNED_PROCESSES) {
            let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if let Some(process) = Self::listed(pid) {
                by_parent.entry(process.ppid).or_default().push(process);
            }
        }
        for children in by_parent.values_mut() {
            children.sort_by_key(|process| process.pid);
        }
        by_parent
    }
}

#[cfg(target_os = "linux")]
impl ProcessReader for LinuxProcessReader {
    fn list_tree(&mut self, root: u32, max: usize) -> Option<TreeListing> {
        let root_process = Self::listed(root)?;
        let max = max.max(1);
        let children_lists =
            *self.children_lists.get_or_insert_with(|| Self::children_of(root).is_some());
        let mut listing = TreeListing {
            processes: vec![root_process],
            truncated: false,
        };
        let mut seen = HashSet::from([root]);
        let mut queue = std::collections::VecDeque::from([root]);
        let scanned = (!children_lists).then(Self::scan_parents);
        while let Some(parent) = queue.pop_front() {
            let children: Vec<ListedProcess> = match &scanned {
                Some(by_parent) => by_parent.get(&parent).cloned().unwrap_or_default(),
                None => {
                    let mut pids = Self::children_of(parent).unwrap_or_default();
                    pids.sort_unstable();
                    pids.into_iter().filter_map(Self::listed).collect()
                }
            };
            for child in children {
                // A child listed under a parent it no longer has (it was
                // re-parented between the two reads) is not listed here.
                if child.ppid != parent || !seen.insert(child.pid) {
                    continue;
                }
                if listing.processes.len() >= max {
                    listing.truncated = true;
                    return Some(listing);
                }
                listing.processes.push(child);
                queue.push_back(child.pid);
            }
        }
        Some(listing)
    }

    fn read(&mut self, process: &ListedProcess) -> Option<ProcessCounters> {
        // A fresh `stat`, of the listed process only (same start time) and
        // not one being reaped.
        let stat = ah_proc_inspect::linux::procfs::stat::read_stat(process.pid).ok()?;
        if stat.starttime != process.start || is_being_reaped(stat.state_char) {
            return None;
        }
        let ticks = stat.total_cpu_ticks_with_reaped_children();
        // `io` is unreadable for another user's process and for a zombie
        // (EACCES): that reads as zero, which the accumulator never lets
        // lower a process's counts. A process that is gone fails the read.
        let io = self.io.sample_or_zero(process.pid).ok()?;
        Some(ProcessCounters {
            cpu_time_us: ticks.saturating_mul(1_000_000) / self.clock_ticks_per_sec.max(1),
            read_bytes: io.read_bytes,
            write_bytes: io.write_bytes,
        })
    }

    fn presence(&mut self, pid: u32, start: u64) -> Presence {
        use ah_proc_inspect::InspectError;
        match ah_proc_inspect::linux::procfs::stat::read_stat(pid) {
            Err(InspectError::ProcessExited(_) | InspectError::ProcessNotFound(_)) => {
                Presence::Released
            }
            Err(_) => Presence::Uncertain,
            Ok(stat) if stat.starttime != start => Presence::Released,
            Ok(stat) if is_being_reaped(stat.state_char) => Presence::Uncertain,
            Ok(stat) => Presence::Present { ppid: stat.ppid },
        }
    }

    fn parent_of(&mut self, pid: u32) -> Option<u32> {
        ah_proc_inspect::linux::procfs::stat::read_stat(pid).ok().map(|stat| stat.ppid)
    }

    fn read_tmpfs(&mut self, processes: &[ListedProcess]) -> Vec<TmpfsFile> {
        let mut scan = ah_hang_diag::progress::linux::TmpfsFileScan::new(
            MAX_TMPFS_FDS_PER_SAMPLE,
            TMPFS_SAMPLE_BUDGET,
        );
        let mut sightings = Vec::new();
        for process in processes {
            if scan.exhausted() {
                break;
            }
            // Phase 4 found this process present, but it may exit and its
            // pid be reused before this read. The files such a stranger
            // holds are measured by their own growth too: one a member also
            // holds is held by the session, whose tmpfs bytes count its
            // growth whoever writes it, and one only the stranger holds is
            // a first sighting (nothing counted) that leaves the table at
            // the next tick.
            let Some(files) = scan.files_of(process.pid) else {
                continue;
            };
            sightings.extend(files.into_iter().map(|file| TmpfsFile {
                pid: process.pid,
                fd: file.fd,
                dev: file.dev,
                ino: file.ino,
                extent: file.content_extent(),
            }));
        }
        sightings
    }
}

/// The samplers this process started, by the pid of the recorded process,
/// so a test of the recorder can see whether one ran
/// (`crates/ah-tui/src/record/passthrough_otel_tests.rs`). Compiled only
/// with the `test-support` feature.
#[cfg(feature = "test-support")]
pub mod test_support {
    use super::SamplerStats;
    use std::sync::{Arc, Mutex};

    /// The registry keeps the most recent samplers only.
    #[cfg(target_os = "linux")]
    const KEPT: usize = 64;

    static STARTED: Mutex<Vec<(u32, Arc<SamplerStats>)>> = Mutex::new(Vec::new());

    /// Record a started sampler. Only Linux starts samplers
    /// ([`super::ResourceSampler::for_session`]), so only Linux registers
    /// them; elsewhere [`started_for`] always answers `None`.
    #[cfg(target_os = "linux")]
    pub(super) fn register(root_pid: u32, stats: &Arc<SamplerStats>) {
        let mut started = STARTED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if started.len() >= KEPT {
            started.remove(0);
        }
        started.push((root_pid, Arc::clone(stats)));
    }

    /// The stats of the last sampler started for the recorded process
    /// `root_pid` in this process, if any was.
    pub fn started_for(root_pid: u32) -> Option<Arc<SamplerStats>> {
        STARTED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .rev()
            .find(|(pid, _)| *pid == root_pid)
            .map(|(_, stats)| Arc::clone(stats))
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "resource_sampler_tests.rs"]
mod tests;
