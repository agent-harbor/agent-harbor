// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Starting point management for agent sessions.
//!
//! This crate implements **Layer 2** of the starting point architecture:
//! repository-aware build caching, selection, and lifecycle management.
//! It builds on top of the **Layer 1** `FsSnapshotProvider` trait
//! (from `ah-fs-snapshots-traits`) which handles raw filesystem snapshot
//! operations (ZFS, Btrfs, AgentHarborFS, Git).
//!
//! # Architecture
//!
//! ```text
//! Layer 2 (this crate)              Layer 1 (ah-fs-snapshots-traits)
//! ─────────────────────             ────────────────────────────────
//! StartingPointProvider             FsSnapshotProvider
//!   - list/find/get by repo+commit    - snapshot_now / branch_from_snapshot
//!   - create clean clone/build        - list_snapshots / cleanup
//!   - capture dirty                   - prepare_writable_workspace
//!   - cost-based selection
//!   - LRU eviction
//! ```
//!
//! The `StartingPointProvider` trait generalises the existing REST server's
//! `SnapshotCache` (`crates/ah-rest-server/src/executor.rs`) into a
//! reusable abstraction that works in every execution context: local host,
//! long-lived devcontainers, and long-lived VMs.
//!
//! # Standalone testability
//!
//! This crate depends only on `ah-fs-snapshots-traits`, `ah-domain-types`,
//! and (in the future) `ah-repo`. Integration tests can use real Git repos
//! and in-memory AgentHarborFS without pulling in the REST server or CLI.

pub mod auto_select;
pub mod branch_maintenance;
pub mod build_shell;
pub mod cloud_image_adapter;
pub mod cost;
pub mod host_fs;
pub mod local_image_adapter;
pub mod provider;
pub mod stub_provider;
pub mod vm_provider;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub use build_shell::{
    BuildShell, BuildShellOrigin, COMMAND_EXECUTION_SHELL_ENV,
    COMMAND_EXECUTION_SHELL_OS_ENV_PREFIX, ShellHost, ShellPlatform, ShellQuoting,
};
pub use cloud_image_adapter::{
    CLOUD_IMAGE_REPLICAS_METADATA_KEY, CloudImageAdapter, CloudImageAdapterOptions,
    CloudImageArtifact, CloudImageConsistencyPolicy, CloudImageCostMetadata,
    CloudImageCreateRequest, CloudImageCreateResult, CloudImageCreationFlow,
    CloudImageDeleteOutcome, CloudImageIntent, CloudImageIntentStatus, CloudImageIntentStore,
    CloudImageLaunchRequest, CloudImageNativeKind, CloudImageOperationStatus, CloudImageOperations,
    CloudImageOrphanPolicy, CloudImageProviderCapabilities, CloudImageQuota,
    CloudImageReconcileReport, CloudImageRegionScope, CloudImageReplicaState,
    CloudImageReplicaStatus, CloudImageResolveRequest, CloudImageSource,
    cloud_vm_create_mapping_request, cloud_vm_delete_mapping_request,
    cloud_vm_resolve_mapping_request, decode_cloud_image_replicas_metadata,
    encode_cloud_image_replicas_metadata, supported_cloud_image_provider_capabilities,
};
pub use host_fs::HostFsStartingPointProvider;
pub use local_image_adapter::{
    CommandBackedImageAdapter, ImageAdapterReconcileOptions, ImageAdapterReconcileReport,
    ImageArtifactSize, ImageCommandOutput, ImageCommandRunner, ImageCreateRequest,
    ImageDeleteOutcome, ImageFinalizeRequest, LimaImageAdapter, LocalImageArtifact,
    OciImageAdapter, PendingLocalImage, Qcow2ImageAdapter, StartingPointImageAdapter,
    SystemImageCommandRunner, TartImageAdapter,
};
pub use provider::StartingPointProvider;
pub use stub_provider::{StubFsSnapshotProvider, StubSnapshotPresence};
pub use vm_provider::{
    BuildOutcome, BuildRunner, GuestVmId, StartingPointOwner, StubBuildRunner, VmSnapshotRef,
    VmStartingPointProvider,
};

#[cfg(any(test, feature = "test-support"))]
pub use test_support::InMemoryStartingPointProvider;

#[cfg(feature = "test-support")]
pub use test_support::InMemoryAgentHarborFsProvider;
