// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Keeps a real-ZFS test off the host's own datasets
//! (`specs/Test-Filesystem.md`).
//!
//! A test that runs `ah sandbox --fs-snapshots zfs` or `ah branch create
//! --fs-snapshots zfs` snapshots the dataset that holds its fixture, through
//! whichever snapshot daemon its socket names. A fixture in
//! `CARGO_TARGET_TMPDIR` lives on the developer's home dataset, and the
//! machine-wide daemon (`/run/agentharborfsd`) is allowed to snapshot it:
//! together they once pinned 1 TB of `/home` with one leaked snapshot+clone
//! pair (issues/2026-10-29-sandbox-git-dir-tests-snapshot-the-real-home-
//! dataset-through-the-system-daemon.org). So such a test:
//!
//! - talks only to this checkout's own snapshot daemon
//!   ([`isolated_snapshots_socket`]), which serves the test dataset alone;
//! - puts its ZFS fixtures on the delegated test dataset
//!   ([`zfs_fixture_root`]);
//! - ends by checking that no `ah_snapshot_branch` snapshot appeared outside
//!   the test dataset ([`HostBranchSnapshots`]).
//!
//! Each helper fails the test, never skips it: a ZFS test that cannot run
//! isolated must not run at all, and must not pass either.

#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// The snapshot daemon socket the tests may use: the one this checkout's dev
/// environment names (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`, or the worktree's own
/// socket in dev mode). The machine-wide socket is refused: its daemon would
/// snapshot the host's datasets, `/home` among them.
pub fn isolated_snapshots_socket() -> String {
    let socket = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            ah_domain_types::get_default_socket_path().to_string_lossy().into_owned()
        });
    assert!(
        !ah_domain_types::workspace::is_system_wide_snapshots_socket(std::path::Path::new(&socket)),
        "refusing to run: the snapshot daemon socket {socket} is the machine-wide one; run the \
         test through a test entry point (`just test-*`, `cargo nextest run`), which selects \
         this checkout's test daemon (AH_DEV_MODE=1), or set AH_FS_SNAPSHOTS_DAEMON_SOCKET to it"
    );
    socket
}

/// The delegated ZFS test dataset's name (`zfs_root/AH_test_zfs/test_dataset`
/// or wherever `just create-test-filesystems` put it).
pub fn zfs_test_dataset() -> String {
    ah_cli::test_config::zfs::dataset_path()
}

/// Where a real-ZFS test puts its fixtures: the mount point of the delegated
/// test dataset, which this checkout's snapshot daemon is allowed to snapshot
/// and the host's own data is not on.
///
/// Fails the test when the dataset is not mounted, its delegation is
/// incomplete, or this checkout's snapshot daemon does not answer — each names
/// its remedy. The mount point is never under `/tmp`, which a sandbox replaces
/// with a private tmpfs (a fixture there would make an outside-write probe
/// vacuous).
pub fn zfs_fixture_root() -> PathBuf {
    let mount = delegated_test_dataset_mount();
    let socket = isolated_snapshots_socket();
    if let Err(error) =
        ah_fs_snapshots_daemon::client::DaemonClient::with_socket_path(&socket).ping()
    {
        panic!(
            "this checkout's snapshot daemon at {socket} does not answer ({error}); run \
             `just start-ah-fs-snapshots-daemon`"
        );
    }
    mount
}

/// The mount point of the delegated ZFS test dataset, for a test that issues
/// its `zfs` commands itself under the user's delegation and needs no
/// snapshot daemon. Fails the test when the dataset is not mounted or its
/// delegation is incomplete.
pub fn delegated_test_dataset_mount() -> PathBuf {
    let dataset = zfs_test_dataset();
    let mount = ah_cli::test_config::get_zfs_test_mount_point().unwrap_or_else(|error| {
        panic!(
            "the ZFS test dataset {dataset} is not available ({error:#}); run \
             `just create-test-filesystems`"
        )
    });
    if let Err(error) = ah_cli::test_config::require_zfs_test_delegation(&dataset) {
        panic!("{error:#}\nrun `just create-test-filesystems` to reapply the delegation");
    }
    assert!(
        !mount.starts_with("/tmp"),
        "the ZFS test dataset is mounted under the private /tmp: {}",
        mount.display()
    );
    mount
}

/// The `ah_snapshot_branch` snapshots outside the test dataset when a test
/// started. [`HostBranchSnapshots::assert_none_new`] fails the test if any
/// appeared since.
///
/// The test dataset's own snapshots, and those of its descendants and its
/// branch clones (`<test dataset>-ah_branch_…`), are left out: tests running
/// concurrently legitimately create and destroy branch snapshots there, and
/// the defect this guards against is a snapshot of any *other* dataset.
pub struct HostBranchSnapshots {
    before: Vec<String>,
}

impl HostBranchSnapshots {
    /// Record the host's branch snapshots. Fails the test when `zfs` cannot
    /// list them: a guard that sees nothing would pass vacuously.
    pub fn capture() -> Self {
        Self {
            before: host_branch_snapshots(),
        }
    }

    /// Fail with `hint` (usually the test's log path) if a branch snapshot
    /// appeared outside the test dataset since [`Self::capture`].
    pub fn assert_none_new(&self, hint: &str) {
        let new: Vec<String> = host_branch_snapshots()
            .into_iter()
            .filter(|s| !self.before.contains(s))
            .collect();
        assert!(
            new.is_empty(),
            "the test created branch snapshots outside the ZFS test dataset: {new:?}; {hint}"
        );
    }
}

/// Set to `1` to make every [`ZfsTestBranches::register_branch`] and
/// [`ZfsTestBranches::adopt_dataset`] panic right after it records what the
/// test created. `scripts/tests/test-zfs-suites-leave-no-dataset-behind.sh`
/// uses it to prove a failing test still leaves nothing behind.
pub const FAIL_AFTER_CREATE_ENV: &str = "AH_TEST_FAIL_AFTER_CREATE";

/// How often a delete that fails with "busy" is retried, and how long apart.
/// A clone can stay busy for a moment after the process that used it exits
/// (issues/2026-11-14-closing-a-cow-overlay-branch-leaves-an-undestroyable-
/// zfs-dataset-busy-with-no-holder.org); production's reaper retries it
/// later, but a test's private daemon and ledger are gone once it ends, so
/// the retry has to happen here.
const BUSY_RETRIES: usize = 10;
const BUSY_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

/// How a test deletes one of its branches (usually `ah branch delete <id>`
/// against its private daemon). `Err` carries the command's output.
pub type BranchDeleter = Box<dyn Fn(&str) -> Result<(), String>>;

/// Everything a real-ZFS test creates on the test dataset, removed when the
/// test ends whether it passed or failed
/// (issues/2026-12-06-zfs-test-suites-leave-their-branch-clones-and-snapshots-on-the-shared-test-dataset.org).
///
/// - Branches the test creates are registered with
///   [`register_branch`](Self::register_branch) and deleted through the
///   test's own [`BranchDeleter`], children before parents (the reverse of
///   registration order). A delete that fails with "busy" is retried.
/// - Datasets the test's product run allocates and no branch command owns (a
///   session's bound clone) are adopted with
///   [`adopt_dataset`](Self::adopt_dataset) and destroyed through the
///   isolated snapshot daemon under their exact `ah:` identity, as production
///   teardown would.
/// - Then the test tree is listed again. Whatever the test created and is
///   still there is destroyed the same exact way, and the test fails naming
///   it — or, when the test is already failing, it is printed.
///
/// What counts as "the test created": a test-tree dataset or snapshot that
/// was not there at [`capture`](Self::capture) and whose `ah:branch` is a
/// registered branch id, or that was adopted, or that is a clone of one of
/// those. New test-tree entries the test cannot be tied to are printed but
/// never fail it: other worktrees' test runs share the dataset.
///
/// Teardown runs in [`finish`](Self::finish), which `Drop` calls. A fixture
/// that stops the daemon its deleter talks to must call `finish` first;
/// as a local, declare the guard after whatever its deleter needs, so it is
/// dropped before them.
pub struct ZfsTestBranches {
    label: String,
    hint: std::cell::RefCell<String>,
    before: std::collections::BTreeSet<String>,
    branches: std::cell::RefCell<Vec<String>>,
    adopted: std::cell::RefCell<Vec<String>>,
    deleter: std::cell::RefCell<Option<BranchDeleter>>,
    finished: std::cell::Cell<bool>,
}

impl ZfsTestBranches {
    /// Record the test tree before the test creates anything. `label` names
    /// the test in failure messages. Fails the test when `zfs` cannot list
    /// the tree: a guard that sees nothing would pass vacuously.
    pub fn capture(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            hint: std::cell::RefCell::new(String::new()),
            before: test_tree_entries().into_iter().map(|entry| entry.name).collect(),
            branches: std::cell::RefCell::new(Vec::new()),
            adopted: std::cell::RefCell::new(Vec::new()),
            deleter: std::cell::RefCell::new(None),
            finished: std::cell::Cell::new(false),
        }
    }

    /// Set how registered branches are deleted.
    pub fn set_deleter(&self, deleter: impl Fn(&str) -> Result<(), String> + 'static) {
        *self.deleter.borrow_mut() = Some(Box::new(deleter));
    }

    /// Add to failure messages, typically "see <log path>".
    pub fn set_hint(&self, hint: impl Into<String>) {
        *self.hint.borrow_mut() = hint.into();
    }

    /// Record a branch the test created, by the id `ah branch create` printed
    /// (`branch-<uuid>`; also the `ah:branch` of its datasets). Call it as
    /// soon as the id is known, before anything can fail.
    pub fn register_branch(&self, id: &str) {
        self.branches.borrow_mut().push(id.to_string());
        inject_failure_after_create(id);
    }

    /// Record a dataset the test's run allocated that no branch command
    /// deletes (a session's bound clone). It is destroyed at the end with
    /// its origin snapshot, through the isolated snapshot daemon.
    pub fn adopt_dataset(&self, dataset: &str) {
        self.adopted.borrow_mut().push(dataset.to_string());
        inject_failure_after_create(dataset);
    }

    /// Delete everything registered, then fail (or, when already failing,
    /// report) for whatever the test created that is still there. Runs once.
    // A test helper reports to the test's stderr, as the suites that use it do.
    #[allow(clippy::disallowed_methods, clippy::print_stderr)]
    pub fn finish(&self) {
        if self.finished.replace(true) {
            return;
        }
        let mut problems = Vec::new();

        let branches: Vec<String> = self.branches.borrow().clone();
        if !branches.is_empty() {
            let deleter = self.deleter.borrow();
            match deleter.as_ref() {
                Some(delete) => {
                    for id in branches.iter().rev() {
                        if let Err(error) = retry_while_busy(|| delete(id)) {
                            problems.push(format!("deleting branch {id} failed: {error}"));
                        }
                    }
                }
                None => problems.push(format!(
                    "branches {branches:?} were registered but the guard has no deleter"
                )),
            }
        }

        let entries = test_tree_entries();
        let adopted: Vec<String> = self.adopted.borrow().clone();
        let owned = owned_entries(&entries, &self.before, &branches, &adopted);
        // Adopted datasets are the test's to remove here: removing them is
        // teardown, not a leak. A registered branch's dataset that is still
        // here was left behind by a delete that did not do its job.
        let leaked: Vec<String> = entries
            .iter()
            .filter(|e| owned.contains(&e.name) && branches.contains(&e.branch))
            .map(|e| e.name.clone())
            .collect();
        if !leaked.is_empty() {
            problems.push(format!(
                "the test left these behind on the test dataset: {leaked:?}"
            ));
        }
        if let Err(error) = destroy_exact(&owned, &entries) {
            problems.push(error);
        }
        let now: std::collections::BTreeSet<String> =
            test_tree_entries().into_iter().map(|entry| entry.name).collect();
        let remaining: Vec<String> = owned.into_iter().filter(|name| now.contains(name)).collect();
        if !remaining.is_empty() {
            problems.push(format!(
                "and these could not be removed at all: {remaining:?}"
            ));
        }

        let foreign: Vec<String> = now
            .into_iter()
            .filter(|name| !self.before.contains(name))
            .filter(|name| !branches.iter().any(|id| name.contains(id.as_str())))
            .collect();
        if !foreign.is_empty() {
            eprintln!(
                "note ({}): new test-dataset entries this test cannot be tied to (another \
                 run's?): {foreign:?}",
                self.label
            );
        }

        if problems.is_empty() {
            return;
        }
        let message = format!(
            "{}: ZFS teardown: {}; {}",
            self.label,
            problems.join("; "),
            self.hint.borrow()
        );
        if std::thread::panicking() {
            eprintln!("{message}");
        } else {
            panic!("{message}");
        }
    }
}

impl Drop for ZfsTestBranches {
    fn drop(&mut self) {
        self.finish();
    }
}

fn inject_failure_after_create(what: &str) {
    if std::env::var(FAIL_AFTER_CREATE_ENV).is_ok_and(|value| value == "1") {
        panic!("injected failure after creating {what} ({FAIL_AFTER_CREATE_ENV}=1)");
    }
}

fn retry_while_busy(mut attempt: impl FnMut() -> Result<(), String>) -> Result<(), String> {
    let mut tries = 0;
    loop {
        match attempt() {
            Ok(()) => return Ok(()),
            Err(error) if tries < BUSY_RETRIES && is_busy(&error) => {
                tries += 1;
                std::thread::sleep(BUSY_RETRY_DELAY);
            }
            Err(error) => return Err(error),
        }
    }
}

fn is_busy(error: &str) -> bool {
    [
        "dataset is busy",
        "Device or resource busy",
        "target is busy",
    ]
    .iter()
    .any(|marker| error.contains(marker))
}

/// One filesystem or snapshot of the test tree, with the `ah:` identity the
/// snapshot daemon requires before it destroys anything.
struct TreeEntry {
    name: String,
    origin: String,
    owner: String,
    branch: String,
    lease_id: String,
    lifecycle: String,
}

/// The test dataset, its descendants, its branch clones
/// (`<dataset>-ah_branch_…`, nested ones included) and all their snapshots.
///
/// Lists only the subtree of the test dataset's parent: its branch clones are
/// that parent's children too (`<parent>/test_dataset-ah_branch_…`), and a
/// pool-wide listing costs seconds on a busy host, which tests near their
/// nextest time budget cannot spare.
fn test_tree_entries() -> Vec<TreeEntry> {
    let test_dataset = zfs_test_dataset();
    let scope = test_dataset
        .rsplit_once('/')
        .map_or(test_dataset.as_str(), |(parent, _)| parent);
    let output = Command::new("zfs")
        .args([
            "list",
            "-H",
            "-p",
            "-r",
            "-t",
            "filesystem,snapshot",
            "-o",
            "name,origin,ah:owner,ah:branch,ah:lease-id,ah:lifecycle",
            scope,
        ])
        .stderr(Stdio::piped())
        .reliable_output()
        .unwrap_or_else(|error| {
            panic!("cannot run `zfs list` to inventory the test tree: {error}")
        });
    assert!(
        output.status.success(),
        "`zfs list` failed, so the ZFS teardown cannot see the test tree: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            let [name, origin, owner, branch, lease_id, lifecycle] = fields[..] else {
                return None;
            };
            let dataset = name.split_once('@').map_or(name, |(dataset, _)| dataset);
            let rest = dataset.strip_prefix(test_dataset.as_str())?;
            (rest.is_empty() || rest.starts_with('/') || rest.starts_with("-ah_")).then(|| {
                TreeEntry {
                    name: name.to_string(),
                    origin: origin.to_string(),
                    owner: owner.to_string(),
                    branch: branch.to_string(),
                    lease_id: lease_id.to_string(),
                    lifecycle: lifecycle.to_string(),
                }
            })
        })
        .collect()
}

fn is_dataset_or_its_snapshot(name: &str, dataset: &str) -> bool {
    name == dataset || name.strip_prefix(dataset).is_some_and(|rest| rest.starts_with('@'))
}

/// The new test-tree entries the test owns: those of a registered branch (by
/// `ah:branch`), the adopted datasets with their snapshots and origin
/// snapshots, and — transitively — clones of any of them and their snapshots.
fn owned_entries(
    entries: &[TreeEntry],
    before: &std::collections::BTreeSet<String>,
    branches: &[String],
    adopted: &[String],
) -> Vec<String> {
    let new: Vec<&TreeEntry> = entries.iter().filter(|e| !before.contains(&e.name)).collect();
    let mut owned: std::collections::BTreeSet<String> = new
        .iter()
        .filter(|e| {
            branches.contains(&e.branch)
                || adopted.iter().any(|dataset| is_dataset_or_its_snapshot(&e.name, dataset))
        })
        .map(|e| e.name.clone())
        .collect();
    for dataset in adopted {
        if let Some(entry) = new.iter().find(|e| e.name == *dataset) {
            if new.iter().any(|e| e.name == entry.origin) {
                owned.insert(entry.origin.clone());
            }
        }
    }
    loop {
        let grown: Vec<String> = new
            .iter()
            .filter(|e| !owned.contains(&e.name))
            .filter(|e| {
                owned.contains(&e.origin)
                    || e.name.split_once('@').is_some_and(|(dataset, _)| owned.contains(dataset))
            })
            .map(|e| e.name.clone())
            .collect();
        if grown.is_empty() {
            break;
        }
        owned.extend(grown);
    }
    owned.into_iter().collect()
}

/// Destroy `names` through the isolated snapshot daemon, each under its exact
/// `ah:` identity: deepest clones first, each after its own snapshots, then
/// the remaining snapshots. Never by hand and never recursively; anything
/// without a complete identity is left for the failure report.
fn destroy_exact(names: &[String], entries: &[TreeEntry]) -> Result<(), String> {
    if names.is_empty() {
        return Ok(());
    }
    let client =
        ah_fs_snapshots_daemon::client::DaemonClient::with_socket_path(isolated_snapshots_socket());
    let entry = |name: &str| entries.iter().find(|e| e.name == name);
    let policy = |e: &TreeEntry| ah_fs_snapshots_daemon::types::ZfsExactResourcePolicy {
        owner: e.owner.clone().into_bytes(),
        branch: e.branch.clone().into_bytes(),
        lease_id: e.lease_id.clone().into_bytes(),
        lifecycle: e.lifecycle.clone().into_bytes(),
    };
    let mut errors = Vec::new();
    let mut destroy = |name: &str| {
        let Some(e) = entry(name) else { return };
        if [&e.owner, &e.branch, &e.lease_id, &e.lifecycle]
            .iter()
            .any(|v| v.is_empty() || *v == "-")
        {
            errors.push(format!(
                "{name} has no complete ah: identity, so it was not destroyed"
            ));
            return;
        }
        let result = retry_while_busy(|| {
            if !name.contains('@') {
                client.unmount_zfs_exact(name, policy(e)).map_err(|error| error.to_string())?;
            }
            client.delete_zfs_exact(name, policy(e)).map_err(|error| error.to_string())
        });
        if let Err(error) = result {
            errors.push(format!("destroying {name} failed: {error}"));
        }
    };

    let mut filesystems: Vec<&String> = names.iter().filter(|n| !n.contains('@')).collect();
    // A nested clone's name extends its parent's, so longer names are deeper.
    filesystems.sort_by_key(|name| std::cmp::Reverse(name.len()));
    let mut done: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for filesystem in filesystems {
        for snapshot in names.iter().filter(|n| is_dataset_or_its_snapshot(n, filesystem)) {
            if snapshot.contains('@') && done.insert(snapshot.as_str()) {
                destroy(snapshot);
            }
        }
        done.insert(filesystem.as_str());
        destroy(filesystem);
    }
    for snapshot in names.iter().filter(|n| n.contains('@')) {
        if done.insert(snapshot.as_str()) {
            destroy(snapshot);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

fn host_branch_snapshots() -> Vec<String> {
    let test_dataset = zfs_test_dataset();
    let output = Command::new("zfs")
        .args(["list", "-H", "-t", "snapshot", "-o", "name"])
        .stderr(Stdio::piped())
        .reliable_output()
        .unwrap_or_else(|error| panic!("cannot run `zfs list` to guard the host: {error}"));
    assert!(
        output.status.success(),
        "`zfs list` failed, so the host guard cannot see snapshots: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|name| name.contains("@ah_snapshot_branch"))
        .filter(|name| {
            let dataset = name.split_once('@').map_or(*name, |(dataset, _)| dataset);
            !dataset.strip_prefix(test_dataset.as_str()).is_some_and(|rest| {
                rest.is_empty() || rest.starts_with('/') || rest.starts_with("-ah_")
            })
        })
        .map(str::to_string)
        .collect()
}
