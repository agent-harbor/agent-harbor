// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure path-resolution + discovery for the reusable test/dev FSKit mount points.
//!
//! The `livefsd` registry is keyed by the `mountedOn` _path_
//! (see `specs/Public/AgentHarborFS/FsKit-Resource-Management.md` §3.2). A phantom
//! registration (F1/F3) left at a **fixed** path blocks any future mount there —
//! `fskitd` fails the remount with `NSCocoaErrorDomain Code=516` ("LiveFS 516").
//! The reusable test/dev mounts historically lived at fixed paths
//! (`fskit_mount`, `fskit_bump_mount`), so they were the usual victims.
//!
//! Resolving each provisioning to a **unique per-mount path** eliminates that
//! collision class: a phantom left at a prior path can never sit on the path a
//! fresh mount is allocated. Production `FSKitMode` mounts already use unique
//! per-mount tempdir paths, so this only closes the gap for the reusable fixed
//! test/dev mount points.
//!
//! Because the path is no longer fixed, consumers (tests + tooling) discover the
//! **current** dynamic mount through a small "current mount pointer" file rather
//! than a hard-coded path. A stale (target gone) or missing pointer falls back to
//! the legacy fixed path, preserving backward compatibility for pre-M6 consumers.
//!
//! Everything in this module is pure and deterministically testable without a
//! live FSKit mount: path allocation is a total function, and discovery takes an
//! injectable existence predicate.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Process-global counter guaranteeing distinct discriminators within a run even
/// when two allocations land in the same nanosecond.
static ALLOC_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Compute the unique mount path for a given `base` directory and `discriminator`.
///
/// This is a total, side-effect-free function: distinct `discriminator`s always
/// map to distinct paths under the same `base`. It is the deterministic core the
/// collision-avoidance proof rests on.
pub fn mount_path_for(base: &Path, discriminator: &str) -> PathBuf {
    base.join(format!("mount-{discriminator}"))
}

/// Produce a discriminator that is unique for the lifetime of the process.
///
/// Combines the wall clock (nanoseconds since the epoch), the process id, and a
/// monotonic counter so that concurrent or same-instant calls never coincide.
pub fn unique_discriminator() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = ALLOC_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    format!("{nanos:x}-{pid:x}-{seq:x}")
}

/// Allocate a fresh, unique per-mount path under `base`.
///
/// Each call yields a distinct path; the returned path is *not* created on disk —
/// the caller mounts onto it and then records it via [`write_pointer`].
pub fn allocate_unique_mount_path(base: &Path) -> PathBuf {
    mount_path_for(base, &unique_discriminator())
}

/// Write the "current mount pointer" file, recording `mount_path` as the mount a
/// consumer should resolve to.
///
/// Written atomically (temp file + rename) so a concurrent reader never observes
/// a torn pointer.
pub fn write_pointer(pointer_path: &Path, mount_path: &Path) -> io::Result<()> {
    if let Some(parent) = pointer_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = pointer_path.with_extension("tmp");
    std::fs::write(&tmp, format!("{}\n", mount_path.display()))?;
    std::fs::rename(&tmp, pointer_path)
}

/// Read the "current mount pointer" file.
///
/// Returns `Ok(None)` when the pointer is absent or empty; `Ok(Some(path))` with
/// the recorded mount path otherwise. Callers decide whether that path is still
/// live (see [`resolve_current_mount_point`]).
pub fn read_pointer(pointer_path: &Path) -> io::Result<Option<PathBuf>> {
    match std::fs::read_to_string(pointer_path) {
        Ok(contents) => {
            let line = contents.lines().next().unwrap_or("").trim();
            if line.is_empty() {
                Ok(None)
            } else {
                Ok(Some(PathBuf::from(line)))
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Resolve the current dynamic mount path for tooling.
///
/// Resolution order:
/// 1. The pointer target, if the pointer exists and its target passes `exists`
///    (this is the fresh, unique path written by the most recent provisioning).
/// 2. The `legacy_fallback` fixed path, if provided and it passes `exists`
///    (backward compatibility for pre-M6 consumers / mounts).
/// 3. `None`, when the pointer is missing/stale and no legacy mount is present.
///
/// `exists` is injected so the resolver is deterministically testable without a
/// live mount; production passes `|p| p.is_dir()`.
pub fn resolve_current_mount_point(
    pointer_path: &Path,
    legacy_fallback: Option<&Path>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Ok(Some(target)) = read_pointer(pointer_path) {
        if exists(&target) {
            return Some(target);
        }
    }
    if let Some(legacy) = legacy_fallback {
        if exists(legacy) {
            return Some(legacy.to_path_buf());
        }
    }
    None
}

/// Upper bound on a single `stat(2)`-class probe of an FSKit mount root.
///
/// `Path::is_dir()` on a mount served by a wedged AgentHarborFS FSKit extension never
/// returns *and cannot be interrupted*: SIGKILL does not reap a thread parked
/// inside an FSKit vnode operation, so the whole process becomes unkillable.
/// This is the same hazard `FSKitControlClient::send_request` already bounds for
/// the `setxattr`/`getxattr` control exchange (f7f6701a7, "bound the FSKit
/// control RPC with a watchdog timeout", citing a 21-hour hang nextest could not
/// clear); the stats that *precede* that exchange during mount discovery were
/// left unbounded and reproduce the same hang.
///
/// A live extension answers a root `stat` in microseconds, so this bound only has
/// to absorb host saturation, not slow work. Override with
/// `AH_FSKIT_MOUNT_PROBE_TIMEOUT_MS` (milliseconds).
pub fn mount_probe_timeout() -> std::time::Duration {
    std::env::var("AH_FSKIT_MOUNT_PROBE_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(std::time::Duration::from_millis)
        .unwrap_or_else(|| std::time::Duration::from_secs(10))
}

/// Run `probe` on a watchdog thread and wait at most `timeout` for its answer.
///
/// On timeout the worker is intentionally left detached: a thread stuck in an
/// FSKit vnop cannot be reclaimed from user space, but it holds no lock the
/// caller needs, and the caller still gets a description of what wedged. Split
/// out from [`is_mount_dir_bounded`] so the timeout contract is unit-testable
/// without an actually-wedged mount.
fn bounded_probe<T, F>(what: &str, timeout: std::time::Duration, probe: F) -> Result<T, String>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel::<T>();
    std::thread::Builder::new()
        .name("fskit-mount-probe".to_string())
        .spawn(move || {
            let _ = tx.send(probe());
        })
        .map_err(|e| format!("failed to spawn probe thread for {what}: {e}"))?;

    match rx.recv_timeout(timeout) {
        Ok(value) => Ok(value),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "{what} did not complete within {}s; the AgentHarborFS FSKit extension is \
             likely wedged. Recover with `ah system recover-agentharborfs-wedge` (or \
             `kill -9` each AgentHarborFSKitExtension pid). Adjust the bound via \
             AH_FSKIT_MOUNT_PROBE_TIMEOUT_MS.",
            timeout.as_secs()
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(format!(
            "probe worker for {what} terminated before answering"
        )),
    }
}

/// Wedge-safe replacement for `Path::is_dir()` on a *candidate FSKit mount root*.
///
/// `Ok(true)` / `Ok(false)` mean the `stat` completed and answered. `Err(reason)`
/// means it did not complete within [`mount_probe_timeout`]; callers MUST treat
/// that as "unusable mount" and surface the reason, never silently as "not a
/// directory", so a wedge is reported rather than quietly reclassified.
pub fn is_mount_dir_bounded(path: &Path) -> Result<bool, String> {
    let probe_path = path.to_path_buf();
    bounded_probe(
        &format!("stat of FSKit mount root {}", path.display()),
        mount_probe_timeout(),
        move || probe_path.is_dir(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression guard for the `test_report_matrix_capabilities` 480s hang: a
    /// probe that never answers must surface as a bounded error rather than block
    /// the caller. Models a `stat` into a wedged AgentHarborFS FSKit extension, where
    /// the thread cannot even be killed.
    #[test]
    fn bounded_probe_reports_timeout_instead_of_hanging() {
        let start = std::time::Instant::now();
        let result: Result<(), String> = bounded_probe(
            "wedged probe",
            std::time::Duration::from_millis(150),
            || std::thread::sleep(std::time::Duration::from_secs(3600)),
        );
        let elapsed = start.elapsed();

        let reason = result.expect_err("a probe that never answers must not return Ok");
        assert!(
            reason.contains("did not complete within"),
            "the error must explain the timeout, got: {reason}"
        );
        assert!(
            reason.contains("wedged"),
            "the error must point at the likely cause, got: {reason}"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(30),
            "the caller must be released promptly (took {elapsed:?}); an unbounded \
             stat is what produced the unkillable 480s hang"
        );
    }

    /// The bounded probe must still answer correctly for a healthy path — the
    /// timeout must not come at the cost of accuracy.
    #[test]
    fn bounded_probe_answers_for_a_live_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            is_mount_dir_bounded(dir.path()),
            Ok(true),
            "an existing directory must answer true"
        );
        assert_eq!(
            is_mount_dir_bounded(&dir.path().join("definitely-absent")),
            Ok(false),
            "a missing path must answer false, NOT an error"
        );
    }

    use std::collections::HashSet;

    /// Minimal model of the `livefsd` registry, keyed by `mountedOn` path.
    ///
    /// Registering a path that is already present reproduces the LiveFS 516
    /// ("file exists") collision a phantom causes for a fixed-path remount.
    #[derive(Default)]
    struct PhantomRegistry {
        registered: HashSet<PathBuf>,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct PhantomCollision;

    impl PhantomRegistry {
        fn register(&mut self, mounted_on: &Path) -> Result<(), PhantomCollision> {
            if self.registered.contains(mounted_on) {
                return Err(PhantomCollision); // LiveFS 516
            }
            self.registered.insert(mounted_on.to_path_buf());
            Ok(())
        }
    }

    #[test]
    fn mount_path_for_is_deterministic_and_distinct() {
        let base = Path::new("/cache/agent-harbor/fskit_mounts");
        assert_eq!(
            mount_path_for(base, "abc"),
            base.join("mount-abc"),
            "path allocation must be a pure function of base + discriminator"
        );
        assert_ne!(
            mount_path_for(base, "abc"),
            mount_path_for(base, "def"),
            "distinct discriminators must yield distinct paths"
        );
    }

    #[test]
    fn unique_discriminator_never_repeats_within_process() {
        let n = 1000;
        let set: HashSet<String> = (0..n).map(|_| unique_discriminator()).collect();
        assert_eq!(set.len(), n, "every discriminator in a run must be unique");
    }

    /// A phantom registration left at a PRIOR unique path does not block a fresh
    /// mount at a NEW unique path — proving the fixed-path collision class is
    /// eliminated at the path-allocation level, deterministically and without a
    /// live FSKit mount.
    #[test]
    fn e2e_fskit_unique_paths_avoid_phantom_collision() {
        let base = Path::new("/cache/agent-harbor/fskit_mounts");
        let mut registry = PhantomRegistry::default();

        // Prior provisioning mounts at a unique path and registers it...
        let prior = mount_path_for(base, "run-0001");
        registry.register(&prior).expect("prior mount registers cleanly");
        // ...then an unclean teardown leaks the registration: the `mountedOn`
        // entry is NEVER removed, so `prior` is now a phantom.

        // A fresh provisioning allocates a NEW unique path.
        let fresh = mount_path_for(base, "run-0002");
        assert_ne!(
            prior, fresh,
            "unique allocation must not hand out the prior (now-phantom) path"
        );

        // The fresh mount registers cleanly: the phantom at `prior` cannot
        // collide, because the fresh mount is on a different path.
        registry
            .register(&fresh)
            .expect("a fresh unique path never collides with a prior phantom");

        // Contrast: the OLD fixed-path scheme reproduces LiveFS 516. Two mounts
        // in a row at the same fixed path collide once the first leaks a phantom.
        let fixed = base.join("fskit_mount");
        registry.register(&fixed).expect("first fixed-path mount registers");
        assert_eq!(
            registry.register(&fixed),
            Err(PhantomCollision),
            "reusing the fixed path after a leaked phantom is exactly the \
             LiveFS 516 collision that unique paths eliminate"
        );

        // Full generality: many sequential provisionings, each leaking a phantom,
        // never collide because each gets a distinct path.
        let mut clean = PhantomRegistry::default();
        for i in 0..64 {
            let p = allocate_unique_mount_path(base);
            clean
                .register(&p)
                .unwrap_or_else(|_| panic!("provisioning {i} must not collide"));
        }
    }

    /// The discovery mechanism resolves the current dynamic mount path for
    /// tooling: write a pointer, resolve it, get the current path; a stale or
    /// missing pointer is handled (falls through to the legacy path or `None`).
    #[test]
    fn test_fskit_mount_point_discovery_resolves_current() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pointer = tmp.path().join("fskit_mount.current");
        let base = tmp.path().join("fskit_mounts");
        let legacy = tmp.path().join("fskit_mount");
        let live = |p: &Path| p.is_dir();

        // No pointer, no legacy mount → nothing to resolve.
        assert_eq!(
            resolve_current_mount_point(&pointer, Some(&legacy), live),
            None,
            "missing pointer with no legacy mount resolves to None"
        );

        // Provision: allocate a unique path, create it, record the pointer.
        let current = allocate_unique_mount_path(&base);
        std::fs::create_dir_all(&current).unwrap();
        write_pointer(&pointer, &current).unwrap();
        assert_eq!(
            read_pointer(&pointer).unwrap().as_deref(),
            Some(current.as_path()),
            "the pointer round-trips the recorded path"
        );

        // Discovery resolves the CURRENT dynamic path.
        assert_eq!(
            resolve_current_mount_point(&pointer, Some(&legacy), live),
            Some(current.clone()),
            "discovery resolves the current dynamic mount"
        );

        // A second provisioning updates the pointer; discovery follows it.
        let current2 = allocate_unique_mount_path(&base);
        std::fs::create_dir_all(&current2).unwrap();
        write_pointer(&pointer, &current2).unwrap();
        assert_ne!(current, current2);
        assert_eq!(
            resolve_current_mount_point(&pointer, Some(&legacy), live),
            Some(current2.clone()),
            "discovery tracks the latest provisioning, not a stale one"
        );

        // Stale pointer (target removed) with no legacy mount → None.
        std::fs::remove_dir_all(&current2).unwrap();
        assert_eq!(
            resolve_current_mount_point(&pointer, None, live),
            None,
            "a stale pointer whose target is gone does not resolve to it"
        );

        // Stale pointer but a legacy fixed mount exists → fall back to legacy
        // (backward compatibility for pre-M6 consumers).
        std::fs::create_dir_all(&legacy).unwrap();
        assert_eq!(
            resolve_current_mount_point(&pointer, Some(&legacy), live),
            Some(legacy.clone()),
            "a stale pointer falls back to a live legacy fixed path"
        );

        // Missing pointer entirely, legacy present → legacy.
        std::fs::remove_file(&pointer).unwrap();
        assert_eq!(read_pointer(&pointer).unwrap(), None);
        assert_eq!(
            resolve_current_mount_point(&pointer, Some(&legacy), live),
            Some(legacy.clone()),
            "absent pointer falls back to the legacy fixed path"
        );
    }
}
