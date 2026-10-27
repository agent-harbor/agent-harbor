// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud-VM-backed provider-native launcher placeholder for Layer-4 cloud image artifacts.

use ah_domain_types::starting_point::StartingPointArtifactKind;
use ah_rest_api_contract::RuntimeType;
use anyhow::Result;
use async_trait::async_trait;
use thiserror::Error;

use crate::starting_point_image_launcher::{
    CLOUD_VM_IMAGE_PROVIDER_IDS, ProviderNativeImageLaunchOutcome,
    ProviderNativeImageLaunchRequest, ProviderNativeImageLauncher,
};

#[derive(Debug, Error)]
pub enum CloudVmImageLaunchError {
    #[error("cloud VM image launcher supports only runtime_type=local, got {runtime_type:?}")]
    UnsupportedRuntime { runtime_type: RuntimeType },

    #[error(
        "cloud VM image launcher supports only artifact_kind=cloud-vm-image, got {artifact_kind}"
    )]
    UnsupportedArtifactKind { artifact_kind: String },

    #[error("cloud VM image launcher requires a non-empty provider")]
    EmptyProvider,

    #[error(
        "unsupported cloud VM image provider `{provider}`; supported providers are aws-ec2, gcp-compute, azure-vm, oci-compute, hetzner-cloud, digitalocean, ovh-cloud, openstack, kube-pod, kubevirt, and nomad-job"
    )]
    UnsupportedProvider { provider: String },

    #[error("cloud VM image launcher requires a non-empty VM image reference")]
    EmptyImageReference,

    #[error("cloud VM provider-native image launcher is unavailable: {reason}")]
    LauncherUnavailable { reason: String },
}

/// Provider-native launcher for cloud VM image starting points.
///
/// The current production default intentionally installs this as an unavailable
/// launcher so routed cloud image artifacts fail closed with a provider-specific
/// configuration error instead of falling through as an unregistered route.
pub struct CloudVmImageLauncher {
    unavailable_reason: String,
}

impl CloudVmImageLauncher {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            unavailable_reason: reason.into(),
        }
    }
}

#[async_trait]
impl ProviderNativeImageLauncher for CloudVmImageLauncher {
    async fn launch_image_starting_point(
        &self,
        request: ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome> {
        validate_launch_request(&request)?;
        Err(CloudVmImageLaunchError::LauncherUnavailable {
            reason: self.unavailable_reason.clone(),
        }
        .into())
    }
}

fn validate_launch_request(request: &ProviderNativeImageLaunchRequest) -> Result<()> {
    if request.runtime_type != RuntimeType::Local {
        return Err(CloudVmImageLaunchError::UnsupportedRuntime {
            runtime_type: request.runtime_type.clone(),
        }
        .into());
    }
    if request.artifact_kind != StartingPointArtifactKind::CloudVmImage {
        return Err(CloudVmImageLaunchError::UnsupportedArtifactKind {
            artifact_kind: request.artifact_kind.as_str().to_string(),
        }
        .into());
    }

    let provider = request.provider_ref.provider.trim();
    if provider.is_empty() {
        return Err(CloudVmImageLaunchError::EmptyProvider.into());
    }
    let normalized_provider = provider.to_ascii_lowercase();
    if !CLOUD_VM_IMAGE_PROVIDER_IDS.contains(&normalized_provider.as_str()) {
        return Err(CloudVmImageLaunchError::UnsupportedProvider {
            provider: provider.to_string(),
        }
        .into());
    }

    if request.provider_ref.reference.trim().is_empty() {
        return Err(CloudVmImageLaunchError::EmptyImageReference.into());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::WorkingCopyMode;
    use ah_domain_types::starting_point::ProviderNativeArtifactRef;
    use ah_local_db::TenantContext;
    use std::collections::BTreeMap;
    use std::io::Write as _;
    use std::path::{Path, PathBuf};

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn create(test_name: &str) -> Self {
            let log_dir = PathBuf::from("target")
                .join("test-logs")
                .join("ah-rest-server")
                .join("cloud-vm-image-launcher");
            std::fs::create_dir_all(&log_dir).expect("create test log directory");
            let path = log_dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
            let file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .expect("create test log file");
            Self { path, file }
        }

        fn record(&mut self, line: impl AsRef<str>) {
            writeln!(self.file, "{}", line.as_ref()).expect("write test log line");
        }

        fn context(&self) -> String {
            format!(
                "log={} ({} bytes)",
                self.path.display(),
                log_size(&self.path)
            )
        }
    }

    fn log_size(path: &Path) -> u64 {
        std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
    }

    fn launch_request(
        runtime_type: RuntimeType,
        artifact_kind: StartingPointArtifactKind,
        provider: &str,
        reference: &str,
    ) -> ProviderNativeImageLaunchRequest {
        ProviderNativeImageLaunchRequest {
            session_id: Some("session-cloud-vm".to_string()),
            tenant: TenantContext::default(),
            project_id: Some("project-1".to_string()),
            runtime_type,
            source_workspace_path: PathBuf::from("/workspace/source"),
            working_copy_mode: WorkingCopyMode::Isolated,
            selected_starting_point_id: "sp-cloud-vm".to_string(),
            selected_artifact_id: "artifact-cloud-vm".to_string(),
            artifact_kind,
            provider_ref: ProviderNativeArtifactRef {
                provider: provider.to_string(),
                reference: reference.to_string(),
                metadata: BTreeMap::new(),
            },
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn unavailable_cloud_vm_launcher_reports_cloud_configuration_error() {
        let mut log =
            TestLog::create("unavailable_cloud_vm_launcher_reports_cloud_configuration_error");
        let launcher = CloudVmImageLauncher::unavailable("no cloud VM launcher configured");

        let error = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                "aws-ec2",
                "ami-1234567890abcdef0",
            ))
            .await
            .expect_err("unavailable cloud launcher must fail closed");
        let message = format!("{error:#}");
        log.record(format!("error={message}"));

        assert!(
            message.contains("cloud VM provider-native image launcher is unavailable"),
            "unexpected error: {message}; {}",
            log.context()
        );
        assert!(
            message.contains("no cloud VM launcher configured"),
            "unexpected error: {message}; {}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn unavailable_cloud_vm_launcher_rejects_non_cloud_artifacts_before_unavailable() {
        let mut log = TestLog::create(
            "unavailable_cloud_vm_launcher_rejects_non_cloud_artifacts_before_unavailable",
        );
        let launcher = CloudVmImageLauncher::unavailable("no cloud VM launcher configured");

        let error = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                "aws-ec2",
                "ami-1234567890abcdef0",
            ))
            .await
            .expect_err("non-cloud artifact must fail validation before unavailable guard");
        let message = format!("{error:#}");
        log.record(format!("error={message}"));

        assert!(
            message.contains("supports only artifact_kind=cloud-vm-image"),
            "unexpected error: {message}; {}",
            log.context()
        );
        assert!(
            !message.contains("provider-native image launcher is unavailable"),
            "validation should run before unavailable guard: {message}; {}",
            log.context()
        );
    }
}
