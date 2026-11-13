// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The leak GC against a **real** ZFS test dataset and the privileged
//! snapshots daemon (`specs/Task-Resource-Management.md` § "Owner death and the
//! leak GC").
//!
//! Session workspace closures (origin snapshot + clone) are allocated through
//! the daemon exactly as a launch allocates one, and then:
//!
//! - **registered** to an owner process this test starts: while the owner
//!   lives, a sweep keeps the closure; once the owner is `SIGKILL`ed — the
//!   case no teardown handler covers — a sweep destroys the clone and then
//!   its snapshot through the daemon's exact operations, and prunes the
//!   record;
//! - **unattributed** (no record): never destroyed, however old (the clock is
//!   injected: the sweep runs "a year later") — a persistent branch carries
//!   the same `ah:` properties — but reported, and while a process holds the
//!   clone in a private mount namespace the holder is named.
//!
//! Everything a test creates is named by a unique branch and tagged with a
//! unique **test deployment** (`ah:owner`), and its registry is a temporary
//! directory: the sweep can therefore select nothing it did not create, even
//! though the inventory reads the whole host. A guard destroys the closure if
//! a test fails half-way.
//!
//! Needs: `zfs`, the delegated test dataset (`AH_ZFS_TEST_DATASET`, or the
//! repository's `<pool>/AH_test_zfs/test_dataset`), and a snapshots daemon
//! serving it (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`; the machine-wide socket is
//! refused). Without them a test records a tracked skip (ci-skip-tracker) and
//! its log says `SKIPPED`, which is not a pass.

#![cfg(all(unix, feature = "zfs"))]

use ah_fs_snapshots::leak_gc::{
    DaemonZfsDestroyer, Holder, Holders, LedgerNames, Lifecycle, ObjectKind, OwnedObjects,
    OwnerIdentity, OwnerRecord, OwnerRegistry, RetentionPolicy, SweepOutcome, SweepSettings,
    SystemOwnerProbe, SystemZfsQuery, ZfsDestroyer as _, ZfsObject, holders, read_inventory, sweep,
};
use ah_fs_snapshots::resource_provider::zfs_identity::{plan_clone_name, plan_snapshot_name};
use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_fs_snapshots_daemon::types::{ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZfsResourceIdentity};
use ah_process_output::ReliableOutput;
use std::collections::HashSet;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

struct Log {
    path: PathBuf,
    file: std::fs::File,
}

impl Log {
    fn new(test: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/leak_gc_real_zfs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn note(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    fn fail(&mut self, message: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", message.as_ref()));
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{}\nfull log: {} ({size} bytes)",
            message.as_ref(),
            self.path.display()
        );
    }
}

fn zfs_names() -> Option<Vec<String>> {
    let out = Command::new("zfs")
        .args(["list", "-H", "-o", "name", "-t", "filesystem,snapshot"])
        .reliable_output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect())
}

/// The test dataset and daemon socket, or why the test cannot run here.
fn environment() -> Result<(String, String), String> {
    let names = zfs_names().ok_or("zfs is not available")?;
    let dataset = match std::env::var("AH_ZFS_TEST_DATASET").ok().filter(|v| !v.is_empty()) {
        Some(dataset) => dataset,
        None => names
            .iter()
            .find(|name| name.ends_with("AH_test_zfs/test_dataset"))
            .cloned()
            .ok_or("no AH_test_zfs/test_dataset dataset")?,
    };
    if !names.contains(&dataset) {
        return Err(format!("test dataset {dataset} does not exist"));
    }
    let socket = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
        .ok()
        .filter(|socket| !socket.is_empty())
        .ok_or("AH_FS_SNAPSHOTS_DAEMON_SOCKET is not set")?;
    if ah_domain_types::workspace::is_system_wide_snapshots_socket(std::path::Path::new(&socket)) {
        return Err(format!(
            "refusing the machine-wide snapshots daemon socket {socket}"
        ));
    }
    DaemonClient::with_socket_path(&socket)
        .ping()
        .map_err(|error| format!("the snapshots daemon at {socket} does not answer: {error}"))?;
    Ok((dataset, socket))
}

/// One test's real closure: allocated through the daemon, destroyed by the
/// guard on drop unless the test cleared it.
struct Closure {
    dataset: String,
    socket: String,
    deployment: String,
    branch: String,
    snapshot: String,
    clone: String,
    lease_id: String,
    /// No ledger names: the test's objects belong to no ledger.
    ledger: LedgerNames,
    armed: bool,
}

impl Closure {
    fn object(&self, name: &str, kind: ObjectKind) -> ZfsObject {
        ZfsObject {
            name: name.to_string(),
            kind,
            lifecycle: Lifecycle::EphemeralWorkspace,
            owner_tag: self.deployment.clone(),
            branch: self.branch.clone(),
            lease_id: self.lease_id.clone(),
            created: SystemTime::now(),
            used_bytes: None,
            origin: None,
        }
    }

    /// Allocate a snapshot + clone of `dataset` through the daemon under a
    /// unique test deployment.
    fn allocate(dataset: &str, socket: &str, tag: &str, log: &mut Log) -> Self {
        let unique = format!(
            "{tag}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
        );
        let branch = format!("branch-{unique}");
        let mut closure = Self {
            dataset: dataset.to_string(),
            socket: socket.to_string(),
            deployment: format!("ah-leakgc-test-{unique}"),
            snapshot: plan_snapshot_name(dataset, &branch),
            clone: plan_clone_name(dataset, &branch),
            lease_id: format!("zfs-workspace:{branch}"),
            branch,
            ledger: LedgerNames::default(),
            armed: true,
        };
        log.note(format!(
            "dataset={dataset} socket={socket} deployment={} snapshot={} clone={}",
            closure.deployment, closure.snapshot, closure.clone
        ));
        let identity = ZfsResourceIdentity {
            owner: closure.deployment.as_bytes().to_vec(),
            branch: closure.branch.as_bytes().to_vec(),
            lease_id: closure.lease_id.as_bytes().to_vec(),
            lease_expires_epoch: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 24 * 3600,
            lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
        };
        let client = DaemonClient::with_socket_path(socket);
        if let Err(error) =
            client.snapshot_zfs_owned(&closure.dataset, &closure.snapshot, identity.clone())
        {
            closure.armed = false;
            log.fail(format!("snapshot through the daemon: {error}"));
        }
        match client.clone_zfs_owned(&closure.snapshot, &closure.clone, identity) {
            Ok(mount) => log.note(format!("allocated; clone mounted at {mount:?}")),
            Err(error) => log.fail(format!("clone through the daemon: {error}")),
        }
        closure
    }

    fn settings<'a>(&'a self, now: SystemTime, policy: &'a RetentionPolicy) -> SweepSettings<'a> {
        SweepSettings {
            deployment: &self.deployment,
            now,
            policy,
            ledger: &self.ledger,
        }
    }

    /// A real sweep of this test's dataset: real inventory, real holder scan,
    /// destruction through the daemon.
    fn sweep(
        &self,
        registry: &OwnerRegistry,
        now: SystemTime,
        policy: &RetentionPolicy,
        log: &mut Log,
    ) -> SweepOutcome {
        let objects = read_inventory(&SystemZfsQuery, std::slice::from_ref(&self.dataset))
            .unwrap_or_else(|error| log.fail(format!("inventory: {error}")));
        let ours: HashSet<String> = objects
            .iter()
            .filter(|object| object.owner_tag == self.deployment)
            .map(|object| object.name.clone())
            .collect();
        let held: Holders = holders::scan(&ours);
        let destroyer = DaemonZfsDestroyer::with_socket_path(&self.socket);
        let outcome = sweep(
            &objects,
            &held,
            registry,
            &SystemOwnerProbe::default(),
            Some(&destroyer),
            &|name: &str| {
                let one: HashSet<String> = [name.to_string()].into();
                holders::scan(&one).remove(name).unwrap_or_default()
            },
            self.settings(now, policy),
        )
        .unwrap_or_else(|error| log.fail(format!("sweep: {error}")));
        log.note(format!("ours={ours:?}\nheld={held:?}\noutcome={outcome:?}"));
        outcome
    }

    fn ours<'a>(&self, outcome: &'a SweepOutcome) -> Vec<&'a str> {
        outcome
            .destroyed
            .iter()
            .map(String::as_str)
            .filter(|name| *name == self.clone || *name == self.snapshot)
            .collect()
    }

    fn still_listed(&self) -> bool {
        zfs_names()
            .unwrap_or_default()
            .iter()
            .any(|name| *name == self.clone || *name == self.snapshot)
    }
}

impl Drop for Closure {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // A namespace that held the clone releases it asynchronously after its
        // last process exits: retry a busy destroy for a while.
        let destroyer = DaemonZfsDestroyer::with_socket_path(&self.socket);
        let deadline = Instant::now() + Duration::from_secs(30);
        for (name, kind) in [
            (self.clone.clone(), ObjectKind::Clone),
            (self.snapshot.clone(), ObjectKind::Snapshot),
        ] {
            let object = self.object(&name, kind);
            while destroyer.destroy(&object).is_err()
                && zfs_names().unwrap_or_default().contains(&name)
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

fn skip(log: &mut Log, test: &str, reason: &str) {
    log.note(format!("SKIPPED: {reason}"));
    ci_skip_tracker::record_skipped_test(test, reason);
}

#[test]
fn a_sigkilled_owners_workspace_closure_is_destroyed_and_a_live_ones_is_kept() {
    const TEST: &str = "a_sigkilled_owners_workspace_closure_is_destroyed_and_a_live_ones_is_kept";
    let mut log = Log::new("a_sigkilled_owners_workspace_closure_is_destroyed");
    let (dataset, socket) = match environment() {
        Ok(environment) => environment,
        Err(reason) => return skip(&mut log, TEST, &reason),
    };
    let mut closure = Closure::allocate(&dataset, &socket, "leakgc", &mut log);

    // The owner: a process of this test's.
    let mut owner = Command::new("sleep").arg("300").spawn().expect("spawn owner");
    let registry_dir = tempfile::tempdir().expect("registry dir");
    let registry = OwnerRegistry::at(registry_dir.path().join("owners"));
    registry
        .record(&OwnerRecord::new(
            closure.branch.clone(),
            OwnedObjects::SessionWorkspace {
                clone: closure.clone.clone(),
                snapshot: Some(closure.snapshot.clone()),
            },
            OwnerIdentity::of(owner.id()).expect("owner identity"),
        ))
        .expect("record owner");
    let policy = RetentionPolicy {
        dead_owner_grace: Duration::ZERO,
        ..RetentionPolicy::default()
    };

    // 1. The owner lives: nothing is destroyed.
    let outcome = closure.sweep(&registry, SystemTime::now(), &policy, &mut log);
    let ours: Vec<&str> = outcome
        .plan
        .all()
        .filter(|decision| decision.object.owner_tag == closure.deployment)
        .map(|decision| decision.object.name.as_str())
        .collect();
    if ours.len() != 2 {
        log.fail(format!(
            "expected the clone and the snapshot in the inventory, got {ours:?}"
        ));
    }
    if !closure.ours(&outcome).is_empty() {
        log.fail(format!(
            "a live owner's closure was destroyed: {:?}",
            outcome.destroyed
        ));
    }

    // 2. SIGKILL the owner: the next sweep destroys the closure, clone first.
    owner.kill().expect("kill owner");
    owner.wait().expect("reap owner");
    let outcome = closure.sweep(&registry, SystemTime::now(), &policy, &mut log);
    if closure.ours(&outcome) != vec![closure.clone.as_str(), closure.snapshot.as_str()] {
        log.fail(format!(
            "expected the clone then the snapshot destroyed, got {:?} (errors {:?})",
            outcome.destroyed, outcome.errors
        ));
    }
    if closure.still_listed() {
        log.fail("the closure is still listed by zfs after the sweep");
    }
    if registry
        .load_all()
        .expect("registry")
        .0
        .iter()
        .any(|r| r.branch == closure.branch)
    {
        log.fail("the spent owner record was not pruned");
    }
    closure.armed = false;
    log.note("PASSED");
}

/// A process holding the clone in a private mount namespace of its own (a
/// user + mount namespace, as a sandbox makes): it inherits the clone's mount
/// and keeps it after the host unmounts it.
fn spawn_namespace_holder(log: &mut Log) -> Child {
    let mut holder = Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--mount",
            "--propagation",
            "private",
        ])
        .args(["sh", "-c", "echo ready; exec sleep 300"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|error| log.fail(format!("spawn unshare: {error}")));
    // Wait for the namespace to exist (the `ready` line).
    let mut stdout = holder.stdout.take().expect("holder stdout");
    let mut byte = [0u8; 1];
    let _ = std::io::Read::read(&mut stdout, &mut byte);
    holder
}

/// An Agent Harbor workspace closure that no owner record attributes is never
/// destroyed, however old: a persistent branch whose ledger this host cannot
/// read carries exactly the same `ah:` properties. The sweep still reports
/// it, and names the process holding it.
#[test]
fn an_old_unattributed_closure_is_reported_and_never_destroyed() {
    const TEST: &str = "an_old_unattributed_closure_is_reported_and_never_destroyed";
    let mut log = Log::new(TEST);
    let (dataset, socket) = match environment() {
        Ok(environment) => environment,
        Err(reason) => return skip(&mut log, TEST, &reason),
    };
    let closure = Closure::allocate(&dataset, &socket, "leakgc-unattributed", &mut log);
    // No record at all: the registry is empty.
    let registry_dir = tempfile::tempdir().expect("registry dir");
    let registry = OwnerRegistry::at(registry_dir.path().join("owners"));
    let policy = RetentionPolicy::default();
    // A year later.
    let later = SystemTime::now() + Duration::from_secs(365 * 86_400);

    let unregistered = |outcome: &SweepOutcome| -> Vec<String> {
        outcome
            .plan
            .keep
            .iter()
            .filter(|d| d.object.owner_tag == closure.deployment)
            .filter(|d| d.reason.contains("never collected automatically"))
            .map(|d| d.object.name.clone())
            .collect()
    };

    // 1. Old and held in a private mount namespace: kept, holder named.
    let mut holder = spawn_namespace_holder(&mut log);
    let holder_pid = holder.id() as i32;
    let outcome = closure.sweep(&registry, later, &policy, &mut log);
    let named: Vec<&Holder> = outcome
        .held
        .iter()
        .filter(|held| held.name == closure.clone)
        .flat_map(|held| held.holders.iter())
        .collect();
    let held_by_holder = named.iter().any(|h| h.pid == holder_pid);
    let destroyed_while_held = closure.ours(&outcome);
    let _ = holder.kill();
    let _ = holder.wait();
    if !destroyed_while_held.is_empty() {
        log.fail(format!(
            "a held unattributed closure was destroyed: {destroyed_while_held:?}"
        ));
    }
    if !held_by_holder {
        log.fail(format!(
            "the namespace holder pid {holder_pid} was not named among {named:?}"
        ));
    }

    // 2. Old and free: still never destroyed, and reported as such.
    let outcome = closure.sweep(&registry, later, &policy, &mut log);
    if !closure.ours(&outcome).is_empty() {
        log.fail(format!(
            "an unattributed workspace closure was destroyed: {:?}",
            outcome.destroyed
        ));
    }
    let mut reported = unregistered(&outcome);
    reported.sort();
    let mut expected = vec![closure.clone.clone(), closure.snapshot.clone()];
    expected.sort();
    if reported != expected {
        log.fail(format!(
            "expected both closure members reported as never collected, got {reported:?}"
        ));
    }
    if !closure.still_listed() {
        log.fail("the unattributed closure disappeared");
    }
    // The guard destroys the closure on drop.
    log.note("PASSED");
}
