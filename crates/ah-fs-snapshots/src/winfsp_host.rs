// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows-only lifecycle helper for `agentharborfs-winfsp-host.exe`.
//!
//! On Windows AgentHarborFS does not have a privileged daemon equivalent —
//! instead a per-user WinFsp host process is responsible for keeping the
//! mount alive. This helper:
//!
//!   * locates the host binary under `target/release` (preferred) or
//!     `target/debug` (dev fallback);
//!   * spawns it at the canonical default mount point
//!     ([`ah_domain_types::get_default_mount_point`]) so callers that
//!     probe the default `.agentharborfs\control` path find it;
//!   * waits up to a configurable deadline for the control file to
//!     appear before declaring the mount ready, probing through
//!     [`crate::mount_probe`] so a wedged mount cannot make that
//!     "deadline" infinite;
//!   * places the host in one of three kill-on-close Job Object regimes
//!     ([`HostJob`]), which is what actually decides its lifetime.
//!
//! ## Lifetime: pick the regime, not a `Drop` impl
//!
//! A *private* mount point belongs to its caller, so [`HostJob::Private`]
//! ties the host to that process. The *shared* per-user mount does not:
//! any `ah` process may reuse it the moment its control file appears, so
//! it uses [`HostJob::Shared`] — a named job every user holds a handle to,
//! which the kernel reaps only when the last handle closes. Getting this
//! backwards is what let a transient `ah.exe` tear down a mount other
//! processes were mid-operation on; see [`crate::winfsp_mount_lease`].
//!
//! Note that `Drop` is deliberately *not* the lifetime mechanism. `ah`
//! parks its mount state in a `static`, and Rust never drops statics — the
//! kernel's handle cleanup is what has always done the work, on every exit
//! path including crashes.
//!
//! Per Auto-Daemonization.md, ownership of this lifecycle eventually
//! moves to the unified `ah daemon serve` process; the helper itself
//! does not depend on that and is reusable from either site.
//!
//! Module-level `#[cfg(target_os = "windows")]` gate is set at the mod
//! declaration site in `lib.rs`; a redundant `#![cfg(...)]` here would
//! trip `clippy::duplicated_attributes`.

use std::ffi::{OsStr, OsString};
// `OsStr::encode_wide` — every `*W` Win32 entry point in this module needs it,
// both for the standard-handle plumbing and for the child's environment block.
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

/// Default deadline before declaring the WinFsp mount unready.  The
/// underlying FspFileSystemStartDispatcher returns before the kernel
/// mount is fully visible, so we have to poll.  60 s matches
/// `scripts/start-agentharborfs-winfsp-host-ci.ps1`'s `$ReadyTimeoutSeconds`.
pub const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(60);

/// Drop-guarded handle to a host running on a **private** mount point.
/// Killing the child on drop releases the WinFsp mount; the operating
/// system then reclaims the mount point.
///
/// There is deliberately no `WinFspHost` value for the *shared* per-user
/// mount: no single process is entitled to kill that host, so its lifetime
/// is a [`HostJob::Shared`] handle rather than a guard object.
pub struct WinFspHost {
    child: Option<ChildHandle>,
    mount_point: PathBuf,
    /// Backstore base the host allocated its leased session backstore
    /// under (`None` when the caller chose the backstore itself). Swept on
    /// drop, after the host is dead, so a private host leaves nothing
    /// behind — see [`host_managed_backstore_base`].
    backstore_base: Option<PathBuf>,
}

/// Carries everything we need to clean up a spawned host:
///
/// * `pid` — for diagnostic logs and the legacy
///   `OpenProcess(PROCESS_TERMINATE)+TerminateProcess` fallback used when
///   `wait_for_control_file` fails (before the host is fully assigned).
/// * `job` — a Windows Job Object handle the host has been assigned to.
///   With [`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`] set, closing this handle
///   (whether via `Drop` on the orderly path or via the kernel reaping
///   the parent's handles on abnormal exit) terminates every process in
///   the job — that's the whole point of the job-object plumbing.  Stored
///   as `usize` so the field is `Send + Sync`; on Drop we cast back to
///   `HANDLE` and call `CloseHandle`.
///
/// Why a Job Object at all (the orphan-host story):
///
/// Before this, `spawn_host_isolated` closed the process handle returned
/// by `CreateProcessW` immediately after spawning.  Only the PID was
/// retained, and `Drop` killed via `OpenProcess(PROCESS_TERMINATE) +
/// TerminateProcess`.  That works only for *orderly* exits of a scope that
/// actually unwinds — and not even then for the shared mount, whose state
/// lives in a `static` that Rust never drops.  It does NOT work when the
/// parent dies without unwinding either: `Ctrl+C` without a handler, an unhandled
/// SEH exception, a `cargo nextest` timeout that calls `TerminateProcess`
/// on the test harness, or a panic in a non-Drop scope all bypass `Drop`.
/// Each of those left an `agentharborfs-winfsp-host.exe` running indefinitely
/// against the same per-user mount point, which then collided with the
/// next test run's spawn and held the binary file locked for rebuilds
/// (the failure that kicked off the user's bug report).
///
/// Job Objects with [`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`] are the
/// Windows kernel primitive for "kill these processes when nobody holds
/// a handle to the group anymore".  The handle ref count goes to zero in
/// every parent-death scenario (Drop, Ctrl+C, TerminateProcess, crash,
/// power loss after the user-mode process is gone), at which point the
/// kernel terminates every process assigned to the job.  The legacy
/// `kill_child_silent` path on `Drop` remains as a belt-and-suspenders
/// for the (extremely unlikely) case where the job assignment itself
/// failed.
pub(crate) struct ChildHandle {
    pid: u32,
    /// Job Object handle (HANDLE) stored as usize for thread-safety.
    /// `None` when assignment failed (legacy path; Drop must still kill via PID).
    job: Option<usize>,
}

impl ChildHandle {
    fn new(pid: u32, job: Option<usize>) -> Self {
        Self { pid, job }
    }
    pub(crate) fn id(&self) -> u32 {
        self.pid
    }
}

impl Drop for ChildHandle {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            // Closing the last handle to a kill-on-close job terminates
            // every process assigned to it — see CreateJobObjectW docs.
            // Best-effort: if this fails the legacy TerminateProcess
            // path below still has a shot.
            unsafe {
                let _ = windows_sys::Win32::Foundation::CloseHandle(job as _);
            }
        }
    }
}

impl WinFspHost {
    /// Spawn the host at the canonical default mount point and wait for
    /// `<mount_point>\.agentharborfs\control` to appear.
    ///
    /// The host receives `--workspace-root <ws>` so its
    /// `FsConfig::for_workspace`-derived defaults (HostFs backstore at
    /// `agentharborfs_core::config::default_backstore_root(<ws>)` — a per-user
    /// directory OUTSIDE the workspace — overlay enabled,
    /// materialization=Lazy; see `specs/Configuration.md`
    /// § "[agentharborfs]") line up with the AH-side workspace.  When
    /// workspace detection fails (no VCS in scope), the host falls back
    /// to its own CWD-based detection.
    ///
    /// Env-var overrides forwarded to the host (intended for the
    /// bench harness; not part of any stable API):
    /// - `AH_AGENTHARBORFS_BACKSTORE` — `hostfs` (default) or `in-memory`
    /// - `AH_AGENTHARBORFS_BACKSTORE_ROOT` — path; only meaningful when
    ///   the backstore mode is `hostfs`.  Defaults to
    ///   `agentharborfs_core::config::default_backstore_root(<workspace>)`.
    /// - `AH_AGENTHARBORFS_MATERIALIZATION` — `lazy` (default) or `eager`
    pub fn start_at_default() -> Result<Self> {
        Self::start_at_default_with_workspace(None)
    }

    /// Like [`start_at_default`] but pins the host's overlay lower-root to
    /// an explicit `workspace_root` instead of re-deriving it from the
    /// spawning process's CWD via
    /// [`agentharborfs_core::workspace::detect_workspace_root`].
    ///
    /// This is the entry point the sandbox launcher uses: it already knows
    /// the exact repository the sandbox will overlay (`repo`), and that
    /// repository is authoritative.  Re-detecting from CWD is wrong when
    /// the sandboxed repo is a *sub-repository nested inside a larger
    /// multi-repo workspace* — e.g. the bench-nim checkout at
    /// `D:\ah\dev\.repo\projects\resources\bench-repos\nim-bootstrap`,
    /// whose ancestor `D:\ah\dev` directly contains several sibling VCS
    /// roots.  `detect_workspace_root` then returns the multi-repo parent
    /// `D:\ah\dev`, the host's `overlay.lower_root` is set there, and every
    /// in-branch read of `/koch.nim` resolves against `D:\ah\dev\koch.nim`
    /// (missing) instead of the repo's own `koch.nim`.  The branch's
    /// `workspace_prefix` (the workspace's full drive-relative path) is
    /// stripped by `resolve_winfsp_path` down to `/koch.nim`, so the lower
    /// root MUST equal the workspace itself for read-through to land on the
    /// real file.  See
    /// `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`
    /// § "Drive-Shaped Branch Layout".
    pub fn start_at_default_for_workspace(workspace_root: &Path) -> Result<Self> {
        Self::start_at_default_with_workspace(Some(workspace_root))
    }

    fn start_at_default_with_workspace(workspace_override: Option<&Path>) -> Result<Self> {
        let mount_point = ah_domain_types::get_default_mount_point();
        let extra = default_host_args(workspace_override);
        Self::start_with_args(&mount_point, DEFAULT_READY_TIMEOUT, &extra)
    }

    /// Spawn the host at a specific mount point with a configurable
    /// ready deadline.  The mount point must be either a drive letter
    /// (`"Z:"`) or an empty directory on an NTFS volume — WinFsp's
    /// `FspFileSystemSetMountPoint` rejects non-empty directories.
    pub fn start(mount_point: &Path, ready_timeout: Duration) -> Result<Self> {
        Self::start_with_args(mount_point, ready_timeout, &[])
    }

    /// Like `start`, but appends additional CLI args (verbatim, after
    /// the positional mount-point arg) to the host's command line.
    /// Used by `start_at_default` to forward
    /// `--workspace-root`/`--backstore-*`/`--overlay-*` so the
    /// lazy-spawned host picks up the AH-side configuration.
    pub fn start_with_args(
        mount_point: &Path,
        ready_timeout: Duration,
        extra_args: &[OsString],
    ) -> Result<Self> {
        // `HostJob::Private`: this entry point mounts a mount point whose
        // lifetime belongs to the caller alone, so tying the host to the
        // caller's process (orderly OR abnormal exit) is correct.  The SHARED
        // per-user mount deliberately does not come through here — see
        // `start_shared_at_default_for_workspace` and `winfsp_mount_lease`
        // for why a *private* kill-on-close job is the wrong ownership model
        // for a resource other processes may be using.
        let (child_pid, job_handle) =
            spawn_host_and_wait(mount_point, ready_timeout, extra_args, HostJob::Private)?;

        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Ok(Self {
            child: Some(ChildHandle::new(child_pid, job_handle)),
            mount_point: mount_point.to_path_buf(),
            backstore_base: host_managed_backstore_base(extra_args, &cwd),
        })
    }

    /// Start the host serving the **shared** per-user mount point, placing it
    /// in the shared job `mount_job` so its lifetime follows the last user out
    /// rather than this process.
    ///
    /// The caller must already hold `mount_job` and must have established,
    /// under the spawn lock, that no host is currently serving the mount.
    ///
    /// Unlike [`WinFspHost::start_with_args`] the host does NOT go into a
    /// private kill-on-close job. The shared mount is a published, per-user
    /// resource that any other `ah` process may reuse the moment its control
    /// file appears, and a private job would let this (entirely transient)
    /// process tear it down underneath those users — the defect documented in
    /// [`crate::winfsp_mount_lease`].
    ///
    /// Returns nothing: there is deliberately no `WinFspHost` guard for the
    /// shared host, because no single process is entitled to kill it.
    pub fn start_shared_at_default_for_workspace(
        workspace_root: &Path,
        mount_job: &crate::winfsp_mount_lease::SharedMountJob,
    ) -> Result<()> {
        let mount_point = mount_job.mount_point().to_path_buf();
        let extra = default_host_args(Some(workspace_root));
        let (child_pid, job_handle) = spawn_host_and_wait(
            &mount_point,
            DEFAULT_READY_TIMEOUT,
            &extra,
            HostJob::Shared(mount_job),
        )?;
        debug_assert!(
            job_handle.is_none(),
            "the shared mount's job is owned by the caller, not by the spawn"
        );
        tracing::debug!(
            mount = %mount_point.display(),
            child_pid,
            "AgentHarborFS WinFsp host joined the shared mount job"
        );
        Ok(())
    }

    /// Mount point this host was spawned at.
    pub fn mount_point(&self) -> &Path {
        &self.mount_point
    }

    /// Resolved control file path (`<mount_point>\.agentharborfs\control`).
    pub fn control_path(&self) -> PathBuf {
        // See `control_path_for_mount` for why this is not a plain
        // `mount_point.join(...)`: a bare `"Z:"` is a drive-RELATIVE
        // root and the naive join silently produced
        // `Z:.agentharborfs\control`.
        control_path_for_mount(&self.mount_point)
    }

    /// Spawn a detached host at the canonical default mount point and wait
    /// until the control file appears, but do NOT hold any handle on the
    /// child — the host outlives every process in the test run.
    ///
    /// Modeled after Linux's `ensure_test_agentharborfs_daemon`
    /// (`tests/e2e-tests/acp-client-runs-scenario/src/test_filesystem_detection.rs`)
    /// which forks the daemon under `libc::setsid()` so the test runner's
    /// process group teardown does not collect it.  The Windows
    /// equivalents are `DETACHED_PROCESS` (already used by every
    /// `spawn_host_isolated` call) PLUS skipping the
    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` job — that job is the right
    /// choice for `ah agent sandbox`'s lazy auto-spawn (the host should
    /// die with `ah.exe`) but the wrong choice for a *shared* test
    /// daemon that must survive nextest's per-test process churn.
    ///
    /// On success the host is reachable at
    /// `<default_mount>\.agentharborfs\control`; the caller can either set
    /// `AGENTHARBORFS_CONTROL_PATH` for child processes or just let them probe
    /// the default location.  When the control file is already present
    /// the function is a no-op — the file existing means a host (this
    /// run's or a previous one's) is already serving the mount, and
    /// spawning a second would race over `FspFileSystemSetMountPoint`.
    ///
    /// Cleanup is the caller's problem.  The spawned host runs until the
    /// machine reboots or the user `Stop-Process`-es it; that matches
    /// `just start-ah-fs-snapshots-daemon`'s Linux contract.
    pub fn spawn_detached_for_tests_at_default() -> Result<()> {
        let mount_point = ah_domain_types::get_default_mount_point();
        let control_path = mount_point.join(".agentharborfs").join("control");

        // The host serving this mount — whether we are about to spawn it or
        // one is already there — must be PERMANENT for the rest of the run.
        // Clearing kill-on-close on the shared mount job opts it out of the
        // last-user-out reap, so an unrelated `ah.exe` that reuses this mount
        // and then exits cannot take the test daemon down with it.
        if let Err(error) =
            crate::winfsp_mount_lease::SharedMountJob::make_host_permanent(&mount_point)
        {
            tracing::warn!(
                mount = %mount_point.display(),
                %error,
                "could not make the shared AgentHarborFS host permanent; \
                 a departing `ah` process may reap the test daemon"
            );
        }

        if probe_control_file(&control_path)? {
            return Ok(());
        }

        // Cross-process serialization: nextest runs each test in its own
        // process, and several `resolve_agentharborfs_control_path()` calls
        // race into this function simultaneously.  Exactly the same
        // pattern as `ensure_process_winfsp_host()` and Linux's
        // `ensure_test_agentharborfs_daemon()` — lock + re-check, so only
        // the first acquirer spawns; everyone else sees the control
        // file already present after the lock releases.
        let spawn_lock =
            crate::winfsp_mount_lease::acquire_spawn_lock(&mount_point, SPAWN_LOCK_TIMEOUT)?;
        if probe_control_file(&control_path)? {
            return Ok(());
        }

        // `HostJob::None`: this is the whole point of the detached path.
        // The host MUST survive when the calling test process exits, the way
        // the Linux setsid pattern already lets `ah-fs-snapshots-daemon`
        // survive its spawner.
        //
        // Args match `start_at_default`'s composition so the detached test
        // daemon picks up the same `--workspace-root` and bench overrides
        // the per-process host would have.  Detection walks up from CWD;
        // combined with the self-nesting guard in
        // `agentharborfs-core/src/vfs.rs::apply_materialization`, an in-tree CWD
        // safely falls back to lazy semantics (no upfront copy of the
        // workspace into its own `.ah/backstore`).
        let extra = default_host_args(None);
        let (child_pid, _job) =
            spawn_host_and_wait(&mount_point, DEFAULT_READY_TIMEOUT, &extra, HostJob::None)?;
        drop(spawn_lock);

        tracing::info!(
            mount = %mount_point.display(),
            child_pid,
            "AgentHarborFS WinFsp host ready (detached for tests)"
        );
        Ok(())
    }
}

impl Drop for WinFspHost {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            // SIGTERM-equivalent on Windows is `TerminateProcess`. The
            // host's own Drop unmounts via WinFsp.
            //
            // Wait for the process to be gone before sweeping: its
            // backstore lease is released only when its handles are, and a
            // sweep that ran first would (correctly) see it as live and
            // leave the backstore behind.
            let exited = terminate_and_wait(child.id(), HOST_EXIT_TIMEOUT);
            drop(child);
            if exited {
                if let Some(base) = self.backstore_base.take() {
                    let report = agentharborfs_core::session_backstore::sweep_backstore_base(&base);
                    tracing::debug!(
                        base = %base.display(),
                        reclaimed = report.reclaimed.len(),
                        live = report.live.len(),
                        failed = report.failed.len(),
                        "swept AgentHarborFS session backstores after stopping a private host"
                    );
                }
            }
        }
    }
}

/// How long [`WinFspHost`]'s drop waits for the killed host to exit.
const HOST_EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// The backstore base under which a host started with `extra_args` will
/// allocate its leased session backstore, or `None` when the arguments put
/// the backstore somewhere the caller owns (`--backstore-root`,
/// `--config`) or keep it in memory.
///
/// Mirrors `agentharborfs-winfsp-host`'s `build_config_from_cli`: the
/// workspace is `--workspace-root` when given, else detected from `cwd`
/// exactly as the host detects it from its own (inherited) CWD. The
/// placement decision reads the same environment the host inherits.
pub(crate) fn host_managed_backstore_base(extra_args: &[OsString], cwd: &Path) -> Option<PathBuf> {
    let mut workspace: Option<PathBuf> = None;
    let mut args = extra_args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--backstore-root") | Some("--config") => return None,
            Some("--backstore") => {
                if args.next().and_then(|v| v.to_str()) == Some("in-memory") {
                    return None;
                }
            }
            Some("--workspace-root") => workspace = args.next().map(PathBuf::from),
            _ => {}
        }
    }
    let workspace = match workspace {
        Some(ws) => ws,
        None => agentharborfs_core::workspace::detect_workspace_root(cwd)?,
    };
    Some(agentharborfs_core::config::backstore_placement_for_workspace(&workspace).base)
}

/// `TerminateProcess` + wait for the process to actually be gone. Returns
/// `true` once it has exited (or could not be opened because it already
/// had), `false` if it was still running at the deadline.
fn terminate_and_wait(pid: u32, timeout: Duration) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return true;
        }
        let _ = TerminateProcess(handle, 1);
        let waited = WaitForSingleObject(handle, timeout.as_millis().min(u32::MAX as u128) as u32);
        CloseHandle(handle);
        waited == WAIT_OBJECT_0
    }
}

/// Which kill-on-close Job Object regime a freshly spawned host joins.
///
/// The regime is the host's lifetime contract, and picking the wrong one is
/// what produced the `sandbox_workspace_agentharborfs_windows` hangs: a host serving
/// a *shared* mount was put in a *private* job, so the first transient
/// `ah.exe` to exit killed a mount other processes were still using.
pub(crate) enum HostJob<'a> {
    /// No job at all — the host outlives its spawner until reboot or a manual
    /// kill. Used by the deliberately permanent test daemon.
    None,
    /// An anonymous job owned solely by this process: the host dies when this
    /// process does, orderly or not. Correct for a *private* mount point whose
    /// lifetime nobody else shares.
    Private,
    /// The shared, named job for a per-user mount. The host dies when the LAST
    /// process holding a handle to that job exits — see
    /// [`crate::winfsp_mount_lease`].
    Shared(&'a crate::winfsp_mount_lease::SharedMountJob),
}

/// Upper bound on acquiring the WinFsp spawn critical section.
///
/// Generous relative to the work it protects (one `CreateProcessW` plus the
/// readiness poll), but finite: the previous `fslock` acquisition had no
/// deadline at all, so one process wedged inside the section stalled every
/// AgentHarborFS-touching process on the machine until nextest's 12-minute
/// `terminate-after` killed them one by one with no diagnostic.
pub(crate) const SPAWN_LOCK_TIMEOUT: Duration = Duration::from_secs(90);

/// Compose the `agentharborfs-winfsp-host` arguments the default mount point uses.
///
/// Shared by every spawner of the canonical mount (`start_at_default*`, the
/// leased shared-mount path, and the detached test daemon) so they cannot
/// drift apart — they must configure the host identically or a host spawned
/// by one and reused by another silently has the wrong overlay lower-root.
///
/// Env overrides (`AH_AGENTHARBORFS_BACKSTORE`, `AH_AGENTHARBORFS_BACKSTORE_ROOT`,
/// `AH_AGENTHARBORFS_MATERIALIZATION`) are intended for the bench harness and are
/// not part of any stable API.
fn default_host_args(workspace_override: Option<&Path>) -> Vec<OsString> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut extra: Vec<OsString> = Vec::new();
    if let Some(ws) = resolve_host_workspace_root(workspace_override, &cwd) {
        extra.push(OsString::from("--workspace-root"));
        extra.push(ws.into_os_string());
    }
    for (env_key, flag) in [
        ("AH_AGENTHARBORFS_BACKSTORE", "--backstore"),
        ("AH_AGENTHARBORFS_BACKSTORE_ROOT", "--backstore-root"),
        ("AH_AGENTHARBORFS_MATERIALIZATION", "--materialization-mode"),
    ] {
        if let Ok(v) = std::env::var(env_key) {
            extra.push(OsString::from(flag));
            extra.push(OsString::from(v));
        }
    }
    extra
}

/// Locate the host binary, prepare the mount point, spawn the host and wait
/// for its control file.  Returns `(pid, job_handle)`.
///
/// The single spawn implementation behind every entry point, so the three
/// callers cannot drift in mount preparation, PATH composition, log-file
/// placement or failure diagnostics.  `use_job_object` is the only axis on
/// which they legitimately differ (see the callers for why).
fn spawn_host_and_wait(
    mount_point: &Path,
    ready_timeout: Duration,
    extra_args: &[OsString],
    job: HostJob<'_>,
) -> Result<(u32, Option<usize>)> {
    let host_exe = locate_host_binary().context("locating agentharborfs-winfsp-host.exe")?;
    prepare_mount_point(mount_point)
        .with_context(|| format!("preparing mount point {}", mount_point.display()))?;

    let winfsp_bin = locate_winfsp_bin_dir()?;
    let child_path = compose_child_path(&winfsp_bin);
    let log_path = host_log_path(&host_exe, mount_point);

    let owns_private_job = matches!(job, HostJob::Private);
    let (child_pid, job_handle) = spawn_host_isolated(
        &host_exe,
        mount_point.as_os_str(),
        &log_path,
        child_path.as_deref(),
        extra_args,
        job,
    )
    .with_context(|| {
        // A failed spawn is nearly always explained by state another host left
        // behind (it still owns the mount point, or the stderr log, or the
        // binary), so name the hosts that are alive right now instead of
        // telling the operator to go looking for them by hand.
        format!(
            "spawning {} (stderr log {}; {})",
            host_exe.display(),
            log_path.display(),
            describe_live_hosts(),
        )
    })?;
    debug_assert!(
        job_handle.is_none() || owns_private_job,
        "only the private regime hands back an owned job handle"
    );

    wait_for_control_file(mount_point, ready_timeout, child_pid).map_err(|e| {
        // Best-effort cleanup if the mount never came up, plus the host's
        // stderr tail so the caller has something actionable.
        let _ = kill_child_silent(child_pid);
        let tail = std::fs::read_to_string(&log_path).unwrap_or_default();
        let mut tail_lines: Vec<&str> = tail.lines().rev().take(20).collect();
        tail_lines.reverse();
        anyhow::anyhow!(
            "{e}\nagentharborfs-winfsp-host stderr (tail) — full log: {}\n{}",
            log_path.display(),
            tail_lines.join("\n")
        )
    })?;

    tracing::info!(
        mount = %mount_point.display(),
        host_exe = %host_exe.display(),
        // The log is named after the mount, so tell the operator which file to
        // open rather than making them re-derive the hash.
        log = %log_path.display(),
        child_pid,
        "AgentHarborFS WinFsp host ready"
    );
    Ok((child_pid, job_handle))
}

/// Bounded existence check for a control file that lives *on* the mount.
///
/// `Path::exists` against a mount whose host has stopped answering never
/// returns — reproduced by suspending `agentharborfs-winfsp-host.exe` and watching
/// a fresh `ah agent sandbox` sit silently past 100 s at exactly this call.
/// Routing it through [`crate::mount_probe`] converts that into a prompt,
/// named error. See that module for the full rationale.
pub(crate) fn probe_control_file(control_path: &Path) -> Result<bool> {
    crate::mount_probe::path_exists_bounded(control_path).map_err(anyhow::Error::from)
}

/// Resolve the overlay lower-root the WinFsp host should be pinned to.
///
/// An explicit `workspace_override` (the sandbox launcher's `repo`) is
/// authoritative and used verbatim — it is the exact repository the
/// sandbox will overlay.  Only when no override is supplied do we fall
/// back to detecting a workspace from `cwd`.
///
/// This split is the fix for the bench-nim WinFsp regression: a
/// sub-repository nested inside a multi-repo workspace (e.g. the nim
/// checkout under `D:\ah\dev\.repo\...\nim-bootstrap`, whose ancestor
/// `D:\ah\dev` directly contains several sibling VCS roots) makes
/// `detect_workspace_root` return the *parent* `D:\ah\dev`.  Pinning the
/// host there sets `overlay.lower_root` to the wrong directory, and every
/// in-branch read misses.  Honoring the explicit `repo` keeps the lower
/// root equal to the workspace, which is what the branch's stripped
/// `workspace_prefix` requires for read-through.  See
/// `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`.
fn resolve_host_workspace_root(workspace_override: Option<&Path>, cwd: &Path) -> Option<PathBuf> {
    match workspace_override {
        Some(ws) => Some(ws.to_path_buf()),
        None => agentharborfs_core::workspace::detect_workspace_root(cwd),
    }
}

/// Name of the host image, as it appears in a process listing.
const HOST_IMAGE_NAME: &str = "agentharborfs-winfsp-host.exe";

/// PIDs of every live `agentharborfs-winfsp-host.exe` on this desktop.
///
/// Used purely for diagnostics.  A `agentharborfs-winfsp-host` spawn that fails
/// synchronously is almost always explained by a *previous* host: one that
/// still holds the mount point, still owns the inherited stderr log handle, or
/// still has the binary mapped.  Every one of those hypotheses is answered by
/// "was another host alive at that instant?", and the answer is not recoverable
/// after the fact — by the time an operator looks, the host is gone.
///
/// `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)` is the documented way to
/// walk the process list without any privilege beyond the caller's own token;
/// see
/// <https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-createtoolhelp32snapshot>.
/// Failures are swallowed: this is a diagnostic, and it must never turn a
/// reportable error into an unreportable one.
fn live_host_pids() -> Vec<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let mut pids = Vec::new();
    // SAFETY: the snapshot handle is checked before use and closed on every
    // path; `entry` is fully initialised (`dwSize` set) before each call, as
    // Process32FirstW/Process32NextW require.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return pids;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snapshot, &mut entry);
        while ok != 0 {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case(HOST_IMAGE_NAME) {
                pids.push(entry.th32ProcessID);
            }
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            ok = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    pids
}

/// Render [`live_host_pids`] for an error message.
fn describe_live_hosts() -> String {
    let pids = live_host_pids();
    if pids.is_empty() {
        format!("no other {HOST_IMAGE_NAME} process was alive at this moment")
    } else {
        format!("live {HOST_IMAGE_NAME} pids at this moment: {pids:?}")
    }
}

/// Where the host serving `mount_point` writes its stderr.
///
/// Keyed on the **mount point**, not on the binary alone.  "One host" is a
/// property of a *mount*, not of the executable: the same
/// `target/<profile>/agentharborfs-winfsp-host.exe` legitimately serves several
/// mounts at once —
///
/// * the shared per-user mount plus a `AGENTHARBORFS_FUSE_MOUNT_POINT` override
///   (see `ah_domain_types::DaemonPaths::mount_point`),
/// * one mount per git worktree in dev mode (the `get_worktree_suffix`
///   branch of the same function),
/// * any number of explicit mount points via the public
///   [`WinFspHost::start`] API,
///
/// and the spawner hands this path to the child as its inherited `hStdError`,
/// so the child keeps the handle open for its entire life.  A single
/// binary-derived name therefore made the *log file* a de-facto mutual
/// exclusion lock over hosts that are otherwise completely independent, and
/// `CreateFileW` reports that as `ERROR_SHARING_VIOLATION` — see
/// [`open_host_log`] for the failure this produced.
///
/// The mount is hashed with the same [`ah_domain_types::path_hash`] the rest of
/// the codebase uses for path identity (`winfsp_mount_lease::shared_job_name`
/// keys the shared job the same way), so the log sitting next to a mount's job
/// and sidecar lock carries the same discriminator.
fn host_log_path(host_exe: &Path, mount_point: &Path) -> PathBuf {
    let name = format!(
        "agentharborfs-winfsp-host-{}.log",
        ah_domain_types::path_hash(mount_point)
    );
    host_exe.parent().map(|p| p.join(&name)).unwrap_or_else(|| PathBuf::from(name))
}

/// Size at which the next spawn truncates the host's stderr log.
///
/// [`open_host_log`] appends rather than truncating, so without a cap the log
/// would grow without bound — the pre-fix `CREATE_ALWAYS` open reset it on
/// every spawn.  4 MiB keeps many hosts' worth of banners and mount errors
/// (each host writes a few hundred bytes unless something goes wrong) while
/// staying small enough to open in an editor.
const HOST_LOG_SIZE_CAP: u64 = 4 * 1024 * 1024;

/// Truncate the host log if it has grown past [`HOST_LOG_SIZE_CAP`].
///
/// Safe to do while another host still has the file open, *because* every
/// writer holds it with `FILE_APPEND_DATA` only: the kernel places such writes
/// at the file's current end of file rather than at a cached offset, so a
/// concurrent host's next record lands at offset 0 instead of leaving a
/// zero-filled hole.  See the `dwDesiredAccess` notes on
/// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>.
///
/// Best effort throughout: a log that cannot be trimmed is not a reason to
/// refuse to mount a filesystem.
fn rotate_host_log_if_large(path: &Path) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() <= HOST_LOG_SIZE_CAP {
        return;
    }
    // `write(true).truncate(true)` is `TRUNCATE_EXISTING` with Rust's default
    // Windows share mode (read|write|delete), so it does not fight the
    // append handles other hosts hold.
    match std::fs::OpenOptions::new().write(true).truncate(true).open(path) {
        Ok(_) => tracing::debug!(
            log = %path.display(),
            bytes = meta.len(),
            "truncated the oversized AgentHarborFS WinFsp host log"
        ),
        Err(error) => tracing::debug!(
            log = %path.display(),
            %error,
            "could not truncate the oversized AgentHarborFS WinFsp host log"
        ),
    }
}

fn locate_host_binary() -> Result<PathBuf> {
    // Resolve relative to the workspace's `target/` directory.  Prefer the
    // build profile matching THIS caller — when both `target/release` and
    // `target/debug` exist (a common dev mix where CI/bench produced a
    // release binary on one day and `just build-rust-test-binaries` produced
    // a debug binary another day), unconditionally preferring `release` picks
    // up a stale build relative to the source tree the running ah-fs-snapshots
    // came from.  Concretely this hid an agentharborfs-core fix during
    // `just test-rust`: the test binary was rebuilt with the patched
    // `HostFsBackstore::supports_native_snapshots`, but the lazy WinFsp host
    // it auto-spawned came from the pre-patch `target/release/agentharborfs-winfsp-host.exe`,
    // and every `e2e_windows_sandbox_interpose_*` test still failed with
    // `AgentHarborFS control error: Unsupported (errno=5)`.
    //
    // `cfg(debug_assertions)` matches Cargo's profile: enabled for
    // `target/debug`, disabled for `target/release` (also disabled for
    // `--release` test profiles).  Fall back to the other profile when the
    // preferred one is absent.
    let workspace_root = detect_workspace_root()?;

    // Build roots, most specific first. CARGO_TARGET_DIR relocates Cargo's
    // output out of the source tree (Nix, and this repo's devshell, both do
    // this), so consulting `<workspace>/target` alone finds nothing there — and
    // the stale-binary hazard described above is exactly what a relocated build
    // is meant to avoid, so the configured root must be searched first.
    let in_tree = workspace_root.join("target");
    let mut target_roots = Vec::new();
    if let Some(configured) = std::env::var_os("CARGO_TARGET_DIR") {
        let configured = PathBuf::from(configured);
        let configured = if configured.is_absolute() {
            configured
        } else {
            workspace_root.join(configured)
        };
        if configured != in_tree {
            target_roots.push(configured);
        }
    }
    target_roots.push(in_tree);

    // Preferred profile first within each root, per the stale-build reasoning
    // above: a matching-profile binary from the correct build directory beats
    // any profile from a less specific one.
    let profiles: [&str; 2] = if cfg!(debug_assertions) {
        ["debug", "release"]
    } else {
        ["release", "debug"]
    };
    for root in &target_roots {
        for profile in profiles {
            let candidate = root.join(profile).join("agentharborfs-winfsp-host.exe");
            if candidate.exists() {
                return Ok(candidate);
            }
        }
    }
    bail!(
        "agentharborfs-winfsp-host.exe not found under any of {:?} (profiles: {profiles:?}). \
         Build it with: cargo build --release -p agentharborfs-winfsp-host",
        target_roots
    )
}

fn detect_workspace_root() -> Result<PathBuf> {
    // The host helper is invoked from inside the workspace (CLI, daemon,
    // bench).  Walk up from the current exe to find a Cargo.lock; that's
    // the workspace root.
    let exe = std::env::current_exe().context("std::env::current_exe")?;
    for ancestor in exe.ancestors() {
        if ancestor.join("Cargo.lock").is_file() {
            return Ok(ancestor.to_path_buf());
        }
    }
    // Fallback: current directory.  Bench invocations always cd into
    // the workspace before invoking `ah`.
    std::env::current_dir().context("std::env::current_dir")
}

fn locate_winfsp_bin_dir() -> Result<PathBuf> {
    // WinFsp's MSI installs to `%ProgramFiles(x86)%\WinFsp` on x64 and
    // `%ProgramFiles%\WinFsp` on ARM64.  Mirror the lookup in
    // scripts/start-agentharborfs-winfsp-host-ci.ps1.
    let pf_x86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from);
    for base in [pf_x86, pf].into_iter().flatten() {
        let candidate = base.join("WinFsp").join("bin");
        if candidate.is_dir() {
            return Ok(candidate);
        }
    }
    bail!(
        "WinFsp installation not found under Program Files\\WinFsp\\bin. \
         Re-run scripts/windows-devenv/windows-diy-sync.ps1 to install it."
    )
}

fn compose_child_path(winfsp_bin: &Path) -> Option<OsString> {
    // Prepend WinFsp's bin dir to PATH for the child so the load-time
    // link to `winfsp-x64.dll` resolves even when the caller did not
    // source env.ps1.  Returns None when there is no existing PATH at
    // all (then the spawn inherits nothing PATH-related, which is fine
    // for the host).
    let existing = std::env::var_os("PATH")?;
    let mut combined = OsString::new();
    combined.push(winfsp_bin);
    combined.push(";");
    combined.push(&existing);
    Some(combined)
}

fn prepare_mount_point(mount_point: &Path) -> Result<()> {
    // Drive-letter mount: nothing to prepare.
    if is_drive_letter(mount_point) {
        if mount_point.exists() {
            bail!(
                "drive {} is already in use; pick another letter or unmount the existing volume",
                mount_point.display()
            );
        }
        return Ok(());
    }
    // Directory mount: only the parent must exist; WinFsp itself
    // creates the mount-point leaf during FspFileSystemSetMountPoint
    // and bails with STATUS_OBJECT_NAME_COLLISION (NTSTATUS
    // 0xD0000035) if the directory already exists, even when empty.
    // Pre-create only the parent and let WinFsp own the leaf.  If the
    // leaf already exists from a prior crash and is empty, remove it
    // so this run can take it over cleanly; if non-empty, bail loudly.
    let parent = mount_point
        .parent()
        .ok_or_else(|| anyhow::anyhow!("mount point {} has no parent", mount_point.display()))?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("creating parent {}", parent.display()))?;
    // MUST come before the `read_dir` probe below: a dangling mount-point
    // junction reports `ErrorKind::NotFound` from every path-following API,
    // so `read_dir` would classify it as "nothing here" and let the caller
    // walk into an unmountable path.  See the function's own doc comment.
    remove_dangling_mount_point_link(mount_point)?;
    match std::fs::read_dir(mount_point) {
        Ok(mut it) => {
            if it.next().is_some() {
                bail!(
                    "mount point directory {} is not empty; refuse to overwrite",
                    mount_point.display()
                );
            }
            // Empty leftover dir from a prior unclean shutdown — remove
            // it so WinFsp can claim the path.
            std::fs::remove_dir(mount_point).with_context(|| {
                format!(
                    "removing stale empty mount-point dir {}",
                    mount_point.display()
                )
            })?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => { /* expected */ }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Remove a **dangling reparse point** (WinFsp directory mount point)
/// left behind at `mount_point`, if there is one.
///
/// # The failure this exists to prevent
///
/// WinFsp mounts a filesystem onto a *directory* by creating that
/// directory and stamping it with an `IO_REPARSE_TAG_MOUNT_POINT`
/// reparse point naming the volume device it just created
/// (`\Device\Volume{GUID}\`) — see
/// <https://github.com/winfsp/winfsp/blob/master/src/dll/mount.c>
/// (`FspMountSet_Directory`).  On an orderly unmount, and also when the
/// host process is merely killed, the FSD reverses that.  It cannot
/// reverse it when the operating system stops running underneath it:
/// after a bugcheck, a hard reset or a power loss, the NTFS reparse
/// point survives the reboot but the volume it names does not.
///
/// What is left is a directory entry that enumerates fine from its
/// parent but that **nothing can open**: every path-following operation
/// resolves the reparse target, fails to find `\Device\Volume{…}`, and
/// returns `STATUS_OBJECT_PATH_NOT_FOUND` (0xC000003A).
///
/// The trap is that Rust maps the Win32 spelling of that
/// (`ERROR_PATH_NOT_FOUND`, 3) to [`std::io::ErrorKind::NotFound`], the
/// very same kind it reports for a path that genuinely does not exist.
/// [`prepare_mount_point`] therefore used to conclude "nothing here,
/// nothing to clean up" and hand the path straight to WinFsp, which died
/// on `FspFileSystemSetMountPoint` with a bare
///
/// ```text
/// Error: 0xD000003A
/// ```
///
/// (`HRESULT_FROM_NT(STATUS_OBJECT_PATH_NOT_FOUND)` — the `0x1000_0000`
/// FACILITY_NT bit over `0xC000003A`), and the sandbox reported only
/// "exited before the control socket was ready".
///
/// # Why this is safe
///
/// * [`std::fs::symlink_metadata`] opens with
///   `FILE_FLAG_OPEN_REPARSE_POINT`, so it inspects the link itself and
///   succeeds where `metadata`/`read_dir` fail — that is exactly what
///   distinguishes "dangling link" from "absent".
/// * We only remove the entry once we have *confirmed* it is
///   unreachable.  A **live** WinFsp mount is also a reparse point, but
///   it opens fine, so it falls through to `prepare_mount_point`'s
///   existing non-empty check and is never touched here.
/// * [`std::fs::remove_dir`] on a junction unlinks the junction only; it
///   never recurses into, or deletes, whatever the junction named.  (The
///   target is a dead volume device in the real case anyway.)
fn remove_dangling_mount_point_link(mount_point: &Path) -> Result<()> {
    // `symlink_metadata` does not follow the reparse point, so it tells
    // us whether an entry exists at all.
    let link_meta = match std::fs::symlink_metadata(mount_point) {
        Ok(meta) => meta,
        // Genuinely absent (or a parent component is missing) — nothing
        // to clean up.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "inspecting existing mount point {} (symlink_metadata)",
                    mount_point.display()
                )
            });
        }
    };
    if !link_meta.file_type().is_symlink() {
        // A plain directory or file: not our business here.  The caller's
        // empty/non-empty handling covers it.
        return Ok(());
    }

    // It IS a reparse point.  Is it still traversable?  If yes it is a
    // live mount (or a healthy junction the operator put there on
    // purpose) and we must not disturb it.
    match std::fs::metadata(mount_point) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => { /* dangling */ }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "probing reparse point at mount point {}",
                    mount_point.display()
                )
            });
        }
    }

    let target = std::fs::read_link(mount_point)
        .map(|t| t.display().to_string())
        .unwrap_or_else(|_| "<unreadable>".to_string());
    tracing::warn!(
        mount = %mount_point.display(),
        %target,
        "removing stale WinFsp mount-point reparse point left by an unclean \
         shutdown; its target volume no longer exists"
    );
    // `remove_dir` unlinks a junction/directory-symlink without touching
    // its target.  Fall back to `remove_file` for a *file* symlink, which
    // is not a shape WinFsp produces but is cheap to tolerate.
    std::fs::remove_dir(mount_point)
        .or_else(|_| std::fs::remove_file(mount_point))
        .with_context(|| {
            format!(
                "removing stale mount-point reparse point {} -> {target}. It is a \
                 dangling junction whose target volume is gone (left behind when the \
                 machine stopped without letting the WinFsp FSD clean up), and it makes \
                 every open of that path fail with STATUS_OBJECT_PATH_NOT_FOUND \
                 (0xC000003A)",
                mount_point.display()
            )
        })?;
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────
// Standard-handle plumbing for the spawned host.
//
// These live at module scope (rather than nested inside
// `spawn_host_isolated`) so the share-mode and disposition contract they
// encode is unit-testable without a WinFsp installation, a mount point or a
// real `CreateProcessW`.  That contract is load-bearing: getting it wrong
// stopped `ah agent sandbox` from starting at all.

/// UTF-16, NUL-terminated copy of `s`, as every `*W` Win32 entry point wants.
fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// `SECURITY_ATTRIBUTES` marking a handle inheritable.
///
/// Inheritance is what puts these handles in the child at all; the
/// `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` filter on the spawn then ensures they
/// are the *only* handles that cross over.
fn inheritable_security_attributes() -> windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
    windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: 1,
    }
}

/// Inheritable handle on `NUL` for the child's stdin/stdout.
fn open_nul_handle(write: bool) -> Result<windows_sys::Win32::Foundation::HANDLE> {
    use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    let path = to_wide(OsStr::new("NUL"));
    let access = if write {
        GENERIC_WRITE
    } else {
        FILE_GENERIC_READ
    };
    let sa = inheritable_security_attributes();
    // SAFETY: `path` is a NUL-terminated wide string and `sa` a fully
    // initialised structure, both live for the duration of the call.
    unsafe {
        let h = CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &sa,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            bail!(
                "CreateFileW(NUL) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(h)
    }
}

/// Open the host's stderr log as an inheritable, **append-only, fully shared**
/// handle, ready to become the child's `hStdError`.
///
/// # The failure this exists to prevent
///
/// This open used to be
///
/// ```text
/// CreateFileW(log, GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_DELETE,
///             …, CREATE_ALWAYS, …)
/// ```
///
/// i.e. it asked for write access while refusing to share write access, and
/// the handle it produced is then held by the spawned host for its *entire
/// life* (it is the child's `hStdError`).  A second host — for another mount,
/// or for the same mount while the previous one is still shutting down — could
/// therefore not be spawned at all: `CreateFileW` failed with
/// `ERROR_SHARING_VIOLATION` (32, "The process cannot access the file because
/// it is being used by another process"), and because the log open sits on the
/// critical path of `spawn_host_isolated`, the whole `ah agent sandbox`
/// invocation died with
///
/// ```text
/// Provider error: starting agentharborfs-winfsp-host: spawning …\agentharborfs-winfsp-host.exe
/// Error: Failed to prepare writable workspace with any provider
/// ```
///
/// within ~3 ms of starting.  In the `just bench-nim` matrix this took out
/// every AgentHarborFS cell after the first one, while each of those cells passed
/// when run on its own — the giveaway that the blocker was inherited state and
/// not the cell.
///
/// # Why these flags
///
/// * `FILE_SHARE_WRITE` (the load-bearing change): another host holding this
///   log must not be able to veto our open.  A diagnostic sink is not a lock.
/// * `FILE_APPEND_DATA` **without** `FILE_WRITE_DATA`: the kernel places every
///   write through such a handle at the file's current end of file, so two
///   hosts writing one log interleave whole records instead of overwriting
///   each other at stale offsets.  This is the documented way to share a log
///   file between processes — see the `dwDesiredAccess` table in
///   <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>.
/// * `OPEN_ALWAYS` rather than `CREATE_ALWAYS`: truncating on open would
///   discard the log of a host that is still running, and it is precisely that
///   host's records that explain why the mount is in the state it is in.
///   [`rotate_host_log_if_large`] keeps the file bounded instead.
///
/// Net effect: the same contract the desktop lifecycle host already uses for
/// its per-session log (`create(true).append(true)` plus an id-keyed path —
/// `ah_cli::use_cmd::desktop::session::{lifecycle_host_log_path,
/// open_process_log}`), expressed through raw `CreateFileW` because this
/// handle must additionally be **inheritable** (Rust's `OpenOptions` always
/// creates non-inheritable handles, and inheritance is how the child gets its
/// `hStdError` at all).
fn open_host_log(path: &Path) -> Result<windows_sys::Win32::Foundation::HANDLE> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_ALWAYS,
    };

    rotate_host_log_if_large(path);
    let wide = to_wide(path.as_os_str());
    let sa = inheritable_security_attributes();
    // SAFETY: as in `open_nul_handle`.
    unsafe {
        let h = CreateFileW(
            wide.as_ptr(),
            FILE_APPEND_DATA,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &sa,
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            bail!(
                "CreateFileW({}) failed: {}",
                path.display(),
                std::io::Error::last_os_error()
            );
        }
        Ok(h)
    }
}

fn is_drive_letter(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    matches!(bytes, [c, b':'] | [c, b':', b'\\'] | [c, b':', b'/'] if c.is_ascii_alphabetic())
}

/// Poll for `<mount_point>\.agentharborfs\control` until it appears, the host dies,
/// or `timeout` elapses.
///
/// The probe is deliberately NOT a bare `Path::exists`. A poll loop that
/// checks a wall-clock deadline *between* iterations is only bounded if each
/// iteration is bounded — and `exists()` against a mount whose host has
/// stopped answering never returns, so the deadline check is never reached
/// and the "60 s" wait becomes infinite. Each probe therefore gets its own
/// slice of the remaining budget via [`crate::mount_probe`].
/// Quote one argument for a `CreateProcessW` command line, following the
/// documented `CommandLineToArgvW` rules.
///
/// The rule that matters and that a naive `"` + token + `"` gets wrong: a
/// run of backslashes immediately preceding the closing quote must be
/// doubled, because otherwise the last one escapes the quote. Interior
/// backslashes (the common case for Windows paths) are literal and are
/// left alone.
///
/// Embedded `"` is also escaped, for completeness — Windows forbids it in
/// file names, but this helper is not the right place to rely on that.
///
/// <https://learn.microsoft.com/en-us/cpp/cpp/main-function-command-line-args#parsing-c-command-line-arguments>
#[cfg(target_os = "windows")]
fn quote_cmdline_arg(arg: &std::ffi::OsStr) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    const BACKSLASH: u16 = b'\\' as u16;
    const QUOTE: u16 = b'"' as u16;

    let units: Vec<u16> = arg.encode_wide().collect();
    let mut out: Vec<u16> = Vec::with_capacity(units.len() + 8);
    out.push(QUOTE);
    let mut pending_backslashes = 0usize;
    for unit in units {
        match unit {
            BACKSLASH => pending_backslashes += 1,
            QUOTE => {
                // Double the run, then escape the quote itself.
                out.extend(std::iter::repeat_n(BACKSLASH, pending_backslashes * 2 + 1));
                pending_backslashes = 0;
                out.push(QUOTE);
            }
            other => {
                out.extend(std::iter::repeat_n(BACKSLASH, pending_backslashes));
                pending_backslashes = 0;
                out.push(other);
            }
        }
    }
    // Trailing run abuts the closing quote, so it must be doubled.
    out.extend(std::iter::repeat_n(BACKSLASH, pending_backslashes * 2));
    out.push(QUOTE);
    OsString::from_wide(&out)
}

/// The control pseudo-file path for a mount point.
///
/// Single source of truth so [`WinFspHost::control_path`] and
/// [`wait_for_control_file`] cannot disagree — they did, and the
/// disagreement was invisible because both were wrong in the same way.
///
/// A bare drive-letter mount point (`"Z:"`) is a **drive-relative** path
/// root, so `Path::new("Z:").join(".agentharborfs")` yields
/// `Z:.agentharborfs` — ".agentharborfs under whatever the process's
/// current directory on drive Z: happens to be" — not `Z:\.agentharborfs`.
/// [`WinFspHost::start`] documents `"Z:"` as a supported mount point, so
/// the normalization belongs here rather than in every caller. It
/// resolves correctly by accident most of the time (a process that has
/// never `cd`'d on Z: has `Z:\` as its per-drive current directory),
/// which is what makes it a trap: it only breaks once something derives
/// further paths from the result, and then the drive-relative spelling
/// propagates into a malformed NT device target.
#[cfg(target_os = "windows")]
fn control_path_for_mount(mount_point: &Path) -> PathBuf {
    let raw = mount_point.to_string_lossy();
    let root = if matches!(raw.as_bytes(), [c, b':'] if c.is_ascii_alphabetic()) {
        PathBuf::from(format!("{raw}\\"))
    } else {
        mount_point.to_path_buf()
    };
    root.join(".agentharborfs").join("control")
}

fn wait_for_control_file(mount_point: &Path, timeout: Duration, child_pid: u32) -> Result<()> {
    let control_path = control_path_for_mount(mount_point);
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        // Cap a single probe so a wedged mount cannot consume the whole
        // budget in one uninterruptible call, while never exceeding it.
        let slice = remaining.min(Duration::from_secs(5));
        match crate::mount_probe::path_exists_within(&control_path, slice) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(probe_timeout) => {
                // The mount answered nothing for a whole slice. Keep polling
                // until the overall deadline — a host that is still starting
                // up can legitimately stall a probe — but remember the last
                // diagnostic so the final error explains what happened.
                tracing::debug!(%probe_timeout, "AgentHarborFS control-file probe stalled");
            }
        }
        if !is_pid_alive(child_pid) {
            bail!(
                "agentharborfs-winfsp-host (pid {}) exited before the control file appeared at {}",
                child_pid,
                control_path.display()
            );
        }
        std::thread::sleep(Duration::from_millis(250).min(remaining));
    }
    bail!(
        "AgentHarborFS WinFsp mount did not become ready within {:?}: control file {} did not appear \
         (host pid {} is still running — it may be wedged; check for a stale \
         agentharborfs-winfsp-host.exe holding the mount point)",
        timeout,
        control_path.display(),
        child_pid,
    )
}

fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut exit_code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut exit_code);
        CloseHandle(handle);
        ok != 0 && exit_code == STILL_ACTIVE
    }
}

fn kill_child_silent(pid: u32) -> Result<()> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            bail!("OpenProcess({}, PROCESS_TERMINATE) failed", pid);
        }
        let _ = TerminateProcess(handle, 1);
        CloseHandle(handle);
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────
// Raw CreateProcessW spawn that limits handle inheritance to exactly
// the three std-handle replacements (NUL, NUL, log-file).
//
// Why this exists: `std::process::Command::spawn` on Windows calls
// `CreateProcessW(..., bInheritHandles=TRUE, ...)`, which inherits
// **every** inheritable handle in the parent process.  This host is
// auto-spawned from `ah agent sandbox` whose parent may be a Python
// harness running `subprocess.run(..., stdout=PIPE, stderr=PIPE)`.
// Those pipe handles are inheritable and reach us through `ah.exe`'s
// process.  If the host inherits them, the harness's
// `communicate()` never sees EOF on the pipes after `ah.exe` exits
// (the host still holds the write ends), and the entire harness
// hangs.  The bench's `sandbox-agentharborfs-interpose` cell exhibited
// this — bash sat with the cell's `cat`-pipe wedged because the
// long-lived host held its write side.
//
// The fix is `STARTUPINFOEX` with `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`
// listing only the three handles we actually want the child to see.
// All other inheritable handles in the parent are filtered out by the
// kernel during process creation.
fn spawn_host_isolated(
    host_exe: &Path,
    mount_point_arg: &OsStr,
    stderr_log: &Path,
    child_path_override: Option<&OsStr>,
    extra_args: &[OsString],
    // Which `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` regime the child joins.
    // See [`HostJob`] — the choice is the difference between "dies with my
    // process" and "dies when the LAST user of the shared mount leaves".
    job: HostJob<'_>,
) -> Result<(u32, Option<usize>)> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
        DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
        InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
        ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute,
    };

    // PROC_THREAD_ATTRIBUTE_HANDLE_LIST is defined in winbase.h; not
    // re-exported by all `windows-sys` feature combos, so spell it
    // out.  See processthreadsapi.h for the formula.
    const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;

    // Build command line: quote the exe + mount arg + any extra args.
    //
    // Naive `"` + token + `"` is NOT sufficient, and the previous comment
    // here justified it with the wrong invariant ("none of the args
    // contain embedded double-quotes").  The breaking character is a
    // **trailing backslash**: per `CommandLineToArgvW`, "a backslash is
    // interpreted literally, unless it immediately precedes a double
    // quotation mark", so `"Z:\"` escapes its own closing quote and the
    // argument swallows everything that follows.  That is exactly what
    // happened with a `Z:\` mount point — the host received one argument
    // spelled `Z:" --workspace-root D:\…` and failed with "mount point …
    // is unusable", naming a path nobody had asked for.
    //
    // <https://learn.microsoft.com/en-us/cpp/cpp/main-function-command-line-args#parsing-c-command-line-arguments>
    let mut cmdline: OsString = OsString::new();
    cmdline.push(quote_cmdline_arg(host_exe.as_os_str()));
    cmdline.push(" ");
    cmdline.push(quote_cmdline_arg(mount_point_arg));
    for arg in extra_args {
        cmdline.push(" ");
        cmdline.push(quote_cmdline_arg(arg.as_os_str()));
    }
    let mut cmdline_w = to_wide(&cmdline);

    // Build environment block (UTF-16, NUL-separated, double-NUL terminated)
    // inheriting our env minus PATH, then injecting the augmented PATH.
    let env_block_w: Vec<u16> = {
        let mut entries: Vec<(OsString, OsString)> = std::env::vars_os()
            .filter(|(k, _)| {
                let k_str = k.to_string_lossy();
                !k_str.eq_ignore_ascii_case("PATH")
            })
            .collect();
        if let Some(path) = child_path_override {
            entries.push((OsString::from("PATH"), path.to_os_string()));
        }
        entries.sort_by(|a, b| {
            a.0.to_string_lossy()
                .to_ascii_uppercase()
                .cmp(&b.0.to_string_lossy().to_ascii_uppercase())
        });
        let mut out: Vec<u16> = Vec::new();
        for (k, v) in entries {
            out.extend(k.encode_wide());
            out.push(b'=' as u16);
            out.extend(v.encode_wide());
            out.push(0);
        }
        out.push(0);
        out
    };

    unsafe {
        let h_in = open_nul_handle(false)?;
        let h_out = open_nul_handle(true)?;
        // The host's stderr log is a DIAGNOSTIC SINK, never a prerequisite.
        // Refusing to bring a filesystem up because a *log file* could not be
        // opened is strictly worse than bringing it up with its stderr
        // discarded, and the old code did exactly that: the sandbox aborted
        // with "Failed to prepare writable workspace with any provider"
        // because of an inaccessible `.log`.  `open_host_log` no longer fails
        // for the reason that used to bite (another host holding the file —
        // see its docs), but a read-only or full `target/` directory, a
        // tightened ACL, or an antivirus scanner can still refuse it, and none
        // of those should cost the operator their mount.  Degrade loudly.
        let h_err = match open_host_log(stderr_log) {
            Ok(h) => h,
            Err(error) => {
                let rendered = format!("{error:#}");
                tracing::warn!(
                    log = %stderr_log.display(),
                    error = %rendered,
                    "could not open the AgentHarborFS WinFsp host's stderr log; starting the \
                     host with its stderr discarded. Host-side mount diagnostics will be \
                     unavailable for this mount until the log path is writable again."
                );
                open_nul_handle(true)?
            }
        };
        // Close handles on early exit.
        let cleanup = |h_in: HANDLE, h_out: HANDLE, h_err: HANDLE| {
            CloseHandle(h_in);
            CloseHandle(h_out);
            CloseHandle(h_err);
        };

        // Allocate the proc-thread attribute list (one attribute: handle list).
        let mut attr_size: usize = 0;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attr_size);
        let mut attr_buf: Vec<u8> = vec![0u8; attr_size];
        let attr_list: LPPROC_THREAD_ATTRIBUTE_LIST = attr_buf.as_mut_ptr() as _;
        if InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) == 0 {
            let err = std::io::Error::last_os_error();
            cleanup(h_in, h_out, h_err);
            bail!("InitializeProcThreadAttributeList failed: {err}");
        }
        let handles_to_inherit: [HANDLE; 3] = [h_in, h_out, h_err];
        if UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            handles_to_inherit.as_ptr() as _,
            std::mem::size_of::<[HANDLE; 3]>(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ) == 0
        {
            let err = std::io::Error::last_os_error();
            DeleteProcThreadAttributeList(attr_list);
            cleanup(h_in, h_out, h_err);
            bail!("UpdateProcThreadAttribute failed: {err}");
        }

        let mut sinfo: STARTUPINFOEXW = std::mem::zeroed();
        sinfo.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        sinfo.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        sinfo.StartupInfo.hStdInput = h_in;
        sinfo.StartupInfo.hStdOutput = h_out;
        sinfo.StartupInfo.hStdError = h_err;
        sinfo.lpAttributeList = attr_list;

        // Create a Job Object with kill-on-close BEFORE spawning so we can
        // assign the child while it is still suspended — see the comment on
        // [`ChildHandle::job`] for the orphan-host rationale.  If any of
        // the job steps fail we fall back to the legacy "PID + Drop kills
        // via TerminateProcess" path; the host still runs, it just won't
        // be auto-reaped on abnormal parent exit.
        //
        // The `use_job_object` flag opts out entirely: the test-detached
        // spawn path needs the host to survive the calling test process,
        // exactly the lifecycle the kill-on-close job would prevent.
        // `assign_to` is the job the still-suspended child will be put in;
        // `owned_job` is the handle THIS call must hand back to the caller
        // (only the private regime creates a job of its own — the shared one
        // is owned by the `SharedMountJob` the caller already holds).
        let mut assign_to: Option<HANDLE> = None;
        let mut job_handle: Option<usize> = None;
        match job {
            HostJob::None => {}
            HostJob::Shared(shared) => {
                assign_to = Some(shared.raw());
            }
            HostJob::Private => {
                let job: HANDLE = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
                if !job.is_null() {
                    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                    if SetInformationJobObject(
                        job,
                        JobObjectExtendedLimitInformation,
                        &info as *const _ as _,
                        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    ) == 0
                    {
                        let err = std::io::Error::last_os_error();
                        tracing::warn!(
                            "SetInformationJobObject(KILL_ON_JOB_CLOSE) failed; child may orphan on abnormal exit: {err}"
                        );
                        CloseHandle(job);
                    } else {
                        assign_to = Some(job);
                        job_handle = Some(job as usize);
                    }
                } else {
                    let err = std::io::Error::last_os_error();
                    tracing::warn!(
                        "CreateJobObjectW failed; child may orphan on abnormal exit: {err}"
                    );
                }
            }
        }

        let mut pinfo: PROCESS_INFORMATION = std::mem::zeroed();
        let ok = CreateProcessW(
            std::ptr::null(),
            cmdline_w.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            // bInheritHandles must be TRUE for the handle-list filter
            // to take effect — see the PROC_THREAD_ATTRIBUTE_HANDLE_LIST
            // documentation.  The list, not this flag, decides which
            // handles cross over.
            1,
            CREATE_NEW_PROCESS_GROUP
                | DETACHED_PROCESS
                | EXTENDED_STARTUPINFO_PRESENT
                | CREATE_UNICODE_ENVIRONMENT
                // Spawn suspended so we can assign to the Job Object
                // BEFORE the child runs a single instruction.  Without
                // this, the child could spawn its own grandchildren in
                // the window between CreateProcessW and
                // AssignProcessToJobObject, and those grandchildren
                // would escape the job — see "Nested Jobs" in MSDN.
                | if assign_to.is_some() { CREATE_SUSPENDED } else { 0 },
            env_block_w.as_ptr() as _,
            std::ptr::null(),
            &mut sinfo as *mut _ as _,
            &mut pinfo,
        );
        DeleteProcThreadAttributeList(attr_list);
        cleanup(h_in, h_out, h_err);
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if let Some(j) = job_handle {
                CloseHandle(j as _);
            }
            bail!("CreateProcessW failed: {err}");
        }

        // Assign-then-resume.  If assignment fails (e.g. the child was
        // somehow already in an incompatible job), keep going without the
        // job — the host still runs; only the orphan-on-crash protection
        // is lost for this instance.
        if let Some(j) = assign_to {
            if AssignProcessToJobObject(j, pinfo.hProcess) == 0 {
                let err = std::io::Error::last_os_error();
                tracing::warn!(
                    "AssignProcessToJobObject failed; child may orphan on abnormal exit: {err}"
                );
                if let Some(owned) = job_handle.take() {
                    CloseHandle(owned as _);
                }
            }
            // ResumeThread returns the previous suspend count; <=0 is
            // expected here (we created with one suspend).  -1 means
            // failure; the child is stuck suspended.
            if ResumeThread(pinfo.hThread) == u32::MAX {
                let err = std::io::Error::last_os_error();
                if let Some(j) = job_handle {
                    CloseHandle(j as _);
                }
                CloseHandle(pinfo.hProcess);
                CloseHandle(pinfo.hThread);
                bail!("ResumeThread failed: {err}");
            }
        }

        // We don't need the process or thread handles in the parent.
        // The job-object kill-on-close handles lifecycle for normal and
        // abnormal parent exits; the legacy TerminateProcess(PID) path
        // in `kill_child_silent` remains for the no-job fallback.
        CloseHandle(pinfo.hProcess);
        CloseHandle(pinfo.hThread);
        Ok((pinfo.dwProcessId, job_handle))
    }
}

/// Regression tests for the host's stderr log.
///
/// # The failure these pin
///
/// `just bench-nim` runs a 9-cell matrix.  Every AgentHarborFS cell after the
/// first WinFsp cell failed within ~3 ms of starting, all with
///
/// ```text
/// Provider error: starting agentharborfs-winfsp-host: spawning …\agentharborfs-winfsp-host.exe
/// Error: Failed to prepare writable workspace with any provider
/// ```
///
/// while each of those cells passed when run on its own.  The blocker was the
/// host's stderr log: the spawner opened
/// `target/<profile>/agentharborfs-winfsp-host.log` with `GENERIC_WRITE` and a share
/// mode that *excluded other writers*, then handed the handle to the host as
/// its `hStdError` — where it stays for the host's entire life.  Any second
/// host (another mount, or the same mount while the previous host is still
/// shutting down) therefore could not be spawned at all: `CreateFileW`
/// returned `ERROR_SHARING_VIOLATION` (32) and, because the log open sits on
/// the critical path of `spawn_host_isolated`, the whole sandbox died.
///
/// These tests exercise exactly that open — no WinFsp installation, no mount
/// point, no `CreateProcessW` — so the contract is pinned at the layer where
/// it broke.
#[cfg(all(test, windows))]
mod host_log_tests {
    use super::{
        HOST_LOG_SIZE_CAP, host_log_path, open_host_log, rotate_host_log_if_large, to_wide,
    };
    use std::fs;
    use std::io::Write;
    use std::path::{Path, PathBuf};

    /// Per-test log file, per the repo's testing guidelines: full detail lands
    /// in a unique file, successful runs print nothing, and a failing run
    /// prints the path and size so the log can be opened directly instead of
    /// being dumped into the console.
    struct TestLog {
        file: fs::File,
        path: PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-fs-snapshots");
            fs::create_dir_all(&log_dir).expect("create test log directory");
            let path = log_dir.join(format!(
                "{test_name}-{}-{}.log",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or_default()
            ));
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .expect("create unique test log");
            writeln!(file, "test={test_name}").expect("write test log header");
            Self { file, path }
        }

        fn record(&mut self, message: impl std::fmt::Display) {
            writeln!(self.file, "{message}").expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "winfsp host-log test log: {} ({size} bytes)",
                    self.path.display(),
                );
            }
        }
    }

    /// Adopt a raw handle as a `File` so the test can write through it and so
    /// it is closed deterministically at end of scope.
    fn adopt(handle: windows_sys::Win32::Foundation::HANDLE) -> fs::File {
        use std::os::windows::io::FromRawHandle;
        // SAFETY: `open_host_log` returns an owned, valid file handle and the
        // caller transfers ownership to the returned `File` exactly once.
        unsafe { fs::File::from_raw_handle(handle as _) }
    }

    /// **The regression.**  A second host spawn must not be blocked by the log
    /// handle a live host is holding.
    ///
    /// Disable the fix (restore `GENERIC_WRITE` /
    /// `FILE_SHARE_READ | FILE_SHARE_DELETE` / `CREATE_ALWAYS` in
    /// [`open_host_log`]) and the second open fails with
    /// `ERROR_SHARING_VIOLATION` — which is precisely what aborted five of the
    /// nine `just bench-nim` cells.
    #[test]
    fn a_live_hosts_log_handle_does_not_block_the_next_host() {
        let mut log = TestLog::new("winfsp-host-log-does-not-block-next-host");
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agentharborfs-winfsp-host-deadbeef.log");

        // Exactly the handle a LIVE host holds: the spawner's inheritable
        // stderr handle, which the child keeps for its whole lifetime.
        // Adopted immediately so a failing assertion below cannot leave the
        // handle open and defeat the temp directory's cleanup.
        let first = adopt(open_host_log(&path).expect("first host's log handle"));
        log.record(format!("first handle opened for {}", path.display()));

        let second = match open_host_log(&path) {
            Ok(handle) => adopt(handle),
            Err(error) => {
                log.record(format!("second open failed: {error:#}"));
                panic!(
                    "a second agentharborfs-winfsp-host could not be spawned while the first \
                     still held {}: {error:#}.  The host's stderr log is a diagnostic \
                     sink, not a mutual-exclusion lock — opening it must tolerate other \
                     writers (FILE_SHARE_WRITE) or every `ah agent sandbox` that has to \
                     spawn a host while another one lives dies with \
                     `Failed to prepare writable workspace with any provider`.",
                    path.display(),
                );
            }
        };
        log.record("second handle opened while the first was still held");

        drop(second);
        drop(first);
    }

    /// Two hosts sharing one log must both be readable afterwards.
    ///
    /// Sharing writes is only safe because the handle is opened with
    /// `FILE_APPEND_DATA` and *not* `FILE_WRITE_DATA`: the kernel then places
    /// every write at the current end of file.  Grant `FILE_WRITE_DATA` (or
    /// `GENERIC_WRITE`) instead and the two hosts write at independent,
    /// stale offsets — the second host's records overwrite the first's.
    #[test]
    fn two_hosts_sharing_one_log_do_not_overwrite_each_other() {
        let mut log = TestLog::new("winfsp-host-log-append-does-not-overwrite");
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agentharborfs-winfsp-host-cafe1234.log");

        let mut first = adopt(open_host_log(&path).expect("first host's log handle"));
        let mut second = adopt(open_host_log(&path).expect("second host's log handle"));

        // Interleave, so a stale-offset write would visibly clobber.
        first.write_all(b"host-one-line-one\n").expect("first write");
        second.write_all(b"host-two-line-one\n").expect("second write");
        first.write_all(b"host-one-line-two\n").expect("first write again");
        drop(first);
        drop(second);

        let contents = fs::read_to_string(&path).expect("read shared log");
        log.record(format!("log contents: {contents:?}"));
        for expected in [
            "host-one-line-one",
            "host-two-line-one",
            "host-one-line-two",
        ] {
            assert!(
                contents.contains(expected),
                "record {expected:?} was lost from a log shared by two hosts; the handle \
                 must be FILE_APPEND_DATA-only so the kernel forces every write to the \
                 current end of file.  Full log: {}",
                log.path.display(),
            );
        }
        assert!(
            !contents.contains('\0'),
            "the shared log has a zero-filled hole, i.e. a writer wrote at a stale \
             offset: {contents:?}"
        );
    }

    /// Distinct mounts must get distinct logs.
    ///
    /// One binary legitimately serves several mounts at once (a
    /// `AGENTHARBORFS_FUSE_MOUNT_POINT` override, one mount per worktree in dev
    /// mode, the permanent test daemon alongside a sandbox's private mount).
    /// Deriving the log name from the *binary* made the log file an accidental
    /// exclusion lock between hosts that share nothing else.
    #[test]
    fn distinct_mounts_get_distinct_host_logs() {
        let exe = Path::new(r"D:\ah\dev\agent-harbor\target\release\agentharborfs-winfsp-host.exe");
        let shared = Path::new(r"C:\Users\me\AppData\Local\AgentHarbor\agentharborfs");
        let worktree = Path::new(r"C:\Users\me\AppData\Local\AgentHarbor\agentharborfs-wt-b");
        let drive = Path::new(r"Z:");

        let logs = [
            host_log_path(exe, shared),
            host_log_path(exe, worktree),
            host_log_path(exe, drive),
        ];
        for (i, a) in logs.iter().enumerate() {
            assert_eq!(
                a.parent(),
                exe.parent(),
                "the log must stay next to the binary so existing tooling finds it"
            );
            for b in logs.iter().skip(i + 1) {
                assert_ne!(
                    a,
                    b,
                    "two different mounts share one log file ({}); their hosts then \
                     contend over it and the second one cannot be spawned",
                    a.display()
                );
            }
        }
        // Same mount, same log: two users of one mount must agree on the path,
        // or the readiness diagnostics point at the wrong file.
        assert_eq!(host_log_path(exe, shared), host_log_path(exe, shared));
    }

    /// Appending instead of truncating must not make the log grow without
    /// bound, and trimming it must be safe while a host still holds it.
    ///
    /// The second half is the interesting one: after truncation, the held
    /// append handle's next write must land at offset 0.  If the handle had
    /// been opened with `FILE_WRITE_DATA`, that write would land at its
    /// cached offset instead and leave a multi-megabyte zero-filled hole.
    #[test]
    fn an_oversized_log_is_trimmed_without_disturbing_a_live_host() {
        let mut log = TestLog::new("winfsp-host-log-rotation");
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agentharborfs-winfsp-host-f00dface.log");

        fs::write(&path, vec![b'x'; (HOST_LOG_SIZE_CAP + 1) as usize]).expect("seed oversized log");
        let mut live_host = adopt(open_host_log(&path).expect("live host's log handle"));
        // `open_host_log` rotates on entry, so the seeded bulk is already gone.
        let after_open = fs::metadata(&path).expect("stat log").len();
        log.record(format!("size after the rotating open: {after_open}"));
        assert_eq!(
            after_open,
            0,
            "an oversized host log was not trimmed; appending without a cap grows it \
             forever. Full log: {}",
            log.path.display()
        );

        live_host.write_all(b"still-writing\n").expect("live host keeps logging");
        drop(live_host);
        let contents = fs::read_to_string(&path).expect("read trimmed log");
        assert_eq!(
            contents, "still-writing\n",
            "after trimming, the live host's next record must land at offset 0; a \
             zero-filled hole means the handle was not append-only"
        );

        // Below the cap: nothing is touched, so a small log keeps its history
        // across spawns (the whole point of dropping CREATE_ALWAYS).
        let small = dir.path().join("agentharborfs-winfsp-host-small.log");
        fs::write(&small, b"previous host's diagnostics\n").expect("seed small log");
        rotate_host_log_if_large(&small);
        assert_eq!(
            fs::read_to_string(&small).expect("read small log"),
            "previous host's diagnostics\n",
            "a log below the size cap must not be trimmed — the previous host's records \
             are what explain the state the mount is in"
        );
    }

    /// A log that genuinely cannot be opened must produce an error that names
    /// the path, because the spawn path only *warns* and then starts the host
    /// with its stderr discarded — the operator's sole clue is that message.
    #[test]
    fn an_unopenable_log_reports_the_path_it_failed_on() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A directory can never be opened with FILE_APPEND_DATA.
        let as_dir = dir.path().join("agentharborfs-winfsp-host-dir.log");
        fs::create_dir(&as_dir).expect("create directory in the log's place");

        let error = open_host_log(&as_dir).expect_err("a directory is not an openable log");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("agentharborfs-winfsp-host-dir.log"),
            "the diagnostic must name the log it could not open, got: {rendered}"
        );
    }

    /// `to_wide` underpins every `*W` call in this module; a missing
    /// terminator would make `CreateFileW` read past the buffer.
    #[test]
    fn wide_strings_are_nul_terminated() {
        let wide = to_wide(std::ffi::OsStr::new("ab"));
        assert_eq!(wide, vec![b'a' as u16, b'b' as u16, 0]);
    }
}

#[cfg(test)]
mod workspace_root_tests {
    use super::resolve_host_workspace_root;
    use std::fs;

    /// Regression for the bench-nim WinFsp cell (`sandbox-agentharborfs-winfsp-*`):
    /// when the sandboxed repo is a single VCS repo nested inside a
    /// directory that itself holds ≥2 sibling VCS roots, CWD-based
    /// `detect_workspace_root` returns the multi-repo *parent*, not the
    /// nested repo.  Pinning the host's `--workspace-root` there sets
    /// `overlay.lower_root` to the wrong directory and every in-branch read
    /// of a workspace file (`koch.nim`) misses.  The launcher must instead
    /// pass the explicit `repo`, which `resolve_host_workspace_root` honors
    /// verbatim.
    #[test]
    fn explicit_repo_overrides_multi_repo_parent_detection() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("dev");
        // Two sibling VCS roots directly under `ws` → `ws` looks like a
        // multi-repo workspace to the detector.
        fs::create_dir_all(ws.join("sibling-a").join(".git")).unwrap();
        fs::create_dir_all(ws.join("sibling-b").join(".git")).unwrap();
        // The sandboxed repo is a *nested* single repo (mirrors
        // `…\bench-repos\nim-bootstrap`).
        let nested_repo =
            ws.join(".repo").join("projects").join("bench-repos").join("nim-bootstrap");
        fs::create_dir_all(nested_repo.join(".git")).unwrap();

        let ws_canon = fs::canonicalize(&ws).unwrap();
        let nested_canon = fs::canonicalize(&nested_repo).unwrap();

        // The trap: with no explicit repo, detection climbs to the
        // multi-repo parent — the exact wrong lower-root that made
        // `koch.nim` unreadable.
        let detected = resolve_host_workspace_root(None, &nested_repo).unwrap();
        assert_eq!(
            fs::canonicalize(&detected).unwrap(),
            ws_canon,
            "detect_workspace_root is expected to return the multi-repo parent \
             for a nested sub-repo — this is precisely why the launcher must \
             not rely on it"
        );

        // The fix: an explicit repo is used verbatim, so the host's
        // lower-root equals the workspace and read-through lands on the
        // real file.
        let pinned = resolve_host_workspace_root(Some(&nested_repo), &nested_repo).unwrap();
        assert_eq!(
            fs::canonicalize(&pinned).unwrap(),
            nested_canon,
            "an explicit workspace/repo must be honored verbatim, never \
             re-derived from CWD"
        );
    }
}

/// Regression tests for stale WinFsp mount points.
///
/// A directory mount point is an NTFS reparse point naming the WinFsp
/// volume device.  When the machine stops without letting the WinFsp FSD
/// clean up (bugcheck / hard reset / power loss) the reparse point
/// survives the reboot and the volume does not, leaving a **dangling
/// junction** at the canonical mount path
/// (`%LOCALAPPDATA%\AgentHarbor\agentharborfs`).
///
/// Observed failure before the fix — a single opaque line in
/// the host's stderr log (`target/release/agentharborfs-winfsp-host-<hash>.log`,
/// see [`host_log_path`]):
///
/// ```text
/// Error: 0xD000003A
/// ```
///
/// `0xD000003A` is `HRESULT_FROM_NT(STATUS_OBJECT_PATH_NOT_FOUND)`,
/// raised by `FspFileSystemSetMountPoint`, and it surfaced to the user
/// only as "agentharborfs-winfsp-host (pid N) exited before the control socket
/// was ready".
#[cfg(all(test, windows))]
mod stale_mount_point_tests {
    use super::{prepare_mount_point, remove_dangling_mount_point_link};
    use std::path::{Path, PathBuf};

    /// Build a dangling directory junction at `<dir>/link`.
    ///
    /// A junction to a since-deleted directory reproduces the *exact*
    /// failure mode of a junction to a since-deleted volume device — both
    /// resolve to `STATUS_OBJECT_PATH_NOT_FOUND` on every path-following
    /// open — while needing no WinFsp mount, no reboot, and no
    /// privileges.  `mklink /J` creates junctions without
    /// `SeCreateSymbolicLinkPrivilege` (unlike `std::os::windows::fs::
    /// symlink_dir`, which needs Developer Mode or elevation).
    fn dangling_junction(dir: &Path) -> PathBuf {
        let target = dir.join("gone");
        let link = dir.join("link");
        std::fs::create_dir_all(&target).expect("create junction target");
        let status = std::process::Command::new("cmd")
            .arg("/c")
            .arg("mklink")
            .arg("/J")
            .arg(&link)
            .arg(&target)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("run mklink");
        assert!(status.success(), "mklink /J failed: {status:?}");
        std::fs::remove_dir(&target).expect("remove junction target");
        link
    }

    /// The trap itself, pinned so nobody "simplifies"
    /// [`remove_dangling_mount_point_link`] back to a `metadata` /
    /// `read_dir` probe.
    ///
    /// Windows reports `ERROR_PATH_NOT_FOUND` (3) for a traversal through
    /// a dead reparse target, and Rust maps it to the same
    /// [`std::io::ErrorKind::NotFound`] it uses for a path that is simply
    /// absent.  Only `symlink_metadata` (which opens with
    /// `FILE_FLAG_OPEN_REPARSE_POINT`) can tell the two apart.
    #[test]
    fn dangling_junction_is_indistinguishable_from_absent_via_metadata() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let link = dangling_junction(tmp.path());

        assert_eq!(
            std::fs::metadata(&link).map(|_| ()).unwrap_err().kind(),
            std::io::ErrorKind::NotFound,
            "a dangling reparse point must look absent to `metadata` — that is \
             the whole reason `prepare_mount_point` needs `symlink_metadata`"
        );
        assert_eq!(
            std::fs::read_dir(&link).map(|_| ()).unwrap_err().kind(),
            std::io::ErrorKind::NotFound,
            "…and equally absent to `read_dir`"
        );
        assert!(
            std::fs::symlink_metadata(&link)
                .expect("symlink_metadata must still see the link itself")
                .file_type()
                .is_symlink(),
            "symlink_metadata is the only probe that distinguishes a dangling \
             reparse point from an absent path"
        );
    }

    /// The regression: `prepare_mount_point` must leave the path
    /// genuinely free for `FspFileSystemSetMountPoint` to claim.
    ///
    /// Before the fix it returned `Ok(())` with the dangling junction
    /// still in place, and the host died with `Error: 0xD000003A`.
    #[test]
    fn prepare_mount_point_clears_a_dangling_mount_point_junction() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let link = dangling_junction(tmp.path());

        prepare_mount_point(&link).expect("prepare_mount_point must clear a stale mount point");

        match std::fs::symlink_metadata(&link) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            other => panic!(
                "stale mount-point junction {} survived prepare_mount_point \
                 ({other:?}). WinFsp's FspFileSystemSetMountPoint then fails with \
                 STATUS_OBJECT_PATH_NOT_FOUND (0xC000003A, surfaced as HRESULT \
                 0xD000003A) and the host exits before the control file appears.",
                link.display(),
            ),
        }
    }

    /// A junction whose target is alive is a **live mount** as far as we
    /// can tell, and must survive untouched — removing it would tear down
    /// a mount another host is serving.
    #[test]
    fn live_reparse_point_is_left_alone() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("live-target");
        let link = tmp.path().join("live-link");
        std::fs::create_dir_all(&target).expect("create live target");
        let status = std::process::Command::new("cmd")
            .arg("/c")
            .arg("mklink")
            .arg("/J")
            .arg(&link)
            .arg(&target)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("run mklink");
        assert!(status.success(), "mklink /J failed: {status:?}");

        remove_dangling_mount_point_link(&link)
            .expect("a traversable reparse point is not an error");
        assert!(
            std::fs::symlink_metadata(&link).is_ok(),
            "a LIVE reparse point was deleted; that would unmount a filesystem \
             another agentharborfs-winfsp-host is currently serving"
        );
    }

    /// Removing the junction must never touch what it pointed at.  (In
    /// the real case the target is a dead volume device, but a
    /// `remove_dir_all`-style implementation would be catastrophic on a
    /// junction that still resolves to real data.)
    #[test]
    fn clearing_a_junction_does_not_delete_its_target() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("payload");
        let link = tmp.path().join("mnt");
        std::fs::create_dir_all(&target).expect("create target");
        std::fs::write(target.join("keep.txt"), b"precious").expect("seed target");
        let status = std::process::Command::new("cmd")
            .arg("/c")
            .arg("mklink")
            .arg("/J")
            .arg(&link)
            .arg(&target)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("run mklink");
        assert!(status.success(), "mklink /J failed: {status:?}");

        // `remove_dir` on a junction unlinks the junction only.
        std::fs::remove_dir(&link).expect("remove junction");
        assert!(
            target.join("keep.txt").exists(),
            "unlinking a junction deleted its target's contents"
        );
    }

    /// An ordinary empty leftover directory keeps its existing handling
    /// (removed so WinFsp can claim the leaf), and a non-empty one still
    /// refuses loudly.  Pinned so the new reparse-point branch cannot
    /// swallow either case.
    #[test]
    fn plain_directories_keep_their_existing_handling() {
        let tmp = tempfile::tempdir().expect("tempdir");

        let empty = tmp.path().join("empty-leftover");
        std::fs::create_dir_all(&empty).expect("create empty leftover");
        prepare_mount_point(&empty).expect("empty leftover must be reclaimed");
        assert!(!empty.exists(), "empty leftover mount dir was not removed");

        let occupied = tmp.path().join("occupied");
        std::fs::create_dir_all(&occupied).expect("create occupied");
        std::fs::write(occupied.join("data.txt"), b"x").expect("seed occupied");
        let err = prepare_mount_point(&occupied)
            .expect_err("a non-empty mount point must still be refused");
        assert!(
            err.to_string().contains("not empty"),
            "unexpected error for a non-empty mount point: {err}"
        );
        assert!(
            occupied.join("data.txt").exists(),
            "refusing a non-empty mount point must not delete anything"
        );
    }
}

/// Regression tests for the two command-line / path-spelling defects the
/// T4 acceptance test surfaced (2026-09-16). Both were silent: one
/// resolved correctly by accident, the other produced an error message
/// naming a path nobody had passed.
#[cfg(all(test, target_os = "windows"))]
mod mount_point_spelling_tests {
    use super::{control_path_for_mount, quote_cmdline_arg};
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    /// A bare drive letter must yield an ABSOLUTE control path.
    ///
    /// `Path::new("Z:").join(".agentharborfs")` is `Z:.agentharborfs`,
    /// which is drive-relative: it resolves against the process's
    /// per-drive current directory on Z:. That happens to be `Z:\` in a
    /// process that never `cd`'d there, which is why the bug survived —
    /// it only bites once a caller derives further paths from the result.
    #[test]
    fn bare_drive_letter_mount_yields_an_absolute_control_path() {
        let got = control_path_for_mount(Path::new("Z:"));
        assert_eq!(got, PathBuf::from(r"Z:\.agentharborfs\control"));
        // The property that actually matters, stated directly:
        assert!(
            got.has_root(),
            "control path {} is drive-relative; anything derived from it \
             will resolve against the per-drive CWD",
            got.display()
        );
    }

    /// `Z:\` and `Z:/` must agree with `Z:` — `mount_arg_is_drive_letter`
    /// in `agentharborfs-winfsp-host` accepts all three.
    #[test]
    fn drive_letter_spellings_agree() {
        let canonical = control_path_for_mount(Path::new("Z:"));
        assert_eq!(control_path_for_mount(Path::new(r"Z:\")), canonical);
    }

    /// A directory mount point (the production default) is unaffected.
    #[test]
    fn directory_mount_point_is_not_rewritten() {
        let got = control_path_for_mount(Path::new(
            r"C:\Users\u\AppData\Local\AgentHarbor\agentharborfs",
        ));
        assert_eq!(
            got,
            PathBuf::from(
                r"C:\Users\u\AppData\Local\AgentHarbor\agentharborfs\.agentharborfs\control"
            )
        );
    }

    /// The defect that broke the T4 run: a trailing backslash inside a
    /// naively quoted argument escapes the closing quote, so the argument
    /// swallows the rest of the command line.
    ///
    /// Per `CommandLineToArgvW`, the run of backslashes abutting the
    /// closing quote must be doubled.
    #[test]
    fn trailing_backslash_is_doubled_so_it_cannot_escape_the_closing_quote() {
        assert_eq!(
            quote_cmdline_arg(OsStr::new(r"Z:\")),
            OsStr::new(r#""Z:\\""#)
        );
        assert_eq!(
            quote_cmdline_arg(OsStr::new(r"C:\mnt\")),
            OsStr::new(r#""C:\mnt\\""#)
        );
    }

    /// Interior backslashes are literal and must NOT be doubled — doing
    /// so would corrupt every Windows path we pass.
    #[test]
    fn interior_backslashes_are_left_alone() {
        assert_eq!(
            quote_cmdline_arg(OsStr::new(r"D:\ah\dev\agent-harbor")),
            OsStr::new(r#""D:\ah\dev\agent-harbor""#)
        );
    }

    /// Spaces are the reason the arguments are quoted at all.
    #[test]
    fn spaces_survive_quoting() {
        assert_eq!(
            quote_cmdline_arg(OsStr::new(r"C:\Program Files\x")),
            OsStr::new(r#""C:\Program Files\x""#)
        );
    }

    /// Embedded quotes are escaped too. Windows forbids `"` in file
    /// names, but this helper must not depend on that.
    #[test]
    fn embedded_quote_is_escaped() {
        assert_eq!(
            quote_cmdline_arg(OsStr::new(r#"a"b"#)),
            OsStr::new(r#""a\"b""#)
        );
        // Backslashes before an embedded quote are doubled, then the
        // quote gets its own escape.
        assert_eq!(
            quote_cmdline_arg(OsStr::new(r#"a\"b"#)),
            OsStr::new(r#""a\\\"b""#)
        );
    }

    /// An empty argument must still round-trip as one (empty) argument.
    #[test]
    fn empty_argument_stays_one_argument() {
        assert_eq!(quote_cmdline_arg(OsStr::new("")), OsStr::new(r#""""#));
    }
}
