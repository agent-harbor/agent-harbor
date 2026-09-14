// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bounded execution for operations that touch a live AgentHarborFS mount.
//!
//! # Why this module exists
//!
//! Every path under an AgentHarborFS mount — `<mount>\.agentharborfs\control`, the
//! `branches\<id>\…` tree, even the mount directory itself — is served by a
//! user-mode filesystem host (`agentharborfs-winfsp-host.exe` behind WinFsp on
//! Windows, `agentharborfs-fuse-host` behind FUSE on Linux, the FSKit extension on
//! macOS). When that host stops answering — it was killed mid-request, it is
//! suspended, it deadlocked — the kernel filesystem driver has nobody to
//! dispatch to and **every** call against the mount blocks forever. That
//! includes calls that look completely innocuous:
//!
//! ```text
//! control_path.exists()      // NtQueryAttributesFile -> wedged FSD -> never returns
//! std::fs::read_dir(mount)   // likewise
//! File::open(control_path)   // likewise
//! DeviceIoControl(handle, …) // likewise
//! ```
//!
//! A blocked thread here is not merely slow, it is *uninterruptible*: the
//! process cannot be reaped by its own signal handlers, and on Windows a
//! thread parked in the filesystem driver keeps the process alive against
//! `TerminateProcess` until the I/O is cancelled. In `just test-rust` this
//! surfaced as ~20 `ah-cli::sandbox_workspace_agentharborfs_windows` cases all
//! dying at exactly nextest's `terminate-after` deadline (720 s) with no
//! output — four hours of a twelve-hour suite spent parked in the kernel.
//! The same class of bug was previously fixed for macOS FSKit (see
//! `agentharborfs::fskit::control_rpc_timeout`, which documents a 21-hour hang);
//! this module is the cross-platform generalisation of that fix.
//!
//! # What it provides
//!
//! [`run_bounded`] runs a closure on a detached watchdog thread and waits for
//! it with a deadline. On expiry the caller gets a [`MountProbeTimeout`] that
//! **names the resource it gave up on**, so a wedged mount produces
//!
//! ```text
//! AgentHarborFS mount operation `probe control file` did not complete within 15s
//! (resource: C:\Users\me\AppData\Local\AgentHarbor\agentharborfs\.agentharborfs\control).
//! The filesystem host serving that mount is not responding …
//! ```
//!
//! in seconds instead of an anonymous 12-minute timeout.
//!
//! The worker thread is deliberately **leaked** on timeout. There is no safe
//! way to reclaim a thread parked inside a filesystem driver from user space;
//! cancelling the I/O would require the handle the worker owns. The worker
//! holds no lock the caller needs, so leaking it is strictly better than
//! blocking on it. If the mount later recovers the thread finishes and exits
//! on its own.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// Default bound for a **metadata probe** (`exists`, `read_dir`) on a mount.
///
/// These are pure metadata round-trips: against a healthy mount they complete
/// in microseconds no matter how large the filesystem or how loaded the box,
/// so a probe that has not answered in 15 s is wedged, not busy. Keeping this
/// bound tight is what turns the observed failure — a fresh `ah agent sandbox`
/// sitting silently past 100 s on `control_path.exists()` against a suspended
/// host — into a prompt, named error.
pub const DEFAULT_PATH_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Default bound for a **control RPC** (the `ioctl`/`DeviceIoControl`
/// request/response exchange against `<mount>\.agentharborfs\control`).
///
/// Deliberately looser than the metadata bound: a control request does real
/// work in the host. `branch_create` under
/// `AH_AGENTHARBORFS_MATERIALIZATION=eager` copies the workspace's lower tree, which
/// the bench harness exercises on repositories large enough to take tens of
/// seconds. 60 s matches the macOS FSKit sibling
/// (`agentharborfs::fskit::control_rpc_timeout`) and `DEFAULT_READY_TIMEOUT`, and is
/// still an order of magnitude below the 720 s nextest ceiling it replaces.
pub const DEFAULT_CONTROL_RPC_TIMEOUT: Duration = Duration::from_secs(60);

/// Environment override for [`path_probe_timeout`], in milliseconds.
pub const ENV_PATH_PROBE_TIMEOUT_MS: &str = "AH_AGENTHARBORFS_MOUNT_PROBE_TIMEOUT_MS";

/// Environment override for [`control_rpc_timeout`], in milliseconds.
pub const ENV_CONTROL_RPC_TIMEOUT_MS: &str = "AH_AGENTHARBORFS_CONTROL_RPC_TIMEOUT_MS";

/// The bound applied to metadata probes against a mount.
pub fn path_probe_timeout() -> Duration {
    timeout_from_env(ENV_PATH_PROBE_TIMEOUT_MS, DEFAULT_PATH_PROBE_TIMEOUT)
}

/// The bound applied to a control RPC against a mount.
pub fn control_rpc_timeout() -> Duration {
    timeout_from_env(ENV_CONTROL_RPC_TIMEOUT_MS, DEFAULT_CONTROL_RPC_TIMEOUT)
}

/// Read a millisecond duration from `key`, falling back to `default`.
fn timeout_from_env(key: &str, default: Duration) -> Duration {
    parse_timeout(std::env::var(key).ok().as_deref(), default)
}

/// Interpret a raw override string as a duration, falling back to `default`.
///
/// A value of `0` (and anything unparseable, including an empty string) is
/// rejected in favour of the default, so an accidental blank setting cannot
/// turn every operation into an instant failure.
///
/// Split from [`timeout_from_env`] so the policy is unit-testable without
/// mutating process environment — `set_var` is a data race against any thread
/// reading the environment, and these tests share a process with the rest of
/// the crate's suite.
fn parse_timeout(raw: Option<&str>, default: Duration) -> Duration {
    raw.and_then(|v| v.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(default)
}

/// A mount-touching operation exceeded its deadline.
///
/// Carries enough context to act on: what was attempted, which path it was
/// attempted against, and how long we waited. Callers surface this instead of
/// hanging, which is the entire point of the module.
#[derive(Debug, Clone)]
pub struct MountProbeTimeout {
    /// Human-readable description of the operation, e.g. `"probe control file"`.
    pub operation: &'static str,
    /// The mount path the operation was issued against.
    pub resource: PathBuf,
    /// How long the caller waited before giving up.
    pub waited: Duration,
}

impl std::fmt::Display for MountProbeTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "AgentHarborFS mount operation `{}` did not complete within {:?} (resource: {}). \
             The filesystem host serving that mount is not responding — it was most \
             likely killed or suspended while this process was using the mount. \
             Terminate any stale `agentharborfs-winfsp-host`/`agentharborfs-fuse-host` process \
             for that mount and retry. If the mount is merely slow, raise the bound \
             with {} (metadata probes) or {} (control RPCs).",
            self.operation,
            self.waited,
            self.resource.display(),
            ENV_PATH_PROBE_TIMEOUT_MS,
            ENV_CONTROL_RPC_TIMEOUT_MS,
        )
    }
}

impl std::error::Error for MountProbeTimeout {}

/// Run `op` on a watchdog thread and wait at most `timeout` for its result.
///
/// `operation` and `resource` are used only to build the diagnostic on
/// timeout. The closure must be `Send + 'static` because it may outlive this
/// call (see the leak rationale in the module docs).
///
/// Returns `Err(MountProbeTimeout)` if the deadline expires *or* if the
/// worker thread cannot be spawned / dies without sending — both are cases
/// where we have no answer and must not pretend otherwise.
pub fn run_bounded<T, F>(
    operation: &'static str,
    resource: &Path,
    timeout: Duration,
    op: F,
) -> Result<T, MountProbeTimeout>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let timed_out = || MountProbeTimeout {
        operation,
        resource: resource.to_path_buf(),
        waited: timeout,
    };

    let (tx, rx) = std::sync::mpsc::channel::<T>();
    // A named thread makes a wedged mount obvious in a debugger / dump.
    let spawned = std::thread::Builder::new()
        .name(format!("agentharborfs-mount-probe:{operation}"))
        .spawn(move || {
            // The receiver is gone when we timed out; dropping the value is
            // the correct behaviour, so the send error is ignored on purpose.
            let _ = tx.send(op());
        });
    if spawned.is_err() {
        // Out of threads: we cannot bound the operation, and running it
        // inline would reintroduce the unbounded wait. Fail loudly instead.
        return Err(timed_out());
    }

    match rx.recv_timeout(timeout) {
        Ok(value) => Ok(value),
        // Timeout and Disconnected are indistinguishable to the caller: in
        // both cases the operation produced no answer.
        Err(_) => Err(timed_out()),
    }
}

/// Bounded [`Path::exists`] for a path that may live on a wedged mount.
///
/// This is the single most dangerous call in the AgentHarborFS control plane: it
/// reads like a pure predicate but is a synchronous round-trip into the
/// filesystem driver. Loops that poll `exists()` against a deadline (such as
/// waiting for `<mount>\.agentharborfs\control` to appear) never even reach their
/// deadline check when the underlying host stops answering, because the
/// *first* `exists()` never returns.
pub fn path_exists_bounded(path: &Path) -> Result<bool, MountProbeTimeout> {
    path_exists_within(path, path_probe_timeout())
}

/// [`path_exists_bounded`] with an explicit bound, for callers that already
/// own a deadline (see `winfsp_host::wait_for_control_file`).
pub fn path_exists_within(path: &Path, timeout: Duration) -> Result<bool, MountProbeTimeout> {
    let owned = path.to_path_buf();
    run_bounded("probe path on mount", path, timeout, move || owned.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_run_returns_the_value_when_the_operation_completes() {
        let out = run_bounded(
            "unit",
            Path::new("/does/not/matter"),
            Duration::from_secs(30),
            || 7u32,
        )
        .expect("a fast operation must not time out");
        assert_eq!(out, 7);
    }

    /// The whole contract: a blocked operation surfaces as an error naming
    /// the resource, and does so *promptly* rather than blocking the caller.
    #[test]
    fn bounded_run_times_out_and_names_the_resource() {
        let resource = Path::new("Z:\\wedged-mount\\.agentharborfs\\control");
        let started = std::time::Instant::now();
        let err = run_bounded(
            "probe control file",
            resource,
            Duration::from_millis(150),
            || std::thread::sleep(Duration::from_secs(120)),
        )
        .expect_err("a blocked operation must time out, not block the caller");

        assert!(
            started.elapsed() < Duration::from_secs(5),
            "caller was blocked for {:?}; the watchdog did not bound the wait",
            started.elapsed()
        );
        assert_eq!(err.operation, "probe control file");
        assert_eq!(err.resource, resource);
        let rendered = err.to_string();
        assert!(
            rendered.contains("wedged-mount"),
            "diagnostic must name the resource it gave up on, got: {rendered}"
        );
        assert!(
            rendered.contains(ENV_PATH_PROBE_TIMEOUT_MS),
            "diagnostic must tell the operator how to raise the bound, got: {rendered}"
        );
    }

    #[test]
    fn path_exists_bounded_agrees_with_std_on_a_healthy_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let present = dir.path().join("present");
        std::fs::write(&present, b"x").expect("seed file");
        let absent = dir.path().join("absent");

        assert!(path_exists_bounded(&present).expect("bounded probe"));
        assert!(!path_exists_bounded(&absent).expect("bounded probe"));
    }

    /// A blank or zero override must not silently turn every mount operation
    /// into an instant failure — that would be a different, equally opaque
    /// outage.
    #[test]
    fn a_zero_or_garbage_override_falls_back_to_the_default() {
        for raw in [None, Some(""), Some("0"), Some("not-a-number"), Some("-5")] {
            assert_eq!(
                parse_timeout(raw, DEFAULT_PATH_PROBE_TIMEOUT),
                DEFAULT_PATH_PROBE_TIMEOUT,
                "override {raw:?} must be rejected"
            );
        }
        assert_eq!(
            parse_timeout(Some("2500"), DEFAULT_PATH_PROBE_TIMEOUT),
            Duration::from_millis(2500)
        );
    }

    /// A control RPC does real work in the host (eager materialization copies
    /// the lower tree); a metadata probe never does. Collapsing the two bounds
    /// would either make bench runs fail or let a wedge sit for a minute.
    #[test]
    fn the_control_rpc_bound_is_looser_than_the_metadata_bound() {
        assert!(DEFAULT_CONTROL_RPC_TIMEOUT > DEFAULT_PATH_PROBE_TIMEOUT);
        assert_ne!(ENV_CONTROL_RPC_TIMEOUT_MS, ENV_PATH_PROBE_TIMEOUT_MS);
    }
}
