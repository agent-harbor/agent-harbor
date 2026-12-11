// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The race of #666, run for real: descriptors made on some threads while
//! another thread spawns children (see [`crate::cloexec`]).
//!
//! A descriptor that is inheritable for even a moment after it exists (a
//! `pipe` followed by `fcntl(FD_CLOEXEC)`, or a descriptor `recvmsg` installed
//! without `MSG_CMSG_CLOEXEC`) is kept across `exec` by a child forked in that
//! moment. [`children_holding_what_was_made`] makes descriptors over and over
//! on [`MAKERS`] threads while the calling thread spawns [`SPAWNS`] children,
//! and reads each child's descriptors from `/proc/<pid>/fd` once `spawn` has
//! returned (so after its `exec`). Pipes, anonymous or FIFOs, are compared by
//! device and inode. An anonymous pipe's inode is not reused while the test
//! runs; a removed FIFO's can be, by a later FIFO the test made, which a child
//! would equally hold only if it inherited a descriptor the test made.
//!
//! Linux only: `stat` of `/proc/<pid>/fd/<n>` is that of the file the child
//! holds (<https://man7.org/linux/man-pages/man5/proc_pid_fd.5.html>).
//!
//! A test runs the race through [`no_child_holds_what_was_made`], which runs
//! it in a process of its own: every child forked in the race holds, until
//! its own `exec`, a copy of every descriptor its process has open, so in the
//! one process `cargo test` runs all of this crate's unit tests in, the race
//! would also hold the descriptors of whatever other tests run meanwhile. A
//! script another test has just written is then still open for writing when
//! that test executes it, and its `execve` fails with `ETXTBSY`
//! (<https://man7.org/linux/man-pages/man2/execve.2.html>). (nextest runs
//! each test in a process of its own; `cargo test` does not.) Such a test
//! also takes the `inheritance_race` serial key
//! (`#[serial_test::serial(inheritance_race)]`), so that one race at a time
//! keeps its threads busy.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::test_log::{UnitLog, ensure};

/// The threads that make descriptors while the calling thread spawns.
const MAKERS: usize = 3;
/// The children spawned per run, unless a test asks for more: enough to catch
/// a window of a few instructions in a loop that does little else.
pub(crate) const SPAWNS: usize = 400;
/// Set in the re-run of a test in which its race runs.
const RACE: &str = "AH_CONTAIN_INHERITANCE_RACE";
/// How long that re-run may take. A race takes a few seconds on its own.
const RACE_TIMEOUT: Duration = Duration::from_secs(120);

/// Unit test `name` of module `module` (its `module_path!()`): `Ok` when none
/// of `spawns` children another thread spawns holds, after its `exec`, a
/// descriptor `make` made ([`children_holding_what_was_made`]). `what` names
/// those descriptors in the failure.
///
/// In the test's own process this re-runs the test alone
/// ([`crate::test_log::rerun`]) with [`RACE`] set, and judges that run by its
/// exit status and by [`crate::test_log::ran_exactly_once`]; in that re-run,
/// it runs the race. See the module documentation for why.
pub(crate) fn no_child_holds_what_was_made(
    log: &UnitLog,
    (module, name): (&str, &str),
    what: &str,
    spawns: usize,
    make: impl Fn() -> std::io::Result<Vec<OwnedFd>> + Sync,
) -> Result<(), String> {
    if std::env::var_os(RACE).is_none() {
        let (status, output) =
            crate::test_log::rerun(module, name, &[(RACE, OsStr::new("1"))], RACE_TIMEOUT)?;
        log.line(&output);
        ensure!(
            log,
            status.is_some_and(|status| status.success()),
            "the race passed, run alone in a process of its own: {status:?}"
        );
        let judged = crate::test_log::ran_exactly_once(&output, module, name);
        ensure!(
            log,
            judged.is_ok(),
            "the re-run did not run exactly `{name}` once: {judged:?}"
        );
        return Ok(());
    }
    let held = children_holding_what_was_made(log, spawns, make)?;
    ensure!(
        log,
        held.is_empty(),
        "a child another thread spawned held these {what} (device, inode): {held:?}"
    );
    Ok(())
}

/// A pipe's identity: its device and inode.
type PipeId = (u64, u64);

/// The identity of the pipe `fd` is an end of (through a close-on-exec copy
/// of it, which is closed again).
pub(crate) fn pipe_id(fd: impl AsFd) -> Result<PipeId, String> {
    use std::os::unix::fs::MetadataExt as _;
    let copy = fd
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| format!("duplicate a descriptor: {e}"))?;
    let metadata = std::fs::File::from(copy)
        .metadata()
        .map_err(|e| format!("fstat a descriptor: {e}"))?;
    Ok((metadata.dev(), metadata.ino()))
}

/// The pipes (anonymous or FIFOs) process `pid` holds, by its
/// `/proc/<pid>/fd`.
fn pipes_held_by(pid: u32) -> Result<BTreeSet<PipeId>, String> {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
    let directory = format!("/proc/{pid}/fd");
    let mut held = BTreeSet::new();
    for entry in std::fs::read_dir(&directory).map_err(|e| format!("read {directory}: {e}"))? {
        let entry = entry.map_err(|e| format!("read an entry of {directory}: {e}"))?;
        // A descriptor closed between the listing and this `stat` is not held.
        let Ok(metadata) = std::fs::metadata(entry.path()) else {
            continue;
        };
        if metadata.file_type().is_fifo() {
            held.insert((metadata.dev(), metadata.ino()));
        }
    }
    Ok(held)
}

/// Spawn `spawns` children, one after another, each of which reads nothing
/// and holds what it inherited until its standard input closes, and return
/// the pipes they held other than their own standard input.
/// Fails, instead of passing vacuously, when a child's own standard input
/// (a pipe this thread made) is not found among its descriptors.
fn spawn_children(spawns: usize) -> Result<BTreeSet<PipeId>, String> {
    let mut held = BTreeSet::new();
    for _ in 0..spawns {
        let mut child = std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn cat: {e}"))?;
        let stdin = child.stdin.take().ok_or("the child has no standard input pipe")?;
        let own = pipe_id(&stdin);
        let pipes = pipes_held_by(child.id());
        // Its standard input closes: the child ends.
        drop(stdin);
        let _ = child.wait();
        let (own, pipes) = (own?, pipes?);
        if !pipes.contains(&own) {
            return Err(format!(
                "vacuity guard: the child's standard input (pipe {own:?}) is not among the pipes \
                 read from its /proc/<pid>/fd ({pipes:?})"
            ));
        }
        held.extend(pipes.into_iter().filter(|inode| *inode != own));
    }
    Ok(held)
}

/// Run `make` on [`MAKERS`] threads, over and over, while this thread spawns
/// `spawns` children. `make` returns the descriptors it made (or received),
/// which must be pipe ends (anonymous or FIFOs); their identities are
/// recorded and they are closed before the next call.
///
/// Returns the pipes `make` made that a child held after its `exec`: empty
/// unless a made descriptor was inheritable at some moment.
/// Fails, instead of passing vacuously, when `make` made fewer descriptors
/// than there were children, or when [`spawn_children`]'s guard fails.
fn children_holding_what_was_made(
    log: &UnitLog,
    spawns: usize,
    make: impl Fn() -> std::io::Result<Vec<OwnedFd>> + Sync,
) -> Result<BTreeSet<PipeId>, String> {
    let stop = AtomicBool::new(false);
    let (made, count, held) = std::thread::scope(|scope| -> Result<_, String> {
        let makers: Vec<_> = (0..MAKERS)
            .map(|_| {
                scope.spawn(|| -> Result<(BTreeSet<PipeId>, usize), String> {
                    let mut ids = BTreeSet::new();
                    let mut count = 0usize;
                    while !stop.load(Ordering::Relaxed) {
                        let fds = make().map_err(|e| format!("make a descriptor: {e}"))?;
                        for fd in &fds {
                            ids.insert(pipe_id(fd)?);
                        }
                        count += fds.len();
                    }
                    Ok((ids, count))
                })
            })
            .collect();
        let held = spawn_children(spawns);
        stop.store(true, Ordering::Relaxed);
        let mut made = BTreeSet::new();
        let mut count = 0usize;
        for maker in makers {
            let (inodes, made_here) =
                maker.join().map_err(|_| "a maker thread panicked".to_string())??;
            made.extend(inodes);
            count += made_here;
        }
        Ok((made, count, held?))
    })?;
    log.line(format!(
        "{count} descriptors made ({} pipes) while {spawns} children were spawned; the \
         children held {} other pipes",
        made.len(),
        held.len()
    ));
    if count < spawns {
        return Err(format!(
            "vacuity guard: only {count} descriptors were made while {spawns} children were \
             spawned"
        ));
    }
    Ok(made.intersection(&held).copied().collect())
}
