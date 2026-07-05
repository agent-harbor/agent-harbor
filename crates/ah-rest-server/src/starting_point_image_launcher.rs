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

/// Handoff returned after materializing an image-backed starting point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderNativeImageLaunchHandoff {
    /// Writable workspace path visible to this executor process.
    LocalWorkspace { workspace_path: PathBuf },
    /// Writable workspace exists behind a target REST access point.
    RemoteRestAccessPoint {
        target_rest_url: String,
        target_workspace_identity: String,
    },
}

/// Result of materializing an image-backed starting point for execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderNativeImageLaunchOutcome {
    /// How the launched workspace must be handed off for task execution.
    pub handoff: ProviderNativeImageLaunchHandoff,
    /// Base REST URL for the materialized target environment, when the
    /// launcher exposes an access point capable of handling `/api/v1/delta/apply`.
    pub delta_apply_rest_url: Option<String>,
}

impl ProviderNativeImageLaunchOutcome {
    pub fn local_workspace(workspace_path: impl Into<PathBuf>) -> Self {
        Self {
            handoff: ProviderNativeImageLaunchHandoff::LocalWorkspace {
                workspace_path: workspace_path.into(),
            },
            delta_apply_rest_url: None,
        }
    }

    pub fn remote_rest_access_point(
        target_rest_url: impl Into<String>,
        target_workspace_identity: impl Into<String>,
    ) -> Self {
        let target_rest_url = target_rest_url.into();
        Self {
            handoff: ProviderNativeImageLaunchHandoff::RemoteRestAccessPoint {
                target_rest_url: target_rest_url.clone(),
                target_workspace_identity: target_workspace_identity.into(),
            },
            delta_apply_rest_url: Some(target_rest_url),
        }
    }

    pub fn with_delta_apply_rest_url(mut self, rest_url: impl Into<String>) -> Self {
        self.delta_apply_rest_url = Some(rest_url.into());
        self
    }
}

/// Launches image-backed starting-point artifacts into writable workspaces.
#[async_trait]
pub trait ProviderNativeImageLauncher: Send + Sync {
    async fn launch_image_starting_point(
        &self,
        request: ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome>;

    /// Release a provider-owned launch for a terminal or failed session.
    ///
    /// Implementations return `Ok(true)` when a retained launch was found and
    /// removed or a provider-native cleanup fallback removed/attempted a known
    /// launch, `Ok(false)` when this launcher owns no launch for the session.
    async fn cleanup_image_launch(&self, _session_id: &str) -> Result<bool> {
        Ok(false)
    }
}
