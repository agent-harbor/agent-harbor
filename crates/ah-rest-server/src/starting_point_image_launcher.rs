// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider-native launch seam for image-backed starting-point artifacts.
//!
//! This module intentionally defines only the executor-facing contract. Concrete
//! Docker, local VM, and cloud VM launchers are wired separately so the default
//! REST executor continues to fail closed when no backend is configured.

use ah_core::WorkingCopyMode;
use ah_domain_types::starting_point::{ProviderNativeArtifactRef, StartingPointArtifactKind};
use ah_local_db::TenantContext;
use ah_rest_api_contract::RuntimeType;
use anyhow::Result;
use async_trait::async_trait;
use std::path::PathBuf;

/// Immutable context required to launch a provider-native image artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderNativeImageLaunchRequest {
    /// Session being materialized, when the caller has already allocated one.
    pub session_id: Option<String>,
    /// Tenant scope used for the selected starting-point record.
    pub tenant: TenantContext,
    /// Project scope associated with the launch request, when present.
    pub project_id: Option<String>,
    /// Runtime requested by the session.
    pub runtime_type: RuntimeType,
    /// Source workspace path that the image artifact was selected against.
    pub source_workspace_path: PathBuf,
    /// Requested working-copy mode before provider-native materialization.
    pub working_copy_mode: WorkingCopyMode,
    /// Starting-point record selected by the REST resolver.
    pub selected_starting_point_id: String,
    /// Immutable artifact identity selected by the REST resolver.
    pub selected_artifact_id: String,
    /// Provider-neutral artifact kind selected by the REST resolver.
    pub artifact_kind: StartingPointArtifactKind,
    /// Provider-native artifact reference to materialize.
    pub provider_ref: ProviderNativeArtifactRef,
}

/// Result of materializing an image-backed starting point for execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderNativeImageLaunchOutcome {
    /// Writable workspace or mount path the agent should execute in.
    pub workspace_path: PathBuf,
    /// Base REST URL for the materialized target environment, when the
    /// launcher exposes an access point capable of handling `/api/v1/delta/apply`.
    pub delta_apply_rest_url: Option<String>,
}

/// Launches image-backed starting-point artifacts into writable workspaces.
#[async_trait]
pub trait ProviderNativeImageLauncher: Send + Sync {
    async fn launch_image_starting_point(
        &self,
        request: ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome>;
}
