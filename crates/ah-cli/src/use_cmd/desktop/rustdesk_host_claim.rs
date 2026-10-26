// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The machine-wide RustDesk host claim — the *atomic* half of "one live
//! RustDesk host per machine".
//!
//! # What is actually contended
//!
//! Upstream RustDesk's host IPC endpoint is a fixed, process-wide path
//! (`/tmp/RustDesk/ipc`, `hbb_common/src/config.rs:724`/`:743`/`:746` at tag
//! `1.4.6`) that no per-session config root reaches. Measured on a Linux guest
//! on 2026-09-21 (see [`rustdesk_provider`](super::rustdesk_provider), finding
//! 6), a second `--server` does not merely fail: it sends the incumbent
//! `Data::Close` and *then* exits `255`, so both hosts die and the first
//! session silently loses its remote view.
//!
//! The contended resource is therefore **the machine**, not any one session.
//! `session_remote_view::start_surface` used to model that with a *check* —
//! "does some other session's registry entry look live?" — and a check is not
//! a claim: the entry that would have made a second caller refuse is not
//! written until after the host has been spawned and has survived its settle
//! window, hundreds of milliseconds later. Two `ah` processes that both looked
//! in that window both passed, both spawned, and the destructive upstream path
//! ran anyway. This module closes that window by making the *claim* — not the
//! check — the thing that happens first, and making it atomic.
//!
//! # The mechanism
//!
//! One file, [`CLAIM_FILE_NAME`], next to the surface registry entries. It is
//! created by linking a fully-written temporary file into place
//! (`link(2)` fails with `EEXIST` if the destination exists and never follows a
//! symlink), so the claim is *atomic in both existence and content*: a process
//! killed mid-start can leave no truncated, unparseable claim behind. A short
//! `flock(2)`-held reclaim lock serialises the read-decide-replace sequence
//! that stale-claim recovery needs; it is file-descriptor scoped, so it is
//! released by the kernel even when the holder is `SIGKILL`ed, and it is held
//! only for the microseconds that decision takes.
//!
//! # Why the claim is not the source of truth
//!
//! Ownership still lives in the surface registry. The `ah` process that makes
//! a claim is a CLI that exits seconds later, so a rule of "the claim is valid
//! while its maker runs" would release the machine the moment `ah` returned.
//! A claim is live when:
//!
//! - its session has a **live** surface entry (the steady state — the detached
//!   host outlives everyone), or
//! - its session's entry exists but cannot be parsed (we cannot prove the host
//!   is gone, and refusing to start is the safe direction — see
//!   [`remote_view_registry::surface_liveness`]), or
//! - its session has **no** entry at all *and* the `ah` process named on the
//!   claim is still running (`(pid, start_time)`, so a recycled PID cannot
//!   impersonate it). That is exactly the in-flight window between the claim
//!   and the registration, and nothing else.
//!
//! Every other shape is stale and is reclaimed in place:
//!
//! - the starter was `SIGKILL`ed before it registered anything → no entry, no
//!   process → stale;
//! - the host died and the session's entry went stale → entry present, not
//!   live → stale (this is why a long-lived `ah` — the MCP server — cannot
//!   wedge the machine by holding a claim for a host that has since crashed).
//!
//! # The one shape this cannot see
//!
//! A starter `SIGKILL`ed *after* it spawned the host but *before* it
//! registered the surface is, to every rule above, the first of those two
//! shapes — no entry, no process — while the `setsid`-detached host it did
//! start is still running. The claim is reclaimed, the next start spawns a
//! second host, and upstream's destructive path runs.
//! [`reap_orphaned_surfaces`](super::session_remote_view::reap_orphaned_surfaces)
//! cannot see that orphan either, because the entry that would have named its
//! PIDs was never written. Nothing here claims otherwise. Closing it needs
//! evidence of the spawn that outlives the starter without depending on it —
//! the claim carrying the host's PIDs from before the settle window rather
//! than only after it, or probing upstream's `/tmp/RustDesk/ipc` for a live
//! peer — and neither is done here.
//!
//! # Release
//!
//! [`release_if_owned`] is called from [`remote_view_registry::teardown`], the
//! single funnel every teardown path already goes through — the explicit
//! `stop` verb, `session kill`, the lifecycle host's exit, the Linux
//! `Drop`, and `reap_orphaned_surfaces`. Putting the release there rather than
//! at each call site is what makes "the claim never outlives the surface" a
//! property of the code rather than of a list someone has to keep complete.
//! In-flight failures are covered by [`ClaimGuard`], whose `Drop` releases
//! unless [`ClaimGuard::keep`] was called — so every `?` between the claim and
//! the registration releases the machine.
//!
//! # Scope
//!
//! The claim lives in [`remote_view_registry::registry_dir`], which is the
//! machine-wide `…/ah-desktop-remote-views` in production and a private
//! directory when `AH_DESKTOP_REMOTE_VIEW_REGISTRY_DIR` redirects it. That is
//! deliberate: the claim's scope must be *exactly* the registry's scope,
//! because the registry is what the claim's liveness rule consults. Two `ah`
//! processes that share a registry share a claim, which in production means
//! the machine — the same machine whose one `/tmp/RustDesk/ipc` is the reason
//! this module exists.
//!
//! Nothing here applies to `wayvnc`: it has no singleton IPC socket, so
//! [`start_surface`](super::session_remote_view::start_surface) only claims
//! for `RemoteViewProvider::Rustdesk`.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

use super::remote_view_registry::{self, SurfaceLiveness};

/// The machine-wide claim file, held by at most one session at a time.
pub(crate) const CLAIM_FILE_NAME: &str = "rustdesk-host.claim";

/// The lock serialising claim reclamation. Held for the duration of one
/// read-decide-replace, never across a spawn.
const CLAIM_LOCK_FILE_NAME: &str = "rustdesk-host.claim.lock";

/// The persisted claim: who holds the machine's single RustDesk host slot, and
/// which `ah` process asserted it.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HostClaim {
    /// The desktop session whose surface owns the machine's RustDesk host.
    pub session_id: String,
    /// The `ah` process that made the claim. Only consulted while the claim is
    /// in flight — see the module docs.
    pub owner_pid: u32,
    /// `owner_pid`'s start time, so a recycled PID cannot keep a dead claim
    /// looking in-flight.
    pub owner_pid_start_time: u64,
}

/// A held claim. Dropping it releases the machine unless [`Self::keep`] was
/// called, so every early return between the claim and the surface
/// registration gives the machine back.
#[derive(Debug)]
#[must_use = "dropping the guard releases the machine-wide RustDesk claim"]
pub(crate) struct ClaimGuard {
    session_id: String,
    armed: bool,
}

impl ClaimGuard {
    /// Keep the claim on disk past this process's exit. Called once the
    /// session's surface entry is registered, which is the moment the registry
    /// — not this process — starts vouching for the claim.
    pub(crate) fn keep(mut self) {
        self.armed = false;
    }
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        if self.armed {
            release_if_owned(&self.session_id);
        }
    }
}

/// Take the machine-wide RustDesk claim for `session_id`.
///
/// Atomic against any number of concurrent `ah` processes: exactly one
/// caller's `link(2)` succeeds, and the rest are refused with an error naming
/// the session that holds the machine. A *stale* claim (see the module docs)
/// is reclaimed rather than refused, so a `SIGKILL`ed starter cannot wedge the
/// feature.
pub(crate) fn acquire(session_id: &str) -> Result<ClaimGuard> {
    let dir = remote_view_registry::registry_dir();
    remote_view_registry::ensure_registry_dir(&dir)?;
    let claim_path = dir.join(CLAIM_FILE_NAME);
    let _lock = lock_reclaim(&dir)?;

    match read_claim(&claim_path) {
        ClaimFile::Unreadable => {
            // Fail closed. The atomic `link(2)` create means a claim can never
            // be *partially* written, so an unparseable one is corruption or
            // tampering, not a crash — and a claim we cannot read may well
            // name a session whose host is live. Refusing is the only outcome
            // that cannot destroy someone's remote view; the message carries
            // the remedy so this is recoverable by hand rather than fatal.
            bail!(
                "the machine-wide RustDesk host claim at {} cannot be read, so it is not possible \
                 to tell whether another desktop session's host is live. Refusing to start a \
                 second RustDesk host: upstream allows only one per machine, and starting one \
                 anyway would close the running host if there is one. Remove that file once no \
                 `rustdesk --server` is running to release the claim.",
                claim_path.display()
            );
        }
        ClaimFile::Held(existing) => {
            if existing.session_id != session_id && claim_is_live(&existing) {
                bail!(
                    "desktop session {} already holds this machine's RustDesk host, and upstream \
                     RustDesk allows only one: its IPC socket path is process-wide. Measured on \
                     Linux at RustDesk 1.4.6 — a second host does not merely fail, it sends the \
                     running one a close message and *both* exit, so starting this one would \
                     destroy session {}'s remote view too. Stop that session's remote view first.",
                    existing.session_id,
                    existing.session_id
                );
            }
            // Stale (or already ours): take it over. Removal and re-creation
            // are inside the reclaim lock, so two processes cannot both decide
            // the same claim is stale and both take it.
            std::fs::remove_file(&claim_path).with_context(|| {
                format!(
                    "failed to reclaim the stale RustDesk host claim {}",
                    claim_path.display()
                )
            })?;
        }
        ClaimFile::Absent => {}
    }

    if !create_claim_exclusively(&dir, &claim_path, &own_claim(session_id))? {
        // Unreachable while the reclaim lock holds; kept because `link(2)`'s
        // exclusivity — not the advisory lock — is what this module promises.
        bail!(
            "another process took this machine's RustDesk host claim concurrently; \
             no second host was started"
        );
    }
    Ok(ClaimGuard {
        session_id: session_id.to_string(),
        armed: true,
    })
}

/// Release the machine-wide claim if — and only if — it names `session_id`.
///
/// Called from [`remote_view_registry::teardown`], so every path that ends a
/// session's surface also gives the machine back. A claim naming some other
/// session is left alone: a teardown scoped to one session has no business
/// releasing another's hold, exactly as it has no business signalling another
/// session's PIDs.
pub(crate) fn release_if_owned(session_id: &str) {
    let dir = remote_view_registry::registry_dir();
    let claim_path = dir.join(CLAIM_FILE_NAME);
    if std::fs::symlink_metadata(&claim_path).is_err() {
        return;
    }
    let Ok(_lock) = lock_reclaim(&dir) else {
        return;
    };
    if let ClaimFile::Held(existing) = read_claim(&claim_path) {
        if existing.session_id == session_id {
            let _ = std::fs::remove_file(&claim_path);
        }
    }
}

/// The session named on the claim file, if there is a readable one.
///
/// Deliberately *not* filtered by [`claim_is_live`]: a test asserting that a
/// refused start left the incumbent's hold alone needs to see what is on disk,
/// not a re-derivation of the same liveness rule it is checking.
#[cfg(test)]
pub(crate) fn holder() -> Option<String> {
    let claim_path = remote_view_registry::registry_dir().join(CLAIM_FILE_NAME);
    match read_claim(&claim_path) {
        ClaimFile::Held(existing) => Some(existing.session_id),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Internals
// ---------------------------------------------------------------------------

enum ClaimFile {
    /// No claim file exists.
    Absent,
    /// A claim file exists but is not a readable, parseable claim.
    Unreadable,
    /// A well-formed claim.
    Held(HostClaim),
}

/// Whether a claim still holds the machine — see the module docs for why the
/// registry, not the claiming process, is the steady-state authority.
fn claim_is_live(claim: &HostClaim) -> bool {
    match remote_view_registry::surface_liveness(&claim.session_id) {
        // A live host, or an entry we cannot parse and therefore cannot prove
        // dead. Both mean "do not start a second host".
        SurfaceLiveness::Live | SurfaceLiveness::Unreadable => true,
        // The entry is there and its hosts are gone: the claim outlived its
        // surface. Reclaimable — otherwise a crashed host would wedge the
        // machine for as long as a long-lived `ah` (the MCP server) ran.
        SurfaceLiveness::Dead => false,
        // No entry at all: either the claim is in flight right now, or its
        // maker died before registering anything. The maker's liveness is
        // exactly the difference.
        SurfaceLiveness::Absent => owner_process_alive(claim),
    }
}

/// Whether the `ah` process named on a claim is still running, matched on
/// `(pid, start_time)` so a recycled PID is not mistaken for it.
///
/// An error reading the process table is treated as "still running": this
/// answer gates *starting a second host*, and on doubt the safe direction is
/// to refuse.
fn owner_process_alive(claim: &HostClaim) -> bool {
    if claim.owner_pid <= 1 {
        return false;
    }
    match ah_automation_sessions::read_process_info(claim.owner_pid) {
        Ok(Some(info)) => info.start_time == claim.owner_pid_start_time,
        Ok(None) => false,
        Err(_) => true,
    }
}

/// The claim this process would write for `session_id`.
///
/// A start time of `0` is the "this platform cannot tell us" fallback (only
/// reachable where `read_process_info` is unimplemented). It degrades the
/// in-flight window to the registry-only rule rather than failing the start,
/// which is the right trade: the registry rule is the one that matters for
/// every steady state.
fn own_claim(session_id: &str) -> HostClaim {
    let owner_pid = std::process::id();
    let owner_pid_start_time = ah_automation_sessions::read_process_info(owner_pid)
        .ok()
        .flatten()
        .map(|info| info.start_time)
        .unwrap_or(0);
    HostClaim {
        session_id: session_id.to_string(),
        owner_pid,
        owner_pid_start_time,
    }
}

fn read_claim(path: &Path) -> ClaimFile {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return ClaimFile::Absent;
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        // Something is at the claim path that we refuse to read through. That
        // is not "no claim"; it is a claim we cannot evaluate.
        return ClaimFile::Unreadable;
    }
    match std::fs::read_to_string(path) {
        Ok(contents) => match serde_json::from_str::<HostClaim>(&contents) {
            Ok(claim) if !claim.session_id.is_empty() => ClaimFile::Held(claim),
            _ => ClaimFile::Unreadable,
        },
        Err(_) => ClaimFile::Unreadable,
    }
}

/// Create the claim file with its full contents, atomically, failing rather
/// than overwriting when one already exists.
///
/// `link(2)` is what makes this atomic in *content* as well as existence: the
/// temporary file is written and flushed first, and the link either publishes
/// all of it or nothing. An `O_EXCL` create followed by a write would leave a
/// zero-byte claim behind if the process died between the two — and a claim
/// that cannot be parsed is, by design, refused rather than reclaimed.
fn create_claim_exclusively(dir: &Path, path: &Path, claim: &HostClaim) -> Result<bool> {
    let contents =
        serde_json::to_string_pretty(claim).context("failed to serialize the RustDesk claim")?;
    let mut temp = NamedTempFile::new_in(dir)
        .context("failed to create a temp file for the RustDesk host claim")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file().set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(contents.as_bytes())?;
    temp.flush()?;
    match std::fs::hard_link(temp.path(), path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err).with_context(|| {
            format!(
                "failed to publish the RustDesk host claim {}",
                path.display()
            )
        }),
    }
}

/// The advisory lock serialising claim reclamation.
///
/// `flock(2)` and not a lock *file*, because the holder may be killed: the
/// kernel drops a file-descriptor lock when the descriptor closes, so a
/// `SIGKILL` in the critical section cannot wedge the next caller. The lock
/// never spans a process spawn — only the read-decide-replace — so blocking on
/// it cannot stall behind a host startup.
struct ReclaimLock {
    #[cfg_attr(not(unix), allow(dead_code))]
    file: std::fs::File,
}

impl Drop for ReclaimLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            // SAFETY: unlocking a descriptor this value owns.
            unsafe {
                libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

fn lock_reclaim(dir: &Path) -> Result<ReclaimLock> {
    let path = dir.join(CLAIM_LOCK_FILE_NAME);
    if let Ok(metadata) = std::fs::symlink_metadata(&path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            bail!(
                "the RustDesk claim lock path must be a regular file: {}",
                path.display()
            );
        }
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("failed to open the RustDesk claim lock {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        use std::os::unix::io::AsRawFd;
        // SAFETY: flock on a descriptor this function owns.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("failed to lock the RustDesk claim {}", path.display()));
        }
    }
    Ok(ReclaimLock { file })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Write a claim directly, standing in for one left behind by another
    /// `ah` process. `owner_pid_start_time` is what decides whether that
    /// process still counts as running, so a test picks it to model either an
    /// in-flight starter or one that is gone.
    pub(crate) fn plant_claim(session_id: &str, owner_pid: u32, owner_pid_start_time: u64) {
        let dir = remote_view_registry::registry_dir();
        remote_view_registry::ensure_registry_dir(&dir).expect("registry dir");
        let path = dir.join(CLAIM_FILE_NAME);
        let _ = std::fs::remove_file(&path);
        let planted = HostClaim {
            session_id: session_id.to_string(),
            owner_pid,
            owner_pid_start_time,
        };
        assert!(
            create_claim_exclusively(&dir, &path, &planted).expect("plant the claim"),
            "the claim path was already taken"
        );
    }

    /// A start time no live process can have, so the claim's maker always
    /// reads as gone.
    pub(crate) const A_DEAD_STARTER: u64 = u64::MAX;

    use super::super::remote_view_registry::tests::RegistryDirGuard;

    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn the_claim_is_exclusive_and_names_its_holder() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();

        let first = acquire("claim-a").expect("the first claim");
        let err = acquire("claim-b").expect_err("a second concurrent claim must be refused");
        assert!(
            err.to_string().contains("claim-a"),
            "the refusal must name the holder: {err}"
        );

        // Releasing it hands the machine to the next caller.
        first.keep();
        release_if_owned("claim-a");
        let second = acquire("claim-b").expect("the claim after a release");
        assert_eq!(holder().as_deref(), Some("claim-b"));
        second.keep();
    }

    /// A teardown scoped to one session must not release another session's
    /// hold on the machine — the claim's analogue of "a stop signals only its
    /// own PIDs".
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn releasing_a_session_that_does_not_hold_the_claim_is_a_no_op() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();
        acquire("claim-owner").expect("the claim").keep();

        release_if_owned("claim-someone-else");

        assert_eq!(holder().as_deref(), Some("claim-owner"));
        assert!(acquire("claim-someone-else").is_err());
    }

    /// A claim whose maker was killed before it registered anything leaves no
    /// entry and no process: the next start must take the machine over rather
    /// than be refused forever.
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn a_claim_from_a_killed_starter_is_reclaimed() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();
        plant_claim("claim-killed", std::process::id(), A_DEAD_STARTER);

        let taken = acquire("claim-next").expect("a stale claim must not wedge the machine");

        assert_eq!(holder().as_deref(), Some("claim-next"));
        taken.keep();
    }

    /// The other half of the same rule: while the maker is still running and
    /// has not registered a surface yet — the in-flight window a racing second
    /// caller lands in — the claim holds.
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn an_in_flight_claim_from_a_running_starter_holds() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();
        let own_start = ah_automation_sessions::read_process_info(std::process::id())
            .expect("own process info")
            .expect("own process info")
            .start_time;
        plant_claim("claim-in-flight", std::process::id(), own_start);

        let err = acquire("claim-racer").expect_err("an in-flight claim must hold");

        assert!(err.to_string().contains("claim-in-flight"), "{err}");
        assert_eq!(holder().as_deref(), Some("claim-in-flight"));
    }

    /// A claim that cannot be parsed is refused, not reclaimed: it may name a
    /// session whose host is live, and starting a second RustDesk host would
    /// close it.
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn an_unreadable_claim_is_refused_rather_than_stolen() {
        let _env = crate::test_env::EnvSnapshot::take();
        let guard = RegistryDirGuard::new();
        std::fs::write(guard.path().join(CLAIM_FILE_NAME), "{ not json").unwrap();

        let err = acquire("claim-after-corruption").expect_err("a corrupt claim must fail closed");

        assert!(err.to_string().contains("cannot be read"), "{err}");
        assert!(holder().is_none());
        // Recoverable by hand, as the message says.
        std::fs::remove_file(guard.path().join(CLAIM_FILE_NAME)).unwrap();
        acquire("claim-after-corruption").expect("the claim after the remedy").keep();
    }
}
