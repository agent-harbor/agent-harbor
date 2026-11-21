// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider-neutral adapters for local image-backed starting-point artifacts.
//!
//! The Layer-4 builder records [`ProviderNativeArtifactRef`] values in the
//! starting-point artifact store. This module is the local substrate boundary
//! that can resolve those refs back to concrete OCI images, QCOW2 files, Tart
//! images, or Lima instance images without teaching higher layers provider
//! specific command lines or filesystem layouts.

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArtifactKind, StartingPointRetentionClass,
};
use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Provider-reported local image size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageArtifactSize {
    /// Bytes consumed by the local backing store, when available.
    pub actual_bytes: Option<u64>,
    /// Virtual, uncompressed, or guest-visible bytes, when available.
    pub logical_bytes: Option<u64>,
}

impl ImageArtifactSize {
    fn from_actual(actual_bytes: u64) -> Self {
        Self {
            actual_bytes: Some(actual_bytes),
            logical_bytes: None,
        }
    }
}

/// A resolved local image artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalImageArtifact {
    /// Provider-neutral artifact kind to store in `StartingPointArtifact`.
    pub kind: StartingPointArtifactKind,
    /// Provider-native reference used for later launch, cleanup, and repair.
    pub provider_native_ref: ProviderNativeArtifactRef,
    /// Provider-reported size metadata.
    pub size: ImageArtifactSize,
    /// Adapter-local creation timestamp, when the substrate exposes one.
    pub created_at: Option<DateTime<Utc>>,
    /// Retention class persisted by the adapter or defaulted to cache.
    pub retention_class: StartingPointRetentionClass,
}

/// Request to materialize a provider-native source into a pending local image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageCreateRequest {
    /// Existing source image/disk to copy, clone, or tag.
    pub source: ProviderNativeArtifactRef,
    /// Final image ref that a later [`StartingPointImageAdapter::finalize`]
    /// call should publish.
    pub target: ProviderNativeArtifactRef,
    /// Initial retention class for the final artifact.
    pub retention_class: StartingPointRetentionClass,
}

/// Pending image created by [`StartingPointImageAdapter::create`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingLocalImage {
    /// Provider-neutral artifact kind.
    pub kind: StartingPointArtifactKind,
    /// Temporary provider-native reference.
    pub staging_ref: ProviderNativeArtifactRef,
    /// Final provider-native reference.
    pub target_ref: ProviderNativeArtifactRef,
    /// Retention class to apply after finalization.
    pub retention_class: StartingPointRetentionClass,
}

/// Request to publish a pending local image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageFinalizeRequest {
    /// Pending image returned by [`StartingPointImageAdapter::create`].
    pub pending: PendingLocalImage,
}

/// Delete result. Deleting a missing artifact is intentionally idempotent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageDeleteOutcome {
    /// Whether a backing artifact was removed.
    pub deleted: bool,
}

/// Reconcile options for local image stores.
#[derive(Clone, Debug)]
pub struct ImageAdapterReconcileOptions {
    /// Provider-native refs currently used by active or resumable sessions.
    pub active_refs: Vec<ProviderNativeArtifactRef>,
    /// Minimum age before orphan lock/temp files are considered stale.
    pub stale_after: Duration,
}

impl Default for ImageAdapterReconcileOptions {
    fn default() -> Self {
        Self {
            active_refs: Vec::new(),
            stale_after: Duration::from_secs(60 * 60),
        }
    }
}

/// Cleanup report from [`StartingPointImageAdapter::reconcile`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageAdapterReconcileReport {
    /// Stale lock files removed from a managed local image store.
    pub stale_locks_removed: Vec<PathBuf>,
    /// Interrupted finalization/copy temp files removed.
    pub interrupted_finalizations_removed: Vec<PathBuf>,
    /// Stale create-intent sidecars removed after their target/staging files
    /// no longer represented an in-flight image mutation.
    pub stale_create_intents_removed: Vec<PathBuf>,
}

/// Provider-neutral local image artifact adapter.
#[async_trait]
pub trait StartingPointImageAdapter: Send + Sync {
    /// Adapter provider name used in [`ProviderNativeArtifactRef::provider`].
    fn provider(&self) -> &str;

    /// Artifact kind produced by this adapter.
    fn artifact_kind(&self) -> StartingPointArtifactKind;

    /// List local images visible to this adapter.
    async fn list(&self) -> Result<Vec<LocalImageArtifact>>;

    /// Resolve a provider-native ref to a local image, or `None` if missing.
    async fn resolve(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<Option<LocalImageArtifact>>;

    /// Create a pending local image. Retrying with the same target is allowed.
    async fn create(&self, request: ImageCreateRequest) -> Result<PendingLocalImage>;

    /// Atomically publish a pending local image. Retrying after a successful
    /// publish returns the already-finalized artifact.
    async fn finalize(&self, request: ImageFinalizeRequest) -> Result<LocalImageArtifact>;

    /// Delete a local image if present.
    async fn delete(&self, reference: &ProviderNativeArtifactRef) -> Result<ImageDeleteOutcome>;

    /// Return provider-reported size metadata.
    async fn size(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<Option<ImageArtifactSize>>;

    /// Update adapter-local retention metadata.
    async fn set_retention(
        &self,
        reference: &ProviderNativeArtifactRef,
        retention_class: StartingPointRetentionClass,
    ) -> Result<()>;

    /// Clean up stale lock files and interrupted image finalization artifacts.
    async fn reconcile(
        &self,
        options: ImageAdapterReconcileOptions,
    ) -> Result<ImageAdapterReconcileReport>;
}

/// Captured output from a command-backed adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageCommandOutput {
    pub status_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl ImageCommandOutput {
    pub fn success(stdout: impl Into<String>) -> Self {
        Self {
            status_code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn ensure_success(&self, program: &str, args: &[String]) -> Result<()> {
        if self.status_code == 0 {
            return Ok(());
        }
        bail!(
            "{} {:?} failed with status {}: {}",
            program,
            args,
            self.status_code,
            self.stderr.trim()
        );
    }
}

/// Injectable command runner for deterministic tests of CLI-backed adapters.
pub trait ImageCommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[String]) -> Result<ImageCommandOutput>;
}

/// Production command runner.
#[derive(Clone, Debug, Default)]
pub struct SystemImageCommandRunner;

impl ImageCommandRunner for SystemImageCommandRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<ImageCommandOutput> {
        let output = Command::new(program)
            .args(args)
            .reliable_output()
            .with_context(|| format!("spawn {program}"))?;
        Ok(ImageCommandOutput {
            status_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

#[derive(Default)]
struct RetentionIndex {
    values: Mutex<HashMap<String, StartingPointRetentionClass>>,
}

impl RetentionIndex {
    fn get(&self, reference: &ProviderNativeArtifactRef) -> StartingPointRetentionClass {
        self.values
            .lock()
            .expect("retention index mutex poisoned")
            .get(&retention_key(reference))
            .copied()
            .unwrap_or(StartingPointRetentionClass::Cache)
    }

    fn set(
        &self,
        reference: &ProviderNativeArtifactRef,
        retention_class: StartingPointRetentionClass,
    ) {
        self.values
            .lock()
            .expect("retention index mutex poisoned")
            .insert(retention_key(reference), retention_class);
    }

    fn remove(&self, reference: &ProviderNativeArtifactRef) {
        self.values
            .lock()
            .expect("retention index mutex poisoned")
            .remove(&retention_key(reference));
    }
}

fn retention_key(reference: &ProviderNativeArtifactRef) -> String {
    format!("{}\0{}", reference.provider, reference.reference)
}

fn now_nanos() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
}

fn provider_ref(provider: &str, reference: impl Into<String>) -> ProviderNativeArtifactRef {
    ProviderNativeArtifactRef {
        provider: provider.to_string(),
        reference: reference.into(),
        metadata: BTreeMap::new(),
    }
}

fn parse_retention(value: &str) -> StartingPointRetentionClass {
    match value.trim() {
        "ephemeral" => StartingPointRetentionClass::Ephemeral,
        "protected" => StartingPointRetentionClass::Protected,
        _ => StartingPointRetentionClass::Cache,
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct LocalImageCreateIntent {
    source: ProviderNativeArtifactRef,
    target: ProviderNativeArtifactRef,
    retention_class: StartingPointRetentionClass,
    recorded_at: DateTime<Utc>,
    staging_reference: Option<String>,
}

/// Filesystem-backed QCOW2/local disk image adapter.
#[derive(Debug)]
pub struct Qcow2ImageAdapter {
    image_dir: PathBuf,
}

impl Qcow2ImageAdapter {
    pub fn new(image_dir: impl Into<PathBuf>) -> Self {
        Self {
            image_dir: image_dir.into(),
        }
    }

    pub fn provider_ref(alias: impl Into<String>) -> ProviderNativeArtifactRef {
        provider_ref("qcow2", alias)
    }

    fn image_path(&self, reference: &ProviderNativeArtifactRef) -> Result<PathBuf> {
        if reference.provider != self.provider() {
            bail!(
                "provider mismatch: expected {}, got {}",
                self.provider(),
                reference.provider
            );
        }

        let raw = Path::new(&reference.reference);
        if raw.is_absolute() || reference.reference.contains(std::path::MAIN_SEPARATOR) {
            return Ok(raw.to_path_buf());
        }

        let file_name = image_alias_file_name(&reference.reference)?;
        Ok(self.image_dir.join(file_name))
    }

    fn managed_image_path(&self, reference: &ProviderNativeArtifactRef) -> Result<PathBuf> {
        if reference.reference.contains(std::path::MAIN_SEPARATOR)
            || Path::new(&reference.reference).is_absolute()
        {
            bail!(
                "refusing managed operation on direct QCOW2 path: {}",
                reference.reference
            );
        }
        self.image_path(reference)
    }

    fn artifact_for(
        &self,
        reference: ProviderNativeArtifactRef,
        path: &Path,
        retention_class: StartingPointRetentionClass,
    ) -> Result<LocalImageArtifact> {
        let metadata = fs::metadata(path)
            .with_context(|| format!("read image metadata {}", path.display()))?;
        let created_at = metadata
            .created()
            .or_else(|_| metadata.modified())
            .ok()
            .map(DateTime::<Utc>::from);
        Ok(LocalImageArtifact {
            kind: self.artifact_kind(),
            provider_native_ref: reference,
            size: ImageArtifactSize::from_actual(metadata.len()),
            created_at,
            retention_class,
        })
    }

    fn retention_path(path: &Path) -> PathBuf {
        path.with_extension(format!(
            "{}.ah-retention",
            path.extension().and_then(OsStr::to_str).unwrap_or("image")
        ))
    }

    fn lock_path(path: &Path) -> PathBuf {
        path.with_extension("qcow2.lock")
    }

    fn create_intent_path(path: &Path) -> PathBuf {
        path.with_extension("qcow2.ah-create-intent")
    }

    fn temp_path(path: &Path, purpose: &str) -> PathBuf {
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| "image.qcow2".into());
        path.with_file_name(format!(
            ".{file_name}.tmp-{purpose}-{}-{}",
            std::process::id(),
            now_nanos()
        ))
    }

    fn read_retention(&self, path: &Path) -> StartingPointRetentionClass {
        fs::read_to_string(Self::retention_path(path))
            .map(|value| parse_retention(&value))
            .unwrap_or(StartingPointRetentionClass::Cache)
    }

    fn write_retention(
        &self,
        path: &Path,
        retention_class: StartingPointRetentionClass,
    ) -> Result<()> {
        fs::write(Self::retention_path(path), retention_class.as_str())
            .with_context(|| format!("write retention sidecar for {}", path.display()))
    }

    fn write_create_intent(&self, path: &Path, intent: &LocalImageCreateIntent) -> Result<()> {
        let payload = serde_json::to_vec_pretty(intent)?;
        fs::write(Self::create_intent_path(path), payload)
            .with_context(|| format!("write create intent for {}", path.display()))
    }

    fn is_active_sidecar(path: &Path, active_paths: &BTreeSet<PathBuf>) -> bool {
        let Some(file_name) = path.file_name().and_then(OsStr::to_str) else {
            return false;
        };
        active_paths.iter().any(|active| {
            active
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|active_name| file_name.starts_with(active_name))
        })
    }
}

#[async_trait]
impl StartingPointImageAdapter for Qcow2ImageAdapter {
    fn provider(&self) -> &str {
        "qcow2"
    }

    fn artifact_kind(&self) -> StartingPointArtifactKind {
        StartingPointArtifactKind::LocalVmImage
    }

    async fn list(&self) -> Result<Vec<LocalImageArtifact>> {
        if !self.image_dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut artifacts = Vec::new();
        for entry in fs::read_dir(&self.image_dir)
            .with_context(|| format!("read image dir {}", self.image_dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() || !is_disk_image(&path) || is_hidden(&path) {
                continue;
            }
            let Some(name) = path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            let reference = provider_ref(self.provider(), name.to_string());
            artifacts.push(self.artifact_for(reference, &path, self.read_retention(&path))?);
        }
        artifacts.sort_by(|left, right| {
            left.provider_native_ref.reference.cmp(&right.provider_native_ref.reference)
        });
        Ok(artifacts)
    }

    async fn resolve(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<Option<LocalImageArtifact>> {
        let path = self.image_path(reference)?;
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(self.artifact_for(
            reference.clone(),
            &path,
            self.read_retention(&path),
        )?))
    }

    async fn create(&self, request: ImageCreateRequest) -> Result<PendingLocalImage> {
        fs::create_dir_all(&self.image_dir)
            .with_context(|| format!("create image dir {}", self.image_dir.display()))?;
        let source = self.image_path(&request.source)?;
        if !source.is_file() {
            bail!("QCOW2 source image not found: {}", source.display());
        }
        let target = self.managed_image_path(&request.target)?;
        let staging = Self::temp_path(&target, "create");
        self.write_create_intent(
            &target,
            &LocalImageCreateIntent {
                source: request.source.clone(),
                target: request.target.clone(),
                retention_class: request.retention_class,
                recorded_at: Utc::now(),
                staging_reference: Some(staging.to_string_lossy().into_owned()),
            },
        )?;
        fs::copy(&source, &staging).with_context(|| {
            format!(
                "copy QCOW2 source {} to staging {}",
                source.display(),
                staging.display()
            )
        })?;
        let mut staging_ref = provider_ref(self.provider(), staging.to_string_lossy().into_owned());
        staging_ref.metadata.insert("state".to_string(), "staging".to_string());
        Ok(PendingLocalImage {
            kind: self.artifact_kind(),
            staging_ref,
            target_ref: request.target,
            retention_class: request.retention_class,
        })
    }

    async fn finalize(&self, request: ImageFinalizeRequest) -> Result<LocalImageArtifact> {
        let target = self.managed_image_path(&request.pending.target_ref)?;
        let staging = self.image_path(&request.pending.staging_ref)?;
        if target.is_file() && !staging.exists() {
            self.write_retention(&target, request.pending.retention_class)?;
            let _ = fs::remove_file(Self::create_intent_path(&target));
            return self
                .resolve(&request.pending.target_ref)
                .await?
                .ok_or_else(|| anyhow!("finalized QCOW2 image disappeared: {}", target.display()));
        }

        let lock_path = Self::lock_path(&target);
        fs::write(&lock_path, format!("pid={}\n", std::process::id()))
            .with_context(|| format!("write QCOW2 lock {}", lock_path.display()))?;
        let rename_result = fs::rename(&staging, &target).with_context(|| {
            format!(
                "publish QCOW2 staging {} to {}",
                staging.display(),
                target.display()
            )
        });
        let _ = fs::remove_file(&lock_path);
        rename_result?;
        self.write_retention(&target, request.pending.retention_class)?;
        let _ = fs::remove_file(Self::create_intent_path(&target));
        self.resolve(&request.pending.target_ref)
            .await?
            .ok_or_else(|| anyhow!("finalized QCOW2 image missing: {}", target.display()))
    }

    async fn delete(&self, reference: &ProviderNativeArtifactRef) -> Result<ImageDeleteOutcome> {
        let path = self.managed_image_path(reference)?;
        let deleted = match fs::remove_file(&path) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error).with_context(|| format!("delete {}", path.display())),
        };
        let _ = fs::remove_file(Self::retention_path(&path));
        let _ = fs::remove_file(Self::lock_path(&path));
        let _ = fs::remove_file(Self::create_intent_path(&path));
        Ok(ImageDeleteOutcome { deleted })
    }

    async fn size(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<Option<ImageArtifactSize>> {
        Ok(self.resolve(reference).await?.map(|artifact| artifact.size))
    }

    async fn set_retention(
        &self,
        reference: &ProviderNativeArtifactRef,
        retention_class: StartingPointRetentionClass,
    ) -> Result<()> {
        let path = self.managed_image_path(reference)?;
        if !path.is_file() {
            bail!(
                "QCOW2 image not found for retention update: {}",
                path.display()
            );
        }
        self.write_retention(&path, retention_class)
    }

    async fn reconcile(
        &self,
        options: ImageAdapterReconcileOptions,
    ) -> Result<ImageAdapterReconcileReport> {
        let mut report = ImageAdapterReconcileReport::default();
        if !self.image_dir.is_dir() {
            return Ok(report);
        }

        let active_paths: BTreeSet<PathBuf> = options
            .active_refs
            .iter()
            .filter_map(|reference| self.managed_image_path(reference).ok())
            .collect();

        for entry in fs::read_dir(&self.image_dir)
            .with_context(|| format!("read image dir {}", self.image_dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() || !is_stale(&path, options.stale_after)? {
                continue;
            }
            let Some(name) = path.file_name().and_then(OsStr::to_str) else {
                continue;
            };
            if name.ends_with(".qcow2.lock") {
                if Self::is_active_sidecar(&path, &active_paths) {
                    continue;
                }
                fs::remove_file(&path)
                    .with_context(|| format!("remove stale lock {}", path.display()))?;
                report.stale_locks_removed.push(path);
            } else if name.starts_with('.') && name.contains(".tmp-") {
                if Self::is_active_sidecar(&path, &active_paths) {
                    continue;
                }
                fs::remove_file(&path).with_context(|| {
                    format!("remove interrupted finalization {}", path.display())
                })?;
                report.interrupted_finalizations_removed.push(path);
            } else if name.ends_with(".qcow2.ah-create-intent") {
                if Self::is_active_sidecar(&path, &active_paths) {
                    continue;
                }
                fs::remove_file(&path)
                    .with_context(|| format!("remove stale create intent {}", path.display()))?;
                report.stale_create_intents_removed.push(path);
            }
        }

        Ok(report)
    }
}

/// Shared implementation for simple command-backed image stores.
pub struct CommandBackedImageAdapter {
    provider: String,
    artifact_kind: StartingPointArtifactKind,
    program: String,
    runner: Arc<dyn ImageCommandRunner>,
    retention: Arc<RetentionIndex>,
    commands: CommandAdapterCommands,
    intent_dir: PathBuf,
}

#[derive(Clone, Debug)]
struct CommandAdapterCommands {
    list: Vec<String>,
    inspect: Vec<String>,
    tag_or_clone: Vec<String>,
    delete: Vec<String>,
    size: Option<Vec<String>>,
    finalize_deletes_staging: bool,
}

impl CommandBackedImageAdapter {
    fn new(
        provider: impl Into<String>,
        artifact_kind: StartingPointArtifactKind,
        program: impl Into<String>,
        runner: Arc<dyn ImageCommandRunner>,
        commands: CommandAdapterCommands,
    ) -> Self {
        let provider = provider.into();
        Self {
            intent_dir: default_command_intent_dir().join(&provider),
            provider,
            artifact_kind,
            program: program.into(),
            runner,
            retention: Arc::new(RetentionIndex::default()),
            commands,
        }
    }

    fn with_intent_dir(mut self, intent_dir: impl Into<PathBuf>) -> Self {
        self.intent_dir = intent_dir.into();
        self
    }

    fn reference(&self, reference: impl Into<String>) -> ProviderNativeArtifactRef {
        provider_ref(&self.provider, reference)
    }

    fn run_template(
        &self,
        template: &[String],
        vars: &[(&str, &str)],
    ) -> Result<ImageCommandOutput> {
        let args: Vec<String> = template
            .iter()
            .map(|part| {
                let mut rendered = part.clone();
                for (key, value) in vars {
                    rendered = rendered.replace(&format!("{{{key}}}"), value);
                }
                rendered
            })
            .collect();
        let output = self.runner.run(&self.program, &args)?;
        output.ensure_success(&self.program, &args)?;
        Ok(output)
    }

    fn create_intent_path(&self, reference: &ProviderNativeArtifactRef) -> PathBuf {
        self.intent_dir.join(format!(
            "{}.ah-create-intent.json",
            percent_encode_path_component(&reference.reference)
        ))
    }

    fn write_create_intent(
        &self,
        request: &ImageCreateRequest,
        staging_reference: &str,
    ) -> Result<()> {
        fs::create_dir_all(&self.intent_dir)
            .with_context(|| format!("create intent dir {}", self.intent_dir.display()))?;
        let payload = serde_json::to_vec_pretty(&LocalImageCreateIntent {
            source: request.source.clone(),
            target: request.target.clone(),
            retention_class: request.retention_class,
            recorded_at: Utc::now(),
            staging_reference: Some(staging_reference.to_string()),
        })?;
        fs::write(self.create_intent_path(&request.target), payload).with_context(|| {
            format!(
                "write command-backed image create intent for {}:{}",
                request.target.provider, request.target.reference
            )
        })
    }

    fn remove_create_intent(&self, reference: &ProviderNativeArtifactRef) {
        let _ = fs::remove_file(self.create_intent_path(reference));
    }
}

#[async_trait]
impl StartingPointImageAdapter for CommandBackedImageAdapter {
    fn provider(&self) -> &str {
        &self.provider
    }

    fn artifact_kind(&self) -> StartingPointArtifactKind {
        self.artifact_kind
    }

    async fn list(&self) -> Result<Vec<LocalImageArtifact>> {
        let output = self.run_template(&self.commands.list, &[])?;
        let mut artifacts = Vec::new();
        for line in output.stdout.lines().map(str::trim).filter(|line| !line.is_empty()) {
            let reference = self.reference(line.to_string());
            artifacts.push(LocalImageArtifact {
                kind: self.artifact_kind,
                size: ImageArtifactSize::default(),
                created_at: None,
                retention_class: self.retention.get(&reference),
                provider_native_ref: reference,
            });
        }
        Ok(artifacts)
    }

    async fn resolve(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<Option<LocalImageArtifact>> {
        if reference.provider != self.provider {
            bail!(
                "provider mismatch: expected {}, got {}",
                self.provider,
                reference.provider
            );
        }
        let args: Vec<String> = self
            .commands
            .inspect
            .iter()
            .map(|part| part.replace("{image}", &reference.reference))
            .collect();
        let output = self.runner.run(&self.program, &args)?;
        if output.status_code != 0 {
            return Ok(None);
        }
        Ok(Some(LocalImageArtifact {
            kind: self.artifact_kind,
            provider_native_ref: reference.clone(),
            size: self.size(reference).await?.unwrap_or_default(),
            created_at: None,
            retention_class: self.retention.get(reference),
        }))
    }

    async fn create(&self, request: ImageCreateRequest) -> Result<PendingLocalImage> {
        let staging_name = format!(
            "{}-staging-{}-{}",
            request.target.reference,
            std::process::id(),
            now_nanos()
        );
        self.write_create_intent(&request, &staging_name)?;
        self.run_template(
            &self.commands.tag_or_clone,
            &[
                ("source", &request.source.reference),
                ("target", &staging_name),
            ],
        )?;
        Ok(PendingLocalImage {
            kind: self.artifact_kind,
            staging_ref: self.reference(staging_name),
            target_ref: request.target,
            retention_class: request.retention_class,
        })
    }

    async fn finalize(&self, request: ImageFinalizeRequest) -> Result<LocalImageArtifact> {
        if self.resolve(&request.pending.target_ref).await?.is_some()
            && self.resolve(&request.pending.staging_ref).await?.is_none()
        {
            self.set_retention(&request.pending.target_ref, request.pending.retention_class)
                .await?;
            self.remove_create_intent(&request.pending.target_ref);
            return self
                .resolve(&request.pending.target_ref)
                .await?
                .ok_or_else(|| anyhow!("finalized image disappeared"));
        }

        self.run_template(
            &self.commands.tag_or_clone,
            &[
                ("source", &request.pending.staging_ref.reference),
                ("target", &request.pending.target_ref.reference),
            ],
        )?;
        if self.commands.finalize_deletes_staging {
            let _ = self.delete(&request.pending.staging_ref).await;
        }
        self.set_retention(&request.pending.target_ref, request.pending.retention_class)
            .await?;
        self.remove_create_intent(&request.pending.target_ref);
        self.resolve(&request.pending.target_ref)
            .await?
            .ok_or_else(|| anyhow!("finalized image is not resolvable"))
    }

    async fn delete(&self, reference: &ProviderNativeArtifactRef) -> Result<ImageDeleteOutcome> {
        if self.resolve(reference).await?.is_none() {
            self.retention.remove(reference);
            self.remove_create_intent(reference);
            return Ok(ImageDeleteOutcome { deleted: false });
        }
        let output =
            self.run_template(&self.commands.delete, &[("image", &reference.reference)])?;
        self.retention.remove(reference);
        self.remove_create_intent(reference);
        Ok(ImageDeleteOutcome {
            deleted: output.status_code == 0,
        })
    }

    async fn size(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<Option<ImageArtifactSize>> {
        let Some(template) = &self.commands.size else {
            return Ok(None);
        };
        let output = self.run_template(template, &[("image", &reference.reference)])?;
        Ok(parse_size_pair(&output.stdout))
    }

    async fn set_retention(
        &self,
        reference: &ProviderNativeArtifactRef,
        retention_class: StartingPointRetentionClass,
    ) -> Result<()> {
        self.retention.set(reference, retention_class);
        Ok(())
    }

    async fn reconcile(
        &self,
        options: ImageAdapterReconcileOptions,
    ) -> Result<ImageAdapterReconcileReport> {
        let mut report = ImageAdapterReconcileReport::default();
        if !self.intent_dir.is_dir() {
            return Ok(report);
        }

        let active_targets: BTreeSet<String> = options
            .active_refs
            .iter()
            .filter(|reference| reference.provider == self.provider)
            .map(|reference| reference.reference.clone())
            .collect();

        for entry in fs::read_dir(&self.intent_dir)
            .with_context(|| format!("read intent dir {}", self.intent_dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file()
                || path.extension().and_then(OsStr::to_str) != Some("json")
                || !is_stale(&path, options.stale_after)?
            {
                continue;
            }
            let intent = fs::read(&path).ok().and_then(|payload| {
                serde_json::from_slice::<LocalImageCreateIntent>(&payload).ok()
            });
            if intent
                .as_ref()
                .is_some_and(|intent| active_targets.contains(&intent.target.reference))
            {
                continue;
            }

            if let Some(staging_reference) = intent.as_ref().and_then(|intent| {
                intent.staging_reference.as_deref().filter(|reference| !reference.is_empty())
            }) {
                self.delete(&self.reference(staging_reference)).await.with_context(|| {
                    format!(
                        "remove stale staging image {} for create intent {}",
                        staging_reference,
                        path.display()
                    )
                })?;
            }

            fs::remove_file(&path)
                .with_context(|| format!("remove stale create intent {}", path.display()))?;
            report.stale_create_intents_removed.push(path);
        }

        Ok(report)
    }
}

/// OCI runtime image adapter for Docker, Podman, or nerdctl.
pub struct OciImageAdapter {
    inner: CommandBackedImageAdapter,
}

impl OciImageAdapter {
    pub fn new(runtime: impl Into<String>, runner: Arc<dyn ImageCommandRunner>) -> Self {
        Self {
            inner: CommandBackedImageAdapter::new(
                "oci",
                StartingPointArtifactKind::OciImage,
                runtime,
                runner,
                CommandAdapterCommands {
                    list: vec![
                        "images".into(),
                        "--format".into(),
                        "{{.Repository}}:{{.Tag}}".into(),
                    ],
                    inspect: vec!["image".into(), "inspect".into(), "{image}".into()],
                    tag_or_clone: vec!["tag".into(), "{source}".into(), "{target}".into()],
                    delete: vec!["rmi".into(), "{image}".into()],
                    size: Some(vec![
                        "inspect".into(),
                        "--format".into(),
                        "{{.Size}} {{.VirtualSize}}".into(),
                        "{image}".into(),
                    ]),
                    finalize_deletes_staging: true,
                },
            ),
        }
    }

    pub fn new_with_intent_dir(
        runtime: impl Into<String>,
        runner: Arc<dyn ImageCommandRunner>,
        intent_dir: impl Into<PathBuf>,
    ) -> Self {
        let mut adapter = Self::new(runtime, runner);
        adapter.inner = adapter.inner.with_intent_dir(intent_dir);
        adapter
    }
}

#[async_trait]
impl StartingPointImageAdapter for OciImageAdapter {
    fn provider(&self) -> &str {
        self.inner.provider()
    }
    fn artifact_kind(&self) -> StartingPointArtifactKind {
        self.inner.artifact_kind()
    }
    async fn list(&self) -> Result<Vec<LocalImageArtifact>> {
        self.inner.list().await
    }
    async fn resolve(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<Option<LocalImageArtifact>> {
        self.inner.resolve(reference).await
    }
    async fn create(&self, request: ImageCreateRequest) -> Result<PendingLocalImage> {
        self.inner.create(request).await
    }
    async fn finalize(&self, request: ImageFinalizeRequest) -> Result<LocalImageArtifact> {
        self.inner.finalize(request).await
    }
    async fn delete(&self, reference: &ProviderNativeArtifactRef) -> Result<ImageDeleteOutcome> {
        self.inner.delete(reference).await
    }
    async fn size(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<Option<ImageArtifactSize>> {
        self.inner.size(reference).await
    }
    async fn set_retention(
        &self,
        reference: &ProviderNativeArtifactRef,
        retention_class: StartingPointRetentionClass,
    ) -> Result<()> {
        self.inner.set_retention(reference, retention_class).await
    }
    async fn reconcile(
        &self,
        options: ImageAdapterReconcileOptions,
    ) -> Result<ImageAdapterReconcileReport> {
        self.inner.reconcile(options).await
    }
}

/// Tart local image adapter for macOS hosts.
pub struct TartImageAdapter {
    inner: CommandBackedImageAdapter,
}

impl TartImageAdapter {
    pub fn new(runner: Arc<dyn ImageCommandRunner>) -> Self {
        Self {
            inner: CommandBackedImageAdapter::new(
                "tart",
                StartingPointArtifactKind::LocalVmImage,
                "tart",
                runner,
                CommandAdapterCommands {
                    list: vec!["list".into()],
                    inspect: vec!["get".into(), "{image}".into()],
                    tag_or_clone: vec!["clone".into(), "{source}".into(), "{target}".into()],
                    delete: vec!["delete".into(), "{image}".into()],
                    size: None,
                    finalize_deletes_staging: true,
                },
            ),
        }
    }

    pub fn new_with_intent_dir(
        runner: Arc<dyn ImageCommandRunner>,
        intent_dir: impl Into<PathBuf>,
    ) -> Self {
        let mut adapter = Self::new(runner);
        adapter.inner = adapter.inner.with_intent_dir(intent_dir);
        adapter
    }
}

#[async_trait]
impl StartingPointImageAdapter for TartImageAdapter {
    fn provider(&self) -> &str {
        self.inner.provider()
    }
    fn artifact_kind(&self) -> StartingPointArtifactKind {
        self.inner.artifact_kind()
    }
    async fn list(&self) -> Result<Vec<LocalImageArtifact>> {
        let output = self.inner.run_template(&self.inner.commands.list, &[])?;
        let mut artifacts = Vec::new();
        for name in parse_tart_list(&output.stdout) {
            let reference = provider_ref(self.provider(), name);
            artifacts.push(LocalImageArtifact {
                kind: self.artifact_kind(),
                size: ImageArtifactSize::default(),
                created_at: None,
                retention_class: self.inner.retention.get(&reference),
                provider_native_ref: reference,
            });
        }
        Ok(artifacts)
    }
    async fn resolve(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<Option<LocalImageArtifact>> {
        if reference.provider != self.provider() {
            bail!(
                "provider mismatch: expected {}, got {}",
                self.provider(),
                reference.provider
            );
        }
        Ok(self
            .list()
            .await?
            .into_iter()
            .find(|artifact| artifact.provider_native_ref.reference == reference.reference))
    }
    async fn create(&self, request: ImageCreateRequest) -> Result<PendingLocalImage> {
        self.inner.create(request).await
    }
    async fn finalize(&self, request: ImageFinalizeRequest) -> Result<LocalImageArtifact> {
        self.inner.finalize(request).await
    }
    async fn delete(&self, reference: &ProviderNativeArtifactRef) -> Result<ImageDeleteOutcome> {
        self.inner.delete(reference).await
    }
    async fn size(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<Option<ImageArtifactSize>> {
        self.inner.size(reference).await
    }
    async fn set_retention(
        &self,
        reference: &ProviderNativeArtifactRef,
        retention_class: StartingPointRetentionClass,
    ) -> Result<()> {
        self.inner.set_retention(reference, retention_class).await
    }
    async fn reconcile(
        &self,
        options: ImageAdapterReconcileOptions,
    ) -> Result<ImageAdapterReconcileReport> {
        self.inner.reconcile(options).await
    }
}

fn parse_tart_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("Source") {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() >= 2 && parts[0].eq_ignore_ascii_case("local") {
            out.push(parts[1].to_string());
        }
    }
    out
}

/// Lima adapter for reusable local Lima instances/images.
pub struct LimaImageAdapter {
    inner: CommandBackedImageAdapter,
}

impl LimaImageAdapter {
    pub fn new(runner: Arc<dyn ImageCommandRunner>) -> Self {
        Self {
            inner: CommandBackedImageAdapter::new(
                "lima",
                StartingPointArtifactKind::LocalVmImage,
                "limactl",
                runner,
                CommandAdapterCommands {
                    list: vec!["list".into(), "--json".into()],
                    inspect: vec!["list".into(), "{image}".into(), "--json".into()],
                    tag_or_clone: vec!["clone".into(), "{source}".into(), "{target}".into()],
                    delete: vec!["delete".into(), "--force".into(), "{image}".into()],
                    size: None,
                    finalize_deletes_staging: true,
                },
            ),
        }
    }

    pub fn new_with_intent_dir(
        runner: Arc<dyn ImageCommandRunner>,
        intent_dir: impl Into<PathBuf>,
    ) -> Self {
        let mut adapter = Self::new(runner);
        adapter.inner = adapter.inner.with_intent_dir(intent_dir);
        adapter
    }
}

#[async_trait]
impl StartingPointImageAdapter for LimaImageAdapter {
    fn provider(&self) -> &str {
        self.inner.provider()
    }
    fn artifact_kind(&self) -> StartingPointArtifactKind {
        self.inner.artifact_kind()
    }
    async fn list(&self) -> Result<Vec<LocalImageArtifact>> {
        let output = self.inner.run_template(&self.inner.commands.list, &[])?;
        let mut artifacts = Vec::new();
        for line in output.stdout.lines().map(str::trim).filter(|line| !line.is_empty()) {
            let row: LimaListRow = serde_json::from_str(line)
                .with_context(|| format!("parse limactl list row: {line}"))?;
            let reference = provider_ref(self.provider(), row.name);
            artifacts.push(LocalImageArtifact {
                kind: self.artifact_kind(),
                size: ImageArtifactSize::default(),
                created_at: None,
                retention_class: self.inner.retention.get(&reference),
                provider_native_ref: reference,
            });
        }
        Ok(artifacts)
    }
    async fn resolve(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<Option<LocalImageArtifact>> {
        self.inner.resolve(reference).await
    }
    async fn create(&self, request: ImageCreateRequest) -> Result<PendingLocalImage> {
        self.inner.create(request).await
    }
    async fn finalize(&self, request: ImageFinalizeRequest) -> Result<LocalImageArtifact> {
        self.inner.finalize(request).await
    }
    async fn delete(&self, reference: &ProviderNativeArtifactRef) -> Result<ImageDeleteOutcome> {
        self.inner.delete(reference).await
    }
    async fn size(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<Option<ImageArtifactSize>> {
        self.inner.size(reference).await
    }
    async fn set_retention(
        &self,
        reference: &ProviderNativeArtifactRef,
        retention_class: StartingPointRetentionClass,
    ) -> Result<()> {
        self.inner.set_retention(reference, retention_class).await
    }
    async fn reconcile(
        &self,
        options: ImageAdapterReconcileOptions,
    ) -> Result<ImageAdapterReconcileReport> {
        self.inner.reconcile(options).await
    }
}

#[derive(Deserialize)]
struct LimaListRow {
    name: String,
}

fn parse_size_pair(raw: &str) -> Option<ImageArtifactSize> {
    let mut parts = raw.split_whitespace();
    let actual = parts.next().and_then(|value| value.parse::<u64>().ok());
    let logical = parts.next().and_then(|value| value.parse::<u64>().ok());
    if actual.is_none() && logical.is_none() {
        None
    } else {
        Some(ImageArtifactSize {
            actual_bytes: actual,
            logical_bytes: logical,
        })
    }
}

fn default_command_intent_dir() -> PathBuf {
    if let Some(dir) =
        std::env::var_os("AH_LOCAL_IMAGE_INTENT_DIR").filter(|value| !value.is_empty())
    {
        return PathBuf::from(dir);
    }
    if let Some(ah_home) = std::env::var_os("AH_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(ah_home).join("image-create-intents");
    }
    if let Some(state_home) = std::env::var_os("XDG_STATE_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(state_home).join("agent-harbor").join("image-create-intents");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("agent-harbor")
            .join("image-create-intents");
    }
    std::env::temp_dir().join("agent-harbor").join("image-create-intents")
}

fn percent_encode_path_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    if encoded.is_empty() {
        "%00".to_string()
    } else {
        encoded
    }
}

fn image_alias_file_name(alias: &str) -> Result<String> {
    if alias.is_empty() || alias == "." || alias == ".." {
        bail!("QCOW2 image alias must not be empty or relative-directory syntax");
    }
    let path = Path::new(alias);
    if path.components().any(|component| !matches!(component, Component::Normal(_))) {
        bail!("QCOW2 image alias '{alias}' must not contain path separators");
    }
    Ok(if is_disk_image(path) {
        alias.to_string()
    } else {
        format!("{alias}.qcow2")
    })
}

fn is_disk_image(path: &Path) -> bool {
    matches!(
        path.extension().and_then(OsStr::to_str),
        Some("qcow2" | "qcow" | "img" | "raw" | "vhd" | "vhdx" | "vmdk" | "vdi")
    )
}

fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.starts_with('.'))
}

fn is_stale(path: &Path, stale_after: Duration) -> Result<bool> {
    if stale_after.is_zero() {
        return Ok(true);
    }
    let modified = fs::metadata(path)
        .with_context(|| format!("read metadata for {}", path.display()))?
        .modified()
        .unwrap_or(SystemTime::now());
    Ok(SystemTime::now().duration_since(modified).unwrap_or_default() >= stale_after)
}

/// Provider name of images built as OCI image layouts on the host
/// ([`OciLayoutImageBuilder`]).
pub const OCI_LAYOUT_PROVIDER: &str = "oci-layout";

/// Media type of an uncompressed OCI layer.
const OCI_LAYER_TAR: &str = "application/vnd.oci.image.layer.v1.tar";
/// Media type of an OCI image manifest.
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
/// Media type of an OCI image config.
const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
/// The annotation naming an image in an OCI layout's index.
const OCI_REF_NAME: &str = "org.opencontainers.image.ref.name";

/// One layer of an image built by [`OciLayoutImageBuilder`]: the host
/// directory `source`, placed at `target` (a relative path) in the image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OciLayerSource {
    /// The directory on the host.
    pub source: PathBuf,
    /// Where it goes in the image: relative, without `..`.
    pub target: PathBuf,
}

/// Builds images as [OCI image layout] directories from host directories,
/// without a container runtime (`specs/Session-Starting-Points.md`,
/// "Images built from directories"). Each layer is one host directory
/// written as one uncompressed tar layer at its path in the image; the
/// config, manifest and index are content-addressed by SHA-256; the layout
/// is written beside its final name and published by one `rename(2)`, and a
/// published image is never rewritten.
///
/// A contracted starting point's image is built with it from the remaining
/// repositories only, one layer each (`ah_named_starting_points::contraction`),
/// so no layer holds an excluded repository's bytes.
///
/// [OCI image layout]: https://github.com/opencontainers/image-spec/blob/v1.1.0/image-layout.md
#[derive(Clone, Debug)]
pub struct OciLayoutImageBuilder {
    image_dir: PathBuf,
}

impl OciLayoutImageBuilder {
    /// A builder publishing images below `image_dir` (created if missing).
    pub fn new(image_dir: impl Into<PathBuf>) -> Self {
        Self {
            image_dir: image_dir.into(),
        }
    }

    /// The layout directory of image `name`.
    pub fn layout_path(&self, name: &str) -> Result<PathBuf> {
        validate_image_name(name)?;
        Ok(self.image_dir.join(name))
    }

    /// Build image `name` from `layers`, in order (the first is the lowest).
    /// Refused when an image of that name exists, a layer's source is not a
    /// directory, or a target leaves the image root.
    pub fn build(&self, name: &str, layers: &[OciLayerSource]) -> Result<LocalImageArtifact> {
        let final_path = self.layout_path(name)?;
        if fs::symlink_metadata(&final_path).is_ok() {
            bail!("OCI layout image {} already exists", final_path.display());
        }
        if layers.is_empty() {
            bail!("an image needs at least one layer");
        }
        for layer in layers {
            if !layer.source.is_dir() {
                bail!("layer source {} is not a directory", layer.source.display());
            }
            let escapes = layer.target.as_os_str().is_empty()
                || layer.target.components().any(|c| !matches!(c, Component::Normal(_)));
            if escapes {
                bail!(
                    "layer target {} must be a relative path below the image root",
                    layer.target.display()
                );
            }
        }
        fs::create_dir_all(&self.image_dir)
            .with_context(|| format!("create {}", self.image_dir.display()))?;
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let staging =
            self.image_dir.join(format!(".{name}.staging-{}-{nanos}", std::process::id()));
        let result = self.write_layout(&staging, name, layers);
        let manifest_digest = match result {
            Ok(digest) => digest,
            Err(error) => {
                let _ = fs::remove_dir_all(&staging);
                return Err(error);
            }
        };
        fs::rename(&staging, &final_path).with_context(|| {
            let _ = fs::remove_dir_all(&staging);
            format!("publish {}", final_path.display())
        })?;
        let actual = directory_size(&final_path)?;
        Ok(LocalImageArtifact {
            kind: StartingPointArtifactKind::OciImage,
            provider_native_ref: ProviderNativeArtifactRef {
                provider: OCI_LAYOUT_PROVIDER.to_string(),
                reference: final_path.to_string_lossy().into_owned(),
                metadata: BTreeMap::from([("manifest".to_string(), manifest_digest)]),
            },
            size: ImageArtifactSize::from_actual(actual),
            created_at: Some(Utc::now()),
            retention_class: StartingPointRetentionClass::default(),
        })
    }

    /// Write the layout into `dir`; returns the manifest digest.
    fn write_layout(&self, dir: &Path, name: &str, layers: &[OciLayerSource]) -> Result<String> {
        let blobs = dir.join("blobs").join("sha256");
        fs::create_dir_all(&blobs).with_context(|| format!("create {}", blobs.display()))?;
        let mut layer_descriptors = Vec::new();
        let mut diff_ids = Vec::new();
        for (index, layer) in layers.iter().enumerate() {
            let staged = dir.join(format!("layer-{index}.tar"));
            {
                let file = fs::File::create(&staged)
                    .with_context(|| format!("create {}", staged.display()))?;
                let mut archive = tar::Builder::new(io::BufWriter::new(file));
                // A symbolic link is stored as a link, never followed: a
                // link in a repository must not pull in what it points at.
                archive.follow_symlinks(false);
                archive.mode(tar::HeaderMode::Deterministic);
                archive
                    .append_dir_all(&layer.target, &layer.source)
                    .with_context(|| format!("archive {}", layer.source.display()))?;
                let writer = archive.into_inner().context("finish a layer")?;
                writer
                    .into_inner()
                    .map_err(|error| anyhow!("flush a layer: {}", error.error()))?
                    .sync_all()
                    .context("sync a layer")?;
            }
            let (digest, size) = sha256_file(&staged)?;
            fs::rename(&staged, blobs.join(digest_hex(&digest)?)).context("store a layer blob")?;
            diff_ids.push(digest.clone());
            layer_descriptors.push(serde_json::json!({
                "mediaType": OCI_LAYER_TAR,
                "digest": digest,
                "size": size,
            }));
        }
        let config = serde_json::json!({
            "architecture": oci_architecture(),
            "os": "linux",
            "config": {},
            "rootfs": { "type": "layers", "diff_ids": diff_ids },
        });
        let (config_digest, config_size) = write_blob(&blobs, &config)?;
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": OCI_MANIFEST,
            "config": { "mediaType": OCI_CONFIG, "digest": config_digest, "size": config_size },
            "layers": layer_descriptors,
        });
        let (manifest_digest, manifest_size) = write_blob(&blobs, &manifest)?;
        let index = serde_json::json!({
            "schemaVersion": 2,
            "manifests": [{
                "mediaType": OCI_MANIFEST,
                "digest": manifest_digest,
                "size": manifest_size,
                "annotations": { OCI_REF_NAME: name },
            }],
        });
        fs::write(dir.join("index.json"), serde_json::to_vec(&index)?)
            .context("write index.json")?;
        fs::write(
            dir.join("oci-layout"),
            serde_json::to_vec(&serde_json::json!({ "imageLayoutVersion": "1.0.0" }))?,
        )
        .context("write oci-layout")?;
        Ok(manifest_digest)
    }

    /// The layer blobs of the OCI layout at `layout`, lowest first, each
    /// verified against its digest (as are the index's manifest and the
    /// manifest's config).
    pub fn layer_blobs(layout: &Path) -> Result<Vec<PathBuf>> {
        let index: serde_json::Value = serde_json::from_slice(
            &fs::read(layout.join("index.json")).context("read index.json")?,
        )
        .context("parse index.json")?;
        let manifests = index["manifests"].as_array().context("index.json has no manifests")?;
        let [manifest] = manifests.as_slice() else {
            bail!(
                "index.json must name exactly one manifest, not {}",
                manifests.len()
            );
        };
        let blob = |descriptor: &serde_json::Value| -> Result<PathBuf> {
            let digest = descriptor["digest"].as_str().context("a descriptor has no digest")?;
            let path = layout.join("blobs").join("sha256").join(digest_hex(digest)?);
            let (actual, size) = sha256_file(&path)?;
            if actual != digest || Some(size) != descriptor["size"].as_u64() {
                bail!("blob {} does not match its descriptor", path.display());
            }
            Ok(path)
        };
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(blob(manifest)?).context("read the manifest")?)
                .context("parse the manifest")?;
        blob(&manifest["config"])?;
        manifest["layers"]
            .as_array()
            .context("the manifest has no layers")?
            .iter()
            .map(blob)
            .collect()
    }
}

/// An image name is one path component of `[A-Za-z0-9._-]`, not starting
/// with `.` (staging directories do).
fn validate_image_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(())
    } else {
        bail!("{name:?} is not a valid image name")
    }
}

/// The hex of a `sha256:<hex>` digest.
fn digest_hex(digest: &str) -> Result<&str> {
    digest
        .strip_prefix("sha256:")
        .filter(|hex| hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| anyhow!("{digest:?} is not a sha256 digest"))
}

/// `sha256:<hex>` and the size of the file at `path`.
fn sha256_file(path: &Path) -> Result<(String, u64)> {
    use sha2::Digest as _;
    let mut file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hasher = sha2::Sha256::new();
    let size =
        io::copy(&mut file, &mut hasher).with_context(|| format!("read {}", path.display()))?;
    Ok((format!("sha256:{}", hex::encode(hasher.finalize())), size))
}

/// Store `value`'s JSON as a blob; its digest and size.
fn write_blob(blobs: &Path, value: &serde_json::Value) -> Result<(String, u64)> {
    use sha2::Digest as _;
    let bytes = serde_json::to_vec(value)?;
    let digest = format!("sha256:{}", hex::encode(sha2::Sha256::digest(&bytes)));
    fs::write(blobs.join(digest_hex(&digest)?), &bytes).context("write a blob")?;
    Ok((digest, bytes.len() as u64))
}

/// The OCI architecture name of this host
/// (<https://github.com/opencontainers/image-spec/blob/v1.1.0/config.md>).
fn oci_architecture() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
}

/// The bytes of every file below `dir`.
fn directory_size(dir: &Path) -> Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(dir).with_context(|| format!("list {}", dir.display()))? {
        let entry = entry?;
        let meta = entry.metadata()?;
        total += if meta.is_dir() {
            directory_size(&entry.path())?
        } else {
            meta.len()
        };
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct RecordingImageCommandRunner {
        images: Mutex<BTreeSet<String>>,
        commands: Mutex<Vec<Vec<String>>>,
        intent_dir: Mutex<Option<PathBuf>>,
    }

    impl RecordingImageCommandRunner {
        fn seed_image(&self, image: &str) {
            self.images.lock().expect("images mutex poisoned").insert(image.to_string());
        }

        fn set_intent_dir(&self, dir: PathBuf) {
            *self.intent_dir.lock().expect("intent dir mutex poisoned") = Some(dir);
        }

        fn commands(&self) -> Vec<Vec<String>> {
            self.commands.lock().expect("commands mutex poisoned").clone()
        }

        fn has_image(&self, image: &str) -> bool {
            self.images.lock().expect("images mutex poisoned").contains(image)
        }

        fn intent_exists(&self) -> bool {
            let Some(dir) = self.intent_dir.lock().expect("intent dir mutex poisoned").clone()
            else {
                return false;
            };
            fs::read_dir(dir)
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .any(|entry| entry.path().extension().and_then(OsStr::to_str) == Some("json"))
        }
    }

    impl ImageCommandRunner for RecordingImageCommandRunner {
        fn run(&self, _program: &str, args: &[String]) -> Result<ImageCommandOutput> {
            self.commands.lock().expect("commands mutex poisoned").push(args.to_vec());
            match args {
                [cmd, source, target] if cmd == "tag" => {
                    assert!(
                        self.intent_exists(),
                        "create intent must be durable before native tag/clone mutation"
                    );
                    let mut images = self.images.lock().expect("images mutex poisoned");
                    if !images.contains(source) {
                        return Ok(ImageCommandOutput {
                            status_code: 1,
                            stdout: String::new(),
                            stderr: format!("missing source {source}"),
                        });
                    }
                    images.insert(target.clone());
                    Ok(ImageCommandOutput::success(""))
                }
                [cmd, subcmd, image] if cmd == "image" && subcmd == "inspect" => {
                    if self.images.lock().expect("images mutex poisoned").contains(image) {
                        Ok(ImageCommandOutput::success("{}"))
                    } else {
                        Ok(ImageCommandOutput {
                            status_code: 1,
                            stdout: String::new(),
                            stderr: format!("missing image {image}"),
                        })
                    }
                }
                [cmd, image] if cmd == "rmi" => {
                    let removed = self.images.lock().expect("images mutex poisoned").remove(image);
                    Ok(ImageCommandOutput {
                        status_code: if removed { 0 } else { 1 },
                        stdout: String::new(),
                        stderr: String::new(),
                    })
                }
                _ => Ok(ImageCommandOutput::success("")),
            }
        }
    }

    #[derive(Default)]
    struct MockLocalImageAdapter {
        images: Mutex<HashMap<String, LocalImageArtifact>>,
        pending: Mutex<HashMap<String, PendingLocalImage>>,
    }

    impl MockLocalImageAdapter {
        fn image(reference: ProviderNativeArtifactRef) -> LocalImageArtifact {
            LocalImageArtifact {
                kind: StartingPointArtifactKind::LocalVmImage,
                provider_native_ref: reference,
                size: ImageArtifactSize {
                    actual_bytes: Some(42),
                    logical_bytes: Some(84),
                },
                created_at: None,
                retention_class: StartingPointRetentionClass::Cache,
            }
        }
    }

    #[async_trait]
    impl StartingPointImageAdapter for MockLocalImageAdapter {
        fn provider(&self) -> &str {
            "mock"
        }

        fn artifact_kind(&self) -> StartingPointArtifactKind {
            StartingPointArtifactKind::LocalVmImage
        }

        async fn list(&self) -> Result<Vec<LocalImageArtifact>> {
            Ok(self.images.lock().expect("images mutex poisoned").values().cloned().collect())
        }

        async fn resolve(
            &self,
            reference: &ProviderNativeArtifactRef,
        ) -> Result<Option<LocalImageArtifact>> {
            Ok(self
                .images
                .lock()
                .expect("images mutex poisoned")
                .get(&reference.reference)
                .cloned())
        }

        async fn create(&self, request: ImageCreateRequest) -> Result<PendingLocalImage> {
            let staging = provider_ref(
                self.provider(),
                format!("{}.pending", request.target.reference),
            );
            let pending = PendingLocalImage {
                kind: self.artifact_kind(),
                staging_ref: staging,
                target_ref: request.target,
                retention_class: request.retention_class,
            };
            self.pending
                .lock()
                .expect("pending mutex poisoned")
                .insert(pending.target_ref.reference.clone(), pending.clone());
            Ok(pending)
        }

        async fn finalize(&self, request: ImageFinalizeRequest) -> Result<LocalImageArtifact> {
            if let Some(existing) = self.resolve(&request.pending.target_ref).await? {
                return Ok(existing);
            }
            self.pending
                .lock()
                .expect("pending mutex poisoned")
                .remove(&request.pending.target_ref.reference);
            let mut artifact = Self::image(request.pending.target_ref);
            artifact.retention_class = request.pending.retention_class;
            self.images.lock().expect("images mutex poisoned").insert(
                artifact.provider_native_ref.reference.clone(),
                artifact.clone(),
            );
            Ok(artifact)
        }

        async fn delete(
            &self,
            reference: &ProviderNativeArtifactRef,
        ) -> Result<ImageDeleteOutcome> {
            Ok(ImageDeleteOutcome {
                deleted: self
                    .images
                    .lock()
                    .expect("images mutex poisoned")
                    .remove(&reference.reference)
                    .is_some(),
            })
        }

        async fn size(
            &self,
            reference: &ProviderNativeArtifactRef,
        ) -> Result<Option<ImageArtifactSize>> {
            Ok(self.resolve(reference).await?.map(|artifact| artifact.size))
        }

        async fn set_retention(
            &self,
            reference: &ProviderNativeArtifactRef,
            retention_class: StartingPointRetentionClass,
        ) -> Result<()> {
            let mut images = self.images.lock().expect("images mutex poisoned");
            let artifact = images
                .get_mut(&reference.reference)
                .ok_or_else(|| anyhow!("mock image not found"))?;
            artifact.retention_class = retention_class;
            Ok(())
        }

        async fn reconcile(
            &self,
            _options: ImageAdapterReconcileOptions,
        ) -> Result<ImageAdapterReconcileReport> {
            Ok(ImageAdapterReconcileReport::default())
        }
    }

    #[tokio::test]
    async fn test_local_image_adapter_trait_contract() {
        let adapter = MockLocalImageAdapter::default();
        let source = provider_ref("mock", "base");
        let target = provider_ref("mock", "layer4-main");

        let pending = adapter
            .create(ImageCreateRequest {
                source,
                target: target.clone(),
                retention_class: StartingPointRetentionClass::Cache,
            })
            .await
            .expect("create pending image");
        assert_eq!(pending.target_ref, target);
        assert_eq!(adapter.list().await.expect("list before finalize").len(), 0);

        let finalized = adapter
            .finalize(ImageFinalizeRequest {
                pending: pending.clone(),
            })
            .await
            .expect("finalize image");
        assert_eq!(finalized.provider_native_ref, target);
        assert_eq!(
            adapter
                .resolve(&target)
                .await
                .expect("resolve finalized")
                .expect("finalized image present"),
            finalized
        );
        assert_eq!(
            adapter.size(&target).await.expect("size finalized"),
            Some(ImageArtifactSize {
                actual_bytes: Some(42),
                logical_bytes: Some(84),
            })
        );

        adapter
            .set_retention(&target, StartingPointRetentionClass::Protected)
            .await
            .expect("set retention");
        assert_eq!(
            adapter
                .resolve(&target)
                .await
                .expect("resolve after retention")
                .expect("image present")
                .retention_class,
            StartingPointRetentionClass::Protected
        );

        let retry = adapter
            .finalize(ImageFinalizeRequest { pending })
            .await
            .expect("idempotent finalize retry");
        assert_eq!(retry.provider_native_ref, target);

        assert_eq!(adapter.list().await.expect("list finalized").len(), 1);
        assert!(adapter.delete(&target).await.expect("delete image").deleted);
        assert!(!adapter.delete(&target).await.expect("delete missing image").deleted);
        assert!(adapter.resolve(&target).await.expect("resolve deleted").is_none());
    }

    #[tokio::test]
    async fn test_qcow2_adapter_reconciles_interrupted_finalize() {
        let temp = tempfile::tempdir().expect("temp image dir");
        let adapter = Qcow2ImageAdapter::new(temp.path());
        let active_ref = Qcow2ImageAdapter::provider_ref("active");
        let active_path = temp.path().join("active.qcow2");
        fs::write(&active_path, b"active image").expect("write active image");

        let stale_temp = temp.path().join(".stale.qcow2.tmp-finalize-123");
        let stale_lock = temp.path().join("stale.qcow2.lock");
        let active_lock = temp.path().join("active.qcow2.lock");
        let stale_create_intent =
            Qcow2ImageAdapter::create_intent_path(&temp.path().join("stale.qcow2"));
        let active_create_intent = Qcow2ImageAdapter::create_intent_path(&active_path);
        fs::write(&stale_temp, b"partial").expect("write stale temp");
        fs::write(&stale_lock, b"stale lock").expect("write stale lock");
        fs::write(&active_lock, b"active lock").expect("write active lock");
        fs::write(&stale_create_intent, b"stale create intent").expect("write stale create intent");
        fs::write(&active_create_intent, b"active create intent")
            .expect("write active create intent");

        let report = adapter
            .reconcile(ImageAdapterReconcileOptions {
                active_refs: vec![active_ref.clone()],
                stale_after: Duration::ZERO,
            })
            .await
            .expect("reconcile temp image dir");

        assert!(
            !stale_temp.exists(),
            "interrupted finalization temp should be removed"
        );
        assert!(!stale_lock.exists(), "stale lock should be removed");
        assert!(
            !stale_create_intent.exists(),
            "stale create-intent sidecar should be removed"
        );
        assert!(active_path.exists(), "active finalized image must remain");
        assert!(
            active_lock.exists(),
            "lock sidecar for active image must not be removed"
        );
        assert!(
            active_create_intent.exists(),
            "create-intent sidecar for active image must not be removed"
        );
        assert_eq!(report.interrupted_finalizations_removed, vec![stale_temp]);
        assert_eq!(report.stale_locks_removed, vec![stale_lock]);
        assert_eq!(
            report.stale_create_intents_removed,
            vec![stale_create_intent]
        );
        assert!(
            adapter.resolve(&active_ref).await.expect("resolve active image").is_some(),
            "cleanup must not delete active image refs"
        );
    }

    #[tokio::test]
    async fn command_backed_adapter_persists_create_intent_before_native_mutation() {
        let temp = tempfile::tempdir().expect("temp intent dir");
        let runner = Arc::new(RecordingImageCommandRunner::default());
        runner.seed_image("base:latest");
        runner.set_intent_dir(temp.path().to_path_buf());
        let adapter = OciImageAdapter::new_with_intent_dir("docker", runner.clone(), temp.path());
        let target = provider_ref("oci", "repo/app:startingpoint");

        let pending = adapter
            .create(ImageCreateRequest {
                source: provider_ref("oci", "base:latest"),
                target: target.clone(),
                retention_class: StartingPointRetentionClass::Cache,
            })
            .await
            .expect("create command-backed image");
        let intent_path = adapter.inner.create_intent_path(&target);
        assert!(
            intent_path.exists(),
            "command-backed adapter must persist a create intent before finalization"
        );

        adapter
            .finalize(ImageFinalizeRequest { pending })
            .await
            .expect("finalize command-backed image");

        assert!(
            !intent_path.exists(),
            "finalization should remove completed create intent"
        );
        assert!(
            runner.commands().iter().any(|command| {
                command.first().is_some_and(|part| part == "tag")
                    && command.get(2).is_some_and(|part| part == "repo/app:startingpoint")
            }),
            "native tag command should publish the requested target image"
        );
    }

    #[tokio::test]
    async fn command_backed_adapter_reconciles_stale_create_intent_staging_reference() {
        let temp = tempfile::tempdir().expect("temp intent dir");
        let runner = Arc::new(RecordingImageCommandRunner::default());
        runner.seed_image("repo/app:stale-staging");
        runner.seed_image("repo/app:active-staging");
        runner.set_intent_dir(temp.path().to_path_buf());
        let adapter = OciImageAdapter::new_with_intent_dir("docker", runner.clone(), temp.path());
        let stale_target = provider_ref("oci", "repo/app:stale-target");
        let active_target = provider_ref("oci", "repo/app:active-target");

        adapter
            .inner
            .write_create_intent(
                &ImageCreateRequest {
                    source: provider_ref("oci", "repo/app:base"),
                    target: stale_target.clone(),
                    retention_class: StartingPointRetentionClass::Cache,
                },
                "repo/app:stale-staging",
            )
            .expect("write stale create intent");
        adapter
            .inner
            .write_create_intent(
                &ImageCreateRequest {
                    source: provider_ref("oci", "repo/app:base"),
                    target: active_target.clone(),
                    retention_class: StartingPointRetentionClass::Cache,
                },
                "repo/app:active-staging",
            )
            .expect("write active create intent");
        let stale_intent_path = adapter.inner.create_intent_path(&stale_target);
        let active_intent_path = adapter.inner.create_intent_path(&active_target);

        let report = adapter
            .reconcile(ImageAdapterReconcileOptions {
                active_refs: vec![active_target],
                stale_after: Duration::ZERO,
            })
            .await
            .expect("reconcile command-backed stale create intents");

        assert!(
            !runner.has_image("repo/app:stale-staging"),
            "stale staging provider image must be deleted before intent removal"
        );
        assert!(
            !stale_intent_path.exists(),
            "stale create intent should be removed after staging cleanup"
        );
        assert!(
            runner.has_image("repo/app:active-staging"),
            "active create intent staging image must be preserved"
        );
        assert!(
            active_intent_path.exists(),
            "active create intent must be preserved"
        );
        assert_eq!(report.stale_create_intents_removed, vec![stale_intent_path]);
        assert!(
            runner.commands().iter().any(|command| {
                command.first().is_some_and(|part| part == "rmi")
                    && command.get(1).is_some_and(|part| part == "repo/app:stale-staging")
            }),
            "reconcile should call provider-native delete for stale staging image"
        );
    }

    #[test]
    fn tart_list_parser_returns_only_local_images() {
        let raw = "Source Name                       Disk Size State\n\
                   local  ah-vm-tart-macos-1-2          40   12   running\n\
                   oci    ghcr.io/cirruslabs/ubuntu     -    -    -\n\
                   local  ah-vm-tart-linux-3-4          20   8    stopped\n";
        assert_eq!(
            parse_tart_list(raw),
            vec!["ah-vm-tart-macos-1-2", "ah-vm-tart-linux-3-4"]
        );
    }

    /// NSP4: an OCI layout built from directories has one verified blob per
    /// layer holding exactly that directory at its target (a symbolic link
    /// stored as a link), is published once, and a tampered blob is refused.
    #[test]
    fn oci_layout_builder_writes_one_verified_layer_per_directory() {
        let base = tempfile::TempDir::new().expect("tempdir");
        let app = base.path().join("app");
        fs::create_dir_all(app.join("src")).unwrap();
        fs::write(app.join("src/main.txt"), b"APP-BYTES").unwrap();
        // The symbolic link is Unix-only: creating one on Windows needs
        // `SeCreateSymbolicLinkPrivilege` (or Developer Mode), which a test
        // host does not have. The rest of the layer checks run everywhere.
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hostname", app.join("link")).unwrap();
        let cache = base.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("entry"), b"CACHE-BYTES").unwrap();
        let builder = OciLayoutImageBuilder::new(base.path().join("images"));
        let layers = vec![
            OciLayerSource {
                source: app.clone(),
                target: PathBuf::from("app"),
            },
            OciLayerSource {
                source: cache,
                target: PathBuf::from(".ah-cache"),
            },
        ];
        let image = builder.build("contracted-1", &layers).expect("build");
        assert_eq!(image.kind, StartingPointArtifactKind::OciImage);
        assert_eq!(image.provider_native_ref.provider, OCI_LAYOUT_PROVIDER);
        let layout = PathBuf::from(&image.provider_native_ref.reference);
        assert_eq!(layout, builder.layout_path("contracted-1").unwrap());
        let blobs = OciLayoutImageBuilder::layer_blobs(&layout).expect("verified blobs");
        assert_eq!(blobs.len(), 2);
        let entries = |blob: &Path| -> Vec<(String, tar::EntryType)> {
            let mut archive = tar::Archive::new(fs::File::open(blob).unwrap());
            archive
                .entries()
                .unwrap()
                .map(|e| {
                    let e = e.unwrap();
                    (
                        e.path().unwrap().display().to_string(),
                        e.header().entry_type(),
                    )
                })
                .collect()
        };
        let first = entries(&blobs[0]);
        assert!(
            first.iter().any(|(p, _)| p == "app/src/main.txt"),
            "{first:?}"
        );
        #[cfg(unix)]
        assert!(
            first.iter().any(|(p, t)| p == "app/link" && *t == tar::EntryType::Symlink),
            "{first:?}"
        );
        assert!(first.iter().all(|(p, _)| p.starts_with("app")), "{first:?}");
        let second = entries(&blobs[1]);
        assert!(
            second.iter().any(|(p, _)| p == ".ah-cache/entry"),
            "{second:?}"
        );
        // Published once.
        assert!(builder.build("contracted-1", &layers).is_err());
        // Refused targets and sources.
        for target in ["", "../escape", "/abs"] {
            let bad = vec![OciLayerSource {
                source: app.clone(),
                target: PathBuf::from(target),
            }];
            assert!(builder.build("bad", &bad).is_err(), "{target:?}");
        }
        assert!(builder.build(".hidden", &layers).is_err());
        // A tampered layer is refused.
        let mut bytes = fs::read(&blobs[0]).unwrap();
        bytes[600] ^= 1;
        fs::write(&blobs[0], bytes).unwrap();
        assert!(OciLayoutImageBuilder::layer_blobs(&layout).is_err());
        // Nothing staged is left behind.
        let names: Vec<String> = fs::read_dir(base.path().join("images"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["contracted-1".to_string()]);
    }
}
