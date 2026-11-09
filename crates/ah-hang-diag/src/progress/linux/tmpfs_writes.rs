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
//! # References
//!
//! - proc(5), `/proc/[pid]/fdinfo/` and `/proc/[pid]/mountinfo`:
//!   <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - Documentation/filesystems/proc.rst (`write_bytes`) in the Linux kernel
//!   source: <https://docs.kernel.org/filesystems/proc.html>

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
const UNCHARGED_FS_TYPES: [&str; 2] = ["tmpfs", "ramfs"];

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

/// Parses `mountinfo` lines (proc(5)): `<mount id> <parent id> <major:minor>
/// <root> <mount point> <options> [<optional fields>...] - <fs type> <source>
/// <super options>`. The optional fields vary in number, so the type is the
/// field after the lone `-`.
fn parse_uncharged_mount_ids(content: &str) -> HashSet<u32> {
    content
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let id = fields.next()?.parse::<u32>().ok()?;
            let fs_type = fields.skip_while(|field| *field != "-").nth(1)?;
            UNCHARGED_FS_TYPES.contains(&fs_type).then_some(id)
        })
        .collect()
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
