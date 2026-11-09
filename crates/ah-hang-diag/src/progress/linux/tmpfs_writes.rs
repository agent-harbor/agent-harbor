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
//! # What it cannot see
//!
//! The position is evidence of writes only while the descriptor is open, so
//! a file opened, written and closed entirely between two samples is missed,
//! as are `pwrite(2)` (which does not move the position) and writes through
//! a shared mapping. A command writing steadily into a file it holds open —
//! the case that was invisible — is seen. Reads through a read-write
//! descriptor also advance the position and are counted; tmpfs reads are no
//! more visible to `read_bytes` than its writes are to `write_bytes`.
//!
//! # References
//!
//! - proc(5), `/proc/[pid]/fdinfo/`: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - statfs(2), `TMPFS_MAGIC`: <https://man7.org/linux/man-pages/man2/statfs.2.html>
//! - Documentation/filesystems/proc.rst (`write_bytes`) in the Linux kernel
//!   source: <https://docs.kernel.org/filesystems/proc.html>

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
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

/// statfs(2) `f_type` of tmpfs and ramfs (`include/uapi/linux/magic.h`).
const TMPFS_MAGIC: u32 = 0x0102_1994;
const RAMFS_MAGIC: u32 = 0x8584_58f6;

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
}

impl TmpfsWriteTracker {
    /// A tracker with no history.
    pub fn new() -> Self {
        Self::default()
    }

    /// The cumulative bytes written to tmpfs files by `pid`, as far as its
    /// descriptors show.
    ///
    /// `None` when its descriptor table cannot be read (exited, or another
    /// user's process): the caller degrades to the other signals.
    pub fn sample(&self, pid: u32) -> Option<u64> {
        let fd_dir = format!("/proc/{pid}/fd");
        let entries = std::fs::read_dir(&fd_dir).ok()?;
        let mut processes = match self.processes.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if processes.len() > PRUNE_ABOVE_PIDS {
            processes.retain(|pid, _| Path::new(&format!("/proc/{pid}")).exists());
        }
        let process = processes.entry(pid).or_default();

        let deadline = Instant::now() + SAMPLE_DEADLINE;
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
            let Some(now) = writable_tmpfs_file(pid, fd) else {
                continue;
            };
            let (current, append) = now;
            let before = process.fds.get(&fd).copied();
            process.written = process.written.saturating_add(growth(before, current, append));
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
/// A descriptor not seen before (or now naming another file) counts from 0:
/// what it has written since it was opened — the same convention as a new
/// process, which contributes everything it has done. An `O_APPEND`
/// descriptor's position is the file's size after its last write, not what
/// it wrote, so a new one counts only from where it is first seen. A
/// position that went back (a seek, or the same file reopened under the same
/// number) is a new baseline, not negative progress.
fn growth(before: Option<TrackedFd>, now: TrackedFd, append: bool) -> u64 {
    match before {
        Some(before) if before.dev == now.dev && before.ino == now.ino => {
            now.pos.saturating_sub(before.pos)
        }
        _ if append => 0,
        _ => now.pos,
    }
}

/// The descriptor's file and position, and whether it appends, when `fd` of
/// `pid` is open for writing on a regular file on tmpfs or ramfs.
fn writable_tmpfs_file(pid: u32, fd: u32) -> Option<(TrackedFd, bool)> {
    let info = std::fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}")).ok()?;
    let fields = parse_fdinfo(&info)?;
    // `O_PATH` descriptors have access mode 0 (`O_RDONLY`) and are skipped
    // with the read-only ones.
    let access = fields.flags & libc::O_ACCMODE as u32;
    if access == libc::O_RDONLY as u32 {
        return None;
    }
    // The magic link resolves to the open file itself (even when unlinked)
    // without opening anything, so a FIFO or a terminal is never touched.
    let link = format!("/proc/{pid}/fd/{fd}");
    let metadata = std::fs::metadata(&link).ok()?;
    if !metadata.is_file() || !is_tmpfs(Path::new(&link)) {
        return None;
    }
    let append = fields.flags & libc::O_APPEND as u32 != 0;
    Some((
        TrackedFd {
            dev: metadata.dev(),
            ino: metadata.ino(),
            pos: fields.pos,
        },
        append,
    ))
}

/// Whether `path` is on a file system whose writes `write_bytes` does not
/// charge: tmpfs (which also backs `/dev/shm` and memfds) or ramfs.
fn is_tmpfs(path: &Path) -> bool {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `statfs` writes only into the zeroed buffer it is given, and
    // `c_path` is a NUL-terminated string that outlives the call.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } != 0 {
        return false;
    }
    // `f_type` is a word whose width and signedness vary by architecture;
    // the magic numbers are 32-bit.
    let kind = stat.f_type as u32;
    kind == TMPFS_MAGIC || kind == RAMFS_MAGIC
}

/// Parses the `pos:` (decimal) and `flags:` (octal) lines of an `fdinfo`
/// file; `None` when either is missing or malformed.
fn parse_fdinfo(content: &str) -> Option<FdInfoFields> {
    let mut pos = None;
    let mut flags = None;
    for line in content.lines() {
        if let Some(value) = line.strip_prefix("pos:") {
            pos = value.trim().parse::<u64>().ok();
        } else if let Some(value) = line.strip_prefix("flags:") {
            flags = u32::from_str_radix(value.trim(), 8).ok();
        }
    }
    Some(FdInfoFields {
        pos: pos?,
        flags: flags?,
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
    fn parses_pos_and_octal_flags() {
        let info = "pos:\t8192\nflags:\t02102001\nmnt_id:\t25\nino:\t42\n";
        assert_eq!(
            parse_fdinfo(info),
            Some(FdInfoFields {
                pos: 8192,
                flags: 0o2102001
            })
        );
        assert_eq!(parse_fdinfo("flags:\t02\n"), None);
        assert_eq!(
            parse_fdinfo("pos:\t1\nflags:\t9\n"),
            None,
            "flags are octal"
        );
    }

    #[test]
    fn growth_counts_advance_and_new_descriptors_but_never_goes_back() {
        assert_eq!(growth(Some(tracked(7, 100)), tracked(7, 4196), false), 4096);
        assert_eq!(
            growth(None, tracked(7, 4096), false),
            4096,
            "new: since open"
        );
        assert_eq!(
            growth(None, tracked(7, 1 << 20), true),
            0,
            "new O_APPEND: from here"
        );
        assert_eq!(
            growth(Some(tracked(7, 9000)), tracked(7, 10), false),
            0,
            "seek back"
        );
        assert_eq!(
            growth(Some(tracked(7, 9000)), tracked(8, 10), false),
            10,
            "the number now names another file, opened since"
        );
    }

    /// `/dev/shm` is tmpfs on every Linux host the suite runs on; a host
    /// where it is not cannot exercise this module and says so.
    fn shm_file(test: &str) -> (std::fs::File, std::path::PathBuf) {
        let shm = Path::new("/dev/shm");
        assert!(
            is_tmpfs(shm),
            "/dev/shm is not tmpfs on this host; the test needs a tmpfs directory"
        );
        let path = shm.join(format!("ah-hang-diag-{test}-{}", std::process::id()));
        let file = std::fs::File::create(&path).expect("create a file in /dev/shm");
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
