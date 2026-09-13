// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-process ownership for the *shared* per-user AgentHarborFS WinFsp mount.
//!
//! # The bug this exists to fix
//!
//! `%LOCALAPPDATA%\AgentHarbor\agentharborfs` is a single per-user WinFsp mount
//! shared by every `ah` process on the machine — that is the Auto-Daemonization
//! design (one host per user, ownership eventually moving to `ah daemon serve`).
//! Reuse was implemented as a bare existence check:
//!
//! ```text
//! if !control_path.exists() { spawn a host }   // otherwise: use the one that's there
//! ```
//!
//! but the *spawner* put the host in a **private, anonymous** Windows Job
//! Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. So the first `ah.exe` to
//! touch AgentHarborFS owned a resource everybody else depended on, and when that
//! (entirely transient) process exited the kernel terminated the host — **while
//! other processes were still using the mount**.
//!
//! Reproduced directly: process A running `sleep 12`, process B running
//! `sleep 30` started 8 s later and reusing A's host. A exits at t=12 and B's
//! teardown then fails with
//!
//! ```text
//! Failed to delete AgentHarborFS branch during cleanup (non-fatal)
//!   branch_id=d9464c9000000001
//!   error: failed to open AgentHarborFS control file …\.agentharborfs\control:
//!          The system cannot find the path specified. (os error 3)
//! ```
//!
//! — B silently leaked its branch. When the teardown lands *during* the host's
//! death rather than after it, the call blocks inside the WinFsp driver instead
//! of failing, which is where `sandbox_workspace_agentharborfs_windows`'s 720-second
//! nextest timeouts came from (see [`crate::mount_probe`] for that half of the
//! fix).
//!
//! # The mechanism: one *shared, named* job instead of N private ones
//!
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` terminates a job's processes when the
//! **last handle to the job** closes — not when the creator exits. Naming the
//! job turns that from "kill when my spawner leaves" into exactly the semantics
//! the shared mount needs:
//!
//! * every process that uses the mount opens the job named after that mount
//!   ([`SharedMountJob::open`]) and holds the handle for its lifetime;
//! * the process that spawns the host assigns it to that job while the child
//!   is still `CREATE_SUSPENDED` (`winfsp_host::HostJob::Shared`), so the host
//!   cannot spawn grandchildren outside the job;
//! * the kernel terminates the host once — and only once — every user's handle
//!   is gone.
//!
//! This is deliberately *not* implemented with an RAII lease and a `Drop`-time
//! reap. `ah` parks its mount state in a `static`, and Rust never drops
//! statics; the previous code's "the `Drop` impl terminates the host on process
//! exit" comment was simply untrue — the kernel's handle cleanup was doing the
//! work all along. Handle closure happens on *every* exit path (normal return,
//! `std::process::exit`, panic, `TerminateProcess`, crash), so making the reap
//! a handle-lifetime property rather than a `Drop` property is both correct and
//! strictly more robust.
//!
//! ## Opting out: the permanent test daemon
//!
//! `WinFspHost::spawn_detached_for_tests_at_default` deliberately wants a host
//! that outlives every process in a test run. It calls
//! [`SharedMountJob::make_host_permanent`], which clears the kill-on-close
//! limit on the shared job, so no departing `ah.exe` can take the test daemon
//! down with it.
//!
//! ## Known limitation: multiple logon sessions
//!
//! The job lives in the caller's session namespace (`Local\…`). The `Global\`
//! namespace would cover multiple simultaneous logon sessions for one user, but
//! creating objects there requires `SeCreateGlobalPrivilege`, which ordinary
//! developer accounts do not have. Two concurrent sessions of the same user
//! therefore get two distinct jobs over one mount, and the first session to
//! leave can still take the host down. That degradation is now *bounded and
//! diagnosable* rather than a hang: [`crate::mount_probe`] turns it into a
//! prompt error naming the mount.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, UnlockFileEx,
};
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};

/// Poll interval while waiting for a contended lock.
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Sidecar that serialises the *spawn* critical section for a mount.
const SPAWN_LOCK_SUFFIX: &str = "spawn.lock";

/// Build the path of a sidecar file for `mount_point`.
///
/// Sidecars live next to the mount point and are named after it, so distinct
/// mounts (different worktrees in dev mode, an explicit
/// `AGENTHARBORFS_FUSE_MOUNT_POINT`) get distinct sidecars instead of contending on
/// one global file — the previous code hung a fixed `agentharborfs-spawn.lock` off
/// `mount_point.parent()`, so every worktree serialised against every other
/// while protecting completely different mounts.
///
/// A mount point can also be a bare drive letter (`Z:`), which has no parent
/// directory to put a sidecar in — and, critically, `Path::parent()` returns
/// `None` there, so a naive `parent().unwrap_or(".")` would silently place the
/// file in the process's *current directory* and make cross-process
/// serialisation depend on where the caller happened to be `cd`-ed. Those
/// mounts get a sanitised name under the system temp directory instead.
pub(crate) fn mount_sidecar(mount_point: &Path, suffix: &str) -> PathBuf {
    match (mount_point.parent(), mount_point.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
            let mut file = name.to_os_string();
            file.push(".");
            file.push(suffix);
            parent.join(file)
        }
        _ => std::env::temp_dir().join(format!(
            "agentharborfs-{}.{suffix}",
            sanitize_for_object_name(mount_point)
        )),
    }
}

/// Reduce a path to characters that are safe in a filename and in an NT object
/// name (which forbids `\`, among others).
fn sanitize_for_object_name(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// Name of the shared kill-on-close job governing `mount_point`.
///
/// Keyed on the mount path (via the same stable hash the rest of the codebase
/// uses for path identity) so distinct mounts get distinct jobs, and prefixed
/// `Local\` because that is the only namespace an unprivileged process may
/// create in — see the module docs for the multi-session caveat.
fn shared_job_name(mount_point: &Path) -> String {
    format!(
        "Local\\ah-agentharborfs-mount-{}",
        ah_domain_types::path_hash(mount_point)
    )
}

/// A handle to the shared kill-on-close job that governs one AgentHarborFS mount.
///
/// Hold one for as long as this process may touch the mount. The host dies
/// when the last such handle in the system closes — which the kernel does for
/// us on every process-exit path, including crashes.
#[derive(Debug)]
pub struct SharedMountJob {
    /// Job handle stored as `usize` so the value is `Send + Sync`.
    job: usize,
    mount_point: PathBuf,
    /// Whether the job already existed, i.e. whether this process is joining
    /// other users rather than being the first one in. Captured at open time
    /// because `GetLastError` is only meaningful immediately after the call
    /// that set it.
    joined_existing: bool,
}

// SAFETY: a Windows job handle is a kernel object reference with no thread
// affinity; the only operations performed on it here (`AssignProcessToJobObject`,
// `SetInformationJobObject`, `CloseHandle`) are all thread-agnostic.
unsafe impl Send for SharedMountJob {}
unsafe impl Sync for SharedMountJob {}

impl SharedMountJob {
    /// Create — or open, if another process got there first — the shared job
    /// for `mount_point`, and hold a handle to it.
    ///
    /// `CreateJobObjectW` on an existing name returns a handle to that same
    /// job (with `ERROR_ALREADY_EXISTS` in the last-error slot), so a single
    /// call covers both the "I am the first" and "I am joining" roles.
    pub fn open(mount_point: &Path) -> Result<Self> {
        let name = shared_job_name(mount_point);
        let wide: Vec<u16> = {
            use std::os::windows::ffi::OsStrExt;
            std::ffi::OsStr::new(&name).encode_wide().chain(std::iter::once(0)).collect()
        };
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 name for the call's
        // lifetime; a null security descriptor requests the default.
        let job: HANDLE = unsafe { CreateJobObjectW(std::ptr::null_mut(), wide.as_ptr()) };
        // Read the error code BEFORE any other API call can overwrite it.
        let last_error = std::io::Error::last_os_error();
        if job.is_null() {
            anyhow::bail!("CreateJobObjectW({name}) failed: {last_error}");
        }
        const ERROR_ALREADY_EXISTS: i32 = 183;
        let joined_existing = last_error.raw_os_error() == Some(ERROR_ALREADY_EXISTS);

        // Idempotent: setting the same limit again on a job we merely opened
        // is harmless, and doing it unconditionally means a job created by an
        // older build (or one whose creator raced us) still gets the limit.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is a correctly-sized, fully-initialised structure of
        // the class named by `JobObjectExtendedLimitInformation`.
        let set = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if set == 0 {
            // Losing the limit means the host can orphan, which is the safe
            // direction (an orphan is reused, not fatal). Do not fail the run.
            tracing::warn!(
                mount = %mount_point.display(),
                error = %std::io::Error::last_os_error(),
                "could not set KILL_ON_JOB_CLOSE on the shared AgentHarborFS mount job; \
                 its host may outlive the last user"
            );
        }

        Ok(Self {
            job: job as usize,
            mount_point: mount_point.to_path_buf(),
            joined_existing,
        })
    }

    /// Whether this process joined an existing job (other users are, or were,
    /// present) rather than creating it.
    ///
    /// Purely informational — the kill-on-close semantics are identical either
    /// way — but it makes the sharing property directly observable in tests.
    pub fn joined_existing(&self) -> bool {
        self.joined_existing
    }

    /// The raw job handle, for the spawn path that assigns the host to it
    /// while the child is still suspended.
    pub(crate) fn raw(&self) -> HANDLE {
        self.job as HANDLE
    }

    /// Clear the kill-on-close limit so the host serving `mount_point` becomes
    /// permanent.
    ///
    /// This is the escape hatch for the long-lived test daemon: it must survive
    /// nextest's per-test process churn, so no departing `ah.exe` may be
    /// allowed to reap it.
    pub fn make_host_permanent(mount_point: &Path) -> Result<()> {
        let job = Self::open(mount_point)?;
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = 0;
        // SAFETY: as in `open`.
        let ok = unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectExtendedLimitInformation,
                &info as *const _ as _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            anyhow::bail!(
                "clearing KILL_ON_JOB_CLOSE on the shared AgentHarborFS mount job for {}: {err}",
                mount_point.display()
            );
        }
        Ok(())
    }

    /// The mount this job governs.
    pub fn mount_point(&self) -> &Path {
        &self.mount_point
    }
}

impl Drop for SharedMountJob {
    fn drop(&mut self) {
        // Closing the handle is what eventually reaps the host — once every
        // other user has done the same. The kernel performs this for us if the
        // process exits without unwinding, which is precisely why the reap is
        // modelled as handle lifetime rather than as `Drop` behaviour.
        // SAFETY: `job` is a handle this value exclusively owns.
        unsafe {
            let _ = CloseHandle(self.raw());
        }
    }
}

/// An open handle to a sidecar lock file plus the byte-range lock held on it.
///
/// Windows byte-range locks are attached to the *handle*, so the handle must
/// outlive the lock; bundling them makes that impossible to get wrong.
#[derive(Debug)]
struct LockedFile {
    file: std::fs::File,
    /// Whether a lock is currently held (so `Drop` does not unlock twice).
    locked: bool,
}

impl LockedFile {
    /// Open (creating if needed) `path` and take an exclusive byte-range lock
    /// on byte 0, retrying for at most `wait_for`.
    ///
    /// The lock is always requested with `LOCKFILE_FAIL_IMMEDIATELY` and
    /// retried in user space, because the blocking form of `LockFileEx` has no
    /// timeout at all — an unbounded kernel wait is the very failure mode this
    /// module exists to eliminate.
    fn acquire(path: &Path, wait_for: Duration) -> Result<Option<Self>> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("opening AgentHarborFS mount lock {}", path.display()))?;

        let deadline = Instant::now() + wait_for;
        loop {
            // SAFETY: `file` owns a valid handle for the duration of the call,
            // and the OVERLAPPED is a zeroed stack value naming byte range
            // [0, 1) as LockFileEx requires for a synchronous handle.
            let ok = unsafe {
                let mut overlapped: OVERLAPPED = std::mem::zeroed();
                LockFileEx(
                    handle_of(&file),
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    0,
                    1,
                    0,
                    &mut overlapped as *mut OVERLAPPED,
                )
            };
            if ok != 0 {
                return Ok(Some(Self { file, locked: true }));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(LOCK_POLL_INTERVAL);
        }
    }

    fn unlock(&mut self) {
        if !self.locked {
            return;
        }
        self.locked = false;
        // SAFETY: mirrors the LockFileEx call above on the same handle/range.
        unsafe {
            let mut overlapped: OVERLAPPED = std::mem::zeroed();
            let _ = UnlockFileEx(
                handle_of(&self.file),
                0,
                1,
                0,
                &mut overlapped as *mut OVERLAPPED,
            );
        }
    }
}

impl Drop for LockedFile {
    fn drop(&mut self) {
        self.unlock();
    }
}

fn handle_of(file: &std::fs::File) -> HANDLE {
    use std::os::windows::io::AsRawHandle;
    file.as_raw_handle() as HANDLE
}

/// Acquire the spawn-critical-section lock for `mount_point`, bounded.
///
/// Replaces an unbounded `fslock::LockFile::lock()` on a single global sentinel.
/// The old form both blocked forever and shared one lock file across every
/// mount, so a process wedged inside the critical section stalled every
/// AgentHarborFS-touching process for the user — including ones targeting a
/// completely different mount — until something external killed them.
///
/// Returns the held lock; the caller keeps it alive for the critical section.
pub(crate) fn acquire_spawn_lock(mount_point: &Path, wait_for: Duration) -> Result<SpawnLock> {
    let path = mount_sidecar(mount_point, SPAWN_LOCK_SUFFIX);
    match LockedFile::acquire(&path, wait_for)? {
        Some(lock) => Ok(SpawnLock { _lock: lock }),
        None => anyhow::bail!(
            "timed out after {:?} acquiring the AgentHarborFS WinFsp spawn lock {} for mount {}. \
             Another process is stuck starting or stopping the host; check for a wedged \
             `agentharborfs-winfsp-host.exe`.",
            wait_for,
            path.display(),
            mount_point.display(),
        ),
    }
}

/// RAII guard for the spawn critical section.
#[derive(Debug)]
pub(crate) struct SpawnLock {
    _lock: LockedFile,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecars_are_named_after_the_mount_and_sit_beside_it() {
        let mount = Path::new(r"C:\Users\me\AppData\Local\AgentHarbor\agentharborfs");
        assert_eq!(
            mount_sidecar(mount, SPAWN_LOCK_SUFFIX),
            Path::new(r"C:\Users\me\AppData\Local\AgentHarbor\agentharborfs.spawn.lock")
        );
    }

    /// Distinct mounts must not share a lock — the previous code hung the lock
    /// off `mount_point.parent()` with a fixed name, so every worktree in dev
    /// mode contended on one file while protecting different mounts.
    #[test]
    fn distinct_mounts_get_distinct_sidecars_and_jobs() {
        let a = Path::new(r"C:\ah\agentharborfs-worktree-a");
        let b = Path::new(r"C:\ah\agentharborfs-worktree-b");
        assert_ne!(
            mount_sidecar(a, SPAWN_LOCK_SUFFIX),
            mount_sidecar(b, SPAWN_LOCK_SUFFIX)
        );
        assert_ne!(shared_job_name(a), shared_job_name(b));
    }

    /// A drive-letter mount has no parent directory. The old
    /// `parent().unwrap_or(".")` fallback put the lock in the process CWD,
    /// which silently disables cross-process serialisation whenever two
    /// processes run from different directories.
    #[test]
    fn drive_letter_mounts_do_not_put_their_lock_in_the_cwd() {
        let sidecar = mount_sidecar(Path::new(r"Z:"), SPAWN_LOCK_SUFFIX);
        assert!(
            sidecar.is_absolute(),
            "drive-letter sidecar {} must not be CWD-relative",
            sidecar.display()
        );
        assert!(sidecar.starts_with(std::env::temp_dir()));
    }

    /// The job name must be a legal NT object name: `\` is a namespace
    /// separator, so a raw mount path would create nested-looking names (or
    /// fail outright) instead of one object per mount.
    #[test]
    fn the_shared_job_name_is_a_legal_local_object_name() {
        let name = shared_job_name(Path::new(
            r"C:\Users\me\AppData\Local\AgentHarbor\agentharborfs",
        ));
        assert!(name.starts_with(r"Local\"), "got {name}");
        assert_eq!(
            name.matches('\\').count(),
            1,
            "only the namespace separator may appear in {name}"
        );
    }

    /// Stable across calls: two processes must derive the *same* name for the
    /// same mount or they would never join the same job.
    #[test]
    fn the_shared_job_name_is_stable_for_a_given_mount() {
        let mount = Path::new(r"C:\Users\me\AppData\Local\AgentHarbor\agentharborfs");
        assert_eq!(shared_job_name(mount), shared_job_name(mount));
    }

    /// The core sharing property: a second `open` of the same mount must yield
    /// a handle to the SAME job, so the kill-on-close reap waits for both.
    /// If this regressed to per-process anonymous jobs, the first process to
    /// leave would take the host down under the second — the original bug.
    #[test]
    fn two_opens_of_one_mount_join_the_same_job() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mount = dir.path().join("agentharborfs");
        let first = SharedMountJob::open(&mount).expect("first open");
        assert!(
            !first.joined_existing(),
            "nothing should have been holding a job for a brand-new temp mount"
        );

        let second = SharedMountJob::open(&mount).expect("second open");
        assert!(
            second.joined_existing(),
            "the second open must attach to the EXISTING named job; if it created              its own, each user would get a private kill-on-close job and the first              one to exit would tear the mount down under the others"
        );
        assert_eq!(first.mount_point(), second.mount_point());

        // A different mount is a different job — the name must key on the path.
        let other =
            SharedMountJob::open(&dir.path().join("agentharborfs-other")).expect("other open");
        assert!(
            !other.joined_existing(),
            "a distinct mount must not share the first mount's job"
        );
    }

    /// Clearing the limit must succeed on a job this process already holds —
    /// that is the permanent-test-daemon escape hatch.
    #[test]
    fn a_host_can_be_made_permanent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mount = dir.path().join("agentharborfs");
        let _held = SharedMountJob::open(&mount).expect("open");
        SharedMountJob::make_host_permanent(&mount).expect("clearing kill-on-close must succeed");
    }

    /// The spawn lock is exclusive and, unlike the `fslock` call it replaces,
    /// bounded — a contended spawn produces a named error, not a hang.
    #[test]
    fn spawn_lock_is_exclusive_and_times_out_with_a_diagnostic() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mount = dir.path().join("agentharborfs");
        let held = acquire_spawn_lock(&mount, Duration::from_secs(5)).expect("first spawn lock");

        let started = Instant::now();
        let err = acquire_spawn_lock(&mount, Duration::from_millis(200))
            .expect_err("a contended spawn lock must time out rather than block");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "contended acquire blocked for {:?}",
            started.elapsed()
        );
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("spawn.lock"),
            "diagnostic must name the lock, got: {rendered}"
        );
        assert!(
            rendered.contains("agentharborfs-winfsp-host"),
            "diagnostic must point at the resource to inspect, got: {rendered}"
        );

        drop(held);
        acquire_spawn_lock(&mount, Duration::from_secs(5))
            .expect("the lock must be available once released");
    }
}
