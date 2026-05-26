// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem-backed activation store for daemon hot upgrades.
//!
//! The store owns side-by-side managed payloads under `versions/`, exposes a
//! stable `current` pointer for new process starts, and records live runtime
//! payload references in JSON manifests. Cleanup is deliberately conservative:
//! it refuses to remove any managed version or external root that is still
//! mentioned by a live reference manifest.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

const CURRENT_POINTER: &str = "current";
const CURRENT_JSON: &str = "current.json";
const LIVE_REFERENCES: &str = "live-references";
const STAGING: &str = ".staging";
const VERSION_ROOTS: &str = "versions";
const SCHEMA_VERSION: u32 = 1;

static NONCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct VersionId(String);

impl VersionId {
    pub fn new(value: impl Into<String>) -> Result<Self, ActivationStoreError> {
        let value = value.into();
        let invalid = value.is_empty()
            || value == "."
            || value == ".."
            || value.contains('/')
            || value.contains('\\')
            || value.contains('\0');
        if invalid {
            return Err(ActivationStoreError::InvalidVersionId(value));
        }

        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for VersionId {
    type Error = ActivationStoreError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl std::fmt::Display for VersionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug)]
pub struct ActivationStore {
    root: PathBuf,
}

#[derive(Clone, Debug)]
pub struct ImmutableLiveReferenceRecord {
    pub reference_id: String,
    pub kind: LiveReferenceKind,
    pub pid: u32,
    pub channel: String,
    pub root: PathBuf,
    pub gc_root: Option<PathBuf>,
    pub metadata: BTreeMap<String, String>,
}

impl ActivationStore {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, ActivationStoreError> {
        let root = root.into();
        create_dir_all(&root)?;
        create_dir_all(&root.join(VERSION_ROOTS))?;
        create_dir_all(&root.join(STAGING))?;
        create_dir_all(&root.join(LIVE_REFERENCES))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn versions_dir(&self) -> PathBuf {
        self.root.join(VERSION_ROOTS)
    }

    pub fn live_references_dir(&self) -> PathBuf {
        self.root.join(LIVE_REFERENCES)
    }

    pub fn version_root(&self, version: &VersionId) -> PathBuf {
        self.versions_dir().join(version.as_str())
    }

    pub fn stage_version(&self, version: VersionId) -> Result<StagedVersion, ActivationStoreError> {
        if self.version_root(&version).exists() {
            return Err(ActivationStoreError::VersionAlreadyExists { version });
        }

        let staging_root = self.root.join(STAGING).join(format!(
            "{}.{}.{}",
            version.as_str(),
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        create_dir(&staging_root)?;

        Ok(StagedVersion {
            store: self.clone(),
            version,
            staging_root,
            committed: false,
        })
    }

    pub fn activate_version(&self, version: &VersionId) -> Result<(), ActivationStoreError> {
        let version_root = self.version_root(version);
        if !version_root.is_dir() {
            return Err(ActivationStoreError::VersionNotFound {
                version: version.clone(),
            });
        }

        self.write_current_runtime(&CurrentRuntime::activation_store_version(
            version.clone(),
            version_root,
            BTreeMap::new(),
        ))
    }

    pub fn activate_immutable_package_root(
        &self,
        channel: impl Into<String>,
        root: impl Into<PathBuf>,
        metadata: BTreeMap<String, String>,
    ) -> Result<CurrentRuntime, ActivationStoreError> {
        let root = absolute_path(root.into())?;
        let current = CurrentRuntime::immutable_package_root(channel, root, metadata);
        self.write_current_runtime(&current)?;
        Ok(current)
    }

    pub fn current_runtime(&self) -> Result<Option<CurrentRuntime>, ActivationStoreError> {
        let current_json = self.root.join(CURRENT_JSON);
        match read_current_runtime_json(&current_json) {
            Ok(pointer) => return Ok(Some(pointer)),
            Err(ActivationStoreError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }

        #[cfg(unix)]
        {
            let current = self.root.join(CURRENT_POINTER);
            match fs::read_link(&current) {
                Ok(target) => {
                    let target = if target.is_absolute() {
                        target
                    } else {
                        self.root.join(target)
                    };
                    let version = target
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(VersionId::new)
                        .transpose()?;
                    return Ok(version.map(|version| {
                        CurrentRuntime::activation_store_version(version, target, BTreeMap::new())
                    }));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(ActivationStoreError::Io {
                        op: "read current pointer",
                        path: current,
                        source,
                    });
                }
            }
        }

        Ok(None)
    }

    pub fn current_root(&self) -> Result<Option<PathBuf>, ActivationStoreError> {
        Ok(self.current_runtime()?.map(|runtime| runtime.root))
    }

    pub fn current_version(&self) -> Result<Option<VersionId>, ActivationStoreError> {
        match self.current_runtime()? {
            Some(CurrentRuntime {
                source: RuntimeRootSource::ActivationStoreVersion { version },
                ..
            }) => Ok(Some(version)),
            _ => Ok(None),
        }
    }

    pub fn write_live_reference(
        &self,
        reference: &LiveReference,
    ) -> Result<(), ActivationStoreError> {
        validate_reference_id(&reference.reference_id)?;
        validate_runtime_root(&reference.runtime_root)?;
        let path = self.reference_path(&reference.reference_id);
        write_json_atomically(&path, reference)
    }

    pub fn record_immutable_live_reference(
        &self,
        record: ImmutableLiveReferenceRecord,
    ) -> Result<LiveReference, ActivationStoreError> {
        validate_reference_id(&record.reference_id)?;
        let root = absolute_path(record.root)?;
        let gc_root = record.gc_root.map(absolute_path).transpose()?;

        let mut reference = LiveReference::immutable_package_root_with_gc_root(
            record.reference_id,
            record.kind,
            Some(record.pid),
            record.channel,
            root,
            gc_root,
        );
        reference.metadata = record.metadata;
        self.write_live_reference(&reference)?;
        Ok(reference)
    }

    pub fn remove_live_reference(&self, reference_id: &str) -> Result<(), ActivationStoreError> {
        validate_reference_id(reference_id)?;
        let path = self.reference_path(reference_id);
        let gc_root = match read_json::<LiveReference>(&path) {
            Ok(reference) => reference.runtime_root.gc_root,
            Err(ActivationStoreError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                None
            }
            Err(error) => return Err(error),
        };

        if let Some(gc_root) = gc_root {
            remove_gc_root_if_exists(&gc_root)?;
        }
        remove_file_if_exists(&path)?;
        Ok(())
    }

    pub fn live_references(&self) -> Result<Vec<LiveReference>, ActivationStoreError> {
        let mut references: Vec<LiveReference> = Vec::new();
        let dir = self.live_references_dir();
        for entry in read_dir(&dir)? {
            let entry = entry.map_err(|source| ActivationStoreError::Io {
                op: "read directory entry",
                path: dir.clone(),
                source,
            })?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            references.push(read_json(&path)?);
        }
        references.sort_by(|left, right| left.reference_id.cmp(&right.reference_id));
        Ok(references)
    }

    pub fn blockers_for_root(
        &self,
        root: impl AsRef<Path>,
    ) -> Result<Vec<CleanupBlocker>, ActivationStoreError> {
        let root = root.as_ref();
        let mut blockers = Vec::new();
        for reference in self.live_references()? {
            if roots_overlap(root, &reference.runtime_root.root) {
                blockers.push(CleanupBlocker::from(reference));
            }
        }
        Ok(blockers)
    }

    pub fn cleanup_version(
        &self,
        version: &VersionId,
    ) -> Result<CleanupOutcome, ActivationStoreError> {
        if self.current_version()?.as_ref() == Some(version) {
            return Err(ActivationStoreError::CurrentVersion {
                version: version.clone(),
            });
        }

        let root = self.version_root(version);
        let blockers = self.blockers_for_root(&root)?;
        if !blockers.is_empty() {
            return Err(ActivationStoreError::LiveReferences { root, blockers });
        }

        if root.exists() {
            fs::remove_dir_all(&root).map_err(|source| ActivationStoreError::Io {
                op: "remove version root",
                path: root.clone(),
                source,
            })?;
        }

        Ok(CleanupOutcome::RemovedVersion {
            version: version.clone(),
            root,
        })
    }

    pub fn cleanup_external_root(
        &self,
        root: impl Into<PathBuf>,
    ) -> Result<CleanupOutcome, ActivationStoreError> {
        let root = absolute_path(root.into())?;
        let blockers = self.blockers_for_root(&root)?;
        if !blockers.is_empty() {
            return Err(ActivationStoreError::LiveReferences { root, blockers });
        }

        Ok(CleanupOutcome::ExternalRootNotManaged { root })
    }

    fn reference_path(&self, reference_id: &str) -> PathBuf {
        self.live_references_dir().join(format!("{reference_id}.json"))
    }

    fn write_current_runtime(&self, current: &CurrentRuntime) -> Result<(), ActivationStoreError> {
        #[cfg(unix)]
        {
            let pointer_path = self.root.join(CURRENT_POINTER);
            replace_symlink_or_manifest(&pointer_path, &current.root)?;
        }

        write_json_atomically(&self.root.join(CURRENT_JSON), current)
    }
}

#[derive(Debug)]
pub struct StagedVersion {
    store: ActivationStore,
    version: VersionId,
    staging_root: PathBuf,
    committed: bool,
}

impl StagedVersion {
    pub fn path(&self) -> &Path {
        &self.staging_root
    }

    pub fn commit(mut self) -> Result<PathBuf, ActivationStoreError> {
        let final_root = self.store.version_root(&self.version);
        if final_root.exists() {
            return Err(ActivationStoreError::VersionAlreadyExists {
                version: self.version.clone(),
            });
        }
        fs::rename(&self.staging_root, &final_root).map_err(|source| ActivationStoreError::Io {
            op: "commit staged version",
            path: final_root.clone(),
            source,
        })?;
        self.committed = true;
        Ok(final_root)
    }
}

impl Drop for StagedVersion {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(&self.staging_root);
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LiveReference {
    pub schema_version: u32,
    pub reference_id: String,
    pub kind: LiveReferenceKind,
    pub pid: Option<u32>,
    pub runtime_root: RuntimeRoot,
    pub created_at_unix_seconds: u64,
    pub metadata: BTreeMap<String, String>,
}

impl LiveReference {
    /// Records a live process or resource whose runtime payload comes from a
    /// managed activation-store version root.
    ///
    /// Package hooks and cleanup jobs use this manifest to decide whether a
    /// version root can be removed. The `root` may name either the version root
    /// itself or a file/directory below it, such as a daemon executable, runner
    /// library directory, mounted filesystem host binary, mapped shim, or voice
    /// session asset.
    pub fn activation_version(
        reference_id: impl Into<String>,
        kind: LiveReferenceKind,
        pid: Option<u32>,
        version: VersionId,
        root: impl Into<PathBuf>,
    ) -> Self {
        Self::new(
            reference_id,
            kind,
            pid,
            RuntimeRoot {
                root: root.into(),
                source: RuntimeRootSource::ActivationStoreVersion { version },
                gc_root: None,
            },
        )
    }

    pub fn activation_runner(
        reference_id: impl Into<String>,
        pid: u32,
        version: VersionId,
        root: impl Into<PathBuf>,
    ) -> Self {
        Self::activation_version(
            reference_id,
            LiveReferenceKind::Runner,
            Some(pid),
            version,
            root,
        )
    }

    pub fn activation_daemon(
        reference_id: impl Into<String>,
        pid: u32,
        version: VersionId,
        root: impl Into<PathBuf>,
    ) -> Self {
        Self::activation_version(
            reference_id,
            LiveReferenceKind::Daemon,
            Some(pid),
            version,
            root,
        )
    }

    pub fn activation_mount(
        reference_id: impl Into<String>,
        pid: u32,
        version: VersionId,
        root: impl Into<PathBuf>,
    ) -> Self {
        Self::activation_version(
            reference_id,
            LiveReferenceKind::Mount,
            Some(pid),
            version,
            root,
        )
    }

    pub fn activation_mapped_shim(
        reference_id: impl Into<String>,
        pid: u32,
        version: VersionId,
        root: impl Into<PathBuf>,
    ) -> Self {
        Self::activation_version(
            reference_id,
            LiveReferenceKind::MappedShim,
            Some(pid),
            version,
            root,
        )
    }

    pub fn immutable_package_root(
        reference_id: impl Into<String>,
        kind: LiveReferenceKind,
        pid: Option<u32>,
        channel: impl Into<String>,
        root: impl Into<PathBuf>,
    ) -> Self {
        Self::immutable_package_root_with_gc_root(reference_id, kind, pid, channel, root, None)
    }

    pub fn immutable_package_root_with_gc_root(
        reference_id: impl Into<String>,
        kind: LiveReferenceKind,
        pid: Option<u32>,
        channel: impl Into<String>,
        root: impl Into<PathBuf>,
        gc_root: Option<PathBuf>,
    ) -> Self {
        Self::new(
            reference_id,
            kind,
            pid,
            RuntimeRoot {
                root: root.into(),
                source: RuntimeRootSource::ImmutablePackageRoot {
                    channel: channel.into(),
                },
                gc_root,
            },
        )
    }

    fn new(
        reference_id: impl Into<String>,
        kind: LiveReferenceKind,
        pid: Option<u32>,
        runtime_root: RuntimeRoot,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            reference_id: reference_id.into(),
            kind,
            pid,
            runtime_root,
            created_at_unix_seconds: unix_seconds_now(),
            metadata: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CurrentRuntime {
    pub schema_version: u32,
    pub root: PathBuf,
    pub source: RuntimeRootSource,
    pub activated_at_unix_seconds: u64,
    pub metadata: BTreeMap<String, String>,
}

impl CurrentRuntime {
    pub fn activation_store_version(
        version: VersionId,
        root: impl Into<PathBuf>,
        metadata: BTreeMap<String, String>,
    ) -> Self {
        Self::new(
            root,
            RuntimeRootSource::ActivationStoreVersion { version },
            metadata,
        )
    }

    pub fn immutable_package_root(
        channel: impl Into<String>,
        root: impl Into<PathBuf>,
        metadata: BTreeMap<String, String>,
    ) -> Self {
        Self::new(
            root,
            RuntimeRootSource::ImmutablePackageRoot {
                channel: channel.into(),
            },
            metadata,
        )
    }

    fn new(
        root: impl Into<PathBuf>,
        source: RuntimeRootSource,
        metadata: BTreeMap<String, String>,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            root: root.into(),
            source,
            activated_at_unix_seconds: unix_seconds_now(),
            metadata,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveReferenceKind {
    Daemon,
    Runner,
    Mount,
    MappedShim,
    VoiceSession,
    External,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RuntimeRoot {
    pub root: PathBuf,
    pub source: RuntimeRootSource,
    pub gc_root: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeRootSource {
    ActivationStoreVersion {
        version: VersionId,
    },
    ImmutablePackageRoot {
        channel: String,
    },
    /// Legacy compatibility for current/live-reference manifests written by
    /// pre-M7 development builds. New package integrations should use
    /// `ImmutablePackageRoot { channel }` and keep package-manager-specific
    /// pinning outside this crate.
    NixStorePath,
    ExternalDependency,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CleanupBlocker {
    pub reference_id: String,
    pub kind: LiveReferenceKind,
    pub pid: Option<u32>,
    pub root: PathBuf,
    pub gc_root: Option<PathBuf>,
}

impl From<LiveReference> for CleanupBlocker {
    fn from(reference: LiveReference) -> Self {
        Self {
            reference_id: reference.reference_id,
            kind: reference.kind,
            pid: reference.pid,
            root: reference.runtime_root.root,
            gc_root: reference.runtime_root.gc_root,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CleanupOutcome {
    RemovedVersion { version: VersionId, root: PathBuf },
    ExternalRootNotManaged { root: PathBuf },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessFileReference {
    pub pid: u32,
    pub kind: ProcessFileReferenceKind,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ProcessFileReferenceKind {
    Executable,
    MappedFile,
}

/// Collects executable-image and mapped-file references for `pid` that point
/// under `root`.
///
/// On Linux this reads `/proc/<pid>/exe` and `/proc/<pid>/maps`, which is the
/// kernel source of truth for live process images and memory mappings. Other
/// platforms currently return an empty vector because they need platform-native
/// process inspection APIs; Linux tests must assert the expected references are
/// present rather than treating an empty result as success.
pub fn collect_process_file_references_under_root(
    pid: u32,
    root: impl AsRef<Path>,
) -> Result<Vec<ProcessFileReference>, ActivationStoreError> {
    let root = root.as_ref();
    if !root.is_absolute() {
        return Err(ActivationStoreError::RelativeRuntimeRoot {
            path: root.to_path_buf(),
        });
    }

    #[cfg(target_os = "linux")]
    {
        collect_linux_process_file_references_under_root(pid, root)
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        Ok(Vec::new())
    }
}

#[derive(Debug, Error)]
pub enum ActivationStoreError {
    #[error("invalid activation-store version id `{0}`")]
    InvalidVersionId(String),
    #[error("invalid live-reference id `{0}`")]
    InvalidReferenceId(String),
    #[error("activation version `{version}` already exists")]
    VersionAlreadyExists { version: VersionId },
    #[error("activation version `{version}` does not exist")]
    VersionNotFound { version: VersionId },
    #[error("refusing to clean current activation version `{version}`")]
    CurrentVersion { version: VersionId },
    #[error("refusing to clean `{root}` because live references still point at it: {blockers:?}")]
    LiveReferences {
        root: PathBuf,
        blockers: Vec<CleanupBlocker>,
    },
    #[error("live-reference runtime root must be absolute: `{path}`")]
    RelativeRuntimeRoot { path: PathBuf },
    #[error("live-reference GC root must be absolute: `{path}`")]
    RelativeGcRoot { path: PathBuf },
    #[error("refusing to remove non-symlink GC root `{path}`")]
    UnsafeGcRoot { path: PathBuf },
    #[error("{op} failed for `{path}`")]
    Io {
        op: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("JSON parse/write failed for `{path}`")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LegacyCurrentPointer {
    schema_version: u32,
    version: VersionId,
    root: PathBuf,
}

fn read_current_runtime_json(path: &Path) -> Result<CurrentRuntime, ActivationStoreError> {
    let raw = fs::read_to_string(path).map_err(|source| ActivationStoreError::Io {
        op: "read current JSON file",
        path: path.to_path_buf(),
        source,
    })?;

    if let Ok(current) = serde_json::from_str::<CurrentRuntime>(&raw) {
        return Ok(current);
    }

    let legacy = serde_json::from_str::<LegacyCurrentPointer>(&raw).map_err(|source| {
        ActivationStoreError::Json {
            path: path.to_path_buf(),
            source,
        }
    })?;
    Ok(CurrentRuntime::activation_store_version(
        legacy.version,
        legacy.root,
        BTreeMap::new(),
    ))
}

fn create_dir_all(path: &Path) -> Result<(), ActivationStoreError> {
    fs::create_dir_all(path).map_err(|source| ActivationStoreError::Io {
        op: "create directory",
        path: path.to_path_buf(),
        source,
    })
}

fn create_dir(path: &Path) -> Result<(), ActivationStoreError> {
    fs::create_dir(path).map_err(|source| ActivationStoreError::Io {
        op: "create directory",
        path: path.to_path_buf(),
        source,
    })
}

fn read_dir(path: &Path) -> Result<fs::ReadDir, ActivationStoreError> {
    fs::read_dir(path).map_err(|source| ActivationStoreError::Io {
        op: "read directory",
        path: path.to_path_buf(),
        source,
    })
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, ActivationStoreError> {
    let file = File::open(path).map_err(|source| ActivationStoreError::Io {
        op: "open JSON file",
        path: path.to_path_buf(),
        source,
    })?;
    serde_json::from_reader(file).map_err(|source| ActivationStoreError::Json {
        path: path.to_path_buf(),
        source,
    })
}

fn write_json_atomically<T: Serialize>(path: &Path, value: &T) -> Result<(), ActivationStoreError> {
    if let Some(parent) = path.parent() {
        create_dir_all(parent)?;
    }

    let tmp = path.with_extension(format!(
        "tmp.{}.{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    {
        let mut file = File::create(&tmp).map_err(|source| ActivationStoreError::Io {
            op: "create temporary JSON file",
            path: tmp.clone(),
            source,
        })?;
        serde_json::to_writer_pretty(&mut file, value).map_err(|source| {
            ActivationStoreError::Json {
                path: tmp.clone(),
                source,
            }
        })?;
        file.write_all(b"\n").map_err(|source| ActivationStoreError::Io {
            op: "finish JSON file",
            path: tmp.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| ActivationStoreError::Io {
            op: "sync JSON file",
            path: tmp.clone(),
            source,
        })?;
    }
    fs::rename(&tmp, path).map_err(|source| ActivationStoreError::Io {
        op: "commit JSON file",
        path: path.to_path_buf(),
        source,
    })
}

fn replace_symlink_or_manifest(path: &Path, target: &Path) -> Result<(), ActivationStoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let tmp = path.with_extension(format!(
            "tmp.{}.{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        remove_file_if_exists(&tmp)?;
        symlink(target, &tmp).map_err(|source| ActivationStoreError::Io {
            op: "create temporary symlink",
            path: tmp.clone(),
            source,
        })?;
        fs::rename(&tmp, path).map_err(|source| ActivationStoreError::Io {
            op: "commit symlink",
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }

    #[cfg(not(unix))]
    {
        write_json_atomically(
            path,
            &serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "target": target,
            }),
        )
    }
}

fn validate_runtime_root(runtime_root: &RuntimeRoot) -> Result<(), ActivationStoreError> {
    if !runtime_root.root.is_absolute() {
        return Err(ActivationStoreError::RelativeRuntimeRoot {
            path: runtime_root.root.clone(),
        });
    }
    if let Some(gc_root) = &runtime_root.gc_root {
        if !gc_root.is_absolute() {
            return Err(ActivationStoreError::RelativeGcRoot {
                path: gc_root.clone(),
            });
        }
    }
    Ok(())
}

fn remove_gc_root_if_exists(path: &Path) -> Result<(), ActivationStoreError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(ActivationStoreError::Io {
                op: "inspect GC root",
                path: path.to_path_buf(),
                source,
            });
        }
    };

    #[cfg(unix)]
    if !metadata.file_type().is_symlink() {
        return Err(ActivationStoreError::UnsafeGcRoot {
            path: path.to_path_buf(),
        });
    }

    #[cfg(not(unix))]
    if metadata.file_type().is_dir() {
        return Err(ActivationStoreError::UnsafeGcRoot {
            path: path.to_path_buf(),
        });
    }

    remove_file_if_exists(path)
}

fn remove_file_if_exists(path: &Path) -> Result<(), ActivationStoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ActivationStoreError::Io {
            op: "remove file",
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn validate_reference_id(reference_id: &str) -> Result<(), ActivationStoreError> {
    let invalid = reference_id.is_empty()
        || reference_id == "."
        || reference_id == ".."
        || reference_id.contains('/')
        || reference_id.contains('\\')
        || reference_id.contains('\0');
    if invalid {
        return Err(ActivationStoreError::InvalidReferenceId(
            reference_id.to_owned(),
        ));
    }
    Ok(())
}

fn unix_seconds_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn absolute_path(path: PathBuf) -> Result<PathBuf, ActivationStoreError> {
    if path.is_absolute() {
        return Ok(path);
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .map_err(|source| ActivationStoreError::Io {
            op: "resolve current directory",
            path: PathBuf::from("."),
            source,
        })
}

fn roots_overlap(candidate: &Path, referenced: &Path) -> bool {
    let candidate = canonical_or_absolute(candidate);
    let referenced = canonical_or_absolute(referenced);
    referenced.starts_with(&candidate) || candidate.starts_with(&referenced)
}

fn canonical_or_absolute(path: &Path) -> PathBuf {
    let absolute = absolute_path(path.to_path_buf()).unwrap_or_else(|_| path.to_path_buf());
    canonicalize_existing_ancestor(&absolute)
}

fn canonicalize_existing_ancestor(path: &Path) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }

    let mut ancestor = path;
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        let Some(file_name) = ancestor.file_name() else {
            return path.to_path_buf();
        };
        suffix.push(file_name.to_os_string());
        let Some(parent) = ancestor.parent() else {
            return path.to_path_buf();
        };
        ancestor = parent;
    }

    let mut canonical = ancestor.canonicalize().unwrap_or_else(|_| ancestor.to_path_buf());
    for component in suffix.iter().rev() {
        canonical.push(component);
    }
    canonical
}

#[cfg(target_os = "linux")]
fn collect_linux_process_file_references_under_root(
    pid: u32,
    root: &Path,
) -> Result<Vec<ProcessFileReference>, ActivationStoreError> {
    let root = canonical_or_absolute(root);
    let proc_dir = PathBuf::from("/proc").join(pid.to_string());
    let mut references = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    let exe_path = proc_dir.join("exe");
    let exe = fs::read_link(&exe_path).map_err(|source| ActivationStoreError::Io {
        op: "read process executable link",
        path: exe_path.clone(),
        source,
    })?;
    if path_is_under_root(&exe, &root)
        && seen.insert((ProcessFileReferenceKind::Executable, exe.clone()))
    {
        references.push(ProcessFileReference {
            pid,
            kind: ProcessFileReferenceKind::Executable,
            path: exe,
        });
    }

    let maps_path = proc_dir.join("maps");
    let maps = fs::read_to_string(&maps_path).map_err(|source| ActivationStoreError::Io {
        op: "read process maps",
        path: maps_path.clone(),
        source,
    })?;
    for line in maps.lines() {
        let Some(path) = parse_linux_maps_path(line) else {
            continue;
        };
        if !path_is_under_root(&path, &root) {
            continue;
        }
        if seen.insert((ProcessFileReferenceKind::MappedFile, path.clone())) {
            references.push(ProcessFileReference {
                pid,
                kind: ProcessFileReferenceKind::MappedFile,
                path,
            });
        }
    }

    references.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| format!("{:?}", left.kind).cmp(&format!("{:?}", right.kind)))
    });
    Ok(references)
}

#[cfg(target_os = "linux")]
fn parse_linux_maps_path(line: &str) -> Option<PathBuf> {
    let mut fields = line.split_whitespace();
    for _ in 0..5 {
        fields.next()?;
    }
    let pathname = fields.collect::<Vec<_>>().join(" ");
    if pathname.is_empty() || !pathname.starts_with('/') {
        return None;
    }
    let pathname = pathname.strip_suffix(" (deleted)").unwrap_or(pathname.as_str());
    Some(PathBuf::from(pathname))
}

#[cfg(target_os = "linux")]
fn path_is_under_root(path: &Path, root: &Path) -> bool {
    canonical_or_absolute(path).starts_with(root)
}
