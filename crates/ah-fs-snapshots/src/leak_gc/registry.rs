// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **owner registry**: which process owns which Agent Harbor ZFS object.
//!
//! ZFS user properties say that an object is Agent Harbor's (`ah:owner`,
//! `ah:branch`, `ah:lease-id`, `ah:lifecycle`), but not which *process* it
//! belongs to, so the substrate alone can never prove that an object's owner
//! is gone. The resource-intent ledger can, but only for the ledger that
//! allocated the object, and that ledger is often a test daemon's temporary
//! database that is deleted with the test — which is exactly how leaked branch
//! closures became unreclaimable
//! (`issues/2026-10-25-a-killed-sandbox-job-leaves-its-branch-closure-running-for-days.org`).
//!
//! The registry closes that gap. When a process takes ownership of a
//! session-owned workspace closure (the launcher hands it to its owner-liveness
//! worker) or of a retained snapshot, it writes one small record naming the
//! objects and the owner's exact process identity: pid, kernel start time and
//! boot id. The record lives in a per-user directory that does **not** depend
//! on `HOME`, `AH_HOME` or the daemon database, so a test that isolates those
//! still registers into the host's registry, and the record survives a reboot
//! (after which every owner it names is provably dead).
//!
//! A record is evidence, never authority by itself: the leak GC destroys an
//! object only when the record names that exact object, the substrate's local
//! AH properties agree with it, and the named owner is provably dead
//! ([`super::policy`]). Objects with no record are never destroyed by the GC;
//! `ah health` reports them for an operator.
//!
//! Spec: `specs/Task-Resource-Management.md` § "Owner death and the leak GC".

use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Overrides the registry directory. Tests use it to keep their records apart
/// from the host's; production never sets it.
pub const OWNER_REGISTRY_DIR_ENV: &str = "AH_ZFS_OWNER_REGISTRY_DIR";

/// Version of the record format written by this build.
const RECORD_VERSION: u32 = 1;

/// The exact identity of a process: pid, start time in kernel ticks since
/// boot, the boot it ran in, and the PID and time namespaces those numbers
/// were read in. Paired, pid and start time distinguish a process from a later
/// one that reused its pid; the boot id makes the pair meaningful across
/// reboots (a record from another boot names a dead owner); the namespaces
/// make it meaningful at all: a pid read inside a container or a sandbox's PID
/// namespace names a different process (or none) in the GC's namespace, and
/// `/proc/<pid>/stat`'s start time can be offset by the reader's time namespace,
/// so a record written in another namespace can never prove its owner dead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerIdentity {
    /// The owner's pid, as the record's writer saw it.
    pub pid: u32,
    /// Its start time (`/proc/<pid>/stat` field 22 on Linux).
    pub start_ticks: u64,
    /// `/proc/sys/kernel/random/boot_id` when the record was written.
    pub boot_id: Option<String>,
    /// The writer's PID and time namespaces (`/proc/self/ns/{pid,time}`
    /// link targets), in which `pid` and `start_ticks` were read. `None`
    /// (off Linux, or unreadable) makes liveness unknowable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespaces: Option<String>,
}

impl OwnerIdentity {
    /// The identity of a running process, or `None` when it cannot be read
    /// (it exited, is a zombie, or its state is hidden).
    pub fn of(pid: u32) -> Option<Self> {
        let signed = i32::try_from(pid).ok()?;
        let stat = ah_proc_contain::walk::read_stat(signed)?;
        if stat.zombie {
            return None;
        }
        Some(Self {
            pid,
            start_ticks: stat.start,
            boot_id: current_boot_id(),
            namespaces: current_namespaces(),
        })
    }

    /// This process's own identity.
    pub fn current() -> Option<Self> {
        Self::of(std::process::id())
    }
}

/// This process's PID and time namespaces, as one comparable string
/// (`pid:[4026531836] time:[4026531834]`), or `None` off Linux or when the
/// PID namespace cannot be read. A kernel without time namespaces (before
/// 5.6) has no `time` link; it then reads as `time:-`.
/// See <https://man7.org/linux/man-pages/man7/namespaces.7.html>.
pub fn current_namespaces() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let link = |name: &str| {
            std::fs::read_link(format!("/proc/self/ns/{name}"))
                .ok()
                .map(|target| target.to_string_lossy().into_owned())
        };
        let pid = link("pid")?;
        let time = link("time").unwrap_or_else(|| "time:-".to_string());
        Some(format!("{pid} {time}"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// The running boot's id, or `None` off Linux or when it cannot be read.
pub fn current_boot_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// The objects one record claims.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum OwnedObjects {
    /// A session-owned workspace: a clone and, for a fresh branch, the private
    /// origin snapshot it was cloned from. Owner death authorizes teardown
    /// (`specs/Task-Resource-Management.md` § "Owner death and the leak GC").
    SessionWorkspace {
        /// The clone dataset.
        clone: String,
        /// Its private origin snapshot, when the closure owns one.
        snapshot: Option<String>,
    },
    /// A retained (time-travel) snapshot. Its owner is the process that took
    /// it, which usually exits at once; retention is by age and count.
    RetainedSnapshot {
        /// The snapshot.
        snapshot: String,
    },
    /// A persistent workspace (a user branch, or a session workspace promoted
    /// to outlive its owner). Recorded only so that the GC knows it is
    /// Agent Harbor's and **never** collects it: only an explicit removal
    /// (`ah branch rm`) may.
    PersistentWorkspace {
        /// The clone dataset.
        clone: String,
        /// Its private origin snapshot, when the closure owns one.
        snapshot: Option<String>,
    },
}

impl OwnedObjects {
    /// Every object name the record claims.
    pub fn names(&self) -> Vec<&str> {
        match self {
            Self::SessionWorkspace { clone, snapshot }
            | Self::PersistentWorkspace { clone, snapshot } => {
                let mut names = vec![clone.as_str()];
                if let Some(snapshot) = snapshot {
                    names.push(snapshot.as_str());
                }
                names
            }
            Self::RetainedSnapshot { snapshot } => vec![snapshot.as_str()],
        }
    }

    /// Whether the record claims `name`.
    pub fn claims(&self, name: &str) -> bool {
        self.names().contains(&name)
    }
}

/// One registry record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerRecord {
    /// Record format version.
    pub version: u32,
    /// The `ah:branch` every claimed object carries.
    pub branch: String,
    /// The objects.
    pub objects: OwnedObjects,
    /// The owning process.
    pub owner: OwnerIdentity,
    /// When the record was written (Unix seconds).
    pub recorded_at_epoch: i64,
}

impl OwnerRecord {
    /// A record for `objects` of `branch`, owned by `owner`, written now.
    pub fn new(branch: impl Into<String>, objects: OwnedObjects, owner: OwnerIdentity) -> Self {
        Self {
            version: RECORD_VERSION,
            branch: branch.into(),
            objects,
            owner,
            recorded_at_epoch: chrono::Utc::now().timestamp(),
        }
    }
}

/// Why the registry could not be used.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    /// An I/O failure, with what was being done.
    #[error("{context}: {source}")]
    Io {
        /// What failed.
        context: String,
        /// The error.
        source: std::io::Error,
    },
    /// The directory exists but is not one this user may trust (a symlink,
    /// another user's, or writable by others).
    #[error("refusing owner registry {path}: {reason}")]
    Untrusted {
        /// The directory.
        path: PathBuf,
        /// Why.
        reason: String,
    },
    /// A record could not be encoded.
    #[error("cannot encode owner record: {0}")]
    Encode(#[from] serde_json::Error),
}

fn io_error(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> RegistryError {
    let context = context.into();
    move |source| RegistryError::Io { context, source }
}

/// The per-user owner registry directory.
#[derive(Debug, Clone)]
pub struct OwnerRegistry {
    dir: PathBuf,
}

/// A record that could not be read, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableRecord {
    /// The file.
    pub path: PathBuf,
    /// Why it was skipped.
    pub reason: String,
}

impl OwnerRegistry {
    /// The registry at `dir` (created on first write).
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The host's registry for this user: [`OWNER_REGISTRY_DIR_ENV`] when set,
    /// otherwise `/var/tmp/agent-harbor-zfs-owners-<uid>`.
    ///
    /// `/var/tmp` because the location must be the same for every Agent
    /// Harbor process of this user whatever `HOME`/`AH_HOME`/`XDG_*` they
    /// were given, and must survive a reboot. The directory is created 0700
    /// and verified before use ([`Self::ensure_dir`]), so the world-writable
    /// parent cannot be used to plant records.
    pub fn default_location() -> Self {
        if let Some(dir) = std::env::var_os(OWNER_REGISTRY_DIR_ENV).filter(|dir| !dir.is_empty()) {
            return Self::at(PathBuf::from(dir));
        }
        // SAFETY: `geteuid` is a thread-safe libc query.
        let uid = unsafe { libc::geteuid() };
        Self::at(PathBuf::from(format!(
            "/var/tmp/agent-harbor-zfs-owners-{uid}"
        )))
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Create the directory if needed and verify it is this user's alone: a
    /// real directory (not a symlink), owned by the effective uid, with no
    /// group or other access.
    fn ensure_dir(&self) -> Result<(), RegistryError> {
        use std::os::unix::fs::DirBuilderExt as _;
        match std::fs::DirBuilder::new().mode(0o700).recursive(false).create(&self.dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // A test override may name a nested directory.
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .recursive(true)
                    .create(&self.dir)
                    .map_err(io_error(format!(
                        "create owner registry {}",
                        self.dir.display()
                    )))?;
            }
            Err(error) => {
                return Err(RegistryError::Io {
                    context: format!("create owner registry {}", self.dir.display()),
                    source: error,
                });
            }
        }
        self.verify_dir()
    }

    fn verify_dir(&self) -> Result<(), RegistryError> {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = std::fs::symlink_metadata(&self.dir).map_err(io_error(format!(
            "inspect owner registry {}",
            self.dir.display()
        )))?;
        let untrusted = |reason: &str| RegistryError::Untrusted {
            path: self.dir.clone(),
            reason: reason.to_string(),
        };
        if !metadata.file_type().is_dir() {
            return Err(untrusted("not a directory (or a symlink)"));
        }
        // SAFETY: `geteuid` is a thread-safe libc query.
        if metadata.uid() != unsafe { libc::geteuid() } {
            return Err(untrusted("owned by another user"));
        }
        if metadata.mode() & 0o077 != 0 {
            return Err(untrusted("accessible to other users"));
        }
        Ok(())
    }

    /// The file a branch's record lives in. Branch ids are validated R3 names
    /// already; anything outside the portable alphabet is replaced anyway, so
    /// a record can never be written outside the directory.
    fn path_for(&self, branch: &str) -> PathBuf {
        let mut name: String = branch
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if name.is_empty() || name.starts_with('.') {
            name.insert(0, 'b');
        }
        self.dir.join(format!("{name}.json"))
    }

    /// Write (or replace) the record for `record.branch`, atomically.
    pub fn record(&self, record: &OwnerRecord) -> Result<PathBuf, RegistryError> {
        self.ensure_dir()?;
        let path = self.path_for(&record.branch);
        let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
        let bytes = serde_json::to_vec_pretty(record)?;
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(io_error(format!("write owner record {}", tmp.display())))?;
            file.write_all(&bytes)
                .map_err(io_error(format!("write owner record {}", tmp.display())))?;
        }
        std::fs::rename(&tmp, &path).map_err(|source| {
            let _ = std::fs::remove_file(&tmp);
            RegistryError::Io {
                context: format!("publish owner record {}", path.display()),
                source,
            }
        })?;
        Ok(path)
    }

    /// Remove the record for `branch`. A missing record is not an error.
    pub fn remove(&self, branch: &str) -> Result<(), RegistryError> {
        match std::fs::remove_file(self.path_for(branch)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(RegistryError::Io {
                context: format!("remove owner record for {branch}"),
                source: error,
            }),
        }
    }

    /// Remove every record that claims any of `names`. Used by a teardown that
    /// knows its objects (from a cleanup token) but not the branch id.
    /// Returns how many records were removed.
    pub fn remove_claiming(&self, names: &[String]) -> Result<usize, RegistryError> {
        let (records, _) = self.load_all()?;
        let mut removed = 0;
        for record in records {
            if names.iter().any(|name| record.objects.claims(name)) {
                self.remove(&record.branch)?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Every readable record, plus the files that were skipped and why. A
    /// missing directory is an empty registry. A directory that exists but
    /// cannot be trusted is an error: its records must not be acted on.
    pub fn load_all(&self) -> Result<(Vec<OwnerRecord>, Vec<UnreadableRecord>), RegistryError> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((Vec::new(), Vec::new()));
            }
            Err(error) => {
                return Err(RegistryError::Io {
                    context: format!("list owner registry {}", self.dir.display()),
                    source: error,
                });
            }
        };
        self.verify_dir()?;
        let mut records = Vec::new();
        let mut unreadable = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io_error(format!(
                "list owner registry {}",
                self.dir.display()
            )))?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            match std::fs::read(&path).map_err(|error| error.to_string()).and_then(|bytes| {
                serde_json::from_slice::<OwnerRecord>(&bytes).map_err(|error| error.to_string())
            }) {
                Ok(record) if record.version == RECORD_VERSION => records.push(record),
                Ok(record) => unreadable.push(UnreadableRecord {
                    path,
                    reason: format!("unsupported record version {}", record.version),
                }),
                Err(reason) => unreadable.push(UnreadableRecord { path, reason }),
            }
        }
        records.sort_by(|a, b| a.branch.cmp(&b.branch));
        Ok((records, unreadable))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> OwnerIdentity {
        OwnerIdentity {
            pid: 4242,
            start_ticks: 77,
            boot_id: Some("boot-a".to_string()),
            namespaces: None,
        }
    }

    fn workspace(branch: &str) -> OwnerRecord {
        OwnerRecord::new(
            branch,
            OwnedObjects::SessionWorkspace {
                clone: format!("tank/ws-ah_branch_{branch}"),
                snapshot: Some(format!("tank/ws@ah_snapshot_{branch}")),
            },
            owner(),
        )
    }

    #[test]
    fn records_round_trip_and_are_private_to_the_user() {
        use std::os::unix::fs::MetadataExt as _;
        let root = tempfile::tempdir().unwrap();
        let registry = OwnerRegistry::at(root.path().join("registry"));
        let path = registry.record(&workspace("branch-1")).unwrap();
        assert_eq!(
            std::fs::metadata(registry.dir()).unwrap().mode() & 0o777,
            0o700
        );
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let (records, unreadable) = registry.load_all().unwrap();
        assert!(unreadable.is_empty(), "{unreadable:?}");
        assert_eq!(records, vec![workspace("branch-1")]);
    }

    #[test]
    fn a_missing_registry_is_empty_and_removal_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let registry = OwnerRegistry::at(root.path().join("absent"));
        assert_eq!(registry.load_all().unwrap().0, Vec::new());
        registry.remove("branch-x").unwrap();
    }

    #[test]
    fn remove_claiming_drops_only_records_naming_the_objects() {
        let root = tempfile::tempdir().unwrap();
        let registry = OwnerRegistry::at(root.path().join("registry"));
        registry.record(&workspace("branch-1")).unwrap();
        registry.record(&workspace("branch-2")).unwrap();
        let removed =
            registry.remove_claiming(&["tank/ws-ah_branch_branch-2".to_string()]).unwrap();
        assert_eq!(removed, 1);
        let branches: Vec<String> =
            registry.load_all().unwrap().0.into_iter().map(|record| record.branch).collect();
        assert_eq!(branches, vec!["branch-1".to_string()]);
    }

    #[test]
    fn a_registry_open_to_others_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("registry");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let registry = OwnerRegistry::at(&dir);
        assert!(matches!(
            registry.record(&workspace("branch-1")),
            Err(RegistryError::Untrusted { .. })
        ));
        assert!(matches!(
            registry.load_all(),
            Err(RegistryError::Untrusted { .. })
        ));
    }

    #[test]
    fn a_symlinked_registry_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(matches!(
            OwnerRegistry::at(&link).record(&workspace("branch-1")),
            Err(RegistryError::Untrusted { .. })
        ));
    }

    #[test]
    fn hostile_branch_names_stay_inside_the_directory() {
        let root = tempfile::tempdir().unwrap();
        let registry = OwnerRegistry::at(root.path().join("registry"));
        let path = registry.record(&workspace("../../etc/passwd")).unwrap();
        assert_eq!(path.parent(), Some(registry.dir()));
        let path = registry.record(&workspace(".hidden")).unwrap();
        assert_eq!(path.parent(), Some(registry.dir()));
        assert!(!path.file_name().unwrap().to_string_lossy().starts_with('.'));
    }

    #[test]
    fn corrupt_and_future_records_are_skipped_not_trusted() {
        let root = tempfile::tempdir().unwrap();
        let registry = OwnerRegistry::at(root.path().join("registry"));
        registry.record(&workspace("branch-1")).unwrap();
        std::fs::write(registry.dir().join("broken.json"), b"{not json").unwrap();
        let mut future = workspace("branch-9");
        future.version = 99;
        std::fs::write(
            registry.dir().join("branch-9.json"),
            serde_json::to_vec(&future).unwrap(),
        )
        .unwrap();
        let (records, unreadable) = registry.load_all().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(unreadable.len(), 2, "{unreadable:?}");
    }

    #[test]
    fn the_current_process_has_an_identity() {
        let me = OwnerIdentity::current().expect("own identity");
        assert_eq!(me.pid, std::process::id());
        assert!(me.start_ticks > 0);
    }
}
