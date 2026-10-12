// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Daemon-supervised FUSE hosts serving branches of durable snapshots
//! (`specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md` § 4,
//! "Durable-snapshot hosts").
//!
//! One `agentharborfs-fuse-host` per durable snapshot, started on the first
//! request for a branch of it, as the calling user (unprivileged FUSE). The
//! host's overlay lower is the snapshot's read-only directory, its upper
//! layer a leased session backstore of its own. Every request is a new
//! copy-on-write branch of the untouched lower, returned as
//! `<mount>/branches/<branch-id>`. Hosts whose last branch was released are
//! stopped after an idle timeout; nothing about a host survives the
//! supervisor, and a new supervisor first stops and unmounts whatever a
//! previous one left behind.
//!
//! The supervisor knows durable snapshots, hosts and branches only.

use crate::agentharborfs::ControlClient;
use agentharborfs_cas::durable::{DurableSnapshotLease, DurableSnapshotStore};
use agentharborfs_core::session_backstore::{SessionBackstore, sweep_stale_sessions};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MOUNTS_DIR: &str = "mounts";
const BACKSTORES_DIR: &str = "backstores";
const LOGS_DIR: &str = "logs";
const PID_SUFFIX: &str = ".pid";
const HOST_START_TIMEOUT: Duration = Duration::from_secs(60);
const HOST_STOP_TIMEOUT: Duration = Duration::from_secs(30);

/// Where a supervisor keeps its state and which host binary it runs.
#[derive(Debug, Clone)]
pub struct DurableHostConfig {
    /// The durable snapshot store.
    pub store_root: PathBuf,
    /// The supervisor's own state: mount points, session backstores, logs.
    /// Owned by exactly one supervisor at a time.
    pub state_dir: PathBuf,
    /// The `agentharborfs-fuse-host` binary.
    pub host_binary: PathBuf,
    /// How long a host with no branches stays up before it is stopped.
    pub idle_timeout: Duration,
}

/// A branch of a durable snapshot, served by a supervised host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableBranch {
    /// The durable snapshot it was branched from.
    pub snapshot_id: String,
    /// The branch identifier inside its host.
    pub branch_id: String,
    /// The branch's root directory.
    pub path: PathBuf,
}

/// What a new supervisor cleaned up after a previous one.
#[derive(Debug, Default)]
pub struct RecoveryReport {
    /// Hosts of a previous supervisor that were still running and were stopped.
    pub stopped_hosts: usize,
    /// Mount points that were unmounted and removed.
    pub removed_mounts: usize,
    /// Session backstores reclaimed by the sweep.
    pub reclaimed_backstores: usize,
    /// Staging directories of interrupted freezes that were removed.
    pub removed_staging: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum DurableHostError {
    #[error("durable snapshot {0} is not in the store")]
    UnknownSnapshot(String),
    #[error("branch {branch} of {snapshot} is not served by this supervisor")]
    UnknownBranch { snapshot: String, branch: String },
    #[error("AgentHarborFS host for {snapshot} failed: {message}")]
    Host { snapshot: String, message: String },
    #[error(transparent)]
    Io(#[from] io::Error),
}

pub type Result<T> = std::result::Result<T, DurableHostError>;

struct Host {
    child: Child,
    mount: PathBuf,
    pid_file: PathBuf,
    control: ControlClient,
    base_snapshot: String,
    branches: BTreeSet<String>,
    idle_since: Option<Instant>,
    // Dropped after the host has exited (see `stop`), in this order.
    backstore: Option<SessionBackstore>,
    _lease: DurableSnapshotLease,
}

/// Supervises one FUSE host per durable snapshot in use.
pub struct DurableHostSupervisor {
    config: DurableHostConfig,
    store: DurableSnapshotStore,
    hosts: Mutex<HashMap<String, Host>>,
}

impl DurableHostSupervisor {
    /// Open the store, clean up after any previous supervisor of
    /// `config.state_dir`, and return a supervisor with no hosts running.
    pub fn start(config: DurableHostConfig) -> Result<(Self, RecoveryReport)> {
        let store = DurableSnapshotStore::open(&config.store_root)?;
        for dir in [MOUNTS_DIR, BACKSTORES_DIR, LOGS_DIR] {
            fs::create_dir_all(config.state_dir.join(dir))?;
        }
        let report = recover(&config, &store)?;
        Ok((
            Self {
                config,
                store,
                hosts: Mutex::new(HashMap::new()),
            },
            report,
        ))
    }

    /// The durable snapshot store this supervisor serves.
    pub fn store(&self) -> &DurableSnapshotStore {
        &self.store
    }

    /// A new copy-on-write branch of durable snapshot `snapshot_id`,
    /// starting its host if none is running.
    pub fn branch(&self, snapshot_id: &str) -> Result<DurableBranch> {
        let mut hosts = self.lock_hosts();
        if !hosts.contains_key(snapshot_id) {
            let host = self.start_host(snapshot_id)?;
            hosts.insert(snapshot_id.to_string(), host);
        }
        let host = hosts.get_mut(snapshot_id).expect("inserted above");
        let created = host
            .control
            .branch_create(&host.base_snapshot, None)
            .map_err(|err| host_error(snapshot_id, format!("branch_create: {err}")))?;
        host.branches.insert(created.id.clone());
        host.idle_since = None;
        Ok(DurableBranch {
            snapshot_id: snapshot_id.to_string(),
            path: host.mount.join("branches").join(&created.id),
            branch_id: created.id,
        })
    }

    /// Delete `branch` and its copy-on-write state. Its host stays up until
    /// [`Self::reap_idle`] finds it idle for longer than the idle timeout.
    pub fn release(&self, branch: &DurableBranch) -> Result<()> {
        let mut hosts = self.lock_hosts();
        let unknown = || DurableHostError::UnknownBranch {
            snapshot: branch.snapshot_id.clone(),
            branch: branch.branch_id.clone(),
        };
        let host = hosts.get_mut(&branch.snapshot_id).ok_or_else(unknown)?;
        if !host.branches.contains(&branch.branch_id) {
            return Err(unknown());
        }
        host.control
            .branch_delete(&branch.branch_id)
            .map_err(|err| host_error(&branch.snapshot_id, format!("branch_delete: {err}")))?;
        host.branches.remove(&branch.branch_id);
        if host.branches.is_empty() {
            host.idle_since = Some(Instant::now());
        }
        Ok(())
    }

    /// Stop every host that has had no branch for longer than the idle
    /// timeout. Returns the snapshots whose hosts were stopped.
    pub fn reap_idle(&self) -> Vec<String> {
        let mut hosts = self.lock_hosts();
        let idle: Vec<String> = hosts
            .iter()
            .filter(|(_, host)| {
                host.idle_since.is_some_and(|since| since.elapsed() >= self.config.idle_timeout)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &idle {
            if let Some(host) = hosts.remove(id) {
                stop(host, id);
            }
        }
        idle
    }

    /// The snapshots whose hosts are running.
    pub fn running_hosts(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.lock_hosts().keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Stop every host. Also runs on drop.
    pub fn shutdown(&self) {
        let mut hosts = self.lock_hosts();
        for (id, host) in hosts.drain() {
            stop(host, &id);
        }
    }

    fn lock_hosts(&self) -> std::sync::MutexGuard<'_, HashMap<String, Host>> {
        self.hosts.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn start_host(&self, snapshot_id: &str) -> Result<Host> {
        let snapshot = self
            .store
            .get(snapshot_id)?
            .ok_or_else(|| DurableHostError::UnknownSnapshot(snapshot_id.to_string()))?;
        let lease = self.store.acquire(snapshot_id)?;
        let tag = short_tag(snapshot_id);
        let backstore = SessionBackstore::create_in(
            &self.config.state_dir.join(BACKSTORES_DIR),
            &format!("{tag}.host-"),
        )?;
        let name = backstore
            .root()
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&tag)
            .to_string();
        let mount = self.config.state_dir.join(MOUNTS_DIR).join(&name);
        fs::create_dir_all(&mount)?;
        let pid_file = self.config.state_dir.join(MOUNTS_DIR).join(format!("{name}{PID_SUFFIX}"));
        let log =
            fs::File::create(self.config.state_dir.join(LOGS_DIR).join(format!("{name}.log")))?;

        let mut command = Command::new(&self.config.host_binary);
        command
            .arg("--workspace-root")
            .arg(&snapshot.path)
            .arg("--overlay-lower-root")
            .arg(&snapshot.path)
            .arg("--overlay-lower-lease")
            .arg(lease.path())
            .arg("--backstore-root")
            .arg(backstore.root())
            .arg("--backstore-lease")
            .arg(backstore.lease_path())
            .arg(&mount)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .process_group(0);
        let mut child = command.spawn()?;
        fs::write(&pid_file, child.id().to_string())?;

        let control_path = mount.join(".agentharborfs").join("control");
        let deadline = Instant::now() + HOST_START_TIMEOUT;
        let control = loop {
            if let Some(status) = child.try_wait()? {
                let _ = fs::remove_file(&pid_file);
                let _ = fs::remove_dir(&mount);
                return Err(host_error(
                    snapshot_id,
                    format!(
                        "host exited with {status} before mounting (log in {})",
                        self.log_dir().display()
                    ),
                ));
            }
            if is_mounted(&mount) {
                if let Ok(control) = ControlClient::new(control_path.clone()) {
                    break control;
                }
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                unmount_lazy(&mount);
                let _ = fs::remove_file(&pid_file);
                let _ = fs::remove_dir(&mount);
                return Err(host_error(
                    snapshot_id,
                    "host did not mount in time".to_string(),
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let base_snapshot = match control.snapshot_create(Some("durable-lower"), None) {
            Ok(record) => record.id,
            Err(err) => {
                let host = Host {
                    child,
                    mount,
                    pid_file,
                    control,
                    base_snapshot: String::new(),
                    branches: BTreeSet::new(),
                    idle_since: None,
                    backstore: Some(backstore),
                    _lease: lease,
                };
                stop(host, snapshot_id);
                return Err(host_error(snapshot_id, format!("snapshot_create: {err}")));
            }
        };
        tracing::info!(
            snapshot = snapshot_id,
            mount = %mount.display(),
            pid = child.id(),
            "started AgentHarborFS host for durable snapshot"
        );
        Ok(Host {
            child,
            mount,
            pid_file,
            control,
            base_snapshot,
            branches: BTreeSet::new(),
            idle_since: None,
            backstore: Some(backstore),
            _lease: lease,
        })
    }

    fn log_dir(&self) -> PathBuf {
        self.config.state_dir.join(LOGS_DIR)
    }
}

impl Drop for DurableHostSupervisor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn host_error(snapshot: &str, message: String) -> DurableHostError {
    DurableHostError::Host {
        snapshot: snapshot.to_string(),
        message,
    }
}

/// A short, filesystem-friendly tag for a snapshot id.
fn short_tag(snapshot_id: &str) -> String {
    let hash = snapshot_id.rsplit(':').next().unwrap_or(snapshot_id);
    format!("durable-{}", &hash[..hash.len().min(16)])
}

/// Unmount cleanly, wait for the host to exit (killing it if it does not),
/// then tear down its session backstore, release the snapshot lease and
/// remove the mount point.
fn stop(mut host: Host, snapshot_id: &str) {
    let unmounted = Command::new(fusermount())
        .arg("-u")
        .arg(&host.mount)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !unmounted {
        unmount_lazy(&host.mount);
    }
    let deadline = Instant::now() + HOST_STOP_TIMEOUT;
    loop {
        match host.child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                tracing::warn!(
                    snapshot = snapshot_id,
                    "AgentHarborFS host did not exit; killing it"
                );
                let _ = host.child.kill();
                let _ = host.child.wait();
                break;
            }
        }
    }
    if let Some(backstore) = host.backstore.take() {
        let outcome = backstore.close();
        tracing::debug!(
            snapshot = snapshot_id,
            ?outcome,
            "closed host session backstore"
        );
    }
    let _ = fs::remove_file(&host.pid_file);
    let _ = fs::remove_dir(&host.mount);
    tracing::info!(
        snapshot = snapshot_id,
        "stopped AgentHarborFS host for durable snapshot"
    );
}

/// Clean up whatever a previous supervisor of the same state directory
/// left: stop its hosts, unmount and remove its mount points, sweep its
/// session backstores, and remove interrupted freezes.
fn recover(config: &DurableHostConfig, store: &DurableSnapshotStore) -> Result<RecoveryReport> {
    let mut report = RecoveryReport::default();
    let mounts = config.state_dir.join(MOUNTS_DIR);
    let host_binary = fs::canonicalize(&config.host_binary).unwrap_or(config.host_binary.clone());
    for entry in fs::read_dir(&mounts)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        if let Some(stem) = name.strip_suffix(PID_SUFFIX) {
            if let Some(pid) =
                fs::read_to_string(&path).ok().and_then(|s| s.trim().parse::<i32>().ok())
            {
                // Only a process that is still that host binary: the pid
                // may have been reused.
                let exe = fs::read_link(format!("/proc/{pid}/exe")).ok();
                if exe.as_deref() == Some(host_binary.as_path()) {
                    // SAFETY: plain kill(2) on a pid we just identified.
                    unsafe { libc::kill(pid, libc::SIGTERM) };
                    wait_for_exit(pid, HOST_STOP_TIMEOUT);
                    report.stopped_hosts += 1;
                }
            }
            let mount = mounts.join(stem);
            if mount.exists() {
                unmount_lazy(&mount);
            }
            let _ = fs::remove_file(&path);
        }
    }
    for entry in fs::read_dir(&mounts)? {
        let path = entry?.path();
        // Unmount first: stat on the mount point of a dead host fails.
        unmount_lazy(&path);
        if fs::remove_dir(&path).is_ok() {
            report.removed_mounts += 1;
        }
    }
    let backstores = config.state_dir.join(BACKSTORES_DIR);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let sweep = sweep_stale_sessions(&backstores);
        report.reclaimed_backstores += sweep.reclaimed.len();
        // A just-stopped host's locks are released asynchronously.
        if sweep.live.is_empty() || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    report.removed_staging = store.sweep_staging()?;
    Ok(report)
}

fn wait_for_exit(pid: i32, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while is_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if is_alive(pid) {
        // SAFETY: as above.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        wait_until_dead(pid, Duration::from_secs(5));
    }
}

fn wait_until_dead(pid: i32, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while is_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Running (a zombie, exited but not yet reaped, counts as gone).
fn is_alive(pid: i32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(") ")
            .and_then(|(_, rest)| rest.chars().next())
            .is_some_and(|state| state != 'Z' && state != 'X'),
        Err(_) => false,
    }
}

fn is_mounted(path: &Path) -> bool {
    let Ok(mounts) = fs::read_to_string("/proc/self/mounts") else {
        return false;
    };
    let target = path.to_string_lossy();
    mounts.lines().any(|line| {
        line.split_whitespace()
            .nth(1)
            .map(|field| field.replace("\\040", " ") == target.as_ref())
            .unwrap_or(false)
    })
}

fn fusermount() -> &'static str {
    [
        "/run/wrappers/bin/fusermount3",
        "/usr/bin/fusermount3",
        "/bin/fusermount3",
    ]
    .into_iter()
    .find(|p| Path::new(p).exists())
    .unwrap_or("fusermount3")
}

fn unmount_lazy(mount: &Path) {
    if is_mounted(mount) {
        let _ = Command::new(fusermount())
            .args(["-u", "-z"])
            .arg(mount)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}
