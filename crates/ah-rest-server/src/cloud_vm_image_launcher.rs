// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud-VM-backed provider-native launcher for Layer-4 cloud image artifacts.
//!
//! A task whose selected starting-point artifact is a `cloud-vm-image` routes
//! here (`ProviderNativeImageLauncherRoute::cloud_vm_image`). The launcher
//! validates the request and hands it to the [`CloudVmImageLaunchBackend`]
//! the host installed for the artifact's provider; with none installed (the
//! standalone REST server, or a provider no backend serves) the route fails
//! closed with a configuration error, as it always did.
//!
//! The daemon installs a backend after it builds its cloud VM session
//! launcher, which is why the backend lives in a [`CloudVmImageBackendSlot`]
//! shared between the task executor (built first) and the daemon: the AWS
//! backend (`ah_cli::agent::cloud_image_task_backend`) launches the instance
//! from the artifact's AMI through the same path as
//! `POST /api/v1/vm-sessions/launch` (`specs/Cloud-VM-Adapters.md`
//! § "Cloud VM image starting points").

use std::sync::{Arc, RwLock};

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

/// Launches validated `cloud-vm-image` requests for the providers it serves.
#[async_trait]
pub trait CloudVmImageLaunchBackend: Send + Sync {
    /// Whether this backend launches images of `provider` (a normalized
    /// cloud orchestrator id such as `aws-ec2`).
    fn serves(&self, provider: &str) -> bool;

    /// Launch the artifact's image for the request's session. The request
    /// has been validated: a `cloud-vm-image` artifact of a served provider
    /// with a non-empty image reference.
    async fn launch(
        &self,
        request: ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome>;
}

/// The backend a host installs after the task executor is built; empty until
/// then (and for good on a host that installs none).
#[derive(Clone, Default)]
pub struct CloudVmImageBackendSlot(Arc<RwLock<Option<Arc<dyn CloudVmImageLaunchBackend>>>>);

impl CloudVmImageBackendSlot {
    /// An empty slot.
    pub fn new() -> Self {
        Self::default()
    }

    /// Install `backend`, replacing any installed before.
    pub fn install(&self, backend: Arc<dyn CloudVmImageLaunchBackend>) {
        *self.0.write().unwrap_or_else(|p| p.into_inner()) = Some(backend);
    }

    /// The installed backend, if any.
    pub fn get(&self) -> Option<Arc<dyn CloudVmImageLaunchBackend>> {
        self.0.read().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl std::fmt::Debug for CloudVmImageBackendSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudVmImageBackendSlot")
            .field("installed", &self.get().is_some())
            .finish()
    }
}

/// Provider-native launcher for cloud VM image starting points.
///
/// Requests are validated, then launched by the backend installed in the
/// launcher's [`CloudVmImageBackendSlot`] for the artifact's provider. When
/// no backend serves the provider the launch fails closed with a
/// provider-specific configuration error instead of falling through as an
/// unregistered route.
pub struct CloudVmImageLauncher {
    unavailable_reason: String,
    backend: CloudVmImageBackendSlot,
}

impl CloudVmImageLauncher {
    /// A launcher that fails every launch closed with `reason`.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self::with_backend_slot(reason, CloudVmImageBackendSlot::new())
    }

    /// A launcher that launches through the backend installed in `backend`,
    /// failing closed with `reason` while none serves the provider.
    pub fn with_backend_slot(reason: impl Into<String>, backend: CloudVmImageBackendSlot) -> Self {
        Self {
            unavailable_reason: reason.into(),
            backend,
        }
    }
}

#[async_trait]
impl ProviderNativeImageLauncher for CloudVmImageLauncher {
    /// Always: the cloud backend runs the session's agent in the guest as a
    /// child VM session ([`ProviderNativeImageLaunchOutcome::delegated_vm_session`]),
    /// and nothing delivers the task's Extension selection to that guest yet
    /// (Department SaaS Connectors M7f S3, after SaaS M8 slice B2).
    fn may_run_in_delegated_vm(
        &self,
        _runtime_type: &RuntimeType,
        _artifact_kind: StartingPointArtifactKind,
        _provider: &str,
    ) -> bool {
        true
    }

    async fn launch_image_starting_point(
        &self,
        request: ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome> {
        validate_launch_request(&request)?;
        let provider = request.provider_ref.provider.trim().to_ascii_lowercase();
        match self.backend.get() {
            Some(backend) if backend.serves(&provider) => backend.launch(request).await,
            Some(_) => Err(CloudVmImageLaunchError::LauncherUnavailable {
                reason: format!(
                    "{}; the installed cloud VM image launcher does not launch `{provider}` images",
                    self.unavailable_reason
                ),
            }
            .into()),
            None => Err(CloudVmImageLaunchError::LauncherUnavailable {
                reason: self.unavailable_reason.clone(),
            }
            .into()),
        }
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

    /// A backend that records what it was asked to launch (the real one,
    /// `ah_cli::agent::cloud_image_task_backend`, is driven end to end by
    /// `ah-cli`'s `nsp10_cloud_image_route` test; this one isolates the
    /// launcher's routing).
    struct RecordingBackend {
        launched: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait]
    impl CloudVmImageLaunchBackend for RecordingBackend {
        fn serves(&self, provider: &str) -> bool {
            provider == "aws-ec2"
        }

        async fn launch(
            &self,
            request: ProviderNativeImageLaunchRequest,
        ) -> Result<ProviderNativeImageLaunchOutcome> {
            self.launched.lock().unwrap().push(request.provider_ref.reference.clone());
            Ok(ProviderNativeImageLaunchOutcome::delegated_vm_session(
                "child",
                "executor",
                "agent_exited",
                Some(0),
                "",
            ))
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn installed_backend_launches_the_providers_it_serves() {
        let mut log = TestLog::create("installed_backend_launches_the_providers_it_serves");
        let slot = CloudVmImageBackendSlot::new();
        let launcher = CloudVmImageLauncher::with_backend_slot("no backend yet", slot.clone());

        // Before the backend is installed the route fails closed.
        let before = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                "aws-ec2",
                "ami-0before",
            ))
            .await
            .expect_err("no backend installed yet");
        log.record(format!("before={before:#}"));
        assert!(
            format!("{before:#}").contains("no backend yet"),
            "{before:#}; {}",
            log.context()
        );

        let backend = Arc::new(RecordingBackend {
            launched: std::sync::Mutex::new(Vec::new()),
        });
        slot.install(backend.clone());
        let outcome = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                "AWS-EC2",
                "ami-0after",
            ))
            .await
            .expect("an installed backend launches its provider");
        assert!(matches!(
            outcome.handoff,
            crate::starting_point_image_launcher::ProviderNativeImageLaunchHandoff::DelegatedVmSession { .. }
        ));
        assert_eq!(
            *backend.launched.lock().unwrap(),
            vec!["ami-0after".to_string()]
        );

        // A provider the backend does not serve still fails closed, naming it.
        let other = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                "gcp-compute",
                "projects/p/global/images/i",
            ))
            .await
            .expect_err("gcp-compute is not served");
        log.record(format!("other={other:#}"));
        assert!(
            format!("{other:#}").contains("does not launch `gcp-compute` images"),
            "{other:#}; {}",
            log.context()
        );
        assert_eq!(backend.launched.lock().unwrap().len(), 1);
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
