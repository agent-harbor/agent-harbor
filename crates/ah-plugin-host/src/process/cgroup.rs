// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux: one cgroup v2 per child generation, created below the owner's own
//! cgroup when that cgroup is writable (delegated to the owner, or the owner
//! is privileged). The owner's cgroup must have no controllers enabled in its
//! `cgroup.subtree_control` for processes to be moved below it — exactly the
//! state of any cgroup that already holds processes (the owner), so nothing is
//! enabled or changed in the owner's own cgroup.
//!
//! References: <https://docs.kernel.org/admin-guide/cgroup-v2.html>
//! (`cgroup.procs`, `cgroup.kill` since 5.14, `cgroup.freeze` since 5.2,
//! `cgroup.events`, delegation and the "no internal process" constraint).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Set once a join was refused: this owner process cannot move children into
/// cgroups, so later launches go straight to process-tree containment instead
/// of forking twice.
static JOIN_REFUSED: AtomicBool = AtomicBool::new(false);
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// The cgroup v2 mount point.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";
/// Names tried before giving up on creating a generation's cgroup.
const NAME_ATTEMPTS: usize = 1024;

pub(super) fn disable() {
    JOIN_REFUSED.store(true, Ordering::Release);
}

/// The owner's own cgroup directory, if cgroup v2 is mounted at
/// [`CGROUP_ROOT`] and `/proc/self/cgroup` names a unified-hierarchy entry.
/// An error means `/proc/self/cgroup` could not be read (the caller decides
/// whether that is passing).
fn owner_cgroup() -> io::Result<Option<PathBuf>> {
    let root = Path::new(CGROUP_ROOT);
    if !root.join("cgroup.controllers").is_file() {
        return Ok(None);
    }
    let membership = std::fs::read_to_string("/proc/self/cgroup")?;
    let Some(relative) = membership.lines().find_map(|line| line.strip_prefix("0::")) else {
        return Ok(None);
    };
    let relative = relative.trim().trim_start_matches('/');
    if relative.split('/').any(|part| part == "..") {
        return Ok(None);
    }
    Ok(Some(root.join(relative)))
}

/// One child generation's cgroup. Dropping it removes the directory (best
/// effort; a populated cgroup cannot be removed).
#[derive(Debug)]
pub(super) struct CgroupDir {
    path: PathBuf,
}

impl CgroupDir {
    /// Create a fresh cgroup below the owner's cgroup. The caller tells a
    /// passing error (descriptors, memory) from one that means no cgroup is
    /// usable (`super::is_transient`).
    pub(super) fn create() -> io::Result<Self> {
        if JOIN_REFUSED.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cgroup joins were refused for this owner",
            ));
        }
        let base = owner_cgroup()?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "cgroup v2 is not available")
        })?;
        Self::create_in(&base)
    }

    /// Create a fresh, uniquely named directory below `base`. The PID in the
    /// name is not unique on its own: owners in different PID namespaces (or
    /// a recycled PID whose earlier owner left a cgroup behind) can share a
    /// parent cgroup, so a taken name moves on to the next sequence number
    /// instead of failing over to weaker containment.
    fn create_in(base: &Path) -> io::Result<Self> {
        for _ in 0..NAME_ATTEMPTS {
            let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("ah-plugin-host.{}.{sequence}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no free plugin cgroup name below the owner's cgroup",
        ))
    }

    /// The directory.
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// `cgroup.procs`, opened for the root's pre-`exec` self-move. Killing
    /// the cgroup is normally the reaper's job; the owner does it only when
    /// the reaper is gone ([`Self::kill`]).
    pub(super) fn join_file(&self) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(self.path.join("cgroup.procs"))
    }

    /// Whether any process is still in the cgroup (`cgroup.events`).
    pub(super) fn populated(&self) -> io::Result<bool> {
        let mut events = String::new();
        File::open(self.path.join("cgroup.events"))?.read_to_string(&mut events)?;
        Ok(events.lines().any(|line| line.trim() == "populated 1"))
    }

    /// Kill every member at once through `cgroup.kill` (kernels 5.14+), the
    /// owner's failover when the generation's reaper died: the members are
    /// exactly the plugin's tree (the root joined before it executed, and
    /// every descendant was born inside), the kernel picks them — no PID is
    /// named, so none can have been recycled — and the cgroup is this
    /// owner's own creation, never its own cgroup or an ancestor. Kernels
    /// before 5.14 have no `cgroup.kill`: the error is returned and the
    /// members are left running.
    pub(super) fn kill(&self) -> io::Result<()> {
        OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(self.path.join("cgroup.kill"))?
            .write_all(b"1")
    }

    /// [`Self::kill`], then wait (bounded) until the cgroup is empty and
    /// remove it. Returns whether it was emptied and removed. A cgroup that
    /// is already gone counts as both: a cgroup can only be removed once it is
    /// empty, and the owner's two failover paths (the observer and a kill the
    /// reaper did not acknowledge) may race to remove it.
    pub(super) fn kill_and_remove(&self, timeout: std::time::Duration) -> bool {
        let gone = || !self.path.exists();
        if gone() {
            return true;
        }
        if let Err(error) = self.kill() {
            if gone() {
                return true;
            }
            tracing::debug!(component = "ah-plugin-host", %error, "cgroup.kill failed");
            return false;
        }
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match self.populated() {
                Ok(false) => return self.remove().is_ok(),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return true,
                _ => {}
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Remove the (empty) cgroup.
    pub(super) fn remove(&self) -> io::Result<()> {
        match std::fs::remove_dir(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

impl Drop for CgroupDir {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_log::{ensure, logged};

    /// A name already taken below the parent (another PID namespace's owner
    /// with the same PID, or a leftover) is skipped, left untouched, and the
    /// generation still gets its own directory, which it removes on drop.
    /// Exercised on an ordinary directory, which `create_in` treats like any
    /// parent cgroup.
    #[test]
    fn a_taken_cgroup_name_is_skipped_not_reused_or_fatal() {
        logged(
            "a_taken_cgroup_name_is_skipped_not_reused_or_fatal",
            |log| {
                let parent = tempfile::tempdir().map_err(|e| e.to_string())?;
                let next = SEQUENCE.load(Ordering::Relaxed);
                let taken: Vec<PathBuf> = (next..next + 3)
                    .map(|n| {
                        parent.path().join(format!("ah-plugin-host.{}.{n}", std::process::id()))
                    })
                    .collect();
                for dir in &taken {
                    std::fs::create_dir(dir).map_err(|e| e.to_string())?;
                    std::fs::write(dir.join("marker"), b"someone else's")
                        .map_err(|e| e.to_string())?;
                }
                let created = CgroupDir::create_in(parent.path()).map_err(|e| e.to_string())?;
                let path = created.path().to_path_buf();
                log.line(format!("taken {taken:?}; created {}", path.display()));
                ensure!(log, path.is_dir(), "{} was not created", path.display());
                ensure!(
                    log,
                    !taken.contains(&path),
                    "reused a taken name: {}",
                    path.display()
                );
                for dir in &taken {
                    ensure!(
                        log,
                        dir.join("marker").is_file(),
                        "{} was disturbed",
                        dir.display()
                    );
                }
                drop(created);
                ensure!(log, !path.exists(), "{} survived its owner", path.display());
                // Any other failure is reported as it is, at once (not retried
                // under other names): here the parent does not exist.
                let missing = CgroupDir::create_in(&parent.path().join("absent"));
                let kind = missing.as_ref().err().map(io::Error::kind);
                log.line(format!("missing parent: {missing:?}"));
                ensure!(
                    log,
                    kind == Some(io::ErrorKind::NotFound),
                    "missing parent: {missing:?}"
                );
                Ok(())
            },
        );
    }

    /// The failover confirms a cgroup that the owner's other failover path
    /// removed while it waited (only an empty cgroup can be removed) at once,
    /// not after its timeout; a cgroup whose state cannot be read is never
    /// taken for removed; and one that cannot be removed is reported. Run on
    /// ordinary directories shaped like a cgroup (`cgroup.kill`,
    /// `cgroup.events`), which the code treats alike. (Draining to empty is
    /// asserted on real cgroups by `retirement_confirmation.rs`: an ordinary
    /// directory with files in it cannot be removed.)
    #[test]
    fn kill_and_remove_confirms_only_an_emptied_cgroup() {
        logged("kill_and_remove_confirms_only_an_emptied_cgroup", |log| {
            use std::time::{Duration, Instant};
            let parent = tempfile::tempdir().map_err(|e| e.to_string())?;
            let shaped = |name: &str, events: Option<&str>| -> Result<CgroupDir, String> {
                let path = parent.path().join(name);
                std::fs::create_dir(&path).map_err(|e| e.to_string())?;
                std::fs::write(path.join("cgroup.kill"), b"").map_err(|e| e.to_string())?;
                match events {
                    Some(events) => std::fs::write(path.join("cgroup.events"), events),
                    // Unreadable state: a directory where the file should be.
                    None => std::fs::create_dir(path.join("cgroup.events")),
                }
                .map_err(|e| e.to_string())?;
                Ok(CgroupDir { path })
            };
            // Removed by the racing failover while waited for: confirmed at
            // once, not after the timeout.
            let raced = shaped("raced", Some("populated 1\n"))?;
            let path = raced.path().to_path_buf();
            let racer = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                std::fs::remove_dir_all(path)
            });
            let started = Instant::now();
            let confirmed = raced.kill_and_remove(Duration::from_secs(20));
            let took = started.elapsed();
            let _ = racer.join();
            log.line(format!("raced: confirmed {confirmed} after {took:?}"));
            ensure!(
                log,
                confirmed && took < Duration::from_secs(10),
                "a cgroup removed by the racing failover was not confirmed at once"
            );
            // Unreadable state: never confirmed (the wait runs out).
            let unreadable = shaped("unreadable", None)?;
            let refused = unreadable.kill_and_remove(Duration::from_millis(300));
            log.line(format!("unreadable: confirmed {refused}"));
            ensure!(
                log,
                !refused,
                "a cgroup whose state cannot be read was confirmed"
            );
            // A directory that cannot be removed (not empty) is reported.
            let stuck = shaped("stuck", Some("populated 0\n"))?;
            let removed = stuck.remove();
            log.line(format!("stuck: remove {removed:?}"));
            ensure!(
                log,
                removed.is_err(),
                "a failed removal was reported as done"
            );
            Ok(())
        });
    }

    /// The owner's failover kill writes `1` to the cgroup's `cgroup.kill` (the
    /// kernel then kills every member), and a cgroup without that file (a
    /// kernel before 5.14) is an error the caller sees, never a silent
    /// success; removing a cgroup that is already gone succeeds (the owner's
    /// two failover paths may race to remove it). On an ordinary directory
    /// shaped like a cgroup, which the code treats alike.
    #[test]
    fn kill_writes_cgroup_kill_and_removing_a_gone_cgroup_succeeds() {
        logged(
            "kill_writes_cgroup_kill_and_removing_a_gone_cgroup_succeeds",
            |log| {
                let parent = tempfile::tempdir().map_err(|e| e.to_string())?;
                let path = parent.path().join("shaped");
                std::fs::create_dir(&path).map_err(|e| e.to_string())?;
                let switch = path.join("cgroup.kill");
                std::fs::write(&switch, b"").map_err(|e| e.to_string())?;
                let shaped = CgroupDir { path: path.clone() };
                let killed = shaped.kill();
                let written = std::fs::read(&switch).map_err(|e| e.to_string())?;
                log.line(format!(
                    "kill: {killed:?}; cgroup.kill holds {:?}",
                    String::from_utf8_lossy(&written)
                ));
                ensure!(
                    log,
                    killed.is_ok() && written == b"1",
                    "the kill did not write 1 to cgroup.kill: {killed:?}, {written:?}"
                );
                std::fs::remove_file(&switch).map_err(|e| e.to_string())?;
                let without = shaped.kill();
                log.line(format!("kill without cgroup.kill: {without:?}"));
                ensure!(
                    log,
                    without.is_err(),
                    "a kill without cgroup.kill was reported done"
                );
                let removed = shaped.remove();
                let again = shaped.remove();
                log.line(format!("remove: {removed:?}; once more: {again:?}"));
                ensure!(
                    log,
                    removed.is_ok() && !path.exists(),
                    "an empty cgroup was not removed: {removed:?}"
                );
                ensure!(
                    log,
                    again.is_ok(),
                    "removing a cgroup that is already gone failed: {again:?}"
                );
                Ok(())
            },
        );
    }

    /// Set (to `child`) in the child process of
    /// [`no_cgroup_is_created_once_joins_were_refused`].
    const REFUSED_ROLE: &str = "AHPH_CGROUP_REFUSED_ROLE";

    /// Once a join was refused (`disable`), the owner creates no other cgroup:
    /// `create` refuses at once with `PermissionDenied`, so later launches go
    /// straight to process-tree containment instead of forking twice. Run in a
    /// child process of this binary, because the refusal is process-wide.
    #[test]
    fn no_cgroup_is_created_once_joins_were_refused() {
        let name = "no_cgroup_is_created_once_joins_were_refused";
        logged(name, |log| {
            if std::env::var(REFUSED_ROLE).as_deref() == Ok("child") {
                disable();
                let created = CgroupDir::create();
                log.line(format!("create once joins were refused: {created:?}"));
                ensure!(
                    log,
                    created.as_ref().err().map(io::Error::kind)
                        == Some(io::ErrorKind::PermissionDenied),
                    "a cgroup was created for an owner whose joins were refused: {created:?}"
                );
                return Ok(());
            }
            let (status, output) = crate::test_reaper::rerun(
                module_path!(),
                name,
                &[(REFUSED_ROLE, std::ffi::OsStr::new("child"))],
                std::time::Duration::from_secs(60),
            )?;
            log.line(format!("child: {status:?}\n{output}"));
            ensure!(
                log,
                status.is_some_and(|status| status.success()),
                "the child failed: {status:?}"
            );
            let judged = crate::test_reaper::ran_exactly_once(&output, module_path!(), name);
            ensure!(
                log,
                judged.is_ok(),
                "the re-run did not run exactly `{name}` once: {judged:?}"
            );
            Ok(())
        });
    }
}
