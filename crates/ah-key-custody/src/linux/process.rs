// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the kernel says about a peer process, read through `/proc` while a
//! pidfd keeps the reading bound to that process.
//!
//! The order is what makes it race-free: `/proc/<pid>` is opened as a
//! directory first, and only then is the pidfd checked to be alive. A live
//! process's pid cannot have been reused, so the directory is that process's,
//! and everything read through it afterwards describes it (or fails, once it
//! is gone). The executable is read at the start and again at the end; a
//! process that called `execve(2)` in between is refused rather than judged
//! by a mix of two programs.

use std::io;
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::path::PathBuf;

use super::sys;
use crate::protocol::{Refusal, RefusalCode};

/// The executable a process runs, as `/proc/<pid>/exe` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutableInfo {
    /// The kernel's path for it, ` (deleted)` appended when it was unlinked.
    pub path: PathBuf,
    /// Device of the file the process runs (not of a path to it).
    pub dev: u64,
    /// Inode of that file.
    pub ino: u64,
    /// Owner uid of that file.
    pub owner_uid: u32,
    /// Its mode bits.
    pub mode: u32,
    /// Its link count; 0 once every name of it was unlinked.
    pub nlink: u64,
}

/// One executable mapping of a process (`/proc/<pid>/maps`, `x` permission).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutableMapping {
    /// A file mapping, by the kernel's path for the file.
    File(PathBuf),
    /// Anonymous memory, or a pseudo-mapping such as `[vdso]`.
    Anonymous(String),
}

/// A peer process, as read through its pidfd.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessSnapshot {
    /// Its pid in this PID namespace.
    pub pid: i32,
    /// Real, effective, saved and filesystem uid (`/proc/<pid>/status`).
    pub uids: [u32; 4],
    /// The pid of the process tracing it, 0 when none (`TracerPid:`).
    pub tracer_pid: i32,
    /// The executable it runs.
    pub executable: ExecutableInfo,
    /// Every executable mapping.
    pub executable_mappings: Vec<ExecutableMapping>,
}

/// Read the process `pidfd` refers to. Refusals carry the reason the process
/// cannot be judged: it exited, it is not visible from this PID namespace,
/// this process may not inspect it, or it ran another program meanwhile.
pub fn snapshot(pidfd: &OwnedFd) -> Result<ProcessSnapshot, Refusal> {
    let pidfd = pidfd.as_fd();
    let pid = match sys::pidfd_pid(pidfd) {
        Ok(Some(pid)) if pid > 0 => pid,
        Ok(Some(-1)) => return Err(exited()),
        Ok(Some(_)) => {
            return Err(Refusal::new(
                RefusalCode::InspectionFailed,
                "the peer is not visible from the custodian's PID namespace",
            ));
        }
        Ok(None) => {
            return Err(Refusal::new(
                RefusalCode::NoSenderIdentity,
                "the descriptor the kernel attached is not a pidfd",
            ));
        }
        Err(error) => {
            return Err(Refusal::new(
                RefusalCode::InspectionFailed,
                format!("cannot read the pidfd's fdinfo: {error}"),
            ));
        }
    };
    let dir = match sys::open(
        std::path::Path::new(&format!("/proc/{pid}")),
        libc::O_RDONLY | libc::O_DIRECTORY,
    ) {
        Ok(dir) => dir,
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Err(exited()),
        Err(error) => return Err(inspection(pid, "/proc/<pid>", &error)),
    };
    // From here on `dir` is the peer's: it was alive after the open.
    if !sys::pidfd_alive(pidfd) {
        return Err(exited());
    }
    let dir = dir.as_fd();
    let executable_before = executable(pid, dir)?;
    let status = sys::read_at(dir, "status").map_err(|error| read_error(pid, "status", &error))?;
    let (uids, tracer_pid) = parse_status(&status).ok_or_else(|| {
        Refusal::new(
            RefusalCode::InspectionFailed,
            format!("/proc/{pid}/status has no Uid or TracerPid line"),
        )
    })?;
    let maps = sys::read_at(dir, "maps").map_err(|error| read_error(pid, "maps", &error))?;
    let executable_mappings = parse_executable_mappings(&maps);
    let executable_after = executable(pid, dir)?;
    if executable_after != executable_before {
        return Err(Refusal::new(
            RefusalCode::InspectionFailed,
            format!("pid {pid} ran another program while it was being checked"),
        ));
    }
    if !sys::pidfd_alive(pidfd) {
        return Err(exited());
    }
    Ok(ProcessSnapshot {
        pid,
        uids,
        tracer_pid,
        executable: executable_before,
        executable_mappings,
    })
}

// `nlink_t` is `u64` on x86_64 Linux but `u32` on aarch64 Linux, so the
// widening of `st_nlink` below is needed on one and a no-op on the other.
#[allow(clippy::useless_conversion)]
fn executable(pid: i32, dir: BorrowedFd<'_>) -> Result<ExecutableInfo, Refusal> {
    // O_PATH on the magic link opens the file the process runs, whatever
    // names it has now; fstat of it identifies that file, not a path.
    let file =
        sys::openat(dir, "exe", libc::O_PATH).map_err(|error| read_error(pid, "exe", &error))?;
    let stat = sys::fstat(file.as_fd()).map_err(|error| read_error(pid, "exe", &error))?;
    let path = sys::readlink_at(dir, "exe").map_err(|error| read_error(pid, "exe", &error))?;
    Ok(ExecutableInfo {
        path,
        dev: stat.st_dev,
        ino: stat.st_ino,
        owner_uid: stat.st_uid,
        mode: stat.st_mode,
        nlink: u64::from(stat.st_nlink),
    })
}

fn exited() -> Refusal {
    Refusal::new(
        RefusalCode::PeerExited,
        "the sender exited before it could be identified",
    )
}

fn read_error(pid: i32, entry: &str, error: &io::Error) -> Refusal {
    match error.raw_os_error() {
        // A zombie has no exe and an empty maps; a reaped process has no entry.
        Some(libc::ENOENT | libc::ESRCH) => exited(),
        _ => inspection(pid, &format!("/proc/<pid>/{entry}"), error),
    }
}

fn inspection(pid: i32, what: &str, error: &io::Error) -> Refusal {
    let hint = if error.raw_os_error() == Some(libc::EACCES) {
        " (a custodian running as another uid needs CAP_SYS_PTRACE to inspect its clients)"
    } else {
        ""
    };
    Refusal::new(
        RefusalCode::InspectionFailed,
        format!(
            "cannot read {} of pid {pid}: {error}{hint}",
            what.replace("<pid>", &pid.to_string())
        ),
    )
}

/// The four uids and the tracer pid from a `/proc/<pid>/status`.
pub fn parse_status(status: &str) -> Option<([u32; 4], i32)> {
    let mut uids = None;
    let mut tracer = None;
    for line in status.lines() {
        if let Some(value) = line.strip_prefix("Uid:") {
            let parsed: Vec<u32> =
                value.split_whitespace().filter_map(|field| field.parse().ok()).collect();
            if let [real, effective, saved, fs] = parsed[..] {
                uids = Some([real, effective, saved, fs]);
            }
        } else if let Some(value) = line.strip_prefix("TracerPid:") {
            tracer = value.trim().parse().ok();
        }
    }
    Some((uids?, tracer?))
}

/// The executable mappings of a `/proc/<pid>/maps`
/// ([proc_pid_maps(5)](https://man7.org/linux/man-pages/man5/proc_pid_maps.5.html)):
/// `address perms offset dev inode [path]`, the path being everything after
/// the inode field (it may contain spaces, and ends in ` (deleted)` for an
/// unlinked file).
pub fn parse_executable_mappings(maps: &str) -> Vec<ExecutableMapping> {
    let mut mappings = Vec::new();
    for line in maps.lines() {
        let mut rest = line;
        let mut fields = [""; 5];
        let mut complete = true;
        for field in &mut fields {
            rest = rest.trim_start_matches(' ');
            let end = rest.find(' ').unwrap_or(rest.len());
            if end == 0 {
                complete = false;
                break;
            }
            *field = &rest[..end];
            rest = &rest[end..];
        }
        if !complete {
            continue;
        }
        let perms = fields[1];
        if perms.as_bytes().get(2) != Some(&b'x') {
            continue;
        }
        let path = rest.trim_start_matches(' ');
        let mapping = if path.starts_with('/') {
            ExecutableMapping::File(PathBuf::from(path))
        } else {
            ExecutableMapping::Anonymous(path.to_string())
        };
        if !mappings.contains(&mapping) {
            mappings.push(mapping);
        }
    }
    mappings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_yields_uids_and_tracer() {
        let status =
            "Name:\tx\nTracerPid:\t77\nUid:\t1000\t1000\t1000\t1000\nGid:\t100\t100\t100\t100\n";
        assert_eq!(parse_status(status), Some(([1000; 4], 77)));
        assert_eq!(parse_status("Name:\tx\nUid:\t1\t2\t3\t4\n"), None);
    }

    #[test]
    fn maps_yield_only_executable_mappings_with_full_paths() {
        let maps = "\
55d0c0000000-55d0c0001000 r--p 00000000 00:1f 123 /nix/store/abc-probe/bin/probe
55d0c0001000-55d0c0002000 r-xp 00001000 00:1f 123 /nix/store/abc-probe/bin/probe
7f0000000000-7f0000001000 r-xp 00000000 00:2a 456 /tmp/dir with space/evil.so (deleted)
7f0000002000-7f0000003000 rwxp 00000000 00:00 0
7ffd00000000-7ffd00001000 r-xp 00000000 00:00 0                          [vdso]
";
        assert_eq!(
            parse_executable_mappings(maps),
            vec![
                ExecutableMapping::File("/nix/store/abc-probe/bin/probe".into()),
                ExecutableMapping::File("/tmp/dir with space/evil.so (deleted)".into()),
                ExecutableMapping::Anonymous(String::new()),
                ExecutableMapping::Anonymous("[vdso]".into()),
            ]
        );
    }

    #[test]
    fn this_process_can_be_snapshotted() {
        // SAFETY: pidfd_open of our own pid.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, libc::getpid(), 0) };
        assert!(fd >= 0);
        // SAFETY: a descriptor pidfd_open just returned.
        let pidfd = unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd as i32) };
        let snapshot = snapshot(&pidfd).expect("snapshot of self");
        assert_eq!(
            snapshot.executable.path,
            std::fs::read_link("/proc/self/exe").expect("exe")
        );
        assert!(
            snapshot.executable_mappings.iter().any(
                |mapping| *mapping == ExecutableMapping::File(snapshot.executable.path.clone())
            )
        );
    }
}
