// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux / macOS: verification through an open descriptor, launch through the
//! per-generation [reaper](super::reaper) (plus a cgroup on Linux when
//! writable), root-exit / retirement observation, and the failover when a
//! reaper dies. The owner itself never signals a process of the tree: every
//! signal is sent by the reaper, through its guard. (The owner kills only a
//! program of its own that failed the reaper handshake, and on Linux it may
//! write the generation's `cgroup.kill`, which names no process.)

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;

use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::watch;

use super::reaper::{
    self, Event, Exec, FileIdentity, KillAck, Reaper, ReaperProgram, Spawn, SpawnFailure, Started,
};
use super::walk::ProcCheck;
use super::{
    ContainmentError, HostOptions, LaunchError, Launched, ProcUnreadable, ProcessTree, RootExit,
    TreeContainment, hash_through, unreadable,
};
use crate::plan::ChildPlan;
use crate::policy::Knob;

#[cfg(target_os = "linux")]
use super::LinuxCgroupUse;
#[cfg(target_os = "linux")]
use super::cgroup::{self, CgroupDir};

/// How often the owner reads the reaper's events. The reaper itself checks the
/// root every 20 ms; this bounds root-exit detection at roughly twice that.
const EVENT_POLL: Duration = Duration::from_millis(20);
/// How long the owner keeps trying to reap an exited reaper.
const REAP_ATTEMPTS: u32 = 250;
/// How long the failover waits for a killed cgroup to empty (Linux).
#[cfg(target_os = "linux")]
const FAILOVER_TIMEOUT: Duration = Duration::from_secs(10);

/// The verified executable: an open, read-only descriptor of the very file
/// whose bytes were hashed, its identity at that moment, and whether it is a
/// `#!` script. Nothing is copied: the root executes this file (see
/// `reaper::serve::exec_image`), from its real path, in its real package.
pub(super) struct Staged {
    file: File,
    identity: FileIdentity,
    script: bool,
}

impl Staged {
    /// The bytes of the verified file (tests).
    #[cfg(test)]
    pub(super) fn bytes(&self) -> io::Result<Vec<u8>> {
        use std::os::unix::fs::FileExt;
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let read = self.file.read_at(&mut chunk, bytes.len() as u64)?;
            if read == 0 {
                return Ok(bytes);
            }
            bytes.extend_from_slice(&chunk[..read]);
        }
    }

    /// Whether the verified file is unchanged (tests; the root re-checks the
    /// same identity right before it executes).
    #[cfg(test)]
    pub(super) fn still_verified(&self) -> bool {
        FileIdentity::of_fd(self.file.as_raw_fd()) == Some(self.identity)
    }

    /// The verified file's identity (tests).
    #[cfg(test)]
    pub(super) fn identity_of(&self, path: &std::path::Path) -> Option<bool> {
        let other = File::open(path).ok()?;
        Some(FileIdentity::of_fd(other.as_raw_fd()) == Some(self.identity))
    }
}

pub(super) fn stage(plan: &ChildPlan) -> Result<Staged, LaunchError> {
    // A passing shortage (descriptors, memory) is a transient spawn failure;
    // anything else means the executable is unavailable (see `unreadable`).
    let file = File::open(plan.executable()).map_err(|error| unreadable(plan, &error))?;
    // Above the standard streams, so the root's `dup2` onto 0-2 cannot
    // clobber it.
    let file = File::from(reaper::above_stdio(OwnedFd::from(file)).map_err(LaunchError::Spawn)?);
    let before = FileIdentity::of_fd(file.as_raw_fd())
        .ok_or_else(|| unreadable(plan, &io::Error::last_os_error()))?;
    let mut head = [0u8; 2];
    let mut seen = 0usize;
    hash_through(plan, &mut &file, |chunk| {
        for byte in chunk {
            if let Some(slot) = head.get_mut(seen) {
                *slot = *byte;
                seen += 1;
            }
        }
        Ok(())
    })?;
    // Written while it was being hashed: the digest describes no single
    // version of the file.
    if FileIdentity::of_fd(file.as_raw_fd()) != Some(before) {
        return Err(LaunchError::Integrity(plan.changed()));
    }
    Ok(Staged {
        file,
        identity: before,
        script: seen == 2 && head == *b"#!",
    })
}

pub(super) struct Tree {
    reaper: Arc<Reaper>,
    /// `Some(confirmed)` once the reaper reported its retirement, or vanished
    /// (then: whether the failover confirmed the tree dead).
    retired: watch::Receiver<Option<bool>>,
    #[cfg(target_os = "linux")]
    cgroup: Option<Arc<CgroupDir>>,
}

// Only Linux retries (without the cgroup after a refused join).
#[cfg_attr(not(target_os = "linux"), allow(clippy::never_loop))]
pub(super) fn launch(
    plan: &ChildPlan,
    staged: Staged,
    options: HostOptions,
) -> Result<Launched, LaunchError> {
    // Every proof of descent reads `/proc`: refuse before anything runs when
    // it describes another PID namespace (see the module docs of `walk`); a
    // check that could not be made (no descriptor left to read it) decides
    // nothing and is retried.
    match super::walk::proc_check() {
        ProcCheck::Own => {}
        ProcCheck::Foreign => return Err(LaunchError::Containment(ContainmentError::ForeignProc)),
        ProcCheck::Unreadable(errno) => return Err(ProcUnreadable(errno).into()),
    }
    let program = ReaperProgram::resolve(&options.reaper).map_err(LaunchError::Containment)?;
    let memory = plan.policy().get(Knob::MemoryMaxBytes);
    // A cgroup that cannot be created for a passing reason (descriptors,
    // memory) fails the launch transiently rather than silently weakening
    // this generation's containment; any other reason means none is usable.
    #[cfg(target_os = "linux")]
    let mut cgroup = match options.linux_cgroup {
        LinuxCgroupUse::WhenWritable => usable(CgroupDir::create())?,
        LinuxCgroupUse::Never => None,
    };
    #[cfg(target_os = "linux")]
    let data_limit = Some(memory);
    #[cfg(not(target_os = "linux"))]
    let data_limit = {
        let _ = memory;
        None
    };
    let exec = Exec::new(
        staged.file.as_raw_fd(),
        staged.identity,
        staged.script,
        plan.executable(),
        plan.args(),
        plan.env(),
        plan.package_root(),
        data_limit,
    )
    .map_err(LaunchError::Spawn)?;
    loop {
        // The cgroup's `cgroup.procs`, which the root writes to join it: a
        // refusal is handled like a refused join below.
        #[cfg(target_os = "linux")]
        let join = match cgroup.as_ref().map(|cgroup| usable(cgroup.join_file())).transpose()? {
            Some(Some(file)) => Some(OwnedFd::from(file)),
            Some(None) => {
                tracing::debug!(
                    component = "ah-plugin-host",
                    "cgroup.procs cannot be opened; using the reaper's containment"
                );
                cgroup::disable();
                cgroup = None;
                None
            }
            None => None,
        };
        let (stdin_read, stdin_write) = reaper::pipe().map_err(LaunchError::Spawn)?;
        let (stdout_read, stdout_write) = reaper::pipe().map_err(LaunchError::Spawn)?;
        let (stderr_read, stderr_write) = reaper::pipe().map_err(LaunchError::Spawn)?;
        let spawned = Reaper::spawn(&Spawn {
            exec: &exec,
            child_stdio: [
                stdin_read.as_raw_fd(),
                stdout_write.as_raw_fd(),
                stderr_write.as_raw_fd(),
            ],
            owner_stdio: [
                stdin_write.as_raw_fd(),
                stdout_read.as_raw_fd(),
                stderr_read.as_raw_fd(),
            ],
            #[cfg(target_os = "linux")]
            cgroup: cgroup.as_ref().zip(join.as_ref().map(AsRawFd::as_raw_fd)),
            program: &program,
        });
        // The child's ends (and `cgroup.procs`) belong to the root (and the
        // reaper) now.
        drop((stdin_read, stdout_write, stderr_write));
        #[cfg(target_os = "linux")]
        drop(join);
        let (reaper, started) = spawned.map_err(|failure| spawn_failed(&program, failure))?;
        match started {
            Started::Running { root, subreaper } => {
                #[cfg(target_os = "linux")]
                let containment = if cgroup.is_some() {
                    TreeContainment::LinuxCgroup
                } else if subreaper {
                    TreeContainment::LinuxSubreaper
                } else {
                    TreeContainment::ProcessGroupAndDescendants
                };
                #[cfg(not(target_os = "linux"))]
                let containment = {
                    let _ = subreaper;
                    TreeContainment::ProcessGroupAndDescendants
                };
                return running(
                    reaper,
                    root,
                    containment,
                    [stdin_write, stdout_read, stderr_read],
                    #[cfg(target_os = "linux")]
                    cgroup.map(Arc::new),
                );
            }
            Started::JoinRefused(errno) => {
                reaper.abandon();
                #[cfg(target_os = "linux")]
                let with_cgroup = cgroup.is_some();
                #[cfg(not(target_os = "linux"))]
                let with_cgroup = false;
                if let Some(error) = refused_join(errno, with_cgroup) {
                    return Err(error);
                }
                // The cgroup directory was creatable but this process may not
                // move children into it (no delegation of the source
                // cgroup): stop trying for this owner and contain through the
                // reaper alone.
                tracing::debug!(
                    component = "ah-plugin-host",
                    errno,
                    "cgroup join refused; using the reaper's containment"
                );
                #[cfg(target_os = "linux")]
                {
                    cgroup::disable();
                    cgroup = None;
                }
            }
            Started::Changed => {
                reaper.abandon();
                return Err(LaunchError::Integrity(plan.changed()));
            }
            Started::ForeignProc => {
                reaper.abandon();
                return Err(LaunchError::Containment(ContainmentError::ForeignProc));
            }
            Started::ProcUnreadable(errno) => {
                reaper.abandon();
                return Err(ProcUnreadable(errno).into());
            }
            Started::NotAReaper(why) => {
                reaper.abandon();
                return Err(not_a_reaper(&program, &why));
            }
            Started::Failed(error) => {
                reaper.abandon();
                return Err(LaunchError::Spawn(error));
            }
        }
    }
}

/// A generation's cgroup, or its `cgroup.procs`, that could not be created or
/// opened (`LinuxCgroupUse::WhenWritable`): a passing failure (descriptors,
/// memory) fails the launch transiently — retried later, with a cgroup —
/// rather than silently weakening this generation's containment; any other
/// failure means no cgroup is usable here (`Ok(None)`).
#[cfg(target_os = "linux")]
pub(super) fn usable<T>(result: io::Result<T>) -> Result<Option<T>, LaunchError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if super::is_transient(&error) => Err(LaunchError::Spawn(error)),
        Err(_) => Ok(None),
    }
}

/// After the root's join of the generation's cgroup failed with `errno`:
/// `None` when the refusal is final — the cgroup exists but this owner may
/// not move children into it (no delegation) — so the owner falls back to the
/// reaper's containment; otherwise the transient error to retry with (a
/// passing failure such as `ENOMEM` keeps the cgroup for the next attempt).
pub(super) fn refused_join(errno: i32, with_cgroup: bool) -> Option<LaunchError> {
    let error = io::Error::from_raw_os_error(errno);
    if with_cgroup && !super::is_transient(&error) {
        None
    } else {
        Some(LaunchError::Spawn(error))
    }
}

/// The launch error for a reaper program that could not be started. Setup
/// failures (descriptors, sockets) are passing. An execution failure is
/// persistent only for a property of the program
/// ([`reaper::exec_failure_is_persistent`]) — unless the program is this
/// owner's own executable and an upgrade replaced or removed it since the
/// owner started: then the file may still be being installed, so it is
/// retried, and the error says what happened.
pub(super) fn spawn_failed(program: &ReaperProgram, failure: SpawnFailure) -> LaunchError {
    match failure {
        SpawnFailure::Setup(error) => LaunchError::Spawn(error),
        SpawnFailure::Exec(error) => match program.replaced() {
            Some(replaced) => LaunchError::Spawn(io::Error::new(
                error.kind(),
                format!("{replaced}; executing it as the reaper failed: {error}"),
            )),
            None if reaper::exec_failure_is_persistent(&error) => {
                LaunchError::Containment(ContainmentError::ReaperUnavailable(format!(
                    "{program:?} could not be executed: {error}"
                )))
            }
            None => LaunchError::Spawn(error),
        },
    }
}

/// The launch error for a reaper program that ran but did not answer as a
/// reaper (`why`): persistent either way, and when it is this owner's own
/// executable replaced by an upgrade since the owner started, the error says
/// so and that the owner must be restarted.
pub(super) fn not_a_reaper(program: &ReaperProgram, why: &str) -> LaunchError {
    LaunchError::Containment(match program.replaced() {
        Some(replaced) => ContainmentError::OwnerExecutableReplaced(format!(
            "{replaced}, and the program there now does not answer as its reaper: {why}"
        )),
        None => ContainmentError::ReaperUnavailable(format!("{program:?}: {why}")),
    })
}

/// The root runs: wrap the owner's stdio ends, start observing the reaper.
fn running(
    reaper: Reaper,
    root: libc::pid_t,
    containment: TreeContainment,
    owner_stdio: [OwnedFd; 3],
    #[cfg(target_os = "linux")] cgroup: Option<Arc<CgroupDir>>,
) -> Result<Launched, LaunchError> {
    let reaper = Arc::new(reaper);
    let [stdin, stdout, stderr] = owner_stdio;
    let wrapped = (|| {
        Ok::<_, io::Error>((
            ChildStdin::from_std(std::process::ChildStdin::from(stdin))?,
            ChildStdout::from_std(std::process::ChildStdout::from(stdout))?,
            ChildStderr::from_std(std::process::ChildStderr::from(stderr))?,
        ))
    })();
    let (stdin, stdout, stderr) = match wrapped {
        Ok(stdio) => stdio,
        Err(error) => {
            // Retiring kills the tree; the observer below never started, so
            // reap the reaper here.
            reaper.retire();
            let mut reaped = false;
            for _ in 0..REAP_ATTEMPTS {
                if reaper.try_reap() {
                    reaped = true;
                    break;
                }
                std::thread::sleep(EVENT_POLL);
            }
            if !reaped {
                // Nothing waits for it after this: never a lasting zombie.
                reaper.reap_in_background();
            }
            return Err(LaunchError::Spawn(error));
        }
    };
    let (exit_tx, exit_rx) = watch::channel(None);
    let (retired_tx, retired_rx) = watch::channel(None);
    tokio::spawn(observe(
        reaper.clone(),
        exit_tx,
        retired_tx,
        #[cfg(target_os = "linux")]
        cgroup.clone(),
    ));
    let pid = u32::try_from(root).unwrap_or(0);
    Ok(Launched {
        stdin,
        stdout,
        stderr,
        tree: Arc::new(ProcessTree {
            pid,
            containment,
            exit: exit_rx,
            imp: Tree {
                reaper,
                retired: retired_rx,
                #[cfg(target_os = "linux")]
                cgroup,
            },
        }),
    })
}

/// Relay the reaper's events: the root's exit, then its retirement or its
/// disappearance, then reap the reaper process. A reaper that disappears
/// without reporting its retirement died (killed, out of memory, crashed):
/// the owner fails over at once ([`fail_over`]). Runs until the reaper is
/// gone, whatever happens to the tree handle.
async fn observe(
    reaper: Arc<Reaper>,
    exit: watch::Sender<Option<RootExit>>,
    retired: watch::Sender<Option<bool>>,
    #[cfg(target_os = "linux")] cgroup: Option<Arc<CgroupDir>>,
) {
    let mut confirmed = None;
    loop {
        let mut closed = false;
        while let Some(event) = reaper.next_event() {
            match event {
                Event::RootExited(status) => {
                    exit.send_replace(Some(RootExit {
                        status: Some(status),
                    }));
                }
                Event::Retired(clean, _) => confirmed = Some(clean),
                Event::Closed => {
                    closed = true;
                    break;
                }
            }
        }
        if closed {
            break;
        }
        tokio::time::sleep(EVENT_POLL).await;
    }
    if confirmed.is_none() {
        tracing::warn!(
            component = "ah-plugin-host",
            "a plugin's reaper died; failing over"
        );
        #[cfg(target_os = "linux")]
        let failed_over = tokio::task::spawn_blocking(move || fail_over(cgroup.as_deref()))
            .await
            .unwrap_or(false);
        #[cfg(not(target_os = "linux"))]
        let failed_over = fail_over();
        confirmed = Some(failed_over);
    }
    // The reaper is gone: a root exit it never reported has an unknown status.
    if exit.borrow().is_none() {
        exit.send_replace(Some(RootExit { status: None }));
    }
    retired.send_replace(confirmed);
    for _ in 0..REAP_ATTEMPTS {
        if reaper.try_reap() {
            return;
        }
        tokio::time::sleep(EVENT_POLL).await;
    }
    // Nothing waits for it after this: never a lasting zombie.
    reaper.reap_in_background();
}

/// The owner's failover when a reaper is gone (or does not answer): what the
/// OS allows without a reaper. On Linux the root died with its reaper
/// (`PR_SET_PDEATHSIG`); with a cgroup, `cgroup.kill` kills every remaining
/// member and the emptied cgroup is removed. Returns whether the whole tree
/// is confirmed dead: only then (Linux with a cgroup).
#[cfg(target_os = "linux")]
fn fail_over(cgroup: Option<&CgroupDir>) -> bool {
    cgroup.is_some_and(|cgroup| cgroup.kill_and_remove(FAILOVER_TIMEOUT))
}

/// macOS has neither a parent-death signal nor cgroups: nothing can be
/// proven to belong to the tree once its reaper is gone, so nothing is
/// signalled. The tree is left to exit at the end-of-file on its stdin when
/// the owner tears the generation down (documented gap).
#[cfg(not(target_os = "linux"))]
fn fail_over() -> bool {
    false
}

impl Tree {
    /// The reaper kills the tree now; returns whether the tree is proven dead
    /// (bounded: the reaper's settle bound, then the command timeout). A
    /// reaper that answers "unconfirmed" lives on and retries at retirement;
    /// one that does not answer is failed over, which confirms the tree dead
    /// only with a cgroup (Linux).
    pub(super) fn kill(&self) -> bool {
        match self.reaper.kill() {
            KillAck::Confirmed => true,
            KillAck::Unconfirmed => {
                tracing::debug!(
                    component = "ah-plugin-host",
                    "the reaper could not prove the killed tree dead"
                );
                false
            }
            KillAck::NoAnswer => {
                tracing::debug!(
                    component = "ah-plugin-host",
                    "the reaper did not acknowledge a kill; failing over"
                );
                #[cfg(target_os = "linux")]
                let confirmed = fail_over(self.cgroup.as_deref());
                #[cfg(not(target_os = "linux"))]
                let confirmed = fail_over();
                confirmed
            }
        }
    }

    /// Record the current descendants before the root is asked to exit
    /// (where a root's exit would orphan them beyond the reaper's reach, i.e.
    /// without a subreaper or cgroup; recorded everywhere, it costs one walk).
    pub(super) fn before_graceful_exit(&self) {
        if !self.reaper.remember() {
            tracing::debug!(
                component = "ah-plugin-host",
                "the reaper did not acknowledge a record"
            );
        }
    }

    pub(super) async fn retire(&self, timeout: Duration) -> io::Result<()> {
        // Closing the control socket makes the reaper kill the tree, reap
        // every process of it, remove the cgroup, report and exit.
        self.reaper.retire();
        let mut retired = self.retired.clone();
        let confirmed = tokio::time::timeout(timeout, async {
            loop {
                if let Some(confirmed) = *retired.borrow_and_update() {
                    return confirmed;
                }
                if retired.changed().await.is_err() {
                    return false;
                }
            }
        })
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "the reaper did not confirm retirement within the timeout",
            )
        })?;
        if !confirmed {
            return Err(io::Error::other(
                "the reaper could not confirm that every process of the tree was reaped",
            ));
        }
        #[cfg(target_os = "linux")]
        if let Some(cgroup) = &self.cgroup {
            if cgroup.populated().unwrap_or(false) {
                return Err(io::Error::other(
                    "plugin cgroup still populated after retirement",
                ));
            }
            cgroup.remove()?;
        }
        Ok(())
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        // The last handle on the generation: the reaper retires the tree
        // (the observer task keeps the reaper handle alive, so this is what
        // closes the control socket).
        self.reaper.retire();
    }
}
