// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Writes to files on tmpfs, which `/proc/[pid]/io` does not charge.
//!
//! The file I/O signal on Linux is `read_bytes + write_bytes` from
//! `/proc/[pid]/io` ([`super::io`]). The kernel charges `write_bytes` when a
//! page-cache page is dirtied *in a file system that accounts writeback*
//! (`folio_account_dirtied`, which tmpfs and ramfs never reach: their backing
//! device has no writeback capability). So a command whose work lands in a
//! tmpfs file — a build or download into a tmpfs `/tmp`, the default on many
//! distributions, or anything under `/dev/shm` — shows no file I/O at all,
//! however much it writes.
//!
//! The counter that does see those writes, `wchar`, sees every other
//! `write(2)` too: to pipes, terminals and sockets. The spec keeps those out
//! of the file I/O signal (`specs/Agent-Anti-Halting.md` § "Implementation:
//! `HangDiagnosticEngine`", "Progress"): terminal output is the weak
//! `output_bytes` signal so that a spinner alone cannot pass for work, there
//! is no per-process network counter on either platform, and macOS's
//! `ri_logical_writes` — the counterpart of this signal — counts writes
//! through the file system only. So this module measures tmpfs file writes
//! from the file descriptors instead: for every descriptor of the process
//! that is open for writing on a **regular file on tmpfs or ramfs**, it reads
//! the file position (`/proc/[pid]/fdinfo/N`, `pos:`) and accumulates how far
//! it advanced since the last sample. Descriptors on any other file system
//! are left to `write_bytes`, which already counts them, so nothing is
//! counted twice.
//!
//! # Only growth that was observed counts
//!
//! A descriptor counts from where it is first seen, never from 0. Its
//! position says where the open file is, not what *this* process wrote: a
//! child inherits its parent's descriptors at their positions (a shell
//! script's `> /tmp/build.log` at 10 MB, say), and a descriptor duplicated
//! or reopened onto an existing file starts wherever that file is. Counting
//! those positions as new writes would let a stuck loop that keeps spawning
//! children (`sleep`, a retrying `curl`) pass for progress with every child.
//! The cost is the writes a descriptor made before its first sample, at most
//! one sampling interval's worth.
//!
//! # The file system is identified without touching the file
//!
//! A descriptor's file system is found from its `mnt_id` (`fdinfo`) and the
//! process's `/proc/[pid]/mountinfo`, both answered from kernel memory. Only a
//! descriptor already known to be on tmpfs or ramfs is `stat`ed (for its
//! inode and type), because `stat` and `statfs` on a FUSE or NFS file call
//! into its server and block while that server is hung — the very hang this
//! sampler may be diagnosing, with the agent's own FUSE file system among the
//! candidates (§ "Safety Invariants", 2).
//!
//! # What it cannot see, and what it counts twice
//!
//! The position is evidence of writes only while the descriptor is open, so
//! a file opened, written and closed entirely between two samples is missed,
//! as are `pwrite(2)` (which does not move the position) and writes through
//! a shared mapping. A command writing steadily into a file it holds open —
//! the case that was invisible — is seen. Reads through a read-write
//! descriptor also advance the position and are counted; tmpfs reads are no
//! more visible to `read_bytes` than its writes are to `write_bytes`. Every
//! descriptor sharing one open file description (`dup(2)`, `2>&1`, or one
//! inherited by a child that is sampled too) sees the same advance, so such
//! writes count once per descriptor: an overcount of writes that did happen,
//! never progress made up from none.
//!
//! # Bounds
//!
//! A sample examines at most [`MAX_FDS_PER_SAMPLE`] descriptors, in
//! `/proc/[pid]/fd` order, for at most [`SAMPLE_DEADLINE`]. Descriptors past
//! the count bound are not measured at all (the same ones each sample); one
//! cut off by the deadline keeps its previous position and is measured when a
//! later sample reaches it. Either way the signal can only undercount, which
//! is the behaviour without this module.
//!
//! # The open files themselves: [`TmpfsFileScan`]
//!
//! A caller that sums tmpfs writes over several processes cannot use the
//! positions: every process holding one open file description sees its
//! advance, so a parent and the child that writes through an inherited
//! descriptor would be charged the bytes twice. [`TmpfsFileScan`] reports, per
//! process, the tmpfs and ramfs regular files it holds open for writing —
//! found the same way, by `mnt_id` and `mountinfo` before any `stat` — each
//! identified by its device and inode and given with its size and the bytes
//! the file system has allocated to it, which together give its content
//! extent ([`OpenTmpfsFile::content_extent`]), so the caller can count each
//! file once, however many descriptors and processes hold it. One scan shares a budget of descriptors and wall-clock
//! time across every process it reads, and reads each mount namespace's
//! `mountinfo` once. The tracker above is unchanged.
//!
//! # References
//!
//! - proc(5), `/proc/[pid]/fdinfo/` and `/proc/[pid]/mountinfo`:
//!   <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - Documentation/filesystems/proc.rst (`write_bytes`) in the Linux kernel
//!   source: <https://docs.kernel.org/filesystems/proc.html>
//! - stat(2) (`st_blocks`, in 512-byte units):
//!   <https://man7.org/linux/man-pages/man2/stat.2.html>; tmpfs keeps it as
//!   the pages allocated to the file (`shmem_recalc_inode` in `mm/shmem.c`),
//!   ramfs leaves it at 0: <https://github.com/torvalds/linux/blob/master/mm/shmem.c>
//! - Mount ids are unique across the system's mount namespaces
//!   (`mnt_id` in proc(5)), so a mount id found in one namespace's
//!   `mountinfo` names the same mount in any other.

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// At most this many descriptors are examined per process and sample.
const MAX_FDS_PER_SAMPLE: usize = 4096;

/// Wall-clock bound on one process's sample (§ "Safety Invariants", 2). A
/// sample cut short keeps what it saw; the descriptors it did not reach keep
/// their previous positions and are measured next time.
const SAMPLE_DEADLINE: Duration = Duration::from_millis(50);

/// Past this many tracked processes, those that exited are forgotten.
const PRUNE_ABOVE_PIDS: usize = 1024;

/// `mountinfo` file system types whose writes `write_bytes` never charges.
/// tmpfs also backs `/dev/shm`; `devtmpfs` (device nodes) is not included.
const UNCHARGED_FS_TYPES: [(&str, UnchargedFs); 2] =
    [("tmpfs", UnchargedFs::Tmpfs), ("ramfs", UnchargedFs::Ramfs)];

/// A file system whose writes `write_bytes` never charges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnchargedFs {
    /// tmpfs: `st_blocks` counts the pages allocated to a file.
    Tmpfs,
    /// ramfs: `st_blocks` stays 0, so it says nothing.
    Ramfs,
}

/// One tracked descriptor: the file it named and its position then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrackedFd {
    dev: u64,
    ino: u64,
    pos: u64,
}

#[derive(Debug, Default)]
struct TrackedProcess {
    fds: HashMap<u32, TrackedFd>,
    /// Cumulative bytes the positions advanced, the value reported.
    written: u64,
}

/// Accumulates position growth of writable tmpfs file descriptors per
/// process, as a monotonic counter the progress sampler adds to `io_bytes`.
#[derive(Debug, Default)]
pub struct TmpfsWriteTracker {
    processes: Mutex<HashMap<u32, TrackedProcess>>,
}

/// A descriptor's `fdinfo` fields this module uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FdInfoFields {
    pos: u64,
    flags: u32,
    mnt_id: u32,
}

impl TmpfsWriteTracker {
    /// A tracker with no history.
    pub fn new() -> Self {
        Self::default()
    }

    /// The cumulative bytes written to tmpfs files by `pid`, as far as its
    /// descriptors show, since this tracker first sampled it. The first
    /// sample of a process is therefore 0.
    ///
    /// `None` when its descriptor table cannot be read (exited, or another
    /// user's process): the caller degrades to the other signals.
    pub fn sample(&self, pid: u32) -> Option<u64> {
        let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
        let mut processes = match self.processes.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if processes.len() > PRUNE_ABOVE_PIDS {
            processes.retain(|pid, _| Path::new(&format!("/proc/{pid}")).exists());
        }
        let process = processes.entry(pid).or_default();

        let deadline = Instant::now() + SAMPLE_DEADLINE;
        // Read once per sample, and only when a writable descriptor needs it.
        let mut uncharged_mounts: Option<HashSet<u32>> = None;
        let mut seen: HashMap<u32, TrackedFd> = HashMap::new();
        let mut complete = true;
        for (examined, entry) in entries.enumerate() {
            if examined >= MAX_FDS_PER_SAMPLE || Instant::now() >= deadline {
                complete = false;
                break;
            }
            let Ok(entry) = entry else { continue };
            let Some(fd) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Some(fields) = writable_fd(pid, fd) else {
                continue;
            };
            let mounts = uncharged_mounts.get_or_insert_with(|| uncharged_mount_ids(pid));
            if !mounts.contains(&fields.mnt_id) {
                continue;
            }
            let Some(current) = tmpfs_regular_file(pid, fd, fields.pos) else {
                continue;
            };
            let before = process.fds.get(&fd).copied();
            process.written = process.written.saturating_add(growth(before, current));
            seen.insert(fd, current);
        }
        if !complete {
            // Descriptors this sample did not reach keep their last position.
            for (fd, tracked) in &process.fds {
                seen.entry(*fd).or_insert(*tracked);
            }
        }
        process.fds = seen;
        Some(process.written)
    }
}

/// How far a descriptor's position advanced since it was last seen.
///
/// A descriptor not seen before, or whose number now names another file, is
/// a new baseline and counts nothing (see "Only growth that was observed
/// counts" above). A position that went back (a seek, or the same file
/// reopened under the same number) is a new baseline too, not negative
/// progress.
fn growth(before: Option<TrackedFd>, now: TrackedFd) -> u64 {
    match before {
        Some(before) if before.dev == now.dev && before.ino == now.ino => {
            now.pos.saturating_sub(before.pos)
        }
        _ => 0,
    }
}

/// The `fdinfo` of `fd` of `pid` when it is open for writing.
fn writable_fd(pid: u32, fd: u32) -> Option<FdInfoFields> {
    let info = std::fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}")).ok()?;
    let fields = parse_fdinfo(&info)?;
    // `O_PATH` descriptors have access mode 0 (`O_RDONLY`) and are skipped
    // with the read-only ones.
    let access = fields.flags & libc::O_ACCMODE as u32;
    (access != libc::O_RDONLY as u32).then_some(fields)
}

/// The file `fd` of `pid` names, at `pos`, when it is a regular file. Called
/// only for a descriptor on tmpfs or ramfs, whose `stat` is answered from
/// memory; the magic link resolves to the open file itself, even unlinked,
/// without opening anything.
fn tmpfs_regular_file(pid: u32, fd: u32, pos: u64) -> Option<TrackedFd> {
    let metadata = std::fs::metadata(format!("/proc/{pid}/fd/{fd}")).ok()?;
    metadata.is_file().then(|| TrackedFd {
        dev: metadata.dev(),
        ino: metadata.ino(),
        pos,
    })
}

/// The mount ids of `pid`'s mount namespace whose file system is tmpfs or
/// ramfs; empty when its `mountinfo` cannot be read, so nothing is counted.
fn uncharged_mount_ids(pid: u32) -> HashSet<u32> {
    std::fs::read_to_string(format!("/proc/{pid}/mountinfo"))
        .map(|content| parse_uncharged_mount_ids(&content))
        .unwrap_or_default()
}

/// The mount ids of [`parse_uncharged_mounts`].
fn parse_uncharged_mount_ids(content: &str) -> HashSet<u32> {
    parse_uncharged_mounts(content).into_keys().collect()
}

/// Parses `mountinfo` lines (proc(5)): `<mount id> <parent id> <major:minor>
/// <root> <mount point> <options> [<optional fields>...] - <fs type> <source>
/// <super options>`. The optional fields vary in number, so the type is the
/// field after the lone `-`. Returns the tmpfs and ramfs mounts, by id.
fn parse_uncharged_mounts(content: &str) -> HashMap<u32, UnchargedFs> {
    content
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let id = fields.next()?.parse::<u32>().ok()?;
            let fs_type = fields.skip_while(|field| *field != "-").nth(1)?;
            UNCHARGED_FS_TYPES
                .iter()
                .find(|(name, _)| *name == fs_type)
                .map(|(_, fs)| (id, *fs))
        })
        .collect()
}

/// One tmpfs or ramfs regular file a process holds open for writing, as
/// one look at one of its descriptors saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenTmpfsFile {
    /// The descriptor it was seen through.
    pub fd: u32,
    /// The file's device (`st_dev`); with `ino` it identifies the file,
    /// whichever descriptor or process holds it.
    pub dev: u64,
    /// The file's inode number (`st_ino`).
    pub ino: u64,
    /// The file's size (`st_size`).
    pub size: u64,
    /// The bytes the file system has allocated to the file (`st_blocks` ×
    /// 512) on tmpfs; `None` on ramfs, which does not keep it.
    pub allocated: Option<u64>,
}

impl OpenTmpfsFile {
    /// The part of the file's size that the file system holds content for,
    /// as one look sees it: on tmpfs its size, capped by the memory tmpfs has
    /// allocated to it; on ramfs, which keeps no allocation, its size.
    ///
    /// The cap keeps out an extension that allocates nothing (`ftruncate(2)`,
    /// or a seek past the end before a write): its holes count only once
    /// tmpfs allocates their pages. Everything that allocates a page counts:
    /// `write(2)`, a store through a shared mapping, `fallocate(2)`, and a
    /// read through a shared mapping of a page never written, which makes
    /// tmpfs allocate it. The allocation is whole pages, so a write into a
    /// hole counts the page it allocates, and the cap by the size keeps a
    /// partly filled last page at the bytes it holds.
    pub fn content_extent(&self) -> u64 {
        self.allocated.map_or(self.size, |allocated| self.size.min(allocated))
    }
}

/// Lists the tmpfs and ramfs regular files that processes hold open for
/// writing (see the module documentation, "The open files themselves"),
/// over one budget shared by every process the scan reads: at most so many
/// descriptors examined in all, and nothing begun past a deadline. Each
/// process is also held to the tracker's own bounds
/// ([`MAX_FDS_PER_SAMPLE`] descriptors, [`SAMPLE_DEADLINE`]). A process the
/// budget does not reach, and the descriptors past it, are not reported:
/// the caller sees fewer files, never wrong ones.
#[derive(Debug)]
pub struct TmpfsFileScan {
    fds_left: usize,
    deadline: Instant,
    /// Per mount namespace (the `/proc/<pid>/ns/mnt` link), its tmpfs and
    /// ramfs mounts, read once per scan.
    mounts: HashMap<std::ffi::OsString, HashMap<u32, UnchargedFs>>,
}

impl TmpfsFileScan {
    /// A scan that examines at most `max_fds` descriptors in all and begins
    /// none after `budget` from now.
    pub fn new(max_fds: usize, budget: Duration) -> Self {
        let now = Instant::now();
        Self {
            fds_left: max_fds,
            // A budget too large to represent is no deadline at all.
            deadline: now.checked_add(budget).unwrap_or(now + Duration::from_secs(86_400)),
            mounts: HashMap::new(),
        }
    }

    /// Whether the budget is spent: no further process is read.
    pub fn exhausted(&self) -> bool {
        self.fds_left == 0 || Instant::now() >= self.deadline
    }

    /// The tmpfs and ramfs regular files `pid` holds open for writing, one
    /// entry per descriptor (a file open on several descriptors appears
    /// once for each). `None` when its descriptor table cannot be read
    /// (exited, or another user's process) or the budget is spent.
    pub fn files_of(&mut self, pid: u32) -> Option<Vec<OpenTmpfsFile>> {
        if self.exhausted() {
            return None;
        }
        let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
        let deadline = self.deadline.min(Instant::now() + SAMPLE_DEADLINE);
        // The descriptors this process may still examine: its own bound, and
        // what is left of the scan's.
        let mut mounts: Option<&HashMap<u32, UnchargedFs>> = None;
        let mut files = Vec::new();
        for (examined, entry) in entries.enumerate() {
            if examined >= MAX_FDS_PER_SAMPLE || self.fds_left == 0 || Instant::now() >= deadline {
                break;
            }
            self.fds_left -= 1;
            let Ok(entry) = entry else { continue };
            let Some(fd) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Some(fields) = writable_fd(pid, fd) else {
                continue;
            };
            let table = match mounts {
                Some(table) => table,
                None => {
                    let table = Self::mounts_of(&mut self.mounts, pid);
                    mounts = Some(table);
                    table
                }
            };
            let Some(fs) = table.get(&fields.mnt_id).copied() else {
                continue;
            };
            // On tmpfs or ramfs, so the `stat` is answered from memory (see
            // "The file system is identified without touching the file").
            let Ok(metadata) = std::fs::metadata(format!("/proc/{pid}/fd/{fd}")) else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            files.push(OpenTmpfsFile {
                fd,
                dev: metadata.dev(),
                ino: metadata.ino(),
                size: metadata.size(),
                allocated: (fs == UnchargedFs::Tmpfs)
                    .then(|| metadata.blocks().saturating_mul(512)),
            });
        }
        Some(files)
    }

    /// The tmpfs and ramfs mounts of `pid`'s mount namespace, from the
    /// cache or its `mountinfo`. Processes whose namespace link cannot be
    /// read share one entry. A mount id is unique system-wide, so a table
    /// read for another process of another namespace can only lack the id,
    /// never give it to another mount: such a table makes the scan miss
    /// files, never misclassify one.
    fn mounts_of(
        cache: &mut HashMap<std::ffi::OsString, HashMap<u32, UnchargedFs>>,
        pid: u32,
    ) -> &HashMap<u32, UnchargedFs> {
        let namespace = std::fs::read_link(format!("/proc/{pid}/ns/mnt"))
            .map(std::path::PathBuf::into_os_string)
            .unwrap_or_default();
        cache.entry(namespace).or_insert_with(|| {
            std::fs::read_to_string(format!("/proc/{pid}/mountinfo"))
                .map(|content| parse_uncharged_mounts(&content))
                .unwrap_or_default()
        })
    }
}

/// Parses the `pos:` (decimal), `flags:` (octal) and `mnt_id:` (decimal)
/// lines of an `fdinfo` file; `None` when any is missing or malformed.
fn parse_fdinfo(content: &str) -> Option<FdInfoFields> {
    let mut pos = None;
    let mut flags = None;
    let mut mnt_id = None;
    for line in content.lines() {
        if let Some(value) = line.strip_prefix("pos:") {
            pos = value.trim().parse::<u64>().ok();
        } else if let Some(value) = line.strip_prefix("flags:") {
            flags = u32::from_str_radix(value.trim(), 8).ok();
        } else if let Some(value) = line.strip_prefix("mnt_id:") {
            mnt_id = value.trim().parse::<u32>().ok();
        }
    }
    Some(FdInfoFields {
        pos: pos?,
        flags: flags?,
        mnt_id: mnt_id?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    const CHUNK: usize = 4096;
    const CHUNKS: usize = 64;

    fn tracked(ino: u64, pos: u64) -> TrackedFd {
        TrackedFd { dev: 1, ino, pos }
    }

    #[test]
    fn parses_pos_octal_flags_and_mount_id() {
        let info = "pos:\t8192\nflags:\t02102001\nmnt_id:\t25\nino:\t42\n";
        assert_eq!(
            parse_fdinfo(info),
            Some(FdInfoFields {
                pos: 8192,
                flags: 0o2102001,
                mnt_id: 25
            })
        );
        assert_eq!(parse_fdinfo("flags:\t02\nmnt_id:\t1\n"), None);
        assert_eq!(parse_fdinfo("pos:\t0\nflags:\t02\n"), None, "no mnt_id");
        assert_eq!(
            parse_fdinfo("pos:\t1\nflags:\t9\nmnt_id:\t1\n"),
            None,
            "flags are octal"
        );
    }

    #[test]
    fn mountinfo_types_come_after_the_separator() {
        let mountinfo = "\
22 1 254:1 / / rw,relatime shared:1 - ext4 /dev/vda rw
25 22 0:21 / /dev/shm rw,nosuid,nodev shared:3 - tmpfs tmpfs rw
26 22 0:22 / /run rw,nosuid master:4 shared:5 - tmpfs tmpfs rw,mode=755
27 22 0:5 / /dev rw,nosuid - devtmpfs devtmpfs rw,size=4096k
28 22 0:40 / /mnt/fuse rw,nosuid - fuse.agentfs agentfs rw
29 22 0:41 / /mnt/ram rw - ramfs none rw
30 22 0:42 / /mnt/odd rw - - tmpfs rw
garbage
";
        let ids = parse_uncharged_mount_ids(mountinfo);
        assert_eq!(ids, HashSet::from([25, 26, 29]));
        let mounts = parse_uncharged_mounts(mountinfo);
        assert_eq!(
            mounts,
            HashMap::from([
                (25, UnchargedFs::Tmpfs),
                (26, UnchargedFs::Tmpfs),
                (29, UnchargedFs::Ramfs)
            ])
        );
    }

    fn open_file(size: u64, allocated: Option<u64>) -> OpenTmpfsFile {
        OpenTmpfsFile {
            fd: 3,
            dev: 1,
            ino: 7,
            size,
            allocated,
        }
    }

    #[test]
    fn the_content_extent_is_the_size_capped_by_the_allocation() {
        assert_eq!(
            open_file(10, Some(4096)).content_extent(),
            10,
            "a partly written page"
        );
        assert_eq!(
            open_file(1 << 30, Some(0)).content_extent(),
            0,
            "ftruncate: a hole"
        );
        assert_eq!(
            open_file(1 << 30, Some(8192)).content_extent(),
            8192,
            "two pages of a sparse file written"
        );
        assert_eq!(
            open_file(12_345, None).content_extent(),
            12_345,
            "ramfs keeps no allocation"
        );
    }

    #[test]
    fn growth_counts_only_observed_advance() {
        assert_eq!(growth(Some(tracked(7, 100)), tracked(7, 4196)), 4096);
        assert_eq!(
            growth(None, tracked(7, 1 << 20)),
            0,
            "new: from here, whatever its position"
        );
        assert_eq!(
            growth(Some(tracked(7, 9000)), tracked(7, 10)),
            0,
            "seek back"
        );
        assert_eq!(
            growth(Some(tracked(7, 9000)), tracked(8, 1 << 20)),
            0,
            "the number now names another file: from here"
        );
    }

    /// `/dev/shm` is tmpfs on every Linux host the suite runs on; a host
    /// where it is not cannot exercise this module and says so.
    fn shm_file(test: &str) -> (std::fs::File, std::path::PathBuf) {
        let own = uncharged_mount_ids(std::process::id());
        let shm = Path::new("/dev/shm");
        let path = shm.join(format!("ah-hang-diag-{test}-{}", std::process::id()));
        let file = std::fs::File::create(&path).expect("create a file in /dev/shm");
        let fdinfo = std::fs::read_to_string(format!(
            "/proc/self/fdinfo/{}",
            std::os::fd::AsRawFd::as_raw_fd(&file)
        ))
        .expect("own fdinfo");
        let mnt_id = parse_fdinfo(&fdinfo).expect("fdinfo fields").mnt_id;
        assert!(
            own.contains(&mnt_id),
            "/dev/shm is not tmpfs on this host; the test needs a tmpfs directory"
        );
        (file, path)
    }

    /// The case `/proc/[pid]/io` misses: writes into a tmpfs file held open
    /// count, chunk for chunk, from the descriptor's position.
    #[test]
    #[serial_test::serial(tmpfs_writes)]
    fn writes_to_an_open_tmpfs_file_are_counted() {
        let tracker = TmpfsWriteTracker::new();
        let pid = std::process::id();
        let (mut file, path) = shm_file("tmpfs-writes");
        let before = tracker.sample(pid).expect("own descriptor table");
        for _ in 0..CHUNKS {
            file.write_all(&[b'x'; CHUNK]).expect("write");
        }
        let after = tracker.sample(pid).expect("own descriptor table");
        drop(file);
        let _ = std::fs::remove_file(&path);
        // A lower bound: other tests of this process may hold tmpfs files.
        assert!(
            after - before >= (CHUNK * CHUNKS) as u64,
            "{before} -> {after}"
        );
    }

    /// A descriptor's position is not what the process wrote: a process's
    /// first sample, and a descriptor duplicated (or inherited) at a large
    /// position, count nothing until the position moves.
    #[test]
    #[serial_test::serial(tmpfs_writes)]
    fn a_position_reached_before_the_first_sample_is_not_counted() {
        let (mut file, path) = shm_file("first-sight");
        for _ in 0..CHUNKS {
            file.write_all(&[b'z'; CHUNK]).expect("write");
        }
        let tracker = TmpfsWriteTracker::new();
        let pid = std::process::id();
        let first = tracker.sample(pid).expect("own descriptor table");
        let duplicate = file.try_clone().expect("dup");
        let after_dup = tracker.sample(pid).expect("own descriptor table");
        drop(duplicate);
        drop(file);
        let _ = std::fs::remove_file(&path);
        assert_eq!(first, 0, "a process's first sample is a baseline");
        assert!(
            after_dup < (CHUNK * CHUNKS) as u64,
            "the duplicate's position is not new writes: {after_dup}"
        );
    }

    /// The scan's view of one file of this process, by the file's identity.
    fn scanned(path: &Path) -> Vec<OpenTmpfsFile> {
        let metadata = std::fs::metadata(path).expect("stat the file");
        TmpfsFileScan::new(usize::MAX, Duration::from_secs(5))
            .files_of(std::process::id())
            .expect("own descriptor table")
            .into_iter()
            .filter(|file| file.dev == metadata.dev() && file.ino == metadata.ino())
            .collect()
    }

    /// A tmpfs file open for writing is reported, once per descriptor, with
    /// its size and content extent; one open only for reading is not.
    #[test]
    #[serial_test::serial(tmpfs_writes)]
    fn the_scan_reports_tmpfs_files_open_for_writing_by_identity() {
        let (mut file, path) = shm_file("scan");
        file.write_all(&[b'w'; CHUNK * 3 + 5]).expect("write");
        let size = (CHUNK * 3 + 5) as u64;
        let one = scanned(&path);
        let duplicate = file.try_clone().expect("dup");
        let two = scanned(&path);
        drop(duplicate);
        drop(file);
        let reader = std::fs::File::open(&path).expect("open for reading");
        let read_only = scanned(&path);
        drop(reader);
        let _ = std::fs::remove_file(&path);
        assert_eq!(one.len(), 1, "{one:?}");
        assert_eq!(one[0].size, size);
        assert_eq!(one[0].content_extent(), size, "{one:?}");
        assert!(one[0].allocated.is_some_and(|allocated| allocated >= size));
        assert_eq!(two.len(), 2, "one entry per descriptor: {two:?}");
        assert!(two.iter().all(|file| file.size == size));
        assert!(read_only.is_empty(), "{read_only:?}");
    }

    /// A file extended without writing is sparse: its size grows, its
    /// content extent does not until the hole is written.
    #[test]
    #[serial_test::serial(tmpfs_writes)]
    fn a_tmpfs_file_extended_without_writing_has_no_content_extent() {
        use std::io::{Seek, SeekFrom};
        let (mut file, path) = shm_file("sparse");
        file.set_len(64 << 20).expect("ftruncate");
        let extended = scanned(&path);
        file.seek(SeekFrom::Start(0)).expect("seek");
        file.write_all(&[b's'; CHUNK]).expect("write");
        let written = scanned(&path);
        drop(file);
        let _ = std::fs::remove_file(&path);
        assert_eq!(extended.len(), 1, "{extended:?}");
        assert_eq!(extended[0].size, 64 << 20);
        assert_eq!(extended[0].content_extent(), 0, "{extended:?}");
        assert_eq!(written[0].content_extent(), CHUNK as u64, "{written:?}");
    }

    /// The budget is shared: a scan of at most one descriptor is spent
    /// after it, and reads no further process.
    #[test]
    fn the_scan_budget_is_shared_across_processes() {
        let pid = std::process::id();
        let mut scan = TmpfsFileScan::new(1, Duration::from_secs(5));
        assert!(!scan.exhausted());
        assert!(scan.files_of(pid).is_some());
        assert!(scan.exhausted());
        assert_eq!(scan.files_of(pid), None);
        let mut late = TmpfsFileScan::new(usize::MAX, Duration::ZERO);
        assert!(late.exhausted(), "past its deadline");
        assert_eq!(late.files_of(pid), None);
        assert_eq!(
            TmpfsFileScan::new(usize::MAX, Duration::from_secs(5)).files_of(u32::MAX),
            None,
            "no such process"
        );
    }

    /// Writes to a pipe are not file I/O: the tracker does not count them,
    /// though `wchar` does.
    #[test]
    #[serial_test::serial(tmpfs_writes)]
    fn writes_to_a_pipe_are_not_counted() {
        let tracker = TmpfsWriteTracker::new();
        let pid = std::process::id();
        let (mut reader, mut writer) = std::io::pipe().expect("pipe");
        let drain = std::thread::spawn(move || {
            let mut sink = Vec::new();
            let _ = reader.read_to_end(&mut sink);
            sink.len()
        });
        let before = tracker.sample(pid).expect("own descriptor table");
        for _ in 0..CHUNKS {
            writer.write_all(&[b'y'; CHUNK]).expect("write");
        }
        let fds = std::fs::read_dir("/proc/self/fd").map(|d| d.count()).unwrap_or(0);
        let after = tracker.sample(pid).expect("own descriptor table");
        drop(writer);
        assert_eq!(drain.join().ok(), Some(CHUNK * CHUNKS));
        // The tmpfs-writing tests of this module are serialized with this
        // one; anything else would have to write 256 KiB to an open tmpfs
        // file during the test to reach the bound.
        assert!(
            after - before < (CHUNK * CHUNKS) as u64,
            "{before} -> {after} over {fds} descriptors"
        );
    }
}
