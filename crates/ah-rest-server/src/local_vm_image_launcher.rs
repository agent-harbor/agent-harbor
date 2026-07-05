// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local-VM-backed provider-native launcher for Layer-4 VM image artifacts.
//!
//! The current [`ah_vm::VmOrchestrator`] surface can create, start, and delete
//! VMs, but it does not yet expose a provider-neutral REST access-point or
//! tunnel primitive. This launcher therefore fails closed unless the immutable
//! provider reference metadata supplies the target REST handoff explicitly.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ah_domain_types::starting_point::StartingPointArtifactKind;
use ah_rest_api_contract::RuntimeType;
use ah_vm::{VmCreateOptions, VmError, VmId, VmOrchestrator};
use anyhow::{Context, Result};
use async_trait::async_trait;
use thiserror::Error;
use tokio::sync::Mutex;

use crate::starting_point_image_launcher::{
    ProviderNativeImageLaunchOutcome, ProviderNativeImageLaunchRequest, ProviderNativeImageLauncher,
};

pub const TARGET_REST_URL_METADATA_KEY: &str = "targetRestUrl";
pub const TARGET_WORKSPACE_IDENTITY_METADATA_KEY: &str = "targetWorkspaceIdentity";

const IMAGE_LAUNCH_VM_NAME_PREFIX: &str = "ah-local-vm-sp-";
const IMAGE_LAUNCH_VM_HASH_HEX_LEN: usize = 32;

#[derive(Debug, Error)]
pub enum LocalVmImageLaunchError {
    #[error("local VM image launcher supports only runtime_type=local, got {runtime_type:?}")]
    UnsupportedRuntime { runtime_type: RuntimeType },

    #[error(
        "local VM image launcher supports only artifact_kind=local-vm-image, got {artifact_kind}"
    )]
    UnsupportedArtifactKind { artifact_kind: String },

    #[error("local VM image launcher requires a non-empty provider")]
    EmptyProvider,

    #[error(
        "unsupported local VM image provider `{provider}`; supported providers are qemu, qemu-linux, qemu-kvm, and qemu-default"
    )]
    UnsupportedProvider { provider: String },

    #[error("local VM image launcher requires a non-empty VM image reference")]
    EmptyImageReference,

    #[error(
        "local VM provider-native launch needs REST access-point/tunnel support: artifact metadata key `{key}` is missing or empty"
    )]
    MissingAccessPointMetadata { key: &'static str },

    #[error(
        "local VM provider-native launch received invalid target REST URL in metadata key `{key}`: `{value}` ({reason})"
    )]
    InvalidTargetRestUrl {
        key: &'static str,
        value: String,
        reason: String,
    },

    #[error(
        "local VM provider-native launch needs a non-empty target workspace identity in artifact metadata key `{key}`"
    )]
    InvalidTargetWorkspaceIdentity { key: &'static str },

    #[error(
        "local VM provider-native launcher has no usable VM orchestrator for qemu-compatible providers: {reason}"
    )]
    OrchestratorUnavailable { reason: String },
}

/// Registry retaining running local VM image launches for the server lifetime.
#[derive(Default)]
pub struct LocalVmImageLaunchRegistry {
    launches: Mutex<HashMap<String, RetainedLocalVmImageLaunch>>,
}

impl LocalVmImageLaunchRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    async fn retain(&self, launch_id: String, launch: RetainedLocalVmImageLaunch) {
        self.launches.lock().await.insert(launch_id, launch);
    }

    async fn take_launch(&self, launch_id: &str) -> Option<RetainedLocalVmImageLaunch> {
        self.launches.lock().await.remove(launch_id)
    }

    pub async fn len(&self) -> usize {
        self.launches.lock().await.len()
    }

    pub async fn is_empty(&self) -> bool {
        self.len().await == 0
    }

    pub async fn contains_launch(&self, launch_id: &str) -> bool {
        self.launches.lock().await.contains_key(launch_id)
    }

    pub async fn launch_infos(&self) -> Vec<LocalVmImageLaunchInfo> {
        let mut infos: Vec<_> =
            self.launches.lock().await.values().map(|launch| launch.info.clone()).collect();
        infos.sort_by(|left, right| left.launch_id.cmp(&right.launch_id));
        infos
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalVmImageLaunchInfo {
    pub launch_id: String,
    pub session_id: Option<String>,
    pub vm_id: VmId,
    pub vm_name: String,
    pub provider: String,
    pub image_reference: String,
    pub target_rest_url: String,
    pub target_workspace_identity: String,
}

struct RetainedLocalVmImageLaunch {
    info: LocalVmImageLaunchInfo,
}

/// Provider-native launcher for local VM image starting points.
pub struct LocalVmImageLauncher {
    orchestrator: Option<Arc<dyn VmOrchestrator>>,
    unavailable_reason: Option<String>,
    registry: Arc<LocalVmImageLaunchRegistry>,
}

impl LocalVmImageLauncher {
    pub fn new(orchestrator: Arc<dyn VmOrchestrator>) -> Self {
        Self::with_registry(orchestrator, Arc::new(LocalVmImageLaunchRegistry::new()))
    }

    pub fn with_registry(
        orchestrator: Arc<dyn VmOrchestrator>,
        registry: Arc<LocalVmImageLaunchRegistry>,
    ) -> Self {
        Self {
            orchestrator: Some(orchestrator),
            unavailable_reason: None,
            registry,
        }
    }

    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            orchestrator: None,
            unavailable_reason: Some(reason.into()),
            registry: Arc::new(LocalVmImageLaunchRegistry::new()),
        }
    }

    pub fn retained_launch_registry(&self) -> Arc<LocalVmImageLaunchRegistry> {
        Arc::clone(&self.registry)
    }

    pub async fn retained_launch_count(&self) -> usize {
        self.registry.len().await
    }

    fn orchestrator(&self) -> Result<Arc<dyn VmOrchestrator>> {
        self.orchestrator.as_ref().cloned().ok_or_else(|| {
            LocalVmImageLaunchError::OrchestratorUnavailable {
                reason: self
                    .unavailable_reason
                    .clone()
                    .unwrap_or_else(|| "no VM orchestrator configured".to_string()),
            }
            .into()
        })
    }
}

#[async_trait]
impl ProviderNativeImageLauncher for LocalVmImageLauncher {
    async fn launch_image_starting_point(
        &self,
        request: ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome> {
        let validated = validate_launch_request(&request)?;
        let orchestrator = self.orchestrator()?;
        let launch_id = request
            .session_id
            .as_deref()
            .filter(|session_id| !session_id.trim().is_empty())
            .map(|session_id| session_id.trim().to_string())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let vm_name = deterministic_vm_name_for_launch_id(&launch_id);

        let vm_id = create_and_start_vm(
            Arc::clone(&orchestrator),
            vm_name.clone(),
            validated.image_reference.clone(),
        )
        .await
        .with_context(|| {
            format!(
                "failed to launch local VM starting-point image `{}` with provider `{}`",
                validated.image_reference, validated.provider
            )
        })?;

        self.registry
            .retain(
                launch_id.clone(),
                RetainedLocalVmImageLaunch {
                    info: LocalVmImageLaunchInfo {
                        launch_id,
                        session_id: request.session_id.clone(),
                        vm_id,
                        vm_name,
                        provider: validated.provider,
                        image_reference: validated.image_reference,
                        target_rest_url: validated.access_point.target_rest_url.clone(),
                        target_workspace_identity: validated
                            .access_point
                            .target_workspace_identity
                            .clone(),
                    },
                },
            )
            .await;

        Ok(ProviderNativeImageLaunchOutcome::remote_rest_access_point(
            validated.access_point.target_rest_url,
            validated.access_point.target_workspace_identity,
        ))
    }

    async fn cleanup_image_launch(&self, session_id: &str) -> Result<bool> {
        let launch_id = session_id.trim();
        if launch_id.is_empty() {
            return Ok(false);
        }

        let Some(launch) = self.registry.take_launch(launch_id).await else {
            return Ok(false);
        };

        let orchestrator = match self.orchestrator() {
            Ok(orchestrator) => orchestrator,
            Err(error) => {
                self.registry.retain(launch.info.launch_id.clone(), launch).await;
                return Err(error);
            }
        };
        let vm_id = launch.info.vm_id.clone();
        let delete_result = delete_vm(Arc::clone(&orchestrator), vm_id.clone()).await;
        match delete_result {
            Ok(()) | Err(VmError::NotFound(_)) => Ok(true),
            Err(error) => {
                self.registry.retain(launch.info.launch_id.clone(), launch).await;
                Err(error).with_context(|| {
                    format!(
                        "failed to clean up local VM starting-point launch VM `{vm_id}` \
                         for session `{launch_id}`"
                    )
                })
            }
        }
    }
}

struct ValidatedLocalVmLaunch {
    provider: String,
    image_reference: String,
    access_point: LocalVmRemoteRestAccessPoint,
}

struct LocalVmRemoteRestAccessPoint {
    target_rest_url: String,
    target_workspace_identity: String,
}

fn validate_launch_request(
    request: &ProviderNativeImageLaunchRequest,
) -> Result<ValidatedLocalVmLaunch> {
    if request.runtime_type != RuntimeType::Local {
        return Err(LocalVmImageLaunchError::UnsupportedRuntime {
            runtime_type: request.runtime_type.clone(),
        }
        .into());
    }

    if request.artifact_kind != StartingPointArtifactKind::LocalVmImage {
        return Err(LocalVmImageLaunchError::UnsupportedArtifactKind {
            artifact_kind: request.artifact_kind.as_str().to_string(),
        }
        .into());
    }

    let provider = request.provider_ref.provider.trim().to_ascii_lowercase();
    if provider.is_empty() {
        return Err(LocalVmImageLaunchError::EmptyProvider.into());
    }
    if !is_supported_local_vm_provider(&provider) {
        return Err(LocalVmImageLaunchError::UnsupportedProvider {
            provider: request.provider_ref.provider.clone(),
        }
        .into());
    }

    let image_reference = request.provider_ref.reference.trim();
    if image_reference.is_empty() {
        return Err(LocalVmImageLaunchError::EmptyImageReference.into());
    }

    Ok(ValidatedLocalVmLaunch {
        provider,
        image_reference: image_reference.to_string(),
        access_point: access_point_from_metadata(&request.provider_ref.metadata)?,
    })
}

fn is_supported_local_vm_provider(provider: &str) -> bool {
    matches!(
        provider,
        "qemu" | "qemu-linux" | "qemu-kvm" | "qemu-default"
    )
}

fn access_point_from_metadata(
    metadata: &BTreeMap<String, String>,
) -> Result<LocalVmRemoteRestAccessPoint> {
    let target_rest_url =
        validate_target_rest_url(required_metadata(metadata, TARGET_REST_URL_METADATA_KEY)?)?;
    let target_workspace_identity = validate_target_workspace_identity(required_metadata(
        metadata,
        TARGET_WORKSPACE_IDENTITY_METADATA_KEY,
    )?)?;

    Ok(LocalVmRemoteRestAccessPoint {
        target_rest_url,
        target_workspace_identity,
    })
}

fn required_metadata<'a>(
    metadata: &'a BTreeMap<String, String>,
    key: &'static str,
) -> Result<&'a str> {
    metadata
        .get(key)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| LocalVmImageLaunchError::MissingAccessPointMetadata { key }.into())
}

fn validate_target_rest_url(value: &str) -> Result<String> {
    let parsed =
        url::Url::parse(value).map_err(|source| LocalVmImageLaunchError::InvalidTargetRestUrl {
            key: TARGET_REST_URL_METADATA_KEY,
            value: value.to_string(),
            reason: source.to_string(),
        })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(LocalVmImageLaunchError::InvalidTargetRestUrl {
            key: TARGET_REST_URL_METADATA_KEY,
            value: value.to_string(),
            reason: "scheme must be http or https".to_string(),
        }
        .into());
    }
    if parsed.host_str().is_none() {
        return Err(LocalVmImageLaunchError::InvalidTargetRestUrl {
            key: TARGET_REST_URL_METADATA_KEY,
            value: value.to_string(),
            reason: "URL must include a host".to_string(),
        }
        .into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(LocalVmImageLaunchError::InvalidTargetRestUrl {
            key: TARGET_REST_URL_METADATA_KEY,
            value: value.to_string(),
            reason: "URL must not include credentials".to_string(),
        }
        .into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(LocalVmImageLaunchError::InvalidTargetRestUrl {
            key: TARGET_REST_URL_METADATA_KEY,
            value: value.to_string(),
            reason: "URL must not include a query string or fragment".to_string(),
        }
        .into());
    }

    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

fn validate_target_workspace_identity(value: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() || value.contains('\0') {
        return Err(LocalVmImageLaunchError::InvalidTargetWorkspaceIdentity {
            key: TARGET_WORKSPACE_IDENTITY_METADATA_KEY,
        }
        .into());
    }
    Ok(value.to_string())
}

async fn create_and_start_vm(
    orchestrator: Arc<dyn VmOrchestrator>,
    vm_name: String,
    image_reference: String,
) -> Result<VmId> {
    tokio::task::spawn_blocking(move || {
        let opts = VmCreateOptions {
            name: Some(&vm_name),
            image: &image_reference,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: Vec::new(),
            ssh_user: None,
            cloud_init: None,
        };
        let vm_id = orchestrator.create_vm(&opts)?;
        if let Err(error) = orchestrator.start_vm(&vm_id) {
            let _ = orchestrator.delete_vm(&vm_id, true);
            return Err(error);
        }
        Ok(vm_id)
    })
    .await
    .context("local VM create/start task panicked")?
    .map_err(Into::into)
}

async fn delete_vm(orchestrator: Arc<dyn VmOrchestrator>, vm_id: VmId) -> Result<(), VmError> {
    tokio::task::spawn_blocking(move || orchestrator.delete_vm(&vm_id, true))
        .await
        .map_err(|error| VmError::Other(format!("local VM delete task panicked: {error}")))?
}

fn deterministic_vm_name_for_launch_id(launch_id: &str) -> String {
    let digest = blake3::hash(launch_id.as_bytes()).to_hex().to_string();
    format!(
        "{IMAGE_LAUNCH_VM_NAME_PREFIX}{}",
        &digest[..IMAGE_LAUNCH_VM_HASH_HEX_LEN]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::starting_point_image_launcher::ProviderNativeImageLaunchHandoff;
    use ah_core::WorkingCopyMode;
    use ah_domain_types::starting_point::ProviderNativeArtifactRef;
    use ah_local_db::TenantContext;
    use ah_vm::mock::MockVmOrchestrator;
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
                .join("local-vm-image-launcher");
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

    fn provider_ref(
        provider: &str,
        reference: &str,
        metadata: BTreeMap<String, String>,
    ) -> ProviderNativeArtifactRef {
        ProviderNativeArtifactRef {
            provider: provider.to_string(),
            reference: reference.to_string(),
            metadata,
        }
    }

    fn access_metadata() -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                TARGET_REST_URL_METADATA_KEY.to_string(),
                "http://127.0.0.1:49160/".to_string(),
            ),
            (
                TARGET_WORKSPACE_IDENTITY_METADATA_KEY.to_string(),
                "/workspace".to_string(),
            ),
        ])
    }

    fn launch_request(
        session_id: &str,
        runtime_type: RuntimeType,
        artifact_kind: StartingPointArtifactKind,
        provider: &str,
        reference: &str,
        metadata: BTreeMap<String, String>,
    ) -> ProviderNativeImageLaunchRequest {
        ProviderNativeImageLaunchRequest {
            session_id: Some(session_id.to_string()),
            tenant: TenantContext::default(),
            project_id: Some("project-1".to_string()),
            runtime_type,
            source_workspace_path: PathBuf::from("/host/source"),
            working_copy_mode: WorkingCopyMode::Isolated,
            selected_starting_point_id: "sp-local-vm".to_string(),
            selected_artifact_id: "artifact-local-vm".to_string(),
            artifact_kind,
            provider_ref: provider_ref(provider, reference, metadata),
        }
    }

    fn launcher_with_mock(
        image: &str,
    ) -> (
        LocalVmImageLauncher,
        Arc<MockVmOrchestrator>,
        Arc<LocalVmImageLaunchRegistry>,
    ) {
        let orchestrator = Arc::new(MockVmOrchestrator::new().with_image(image));
        let registry = Arc::new(LocalVmImageLaunchRegistry::new());
        let orchestrator_trait: Arc<dyn VmOrchestrator> = orchestrator.clone();
        (
            LocalVmImageLauncher::with_registry(orchestrator_trait, Arc::clone(&registry)),
            orchestrator,
            registry,
        )
    }

    #[tokio::test]
    async fn local_vm_image_launches_with_metadata_and_retains_vm() {
        let mut log = TestLog::create("local_vm_image_launches_with_metadata_and_retains_vm");
        let (launcher, orchestrator, registry) = launcher_with_mock("layer4.qcow2");
        let request = launch_request(
            "session-local-vm",
            RuntimeType::Local,
            StartingPointArtifactKind::LocalVmImage,
            "qemu-linux",
            "layer4.qcow2",
            access_metadata(),
        );
        log.record(format!(
            "launching provider_ref={}:{}",
            request.provider_ref.provider, request.provider_ref.reference
        ));

        let outcome = launcher
            .launch_image_starting_point(request)
            .await
            .expect("local VM launch should succeed with explicit REST metadata");
        log.record(format!("outcome={outcome:?}"));

        assert_eq!(
            outcome.handoff,
            ProviderNativeImageLaunchHandoff::RemoteRestAccessPoint {
                target_rest_url: "http://127.0.0.1:49160".to_string(),
                target_workspace_identity: "/workspace".to_string(),
            },
            "{}",
            log.context()
        );
        assert_eq!(
            outcome.delta_apply_rest_url.as_deref(),
            Some("http://127.0.0.1:49160"),
            "{}",
            log.context()
        );
        assert_eq!(orchestrator.vm_count(), 1, "{}", log.context());

        let create_calls = orchestrator.calls_for("create_vm");
        assert_eq!(create_calls.len(), 1, "{}", log.context());
        assert!(
            create_calls[0].args.contains(&"image=layer4.qcow2".to_string()),
            "{}",
            log.context()
        );
        assert!(
            create_calls[0].args.contains(&format!(
                "name={}",
                deterministic_vm_name_for_launch_id("session-local-vm")
            )),
            "{}",
            log.context()
        );
        let start_calls = orchestrator.calls_for("start_vm");
        assert_eq!(start_calls.len(), 1, "{}", log.context());

        let infos = registry.launch_infos().await;
        assert_eq!(infos.len(), 1, "{}", log.context());
        assert_eq!(infos[0].launch_id, "session-local-vm", "{}", log.context());
        assert_eq!(
            infos[0].session_id.as_deref(),
            Some("session-local-vm"),
            "{}",
            log.context()
        );
        assert_eq!(infos[0].provider, "qemu-linux", "{}", log.context());
        assert_eq!(
            infos[0].image_reference,
            "layer4.qcow2",
            "{}",
            log.context()
        );
        assert_eq!(
            infos[0].target_rest_url,
            "http://127.0.0.1:49160",
            "{}",
            log.context()
        );
        assert_eq!(
            infos[0].target_workspace_identity,
            "/workspace",
            "{}",
            log.context()
        );
    }

    #[tokio::test]
    async fn local_vm_image_cleanup_deletes_retained_vm_and_is_idempotent() {
        let mut log =
            TestLog::create("local_vm_image_cleanup_deletes_retained_vm_and_is_idempotent");
        let (launcher, orchestrator, registry) = launcher_with_mock("cleanup-layer4.qcow2");

        let unknown = launcher
            .cleanup_image_launch("unknown-session")
            .await
            .expect("unknown cleanup should not error");
        assert!(!unknown, "{}", log.context());

        launcher
            .launch_image_starting_point(launch_request(
                "session-cleanup",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                "qemu",
                "cleanup-layer4.qcow2",
                access_metadata(),
            ))
            .await
            .expect("launch should succeed");
        let vm_id = registry.launch_infos().await[0].vm_id.clone();
        log.record(format!("retained_vm_id={vm_id}"));

        let cleaned = launcher
            .cleanup_image_launch("session-cleanup")
            .await
            .expect("cleanup should delete retained VM");
        assert!(cleaned, "{}", log.context());
        assert_eq!(orchestrator.vm_count(), 0, "{}", log.context());
        assert!(registry.is_empty().await, "{}", log.context());

        let delete_calls = orchestrator.calls_for("delete_vm");
        assert_eq!(delete_calls.len(), 1, "{}", log.context());
        assert_eq!(
            delete_calls[0].args,
            vec![vm_id, "force=true".to_string()],
            "{}",
            log.context()
        );

        let cleaned_again = launcher
            .cleanup_image_launch("session-cleanup")
            .await
            .expect("cleanup should be idempotent after removal");
        assert!(!cleaned_again, "{}", log.context());
    }

    #[tokio::test]
    async fn local_vm_image_missing_access_metadata_fails_closed_before_vm_create() {
        let mut log =
            TestLog::create("local_vm_image_missing_access_metadata_fails_closed_before_vm_create");
        let (launcher, orchestrator, registry) = launcher_with_mock("missing-metadata.qcow2");

        let error = launcher
            .launch_image_starting_point(launch_request(
                "session-missing-metadata",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                "qemu",
                "missing-metadata.qcow2",
                BTreeMap::new(),
            ))
            .await
            .expect_err("missing target REST metadata must fail closed");
        log.record(format!("error={error:#}"));
        let message = error.to_string();

        assert!(
            message.contains("REST access-point/tunnel support"),
            "{}",
            log.context()
        );
        assert!(
            message.contains(TARGET_REST_URL_METADATA_KEY),
            "{}",
            log.context()
        );
        assert_eq!(orchestrator.vm_count(), 0, "{}", log.context());
        assert!(
            orchestrator.calls_for("create_vm").is_empty(),
            "{}",
            log.context()
        );
        assert!(registry.is_empty().await, "{}", log.context());
    }

    #[tokio::test]
    async fn local_vm_image_rejects_invalid_access_metadata_before_vm_create() {
        let mut log =
            TestLog::create("local_vm_image_rejects_invalid_access_metadata_before_vm_create");
        let (launcher, orchestrator, registry) = launcher_with_mock("invalid-metadata.qcow2");
        let mut metadata = access_metadata();
        metadata.insert(
            TARGET_REST_URL_METADATA_KEY.to_string(),
            "ssh://127.0.0.1:49160".to_string(),
        );

        let error = launcher
            .launch_image_starting_point(launch_request(
                "session-invalid-metadata",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                "qemu",
                "invalid-metadata.qcow2",
                metadata,
            ))
            .await
            .expect_err("invalid target REST URL must fail closed");
        log.record(format!("error={error:#}"));
        let message = error.to_string();

        assert!(
            message.contains("invalid target REST URL"),
            "{}",
            log.context()
        );
        assert!(message.contains("http or https"), "{}", log.context());
        assert_eq!(orchestrator.vm_count(), 0, "{}", log.context());
        assert!(
            orchestrator.calls_for("create_vm").is_empty(),
            "{}",
            log.context()
        );
        assert!(registry.is_empty().await, "{}", log.context());
    }

    #[tokio::test]
    async fn local_vm_image_rejects_unsupported_provider_and_cloud_kind_without_vm_create() {
        let mut log = TestLog::create(
            "local_vm_image_rejects_unsupported_provider_and_cloud_kind_without_vm_create",
        );
        let (launcher, orchestrator, registry) = launcher_with_mock("unsupported.qcow2");

        let unsupported_provider = launcher
            .launch_image_starting_point(launch_request(
                "session-unsupported-provider",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                "lima",
                "unsupported.qcow2",
                access_metadata(),
            ))
            .await
            .expect_err("unsupported local VM provider must fail closed");
        log.record(format!(
            "unsupported_provider_error={unsupported_provider:#}"
        ));
        assert!(
            unsupported_provider.to_string().contains("unsupported local VM image provider"),
            "{}",
            log.context()
        );

        let cloud_kind = launcher
            .launch_image_starting_point(launch_request(
                "session-cloud-kind",
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                "qemu",
                "cloud-image-ref",
                access_metadata(),
            ))
            .await
            .expect_err("cloud VM image kind must not be accepted by local VM launcher");
        log.record(format!("cloud_kind_error={cloud_kind:#}"));
        assert!(
            cloud_kind.to_string().contains("supports only artifact_kind=local-vm-image"),
            "{}",
            log.context()
        );

        assert_eq!(orchestrator.vm_count(), 0, "{}", log.context());
        assert!(
            orchestrator.calls_for("create_vm").is_empty(),
            "{}",
            log.context()
        );
        assert!(registry.is_empty().await, "{}", log.context());
    }

    #[tokio::test]
    async fn local_vm_image_start_failure_deletes_unretained_vm() {
        let mut log = TestLog::create("local_vm_image_start_failure_deletes_unretained_vm");
        let orchestrator = Arc::new(
            MockVmOrchestrator::new()
                .with_image("start-failure.qcow2")
                .with_start_error("boot timeout"),
        );
        let registry = Arc::new(LocalVmImageLaunchRegistry::new());
        let orchestrator_trait: Arc<dyn VmOrchestrator> = orchestrator.clone();
        let launcher =
            LocalVmImageLauncher::with_registry(orchestrator_trait, Arc::clone(&registry));

        let error = launcher
            .launch_image_starting_point(launch_request(
                "session-start-failure",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                "qemu",
                "start-failure.qcow2",
                access_metadata(),
            ))
            .await
            .expect_err("start failure should fail the launch");
        log.record(format!("error={error:#}"));

        assert!(
            error.to_string().contains("failed to launch local VM"),
            "{}",
            log.context()
        );
        assert_eq!(
            orchestrator.calls_for("create_vm").len(),
            1,
            "{}",
            log.context()
        );
        assert_eq!(
            orchestrator.calls_for("start_vm").len(),
            1,
            "{}",
            log.context()
        );
        assert_eq!(
            orchestrator.calls_for("delete_vm").len(),
            1,
            "{}",
            log.context()
        );
        assert_eq!(orchestrator.vm_count(), 0, "{}", log.context());
        assert!(registry.is_empty().await, "{}", log.context());
    }

    #[tokio::test]
    async fn local_vm_image_cleanup_orchestrator_unavailable_preserves_retained_launch() {
        let log = TestLog::create(
            "local_vm_image_cleanup_orchestrator_unavailable_preserves_retained_launch",
        );
        let registry = Arc::new(LocalVmImageLaunchRegistry::new());
        let launcher = LocalVmImageLauncher {
            orchestrator: None,
            unavailable_reason: Some("test orchestrator unavailable".to_string()),
            registry: Arc::clone(&registry),
        };
        registry
            .retain(
                "session-retained".to_string(),
                RetainedLocalVmImageLaunch {
                    info: LocalVmImageLaunchInfo {
                        launch_id: "session-retained".to_string(),
                        session_id: Some("session-retained".to_string()),
                        vm_id: "vm-retained".to_string(),
                        vm_name: deterministic_vm_name_for_launch_id("session-retained"),
                        provider: "qemu".to_string(),
                        image_reference: "retained.qcow2".to_string(),
                        target_rest_url: "http://127.0.0.1:49160".to_string(),
                        target_workspace_identity: "/workspace".to_string(),
                    },
                },
            )
            .await;

        let error = launcher
            .cleanup_image_launch("session-retained")
            .await
            .expect_err("unavailable orchestrator must report cleanup failure");
        let message = error.to_string();
        assert!(
            message.contains("no usable VM orchestrator"),
            "unexpected error: {message}; {}",
            log.context()
        );
        assert!(
            registry.contains_launch("session-retained").await,
            "cleanup failure must not drop retained launch state. {}",
            log.context()
        );
        assert_eq!(registry.len().await, 1, "{}", log.context());
    }
}
