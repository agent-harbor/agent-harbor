// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session starting point domain types.
//!
//! A *starting point* is a pre-built, snapshot-backed workspace state from which
//! agent sessions can be launched almost instantly. Starting points come in three
//! flavours — clean clone, clean build, and dirty — and are managed by a
//! [`StartingPointProvider`] trait (defined in the `ah-rest-server` crate) that
//! abstracts over different storage backends (ZFS, Btrfs, AgentHarborFS, Git).
//!
//! This module contains the pure data types that are shared across the REST API,
//! the local database, the TUI, and other components. No business logic lives
//! here — only serialisable structs, enums, and trivial conversions.
//!
//! See the *Session Starting Points* specification for full design rationale:
//! `specs/Public/Session-Starting-Points.md`

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

// ---------------------------------------------------------------------------
// StartingPointId
// ---------------------------------------------------------------------------

/// Opaque, unique identifier for a starting point.
///
/// The concrete format is an implementation detail of the storage backend
/// (e.g. a UUID, a ZFS snapshot name, etc.). Consumers should treat this as
/// an opaque string and never parse or construct it manually.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
#[serde(transparent)]
pub struct StartingPointId(pub String);

impl StartingPointId {
    /// Create a new `StartingPointId` from any string-like value.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Return the inner string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for StartingPointId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for StartingPointId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl From<&str> for StartingPointId {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

// ---------------------------------------------------------------------------
// StartingPointKind
// ---------------------------------------------------------------------------

/// The flavour of a starting point, reflecting how it was created and what
/// state it captures.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum StartingPointKind {
    /// Pristine VCS checkout at a specific commit — no build artifacts,
    /// no editor configs, no developer state. Created by branching from
    /// the workspace and running an aggressive VCS cleanup.
    CleanClone,

    /// Clean clone + successful build-command execution. This is the
    /// snapshot that agent sessions typically start from, so that agents
    /// do not waste their context window on a lengthy build step.
    CleanBuild,

    /// Captured from in-progress development (may include uncommitted
    /// changes, untracked files, build artifacts, etc.).
    Dirty,
}

// ---------------------------------------------------------------------------
// StartingPointArtifact
// ---------------------------------------------------------------------------

/// Opaque, deterministic identifier for a starting-point backing artifact.
///
/// The identifier is derived from the immutable artifact selectors: artifact
/// kind, parent layer, recipe cache key, source commit/ref, execution
/// environment, architecture, and provider-native artifact reference. Mutable
/// lifecycle metadata such as size, timestamps, usage counters, and retention
/// class are intentionally excluded.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
#[serde(transparent)]
pub struct StartingPointArtifactId(pub String);

impl StartingPointArtifactId {
    /// Create a new artifact ID from any string-like value.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Return the inner string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for StartingPointArtifactId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Provider-neutral kind of artifact that backs a starting point.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum StartingPointArtifactKind {
    /// A local filesystem snapshot managed by ZFS, Btrfs, AgentHarborFS, Git, or
    /// another filesystem snapshot provider.
    FilesystemSnapshot,

    /// An OCI image or OCI-compatible root filesystem image.
    OciImage,

    /// A local VM disk image such as QCOW2, raw, VHDX, or a backend-native
    /// local VM image reference.
    LocalVmImage,

    /// A cloud provider VM image such as an AMI, GCE custom image, Azure
    /// gallery image version, or OpenStack Glance image.
    CloudVmImage,
}

impl StartingPointArtifactKind {
    /// Return the canonical kebab-case wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FilesystemSnapshot => "filesystem-snapshot",
            Self::OciImage => "oci-image",
            Self::LocalVmImage => "local-vm-image",
            Self::CloudVmImage => "cloud-vm-image",
        }
    }
}

/// Retention policy class for a starting-point artifact.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum StartingPointRetentionClass {
    /// Temporary artifact that can be removed as soon as no active session uses it.
    Ephemeral,

    /// Cache artifact managed by regular LRU/age/pressure cleanup.
    #[default]
    Cache,

    /// User or policy-protected artifact that later GC must not evict
    /// automatically.
    Protected,
}

impl StartingPointRetentionClass {
    /// Return the canonical kebab-case wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ephemeral => "ephemeral",
            Self::Cache => "cache",
            Self::Protected => "protected",
        }
    }
}

/// Provider-neutral execution environment selector for an artifact.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StartingPointExecutionEnvironment {
    /// Environment family.
    pub kind: StartingPointExecutionEnvironmentKind,

    /// Stable environment name within the family, for example `host`,
    /// `default-devcontainer`, `lima-default`, or a cloud profile name.
    pub name: String,
}

impl StartingPointExecutionEnvironment {
    /// Default selector for the current local host execution environment.
    pub fn local_host() -> Self {
        Self {
            kind: StartingPointExecutionEnvironmentKind::LocalHost,
            name: "host".to_string(),
        }
    }
}

/// Coarse execution environment family.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum StartingPointExecutionEnvironmentKind {
    /// The local developer host or a host-local sandbox.
    LocalHost,

    /// A devcontainer or compatible long-lived container environment.
    Devcontainer,

    /// A local VM environment managed by Lima, QEMU/KVM, Hyper-V, or similar.
    LocalVm,

    /// A cloud VM environment.
    CloudVm,

    /// A remote host reached through SSH or another remote execution adapter.
    RemoteHost,

    /// Adapter-defined environment family.
    Custom,
}

/// Architecture selector for an artifact.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StartingPointArchitecture {
    /// Operating system family, for example `linux`, `macos`, or `windows`.
    pub os: String,

    /// CPU architecture, for example `x86_64`, `aarch64`, or `arm`.
    pub arch: String,

    /// Optional architecture variant, such as an ARM version or ABI flavor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

impl StartingPointArchitecture {
    /// Architecture selector for the currently running binary.
    pub fn current() -> Self {
        Self {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            variant: None,
        }
    }
}

/// Provider-native artifact reference retained for launch, cleanup, and
/// reconciliation. The `provider` and `reference` fields are part of artifact
/// identity; `metadata` is also included and therefore must contain only
/// immutable selector metadata.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ProviderNativeArtifactRef {
    /// Provider family or adapter name, such as `zfs`, `btrfs`, `oci`,
    /// `qcow2`, `aws-ec2`, or `gcp-compute`.
    pub provider: String,

    /// Provider-native artifact reference, such as a snapshot ID, image tag,
    /// local image path, AMI ID, or cloud image self-link.
    pub reference: String,

    /// Additional immutable provider-native selectors needed to resolve the
    /// artifact without provider-specific logic in higher layers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

/// Source content physically materialized in a starting-point artifact.
///
/// Legacy artifacts and Layer-4 starting points contain a complete checkout.
/// Dependency-only Layer-3 artifacts contain only declared dependency inputs;
/// their identity is therefore keyed by the recipe dependency cache key and
/// does not vary with the Git commit from which those inputs were captured.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum StartingPointSourceMaterialization {
    /// The artifact contains source associated with `resolved_source_commit`.
    #[default]
    FullCheckout,

    /// The artifact contains declared dependency inputs but no source checkout.
    DependencyInputsOnly,
}

fn source_materialization_is_full_checkout(value: &StartingPointSourceMaterialization) -> bool {
    *value == StartingPointSourceMaterialization::FullCheckout
}

/// First-class artifact metadata for a starting point.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StartingPointArtifact {
    /// Deterministic artifact identity.
    pub id: StartingPointArtifactId,

    /// Provider-neutral artifact kind.
    pub kind: StartingPointArtifactKind,

    /// Optional parent layer identity used to build this artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_layer: Option<StartingPointArtifactId>,

    /// Recipe cache key that produced this artifact, when recipe-driven.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe_cache_key: Option<String>,

    /// Source materialization boundary represented by this artifact.
    #[serde(
        default,
        skip_serializing_if = "source_materialization_is_full_checkout"
    )]
    pub source_materialization: StartingPointSourceMaterialization,

    /// Resolved Git commit materialized in the artifact, or the commit from
    /// which dependency inputs were captured for a dependency-only artifact.
    pub resolved_source_commit: String,

    /// Source ref requested before resolution, for example `refs/heads/main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,

    /// Execution environment this artifact is valid for.
    pub execution_environment: StartingPointExecutionEnvironment,

    /// OS/CPU architecture this artifact is valid for.
    pub architecture: StartingPointArchitecture,

    /// Provider-native artifact reference.
    pub provider_native_artifact_ref: ProviderNativeArtifactRef,

    /// Logical or provider-reported artifact size in bytes.
    pub size_bytes: u64,

    /// Actual bytes consumed by the backend artifact, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_size_bytes: Option<u64>,

    /// Logical or virtual artifact size in bytes, when reported separately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_size_bytes: Option<u64>,

    /// Provider-reported or AH-estimated recurring cloud storage cost, when
    /// this artifact is backed by a cloud image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_storage_cost: Option<StartingPointCloudStorageCost>,

    /// Wall-clock build/capture duration.
    #[serde(with = "serde_duration_millis")]
    pub build_duration: Duration,

    /// Timestamp when this artifact was created.
    pub created_at: chrono::DateTime<chrono::Utc>,

    /// Timestamp of the most recent use of this artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,

    /// Number of times this artifact has been used to launch sessions.
    #[serde(default)]
    pub use_count: u64,

    /// Retention class used by later GC work.
    #[serde(default)]
    pub retention_class: StartingPointRetentionClass,
}

impl StartingPointArtifact {
    /// Build artifact metadata for a filesystem snapshot starting point.
    pub fn filesystem_snapshot(
        snapshot_id: impl Into<String>,
        provider_kind: crate::fs_snapshots::SnapshotProviderKind,
        snapshot_meta: &HashMap<String, String>,
        resolved_source_commit: impl Into<String>,
        size_bytes: u64,
        build_duration: Duration,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> Self {
        let snapshot_id = snapshot_id.into();
        let provider = snapshot_provider_name(&provider_kind);
        let provider_native_artifact_ref = ProviderNativeArtifactRef {
            provider,
            reference: snapshot_id,
            metadata: snapshot_meta
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        };

        Self::new(StartingPointArtifactInit {
            kind: StartingPointArtifactKind::FilesystemSnapshot,
            parent_layer: None,
            recipe_cache_key: None,
            source_materialization: StartingPointSourceMaterialization::FullCheckout,
            resolved_source_commit: resolved_source_commit.into(),
            source_ref: None,
            execution_environment: StartingPointExecutionEnvironment::local_host(),
            architecture: StartingPointArchitecture::current(),
            provider_native_artifact_ref,
            size_bytes,
            actual_size_bytes: None,
            logical_size_bytes: None,
            cloud_storage_cost: None,
            build_duration,
            created_at,
            last_used_at: None,
            use_count: 0,
            retention_class: StartingPointRetentionClass::Cache,
        })
    }

    /// Construct artifact metadata and compute its deterministic identity.
    pub fn new(init: StartingPointArtifactInit) -> Self {
        let id = Self::compute_identity(StartingPointArtifactIdentityInput {
            kind: init.kind,
            parent_layer: init.parent_layer.as_ref(),
            recipe_cache_key: init.recipe_cache_key.as_deref(),
            source_materialization: init.source_materialization,
            resolved_source_commit: &init.resolved_source_commit,
            source_ref: init.source_ref.as_deref(),
            execution_environment: &init.execution_environment,
            architecture: &init.architecture,
            provider_native_artifact_ref: &init.provider_native_artifact_ref,
        });

        Self {
            id,
            kind: init.kind,
            parent_layer: init.parent_layer,
            recipe_cache_key: init.recipe_cache_key,
            source_materialization: init.source_materialization,
            resolved_source_commit: init.resolved_source_commit,
            source_ref: init.source_ref,
            execution_environment: init.execution_environment,
            architecture: init.architecture,
            provider_native_artifact_ref: init.provider_native_artifact_ref,
            size_bytes: init.size_bytes,
            actual_size_bytes: init.actual_size_bytes,
            logical_size_bytes: init.logical_size_bytes,
            cloud_storage_cost: init.cloud_storage_cost,
            build_duration: init.build_duration,
            created_at: init.created_at,
            last_used_at: init.last_used_at,
            use_count: init.use_count,
            retention_class: init.retention_class,
        }
    }

    /// Compute the deterministic identity for immutable artifact selectors.
    pub fn compute_identity(
        input: StartingPointArtifactIdentityInput<'_>,
    ) -> StartingPointArtifactId {
        let identity_version = match input.source_materialization {
            StartingPointSourceMaterialization::FullCheckout => {
                b"ah-starting-point-artifact/v1\0".as_slice()
            }
            StartingPointSourceMaterialization::DependencyInputsOnly => {
                b"ah-starting-point-artifact/v2\0".as_slice()
            }
        };
        let payload = match input.source_materialization {
            StartingPointSourceMaterialization::FullCheckout => {
                serde_json::to_vec(&ArtifactIdentityPayload {
                    schema_version: 1,
                    kind: input.kind,
                    parent_layer: input.parent_layer,
                    recipe_cache_key: input.recipe_cache_key,
                    resolved_source_commit: input.resolved_source_commit,
                    source_ref: input.source_ref,
                    execution_environment: input.execution_environment,
                    architecture: input.architecture,
                    provider_native_artifact_ref: input.provider_native_artifact_ref,
                })
            }
            StartingPointSourceMaterialization::DependencyInputsOnly => {
                serde_json::to_vec(&DependencyArtifactIdentityPayload {
                    schema_version: 2,
                    kind: input.kind,
                    parent_layer: input.parent_layer,
                    recipe_cache_key: input.recipe_cache_key,
                    source_materialization: input.source_materialization,
                    execution_environment: input.execution_environment,
                    architecture: input.architecture,
                    provider: &input.provider_native_artifact_ref.provider,
                    provider_reference: &input.provider_native_artifact_ref.reference,
                })
            }
        };
        let payload = payload.expect("artifact identity payload contains only serializable values");
        let mut hasher = Sha256::new();
        hasher.update(identity_version);
        hasher.update(payload);
        StartingPointArtifactId::new(format!(
            "sp-artifact-sha256-{}",
            hex_lower(&hasher.finalize())
        ))
    }

    /// Recompute the identity for this artifact from its current immutable
    /// selector fields.
    pub fn expected_identity(&self) -> StartingPointArtifactId {
        Self::compute_identity(StartingPointArtifactIdentityInput {
            kind: self.kind,
            parent_layer: self.parent_layer.as_ref(),
            recipe_cache_key: self.recipe_cache_key.as_deref(),
            source_materialization: self.source_materialization,
            resolved_source_commit: &self.resolved_source_commit,
            source_ref: self.source_ref.as_deref(),
            execution_environment: &self.execution_environment,
            architecture: &self.architecture,
            provider_native_artifact_ref: &self.provider_native_artifact_ref,
        })
    }
}

/// Initialization data for [`StartingPointArtifact::new`].
#[derive(Clone, Debug)]
pub struct StartingPointArtifactInit {
    pub kind: StartingPointArtifactKind,
    pub parent_layer: Option<StartingPointArtifactId>,
    pub recipe_cache_key: Option<String>,
    pub source_materialization: StartingPointSourceMaterialization,
    pub resolved_source_commit: String,
    pub source_ref: Option<String>,
    pub execution_environment: StartingPointExecutionEnvironment,
    pub architecture: StartingPointArchitecture,
    pub provider_native_artifact_ref: ProviderNativeArtifactRef,
    pub size_bytes: u64,
    pub actual_size_bytes: Option<u64>,
    pub logical_size_bytes: Option<u64>,
    pub cloud_storage_cost: Option<StartingPointCloudStorageCost>,
    pub build_duration: Duration,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
    pub use_count: u64,
    pub retention_class: StartingPointRetentionClass,
}

/// Provider-reported or AH-estimated cloud storage cost for an image-backed
/// starting-point artifact.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StartingPointCloudStorageCost {
    /// ISO 4217 currency code, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,

    /// Estimated monthly storage cost in micros of `currency`, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_monthly_storage_cost_micros: Option<u64>,

    /// Billable GiB-month quantity used by the estimate, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_gib_month: Option<u64>,

    /// Source for the estimate, such as a provider billing API or price sheet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Borrowed input used by the artifact identity function.
#[derive(Clone, Copy, Debug)]
pub struct StartingPointArtifactIdentityInput<'a> {
    pub kind: StartingPointArtifactKind,
    pub parent_layer: Option<&'a StartingPointArtifactId>,
    pub recipe_cache_key: Option<&'a str>,
    pub source_materialization: StartingPointSourceMaterialization,
    pub resolved_source_commit: &'a str,
    pub source_ref: Option<&'a str>,
    pub execution_environment: &'a StartingPointExecutionEnvironment,
    pub architecture: &'a StartingPointArchitecture,
    pub provider_native_artifact_ref: &'a ProviderNativeArtifactRef,
}

#[derive(Serialize)]
struct ArtifactIdentityPayload<'a> {
    schema_version: u8,
    kind: StartingPointArtifactKind,
    parent_layer: Option<&'a StartingPointArtifactId>,
    recipe_cache_key: Option<&'a str>,
    resolved_source_commit: &'a str,
    source_ref: Option<&'a str>,
    execution_environment: &'a StartingPointExecutionEnvironment,
    architecture: &'a StartingPointArchitecture,
    provider_native_artifact_ref: &'a ProviderNativeArtifactRef,
}

#[derive(Serialize)]
struct DependencyArtifactIdentityPayload<'a> {
    schema_version: u8,
    kind: StartingPointArtifactKind,
    parent_layer: Option<&'a StartingPointArtifactId>,
    recipe_cache_key: Option<&'a str>,
    source_materialization: StartingPointSourceMaterialization,
    execution_environment: &'a StartingPointExecutionEnvironment,
    architecture: &'a StartingPointArchitecture,
    provider: &'a str,
    provider_reference: &'a str,
}

fn snapshot_provider_name(provider_kind: &crate::fs_snapshots::SnapshotProviderKind) -> String {
    serde_json::to_value(provider_kind)
        .ok()
        .and_then(|value| value.as_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| format!("{provider_kind:?}"))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

// ---------------------------------------------------------------------------
// StorageBackend
// ---------------------------------------------------------------------------

/// Describes which storage backend holds the snapshot data for a starting
/// point.
///
/// Currently only filesystem snapshots are supported, but the enum is
/// designed for future extensibility (e.g. OCI image layers, remote object
/// stores).
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum StorageBackend {
    /// Filesystem snapshot (ZFS, Btrfs, AgentHarborFS, Git).
    ///
    /// The same backend is used in every execution context (local host,
    /// long-lived containers, long-lived VMs) because each environment
    /// runs its own `StartingPointProvider` + `FsSnapshotProvider` stack.
    FsSnapshot {
        /// Opaque identifier for the underlying snapshot within the
        /// filesystem snapshot provider.
        snapshot_id: String,

        /// The filesystem snapshot provider that manages this snapshot.
        provider_kind: crate::fs_snapshots::SnapshotProviderKind,

        /// Provider-specific metadata needed to reconstruct a
        /// [`crate::fs_snapshots::SnapshotRef`] for branching operations.
        ///
        /// For example, the Git provider stores `shadow_repo` path and
        /// `timestamp` here. This field is opaque to Layer 2 — it is
        /// simply stored when a starting point is created and passed
        /// through when a workspace is prepared.
        ///
        /// The `#[serde(default)]` attribute ensures backward compatibility:
        /// JSON documents that lack this field deserialize with an empty
        /// HashMap.
        #[serde(default)]
        snapshot_meta: HashMap<String, String>,
    },
}

// ---------------------------------------------------------------------------
// StartingPoint
// ---------------------------------------------------------------------------

/// A starting point that can be used to launch agent sessions.
///
/// Contains all metadata needed to identify, describe, and restore the
/// workspace state represented by this starting point.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StartingPoint {
    /// Unique identifier for this starting point.
    pub id: StartingPointId,

    /// The type of starting point (CleanClone, CleanBuild, or Dirty).
    pub kind: StartingPointKind,

    /// Repository URL this starting point is associated with.
    pub repo_url: String,

    /// The base commit (SHA) this starting point was created from.
    pub base_commit: String,

    /// For dirty starting points: the working copy state (staged + unstaged
    /// changes, and optionally untracked files not ignored by the VCS).
    /// This is `None` for clean clone and clean build starting points.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_opt_bytes"
    )]
    pub working_copy_patch: Option<Vec<u8>>,

    /// Storage backend metadata describing where the snapshot data lives.
    pub storage: StorageBackend,

    /// Provider-neutral artifact metadata. New starting points always set this
    /// field. It remains optional so serialized records created before the
    /// image-backed artifact model continue to deserialize.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<StartingPointArtifact>,

    /// Timestamp at which this starting point was created.
    pub created_at: chrono::DateTime<chrono::Utc>,

    /// Disk space consumed by this starting point (delta from parent),
    /// in bytes.
    pub disk_usage_bytes: u64,

    /// Wall-clock time taken to create this starting point.
    #[serde(with = "serde_duration_millis")]
    pub creation_duration: std::time::Duration,

    /// Timestamp of the most recent use of this starting point to launch a session.
    /// `None` if the starting point has never been used.
    ///
    /// The `#[serde(default)]` attribute ensures backward compatibility — existing
    /// serialized data without this field will deserialize with `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,

    /// Number of times this starting point has been used to launch sessions.
    ///
    /// The `#[serde(default)]` attribute ensures backward compatibility — existing
    /// serialized data without this field will deserialize with `0`.
    #[serde(default)]
    pub use_count: u64,
}

impl StartingPoint {
    /// Return explicit artifact metadata, or derive a filesystem-snapshot
    /// artifact for older records that predate M57.
    pub fn artifact_or_derived(&self) -> Option<StartingPointArtifact> {
        if let Some(artifact) = &self.artifact {
            return Some(artifact.clone());
        }

        match &self.storage {
            StorageBackend::FsSnapshot {
                snapshot_id,
                provider_kind,
                snapshot_meta,
            } => Some(StartingPointArtifact::filesystem_snapshot(
                snapshot_id.clone(),
                provider_kind.clone(),
                snapshot_meta,
                self.base_commit.clone(),
                self.disk_usage_bytes,
                self.creation_duration,
                self.created_at,
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// StartingPointRef
// ---------------------------------------------------------------------------

/// Lightweight reference to a starting point, containing only the fields
/// needed to identify and describe it without the full storage metadata.
///
/// Useful for API responses that list starting points or embed references
/// in other structures (e.g. session configs) without carrying the full
/// weight of [`StartingPoint`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StartingPointRef {
    /// Unique identifier for the referenced starting point.
    pub id: StartingPointId,

    /// The type of starting point.
    pub kind: StartingPointKind,

    /// Repository URL this starting point is associated with.
    pub repo_url: String,

    /// The base commit (SHA) this starting point was created from.
    pub base_commit: String,
}

impl From<&StartingPoint> for StartingPointRef {
    fn from(sp: &StartingPoint) -> Self {
        Self {
            id: sp.id.clone(),
            kind: sp.kind,
            repo_url: sp.repo_url.clone(),
            base_commit: sp.base_commit.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// StorageStats / RepoStorageStats
// ---------------------------------------------------------------------------

/// Aggregate storage statistics across all starting points.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StorageStats {
    /// Total disk space consumed by all starting points, in bytes.
    pub total_size_bytes: u64,

    /// Number of starting points currently stored.
    pub starting_point_count: u64,

    /// Age of the oldest starting point, if any exist.
    ///
    /// Uses `chrono::TimeDelta` (aka `chrono::Duration`) for direct
    /// interoperability with `chrono::DateTime` arithmetic.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_opt_timedelta"
    )]
    pub oldest_age: Option<chrono::TimeDelta>,

    /// Per-repository storage breakdown.
    pub per_repo: Vec<RepoStorageStats>,
}

/// Storage statistics for a single repository.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RepoStorageStats {
    /// Repository URL.
    pub repo_url: String,

    /// Disk space consumed by starting points for this repository, in bytes.
    pub size_bytes: u64,

    /// Number of starting points for this repository.
    pub count: u64,
}

// ---------------------------------------------------------------------------
// BuildConfig
// ---------------------------------------------------------------------------

/// Configuration for the build step used when creating *clean-build*
/// starting points.
///
/// The build command is executed inside a clean clone of the repository
/// after checkout. A successful exit (code 0) means the resulting workspace
/// state is suitable for snapshotting as a clean-build starting point.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct BuildConfig {
    /// Shell command to execute for the build step (e.g. `"make -j$(nproc)"`).
    ///
    /// By default the command is interpreted by the **platform's native command
    /// interpreter** — `sh -c` on Unix, `%ComSpec% /C` (i.e. `cmd.exe /C`) on
    /// Windows — chosen from the compile target alone, never from whichever
    /// shell happens to be installed on the host. `ah-starting-point`'s
    /// `build_shell` module owns that decision and reads the
    /// `command-execution-shell` / `command-execution-shell-<os>` configuration
    /// keys for a command that needs a POSIX shell on Windows.
    ///
    /// The interpreter is deliberately **not** a field of this struct: it is a
    /// property of the host and its deployment, not of a build request, so a
    /// tenant-supplied REST payload must not be able to choose it. It is
    /// supplied to the provider by whoever loaded the configuration.
    #[serde(default)]
    pub build_command: String,

    /// Additional environment variables to set during the build.
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// Optional timeout for the build step. If the build exceeds this
    /// duration it is killed and the starting point creation fails.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_opt_duration_millis"
    )]
    pub timeout: Option<std::time::Duration>,
}

// ---------------------------------------------------------------------------
// StartingPointMode
// ---------------------------------------------------------------------------

/// User-facing preference for which starting point to use when launching
/// a new agent session.
///
/// This enum drives the `TaskExecutor::provision_workspace` logic: `Auto`
/// lets the system pick the cheapest viable option, while the other
/// variants pin to a specific strategy.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum StartingPointMode {
    /// Let the system choose the best starting point automatically,
    /// based on availability and estimated provisioning cost.
    Auto,

    /// Always use a clean-build starting point (create one if necessary).
    Clean,

    /// Always use a dirty starting point captured from the current
    /// working copy.
    Dirty,

    /// Use a specific starting point identified by its ID.
    Specific(StartingPointId),
}

/// Open-ended CLI parser for [`StartingPointMode`].
///
/// The named modes remain available to help and completion generators, while
/// parsing delegates to [`FromStr`](std::str::FromStr) so an arbitrary
/// starting-point ID is not mistaken for an invalid enum value.
#[cfg(feature = "clap")]
#[derive(Clone, Debug)]
pub struct StartingPointModeValueParser;

#[cfg(feature = "clap")]
impl clap::builder::TypedValueParser for StartingPointModeValueParser {
    type Value = StartingPointMode;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        arg: Option<&clap::Arg>,
        value: &std::ffi::OsStr,
    ) -> Result<Self::Value, clap::Error> {
        let value = clap::builder::StringValueParser::new().parse_ref(cmd, arg, value)?;
        match value.parse() {
            Ok(mode) => Ok(mode),
            Err(never) => match never {},
        }
    }

    fn possible_values(
        &self,
    ) -> Option<Box<dyn Iterator<Item = clap::builder::PossibleValue> + '_>> {
        Some(Box::new(
            ["auto", "clean", "dirty"].into_iter().map(clap::builder::PossibleValue::new),
        ))
    }
}

#[cfg(feature = "clap")]
impl clap::builder::ValueParserFactory for StartingPointMode {
    type Parser = StartingPointModeValueParser;

    fn value_parser() -> Self::Parser {
        StartingPointModeValueParser
    }
}

impl std::str::FromStr for StartingPointMode {
    type Err = std::convert::Infallible;

    /// Parse a starting point mode from a CLI argument string.
    ///
    /// The three well-known keywords (`auto`, `clean`, `dirty`) are
    /// recognised case-insensitively. Any other string is treated as a
    /// specific starting point ID.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "auto" => StartingPointMode::Auto,
            "clean" => StartingPointMode::Clean,
            "dirty" => StartingPointMode::Dirty,
            _ => StartingPointMode::Specific(StartingPointId::new(s)),
        })
    }
}

// ===========================================================================
// Serde helper: std::time::Duration <-> integer milliseconds
// ===========================================================================

/// Serde helper that serialises `std::time::Duration` as an integer number
/// of milliseconds. This avoids adding new dependencies and produces compact,
/// human-readable JSON.
mod serde_duration_millis {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u128(d.as_millis())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        let millis = u64::deserialize(d)?;
        Ok(Duration::from_millis(millis))
    }
}

/// Serde helper for `Option<std::time::Duration>` serialised as optional
/// integer milliseconds.
mod serde_opt_duration_millis {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    pub fn serialize<S: Serializer>(d: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            Some(d) => s.serialize_u128(d.as_millis()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Duration>, D::Error> {
        let millis: Option<u64> = Option::deserialize(d)?;
        Ok(millis.map(Duration::from_millis))
    }
}

// ===========================================================================
// Serde helper: Option<Vec<u8>> as base64
// ===========================================================================

/// Serde helper that serialises `Option<Vec<u8>>` as an optional base64
/// string so that binary patch data is representable in JSON.
mod serde_opt_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::Serialize;
        match v {
            // Serialize as a plain JSON array of bytes. This is the default
            // serde behaviour for Vec<u8> but we need the wrapper to handle
            // the Option + skip_serializing_if combination.
            Some(bytes) => bytes.serialize(s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        Option::<Vec<u8>>::deserialize(d)
    }
}

// ===========================================================================
// Serde helper: Option<chrono::TimeDelta> as integer milliseconds
// ===========================================================================

/// Serde helper that serialises `Option<chrono::TimeDelta>` as an optional
/// integer number of milliseconds.
mod serde_opt_timedelta {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        v: &Option<chrono::TimeDelta>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match v {
            Some(td) => s.serialize_i64(td.num_milliseconds()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<chrono::TimeDelta>, D::Error> {
        let millis: Option<i64> = Option::deserialize(d)?;
        Ok(millis.and_then(chrono::TimeDelta::try_milliseconds))
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_starting_point_id_serialization() {
        let id = StartingPointId::new("sp-abc-123");

        // Serialize to JSON — should be a plain string thanks to #[serde(transparent)].
        let json = serde_json::to_string(&id).expect("serialize StartingPointId");
        assert_eq!(json, r#""sp-abc-123""#);

        // Deserialize back and verify round-trip equality.
        let roundtripped: StartingPointId =
            serde_json::from_str(&json).expect("deserialize StartingPointId");
        assert_eq!(id, roundtripped);

        // Verify Display produces the inner string.
        assert_eq!(id.to_string(), "sp-abc-123");
    }

    #[test]
    fn test_starting_point_kind_variants() {
        // Verify all three variants serialize to the expected kebab-case strings.
        let cases = [
            (StartingPointKind::CleanClone, "\"clean-clone\""),
            (StartingPointKind::CleanBuild, "\"clean-build\""),
            (StartingPointKind::Dirty, "\"dirty\""),
        ];

        for (variant, expected_json) in &cases {
            let json = serde_json::to_string(variant).expect("serialize StartingPointKind");
            assert_eq!(
                &json, expected_json,
                "serialization mismatch for {variant:?}"
            );

            // Deserialize and verify round-trip.
            let roundtripped: StartingPointKind =
                serde_json::from_str(&json).expect("deserialize StartingPointKind");
            assert_eq!(
                variant, &roundtripped,
                "round-trip mismatch for {variant:?}"
            );
        }
    }

    #[test]
    fn test_starting_point_mode_from_str() {
        // Well-known keywords (case-insensitive).
        assert_eq!(
            "auto".parse::<StartingPointMode>().unwrap(),
            StartingPointMode::Auto
        );
        assert_eq!(
            "Clean".parse::<StartingPointMode>().unwrap(),
            StartingPointMode::Clean
        );
        assert_eq!(
            "DIRTY".parse::<StartingPointMode>().unwrap(),
            StartingPointMode::Dirty
        );

        // Anything else is treated as a specific starting point ID.
        let mode = "sp-custom-id".parse::<StartingPointMode>().unwrap();
        assert_eq!(
            mode,
            StartingPointMode::Specific(StartingPointId::new("sp-custom-id"))
        );
    }

    #[test]
    fn test_starting_point_ref_from_starting_point() {
        let sp = StartingPoint {
            id: StartingPointId::new("sp-1"),
            kind: StartingPointKind::CleanBuild,
            repo_url: "https://github.com/example/repo".to_string(),
            base_commit: "abc123".to_string(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: "snap-1".to_string(),
                provider_kind: crate::fs_snapshots::SnapshotProviderKind::Zfs,
                snapshot_meta: HashMap::new(),
            },
            artifact: None,
            created_at: chrono::Utc::now(),
            disk_usage_bytes: 1024,
            creation_duration: std::time::Duration::from_secs(30),
            last_used_at: None,
            use_count: 0,
        };

        let sp_ref = StartingPointRef::from(&sp);
        assert_eq!(sp_ref.id, sp.id);
        assert_eq!(sp_ref.kind, sp.kind);
        assert_eq!(sp_ref.repo_url, sp.repo_url);
        assert_eq!(sp_ref.base_commit, sp.base_commit);
    }

    #[test]
    fn test_build_config_default() {
        let config = BuildConfig::default();
        assert!(config.build_command.is_empty());
        assert!(config.env.is_empty());
        assert!(config.timeout.is_none());
    }

    #[test]
    fn test_starting_point_json_round_trip() {
        let used_at = chrono::Utc::now();
        let sp = StartingPoint {
            id: StartingPointId::new("sp-rt"),
            kind: StartingPointKind::Dirty,
            repo_url: "https://github.com/example/repo".to_string(),
            base_commit: "deadbeef".to_string(),
            working_copy_patch: Some(vec![0x01, 0x02, 0x03]),
            storage: StorageBackend::FsSnapshot {
                snapshot_id: "snap-rt".to_string(),
                provider_kind: crate::fs_snapshots::SnapshotProviderKind::Btrfs,
                snapshot_meta: HashMap::new(),
            },
            artifact: None,
            created_at: chrono::Utc::now(),
            disk_usage_bytes: 2048,
            creation_duration: std::time::Duration::from_millis(1500),
            last_used_at: Some(used_at),
            use_count: 42,
        };

        let json = serde_json::to_string(&sp).expect("serialize StartingPoint");
        let roundtripped: StartingPoint =
            serde_json::from_str(&json).expect("deserialize StartingPoint");

        assert_eq!(roundtripped.id, sp.id);
        assert_eq!(roundtripped.kind, sp.kind);
        assert_eq!(roundtripped.repo_url, sp.repo_url);
        assert_eq!(roundtripped.base_commit, sp.base_commit);
        assert_eq!(roundtripped.working_copy_patch, sp.working_copy_patch);
        assert_eq!(roundtripped.disk_usage_bytes, sp.disk_usage_bytes);
        assert_eq!(roundtripped.creation_duration, sp.creation_duration);
        assert_eq!(roundtripped.last_used_at, sp.last_used_at);
        assert_eq!(roundtripped.use_count, sp.use_count);
        assert!(roundtripped.artifact.is_none());
    }

    /// Verify that `StartingPoint` JSON deserialization is backward compatible
    /// when `last_used_at` and `use_count` fields are absent.
    #[test]
    fn test_starting_point_json_backward_compat() {
        // JSON without the usage fields — simulates data serialized before M19.
        let json = r#"{
            "id": "sp-old",
            "kind": "clean-clone",
            "repo_url": "https://github.com/example/repo",
            "base_commit": "abc123",
            "storage": {
                "type": "fs-snapshot",
                "snapshot_id": "snap-old",
                "provider_kind": "git",
                "snapshot_meta": {}
            },
            "created_at": "2026-01-01T00:00:00Z",
            "disk_usage_bytes": 512,
            "creation_duration": 100
        }"#;

        let sp: StartingPoint =
            serde_json::from_str(json).expect("deserialize old-format StartingPoint");

        assert_eq!(sp.id, StartingPointId::new("sp-old"));
        assert!(
            sp.last_used_at.is_none(),
            "missing last_used_at should default to None"
        );
        assert_eq!(sp.use_count, 0, "missing use_count should default to 0");
        assert!(
            sp.artifact.is_none(),
            "missing artifact should default to None"
        );
        assert_eq!(
            sp.artifact_or_derived()
                .expect("legacy filesystem snapshot should derive artifact")
                .kind,
            StartingPointArtifactKind::FilesystemSnapshot
        );
    }

    /// Verify that `last_used_at` is omitted from JSON when it is `None`
    /// (skip_serializing_if = "Option::is_none").
    #[test]
    fn test_starting_point_json_skip_none_last_used_at() {
        let sp = StartingPoint {
            id: StartingPointId::new("sp-skip"),
            kind: StartingPointKind::CleanClone,
            repo_url: "https://github.com/example/repo".to_string(),
            base_commit: "abc123".to_string(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: "snap-skip".to_string(),
                provider_kind: crate::fs_snapshots::SnapshotProviderKind::Git,
                snapshot_meta: HashMap::new(),
            },
            artifact: None,
            created_at: chrono::Utc::now(),
            disk_usage_bytes: 0,
            creation_duration: std::time::Duration::ZERO,
            last_used_at: None,
            use_count: 0,
        };

        let json = serde_json::to_string(&sp).expect("serialize StartingPoint");
        assert!(
            !json.contains("last_used_at"),
            "last_used_at should be omitted when None"
        );
        // use_count should still be present because it does not have skip_serializing_if
        assert!(
            json.contains("use_count"),
            "use_count should always be present"
        );
    }

    #[test]
    fn test_starting_point_artifact_json_round_trip() {
        let created_at = chrono::DateTime::parse_from_rfc3339("2026-06-30T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let artifact = StartingPointArtifact::new(StartingPointArtifactInit {
            kind: StartingPointArtifactKind::OciImage,
            parent_layer: Some(StartingPointArtifactId::new("sp-artifact-parent")),
            recipe_cache_key: Some("recipe-v1-linux-x86_64".to_string()),
            source_materialization: StartingPointSourceMaterialization::FullCheckout,
            resolved_source_commit: "0123456789abcdef".to_string(),
            source_ref: Some("refs/heads/main".to_string()),
            execution_environment: StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                name: "default-devcontainer".to_string(),
            },
            architecture: StartingPointArchitecture {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                variant: None,
            },
            provider_native_artifact_ref: ProviderNativeArtifactRef {
                provider: "oci".to_string(),
                reference: "registry.example.com/repo/startingpoint:main".to_string(),
                metadata: BTreeMap::from([("digest".to_string(), "sha256:abcdef".to_string())]),
            },
            size_bytes: 123_456,
            actual_size_bytes: Some(98_765),
            logical_size_bytes: Some(123_456),
            cloud_storage_cost: None,
            build_duration: Duration::from_millis(9_876),
            created_at,
            last_used_at: Some(created_at),
            use_count: 3,
            retention_class: StartingPointRetentionClass::Cache,
        });

        let json = serde_json::to_string(&artifact).expect("serialize artifact");
        let roundtripped: StartingPointArtifact =
            serde_json::from_str(&json).expect("deserialize artifact");

        assert_eq!(roundtripped, artifact);
        assert_eq!(roundtripped.kind.as_str(), "oci-image");
        assert_eq!(roundtripped.retention_class.as_str(), "cache");
        assert_eq!(roundtripped.id, roundtripped.expected_identity());
    }

    #[test]
    fn starting_point_source_materialization_preserves_v1_and_scopes_v2_identity() {
        let log_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-domain-types/starting-point");
        std::fs::create_dir_all(&log_dir).expect("create starting-point identity log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "source-materialization-{}-{nonce}.log",
            std::process::id()
        ));

        let old_json = r#"{
            "id":"sp-artifact-sha256-c97aba93962f6aad6afeedd30701086982c7cadd47d93e592d2b96822df337d7",
            "kind":"oci-image",
            "parent_layer":"sp-artifact-parent",
            "recipe_cache_key":"recipe-v1-linux-x86_64",
            "resolved_source_commit":"0123456789abcdef",
            "source_ref":"refs/heads/main",
            "execution_environment":{"kind":"devcontainer","name":"default-devcontainer"},
            "architecture":{"os":"linux","arch":"x86_64"},
            "provider_native_artifact_ref":{"provider":"oci","reference":"registry.example.com/repo/startingpoint:main","metadata":{"digest":"sha256:abcdef"}},
            "size_bytes":123456,
            "actual_size_bytes":98765,
            "logical_size_bytes":123456,
            "build_duration":9876,
            "created_at":"2026-06-30T12:00:00Z",
            "last_used_at":"2026-06-30T12:00:00Z",
            "use_count":3,
            "retention_class":"cache"
        }"#;
        let legacy: StartingPointArtifact =
            serde_json::from_str(old_json).expect("deserialize pre-materialization artifact JSON");
        assert_eq!(
            legacy.source_materialization,
            StartingPointSourceMaterialization::FullCheckout,
            "old artifact JSON must default to FullCheckout; log={}",
            log_path.display()
        );
        assert_eq!(
            legacy.id,
            legacy.expected_identity(),
            "the historical v1 artifact ID changed; log={}",
            log_path.display()
        );
        assert_eq!(
            legacy.id.as_str(),
            "sp-artifact-sha256-c97aba93962f6aad6afeedd30701086982c7cadd47d93e592d2b96822df337d7",
            "the historical v1 identity bytes changed; log={}",
            log_path.display()
        );
        assert!(
            !serde_json::to_string(&legacy)
                .expect("serialize legacy artifact")
                .contains("source_materialization"),
            "FullCheckout must remain absent from the legacy wire shape; log={}",
            log_path.display()
        );

        let mut first = legacy.clone();
        first.source_materialization = StartingPointSourceMaterialization::DependencyInputsOnly;
        first.recipe_cache_key =
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string());
        first.resolved_source_commit = "1111111111111111111111111111111111111111".to_string();
        first.source_ref = Some("refs/heads/main".to_string());
        first.provider_native_artifact_ref.reference = format!(
            "registry.example.com/repo:layer3-{}",
            first.recipe_cache_key.as_deref().expect("dependency key")
        );
        first.id = first.expected_identity();
        let mut source_only = first.clone();
        source_only.resolved_source_commit = "2222222222222222222222222222222222222222".to_string();
        source_only.source_ref = Some("refs/heads/feature".to_string());
        source_only.id = source_only.expected_identity();
        assert_eq!(
            first.id,
            source_only.id,
            "dependency-only v2 identity must omit source commit/ref; log={}",
            log_path.display()
        );
        assert_ne!(
            first.resolved_source_commit,
            source_only.resolved_source_commit,
            "dependency-only records must retain honest source provenance; log={}",
            log_path.display()
        );
        assert_ne!(
            first.source_ref,
            source_only.source_ref,
            "dependency-only records must retain the requested source ref; log={}",
            log_path.display()
        );
        std::fs::write(
            &log_path,
            format!(
                "legacy_id={}\ndependency_id={}\nfirst_commit={}\nsource_only_commit={}\n",
                legacy.id,
                first.id,
                first.resolved_source_commit,
                source_only.resolved_source_commit
            ),
        )
        .expect("write starting-point identity regression log");
    }

    #[test]
    fn test_starting_point_artifact_identity_changes_on_immutable_inputs() {
        let created_at = chrono::DateTime::parse_from_rfc3339("2026-06-30T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let base = StartingPointArtifact::new(StartingPointArtifactInit {
            kind: StartingPointArtifactKind::CloudVmImage,
            parent_layer: Some(StartingPointArtifactId::new("parent-a")),
            recipe_cache_key: Some("recipe-a".to_string()),
            source_materialization: StartingPointSourceMaterialization::FullCheckout,
            resolved_source_commit: "commit-a".to_string(),
            source_ref: Some("refs/heads/main".to_string()),
            execution_environment: StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::CloudVm,
                name: "aws-prod-us-east-1".to_string(),
            },
            architecture: StartingPointArchitecture {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                variant: None,
            },
            provider_native_artifact_ref: ProviderNativeArtifactRef {
                provider: "aws-ec2".to_string(),
                reference: "ami-1234567890abcdef0".to_string(),
                metadata: BTreeMap::from([("region".to_string(), "us-east-1".to_string())]),
            },
            size_bytes: 10,
            actual_size_bytes: Some(8),
            logical_size_bytes: Some(10),
            cloud_storage_cost: Some(StartingPointCloudStorageCost {
                currency: Some("USD".to_string()),
                estimated_monthly_storage_cost_micros: Some(1_250_000),
                storage_gib_month: Some(10),
                source: Some("test-price-sheet".to_string()),
            }),
            build_duration: Duration::from_secs(1),
            created_at,
            last_used_at: None,
            use_count: 0,
            retention_class: StartingPointRetentionClass::Cache,
        });

        let mut changed_parent = base.clone();
        changed_parent.parent_layer = Some(StartingPointArtifactId::new("parent-b"));
        assert_ne!(base.id, changed_parent.expected_identity());

        let mut changed_recipe = base.clone();
        changed_recipe.recipe_cache_key = Some("recipe-b".to_string());
        assert_ne!(base.id, changed_recipe.expected_identity());

        let mut changed_commit = base.clone();
        changed_commit.resolved_source_commit = "commit-b".to_string();
        assert_ne!(base.id, changed_commit.expected_identity());

        let mut changed_ref = base.clone();
        changed_ref.source_ref = Some("refs/heads/release".to_string());
        assert_ne!(base.id, changed_ref.expected_identity());

        let mut changed_env = base.clone();
        changed_env.execution_environment.name = "aws-prod-eu-west-1".to_string();
        assert_ne!(base.id, changed_env.expected_identity());

        let mut changed_arch = base.clone();
        changed_arch.architecture.arch = "aarch64".to_string();
        assert_ne!(base.id, changed_arch.expected_identity());

        let mut changed_provider_ref = base.clone();
        changed_provider_ref.provider_native_artifact_ref.reference =
            "ami-fedcba09876543210".to_string();
        assert_ne!(base.id, changed_provider_ref.expected_identity());

        let mut changed_lifecycle = base.clone();
        changed_lifecycle.size_bytes += 1;
        changed_lifecycle.actual_size_bytes = Some(9);
        changed_lifecycle.logical_size_bytes = Some(11);
        changed_lifecycle.build_duration += Duration::from_secs(1);
        changed_lifecycle.created_at += chrono::Duration::seconds(1);
        changed_lifecycle.last_used_at = Some(created_at);
        changed_lifecycle.use_count += 1;
        changed_lifecycle.retention_class = StartingPointRetentionClass::Protected;
        assert_eq!(
            base.id,
            changed_lifecycle.expected_identity(),
            "mutable lifecycle metadata must not change artifact identity"
        );
    }

    #[test]
    fn test_storage_stats_json_round_trip() {
        let stats = StorageStats {
            total_size_bytes: 1_000_000,
            starting_point_count: 5,
            oldest_age: Some(chrono::TimeDelta::try_hours(24).unwrap()),
            per_repo: vec![RepoStorageStats {
                repo_url: "https://github.com/example/repo".to_string(),
                size_bytes: 500_000,
                count: 3,
            }],
        };

        let json = serde_json::to_string(&stats).expect("serialize StorageStats");
        let roundtripped: StorageStats =
            serde_json::from_str(&json).expect("deserialize StorageStats");

        assert_eq!(roundtripped.total_size_bytes, stats.total_size_bytes);
        assert_eq!(
            roundtripped.starting_point_count,
            stats.starting_point_count
        );
        assert_eq!(roundtripped.oldest_age, stats.oldest_age);
        assert_eq!(roundtripped.per_repo.len(), 1);
        assert_eq!(
            roundtripped.per_repo[0].repo_url,
            "https://github.com/example/repo"
        );
    }
}
