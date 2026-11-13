// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test files print diagnostics to stdout/stderr.
#![allow(clippy::disallowed_methods)]

//! Integration tests for `ah gc starting-points`.
//!
//! All tests use an in-memory SQLite database and inject mock snapshot
//! verifiers and in-use checkers to exercise the GC logic without any
//! filesystem dependencies.
//!
//! ## Test inventory (9 tests)
//!
//! 1. `test_cli_gc_starting_points` — basic GC removes old starting points
//! 2. `test_lru_eviction_enforces_cache_limits` — LRU eviction when cache exceeds threshold
//! 3. `test_gc_skips_in_use_starting_points` — GC never removes in-use starting points
//! 4. `test_gc_removes_stale_by_max_age` — GC removes entries older than max-age
//! 5. `test_gc_enforces_per_repo_quota` — per-repo quota eviction
//! 6. `test_gc_purges_expired_tombstones` — purges tombstoned records past retention
//! 7. `test_gc_full_sweep_tombstones_missing_snapshots` — reconciliation tombstones missing snapshots
//! 8. `test_gc_removes_orphaned_starting_points` — removes starting points for unknown repos
//! 9. `test_gc_removes_corrupted_starting_points` — removes entries with corrupt metadata

use ah_process_output::ReliableOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::gc::{
    CloudImageGcBackend, CloudOrchestratorImageOperations, DefaultImageGcBackend,
    DefaultInUseChecker, DefaultSnapshotVerifier, GcConfig, GcStartingPointsArgs, ImageGcBackend,
    ImageGcDeleteOutcome, ImageGcReconcileOutcome, InUseChecker, LocalImageGcBackend,
    ProductionImageGcBackend, ProviderCloudImageOperations, SessionStoreInUseChecker,
    SnapshotVerifier, SqliteCloudImageIntentStore, default_provider_cloud_image_operations,
    format_gc_json, reconcile_image_artifacts, run_gc, run_gc_with_image_backend,
};
use ah_cli::starting_points::{
    ImageArtifactSizeSummary, format_status_json_with_image_sizes,
    format_status_text_with_image_sizes,
};
use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource};
use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArchitecture, StartingPointArtifact,
    StartingPointArtifactInit, StartingPointArtifactKind, StartingPointCloudStorageCost,
    StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
    StartingPointRetentionClass, StorageBackend, StorageStats,
};
use ah_fs_snapshots::{
    FsSnapshotProvider, GitProvider, PreparedWorkspace, SnapshotOptions, SnapshotPresence,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use ah_local_db::{
    CreateStartingPointArtifactParams, CreateStartingPointParams, Database, SessionStore,
    StartingPointRecord, StartingPointStore, TenantContext, test_insert_minimal_session_row,
};
use ah_starting_point::{
    CloudImageArtifact, CloudImageCostMetadata, CloudImageCreateRequest, CloudImageCreateResult,
    CloudImageDeleteOutcome, CloudImageIntent, CloudImageIntentStatus, CloudImageIntentStore,
    CloudImageNativeKind, CloudImageOperationStatus, CloudImageOperations, CloudImageQuota,
    CloudImageReplicaState, CloudImageReplicaStatus, CloudImageResolveRequest, CloudImageSource,
    ImageAdapterReconcileOptions, ImageAdapterReconcileReport, ImageArtifactSize,
    ImageCreateRequest, ImageDeleteOutcome as LocalImageDeleteOutcome, ImageFinalizeRequest,
    LocalImageArtifact, PendingLocalImage, StartingPointImageAdapter,
    encode_cloud_image_replicas_metadata,
};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a `CreateStartingPointParams` with sensible defaults for tests.
fn fixture_params(
    id: &str,
    kind: &str,
    repo_url: &str,
    commit: &str,
    disk_usage_bytes: i64,
) -> CreateStartingPointParams {
    CreateStartingPointParams {
        id: Some(id.to_string()),
        kind: kind.to_string(),
        repo_url: repo_url.to_string(),
        base_commit: commit.to_string(),
        working_copy_patch: None,
        storage_json: serde_json::json!({
            "type": "fs-snapshot",
            "snapshot_id": format!("snap-{id}"),
            "provider_kind": "btrfs",
            "snapshot_meta": {}
        })
        .to_string(),
        disk_usage_bytes,
        creation_duration_ms: 500,
        artifact: None,
    }
}

struct ImageFixtureParams<'a> {
    id: &'a str,
    repo_url: &'a str,
    commit: &'a str,
    provider: &'a str,
    reference: &'a str,
    kind: StartingPointArtifactKind,
    actual_size_bytes: Option<u64>,
    logical_size_bytes: Option<u64>,
    cloud_cost_micros: Option<u64>,
}

fn image_fixture_params(params: ImageFixtureParams<'_>) -> CreateStartingPointParams {
    let provider_native_artifact_ref = ProviderNativeArtifactRef {
        provider: params.provider.to_string(),
        reference: params.reference.to_string(),
        metadata: BTreeMap::from([("layer".to_string(), "4".to_string())]),
    };
    let artifact = StartingPointArtifact::new(StartingPointArtifactInit {
        kind: params.kind,
        parent_layer: None,
        recipe_cache_key: Some(format!("recipe-{}", params.id)),
        source_materialization:
            ah_domain_types::starting_point::StartingPointSourceMaterialization::FullCheckout,
        resolved_source_commit: params.commit.to_string(),
        source_ref: Some("refs/heads/main".to_string()),
        execution_environment: StartingPointExecutionEnvironment {
            kind: if params.kind == StartingPointArtifactKind::CloudVmImage {
                StartingPointExecutionEnvironmentKind::CloudVm
            } else {
                StartingPointExecutionEnvironmentKind::LocalVm
            },
            name: params.provider.to_string(),
        },
        architecture: StartingPointArchitecture {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            variant: None,
        },
        provider_native_artifact_ref,
        size_bytes: params.actual_size_bytes.or(params.logical_size_bytes).unwrap_or(0),
        actual_size_bytes: params.actual_size_bytes,
        logical_size_bytes: params.logical_size_bytes,
        cloud_storage_cost: params.cloud_cost_micros.map(|value| StartingPointCloudStorageCost {
            currency: Some("USD".to_string()),
            estimated_monthly_storage_cost_micros: Some(value),
            storage_gib_month: Some(42),
            source: Some("mock-price-sheet".to_string()),
        }),
        build_duration: Duration::from_millis(250),
        created_at: chrono::Utc::now(),
        last_used_at: None,
        use_count: 0,
        retention_class: StartingPointRetentionClass::Cache,
    });

    CreateStartingPointParams {
        id: Some(params.id.to_string()),
        kind: "clean-build".to_string(),
        repo_url: params.repo_url.to_string(),
        base_commit: params.commit.to_string(),
        working_copy_patch: None,
        storage_json: serde_json::json!({
            "type": "image-artifact",
            "layer": 4,
            "artifact_identity": artifact.id.as_str(),
            "provider": params.provider,
            "reference": params.reference,
        })
        .to_string(),
        disk_usage_bytes: i64::try_from(artifact.size_bytes).unwrap_or(i64::MAX),
        creation_duration_ms: 250,
        artifact: Some(CreateStartingPointArtifactParams {
            artifact_json: serde_json::to_string(&artifact).unwrap(),
            artifact_kind: artifact.kind.as_str().to_string(),
            artifact_identity: artifact.id.as_str().to_string(),
            parent_artifact_identity: None,
            recipe_cache_key: artifact.recipe_cache_key.clone(),
            resolved_source_commit: artifact.resolved_source_commit.clone(),
            source_ref: artifact.source_ref.clone(),
            execution_environment_json: serde_json::to_string(&artifact.execution_environment)
                .unwrap(),
            architecture_json: serde_json::to_string(&artifact.architecture).unwrap(),
            provider_artifact_ref_json: serde_json::to_string(
                &artifact.provider_native_artifact_ref,
            )
            .unwrap(),
            artifact_size_bytes: i64::try_from(artifact.size_bytes).unwrap_or(i64::MAX),
            artifact_build_duration_ms: 250,
            artifact_created_at: artifact.created_at.to_rfc3339(),
            artifact_last_used_at: None,
            artifact_use_count: 0,
            retention_class: artifact.retention_class.as_str().to_string(),
        }),
    }
}

fn mutate_record_artifact(
    record: &mut StartingPointRecord,
    mutate: impl FnOnce(&mut StartingPointArtifact),
) {
    let mut artifact: StartingPointArtifact = serde_json::from_str(
        record.artifact_json.as_deref().expect("image fixture has artifact JSON"),
    )
    .expect("parse image fixture artifact");
    mutate(&mut artifact);
    record.artifact_json =
        Some(serde_json::to_string(&artifact).expect("serialize mutated image fixture artifact"));
}

fn add_cloud_replica_metadata(
    params: &mut CreateStartingPointParams,
    replicas: &[CloudImageReplicaStatus],
) {
    let artifact_params = params.artifact.as_mut().expect("image fixture has artifact");
    let mut artifact: StartingPointArtifact =
        serde_json::from_str(&artifact_params.artifact_json).unwrap();
    artifact.provider_native_artifact_ref.metadata.insert(
        ah_starting_point::CLOUD_IMAGE_REPLICAS_METADATA_KEY.to_string(),
        encode_cloud_image_replicas_metadata(replicas).unwrap(),
    );
    artifact.id = artifact.expected_identity();
    artifact_params.artifact_json = serde_json::to_string(&artifact).unwrap();
    artifact_params.artifact_identity = artifact.id.as_str().to_string();
    artifact_params.provider_artifact_ref_json =
        serde_json::to_string(&artifact.provider_native_artifact_ref).unwrap();
    let mut storage: serde_json::Value = serde_json::from_str(&params.storage_json).unwrap();
    storage["artifact_identity"] = serde_json::Value::String(artifact.id.as_str().to_string());
    params.storage_json = serde_json::to_string(&storage).unwrap();
}

fn write_m65_log(name: &str, body: impl AsRef<str>) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from("target/test-logs/ah-cli-gc-starting-points");
    std::fs::create_dir_all(&dir).expect("create M65 test log dir");
    let path = dir.join(format!(
        "{name}-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mut log = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .expect("create unique M65 test log");
    std::io::Write::write_all(&mut log, body.as_ref().as_bytes()).expect("write M65 test log");
    path
}

fn test_log_context(path: &std::path::Path) -> String {
    let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("log={} size={size} bytes", path.display())
}

struct GcTestLog {
    path: PathBuf,
    file: File,
}

impl GcTestLog {
    fn new(test_name: &str) -> Self {
        let directory = PathBuf::from("target/test-logs/ah-cli-gc-starting-points");
        std::fs::create_dir_all(&directory).expect("create GC test log directory");
        let path = directory.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create unique GC test log");
        writeln!(file, "test={test_name}").expect("write GC test log header");
        Self { path, file }
    }

    fn record(&mut self, message: impl std::fmt::Display) {
        writeln!(self.file, "{message}").expect("append GC test log");
        self.file.flush().expect("flush GC test log");
    }

    fn run_git<I, S>(&mut self, cwd: &Path, args: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<_> = args.into_iter().map(|arg| arg.as_ref().to_os_string()).collect();
        let output = std::process::Command::new("git")
            .args(&args)
            .current_dir(cwd)
            .reliable_output()
            .unwrap_or_else(|error| {
                panic!(
                    "failed to run git in {}: {error}; {}",
                    cwd.display(),
                    self.context()
                )
            });
        self.record(format!(
            "git cwd={} args={args:?} status={}\nstdout:\n{}\nstderr:\n{}",
            cwd.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        assert!(
            output.status.success(),
            "git command failed; {}",
            self.context()
        );
    }

    fn context(&self) -> String {
        test_log_context(&self.path)
    }
}

impl Drop for GcTestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "GC test failure: {}", self.context());
        }
    }
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, previous }
    }

    fn remove(key: &'static str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// Snapshot verifier that reports specific provider snapshot IDs as having
/// missing snapshots.
struct MissingSnapshotVerifier {
    /// Set of provider snapshot IDs whose snapshots are "missing".
    missing_snapshot_ids: HashSet<String>,
}

#[async_trait::async_trait]
impl SnapshotVerifier for MissingSnapshotVerifier {
    async fn snapshot_presence(&self, snapshot: &SnapshotRef) -> anyhow::Result<SnapshotPresence> {
        Ok(if self.missing_snapshot_ids.contains(&snapshot.id) {
            SnapshotPresence::Missing
        } else {
            SnapshotPresence::Present
        })
    }
}

struct CountingMissingSnapshotVerifier {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl SnapshotVerifier for CountingMissingSnapshotVerifier {
    async fn snapshot_presence(&self, _snapshot: &SnapshotRef) -> anyhow::Result<SnapshotPresence> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(SnapshotPresence::Missing)
    }
}

struct MissingThenPresentSnapshotVerifier {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl SnapshotVerifier for MissingThenPresentSnapshotVerifier {
    async fn snapshot_presence(&self, _snapshot: &SnapshotRef) -> anyhow::Result<SnapshotPresence> {
        Ok(match self.calls.fetch_add(1, Ordering::Relaxed) {
            0 => SnapshotPresence::Missing,
            _ => SnapshotPresence::Present,
        })
    }
}

struct MissingThenErrorSnapshotVerifier {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl SnapshotVerifier for MissingThenErrorSnapshotVerifier {
    async fn snapshot_presence(&self, _snapshot: &SnapshotRef) -> anyhow::Result<SnapshotPresence> {
        match self.calls.fetch_add(1, Ordering::Relaxed) {
            0 => Ok(SnapshotPresence::Missing),
            _ => anyhow::bail!("simulated confirmation control-plane failure"),
        }
    }
}

struct OperationalErrorSnapshotVerifier;

#[async_trait::async_trait]
impl SnapshotVerifier for OperationalErrorSnapshotVerifier {
    async fn snapshot_presence(&self, _snapshot: &SnapshotRef) -> anyhow::Result<SnapshotPresence> {
        anyhow::bail!("simulated provider control-plane failure")
    }
}

/// In-use checker that reports specific starting-point IDs as in use.
struct MockInUseChecker {
    /// Set of starting-point IDs that are "in use".
    in_use_ids: HashSet<String>,
}

#[async_trait::async_trait]
impl InUseChecker for MockInUseChecker {
    async fn is_in_use(&self, id: &str) -> bool {
        self.in_use_ids.contains(id)
    }
}

struct MockArtifactInUseChecker {
    in_use_artifact_ids: HashSet<String>,
}

#[derive(Default)]
struct MockLocalImageAdapter {
    images: Mutex<HashMap<String, LocalImageArtifact>>,
    deleted_refs: Mutex<Vec<String>>,
    reconcile_report: Mutex<ImageAdapterReconcileReport>,
    reconciled_active_refs: Mutex<Vec<Vec<String>>>,
}

impl MockLocalImageAdapter {
    fn seed_from_record(&self, record: &StartingPointRecord) -> StartingPointArtifact {
        let artifact: StartingPointArtifact =
            serde_json::from_str(record.artifact_json.as_deref().unwrap()).unwrap();
        self.images.lock().expect("images mutex poisoned").insert(
            artifact.provider_native_artifact_ref.reference.clone(),
            LocalImageArtifact {
                kind: artifact.kind,
                provider_native_ref: artifact.provider_native_artifact_ref.clone(),
                size: ImageArtifactSize {
                    actual_bytes: artifact.actual_size_bytes,
                    logical_bytes: artifact.logical_size_bytes,
                },
                created_at: None,
                retention_class: artifact.retention_class,
            },
        );
        artifact
    }

    fn deleted_refs(&self) -> Vec<String> {
        self.deleted_refs.lock().expect("deleted refs mutex poisoned").clone()
    }

    fn has_image(&self, reference: &str) -> bool {
        self.images.lock().expect("images mutex poisoned").contains_key(reference)
    }

    fn set_reconcile_report(&self, report: ImageAdapterReconcileReport) {
        *self.reconcile_report.lock().expect("reconcile report mutex poisoned") = report;
    }

    fn reconciled_active_refs(&self) -> Vec<Vec<String>> {
        self.reconciled_active_refs
            .lock()
            .expect("reconciled active refs mutex poisoned")
            .clone()
    }
}

#[async_trait::async_trait]
impl StartingPointImageAdapter for MockLocalImageAdapter {
    fn provider(&self) -> &str {
        "mock-local-vm"
    }

    fn artifact_kind(&self) -> StartingPointArtifactKind {
        StartingPointArtifactKind::LocalVmImage
    }

    async fn list(&self) -> anyhow::Result<Vec<LocalImageArtifact>> {
        Ok(self.images.lock().expect("images mutex poisoned").values().cloned().collect())
    }

    async fn resolve(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> anyhow::Result<Option<LocalImageArtifact>> {
        Ok(self
            .images
            .lock()
            .expect("images mutex poisoned")
            .get(&reference.reference)
            .cloned())
    }

    async fn create(&self, _request: ImageCreateRequest) -> anyhow::Result<PendingLocalImage> {
        anyhow::bail!("mock local image adapter does not implement create")
    }

    async fn finalize(&self, _request: ImageFinalizeRequest) -> anyhow::Result<LocalImageArtifact> {
        anyhow::bail!("mock local image adapter does not implement finalize")
    }

    async fn delete(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> anyhow::Result<LocalImageDeleteOutcome> {
        let deleted = self
            .images
            .lock()
            .expect("images mutex poisoned")
            .remove(&reference.reference)
            .is_some();
        if deleted {
            self.deleted_refs
                .lock()
                .expect("deleted refs mutex poisoned")
                .push(reference.reference.clone());
        }
        Ok(LocalImageDeleteOutcome { deleted })
    }

    async fn size(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> anyhow::Result<Option<ImageArtifactSize>> {
        Ok(self.resolve(reference).await?.map(|artifact| artifact.size))
    }

    async fn set_retention(
        &self,
        _reference: &ProviderNativeArtifactRef,
        _retention_class: StartingPointRetentionClass,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    async fn reconcile(
        &self,
        options: ImageAdapterReconcileOptions,
    ) -> anyhow::Result<ImageAdapterReconcileReport> {
        self.reconciled_active_refs
            .lock()
            .expect("reconciled active refs mutex poisoned")
            .push(
                options
                    .active_refs
                    .iter()
                    .map(|reference| reference.reference.clone())
                    .collect(),
            );
        Ok(self.reconcile_report.lock().expect("reconcile report mutex poisoned").clone())
    }
}

#[async_trait::async_trait]
impl InUseChecker for MockArtifactInUseChecker {
    async fn is_in_use(&self, _id: &str) -> bool {
        false
    }

    async fn is_artifact_in_use(&self, artifact_identity: &str) -> bool {
        self.in_use_artifact_ids.contains(artifact_identity)
    }
}

#[derive(Default)]
struct MockImageGcBackend {
    images: Mutex<HashMap<String, StartingPointArtifact>>,
    deleted: Mutex<Vec<String>>,
    reconciled_refs: Mutex<Vec<Vec<String>>>,
}

impl MockImageGcBackend {
    fn seed_from_record(&self, record: &StartingPointRecord) -> StartingPointArtifact {
        let artifact: StartingPointArtifact =
            serde_json::from_str(record.artifact_json.as_deref().unwrap()).unwrap();
        self.images.lock().expect("images mutex poisoned").insert(
            artifact.provider_native_artifact_ref.reference.clone(),
            artifact.clone(),
        );
        artifact
    }

    fn has_image(&self, reference: &str) -> bool {
        self.images.lock().expect("images mutex poisoned").contains_key(reference)
    }

    fn deleted_refs(&self) -> Vec<String> {
        self.deleted.lock().expect("deleted mutex poisoned").clone()
    }

    fn reconciled_refs(&self) -> Vec<Vec<String>> {
        self.reconciled_refs.lock().expect("reconciled refs mutex poisoned").clone()
    }
}

#[async_trait::async_trait]
impl ImageGcBackend for MockImageGcBackend {
    async fn reconcile(
        &self,
        active_refs: &[ProviderNativeArtifactRef],
        _dry_run: bool,
    ) -> anyhow::Result<ImageGcReconcileOutcome> {
        self.reconciled_refs
            .lock()
            .expect("reconciled refs mutex poisoned")
            .push(active_refs.iter().map(|reference| reference.reference.clone()).collect());
        Ok(ImageGcReconcileOutcome::default())
    }

    async fn delete_artifact(
        &self,
        artifact: &StartingPointArtifact,
        _reason: &str,
        dry_run: bool,
    ) -> anyhow::Result<ImageGcDeleteOutcome> {
        let reference = artifact.provider_native_artifact_ref.reference.clone();
        let existed = self.images.lock().expect("images mutex poisoned").contains_key(&reference);
        if existed && !dry_run {
            self.images.lock().expect("images mutex poisoned").remove(&reference);
            self.deleted.lock().expect("deleted mutex poisoned").push(reference);
        }
        Ok(ImageGcDeleteOutcome {
            deleted: existed,
            reclaimed_actual_size_bytes: artifact.actual_size_bytes,
            reclaimed_logical_size_bytes: artifact.logical_size_bytes,
            reclaimed_cloud_storage_cost_micros: artifact
                .cloud_storage_cost
                .as_ref()
                .and_then(|cost| cost.estimated_monthly_storage_cost_micros),
        })
    }
}

struct FailingDeleteImageGcBackend;

#[async_trait::async_trait]
impl ImageGcBackend for FailingDeleteImageGcBackend {
    async fn reconcile(
        &self,
        _active_refs: &[ProviderNativeArtifactRef],
        _dry_run: bool,
    ) -> anyhow::Result<ImageGcReconcileOutcome> {
        Ok(ImageGcReconcileOutcome::default())
    }

    async fn delete_artifact(
        &self,
        artifact: &StartingPointArtifact,
        reason: &str,
        dry_run: bool,
    ) -> anyhow::Result<ImageGcDeleteOutcome> {
        anyhow::bail!(
            "dry-run must not call provider delete for artifact '{}' reason '{}' dry_run={}",
            artifact.id,
            reason,
            dry_run
        )
    }
}

#[derive(Default)]
struct MockCloudImageOperations {
    provider: String,
    images_by_target: Mutex<HashMap<String, CloudImageArtifact>>,
    existing_refs: Mutex<HashSet<String>>,
    deleted_refs: Mutex<Vec<String>>,
    fail_delete_refs: Mutex<HashSet<String>>,
}

impl MockCloudImageOperations {
    fn new(provider: &str) -> Self {
        Self {
            provider: provider.to_string(),
            ..Self::default()
        }
    }

    fn seed_ref(&self, reference: &str) {
        self.existing_refs
            .lock()
            .expect("existing refs mutex poisoned")
            .insert(reference.to_string());
    }

    fn seed_image(&self, target_name: &str, artifact: CloudImageArtifact) {
        self.seed_ref(&artifact.provider_native_ref.reference);
        for replica in &artifact.replicas {
            if let Some(provider_native_id) = &replica.provider_native_id {
                self.seed_ref(provider_native_id);
            }
        }
        self.images_by_target
            .lock()
            .expect("images mutex poisoned")
            .insert(target_name.to_string(), artifact);
    }

    fn fail_delete(&self, reference: &str) {
        self.fail_delete_refs
            .lock()
            .expect("fail delete refs mutex poisoned")
            .insert(reference.to_string());
    }

    fn has_ref(&self, reference: &str) -> bool {
        self.existing_refs
            .lock()
            .expect("existing refs mutex poisoned")
            .contains(reference)
    }

    fn deleted_refs(&self) -> Vec<String> {
        self.deleted_refs.lock().expect("deleted refs mutex poisoned").clone()
    }
}

#[async_trait::async_trait]
impl CloudImageOperations for MockCloudImageOperations {
    async fn check_quota(
        &self,
        _request: &CloudImageCreateRequest,
    ) -> anyhow::Result<CloudImageQuota> {
        Ok(CloudImageQuota::default())
    }

    async fn create_image(
        &self,
        _intent: &CloudImageIntent,
    ) -> anyhow::Result<CloudImageCreateResult> {
        anyhow::bail!("mock cloud image operations does not implement create")
    }

    async fn resolve_image(
        &self,
        request: &CloudImageResolveRequest,
    ) -> anyhow::Result<Option<CloudImageArtifact>> {
        let images = self.images_by_target.lock().expect("images mutex poisoned");
        let existing_refs = self.existing_refs.lock().expect("existing refs mutex poisoned");
        let by_reference = request.reference.as_ref().and_then(|reference| {
            images
                .values()
                .find(|artifact| artifact.provider_native_ref.reference == reference.reference)
                .cloned()
        });
        let artifact = by_reference.or_else(|| images.get(&request.target_name).cloned());
        Ok(artifact
            .filter(|artifact| existing_refs.contains(&artifact.provider_native_ref.reference)))
    }

    async fn wait_operation(
        &self,
        _operation_handle: &str,
    ) -> anyhow::Result<CloudImageOperationStatus> {
        Ok(CloudImageOperationStatus::InProgress)
    }

    async fn delete_image(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> anyhow::Result<CloudImageDeleteOutcome> {
        self.deleted_refs
            .lock()
            .expect("deleted refs mutex poisoned")
            .push(reference.reference.clone());
        if self
            .fail_delete_refs
            .lock()
            .expect("fail delete refs mutex poisoned")
            .contains(&reference.reference)
        {
            anyhow::bail!("simulated cloud delete failure for {}", reference.reference);
        }
        let deleted = self
            .existing_refs
            .lock()
            .expect("existing refs mutex poisoned")
            .remove(&reference.reference);
        Ok(CloudImageDeleteOutcome { deleted })
    }
}

impl ProviderCloudImageOperations for MockCloudImageOperations {
    fn provider(&self) -> &str {
        &self.provider
    }
}

#[derive(Default)]
struct FakeCloudOrchestrator {
    created_images: Mutex<HashMap<String, String>>,
    digests: Mutex<HashMap<String, String>>,
    regional_digests: Mutex<HashMap<(String, String), String>>,
    deleted_images: Mutex<Vec<String>>,
    deleted_image_requests: Mutex<Vec<(String, Option<String>)>>,
    fail_delete_images: Mutex<HashSet<String>>,
}

impl FakeCloudOrchestrator {
    fn seed_digest(&self, image: &str, digest: &str) {
        self.digests
            .lock()
            .expect("digests mutex poisoned")
            .insert(image.to_string(), digest.to_string());
    }

    fn seed_digest_in_region(&self, image: &str, region: &str, digest: &str) {
        self.regional_digests
            .lock()
            .expect("regional digests mutex poisoned")
            .insert((image.to_string(), region.to_string()), digest.to_string());
    }

    fn fail_delete(&self, image: &str) {
        self.fail_delete_images
            .lock()
            .expect("fail delete images mutex poisoned")
            .insert(image.to_string());
    }

    fn deleted_images(&self) -> Vec<String> {
        self.deleted_images.lock().expect("deleted images mutex poisoned").clone()
    }

    fn deleted_image_requests(&self) -> Vec<(String, Option<String>)> {
        self.deleted_image_requests
            .lock()
            .expect("deleted image requests mutex poisoned")
            .clone()
    }

    fn has_regional_image(&self, image: &str, region: &str) -> bool {
        self.regional_digests
            .lock()
            .expect("regional digests mutex poisoned")
            .contains_key(&(image.to_string(), region.to_string()))
    }

    fn delete_image_inner(&self, image: &str, region: Option<&str>) -> Result<(), VmError> {
        self.deleted_images
            .lock()
            .expect("deleted images mutex poisoned")
            .push(image.to_string());
        self.deleted_image_requests
            .lock()
            .expect("deleted image requests mutex poisoned")
            .push((image.to_string(), region.map(str::to_string)));
        if self
            .fail_delete_images
            .lock()
            .expect("fail delete images mutex poisoned")
            .contains(image)
        {
            return Err(VmError::OperationFailed(format!(
                "simulated cloud image delete failure for {image}"
            )));
        }

        if let Some(region) = region {
            let removed = self
                .regional_digests
                .lock()
                .expect("regional digests mutex poisoned")
                .remove(&(image.to_string(), region.to_string()));
            return if removed.is_some() {
                Ok(())
            } else {
                Err(VmError::NotFound(format!("{image} in {region}")))
            };
        }

        let removed = self.digests.lock().expect("digests mutex poisoned").remove(image);
        if removed.is_some() {
            Ok(())
        } else {
            Err(VmError::NotFound(image.to_string()))
        }
    }
}

impl VmOrchestrator for FakeCloudOrchestrator {
    fn id(&self) -> &'static str {
        "aws-ec2"
    }

    fn name(&self) -> &'static str {
        "fake aws ec2"
    }

    fn supported_platforms(&self) -> &'static [&'static str] {
        &["linux"]
    }

    fn is_available(&self) -> bool {
        true
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        Ok(Vec::new())
    }

    fn create_vm(&self, _opts: &VmCreateOptions) -> Result<VmId, VmError> {
        Err(VmError::NotAvailable(self.id()))
    }

    fn start_vm(&self, _vm: &VmId) -> Result<(), VmError> {
        Err(VmError::NotAvailable(self.id()))
    }

    fn stop_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Err(VmError::NotAvailable(self.id()))
    }

    fn delete_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Err(VmError::NotAvailable(self.id()))
    }

    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        self.delete_image_inner(image, None)
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        Ok(VmInfo {
            id: vm.clone(),
            name: vm.clone(),
            state: VmState::Stopped,
            arch: None,
            os: Some("linux".to_string()),
            ssh_endpoint: None,
        })
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        Ok(Vec::new())
    }

    fn exec(&self, _vm: &VmId, _cmd: &[&str], _opts: &ExecOptions) -> Result<ExecResult, VmError> {
        Err(VmError::NotAvailable(self.id()))
    }

    fn copy_to_vm(&self, _vm: &VmId, _host_path: &Path, _guest_path: &str) -> Result<(), VmError> {
        Err(VmError::NotAvailable(self.id()))
    }

    fn copy_from_vm(
        &self,
        _vm: &VmId,
        _guest_path: &str,
        _host_path: &Path,
    ) -> Result<(), VmError> {
        Err(VmError::NotAvailable(self.id()))
    }

    fn ssh_endpoint(&self, _vm: &VmId) -> Result<SshEndpoint, VmError> {
        Err(VmError::NotAvailable(self.id()))
    }

    fn collect_diagnostics(
        &self,
        _vm: &VmId,
        _dest_dir: &Path,
    ) -> Result<Option<PathBuf>, VmError> {
        Ok(None)
    }

    fn finalize_as_image(&self, vm: &VmId, image_name: &str) -> Result<String, VmError> {
        let image_id = format!("ami-{image_name}");
        self.created_images
            .lock()
            .expect("created images mutex poisoned")
            .insert(vm.clone(), image_id.clone());
        self.seed_digest(&image_id, &format!("digest-{image_id}"));
        Ok(image_id)
    }

    fn image_digest(&self, image: &str) -> Result<String, VmError> {
        self.digests
            .lock()
            .expect("digests mutex poisoned")
            .get(image)
            .cloned()
            .ok_or_else(|| VmError::NotFound(image.to_string()))
    }
}

impl CloudOrchestrator for FakeCloudOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "aws-ec2"
    }

    fn delete_image_in_region(&self, image: &str, region: Option<&str>) -> Result<(), VmError> {
        self.delete_image_inner(
            image,
            region.map(str::trim).filter(|region| !region.is_empty()),
        )
    }

    fn create_vm_with_bootstrap(
        &self,
        _opts: &VmCreateOptions,
        _bootstrap: &ah_cloud_bootstrap::BootstrapPayload,
        _tags: &BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        Err(VmError::NotAvailable(self.id()))
    }

    fn list_tagged(&self, _filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        Ok(Vec::new())
    }
}

fn mock_cloud_artifact(
    provider: &str,
    image_id: &str,
    target_name: &str,
    primary_region: &str,
    replicas: Vec<CloudImageReplicaStatus>,
) -> CloudImageArtifact {
    CloudImageArtifact {
        kind: StartingPointArtifactKind::CloudVmImage,
        provider_native_ref: ProviderNativeArtifactRef {
            provider: provider.to_string(),
            reference: image_id.to_string(),
            metadata: BTreeMap::from([
                ("name".to_string(), target_name.to_string()),
                ("region".to_string(), primary_region.to_string()),
            ]),
        },
        native_kind: CloudImageNativeKind::AwsAmi,
        primary_region: primary_region.to_string(),
        replicas,
        provider_native_ids: BTreeMap::from([("image_id".to_string(), image_id.to_string())]),
        cost: CloudImageCostMetadata {
            currency: Some("USD".to_string()),
            estimated_monthly_storage_cost_micros: Some(2_500_000),
            storage_gib_month: Some(10),
            source: Some("mock".to_string()),
        },
        size_bytes: Some(10 * 1024),
        created_at: Some(chrono::Utc::now()),
    }
}

/// Backdate a starting point's `created_at` timestamp by the given number of
/// days. This simulates aged entries for max-age testing.
async fn backdate_created_at(store: &StartingPointStore, id: &str, days_ago: i64) {
    let ts = (chrono::Utc::now() - chrono::Duration::days(days_ago))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    store.update_created_at(id, &ts).await.unwrap();
}

/// Backdate a tombstoned starting point's `tombstoned_at` timestamp by the
/// given number of days. This simulates aged tombstones for retention testing.
async fn backdate_tombstoned_at(store: &StartingPointStore, id: &str, days_ago: i64) {
    let ts = (chrono::Utc::now() - chrono::Duration::days(days_ago))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    store.update_tombstoned_at(id, &ts).await.unwrap();
}

// ---------------------------------------------------------------------------
// Test 1: test_cli_gc_starting_points
// ---------------------------------------------------------------------------

/// GC removes old starting points.
///
/// Inserts several starting points with different ages, runs GC with a
/// short max-age, and verifies that only the expired ones are removed.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cli_gc_starting_points() {
    let mut log = GcTestLog::new("test-cli-gc-starting-points");
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert a recent entry and an old entry.
    store
        .insert(&fixture_params(
            "sp-recent",
            "clean-clone",
            repo,
            "abc",
            1024,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-old", "clean-build", repo, "def", 2048))
        .await
        .unwrap();

    // Backdate the old entry to 100 days ago.
    backdate_created_at(&store, "sp-old", 100).await;

    // Run GC with max-age=30 days via the CLI args interface.
    let args = GcStartingPointsArgs {
        tombstone_retention: 30,
        max_age: 30,
        eviction_threshold: 50 * 1024 * 1024 * 1024, // 50 GiB
        per_repo_quota: 10 * 1024 * 1024 * 1024,     // 10 GiB
        dry_run: false,
        json: false,
        known_repos: None,
    };
    let run_result = args
        .run_with_db_and_deps(
            &db,
            &DefaultSnapshotVerifier,
            &DefaultInUseChecker,
            &DefaultImageGcBackend,
        )
        .await;
    log.record(format!("run_result={run_result:?}"));
    run_result.unwrap_or_else(|error| panic!("GC failed: {error:#}; {}", log.context()));

    // The old entry should have been removed.
    let remaining = store.list_all().await.unwrap();
    assert_eq!(remaining.len(), 1, "only the recent entry should remain");
    assert_eq!(remaining[0].id, "sp-recent");
}

// ---------------------------------------------------------------------------
// Test 2: test_lru_eviction_enforces_cache_limits
// ---------------------------------------------------------------------------

/// LRU eviction triggers when cache exceeds eviction-threshold.
///
/// Inserts entries that collectively exceed the threshold, and verifies
/// that the least-recently-used entries are evicted.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_lru_eviction_enforces_cache_limits() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert 5 entries, each 300 bytes, total 1500 bytes.
    for i in 0..5 {
        let id = format!("sp-lru-{i}");
        store
            .insert(&fixture_params(
                &id,
                "clean-clone",
                repo,
                &format!("commit-{i}"),
                300,
            ))
            .await
            .unwrap();
        // Stagger creation times: sp-lru-0 is oldest, sp-lru-4 is newest.
        // We backdate older entries further back.
        backdate_created_at(&store, &id, (5 - i) as i64).await;
    }

    // Record usage on sp-lru-2 to make it recently used (should survive eviction).
    store.record_usage("sp-lru-2").await.unwrap();

    // Run GC with a 1000-byte eviction threshold — need to evict ~500 bytes.
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365, // High max-age so staleness doesn't interfere.
        eviction_threshold_bytes: 1000,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = DefaultInUseChecker;
    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // At least 2 entries should have been evicted (2 * 300 = 600 bytes reclaimed,
    // bringing total to 900 which is <= 1000).
    assert!(
        !result.evicted_lru.is_empty(),
        "LRU eviction should have removed entries"
    );

    let remaining = store.list_all().await.unwrap();
    let remaining_total: i64 = remaining.iter().map(|r| r.disk_usage_bytes).sum();
    assert!(
        remaining_total <= 1000,
        "remaining total ({remaining_total}) should be within the eviction threshold (1000)"
    );

    // sp-lru-2 should survive because it was recently used.
    let sp2 = store.get("sp-lru-2").await.unwrap();
    assert!(
        sp2.is_some(),
        "sp-lru-2 was recently used and should survive LRU eviction"
    );

    // The oldest entries (sp-lru-0, sp-lru-1) should have been evicted first.
    let evicted_ids: Vec<&str> = result.evicted_lru.iter().map(|e| e.id.as_str()).collect();
    assert!(
        evicted_ids.contains(&"sp-lru-0"),
        "sp-lru-0 (oldest) should be evicted, evicted: {:?}",
        evicted_ids
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_dry_run_lru_local_vm_image_without_provider_backend_reports_json() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/dry-run-lru-local-image.git";
    const GIB: u64 = 1024 * 1024 * 1024;

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-dry-lru-old",
            repo_url: repo,
            commit: "commit-dry-lru-old",
            provider: "qemu",
            reference: "ah-linux-nixos-24.11-agent-harbor-old",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(72 * GIB),
            logical_size_bytes: Some(72 * GIB),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-dry-lru-new",
            repo_url: repo,
            commit: "commit-dry-lru-new",
            provider: "qemu",
            reference: "ah-linux-nixos-24.11-agent-harbor-new",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(69 * GIB),
            logical_size_bytes: Some(69 * GIB),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-dry-lru-old", 20).await;
    backdate_created_at(&store, "sp-dry-lru-new", 10).await;

    let backend = ProductionImageGcBackend::new(
        LocalImageGcBackend::new(Vec::new()),
        CloudImageGcBackend::new(
            SqliteCloudImageIntentStore::new(db.pool(), &tenant),
            Vec::new(),
        ),
    );
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: 50 * GIB,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: true,
    };

    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .expect("dry-run LRU image GC must not require a qemu provider delete backend");
    let json = format_gc_json(&result).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    let old_after = store.get("sp-dry-lru-old").await.unwrap();
    let new_after = store.get("sp-dry-lru-new").await.unwrap();
    let log_path = write_m65_log(
        "test_gc_dry_run_lru_local_vm_image_without_provider_backend_reports_json",
        format!(
            "result={result:#?}\njson={json}\nold_after={old_after:#?}\nnew_after={new_after:#?}\n"
        ),
    );

    assert_eq!(
        result.evicted_lru.len(),
        2,
        "both large local images should be reported as LRU evictions; log={}",
        log_path.display()
    );
    assert_eq!(
        parsed["evicted_lru"].as_array().map(Vec::len),
        Some(2),
        "JSON should report the LRU dry-run evictions; log={}",
        log_path.display()
    );
    assert_eq!(
        parsed["deleted_image_artifacts"].as_array().map(Vec::len),
        Some(2),
        "JSON should report image artifacts that would be deleted; log={}",
        log_path.display()
    );
    assert!(
        result
            .deleted_image_artifacts
            .iter()
            .all(|entry| entry.reason.contains("would be deleted")),
        "dry-run image artifact entries should be worded as planned deletes; log={}",
        log_path.display()
    );
    assert!(
        old_after.is_some() && new_after.is_some(),
        "dry-run must leave DB-owned local image rows in place; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_dry_run_image_removal_phases_do_not_call_provider_delete() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let stale_repo = "https://github.com/test/dry-run-stale.git";
    let orphan_repo = "https://github.com/test/dry-run-orphan.git";
    let corrupt_repo = "https://github.com/test/dry-run-corrupt.git";
    let quota_repo = "https://github.com/test/dry-run-quota.git";
    let tombstone_repo = "https://github.com/test/dry-run-tombstone.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-dry-stale-image",
            repo_url: stale_repo,
            commit: "commit-dry-stale",
            provider: "qemu",
            reference: "local-dry-stale",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(400),
            logical_size_bytes: Some(400),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-dry-stale-image", 90).await;

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-dry-orphan-image",
            repo_url: orphan_repo,
            commit: "commit-dry-orphan",
            provider: "qemu",
            reference: "local-dry-orphan",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(400),
            logical_size_bytes: Some(400),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();

    let mut corrupt_params = image_fixture_params(ImageFixtureParams {
        id: "sp-dry-corrupt-image",
        repo_url: corrupt_repo,
        commit: "commit-dry-corrupt",
        provider: "qemu",
        reference: "local-dry-corrupt",
        kind: StartingPointArtifactKind::LocalVmImage,
        actual_size_bytes: Some(400),
        logical_size_bytes: Some(400),
        cloud_cost_micros: None,
    });
    corrupt_params.disk_usage_bytes = -400;
    store.insert(&corrupt_params).await.unwrap();

    for id in ["sp-dry-quota-image-0", "sp-dry-quota-image-1"] {
        store
            .insert(&image_fixture_params(ImageFixtureParams {
                id,
                repo_url: quota_repo,
                commit: id,
                provider: "qemu",
                reference: id,
                kind: StartingPointArtifactKind::LocalVmImage,
                actual_size_bytes: Some(700),
                logical_size_bytes: Some(700),
                cloud_cost_micros: None,
            }))
            .await
            .unwrap();
    }
    backdate_created_at(&store, "sp-dry-quota-image-0", 2).await;
    backdate_created_at(&store, "sp-dry-quota-image-1", 1).await;

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-dry-tombstone-image",
            repo_url: tombstone_repo,
            commit: "commit-dry-tombstone",
            provider: "qemu",
            reference: "local-dry-tombstone",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(400),
            logical_size_bytes: Some(400),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    store.set_tombstone("sp-dry-tombstone-image").await.unwrap();
    backdate_tombstoned_at(&store, "sp-dry-tombstone-image", 90).await;

    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: 1000,
        known_repos: vec![
            stale_repo.to_string(),
            corrupt_repo.to_string(),
            quota_repo.to_string(),
            tombstone_repo.to_string(),
        ],
        dry_run: true,
    };
    let backend = FailingDeleteImageGcBackend;

    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .expect("dry-run image GC must not invoke provider delete in any removal phase");
    let tombstone_after = store.get_including_tombstoned("sp-dry-tombstone-image").await.unwrap();
    let log_path = write_m65_log(
        "test_gc_dry_run_image_removal_phases_do_not_call_provider_delete",
        format!("result={result:#?}\ntombstone_after={tombstone_after:#?}\n"),
    );

    assert_eq!(
        result.purged_tombstones,
        1,
        "expired image tombstone should be reported in dry-run; log={}",
        log_path.display()
    );
    assert!(
        result.removed_orphaned.iter().any(|entry| entry.id == "sp-dry-orphan-image"),
        "orphan image should be reported in dry-run; log={}",
        log_path.display()
    );
    assert!(
        result.removed_stale.iter().any(|entry| entry.id == "sp-dry-stale-image"),
        "stale image should be reported in dry-run; log={}",
        log_path.display()
    );
    assert!(
        result.removed_corrupted.iter().any(|entry| entry.id == "sp-dry-corrupt-image"),
        "corrupted image should be reported in dry-run; log={}",
        log_path.display()
    );
    assert_eq!(
        result.evicted_per_repo_quota.len(),
        1,
        "per-repo image quota eviction should be reported in dry-run; log={}",
        log_path.display()
    );
    assert_eq!(
        result.deleted_image_artifacts.len(),
        5,
        "each dry-run image removal path should report a planned image delete; log={}",
        log_path.display()
    );
    assert!(
        store.get("sp-dry-stale-image").await.unwrap().is_some()
            && store.get("sp-dry-orphan-image").await.unwrap().is_some()
            && store.get("sp-dry-corrupt-image").await.unwrap().is_some()
            && store.get("sp-dry-quota-image-0").await.unwrap().is_some()
            && tombstone_after.is_some(),
        "dry-run must not remove active or tombstoned image rows; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_dry_run_simulates_removals_between_phases() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let orphan_repo = "https://github.com/test/dry-run-overlap-orphan.git";
    let stale_repo = "https://github.com/test/dry-run-overlap-stale.git";
    let corrupt_repo = "https://github.com/test/dry-run-overlap-corrupt.git";
    let lru_repo = "https://github.com/test/dry-run-overlap-lru.git";

    for (id, repo_url) in [
        ("sp-dry-overlap-orphan", orphan_repo),
        ("sp-dry-overlap-stale", stale_repo),
        ("sp-dry-overlap-corrupt", corrupt_repo),
        ("sp-dry-overlap-lru", lru_repo),
    ] {
        let mut params = image_fixture_params(ImageFixtureParams {
            id,
            repo_url,
            commit: id,
            provider: "qemu",
            reference: id,
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(400),
            logical_size_bytes: Some(400),
            cloud_cost_micros: None,
        });
        if id == "sp-dry-overlap-corrupt" {
            params.disk_usage_bytes = -400;
        }
        store.insert(&params).await.unwrap();
    }

    backdate_created_at(&store, "sp-dry-overlap-orphan", 90).await;
    backdate_created_at(&store, "sp-dry-overlap-stale", 90).await;

    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: 0,
        per_repo_quota_bytes: 0,
        known_repos: vec![
            stale_repo.to_string(),
            corrupt_repo.to_string(),
            lru_repo.to_string(),
        ],
        dry_run: true,
    };
    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &FailingDeleteImageGcBackend,
    )
    .await
    .expect("dry-run should model each removal before evaluating the next phase");
    let remaining = store.list_all().await.unwrap();
    let deleted_ids: HashSet<_> =
        result.deleted_image_artifacts.iter().map(|entry| entry.id.as_str()).collect();
    let log_path = write_m65_log(
        "test_gc_dry_run_simulates_removals_between_phases",
        format!("result={result:#?}\nremaining={remaining:#?}\n"),
    );

    assert_eq!(
        result
            .removed_orphaned
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        vec!["sp-dry-overlap-orphan"],
        "the orphan phase must consume its record for later dry-run phases; log={}",
        log_path.display()
    );
    assert_eq!(
        result.removed_stale.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(),
        vec!["sp-dry-overlap-stale"],
        "the stale phase must not repeat the prior orphan removal; log={}",
        log_path.display()
    );
    assert_eq!(
        result
            .removed_corrupted
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        vec!["sp-dry-overlap-corrupt"],
        "the corruption phase must only see records surviving prior phases; log={}",
        log_path.display()
    );
    assert_eq!(
        result.evicted_lru.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(),
        vec!["sp-dry-overlap-lru"],
        "LRU must only account for records surviving earlier phases; log={}",
        log_path.display()
    );
    assert!(
        result.evicted_per_repo_quota.is_empty(),
        "quota eviction must not repeat records already removed by LRU; log={}",
        log_path.display()
    );
    assert_eq!(
        result.total_space_reclaimed_bytes,
        800,
        "reclaimed storage must count every record exactly once; log={}",
        log_path.display()
    );
    assert_eq!(
        result.deleted_image_artifacts.len(),
        4,
        "each image artifact must have exactly one planned deletion; log={}",
        log_path.display()
    );
    assert_eq!(
        deleted_ids.len(),
        4,
        "planned image deletions must not contain duplicate IDs; log={}",
        log_path.display()
    );
    assert_eq!(
        remaining.len(),
        4,
        "dry-run must leave every database row unchanged; log={}",
        log_path.display()
    );
}

// ---------------------------------------------------------------------------
// Test 3: test_gc_skips_in_use_starting_points
// ---------------------------------------------------------------------------

/// GC and eviction never remove starting points currently in use.
///
/// Marks specific entries as in-use via a mock checker and verifies they
/// survive all GC phases including LRU eviction and max-age removal.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_skips_in_use_starting_points() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert two old entries, one in-use and one not.
    store
        .insert(&fixture_params(
            "sp-in-use",
            "clean-clone",
            repo,
            "abc",
            1024,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-not-in-use",
            "clean-build",
            repo,
            "def",
            2048,
        ))
        .await
        .unwrap();

    // Backdate both to 100 days ago (exceeds max-age).
    backdate_created_at(&store, "sp-in-use", 100).await;
    backdate_created_at(&store, "sp-not-in-use", 100).await;

    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = MockInUseChecker {
        in_use_ids: HashSet::from(["sp-in-use".to_string()]),
    };

    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // sp-not-in-use should be removed (stale).
    assert_eq!(
        result.removed_stale.len(),
        1,
        "one stale entry should be removed"
    );
    assert_eq!(result.removed_stale[0].id, "sp-not-in-use");

    // sp-in-use should be skipped.
    assert!(
        result.skipped_in_use.contains(&"sp-in-use".to_string()),
        "sp-in-use should be in skipped list"
    );

    // sp-in-use should still exist in the database.
    let in_use = store.get("sp-in-use").await.unwrap();
    assert!(in_use.is_some(), "in-use starting point must survive GC");

    // sp-not-in-use should be gone.
    let not_in_use = store.get("sp-not-in-use").await.unwrap();
    assert!(
        not_in_use.is_none(),
        "not-in-use starting point should be removed"
    );
}

// ---------------------------------------------------------------------------
// Test 4: test_gc_removes_stale_by_max_age
// ---------------------------------------------------------------------------

/// GC removes starting points older than the configured max-age.
///
/// Creates entries with different ages and verifies that only entries
/// exceeding max-age are removed while newer ones are preserved.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_removes_stale_by_max_age() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert entries with varying ages.
    store
        .insert(&fixture_params("sp-fresh", "clean-clone", repo, "a1", 1024))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-10d", "clean-build", repo, "a2", 2048))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-50d", "dirty", repo, "a3", 4096))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-100d", "clean-clone", repo, "a4", 8192))
        .await
        .unwrap();

    // Backdate entries.
    backdate_created_at(&store, "sp-10d", 10).await;
    backdate_created_at(&store, "sp-50d", 50).await;
    backdate_created_at(&store, "sp-100d", 100).await;

    // Run GC with max-age = 45 days.
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 45,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = DefaultInUseChecker;
    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // sp-50d and sp-100d should be removed (> 45 days old).
    assert_eq!(
        result.removed_stale.len(),
        2,
        "two stale entries should be removed"
    );
    let stale_ids: Vec<&str> = result.removed_stale.iter().map(|e| e.id.as_str()).collect();
    assert!(stale_ids.contains(&"sp-50d"), "sp-50d should be removed");
    assert!(stale_ids.contains(&"sp-100d"), "sp-100d should be removed");

    // sp-fresh and sp-10d should remain.
    let remaining = store.list_all().await.unwrap();
    assert_eq!(remaining.len(), 2);
    let remaining_ids: Vec<&str> = remaining.iter().map(|r| r.id.as_str()).collect();
    assert!(remaining_ids.contains(&"sp-fresh"));
    assert!(remaining_ids.contains(&"sp-10d"));

    // Verify space reclaimed includes the stale entries.
    assert_eq!(
        result.total_space_reclaimed_bytes,
        4096 + 8192,
        "space reclaimed should be sum of removed entries"
    );
}

// ---------------------------------------------------------------------------
// Test 5: test_gc_enforces_per_repo_quota
// ---------------------------------------------------------------------------

/// Eviction triggers when a single repository's starting points exceed
/// per-repo-quota, evicts oldest entries for that repo.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_enforces_per_repo_quota() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo_big = "https://github.com/test/big-repo.git";
    let repo_small = "https://github.com/test/small-repo.git";

    // Insert 4 entries for big-repo, each 400 bytes = total 1600.
    for i in 0..4 {
        let id = format!("sp-big-{i}");
        store
            .insert(&fixture_params(
                &id,
                "clean-clone",
                repo_big,
                &format!("commit-big-{i}"),
                400,
            ))
            .await
            .unwrap();
        // Stagger: sp-big-0 oldest, sp-big-3 newest.
        backdate_created_at(&store, &id, (4 - i) as i64).await;
    }

    // Insert 1 entry for small-repo, 100 bytes.
    store
        .insert(&fixture_params(
            "sp-small-0",
            "dirty",
            repo_small,
            "commit-s",
            100,
        ))
        .await
        .unwrap();

    // Run GC with per-repo quota = 1000 bytes.
    // big-repo (1600) exceeds, small-repo (100) is fine.
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: 1000,
        known_repos: vec![],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = DefaultInUseChecker;
    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // At least 2 entries from big-repo should be evicted (2 * 400 = 800,
    // leaving 800 which is <= 1000).
    assert!(
        !result.evicted_per_repo_quota.is_empty(),
        "per-repo quota eviction should have removed entries"
    );

    // All evicted entries should be from big-repo.
    for entry in &result.evicted_per_repo_quota {
        assert_eq!(
            entry.repo_url, repo_big,
            "only big-repo entries should be evicted"
        );
    }

    // Verify big-repo is now within quota.
    let big_remaining: Vec<_> = store.list_by_repo(repo_big).await.unwrap();
    let big_total: i64 = big_remaining.iter().map(|r| r.disk_usage_bytes).sum();
    assert!(
        big_total <= 1000,
        "big-repo remaining total ({big_total}) should be within quota (1000)"
    );

    // small-repo should be unaffected.
    let small_remaining = store.list_by_repo(repo_small).await.unwrap();
    assert_eq!(small_remaining.len(), 1, "small-repo should be unaffected");

    // The oldest entries from big-repo should have been evicted first.
    let evicted_ids: Vec<&str> =
        result.evicted_per_repo_quota.iter().map(|e| e.id.as_str()).collect();
    assert!(
        evicted_ids.contains(&"sp-big-0"),
        "sp-big-0 (oldest) should be evicted first"
    );
}

// ---------------------------------------------------------------------------
// Test 6: test_gc_purges_expired_tombstones
// ---------------------------------------------------------------------------

/// GC purges tombstoned records past the configured tombstone-retention period;
/// records within retention are kept.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_purges_expired_tombstones() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert three records: one active, one recently tombstoned, one old tombstone.
    store
        .insert(&fixture_params(
            "sp-active",
            "clean-clone",
            repo,
            "a1",
            1024,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-tomb-recent", "dirty", repo, "a2", 2048))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-tomb-old",
            "clean-build",
            repo,
            "a3",
            4096,
        ))
        .await
        .unwrap();

    // Tombstone the latter two.
    store.set_tombstone("sp-tomb-recent").await.unwrap();
    store.set_tombstone("sp-tomb-old").await.unwrap();

    // Backdate the old tombstone to 60 days ago.
    backdate_tombstoned_at(&store, "sp-tomb-old", 60).await;

    // Run GC with tombstone-retention = 30 days.
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365, // High so staleness doesn't interfere.
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = DefaultInUseChecker;
    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // Only the old tombstone should be purged.
    assert_eq!(
        result.purged_tombstones, 1,
        "only the old tombstone should be purged"
    );

    // The recent tombstone should still exist.
    let recent = store.get_including_tombstoned("sp-tomb-recent").await.unwrap();
    assert!(
        recent.is_some(),
        "recently tombstoned record should survive purge"
    );

    // The old tombstone should be gone.
    let old = store.get_including_tombstoned("sp-tomb-old").await.unwrap();
    assert!(old.is_none(), "old tombstone should be purged");

    // The active record should be unaffected.
    let active = store.get("sp-active").await.unwrap();
    assert!(active.is_some(), "active record should be unaffected");
}

// ---------------------------------------------------------------------------
// Test 7: test_gc_full_sweep_tombstones_missing_snapshots
// ---------------------------------------------------------------------------

/// GC performs full reconciliation sweep, checks all active records against
/// backing snapshots and tombstones any whose backing snapshot is missing.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_full_sweep_tombstones_missing_snapshots() {
    let mut log = GcTestLog::new("test-gc-full-sweep-tombstones-missing-snapshots");
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert three entries.
    store
        .insert(&fixture_params("sp-ok", "clean-clone", repo, "a1", 1024))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-missing-1", "dirty", repo, "a2", 2048))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-missing-2",
            "clean-build",
            repo,
            "a3",
            4096,
        ))
        .await
        .unwrap();

    // Create a verifier that reports sp-missing-1 and sp-missing-2 as missing.
    let verifier = MissingSnapshotVerifier {
        missing_snapshot_ids: HashSet::from([
            "snap-sp-missing-1".to_string(),
            "snap-sp-missing-2".to_string(),
        ]),
    };
    let checker = DefaultInUseChecker;

    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let gc_result = run_gc(&store, &config, &verifier, &checker).await;
    log.record(format!("gc_result={gc_result:?}"));
    let result = gc_result
        .unwrap_or_else(|error| panic!("reconciliation failed: {error:#}; {}", log.context()));

    // Two entries should have been tombstoned.
    assert_eq!(
        result.tombstoned_missing_snapshots.len(),
        2,
        "two entries with missing snapshots should be tombstoned"
    );

    let tombstoned_ids: Vec<&str> =
        result.tombstoned_missing_snapshots.iter().map(|e| e.id.as_str()).collect();
    assert!(tombstoned_ids.contains(&"sp-missing-1"));
    assert!(tombstoned_ids.contains(&"sp-missing-2"));

    // The tombstoned entries should no longer appear in active list.
    let active = store.list_all().await.unwrap();
    assert_eq!(active.len(), 1, "only sp-ok should remain active");
    assert_eq!(active[0].id, "sp-ok");

    // But they should still be visible as tombstoned.
    let m1 = store.get_including_tombstoned("sp-missing-1").await.unwrap().unwrap();
    assert_eq!(m1.status, "tombstone");

    let m2 = store.get_including_tombstoned("sp-missing-2").await.unwrap().unwrap();
    assert_eq!(m2.status, "tombstone");

    // Space reclaimed should include both missing entries.
    assert_eq!(
        result.total_space_reclaimed_bytes,
        2048 + 4096,
        "space reclaimed should include tombstoned entries"
    );
}

#[tokio::test]
#[serial_test::serial(env)]
async fn test_gc_run_with_db_tombstones_deleted_git_snapshot() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = GcTestLog::new("test-gc-run-with-db-tombstones-deleted-git-snapshot");
    let temp = tempfile::tempdir().expect("create Git GC tempdir");
    let cache_home = temp.path().join("cache");
    let cache_home_text = cache_home.to_string_lossy().into_owned();
    let _cache_guard = EnvVarGuard::set("AH_CACHE_HOME", &cache_home_text);
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).expect("create Git GC repository");
    log.run_git(&repo, ["init", "--quiet"]);
    log.run_git(&repo, ["config", "user.name", "GC Snapshot Test"]);
    log.run_git(&repo, ["config", "user.email", "gc-snapshot@example.com"]);
    std::fs::write(repo.join("tracked.txt"), "persisted snapshot\n").expect("write Git GC fixture");
    log.run_git(&repo, ["add", "--", "tracked.txt"]);
    log.run_git(&repo, ["commit", "--quiet", "-m", "initial"]);

    let provider = GitProvider::new();
    let workspace = PreparedWorkspace {
        exec_path: repo,
        working_copy: WorkingCopyMode::InPlace,
        provider: SnapshotProviderKind::Git,
        cleanup_token: "git:inplace:gc-production-wiring".to_string(),
    };
    let snapshot = provider
        .snapshot_now_with_options(
            &workspace,
            Some("gc-production-wiring"),
            SnapshotOptions::default().retained(),
        )
        .unwrap_or_else(|error| panic!("create retained Git snapshot: {error}; {}", log.context()));
    log.record(format!("snapshot={snapshot:?}"));

    let db = Database::open_in_memory().await.expect("open GC database");
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let storage = StorageBackend::FsSnapshot {
        snapshot_id: snapshot.id.clone(),
        provider_kind: snapshot.provider.clone(),
        snapshot_meta: snapshot.meta.clone(),
    };
    store
        .insert(&CreateStartingPointParams {
            id: Some("sp-production-git-missing".to_string()),
            kind: "clean-clone".to_string(),
            repo_url: "https://github.com/test/production-git-missing.git".to_string(),
            base_commit: "persisted-base-commit".to_string(),
            working_copy_patch: None,
            storage_json: serde_json::to_string(&storage).expect("serialize Git storage"),
            disk_usage_bytes: 4096,
            creation_duration_ms: 500,
            artifact: None,
        })
        .await
        .expect("insert persisted Git starting point");

    let shadow_repo =
        PathBuf::from(snapshot.meta.get("shadow_repo").expect("Git snapshot includes shadow_repo"));
    std::fs::remove_dir_all(&shadow_repo).expect("delete Git snapshot shadow repository");
    log.record(format!("deleted_shadow_repo={}", shadow_repo.display()));

    let args = GcStartingPointsArgs {
        tombstone_retention: 30,
        max_age: 365,
        eviction_threshold: u64::MAX,
        per_repo_quota: u64::MAX,
        dry_run: false,
        json: false,
        known_repos: None,
    };
    let run_result = args.run_with_db(&db).await;
    log.record(format!("run_with_db={run_result:?}"));
    run_result.unwrap_or_else(|error| {
        panic!("production GC wiring failed: {error:#}; {}", log.context())
    });

    let record = store
        .get_including_tombstoned("sp-production-git-missing")
        .await
        .expect("read reconciled Git row")
        .expect("Git row remains during tombstone retention");
    log.record(format!(
        "record_status={} tombstoned_at={:?}",
        record.status, record.tombstoned_at
    ));
    assert_eq!(record.status, "tombstone", "{}", log.context());
    assert!(record.tombstoned_at.is_some(), "{}", log.context());
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_does_not_filesystem_verify_valid_image_artifact() {
    let mut log = GcTestLog::new("test-gc-does-not-filesystem-verify-valid-image-artifact");
    let db = Database::open_in_memory().await.expect("open image GC database");
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-image-outside-filesystem-verification",
            repo_url: "https://github.com/test/image-only.git",
            commit: "image-commit",
            provider: "mock-local-vm",
            reference: "mock-image:presence-regression",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(8192),
            logical_size_bytes: Some(16384),
            cloud_cost_micros: None,
        }))
        .await
        .expect("insert valid image starting point");
    let verifier = CountingMissingSnapshotVerifier {
        calls: AtomicUsize::new(0),
    };
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let gc_result = run_gc(&store, &config, &verifier, &DefaultInUseChecker).await;
    log.record(format!("gc_result={gc_result:?}"));
    gc_result.unwrap_or_else(|error| panic!("image GC failed: {error:#}; {}", log.context()));
    let calls = verifier.calls.load(Ordering::Relaxed);
    let record = store
        .get("sp-image-outside-filesystem-verification")
        .await
        .expect("read image row");
    log.record(format!(
        "filesystem_verifier_calls={calls} active={}",
        record.is_some()
    ));
    assert_eq!(calls, 0, "{}", log.context());
    assert!(record.is_some(), "{}", log.context());
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_rejects_inconsistent_image_backing_without_mutation() {
    let mut log = GcTestLog::new("test-gc-rejects-inconsistent-image-backing");
    let db = Database::open_in_memory().await.expect("open inconsistent GC database");
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-inconsistent-image-backing",
            repo_url: "https://github.com/test/inconsistent-image.git",
            commit: "inconsistent-image-commit",
            provider: "mock-local-vm",
            reference: "mock-image:inconsistent-presence",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(4096),
            cloud_cost_micros: None,
        }))
        .await
        .expect("insert inconsistent image starting point");

    // Keep storage_json and artifact_json as a valid image pair, but corrupt
    // the indexed kind. GC must parse the complete persisted contract instead
    // of trusting this indexed discriminator to skip reconciliation.
    sqlx::query(
        "UPDATE starting_points SET artifact_kind = ? WHERE id = ? AND CAST(org_id AS TEXT) = ?",
    )
    .bind(StartingPointArtifactKind::FilesystemSnapshot.as_str())
    .bind("sp-inconsistent-image-backing")
    .bind(tenant.org_id().as_str())
    .execute(db.pool())
    .await
    .expect("corrupt indexed artifact kind");
    log.record("corrupted artifact_kind=filesystem-snapshot for image storage");

    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };
    let error = run_gc(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
    )
    .await
    .expect_err("inconsistent persisted backing must fail GC closed");
    log.record(format!("gc_error={error:#}"));

    let record = store
        .get_including_tombstoned("sp-inconsistent-image-backing")
        .await
        .expect("read inconsistent image row")
        .expect("inconsistent image row remains");
    log.record(format!(
        "record_status={} tombstoned_at={:?}",
        record.status, record.tombstoned_at
    ));
    let error_text = format!("{error:#}");
    assert!(
        error_text.contains("sp-inconsistent-image-backing"),
        "error must identify the inconsistent row; {}",
        log.context()
    );
    assert!(
        error_text.contains("inconsistent image artifact kind"),
        "error must identify the conflicting artifact kind; {}",
        log.context()
    );
    assert_eq!(record.status, "active", "{}", log.context());
    assert!(record.tombstoned_at.is_none(), "{}", log.context());
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_rejects_filesystem_storage_with_image_artifact_without_mutation() {
    let mut log = GcTestLog::new("test-gc-rejects-filesystem-storage-with-image-artifact");
    let db = Database::open_in_memory().await.expect("open inconsistent GC database");
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-filesystem-storage-image-artifact",
            repo_url: "https://github.com/test/filesystem-image-disagreement.git",
            commit: "filesystem-image-disagreement-commit",
            provider: "mock-local-vm",
            reference: "mock-image:filesystem-storage-disagreement",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .expect("insert image starting point");

    let filesystem_storage = StorageBackend::FsSnapshot {
        snapshot_id: "snap-filesystem-storage-image-artifact".to_string(),
        provider_kind: SnapshotProviderKind::Btrfs,
        snapshot_meta: HashMap::new(),
    };
    sqlx::query(
        "UPDATE starting_points SET storage_json = ? WHERE id = ? AND CAST(org_id AS TEXT) = ?",
    )
    .bind(serde_json::to_string(&filesystem_storage).expect("serialize conflicting storage"))
    .bind("sp-filesystem-storage-image-artifact")
    .bind(tenant.org_id().as_str())
    .execute(db.pool())
    .await
    .expect("persist conflicting filesystem storage");
    log.record("replaced image storage_json with filesystem storage");

    let error = run_gc(
        &store,
        &GcConfig {
            tombstone_retention_days: 30,
            max_age_days: 365,
            eviction_threshold_bytes: u64::MAX,
            per_repo_quota_bytes: u64::MAX,
            known_repos: vec![],
            dry_run: false,
        },
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
    )
    .await
    .expect_err("filesystem storage must not hide image artifact ownership");
    let record = store
        .get_including_tombstoned("sp-filesystem-storage-image-artifact")
        .await
        .expect("read inconsistent row")
        .expect("inconsistent row remains owned");
    log.record(format!("error={error:#}\nrecord={record:#?}"));

    let error_text = format!("{error:#}");
    assert!(
        error_text.contains("sp-filesystem-storage-image-artifact")
            && error_text.contains("non-filesystem artifact"),
        "error must identify the cross-kind ownership disagreement; {}",
        log.context()
    );
    assert_eq!(record.status, "active", "{}", log.context());
    assert!(record.tombstoned_at.is_none(), "{}", log.context());
}

#[tokio::test]
#[serial_test::serial(env)]
async fn test_gc_rejects_malformed_filesystem_backing_without_mutation() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = GcTestLog::new("test-gc-rejects-malformed-filesystem-backing");
    let malformed_rows = [
        (
            "sp-empty-filesystem-storage",
            String::new(),
            "empty storage_json",
        ),
        (
            "sp-invalid-filesystem-json",
            "not-valid-json{{{".to_string(),
            "invalid JSON storage_json",
        ),
        (
            "sp-incomplete-filesystem-storage",
            serde_json::json!({
                "type": "fs-snapshot",
                "provider_kind": "btrfs"
            })
            .to_string(),
            "missing snapshot_id",
        ),
    ];
    for (id, storage_json, description) in &malformed_rows {
        let db = Database::open_in_memory().await.expect("open malformed GC database");
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let mut params = fixture_params(
            id,
            "clean-clone",
            "https://github.com/test/malformed-filesystem.git",
            id,
            4096,
        );
        params.storage_json = storage_json.clone();
        store.insert(&params).await.expect("insert malformed filesystem fixture");
        log.record(format!("inserted {id}: {description}"));
        let err = run_gc(
            &store,
            &GcConfig {
                tombstone_retention_days: 30,
                max_age_days: 30,
                eviction_threshold_bytes: u64::MAX,
                per_repo_quota_bytes: u64::MAX,
                known_repos: vec![],
                dry_run: false,
            },
            &DefaultSnapshotVerifier,
            &DefaultInUseChecker,
        )
        .await
        .expect_err("malformed filesystem backing must fail closed");
        let record = store
            .get_including_tombstoned(id)
            .await
            .expect("load malformed filesystem record")
            .expect("malformed filesystem record remains owned");
        log.record(format!("error={err:#}\nrecord={record:#?}\n"));

        assert!(
            format!("{err:#}").contains("Failed to classify persisted backing")
                && format!("{err:#}").contains(id),
            "error must identify the malformed backing and row; {}",
            log.context()
        );
        assert_eq!(record.status, "active", "{id}: {}", log.context());
        assert!(record.tombstoned_at.is_none(), "{id}: {}", log.context());
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_snapshot_presence_error_leaves_record_active() {
    let mut log = GcTestLog::new("test-gc-snapshot-presence-error-leaves-record-active");
    let db = Database::open_in_memory().await.expect("open presence-error GC database");
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    store
        .insert(&fixture_params(
            "sp-presence-error",
            "clean-clone",
            "https://github.com/test/presence-error.git",
            "presence-error-commit",
            2048,
        ))
        .await
        .expect("insert presence-error starting point");
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let error = run_gc(
        &store,
        &config,
        &OperationalErrorSnapshotVerifier,
        &DefaultInUseChecker,
    )
    .await
    .expect_err("operational presence failure must fail GC");
    log.record(format!("gc_error={error:#}"));
    let record = store
        .get_including_tombstoned("sp-presence-error")
        .await
        .expect("read presence-error row")
        .expect("presence-error row remains");
    log.record(format!(
        "record_status={} tombstoned_at={:?}",
        record.status, record.tombstoned_at
    ));
    let error_text = format!("{error:#}");
    assert!(
        error_text.contains("sp-presence-error"),
        "{}",
        log.context()
    );
    assert!(error_text.contains("Btrfs"), "{}", log.context());
    assert!(
        error_text.contains("simulated provider control-plane failure"),
        "{}",
        log.context()
    );
    assert_eq!(record.status, "active", "{}", log.context());
    assert!(record.tombstoned_at.is_none(), "{}", log.context());
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_does_not_tombstone_snapshot_recreated_after_missing_probe() {
    let mut log = GcTestLog::new("test-gc-does-not-tombstone-recreated-snapshot");
    let db = Database::open_in_memory().await.expect("open race GC database");
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    store
        .insert(&fixture_params(
            "sp-recreated-after-missing",
            "clean-clone",
            "https://github.com/test/recreated.git",
            "recreated-commit",
            2048,
        ))
        .await
        .expect("insert race starting point");
    let verifier = MissingThenPresentSnapshotVerifier {
        calls: AtomicUsize::new(0),
    };
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let gc_result = run_gc(&store, &config, &verifier, &DefaultInUseChecker).await;
    log.record(format!("gc_result={gc_result:?}"));
    let result = gc_result
        .unwrap_or_else(|error| panic!("race-aware GC failed: {error:#}; {}", log.context()));
    let record = store
        .get_including_tombstoned("sp-recreated-after-missing")
        .await
        .expect("read recreated race row")
        .expect("recreated race row remains");
    let calls = verifier.calls.load(Ordering::Relaxed);
    log.record(format!(
        "presence_calls={calls} status={} tombstoned_at={:?} result={result:?}",
        record.status, record.tombstoned_at
    ));
    assert_eq!(
        calls,
        2,
        "GC must confirm a Missing observation after claim; {}",
        log.context()
    );
    assert!(
        result.tombstoned_missing_snapshots.is_empty(),
        "{}",
        log.context()
    );
    assert_eq!(record.status, "active", "{}", log.context());
    assert!(record.tombstoned_at.is_none(), "{}", log.context());
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_restores_claim_when_missing_snapshot_confirmation_errors() {
    let mut log = GcTestLog::new("test-gc-restores-claim-after-confirmation-error");
    let db = Database::open_in_memory().await.expect("open confirmation-error GC database");
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    store
        .insert(&fixture_params(
            "sp-confirmation-error",
            "clean-clone",
            "https://github.com/test/confirmation-error.git",
            "confirmation-error-commit",
            2048,
        ))
        .await
        .expect("insert confirmation-error starting point");
    let verifier = MissingThenErrorSnapshotVerifier {
        calls: AtomicUsize::new(0),
    };
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let error = run_gc(&store, &config, &verifier, &DefaultInUseChecker)
        .await
        .expect_err("confirmation failure must fail GC after restoring its claim");
    let record = store
        .get_including_tombstoned("sp-confirmation-error")
        .await
        .expect("read confirmation-error row")
        .expect("confirmation-error row remains");
    let calls = verifier.calls.load(Ordering::Relaxed);
    log.record(format!(
        "presence_calls={calls} error={error:#} status={} tombstoned_at={:?}",
        record.status, record.tombstoned_at
    ));
    let error_text = format!("{error:#}");
    assert_eq!(calls, 2, "{}", log.context());
    assert!(
        error_text.contains(
            "Failed to confirm missing filesystem backing for starting point sp-confirmation-error"
        ),
        "{}",
        log.context()
    );
    assert!(
        error_text.contains("simulated confirmation control-plane failure"),
        "{}",
        log.context()
    );
    assert_eq!(record.status, "active", "{}", log.context());
    assert!(record.tombstoned_at.is_none(), "{}", log.context());
}

// ---------------------------------------------------------------------------
// Test 8: test_gc_removes_orphaned_starting_points
// ---------------------------------------------------------------------------

/// GC removes starting points whose associated repository no longer exists.
///
/// Provides a known-repos list and verifies that entries for repos NOT in the
/// list are removed.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_removes_orphaned_starting_points() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo_known = "https://github.com/test/known-repo.git";
    let repo_orphan = "https://github.com/test/orphan-repo.git";

    // Insert entries for both repos.
    store
        .insert(&fixture_params(
            "sp-known",
            "clean-clone",
            repo_known,
            "a1",
            1024,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-orphan-1",
            "dirty",
            repo_orphan,
            "a2",
            2048,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-orphan-2",
            "clean-build",
            repo_orphan,
            "a3",
            4096,
        ))
        .await
        .unwrap();

    // Run GC with only repo_known in the known-repos list.
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![repo_known.to_string()],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = DefaultInUseChecker;
    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // Both orphan entries should be removed.
    assert_eq!(
        result.removed_orphaned.len(),
        2,
        "two orphaned entries should be removed"
    );
    let orphan_ids: Vec<&str> = result.removed_orphaned.iter().map(|e| e.id.as_str()).collect();
    assert!(orphan_ids.contains(&"sp-orphan-1"));
    assert!(orphan_ids.contains(&"sp-orphan-2"));

    // The known-repo entry should remain.
    let remaining = store.list_all().await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, "sp-known");

    // Space reclaimed should include orphaned entries.
    assert_eq!(
        result.total_space_reclaimed_bytes,
        2048 + 4096,
        "space reclaimed should include orphaned entries"
    );
}

// ---------------------------------------------------------------------------
// Test 9: test_gc_removes_corrupted_starting_points
// ---------------------------------------------------------------------------

/// GC detects and removes corrupted or incomplete starting points.
///
/// Tests corruption that remains parseable by the typed backing contract:
/// negative disk usage. Malformed backing metadata is rejected during
/// reconciliation and covered by the fail-closed regression above.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_removes_corrupted_starting_points() {
    let mut log = GcTestLog::new("test-gc-removes-corrupted-starting-points");
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert a valid entry.
    store
        .insert(&fixture_params("sp-valid", "clean-clone", repo, "a1", 1024))
        .await
        .unwrap();

    // Insert an entry with negative disk_usage_bytes.
    let params_neg_size = fixture_params("sp-neg-size", "clean-clone", repo, "a5", -100);
    // Keep storage_json valid so only the negative size triggers corruption.
    store.insert(&params_neg_size).await.unwrap();

    // Run GC.
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = DefaultInUseChecker;
    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();
    let remaining = store.list_all().await.unwrap();
    log.record(format!("result={result:#?}\nremaining={remaining:#?}\n"));

    // The parseable corrupted entry should be detected.
    assert_eq!(
        result.removed_corrupted.len(),
        1,
        "one corrupted entry should be removed, got: {:?}; {}",
        result.removed_corrupted.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        log.context()
    );

    let corrupted_ids: Vec<&str> = result.removed_corrupted.iter().map(|e| e.id.as_str()).collect();
    assert!(corrupted_ids.contains(&"sp-neg-size"));

    // The valid entry should remain.
    assert_eq!(
        remaining.len(),
        1,
        "only the valid entry should remain; {}",
        log.context()
    );
    assert_eq!(remaining[0].id, "sp-valid", "{}", log.context());

    // Verify reasons contain corruption details.
    for entry in &result.removed_corrupted {
        assert!(
            entry.reason.starts_with("corrupted:"),
            "reason should start with 'corrupted:': {}; {}",
            entry.reason,
            log.context()
        );
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_image_gc_does_not_delete_active_session_artifact() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/image-active.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-image-active",
            repo_url: repo,
            commit: "commit-active",
            provider: "mock-local-vm",
            reference: "local-image-active",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-image-active", 90).await;
    let record = store.get("sp-image-active").await.unwrap().unwrap();
    let backend = MockImageGcBackend::default();
    let artifact = backend.seed_from_record(&record);

    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };
    let verifier = DefaultSnapshotVerifier;
    let checker = MockArtifactInUseChecker {
        in_use_artifact_ids: HashSet::from([artifact.id.as_str().to_string()]),
    };

    let result = run_gc_with_image_backend(&store, &config, &verifier, &checker, &backend)
        .await
        .unwrap();
    let log_path = write_m65_log(
        "test_image_gc_does_not_delete_active_session_artifact",
        format!(
            "result={result:#?}\nartifact_id={}\ndeleted={:?}\n",
            artifact.id,
            backend.deleted_refs()
        ),
    );

    assert!(
        store.get("sp-image-active").await.unwrap().is_some(),
        "active image-backed record must remain; log={}",
        log_path.display()
    );
    assert!(
        backend.has_image("local-image-active"),
        "active image artifact must not be deleted; log={}",
        log_path.display()
    );
    assert!(
        result.skipped_in_use.contains(&"sp-image-active".to_string()),
        "active artifact should be reported as skipped; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_image_gc_session_store_checker_protects_active_and_resumable_artifacts() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let session_store = SessionStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/session-store-image-active.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-image-session-store-running",
            repo_url: repo,
            commit: "commit-session-store-running",
            provider: "mock-local-vm",
            reference: "local-image-session-store-running",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-image-session-store-paused",
            repo_url: repo,
            commit: "commit-session-store-paused",
            provider: "mock-local-vm",
            reference: "local-image-session-store-paused",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-image-session-store-running", 90).await;
    backdate_created_at(&store, "sp-image-session-store-paused", 90).await;
    let running_record = store.get("sp-image-session-store-running").await.unwrap().unwrap();
    let paused_record = store.get("sp-image-session-store-paused").await.unwrap().unwrap();
    let running_artifact: StartingPointArtifact =
        serde_json::from_str(running_record.artifact_json.as_deref().unwrap()).unwrap();
    let paused_artifact: StartingPointArtifact =
        serde_json::from_str(paused_record.artifact_json.as_deref().unwrap()).unwrap();

    test_insert_minimal_session_row(
        db.pool(),
        "session-store-running-image",
        tenant.org_id().as_str(),
    )
    .await
    .unwrap();
    let mut running_session =
        session_store.get("session-store-running-image").await.unwrap().unwrap();
    running_session.status = "running".to_string();
    running_session.base_snapshot_id = Some(running_record.id.clone());
    running_session.starting_point_artifact_identity =
        Some(running_artifact.id.as_str().to_string());
    session_store.update(&running_session).await.unwrap();

    test_insert_minimal_session_row(
        db.pool(),
        "session-store-paused-image",
        tenant.org_id().as_str(),
    )
    .await
    .unwrap();
    let mut session = session_store.get("session-store-paused-image").await.unwrap().unwrap();
    session.status = "paused".to_string();
    session.base_snapshot_id = Some(paused_record.id.clone());
    session.starting_point_artifact_identity = Some(paused_artifact.id.as_str().to_string());
    session_store.update(&session).await.unwrap();

    let backend = MockImageGcBackend::default();
    backend.seed_from_record(&running_record);
    backend.seed_from_record(&paused_record);
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };
    let checker = SessionStoreInUseChecker::new(&db, &tenant);

    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &checker,
        &backend,
    )
    .await
    .unwrap();
    let log_path = write_m65_log(
        "test_image_gc_session_store_checker_protects_active_and_resumable_artifacts",
        format!(
            "result={result:#?}\nrunning_artifact_id={}\npaused_artifact_id={}\ndeleted={:?}\n",
            running_artifact.id,
            paused_artifact.id,
            backend.deleted_refs()
        ),
    );

    assert!(
        store.get("sp-image-session-store-running").await.unwrap().is_some(),
        "DB-backed checker must keep the running starting point record; log={}",
        log_path.display()
    );
    assert!(
        store.get("sp-image-session-store-paused").await.unwrap().is_some(),
        "DB-backed checker must keep the paused starting point record; log={}",
        log_path.display()
    );
    assert!(
        backend.has_image("local-image-session-store-running"),
        "DB-backed checker must keep the running provider image; log={}",
        log_path.display()
    );
    assert!(
        backend.has_image("local-image-session-store-paused"),
        "DB-backed checker must keep the paused provider image; log={}",
        log_path.display()
    );
    assert!(
        result.skipped_in_use.contains(&"sp-image-session-store-running".to_string()),
        "running session should be reported as skipped; log={}",
        log_path.display()
    );
    assert!(
        result.skipped_in_use.contains(&"sp-image-session-store-paused".to_string()),
        "resumable session should be reported as skipped; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_image_gc_atomic_claim_closes_stale_in_use_check_race() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let session_store = SessionStore::new(db.pool(), &tenant);
    let starting_point_id = "sp-image-atomic-gc-claim";
    let repo = "https://github.com/test/atomic-gc-claim.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: starting_point_id,
            repo_url: repo,
            commit: "commit-atomic-gc-claim",
            provider: "mock-local-vm",
            reference: "local-image-atomic-gc-claim",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    backdate_created_at(&store, starting_point_id, 90).await;
    let record = store.get(starting_point_id).await.unwrap().unwrap();
    let artifact: StartingPointArtifact =
        serde_json::from_str(record.artifact_json.as_deref().unwrap()).unwrap();

    test_insert_minimal_session_row(
        db.pool(),
        "session-image-atomic-gc-claim",
        tenant.org_id().as_str(),
    )
    .await
    .unwrap();
    let mut session = session_store.get("session-image-atomic-gc-claim").await.unwrap().unwrap();
    session.status = "provisioning".to_string();
    session.base_snapshot_id = Some(starting_point_id.to_string());
    session.starting_point_artifact_identity = Some(artifact.id.as_str().to_string());
    session_store.update(&session).await.unwrap();

    let backend = MockImageGcBackend::default();
    backend.seed_from_record(&record);
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    // Simulate a GC process whose preliminary checker result became stale
    // immediately before the launch persisted its provisioning session.
    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .unwrap();
    let log_path = write_m65_log(
        "test_image_gc_atomic_claim_closes_stale_in_use_check_race",
        format!(
            "result={result:#?}\nrecord={:?}\ndeleted={:?}\n",
            store.get(starting_point_id).await.unwrap(),
            backend.deleted_refs()
        ),
    );

    assert!(
        store.get(starting_point_id).await.unwrap().is_some(),
        "the transactional claim must preserve the record despite a stale checker result; log={}",
        log_path.display()
    );
    assert!(
        backend.has_image("local-image-atomic-gc-claim"),
        "the provider image must not be touched after the transactional claim loses; log={}",
        log_path.display()
    );
    assert_eq!(
        backend.deleted_refs(),
        Vec::<String>::new(),
        "the provider backend must receive no deletion request; log={}",
        log_path.display()
    );
    assert!(
        result.skipped_in_use.contains(&starting_point_id.to_string()),
        "the atomic claim loss must be reported as in use; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_image_gc_reclaims_stale_cloud_images() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/cloud-image.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-cloud-stale",
            repo_url: repo,
            commit: "commit-cloud",
            provider: "aws-ec2",
            reference: "ami-stale-m65",
            kind: StartingPointArtifactKind::CloudVmImage,
            actual_size_bytes: Some(5 * 1024),
            logical_size_bytes: Some(10 * 1024),
            cloud_cost_micros: Some(2_500_000),
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-cloud-stale", 120).await;
    let record = store.get("sp-cloud-stale").await.unwrap().unwrap();
    let backend = MockImageGcBackend::default();
    backend.seed_from_record(&record);

    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .unwrap();
    let log_path = write_m65_log(
        "test_image_gc_reclaims_stale_cloud_images",
        format!("result={result:#?}\ndeleted={:?}\n", backend.deleted_refs()),
    );

    assert!(
        store.get("sp-cloud-stale").await.unwrap().is_none(),
        "stale cloud image record should be removed after backend delete; log={}",
        log_path.display()
    );
    assert!(
        !backend.has_image("ami-stale-m65"),
        "stale cloud provider image should be deleted; log={}",
        log_path.display()
    );
    assert_eq!(
        result.total_actual_image_bytes_reclaimed,
        5 * 1024,
        "actual image bytes should be reported; log={}",
        log_path.display()
    );
    assert_eq!(
        result.total_logical_image_bytes_reclaimed,
        10 * 1024,
        "logical image bytes should be reported; log={}",
        log_path.display()
    );
    assert_eq!(
        result.total_cloud_storage_cost_reclaimed_micros,
        Some(2_500_000),
        "cloud storage cost should be reclaimed; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cloud_image_gc_uses_configured_cloud_backend() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/configured-cloud-backend.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-configured-cloud-backend",
            repo_url: repo,
            commit: "commit-configured-cloud",
            provider: "aws-ec2",
            reference: "ami-configured-cloud",
            kind: StartingPointArtifactKind::CloudVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: Some(1_250_000),
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-configured-cloud-backend", 90).await;
    let cloud_ops = Arc::new(MockCloudImageOperations::new("aws-ec2"));
    cloud_ops.seed_ref("ami-configured-cloud");
    let backend = CloudImageGcBackend::new(
        SqliteCloudImageIntentStore::new(db.pool(), &tenant),
        vec![cloud_ops.clone()],
    );
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .unwrap();
    let record_after = store.get("sp-configured-cloud-backend").await.unwrap();
    let deleted_refs = cloud_ops.deleted_refs();
    let log_path = write_m65_log(
        "test_cloud_image_gc_uses_configured_cloud_backend",
        format!("result={result:#?}\ndeleted_refs={deleted_refs:#?}\n"),
    );

    assert_eq!(
        deleted_refs,
        vec!["ami-configured-cloud".to_string()],
        "configured cloud backend must receive provider-native delete; log={}",
        log_path.display()
    );
    assert!(
        record_after.is_none(),
        "DB row should be removed after configured cloud delete succeeds; log={}",
        log_path.display()
    );
    assert_eq!(
        result.total_cloud_storage_cost_reclaimed_micros,
        Some(1_250_000),
        "cloud cost should come from the cloud image artifact metadata; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn e2e_image_backed_starting_points_cloud_mock() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let intent_store = SqliteCloudImageIntentStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/m66-cloud-mock.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-m66-cloud-stale",
            repo_url: repo,
            commit: "commit-m66-cloud",
            provider: "aws-ec2",
            reference: "ami-m66-cloud-launch",
            kind: StartingPointArtifactKind::CloudVmImage,
            actual_size_bytes: Some(8 * 1024),
            logical_size_bytes: Some(16 * 1024),
            cloud_cost_micros: Some(4_000_000),
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-m66-cloud-stale", 90).await;

    let mut interrupted_intent = CloudImageIntent::new(
        CloudImageCreateRequest {
            logical_artifact_id: "sp-m66-cloud-interrupted".to_string(),
            provider: "aws-ec2".to_string(),
            source: CloudImageSource::Vm {
                vm_id: "i-m66-build".to_string(),
            },
            target_name: "ah-m66-interrupted-image".to_string(),
            primary_region: "us-east-1".to_string(),
            replica_regions: Vec::new(),
            architecture: "x86_64".to_string(),
            idempotency_token: "idem-m66-interrupted-image".to_string(),
            tags: BTreeMap::from([("ah-owner".to_string(), "m66".to_string())]),
            retention_class: StartingPointRetentionClass::Cache,
        },
        chrono::Utc::now(),
    );
    interrupted_intent.status = CloudImageIntentStatus::RemoteCreateInFlight;
    intent_store.put_intent(interrupted_intent).await.unwrap();

    let cloud_ops = Arc::new(MockCloudImageOperations::new("aws-ec2"));
    cloud_ops.seed_ref("ami-m66-cloud-launch");
    cloud_ops.seed_image(
        "ah-m66-interrupted-image",
        mock_cloud_artifact(
            "aws-ec2",
            "ami-m66-cloud-interrupted",
            "ah-m66-interrupted-image",
            "us-east-1",
            Vec::new(),
        ),
    );
    let backend = CloudImageGcBackend::new(intent_store.clone(), vec![cloud_ops.clone()]);
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .expect("cloud mock image-backed starting-point GC should complete");
    let stale_after = store.get("sp-m66-cloud-stale").await.unwrap();
    let interrupted_after =
        intent_store.get_intent("sp-m66-cloud-interrupted").await.unwrap().unwrap();
    let deleted_refs = cloud_ops.deleted_refs();
    let log_path = write_m65_log(
        "e2e_image_backed_starting_points_cloud_mock",
        format!(
            "result={result:#?}\nstale_after={stale_after:#?}\ninterrupted_after={interrupted_after:#?}\ndeleted_refs={deleted_refs:#?}\n"
        ),
    );

    assert_eq!(
        interrupted_after.status,
        CloudImageIntentStatus::Deleted,
        "reconcile must mark the interrupted cloud image intent deleted; log={}",
        log_path.display()
    );
    assert!(
        stale_after.is_none(),
        "stale cloud image-backed starting point row should be removed after provider delete; log={}",
        log_path.display()
    );
    assert_eq!(
        deleted_refs,
        vec![
            "ami-m66-cloud-interrupted".to_string(),
            "ami-m66-cloud-launch".to_string()
        ],
        "cloud mock backend should delete the interrupted build image before the stale launch image; log={}",
        log_path.display()
    );
    assert!(
        !cloud_ops.has_ref("ami-m66-cloud-interrupted")
            && !cloud_ops.has_ref("ami-m66-cloud-launch"),
        "provider-native mock images should be gone after successful GC; log={}",
        log_path.display()
    );
    assert_eq!(
        result.total_cloud_storage_cost_reclaimed_micros,
        Some(4_000_000),
        "cloud status accounting should report reclaimed storage cost; log={}",
        log_path.display()
    );
    assert_eq!(
        result.deleted_image_artifacts.len(),
        1,
        "stale launch artifact deletion should be reported separately from interrupted intent reconciliation; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cloud_image_gc_keeps_db_row_when_cloud_delete_fails() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/cloud-delete-fails.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-cloud-delete-fails",
            repo_url: repo,
            commit: "commit-cloud-delete-fails",
            provider: "aws-ec2",
            reference: "ami-delete-fails",
            kind: StartingPointArtifactKind::CloudVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-cloud-delete-fails", 90).await;
    let cloud_ops = Arc::new(MockCloudImageOperations::new("aws-ec2"));
    cloud_ops.seed_ref("ami-delete-fails");
    cloud_ops.fail_delete("ami-delete-fails");
    let backend = CloudImageGcBackend::new(
        SqliteCloudImageIntentStore::new(db.pool(), &tenant),
        vec![cloud_ops.clone()],
    );
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let err = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .expect_err("cloud delete failure must fail closed");
    let record_after = store.get("sp-cloud-delete-fails").await.unwrap();
    let log_path = write_m65_log(
        "test_cloud_image_gc_keeps_db_row_when_cloud_delete_fails",
        format!(
            "error={err:#}\nrecord_after={record_after:#?}\ndeleted_refs={:?}\n",
            cloud_ops.deleted_refs()
        ),
    );

    assert!(
        format!("{err:#}").contains("simulated cloud delete failure"),
        "error should preserve cloud delete failure context; log={}",
        log_path.display()
    );
    assert!(
        record_after.is_some(),
        "DB ownership row must remain if provider-native cloud delete fails; log={}",
        log_path.display()
    );
    assert!(
        cloud_ops.has_ref("ami-delete-fails"),
        "provider image should remain after simulated delete failure; log={}",
        log_path.display()
    );
}

#[test]
#[serial_test::serial(env)]
fn test_default_production_image_gc_backend_registers_configured_gcp_cloud_operations() {
    let _env = env_snapshot::EnvSnapshot::take();
    let _project = EnvVarGuard::set("GCP_PROJECT", "m65-gc-registration-project");
    let _token = EnvVarGuard::set("GCP_BEARER_TOKEN", "m65-gc-registration-token");
    let _endpoint = EnvVarGuard::set("GCP_COMPUTE_ENDPOINT", "http://127.0.0.1:1/compute/v1");
    let configured_cloud_provider_count = {
        let runtime = tokio::runtime::Runtime::new().expect("create tokio runtime");
        let db = runtime.block_on(Database::open_in_memory()).unwrap();
        let tenant = TenantContext::default();
        let backend = ProductionImageGcBackend::with_default_backends(&db, &tenant)
            .expect("default production image GC backend should construct");
        backend.configured_cloud_provider_count()
    };
    let log_path = write_m65_log(
        "test_default_production_image_gc_backend_registers_configured_gcp_cloud_operations",
        format!("configured_cloud_provider_count={configured_cloud_provider_count}\n"),
    );

    assert!(
        configured_cloud_provider_count >= 1,
        "configured GCP environment should register a default cloud image operations backend; log={}",
        log_path.display()
    );
}

#[test]
#[serial_test::serial(env)]
fn test_default_cloud_operations_do_not_register_gcp_without_credentials() {
    let _env = env_snapshot::EnvSnapshot::take();
    let _project = EnvVarGuard::set("GCP_PROJECT", "m65-gc-registration-project");
    let _endpoint = EnvVarGuard::set("GCP_COMPUTE_ENDPOINT", "http://127.0.0.1:1/compute/v1");
    let _google_token = EnvVarGuard::remove("GOOGLE_OAUTH_ACCESS_TOKEN");
    let _gcp_token = EnvVarGuard::remove("GCP_BEARER_TOKEN");

    let operations = default_provider_cloud_image_operations();
    let providers: Vec<String> =
        operations.iter().map(|operation| operation.provider().to_string()).collect();
    let log_path = write_m65_log(
        "test_default_cloud_operations_do_not_register_gcp_without_credentials",
        format!("providers={providers:#?}\n"),
    );

    assert!(
        !providers.iter().any(|provider| provider == "gcp-compute"),
        "GCP cloud operations must not register from endpoint-only config; log={}",
        log_path.display()
    );
}

#[test]
#[serial_test::serial(env)]
fn test_default_cloud_operations_register_azure_with_credentials() {
    let _env = env_snapshot::EnvSnapshot::take();
    let _subscription = EnvVarGuard::set(
        "AZURE_SUBSCRIPTION_ID",
        "00000000-0000-0000-0000-000000000000",
    );
    let _token = EnvVarGuard::set("AZURE_ACCESS_TOKEN", "m65-azure-registration-token");
    let _resource_group = EnvVarGuard::set("AZURE_RESOURCE_GROUP", "rg-test");
    let _location = EnvVarGuard::set("AZURE_LOCATION", "eastus");
    let _endpoint = EnvVarGuard::set("AZURE_ENDPOINT", "http://127.0.0.1:1");

    let operations = default_provider_cloud_image_operations();
    let providers: Vec<String> =
        operations.iter().map(|operation| operation.provider().to_string()).collect();
    let log_path = write_m65_log(
        "test_default_cloud_operations_register_azure_with_credentials",
        format!("providers={providers:#?}\n"),
    );

    assert!(
        providers.iter().any(|provider| provider == "azure-vm"),
        "Azure managed image operations should register when AZURE_SUBSCRIPTION_ID and AZURE_ACCESS_TOKEN are configured; log={}",
        log_path.display()
    );
}

#[test]
#[serial_test::serial(env)]
fn test_default_cloud_operations_do_not_register_azure_without_access_token() {
    let _env = env_snapshot::EnvSnapshot::take();
    let _subscription = EnvVarGuard::set(
        "AZURE_SUBSCRIPTION_ID",
        "00000000-0000-0000-0000-000000000000",
    );
    let _token = EnvVarGuard::remove("AZURE_ACCESS_TOKEN");
    let _resource_group = EnvVarGuard::set("AZURE_RESOURCE_GROUP", "rg-test");
    let _location = EnvVarGuard::set("AZURE_LOCATION", "eastus");
    let _endpoint = EnvVarGuard::set("AZURE_ENDPOINT", "http://127.0.0.1:1");

    let operations = default_provider_cloud_image_operations();
    let providers: Vec<String> =
        operations.iter().map(|operation| operation.provider().to_string()).collect();
    let log_path = write_m65_log(
        "test_default_cloud_operations_do_not_register_azure_without_access_token",
        format!("providers={providers:#?}\n"),
    );

    assert!(
        !providers.iter().any(|provider| provider == "azure-vm"),
        "Azure managed image operations must not register without AZURE_ACCESS_TOKEN; log={}",
        log_path.display()
    );
}

#[test]
#[serial_test::serial(env)]
fn test_default_cloud_operations_do_not_register_azure_without_subscription() {
    let _env = env_snapshot::EnvSnapshot::take();
    let _subscription = EnvVarGuard::remove("AZURE_SUBSCRIPTION_ID");
    let _token = EnvVarGuard::set("AZURE_ACCESS_TOKEN", "m65-azure-registration-token");
    let _resource_group = EnvVarGuard::set("AZURE_RESOURCE_GROUP", "rg-test");
    let _location = EnvVarGuard::set("AZURE_LOCATION", "eastus");
    let _endpoint = EnvVarGuard::set("AZURE_ENDPOINT", "http://127.0.0.1:1");

    let operations = default_provider_cloud_image_operations();
    let providers: Vec<String> =
        operations.iter().map(|operation| operation.provider().to_string()).collect();
    let log_path = write_m65_log(
        "test_default_cloud_operations_do_not_register_azure_without_subscription",
        format!("providers={providers:#?}\n"),
    );

    assert!(
        !providers.iter().any(|provider| provider == "azure-vm"),
        "Azure managed image operations must not register without AZURE_SUBSCRIPTION_ID; log={}",
        log_path.display()
    );
}

#[test]
#[serial_test::serial(env)]
fn test_default_cloud_operations_register_hetzner_with_credentials() {
    let _env = env_snapshot::EnvSnapshot::take();
    let _token = EnvVarGuard::set("HCLOUD_TOKEN", "m65-hcloud-registration-token");
    let _location = EnvVarGuard::set("HCLOUD_LOCATION", "fsn1");
    let _endpoint = EnvVarGuard::set("HCLOUD_ENDPOINT", "http://127.0.0.1:1");

    let operations = default_provider_cloud_image_operations();
    let providers: Vec<String> =
        operations.iter().map(|operation| operation.provider().to_string()).collect();
    let log_path = write_m65_log(
        "test_default_cloud_operations_register_hetzner_with_credentials",
        format!("providers={providers:#?}\n"),
    );

    assert!(
        providers.iter().any(|provider| provider == "hetzner-cloud"),
        "Hetzner Cloud operations should register when HCLOUD_TOKEN is configured; log={}",
        log_path.display()
    );
}

#[test]
#[serial_test::serial(env)]
fn test_default_cloud_operations_do_not_register_hetzner_without_credentials() {
    let _env = env_snapshot::EnvSnapshot::take();
    let _token = EnvVarGuard::remove("HCLOUD_TOKEN");
    let _location = EnvVarGuard::set("HCLOUD_LOCATION", "fsn1");
    let _endpoint = EnvVarGuard::set("HCLOUD_ENDPOINT", "http://127.0.0.1:1");

    let operations = default_provider_cloud_image_operations();
    let providers: Vec<String> =
        operations.iter().map(|operation| operation.provider().to_string()).collect();
    let log_path = write_m65_log(
        "test_default_cloud_operations_do_not_register_hetzner_without_credentials",
        format!("providers={providers:#?}\n"),
    );

    assert!(
        !providers.iter().any(|provider| provider == "hetzner-cloud"),
        "Hetzner Cloud operations must not register without HCLOUD_TOKEN; log={}",
        log_path.display()
    );
}

#[test]
#[serial_test::serial(env)]
fn test_default_cloud_operations_register_digitalocean_with_credentials() {
    let _env = env_snapshot::EnvSnapshot::take();
    let _token = EnvVarGuard::set("DIGITALOCEAN_TOKEN", "m65-do-registration-token");
    let _region = EnvVarGuard::set("DO_REGION", "nyc3");
    let _endpoint = EnvVarGuard::set("DO_ENDPOINT", "http://127.0.0.1:1");

    let operations = default_provider_cloud_image_operations();
    let providers: Vec<String> =
        operations.iter().map(|operation| operation.provider().to_string()).collect();
    let log_path = write_m65_log(
        "test_default_cloud_operations_register_digitalocean_with_credentials",
        format!("providers={providers:#?}\n"),
    );

    assert!(
        providers.iter().any(|provider| provider == "digitalocean"),
        "DigitalOcean operations should register when DIGITALOCEAN_TOKEN is configured; log={}",
        log_path.display()
    );
}

#[test]
#[serial_test::serial(env)]
fn test_default_cloud_operations_do_not_register_digitalocean_without_credentials() {
    let _env = env_snapshot::EnvSnapshot::take();
    let _token = EnvVarGuard::remove("DIGITALOCEAN_TOKEN");
    let _region = EnvVarGuard::set("DO_REGION", "nyc3");
    let _endpoint = EnvVarGuard::set("DO_ENDPOINT", "http://127.0.0.1:1");

    let operations = default_provider_cloud_image_operations();
    let providers: Vec<String> =
        operations.iter().map(|operation| operation.provider().to_string()).collect();
    let log_path = write_m65_log(
        "test_default_cloud_operations_do_not_register_digitalocean_without_credentials",
        format!("providers={providers:#?}\n"),
    );

    assert!(
        !providers.iter().any(|provider| provider == "digitalocean"),
        "DigitalOcean operations must not register without DIGITALOCEAN_TOKEN; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_production_image_gc_backend_accepts_injected_live_cloud_operations() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let fake_orchestrator = Arc::new(FakeCloudOrchestrator::default());
    let cloud_ops = Arc::new(
        CloudOrchestratorImageOperations::new(fake_orchestrator)
            .expect("fake cloud orchestrator should produce live image operations"),
    );
    let backend = ProductionImageGcBackend::new(
        LocalImageGcBackend::new(Vec::new()),
        CloudImageGcBackend::new(
            SqliteCloudImageIntentStore::new(db.pool(), &tenant),
            vec![cloud_ops],
        ),
    );
    let log_path = write_m65_log(
        "test_production_image_gc_backend_accepts_injected_live_cloud_operations",
        format!(
            "configured_cloud_provider_count={}\n",
            backend.configured_cloud_provider_count()
        ),
    );

    assert_eq!(
        backend.configured_cloud_provider_count(),
        1,
        "production backend should retain injected cloud image operations; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cloud_orchestrator_image_operations_create_and_resolve_from_vm() {
    let fake_orchestrator = Arc::new(FakeCloudOrchestrator::default());
    let operations = CloudOrchestratorImageOperations::new(fake_orchestrator.clone())
        .expect("fake cloud orchestrator should produce live image operations");
    let intent = CloudImageIntent::new(
        CloudImageCreateRequest {
            logical_artifact_id: "sp-live-cloud-create".to_string(),
            provider: "aws-ec2".to_string(),
            source: CloudImageSource::Vm {
                vm_id: "i-live-source".to_string(),
            },
            target_name: "ah-live-cloud-image".to_string(),
            primary_region: "us-east-1".to_string(),
            replica_regions: Vec::new(),
            architecture: "x86_64".to_string(),
            idempotency_token: "idem-live-cloud-image".to_string(),
            tags: BTreeMap::from([("ah-owner".to_string(), "test".to_string())]),
            retention_class: StartingPointRetentionClass::Cache,
        },
        chrono::Utc::now(),
    );

    let created = operations
        .create_image(&intent)
        .await
        .expect("create-from-VM should use finalize_as_image");
    let artifact = match created {
        CloudImageCreateResult::Ready(artifact) => *artifact,
        CloudImageCreateResult::Operation { handle } => {
            panic!("create-from-VM should be ready, got operation handle {handle}")
        }
    };
    let resolved = operations
        .resolve_image(&CloudImageResolveRequest {
            provider: "aws-ec2".to_string(),
            target_name: "ah-live-cloud-image".to_string(),
            primary_region: "us-east-1".to_string(),
            reference: Some(artifact.provider_native_ref.clone()),
        })
        .await
        .expect("resolve should use image_digest")
        .expect("created image should resolve");
    let log_path = write_m65_log(
        "test_cloud_orchestrator_image_operations_create_and_resolve_from_vm",
        format!("artifact={artifact:#?}\nresolved={resolved:#?}\n"),
    );

    assert_eq!(
        artifact.provider_native_ref.provider,
        "aws-ec2",
        "artifact should retain provider id; log={}",
        log_path.display()
    );
    assert_eq!(
        resolved.provider_native_ref.reference,
        artifact.provider_native_ref.reference,
        "resolve should return the same provider-native reference; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_live_cloud_operations_delete_removes_db_row_after_provider_delete() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/cloud-live-delete-succeeds.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-cloud-live-delete-succeeds",
            repo_url: repo,
            commit: "commit-cloud-live-delete-succeeds",
            provider: "aws-ec2",
            reference: "ami-live-delete-succeeds",
            kind: StartingPointArtifactKind::CloudVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-cloud-live-delete-succeeds", 90).await;

    let fake_orchestrator = Arc::new(FakeCloudOrchestrator::default());
    fake_orchestrator.seed_digest("ami-live-delete-succeeds", "digest-live-delete");
    let cloud_ops = Arc::new(
        CloudOrchestratorImageOperations::new(fake_orchestrator.clone())
            .expect("fake cloud orchestrator should produce live image operations"),
    );
    let backend = ProductionImageGcBackend::new(
        LocalImageGcBackend::new(Vec::new()),
        CloudImageGcBackend::new(
            SqliteCloudImageIntentStore::new(db.pool(), &tenant),
            vec![cloud_ops],
        ),
    );
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .expect("live provider delete should allow stale DB row removal");
    let record_after = store.get("sp-cloud-live-delete-succeeds").await.unwrap();
    let log_path = write_m65_log(
        "test_live_cloud_operations_delete_removes_db_row_after_provider_delete",
        format!(
            "result={result:#?}\nrecord_after={record_after:#?}\ndeleted_images={:#?}\n",
            fake_orchestrator.deleted_images()
        ),
    );

    assert_eq!(
        fake_orchestrator.deleted_images(),
        vec!["ami-live-delete-succeeds".to_string()],
        "live GC must call provider delete before dropping the DB row; log={}",
        log_path.display()
    );
    assert!(
        record_after.is_none(),
        "DB ownership row should be removed after provider delete succeeds; log={}",
        log_path.display()
    );
    assert_eq!(
        result.deleted_image_artifacts.len(),
        1,
        "successful provider delete should be reported as an image artifact deletion; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_live_cloud_operations_delete_uses_replica_region_before_db_row_removal() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/cloud-live-delete-cross-region.git";
    let replicas = vec![
        CloudImageReplicaStatus {
            region: "us-east-1".to_string(),
            state: CloudImageReplicaState::Available,
            provider_native_id: Some("ami-live-primary".to_string()),
            message: None,
        },
        CloudImageReplicaStatus {
            region: "us-west-2".to_string(),
            state: CloudImageReplicaState::Available,
            provider_native_id: Some("ami-live-west-replica".to_string()),
            message: None,
        },
    ];

    let mut params = image_fixture_params(ImageFixtureParams {
        id: "sp-cloud-live-cross-region",
        repo_url: repo,
        commit: "commit-cloud-live-cross-region",
        provider: "aws-ec2",
        reference: "ami-live-primary",
        kind: StartingPointArtifactKind::CloudVmImage,
        actual_size_bytes: Some(4096),
        logical_size_bytes: Some(8192),
        cloud_cost_micros: None,
    });
    add_cloud_replica_metadata(&mut params, &replicas);
    store.insert(&params).await.unwrap();
    backdate_created_at(&store, "sp-cloud-live-cross-region", 90).await;

    let fake_orchestrator = Arc::new(FakeCloudOrchestrator::default());
    fake_orchestrator.seed_digest("ami-live-primary", "digest-live-primary");
    fake_orchestrator.seed_digest_in_region(
        "ami-live-west-replica",
        "us-west-2",
        "digest-live-west-replica",
    );
    let cloud_ops = Arc::new(
        CloudOrchestratorImageOperations::new(fake_orchestrator.clone())
            .expect("fake cloud orchestrator should produce live image operations"),
    );
    let backend = CloudImageGcBackend::new(
        SqliteCloudImageIntentStore::new(db.pool(), &tenant),
        vec![cloud_ops],
    );
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .expect("cross-region replica delete should use the requested region");
    let record_after = store.get("sp-cloud-live-cross-region").await.unwrap();
    let deleted_requests = fake_orchestrator.deleted_image_requests();
    let replica_leftover =
        fake_orchestrator.has_regional_image("ami-live-west-replica", "us-west-2");
    let log_path = write_m65_log(
        "test_live_cloud_operations_delete_uses_replica_region_before_db_row_removal",
        format!(
            "result={result:#?}\nrecord_after={record_after:#?}\ndeleted_requests={deleted_requests:#?}\nreplica_leftover={replica_leftover}\n",
        ),
    );

    assert_eq!(
        deleted_requests,
        vec![
            (
                "ami-live-west-replica".to_string(),
                Some("us-west-2".to_string())
            ),
            ("ami-live-primary".to_string(), None),
        ],
        "live GC must pass replica metadata region to provider delete before dropping the DB row; log={}",
        log_path.display()
    );
    assert!(
        !replica_leftover,
        "cross-region replica should not remain after GC reports success; log={}",
        log_path.display()
    );
    assert!(
        record_after.is_none(),
        "DB ownership row should be removed only after the requested-region replica delete succeeds; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_live_cloud_operations_delete_failure_preserves_db_row() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/cloud-live-delete-fail-closed.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-cloud-live-delete-fail-closed",
            repo_url: repo,
            commit: "commit-cloud-live-delete-fail-closed",
            provider: "aws-ec2",
            reference: "ami-live-delete-fail-closed",
            kind: StartingPointArtifactKind::CloudVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-cloud-live-delete-fail-closed", 90).await;

    let fake_orchestrator = Arc::new(FakeCloudOrchestrator::default());
    fake_orchestrator.seed_digest("ami-live-delete-fail-closed", "digest-live-delete");
    fake_orchestrator.fail_delete("ami-live-delete-fail-closed");
    let cloud_ops = Arc::new(
        CloudOrchestratorImageOperations::new(fake_orchestrator.clone())
            .expect("fake cloud orchestrator should produce live image operations"),
    );
    let backend = ProductionImageGcBackend::new(
        LocalImageGcBackend::new(Vec::new()),
        CloudImageGcBackend::new(
            SqliteCloudImageIntentStore::new(db.pool(), &tenant),
            vec![cloud_ops],
        ),
    );
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let err = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .expect_err("provider delete failure must fail closed");
    let record_after = store.get("sp-cloud-live-delete-fail-closed").await.unwrap();
    let log_path = write_m65_log(
        "test_live_cloud_operations_delete_failure_preserves_db_row",
        format!(
            "error={err:#}\nrecord_after={record_after:#?}\ndeleted_images={:#?}\n",
            fake_orchestrator.deleted_images()
        ),
    );

    assert!(
        format!("{err:#}").contains("simulated cloud image delete failure"),
        "error should identify provider delete failure; log={}",
        log_path.display()
    );
    assert!(
        record_after.is_some(),
        "DB ownership row must remain when provider delete fails; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_live_cloud_operations_missing_image_is_idempotent_noop() {
    let fake_orchestrator = Arc::new(FakeCloudOrchestrator::default());
    let operations = CloudOrchestratorImageOperations::new(fake_orchestrator.clone())
        .expect("fake cloud orchestrator should produce live image operations");
    let reference = ProviderNativeArtifactRef {
        provider: "aws-ec2".to_string(),
        reference: "ami-already-missing".to_string(),
        metadata: BTreeMap::new(),
    };

    let outcome = operations
        .delete_image(&reference)
        .await
        .expect("missing cloud image should be an idempotent delete no-op");
    let log_path = write_m65_log(
        "test_live_cloud_operations_missing_image_is_idempotent_noop",
        format!(
            "outcome={outcome:#?}\ndeleted_images={:#?}\n",
            fake_orchestrator.deleted_images()
        ),
    );

    assert_eq!(
        outcome,
        CloudImageDeleteOutcome { deleted: false },
        "NotFound should permit GC progress without reporting a provider deletion; log={}",
        log_path.display()
    );
    assert_eq!(
        fake_orchestrator.deleted_images(),
        vec!["ami-already-missing".to_string()],
        "delete should still be attempted against the provider-native reference; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cloud_image_gc_fails_closed_without_matching_cloud_operations() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/cloud-no-matching-ops.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-cloud-no-matching-ops",
            repo_url: repo,
            commit: "commit-cloud-no-matching-ops",
            provider: "aws-ec2",
            reference: "ami-no-matching-ops",
            kind: StartingPointArtifactKind::CloudVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-cloud-no-matching-ops", 90).await;
    let backend = CloudImageGcBackend::new(
        SqliteCloudImageIntentStore::new(db.pool(), &tenant),
        Vec::new(),
    );
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let err = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .expect_err("cloud image GC must fail closed when no provider operations match");
    let record_after = store.get("sp-cloud-no-matching-ops").await.unwrap();
    let log_path = write_m65_log(
        "test_cloud_image_gc_fails_closed_without_matching_cloud_operations",
        format!("error={err:#}\nrecord_after={record_after:#?}\n"),
    );

    assert!(
        format!("{err:#}").contains("no provider-native cloud image operations configured"),
        "error should identify the missing cloud operations backend; log={}",
        log_path.display()
    );
    assert!(
        record_after.is_some(),
        "DB ownership row must remain without matching provider operations; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cloud_image_reconcile_deletes_unfinished_intent_without_unrelated_images() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let intent_store = SqliteCloudImageIntentStore::new(db.pool(), &tenant);
    let cloud_ops = Arc::new(MockCloudImageOperations::new("aws-ec2"));
    let mut intent = CloudImageIntent::new(
        CloudImageCreateRequest {
            logical_artifact_id: "sp-cloud-intent-owned".to_string(),
            provider: "aws-ec2".to_string(),
            source: CloudImageSource::Vm {
                vm_id: "i-build-owned".to_string(),
            },
            target_name: "ah-owned-cloud-image".to_string(),
            primary_region: "us-east-1".to_string(),
            replica_regions: Vec::new(),
            architecture: "x86_64".to_string(),
            idempotency_token: "idem-owned-cloud-image".to_string(),
            tags: BTreeMap::from([("ah-owner".to_string(), "test".to_string())]),
            retention_class: StartingPointRetentionClass::Cache,
        },
        chrono::Utc::now(),
    );
    intent.status = CloudImageIntentStatus::RemoteCreateInFlight;
    intent_store.put_intent(intent).await.unwrap();
    cloud_ops.seed_image(
        "ah-owned-cloud-image",
        mock_cloud_artifact(
            "aws-ec2",
            "ami-owned-cloud-intent",
            "ah-owned-cloud-image",
            "us-east-1",
            Vec::new(),
        ),
    );
    cloud_ops.seed_image(
        "ah-unrelated-cloud-image",
        mock_cloud_artifact(
            "aws-ec2",
            "ami-unrelated-cloud",
            "ah-unrelated-cloud-image",
            "us-east-1",
            Vec::new(),
        ),
    );
    let backend = CloudImageGcBackend::new(intent_store.clone(), vec![cloud_ops.clone()]);

    let outcome = backend.reconcile(&[], false).await.unwrap();
    let persisted = intent_store.get_intent("sp-cloud-intent-owned").await.unwrap().unwrap();
    let deleted_refs = cloud_ops.deleted_refs();
    let log_path = write_m65_log(
        "test_cloud_image_reconcile_deletes_unfinished_intent_without_unrelated_images",
        format!("outcome={outcome:#?}\ndeleted_refs={deleted_refs:#?}\npersisted={persisted:#?}\n"),
    );

    assert_eq!(
        deleted_refs,
        vec!["ami-owned-cloud-intent".to_string()],
        "reconcile should delete only the image proven by the unfinished AH intent; log={}",
        log_path.display()
    );
    assert!(
        cloud_ops.has_ref("ami-unrelated-cloud"),
        "unrelated cloud images must not be deleted during intent reconciliation; log={}",
        log_path.display()
    );
    assert_eq!(persisted.status, CloudImageIntentStatus::Deleted);
    assert_eq!(outcome.deleted_orphaned_cloud_images, 1);
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cloud_image_gc_reconcile_adopts_active_build_and_deletes_orphan_intent() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let intent_store = SqliteCloudImageIntentStore::new(db.pool(), &tenant);
    let cloud_ops = Arc::new(MockCloudImageOperations::new("aws-ec2"));
    let repo = "https://github.com/test/m66-cloud-crash-reconcile.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-m66-cloud-active",
            repo_url: repo,
            commit: "commit-m66-cloud-active",
            provider: "aws-ec2",
            reference: "ami-m66-active-build",
            kind: StartingPointArtifactKind::CloudVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: Some(1_000_000),
        }))
        .await
        .unwrap();

    let mut active_intent = CloudImageIntent::new(
        CloudImageCreateRequest {
            logical_artifact_id: "sp-m66-cloud-active-intent".to_string(),
            provider: "aws-ec2".to_string(),
            source: CloudImageSource::Vm {
                vm_id: "i-m66-active-build".to_string(),
            },
            target_name: "ah-m66-active-build".to_string(),
            primary_region: "us-east-1".to_string(),
            replica_regions: Vec::new(),
            architecture: "x86_64".to_string(),
            idempotency_token: "idem-m66-active-build".to_string(),
            tags: BTreeMap::from([("ah-owner".to_string(), "test".to_string())]),
            retention_class: StartingPointRetentionClass::Cache,
        },
        chrono::Utc::now(),
    );
    active_intent.status = CloudImageIntentStatus::RemoteCreateInFlight;
    intent_store.put_intent(active_intent).await.unwrap();
    cloud_ops.seed_image(
        "ah-m66-active-build",
        mock_cloud_artifact(
            "aws-ec2",
            "ami-m66-active-build",
            "ah-m66-active-build",
            "us-east-1",
            Vec::new(),
        ),
    );

    let mut orphan_intent = CloudImageIntent::new(
        CloudImageCreateRequest {
            logical_artifact_id: "sp-m66-cloud-orphan-intent".to_string(),
            provider: "aws-ec2".to_string(),
            source: CloudImageSource::Vm {
                vm_id: "i-m66-orphan-build".to_string(),
            },
            target_name: "ah-m66-orphan-build".to_string(),
            primary_region: "us-east-1".to_string(),
            replica_regions: Vec::new(),
            architecture: "x86_64".to_string(),
            idempotency_token: "idem-m66-orphan-build".to_string(),
            tags: BTreeMap::from([("ah-owner".to_string(), "test".to_string())]),
            retention_class: StartingPointRetentionClass::Cache,
        },
        chrono::Utc::now(),
    );
    orphan_intent.status = CloudImageIntentStatus::RemoteCreateInFlight;
    intent_store.put_intent(orphan_intent).await.unwrap();
    cloud_ops.seed_image(
        "ah-m66-orphan-build",
        mock_cloud_artifact(
            "aws-ec2",
            "ami-m66-orphan-build",
            "ah-m66-orphan-build",
            "us-east-1",
            Vec::new(),
        ),
    );
    cloud_ops.seed_image(
        "ah-m66-unrelated-build",
        mock_cloud_artifact(
            "aws-ec2",
            "ami-m66-unrelated-build",
            "ah-m66-unrelated-build",
            "us-east-1",
            Vec::new(),
        ),
    );

    let mut pending_intent = CloudImageIntent::new(
        CloudImageCreateRequest {
            logical_artifact_id: "sp-m66-cloud-pending-intent".to_string(),
            provider: "aws-ec2".to_string(),
            source: CloudImageSource::Vm {
                vm_id: "i-m66-pending-build".to_string(),
            },
            target_name: "ah-m66-pending-build".to_string(),
            primary_region: "us-east-1".to_string(),
            replica_regions: Vec::new(),
            architecture: "x86_64".to_string(),
            idempotency_token: "idem-m66-pending-build".to_string(),
            tags: BTreeMap::from([("ah-owner".to_string(), "test".to_string())]),
            retention_class: StartingPointRetentionClass::Cache,
        },
        chrono::Utc::now(),
    );
    pending_intent.status = CloudImageIntentStatus::AwaitingRemoteOperation;
    pending_intent.operation_handle = Some("op-m66-still-running".to_string());
    intent_store.put_intent(pending_intent).await.unwrap();

    let backend = ProductionImageGcBackend::new(
        LocalImageGcBackend::new(Vec::new()),
        CloudImageGcBackend::new(intent_store.clone(), vec![cloud_ops.clone()]),
    );

    let outcome = reconcile_image_artifacts(&store, &backend, false).await.unwrap();
    let active_persisted =
        intent_store.get_intent("sp-m66-cloud-active-intent").await.unwrap().unwrap();
    let orphan_persisted =
        intent_store.get_intent("sp-m66-cloud-orphan-intent").await.unwrap().unwrap();
    let pending_persisted =
        intent_store.get_intent("sp-m66-cloud-pending-intent").await.unwrap().unwrap();
    let unfinished_after = intent_store.list_unfinished_intents().await.unwrap();
    let deleted_refs = cloud_ops.deleted_refs();
    let log_path = write_m65_log(
        "test_cloud_image_gc_reconcile_adopts_active_build_and_deletes_orphan_intent",
        format!(
            "outcome={outcome:#?}\nactive_persisted={active_persisted:#?}\norphan_persisted={orphan_persisted:#?}\npending_persisted={pending_persisted:#?}\nunfinished_after={unfinished_after:#?}\ndeleted_refs={deleted_refs:#?}\n",
        ),
    );

    assert_eq!(
        active_persisted.status,
        CloudImageIntentStatus::Ready,
        "active provider image should be adopted instead of deleted; log={}",
        log_path.display()
    );
    assert_eq!(
        active_persisted
            .artifact
            .as_ref()
            .map(|artifact| artifact.provider_native_ref.reference.as_str()),
        Some("ami-m66-active-build"),
        "adopted intent should persist the active provider ref; log={}",
        log_path.display()
    );
    assert!(
        cloud_ops.has_ref("ami-m66-active-build"),
        "active provider image must remain after reconciliation; log={}",
        log_path.display()
    );
    assert_eq!(
        orphan_persisted.status,
        CloudImageIntentStatus::Deleted,
        "orphaned interrupted build should be marked deleted; log={}",
        log_path.display()
    );
    assert_eq!(
        deleted_refs,
        vec!["ami-m66-orphan-build".to_string()],
        "only the orphaned provider image should be deleted; log={}",
        log_path.display()
    );
    assert!(
        cloud_ops.has_ref("ami-m66-unrelated-build"),
        "unrelated provider images must not be deleted; log={}",
        log_path.display()
    );
    assert_eq!(
        pending_persisted.status,
        CloudImageIntentStatus::AwaitingRemoteOperation,
        "operation still in progress should remain unfinished for a later pass; log={}",
        log_path.display()
    );
    assert_eq!(
        unfinished_after
            .iter()
            .map(|intent| intent.logical_artifact_id.as_str())
            .collect::<Vec<_>>(),
        vec!["sp-m66-cloud-pending-intent"],
        "reconciliation should leave only the still-running intent unfinished; log={}",
        log_path.display()
    );
    assert_eq!(
        outcome.adopted_in_flight_builds,
        1,
        "one active interrupted cloud build should be adopted; log={}",
        log_path.display()
    );
    assert_eq!(
        outcome.deleted_orphaned_cloud_images,
        1,
        "one orphaned interrupted cloud build should be deleted; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_cloud_image_gc_deletes_replica_refs_before_primary() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/cloud-replicas.git";
    let replicas = vec![
        CloudImageReplicaStatus {
            region: "us-east-1".to_string(),
            state: CloudImageReplicaState::Available,
            provider_native_id: Some("ami-primary-with-replica".to_string()),
            message: None,
        },
        CloudImageReplicaStatus {
            region: "us-west-2".to_string(),
            state: CloudImageReplicaState::Available,
            provider_native_id: Some("ami-replica-us-west-2".to_string()),
            message: None,
        },
    ];
    let mut params = image_fixture_params(ImageFixtureParams {
        id: "sp-cloud-with-replica",
        repo_url: repo,
        commit: "commit-cloud-replica",
        provider: "aws-ec2",
        reference: "ami-primary-with-replica",
        kind: StartingPointArtifactKind::CloudVmImage,
        actual_size_bytes: Some(4096),
        logical_size_bytes: Some(8192),
        cloud_cost_micros: None,
    });
    add_cloud_replica_metadata(&mut params, &replicas);
    store.insert(&params).await.unwrap();
    backdate_created_at(&store, "sp-cloud-with-replica", 90).await;
    let cloud_ops = Arc::new(MockCloudImageOperations::new("aws-ec2"));
    cloud_ops.seed_ref("ami-primary-with-replica");
    cloud_ops.seed_ref("ami-replica-us-west-2");
    let backend = CloudImageGcBackend::new(
        SqliteCloudImageIntentStore::new(db.pool(), &tenant),
        vec![cloud_ops.clone()],
    );
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .unwrap();
    let deleted_refs = cloud_ops.deleted_refs();
    let record_after = store.get("sp-cloud-with-replica").await.unwrap();
    let log_path = write_m65_log(
        "test_cloud_image_gc_deletes_replica_refs_before_primary",
        format!("result={result:#?}\ndeleted_refs={deleted_refs:#?}\n"),
    );

    assert_eq!(
        deleted_refs,
        vec![
            "ami-replica-us-west-2".to_string(),
            "ami-primary-with-replica".to_string()
        ],
        "replica refs must be deleted explicitly before the primary image; log={}",
        log_path.display()
    );
    assert!(
        record_after.is_none(),
        "DB ownership row should be removed only after replica and primary deletes succeed; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_local_image_gc_backend_deletes_provider_image_before_db_row() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/local-image-backend.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-local-image-backend-stale",
            repo_url: repo,
            commit: "commit-local-backend",
            provider: "mock-local-vm",
            reference: "local-image-backend-stale",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-local-image-backend-stale", 90).await;
    let record = store.get("sp-local-image-backend-stale").await.unwrap().unwrap();
    let adapter = Arc::new(MockLocalImageAdapter::default());
    adapter.seed_from_record(&record);
    let backend = LocalImageGcBackend::new(vec![adapter.clone()]);
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .unwrap();
    let record_after = store.get("sp-local-image-backend-stale").await.unwrap();
    let deleted_refs = adapter.deleted_refs();
    let log_path = write_m65_log(
        "test_local_image_gc_backend_deletes_provider_image_before_db_row",
        format!(
            "result={result:#?}\ndeleted_refs={deleted_refs:#?}\nrecord_after={record_after:#?}\n"
        ),
    );

    assert_eq!(
        deleted_refs,
        vec!["local-image-backend-stale".to_string()],
        "provider-native delete must run for local image artifacts; log={}",
        log_path.display()
    );
    assert!(
        record_after.is_none(),
        "DB row should be removed only after provider delete succeeds; log={}",
        log_path.display()
    );
    assert_eq!(
        result.deleted_image_artifacts.len(),
        1,
        "GC result should report local provider image deletion; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_local_image_gc_reconcile_preserves_active_refs_and_counts_interrupted_builds() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/m66-local-crash-reconcile.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-m66-local-active",
            repo_url: repo,
            commit: "commit-m66-local-active",
            provider: "mock-local-vm",
            reference: "local-m66-active-build",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-m66-cloud-other-provider",
            repo_url: repo,
            commit: "commit-m66-cloud-other-provider",
            provider: "aws-ec2",
            reference: "ami-m66-other-provider",
            kind: StartingPointArtifactKind::CloudVmImage,
            actual_size_bytes: Some(2048),
            logical_size_bytes: Some(4096),
            cloud_cost_micros: Some(500_000),
        }))
        .await
        .unwrap();

    let record = store.get("sp-m66-local-active").await.unwrap().unwrap();
    let adapter = Arc::new(MockLocalImageAdapter::default());
    adapter.seed_from_record(&record);
    adapter.set_reconcile_report(ImageAdapterReconcileReport {
        stale_locks_removed: vec![PathBuf::from("local-m66-stale-build.lock")],
        interrupted_finalizations_removed: vec![PathBuf::from(
            ".local-m66-stale-build.tmp-finalize",
        )],
        stale_create_intents_removed: vec![PathBuf::from("local-m66-stale-create-intent.json")],
    });
    let backend = LocalImageGcBackend::new(vec![adapter.clone()]);

    let outcome = reconcile_image_artifacts(&store, &backend, false).await.unwrap();
    let reconciled_active_refs = adapter.reconciled_active_refs();
    let deleted_refs = adapter.deleted_refs();
    let log_path = write_m65_log(
        "test_local_image_gc_reconcile_preserves_active_refs_and_counts_interrupted_builds",
        format!(
            "outcome={outcome:#?}\nreconciled_active_refs={reconciled_active_refs:#?}\ndeleted_refs={deleted_refs:#?}\nactive_present={}\n",
            adapter.has_image("local-m66-active-build"),
        ),
    );

    assert_eq!(
        reconciled_active_refs,
        vec![vec!["local-m66-active-build".to_string()]],
        "local backend should pass only active refs for the matching adapter provider; log={}",
        log_path.display()
    );
    assert_eq!(
        outcome.stale_locks_removed,
        1,
        "stale local build locks should be counted; log={}",
        log_path.display()
    );
    assert_eq!(
        outcome.partial_finalizations_removed,
        1,
        "interrupted local finalization artifacts should be counted; log={}",
        log_path.display()
    );
    assert_eq!(
        outcome.stale_create_intents_removed,
        1,
        "stale local create intents should be counted; log={}",
        log_path.display()
    );
    assert!(
        adapter.has_image("local-m66-active-build"),
        "active local image ref must not be deleted during reconcile; log={}",
        log_path.display()
    );
    assert!(
        deleted_refs.is_empty(),
        "reconcile should not call provider delete for active refs; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_image_gc_default_backend_fails_closed_without_deleting_record() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/default-backend-image.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-image-no-backend",
            repo_url: repo,
            commit: "commit-no-backend",
            provider: "aws-ec2",
            reference: "ami-no-backend-m65",
            kind: StartingPointArtifactKind::CloudVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-image-no-backend", 120).await;

    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let err = run_gc(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
    )
    .await
    .expect_err("default image backend must fail closed for real image deletion");
    let record_after = store.get("sp-image-no-backend").await.unwrap();
    let log_path = write_m65_log(
        "test_image_gc_default_backend_fails_closed_without_deleting_record",
        format!("error={err:#}\nrecord_after={record_after:#?}\n"),
    );

    assert!(
        err.to_string().contains("Failed to delete image artifact")
            || format!("{err:#}").contains("no provider-native image GC backend configured"),
        "error should identify the missing provider backend; log={}",
        log_path.display()
    );
    assert!(
        record_after.is_some(),
        "DB ownership row must remain when provider image deletion cannot be proven; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_gc_image_reconcile_fails_closed_before_backend_for_malformed_active_row() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/missing-artifact-metadata.git";

    store
        .insert(&CreateStartingPointParams {
            id: Some("sp-image-missing-artifact-json".to_string()),
            kind: "clean-build".to_string(),
            repo_url: repo.to_string(),
            base_commit: "commit-missing-artifact-json".to_string(),
            working_copy_patch: None,
            storage_json: serde_json::json!({
                "type": "image-artifact",
                "layer": 4,
                "artifact_identity": "artifact-missing-json",
                "provider": "aws-ec2",
                "reference": "ami-missing-json-m65",
            })
            .to_string(),
            disk_usage_bytes: 8192,
            creation_duration_ms: 250,
            artifact: None,
        })
        .await
        .unwrap();
    backdate_created_at(&store, "sp-image-missing-artifact-json", 120).await;

    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };
    let backend = MockImageGcBackend::default();

    let err = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .expect_err("image-backed records without artifact metadata must fail closed");
    let record_after = store
        .get_including_tombstoned("sp-image-missing-artifact-json")
        .await
        .unwrap()
        .expect("malformed ownership row remains");
    let reconcile_calls = backend.reconciled_refs();
    let log_path = write_m65_log(
        "test_gc_image_reconcile_fails_closed_before_backend_for_malformed_active_row",
        format!(
            "error={err:#}\nrecord_after={record_after:#?}\nreconcile_calls={reconcile_calls:#?}\n"
        ),
    );
    let log_context = test_log_context(&log_path);

    assert!(
        format!("{err:#}").contains("Failed to classify persisted backing")
            && format!("{err:#}").contains("no artifact metadata"),
        "error should explain that image ownership metadata is incomplete before reconciliation; {log_context}"
    );
    assert_eq!(
        record_after.status, "active",
        "DB ownership row must remain active when backing classification fails; {log_context}"
    );
    assert!(
        record_after.tombstoned_at.is_none(),
        "classification failure must not tombstone DB ownership; {log_context}"
    );
    assert!(
        reconcile_calls.is_empty(),
        "provider reconciliation must not run before every active ownership row validates; {log_context}"
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_image_gc_reconcile_receives_all_owned_image_refs() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/reconcile-owned-image.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-image-owned-not-in-use",
            repo_url: repo,
            commit: "commit-owned-image",
            provider: "mock-local-vm",
            reference: "local-owned-not-in-use",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(4096),
            logical_size_bytes: Some(8192),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();

    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };
    let backend = MockImageGcBackend::default();

    let result = run_gc_with_image_backend(
        &store,
        &config,
        &DefaultSnapshotVerifier,
        &DefaultInUseChecker,
        &backend,
    )
    .await
    .unwrap();
    let reconciled_refs = backend.reconciled_refs();
    let record_after = store.get("sp-image-owned-not-in-use").await.unwrap();
    let log_path = write_m65_log(
        "test_image_gc_reconcile_receives_all_owned_image_refs",
        format!("result={result:#?}\nreconciled_refs={reconciled_refs:#?}\n"),
    );

    assert!(
        reconciled_refs
            .iter()
            .any(|refs| refs.iter().any(|reference| reference == "local-owned-not-in-use")),
        "reconcile must receive DB-owned image refs even when they are not session-in-use; log={}",
        log_path.display()
    );
    assert!(
        record_after.is_some(),
        "non-stale image-backed record should remain after reconcile-only GC; log={}",
        log_path.display()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn test_image_status_reports_actual_and_logical_sizes() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);
    let repo = "https://github.com/test/status-image.git";

    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-status-local",
            repo_url: repo,
            commit: "commit-local",
            provider: "mock-local-vm",
            reference: "local-status",
            kind: StartingPointArtifactKind::LocalVmImage,
            actual_size_bytes: Some(1_000),
            logical_size_bytes: Some(10_000),
            cloud_cost_micros: None,
        }))
        .await
        .unwrap();
    store
        .insert(&image_fixture_params(ImageFixtureParams {
            id: "sp-status-cloud",
            repo_url: repo,
            commit: "commit-cloud",
            provider: "aws-ec2",
            reference: "ami-status",
            kind: StartingPointArtifactKind::CloudVmImage,
            actual_size_bytes: Some(2_000),
            logical_size_bytes: Some(20_000),
            cloud_cost_micros: Some(3_000_000),
        }))
        .await
        .unwrap();

    let records = store.list_all().await.unwrap();
    let summary = ImageArtifactSizeSummary::from_records(&records).unwrap();
    let stats = ah_domain_types::starting_point::StorageStats {
        total_size_bytes: records.iter().map(|record| record.disk_usage_bytes as u64).sum(),
        starting_point_count: records.len() as u64,
        oldest_age: None,
        per_repo: vec![],
    };
    let json = format_status_json_with_image_sizes(&stats, &[], Some(&summary)).unwrap();
    let text = format_status_text_with_image_sizes(&stats, &[], Some(&summary));

    let mut actual_overflow_records = records.clone();
    for (index, record) in actual_overflow_records.iter_mut().enumerate() {
        mutate_record_artifact(record, |artifact| {
            artifact.actual_size_bytes = Some(if index == 0 { u64::MAX } else { 1 });
            artifact.logical_size_bytes = Some(0);
            artifact.cloud_storage_cost = None;
        });
    }
    let actual_overflow = ImageArtifactSizeSummary::from_records(&actual_overflow_records)
        .expect_err("actual image storage totals must reject u64 overflow");

    let mut logical_overflow_records = records.clone();
    for (index, record) in logical_overflow_records.iter_mut().enumerate() {
        mutate_record_artifact(record, |artifact| {
            artifact.actual_size_bytes = Some(0);
            artifact.logical_size_bytes = Some(if index == 0 { u64::MAX } else { 1 });
            artifact.cloud_storage_cost = None;
        });
    }
    let logical_overflow = ImageArtifactSizeSummary::from_records(&logical_overflow_records)
        .expect_err("logical image storage totals must reject u64 overflow");

    let mut cost_overflow_records = records.clone();
    for (index, record) in cost_overflow_records.iter_mut().enumerate() {
        mutate_record_artifact(record, |artifact| {
            artifact.actual_size_bytes = Some(0);
            artifact.logical_size_bytes = Some(0);
            artifact.cloud_storage_cost = Some(StartingPointCloudStorageCost {
                currency: Some("USD".to_string()),
                estimated_monthly_storage_cost_micros: Some(if index == 0 { u64::MAX } else { 1 }),
                storage_gib_month: None,
                source: Some("overflow-regression".to_string()),
            });
        });
    }
    let cost_overflow = ImageArtifactSizeSummary::from_records(&cost_overflow_records)
        .expect_err("cloud image storage cost totals must reject u64 overflow");

    let mut mixed_currency_records = records.clone();
    for (index, record) in mixed_currency_records.iter_mut().enumerate() {
        mutate_record_artifact(record, |artifact| {
            artifact.actual_size_bytes = Some(0);
            artifact.logical_size_bytes = Some(0);
            artifact.cloud_storage_cost = Some(StartingPointCloudStorageCost {
                currency: (index != 0).then(|| "USD".to_string()),
                estimated_monthly_storage_cost_micros: Some(1),
                storage_gib_month: None,
                source: Some("currency-regression".to_string()),
            });
        });
    }
    let mixed_currency = ImageArtifactSizeSummary::from_records(&mixed_currency_records)
        .expect_err("known and unknown cloud cost currencies must not be combined");

    let log_path = write_m65_log(
        "test_image_status_reports_actual_and_logical_sizes",
        format!(
            "summary={summary:#?}\njson={json}\ntext=\n{text}\n\
             actual_overflow={actual_overflow:#}\n\
             logical_overflow={logical_overflow:#}\n\
             cost_overflow={cost_overflow:#}\n\
             mixed_currency={mixed_currency:#}\n"
        ),
    );
    let log_context = test_log_context(&log_path);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();

    assert_eq!(
        summary.artifact_count, 2,
        "all persisted image artifacts must be counted; {log_context}",
    );
    assert_eq!(
        summary.actual_size_bytes, 3_000,
        "actual sizes must be summed independently from logical sizes; {log_context}",
    );
    assert_eq!(
        summary.logical_size_bytes, 30_000,
        "logical sizes must not be confused with sparse disk usage; {log_context}",
    );
    assert_eq!(
        parsed["image_artifacts"]["artifact_count"], 2,
        "JSON status should expose the image artifact count; {log_context}",
    );
    assert_eq!(
        parsed["image_artifacts"]["actual_size_bytes"], 3_000,
        "JSON status should expose actual size; {log_context}",
    );
    assert_eq!(
        parsed["image_artifacts"]["logical_size_bytes"], 30_000,
        "JSON status should expose logical size; {log_context}",
    );
    assert_eq!(
        parsed["image_artifacts"]["cloud_storage_cost_micros"], 3_000_000,
        "JSON status should expose cloud storage cost; {log_context}",
    );
    assert!(
        text.contains("  Artifacts:      2\n")
            && text.contains("  Logical size:   29.3 KiB\n")
            && text.contains("  Actual size:    2.9 KiB\n")
            && text.contains("  Cloud storage:  3000000 micros/month (USD)\n"),
        "text status should report exact image telemetry values; {log_context}",
    );
    assert!(
        actual_overflow.to_string().contains("actual image size overflow"),
        "actual image size overflow must fail with context; {log_context}",
    );
    assert!(
        logical_overflow.to_string().contains("logical image size overflow"),
        "logical image size overflow must fail with context; {log_context}",
    );
    assert!(
        cost_overflow.to_string().contains("cloud image storage cost overflow"),
        "cloud image cost overflow must fail with context; {log_context}",
    );
    assert!(
        mixed_currency.to_string().contains("mixed currencies"),
        "known and missing cloud cost currencies must fail closed; {log_context}",
    );
}

#[test]
#[serial_test::parallel(env)]
fn test_image_status_text_reports_image_only_cache() {
    let summary = ImageArtifactSizeSummary {
        artifact_count: 2,
        logical_size_bytes: 30_000,
        actual_size_bytes: 3_000,
        cloud_storage_cost_micros: Some(3_000_000),
        cloud_storage_cost_currency: Some("USD".to_string()),
    };
    let stats = StorageStats {
        total_size_bytes: 0,
        starting_point_count: 0,
        oldest_age: None,
        per_repo: vec![],
    };

    let text = format_status_text_with_image_sizes(&stats, &[], Some(&summary));
    let log_path = write_m65_log(
        "test_image_status_text_reports_image_only_cache",
        format!("summary={summary:#?}\ntext=\n{text}\n"),
    );
    let log_context = test_log_context(&log_path);

    assert_eq!(
        text,
        concat!(
            "Starting Points Cache Status\n",
            "=============================\n\n",
            "  Total entries:  0\n",
            "  Total size:     0 B\n\n",
            "Image Artifacts:\n",
            "  Artifacts:      2\n",
            "  Logical size:   29.3 KiB\n",
            "  Actual size:    2.9 KiB\n",
            "  Cloud storage:  3000000 micros/month (USD)\n",
        ),
        "text status must report image telemetry without filesystem entries; {log_context}",
    );
}
