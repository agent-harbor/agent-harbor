// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adopting an **already running** process tree into a fresh cgroup v2
//! directory.
//!
//! [`CgroupContainer`](super::CgroupContainer) contains a process it
//! *spawns*: the cgroup exists before the `fork`, so nothing can ever be
//! outside it. A taken-over background process
//! (`specs/Agent-Anti-Halting.md` § "Interactive Background Management") is
//! the other case — the agent started it, Agent Harbor adopts it after the
//! fact — and this module is that adoption.
//!
//! # What adoption can and cannot promise
//!
//! cgroup membership is inherited at `fork`, never applied retroactively, so
//! adoption has to move **every process of the tree that exists now**, one
//! `write` of its pid to `cgroup.procs` each. From then on the guarantee is
//! the spawned container's: anything those processes fork is born inside the
//! cgroup, `setsid()` and a double fork included, and `cgroup.kill` ends all
//! of them atomically.
//!
//! What it cannot promise is the gap before it: a descendant that forked and
//! was already gone from the walk's view when the tree was listed is not
//! moved. [`AdoptedCgroup::adopt`] therefore re-lists and re-admits until a
//! pass finds nothing new, which closes the gap for every tree that is not
//! forking faster than the loop runs, and the identity-pinned PPID walk
//! remains the backstop for the rest. That is why this tier *adds* a cgroup
//! to the walk rather than replacing it.
//!
//! # Where the cgroup goes
//!
//! Under the cgroup the tree's **root** is in, read from its
//! `/proc/<pid>/cgroup`, and only the processes in that same cgroup are moved.
//! cgroup limits are hierarchical, so a child directory keeps every limit its
//! parent and that parent's ancestors impose: the caps an agent put around a
//! command (`systemd-run --user --scope -p TasksMax=… -p MemoryMax=…`) still
//! apply to it after the adoption. A cgroup anywhere else would lift them
//! (issue #684). A member the agent placed in a cgroup of its own — the
//! scope's command under a shell that is the tree's root — is left where it
//! is, for the same reason, and the identity-pinned walk reaches it.
//!
//! An agent's commands run in the session's cgroup unless the agent moved
//! them, so that is usually where the directory goes, and it is the
//! directory an unprivileged Agent Harbor can create a child of: under
//! systemd, the session's delegated scope. A scope the agent made is its
//! user's too. `/sys/fs/cgroup/ah` —
//! [`CgroupContainerConfig`](super::CgroupContainerConfig)'s default — needs
//! root, so it is not what a recorder running as the developer can use.
//!
//! Moving a process between cgroups also needs write access to the *common
//! ancestor*'s `cgroup.procs`, which here is the root's cgroup — the one a
//! child was just created in. A process that cannot be moved (another
//! user's, gone) fails the write and is reported, never silently left
//! behind.
//!
//! Everything here is best effort by design: a host with no cgroup v2, no
//! delegation, or a read-only `/sys/fs/cgroup` gets [`AdoptError`] and the
//! caller falls back to the identity-pinned walk alone.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tracing::{debug, trace, warn};

use super::detect::{CGROUP_ROOT, cgroup_kill_available};
use super::freeze::{freeze_cgroup, thaw_cgroup};
use super::kill::{kill_cgroup_atomic, kill_cgroup_iterative};

/// Why a running tree could not be adopted into a cgroup of its own.
#[derive(Debug, thiserror::Error)]
pub enum AdoptError {
    /// The root's `/proc/<pid>/cgroup` has no cgroup v2 (`0::`) line, or the
    /// directory it names does not exist: it is not in a unified hierarchy
    /// this process can see.
    #[error("pid {pid} is not in a cgroup v2 hierarchy")]
    NoUnifiedHierarchy {
        /// The tree's root.
        pid: u32,
    },
    /// The root's cgroup directory cannot be given children — no
    /// delegation, a read-only mount, or a container that hid the hierarchy.
    #[error("cannot create a cgroup under {parent}: {source}")]
    NotDelegated {
        /// The directory a child was attempted in.
        parent: PathBuf,
        /// The `mkdir` error.
        #[source]
        source: std::io::Error,
    },
    /// The named directory already exists **and holds processes**. They are
    /// not this tree's — nothing has been moved in yet — and everything this
    /// type does to a cgroup afterwards (`cgroup.kill`, `rmdir`) would reach
    /// them, so the adoption refuses rather than taking strangers hostage.
    #[error("{cgroup} already exists and holds processes that are not this tree's: {occupants:?}")]
    Occupied {
        /// The directory that was already there.
        cgroup: PathBuf,
        /// What it holds.
        occupants: Vec<u32>,
    },
    /// The root is not in the cgroup the directory was to be created under:
    /// moving it would take it out of the limits that cgroup imposes.
    #[error("pid {pid} is in {actual:?}, not in {parent}")]
    Elsewhere {
        /// The tree's root.
        pid: u32,
        /// The cgroup it is in, if it could be read.
        actual: Option<PathBuf>,
        /// The cgroup the adoption was asked to create a child of.
        parent: PathBuf,
    },
    /// The cgroup was created but the tree's root could not be moved into it.
    /// The directory has already been removed.
    #[error("cannot move pid {pid} into {cgroup}: {source}")]
    Admit {
        /// The process that could not be moved.
        pid: u32,
        /// The cgroup it could not be moved into.
        cgroup: PathBuf,
        /// The `write` error.
        #[source]
        source: std::io::Error,
    },
}

/// The caller's own cgroup v2 directory, from `/proc/self/cgroup`.
///
/// The unified hierarchy is the line whose first two fields are empty
/// (`0::/user.slice/…`, `cgroups(7)`); a v1-only process has none.
#[must_use]
pub fn own_cgroup_dir() -> Option<PathBuf> {
    own_cgroup_dir_under(Path::new(CGROUP_ROOT), Path::new("/proc/self/cgroup"))
}

/// The cgroup v2 directory `pid` is in, from `/proc/<pid>/cgroup` — as
/// [`own_cgroup_dir`] for another process.
#[must_use]
pub fn process_cgroup_dir(pid: u32) -> Option<PathBuf> {
    own_cgroup_dir_under(
        Path::new(CGROUP_ROOT),
        Path::new(&format!("/proc/{pid}/cgroup")),
    )
}

/// [`own_cgroup_dir`] against an explicit mount point and `cgroup` file, so
/// the parsing is testable without being inside the cgroup it describes.
fn own_cgroup_dir_under(root: &Path, self_cgroup: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(self_cgroup).ok()?;
    let relative = text.lines().find_map(|line| line.strip_prefix("0::"))?;
    // The field is absolute within the hierarchy; join it as a relative path
    // so `/sys/fs/cgroup` is not replaced by it.
    let dir = root.join(relative.trim().trim_start_matches('/'));
    dir.is_dir().then_some(dir)
}

/// A cgroup v2 directory created for one already-running process tree, with
/// every process of that tree moved into it.
///
/// Dropping it removes the directory when nothing is left inside — a cgroup
/// outliving the Agent Harbor that made it is exactly the litter the
/// crash-recovery sweep has to clean up, and only a crash should ever leave
/// one. Dropping does **not** kill: an owner that is finished with a tree
/// terminates it and calls [`AdoptedCgroup::remove`], and one that merely
/// let a handle go has not asked for anything to die. An owner that decides
/// **not** to take the tree over after all calls [`AdoptedCgroup::release`],
/// which moves the tree back where it was and removes the directory without
/// killing anything.
///
/// # What the kernel does not let this check
///
/// A pid is all `cgroup.procs` accepts, so the move cannot be pinned to a
/// `(pid, start_time)` the way [`crate::walk`]'s signals are: between
/// listing the tree and writing a member's pid the kernel could, in
/// principle, have reaped it and handed the number to somebody else, who
/// would then be moved into — and later killed with — this cgroup. The
/// window is the few microseconds of one `write(2)` and closing it would
/// need a `clone3(CLONE_INTO_CGROUP)` the adoption case cannot use (the
/// process already exists). The caller narrows it as far as it can by
/// passing only members it has just identity-checked, which is what
/// `ah_background_proc`'s tier does with `walk::Guard::survivors`.
#[derive(Debug)]
pub struct AdoptedCgroup {
    path: PathBuf,
    kill_available: bool,
}

impl AdoptedCgroup {
    /// Create a cgroup under the one `root` is in and move `root`, plus
    /// everything `members` yields that is in that same cgroup, into it
    /// (the module's "Where the cgroup goes").
    ///
    /// `members` is called repeatedly — the tree is re-listed after each pass
    /// — and must report the tree's current pids. Returns the adopted cgroup
    /// and the pids it did not move: another user's, gone, or in a cgroup of
    /// their own. The root failing to move is an [`AdoptError::Admit`]
    /// instead, because a cgroup that does not hold the tree's root contains
    /// nothing.
    ///
    /// # Errors
    ///
    /// [`AdoptError`] if the root is not in a cgroup v2 hierarchy, its cgroup
    /// cannot be given children, or the root cannot be moved in.
    pub fn adopt(
        root: u32,
        name: &str,
        mut members: impl FnMut() -> Vec<u32>,
    ) -> Result<(Self, Vec<u32>), AdoptError> {
        let parent =
            process_cgroup_dir(root).ok_or(AdoptError::NoUnifiedHierarchy { pid: root })?;
        Self::adopt_under(&parent, root, name, &mut members)
    }

    /// [`Self::adopt`] into an explicit parent directory, which must be the
    /// cgroup `root` is in: only processes in `parent` itself are moved, so
    /// that none leaves a limit it was under.
    ///
    /// # Errors
    ///
    /// As [`Self::adopt`], and [`AdoptError::Elsewhere`] if `root` is not in
    /// `parent`.
    pub fn adopt_under(
        parent: &Path,
        root: u32,
        name: &str,
        members: &mut impl FnMut() -> Vec<u32>,
    ) -> Result<(Self, Vec<u32>), AdoptError> {
        let actual = process_cgroup_dir(root);
        if actual.as_deref() != Some(parent) {
            return Err(AdoptError::Elsewhere {
                pid: root,
                actual,
                parent: parent.to_path_buf(),
            });
        }
        let path = parent.join(name);
        if let Err(source) = fs::create_dir(&path) {
            if source.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(AdoptError::NotDelegated {
                    parent: parent.to_path_buf(),
                    source,
                });
            }
            // A directory that was already there is either litter an earlier
            // run left empty — which is ours to reuse — or a cgroup somebody
            // else is using. The second must never be adopted: from here on
            // this handle treats everything in the directory as the tree, so
            // `pids()` would report those processes as tree members and
            // `kill()` and `remove()` would end them. Refusing costs the
            // caller the cgroup tier and nothing else — the identity-pinned
            // walk still contains its own tree — and leaves the directory
            // exactly as it was found.
            let occupants = read_procs(&path);
            if !occupants.is_empty() {
                return Err(AdoptError::Occupied {
                    cgroup: path,
                    occupants,
                });
            }
        }
        let adopted = Self {
            kill_available: cgroup_kill_available(&path),
            path,
        };
        if let Err(source) = admit(&adopted.path, root) {
            // Nothing is in it, so removing it cannot strand a process.
            let _ = fs::remove_dir(&adopted.path);
            return Err(AdoptError::Admit {
                pid: root,
                cgroup: adopted.path.clone(),
                source,
            });
        }
        // Re-list until a pass moves nothing new: a tree that forked while
        // the previous pass ran is caught by the next one, and a process
        // born to an already-moved parent is inside already and reads back
        // as a member here.
        let mut refused = Vec::new();
        for _ in 0..ADMIT_PASSES {
            let inside = adopted.pids();
            let mut moved = 0usize;
            for pid in members() {
                if pid == root || inside.contains(&pid) || refused.contains(&pid) {
                    continue;
                }
                // A member in another cgroup was put there — by the agent, by
                // systemd — and keeps that cgroup's limits only by staying.
                // Checked just before the move. A process systemd moves
                // into a scope in between (a `systemd-run --scope` that is
                // still starting) would be moved out of it again: the kernel
                // has no compare-and-move, so the window — a few syscalls,
                // the root's including the `mkdir` — can only be kept short.
                if process_cgroup_dir(pid).as_deref() != Some(parent) {
                    trace!(
                        pid,
                        cgroup = %adopted.path.display(),
                        "a member of the adopted tree is in a cgroup of its own and stays \
                         there; the identity-pinned walk remains its only reach"
                    );
                    refused.push(pid);
                    continue;
                }
                match admit(&adopted.path, pid) {
                    Ok(()) => moved += 1,
                    Err(error) => {
                        trace!(
                            pid,
                            cgroup = %adopted.path.display(),
                            "a member of the adopted tree could not be moved into its cgroup \
                             ({error}); the identity-pinned walk remains its only reach"
                        );
                        refused.push(pid);
                    }
                }
            }
            if moved == 0 {
                break;
            }
        }
        debug!(
            cgroup = %adopted.path.display(),
            root,
            contained = adopted.pids().len(),
            refused = refused.len(),
            kill_available = adopted.kill_available,
            "adopted a running process tree into a cgroup of its own"
        );
        Ok((adopted, refused))
    }

    /// The directory, which is what a crash-recovery lease records.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether `cgroup.kill` exists here (kernel 5.14+). Without it
    /// [`Self::kill`] falls back to signalling `cgroup.procs`, which is not
    /// atomic.
    #[must_use]
    pub fn kill_available(&self) -> bool {
        self.kill_available
    }

    /// Every pid currently inside the cgroup — including one that forked
    /// after the adoption and one that `setsid()`'d out of the tree, neither
    /// of which a PPID walk can still attribute to the root.
    #[must_use]
    pub fn pids(&self) -> Vec<u32> {
        read_procs(&self.path)
    }

    /// Freeze every process in the cgroup atomically (`cgroup.freeze`,
    /// kernel 5.2+). Reports whether the kernel accepted it.
    pub fn freeze(&self) -> bool {
        freeze_cgroup(&self.path).is_ok()
    }

    /// Thaw a frozen cgroup. Reports whether the kernel accepted it.
    pub fn thaw(&self) -> bool {
        thaw_cgroup(&self.path).is_ok()
    }

    /// `SIGKILL` every process in the cgroup — atomically through
    /// `cgroup.kill` where the kernel has it, so nothing can fork out from
    /// under the kill; by signalling `cgroup.procs` otherwise. Reports
    /// whether the kernel accepted the request.
    pub fn kill(&self) -> bool {
        // A frozen cgroup still dies of SIGKILL, but thawing first lets the
        // kernel reap it promptly rather than at the next thaw.
        let killed = if self.kill_available {
            kill_cgroup_atomic(&self.path).is_ok()
        } else {
            kill_cgroup_iterative(&self.path).is_ok()
        };
        let _ = self.thaw();
        killed
    }

    /// Wait up to `budget` for the cgroup to hold no processes.
    pub fn wait_empty(&self, budget: Duration) -> bool {
        let deadline = Instant::now() + budget;
        loop {
            if self.pids().is_empty() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Kill whatever is left and remove the directory. Reports whether it is
    /// gone.
    pub fn remove(&self) -> bool {
        if !self.path.exists() {
            return true;
        }
        if !self.pids().is_empty() {
            self.kill();
            self.wait_empty(Duration::from_millis(500));
        }
        // `rmdir` is the only way to remove a cgroup, and it refuses while
        // the cgroup holds processes or children.
        if fs::remove_dir(&self.path).is_err() && self.path.exists() {
            warn!(
                cgroup = %self.path.display(),
                remaining = ?self.pids(),
                "a taken-over tree's cgroup could not be removed"
            );
            return false;
        }
        true
    }

    /// Undo the adoption: move everything still inside back to the parent
    /// cgroup and remove the directory, **killing nothing**. Reports whether
    /// the directory is gone.
    ///
    /// This is the exit path of an owner that reserved a tree and then did
    /// not take it over after all. [`Self::remove`] is the wrong answer
    /// there — it kills — and simply dropping the handle is too: the tree is
    /// still running inside a cgroup that then has no owner at all, the
    /// processes keep a placement Agent Harbor imposed on a command that
    /// stayed the agent's, and the empty directory is left behind for the
    /// lifetime of the session's scope when they finally exit.
    ///
    /// A process that cannot be moved back is reported by the `false` return
    /// together with the directory staying: it is still contained, which is
    /// safe, just not tidy.
    pub fn release(&self) -> bool {
        if !self.path.exists() {
            return true;
        }
        let Some(parent) = self.path.parent() else {
            return false;
        };
        for pid in self.pids() {
            // Writing a pid to the parent's `cgroup.procs` moves it there.
            // We may do it because we were allowed to create this directory
            // under that parent in the first place.
            if let Err(error) = admit(parent, pid) {
                debug!(
                    pid,
                    cgroup = %self.path.display(),
                    parent = %parent.display(),
                    "a reserved tree's process could not be moved back out of its cgroup \
                     ({error}); the directory is kept rather than orphaned"
                );
            }
        }
        if fs::remove_dir(&self.path).is_err() && self.path.exists() {
            warn!(
                cgroup = %self.path.display(),
                remaining = ?self.pids(),
                "a reserved tree's cgroup could not be released"
            );
            return false;
        }
        true
    }
}

impl Drop for AdoptedCgroup {
    fn drop(&mut self) {
        // Only the empty case: see the type's docs for why dropping a handle
        // is not a request to kill what it contains.
        if self.pids().is_empty() {
            let _ = fs::remove_dir(&self.path);
        } else {
            debug!(
                cgroup = %self.path.display(),
                remaining = ?self.pids(),
                "a cgroup handle was dropped while the cgroup still holds processes; the \
                 directory is left for the owner that terminates them"
            );
        }
    }
}

/// Passes [`AdoptedCgroup::adopt`] makes over a tree that keeps forking
/// before it settles for what it has (each pass moves every process the
/// previous one did not, so a well-behaved tree settles in two).
const ADMIT_PASSES: usize = 8;

/// Move one process into `cgroup` by writing its pid to `cgroup.procs`.
fn admit(cgroup: &Path, pid: u32) -> std::io::Result<()> {
    fs::write(cgroup.join("cgroup.procs"), pid.to_string())
}

/// The pids a cgroup directory's `cgroup.procs` lists, or none when it
/// cannot be read (the directory is gone, or this is not a cgroup at all).
fn read_procs(cgroup: &Path) -> Vec<u32> {
    let Ok(text) = fs::read_to_string(cgroup.join("cgroup.procs")) else {
        return Vec::new();
    };
    text.lines().filter_map(|line| line.trim().parse().ok()).collect()
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    /// The first `name` on `PATH`: a NixOS host has no `/bin/sleep`, so
    /// nothing here may hardcode one.
    fn on_path(name: &str) -> Option<PathBuf> {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    }

    /// The unified-hierarchy line is the one with no controller list, and
    /// its path is joined under the mount point rather than replacing it.
    #[test]
    #[serial_test::parallel(process_state)]
    fn the_unified_hierarchy_line_names_the_directory_under_the_mount_point() {
        let scratch = tempfile::tempdir().expect("scratch");
        let root = scratch.path().join("sys/fs/cgroup");
        let own = root.join("user.slice/user-1000.slice/session.scope");
        fs::create_dir_all(&own).expect("create the hierarchy");
        let self_cgroup = scratch.path().join("self-cgroup");
        fs::write(
            &self_cgroup,
            "12:pids:/user.slice\n1:name=systemd:/user.slice\n\
             0::/user.slice/user-1000.slice/session.scope\n",
        )
        .expect("write");
        assert_eq!(own_cgroup_dir_under(&root, &self_cgroup), Some(own));

        // A v1-only process has no `0::` line at all.
        let v1 = scratch.path().join("v1-cgroup");
        fs::write(&v1, "12:pids:/user.slice\n1:name=systemd:/user.slice\n").expect("write");
        assert_eq!(own_cgroup_dir_under(&root, &v1), None);

        // A hierarchy the mount point does not actually hold is not one.
        let absent = scratch.path().join("absent-cgroup");
        fs::write(&absent, "0::/machine.slice/nothing.scope\n").expect("write");
        assert_eq!(own_cgroup_dir_under(&root, &absent), None);
    }

    /// The whole adoption, against the real kernel: a running tree is moved
    /// into a cgroup of its own, what it forks afterwards is born inside it
    /// (which is the property a PPID walk cannot give), `cgroup.kill` ends
    /// all of them, and the directory is removed.
    ///
    /// This needs a cgroup v2 hierarchy whose own directory this user may
    /// give children — under systemd, the session's delegated scope. Where
    /// the host has none there is nothing to test and the skip is recorded
    /// with its reason rather than passing silently.
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_running_tree_is_adopted_killed_and_removed() {
        let Some(parent) = delegated_parent() else {
            ci_skip_tracker::skip_void!(
                "this host delegates no cgroup v2 directory of its own (no unified hierarchy, \
                 or /sys/fs/cgroup is not writable here), so a running tree cannot be adopted \
                 into one"
            );
        };

        // A tree that forks once more only *after* it has been adopted.
        // The shell blocks on a `read` from a pipe this test holds, so
        // between the two forks it starts no processes of its own: nothing
        // can come and go while the adoption is listing the tree.
        let shell = on_path("sh").expect("a shell on PATH");
        let sleep = on_path("sleep").expect("`sleep` on PATH");
        let script = format!(
            "{sleep} 600 & read go; {sleep} 600 & wait",
            sleep = sleep.display()
        );
        let mut child = Reaped(
            std::process::Command::new(&shell)
                .arg("-c")
                .arg(&script)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn the tree"),
        );
        let root = child.0.id();
        let children = || children_of(root);
        // The first child is up before the adoption.
        let deadline = Instant::now() + Duration::from_secs(10);
        while children().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let before: Vec<u32> = children();
        assert!(!before.is_empty(), "the tree's first child is up");

        let name = format!("ah-adopt-test-{}", std::process::id());
        let mut tree = || {
            let mut pids = vec![root];
            pids.extend(children());
            pids
        };
        let (cgroup, refused) = AdoptedCgroup::adopt_under(&parent, root, &name, &mut tree)
            .expect("adopt the running tree");
        // A pid may be refused only because it is gone: `adopt` lists the
        // tree and moves what it listed, and a process that exited in
        // between cannot be moved. Anything else refused would be a process
        // left outside its container.
        for pid in &refused {
            assert!(
                !std::path::Path::new(&format!("/proc/{pid}")).exists(),
                "pid {pid} was refused although it is still running: {refused:?}"
            );
        }
        let inside = cgroup.pids();
        assert!(inside.contains(&root), "the root is inside: {inside:?}");
        for pid in &before {
            assert!(
                inside.contains(pid),
                "the child that existed before the adoption is inside: {pid} {inside:?}"
            );
        }

        // Now let it fork again. Nothing moves that process: it is born in
        // the cgroup because its parent is in it.
        {
            use std::io::Write as _;
            let mut stdin = child.0.stdin.take().expect("the tree's stdin");
            stdin.write_all(b"go\n").expect("release the second fork");
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut after = Vec::new();
        while Instant::now() < deadline {
            after = children();
            if after.len() > before.len() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            after.len() > before.len(),
            "the tree forked again after the adoption: {before:?} -> {after:?}"
        );
        let inside = cgroup.pids();
        for pid in &after {
            assert!(
                inside.contains(pid),
                "a process forked after the adoption is born inside the cgroup: {pid} \
                 {inside:?}"
            );
        }

        // `cgroup.kill` ends every one of them, whatever their parentage.
        assert!(cgroup.kill(), "cgroup.kill was accepted");
        assert!(
            cgroup.wait_empty(Duration::from_secs(10)),
            "the cgroup empties: {:?}",
            cgroup.pids()
        );
        let _ = child.0.wait();
        let path = cgroup.path().to_path_buf();
        assert!(cgroup.remove(), "the cgroup is removed");
        assert!(!path.exists(), "{} is gone", path.display());
    }

    /// A spawned tree killed and reaped when the test ends, however it
    /// ends. An assertion that fires before the kill would otherwise leave
    /// the `sleep`s — and the cgroup holding them, which `rmdir` then
    /// refuses — behind on the host.
    struct Reaped(std::process::Child);

    impl Drop for Reaped {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            // The tree's own children are the cgroup's to collect; the
            // handle this test holds covers only the shell.
            for pid in children_of(self.0.id()) {
                if let Ok(pid) = i32::try_from(pid) {
                    // SAFETY: a positive pid read from /proc a moment ago.
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
            }
        }
    }

    /// This process's own cgroup, if a child directory can be created in it.
    fn delegated_parent() -> Option<PathBuf> {
        let own = own_cgroup_dir()?;
        let probe = own.join(format!("ah-adopt-probe-{}", std::process::id()));
        fs::create_dir(&probe).ok()?;
        let _ = fs::remove_dir(&probe);
        Some(own)
    }

    /// The pids whose `/proc/<pid>/stat` names `parent` as their parent.
    fn children_of(parent: u32) -> Vec<u32> {
        let Ok(entries) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_string_lossy().parse::<u32>().ok())
            .filter(|pid| {
                fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
                    stat.rfind(')')
                        .and_then(|close| stat.get(close + 1..))
                        .and_then(|rest| rest.split_whitespace().nth(1))
                        .and_then(|ppid| ppid.parse::<u32>().ok())
                        == Some(parent)
                })
            })
            .collect()
    }

    /// A name that is already taken by a cgroup holding **somebody else's**
    /// processes is refused, and that cgroup is left exactly as it was.
    ///
    /// Without the refusal the handle would treat those processes as the
    /// tree it adopted: `pids()` would report them as members, and `kill()`
    /// and `remove()` — which a takeover reaches on every exit path — would
    /// end them. An empty leftover directory is a different thing and is
    /// reused.
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_cgroup_that_already_holds_somebody_elses_processes_is_never_adopted() {
        let Some(parent) = delegated_parent() else {
            ci_skip_tracker::skip_void!(
                "this host delegates no cgroup v2 directory of its own, so there is nowhere \
                 to put a cgroup that is already occupied"
            );
        };
        let sleep = on_path("sleep").expect("`sleep` on PATH");
        let name = format!("ah-adopt-occupied-{}", std::process::id());
        let occupied = parent.join(&name);
        fs::create_dir(&occupied).expect("create the squatter's cgroup");
        let mut squatter = Reaped(
            std::process::Command::new(&sleep)
                .arg("600")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn the squatter"),
        );
        let squatter_pid = squatter.0.id();
        admit(&occupied, squatter_pid).expect("move the squatter into its cgroup");

        let mut ours = Reaped(
            std::process::Command::new(&sleep)
                .arg("600")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn the tree we would have adopted"),
        );
        let root = ours.0.id();
        let error = AdoptedCgroup::adopt_under(&parent, root, &name, &mut Vec::new)
            .expect_err("a cgroup holding a stranger is not ours to adopt");
        match &error {
            AdoptError::Occupied { cgroup, occupants } => {
                assert_eq!(cgroup, &occupied, "{error:?}");
                assert!(occupants.contains(&squatter_pid), "{error:?}");
            }
            other => panic!("{other:?}"),
        }
        // Refusing changed nothing: the stranger is where it was, alive.
        assert_eq!(read_procs(&occupied), vec![squatter_pid]);
        assert!(
            std::path::Path::new(&format!("/proc/{squatter_pid}")).exists(),
            "the refused cgroup's process is still running"
        );

        let _ = squatter.0.kill();
        let _ = squatter.0.wait();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !read_procs(&occupied).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        // The same name, now empty, is litter and is reused.
        let (adopted, refused) = AdoptedCgroup::adopt_under(&parent, root, &name, &mut Vec::new)
            .expect("an empty leftover directory is ours to reuse");
        assert!(refused.is_empty(), "{refused:?}");
        assert!(adopted.pids().contains(&root), "{:?}", adopted.pids());
        assert!(adopted.remove(), "the cgroup is removed");
        assert!(!occupied.exists(), "{} is gone", occupied.display());
        let _ = ours.0.wait();
    }

    /// `release` is the "we did not take it over after all" exit: the tree
    /// goes back to the parent cgroup **alive**, and the directory goes.
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_released_cgroup_gives_its_processes_back_instead_of_killing_them() {
        let Some(parent) = delegated_parent() else {
            ci_skip_tracker::skip_void!(
                "this host delegates no cgroup v2 directory of its own, so a tree cannot be \
                 adopted into one and given back"
            );
        };
        let sleep = on_path("sleep").expect("`sleep` on PATH");
        let mut child = Reaped(
            std::process::Command::new(&sleep)
                .arg("600")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn the reserved tree"),
        );
        let root = child.0.id();
        let name = format!("ah-adopt-release-{}", std::process::id());
        let (cgroup, _) = AdoptedCgroup::adopt_under(&parent, root, &name, &mut Vec::new)
            .expect("adopt the running tree");
        let path = cgroup.path().to_path_buf();
        assert!(cgroup.pids().contains(&root), "{:?}", cgroup.pids());

        assert!(cgroup.release(), "the reservation is released");
        assert!(!path.exists(), "{} is gone", path.display());
        // Alive, and back under the cgroup it came from.
        assert!(
            std::path::Path::new(&format!("/proc/{root}")).exists(),
            "releasing a reservation kills nothing"
        );
        let own = fs::read_to_string(format!("/proc/{root}/cgroup")).expect("read its cgroup");
        let relative = own
            .lines()
            .find_map(|line| line.strip_prefix("0::"))
            .expect("a unified-hierarchy line")
            .trim();
        assert_eq!(
            Path::new(CGROUP_ROOT).join(relative.trim_start_matches('/')),
            parent,
            "the released process is back in the parent cgroup"
        );
        let _ = child.0.kill();
        let _ = child.0.wait();
    }

    /// A root that is not in the parent is refused before anything is
    /// created: moving it under that parent would take it out of the limits
    /// of the cgroup it is in (issue #684).
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_root_outside_the_parent_is_refused() {
        let parent = Path::new("/proc/self/nonexistent-cgroup-parent");
        let error =
            AdoptedCgroup::adopt_under(parent, std::process::id(), "ah-adopt-probe", &mut Vec::new)
                .expect_err("this process is not in that directory");
        assert!(matches!(error, AdoptError::Elsewhere { .. }), "{error:?}");
        assert!(!parent.join("ah-adopt-probe").exists());
    }
}
