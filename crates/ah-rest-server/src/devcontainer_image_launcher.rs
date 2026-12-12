// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Devcontainer-backed provider-native launcher for OCI starting-point images.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use ah_devcontainer::bootstrap::{BootstrapConfig, bootstrap_access_point};
use ah_devcontainer::config::DevcontainerConfig;
use ah_devcontainer::manager::{DevcontainerManager, WorkspaceMountMode};
use ah_domain_types::starting_point::StartingPointArtifactKind;
use ah_rest_api_contract::RuntimeType;
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use tokio::sync::Mutex;

use crate::starting_point_image_launcher::{
    ProviderNativeImageLaunchOutcome, ProviderNativeImageLaunchRequest, ProviderNativeImageLauncher,
};

const IMAGE_WORKSPACE_IDENTITY: &str = "/workspace";
const IMAGE_LAUNCH_CONTAINER_NAME_PREFIX: &str = "ah-devcontainer-sp-";
const IMAGE_LAUNCH_CONTAINER_HASH_HEX_LEN: usize = 32;

/// Registry retaining running devcontainer image launches for the server lifetime.
#[derive(Default)]
pub struct DevcontainerImageLaunchRegistry {
    launches: Mutex<HashMap<String, RetainedDevcontainerImageLaunch>>,
}

impl DevcontainerImageLaunchRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    async fn retain(&self, launch_id: String, launch: RetainedDevcontainerImageLaunch) {
        self.launches.lock().await.insert(launch_id, launch);
    }

    pub async fn remove_launch(&self, launch_id: &str) -> bool {
        let removed = {
            let mut launches = self.launches.lock().await;
            launches.remove(launch_id)
        };
        removed.is_some()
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

    pub async fn launch_infos(&self) -> Vec<DevcontainerImageLaunchInfo> {
        let mut infos: Vec<_> =
            self.launches.lock().await.values().map(|launch| launch.info.clone()).collect();
        infos.sort_by(|left, right| left.launch_id.cmp(&right.launch_id));
        infos
    }
}

/// Test-visible summary of a retained image launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevcontainerImageLaunchInfo {
    pub launch_id: String,
    pub session_id: Option<String>,
    pub container_name: String,
    pub image_reference: String,
    pub target_rest_url: String,
    pub target_workspace_identity: String,
}

struct RetainedDevcontainerImageLaunch {
    info: DevcontainerImageLaunchInfo,
    _handle: Box<dyn RetainedDevcontainerHandle>,
}

trait RetainedDevcontainerHandle: Send {}

impl<T: Send> RetainedDevcontainerHandle for T {}

/// Provider-native launcher for devcontainer OCI image starting points.
pub struct DevcontainerOciImageLauncher {
    runtime: Arc<dyn DevcontainerOciLaunchRuntime>,
    registry: Arc<DevcontainerImageLaunchRegistry>,
    bootstrap_config: BootstrapConfig,
}

impl DevcontainerOciImageLauncher {
    pub fn new() -> Self {
        Self::with_registry(Arc::new(DevcontainerImageLaunchRegistry::new()))
    }

    pub fn with_registry(registry: Arc<DevcontainerImageLaunchRegistry>) -> Self {
        Self {
            runtime: Arc::new(RealDevcontainerOciLaunchRuntime),
            registry,
            bootstrap_config: BootstrapConfig::default(),
        }
    }

    pub fn retained_launch_registry(&self) -> Arc<DevcontainerImageLaunchRegistry> {
        Arc::clone(&self.registry)
    }

    pub async fn retained_launch_count(&self) -> usize {
        self.registry.len().await
    }

    /// Override the bootstrap configuration used for launched image access points.
    ///
    /// The default remains [`BootstrapConfig::default`]. This seam is used by
    /// live launcher tests to select a non-default access-point port while
    /// exercising the same real runtime path used in production.
    pub fn with_bootstrap_config(mut self, bootstrap_config: BootstrapConfig) -> Self {
        self.bootstrap_config = bootstrap_config;
        self
    }

    #[cfg(test)]
    fn with_runtime_for_testing(
        runtime: Arc<dyn DevcontainerOciLaunchRuntime>,
        registry: Arc<DevcontainerImageLaunchRegistry>,
    ) -> Self {
        Self {
            runtime,
            registry,
            bootstrap_config: BootstrapConfig::default(),
        }
    }
}

impl Default for DevcontainerOciImageLauncher {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ProviderNativeImageLauncher for DevcontainerOciImageLauncher {
    /// Never: every launch returns a remote REST access point (the Agent
    /// Harbor server in the launched environment), which is delivered the
    /// task's Extension selection (Department SaaS Connectors M7f S2).
    fn may_run_in_delegated_vm(
        &self,
        _runtime_type: &RuntimeType,
        _artifact_kind: StartingPointArtifactKind,
        _provider: &str,
    ) -> bool {
        false
    }

    async fn launch_image_starting_point(
        &self,
        request: ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome> {
        let image_reference = validate_launch_request(&request)?;
        let launch_id = request
            .session_id
            .as_deref()
            .filter(|session_id| !session_id.trim().is_empty())
            .map(|session_id| session_id.trim().to_string())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let container_name = deterministic_container_name_for_launch_id(&launch_id);
        self.bootstrap_config
            .validate()
            .context("invalid devcontainer OCI launcher bootstrap configuration")?;

        let launch_spec = DevcontainerOciLaunchSpec {
            config: devcontainer_config_for_image(&image_reference),
            source_workspace_path: request.source_workspace_path.clone(),
            workspace_mount_mode: WorkspaceMountMode::ImageWorkspace,
            bootstrap_config: self.bootstrap_config.clone(),
            container_name: container_name.clone(),
        };

        let launched = self.runtime.launch(launch_spec).await.with_context(|| {
            format!("failed to launch devcontainer OCI starting-point image `{image_reference}`")
        })?;

        if !launched.bootstrap_success {
            bail!("devcontainer OCI starting-point image bootstrap reported failure");
        }

        let target_rest_url = format!("http://127.0.0.1:{}", launched.host_port);
        let target_workspace_identity = IMAGE_WORKSPACE_IDENTITY.to_string();
        let retained_launch = RetainedDevcontainerImageLaunch {
            info: DevcontainerImageLaunchInfo {
                launch_id: launch_id.clone(),
                session_id: request.session_id.clone(),
                container_name,
                image_reference,
                target_rest_url: target_rest_url.clone(),
                target_workspace_identity: target_workspace_identity.clone(),
            },
            _handle: launched.retained_handle,
        };
        self.registry.retain(launch_id, retained_launch).await;

        Ok(ProviderNativeImageLaunchOutcome::remote_rest_access_point(
            target_rest_url,
            target_workspace_identity,
        ))
    }

    async fn cleanup_image_launch(&self, session_id: &str) -> Result<bool> {
        let launch_id = session_id.trim();
        if launch_id.is_empty() {
            return Ok(false);
        }
        if self.registry.remove_launch(launch_id).await {
            return Ok(true);
        }

        let container_name = deterministic_container_name_for_launch_id(launch_id);
        self.runtime.cleanup_container_name(&container_name).await.with_context(|| {
            format!(
                "failed to clean up devcontainer OCI starting-point launch container \
                 `{container_name}` for session `{launch_id}`"
            )
        })
    }
}

#[derive(Clone)]
struct DevcontainerOciLaunchSpec {
    config: DevcontainerConfig,
    source_workspace_path: PathBuf,
    workspace_mount_mode: WorkspaceMountMode,
    bootstrap_config: BootstrapConfig,
    container_name: String,
}

struct DevcontainerOciRuntimeLaunch {
    host_port: u16,
    bootstrap_success: bool,
    retained_handle: Box<dyn RetainedDevcontainerHandle>,
}

#[async_trait]
trait DevcontainerOciLaunchRuntime: Send + Sync {
    async fn launch(&self, spec: DevcontainerOciLaunchSpec)
    -> Result<DevcontainerOciRuntimeLaunch>;

    async fn cleanup_container_name(&self, container_name: &str) -> Result<bool>;
}

struct RealDevcontainerOciLaunchRuntime;

#[async_trait]
impl DevcontainerOciLaunchRuntime for RealDevcontainerOciLaunchRuntime {
    async fn launch(
        &self,
        spec: DevcontainerOciLaunchSpec,
    ) -> Result<DevcontainerOciRuntimeLaunch> {
        let mut manager = manager_for_launch_spec(&spec)?;

        manager.start().await.context("failed to start devcontainer")?;
        let bootstrap = bootstrap_access_point(&manager, &spec.bootstrap_config)
            .await
            .context("failed to bootstrap REST access point inside devcontainer")?;

        Ok(DevcontainerOciRuntimeLaunch {
            host_port: bootstrap.host_port,
            bootstrap_success: bootstrap.success,
            retained_handle: Box::new(manager),
        })
    }

    async fn cleanup_container_name(&self, container_name: &str) -> Result<bool> {
        DevcontainerManager::cleanup_container_by_name(container_name).await
    }
}

fn manager_for_launch_spec(spec: &DevcontainerOciLaunchSpec) -> Result<DevcontainerManager> {
    let manager = DevcontainerManager::new(spec.config.clone(), spec.source_workspace_path.clone())
        .context("failed to create devcontainer manager")?;
    configure_manager_for_launch_spec(manager, spec)
}

fn configure_manager_for_launch_spec(
    manager: DevcontainerManager,
    spec: &DevcontainerOciLaunchSpec,
) -> Result<DevcontainerManager> {
    let options = manager_launch_options_for_spec(spec);
    manager
        .with_container_name(options.container_name)
        .context("failed to configure devcontainer container name")?
        .with_workspace_mount_mode(options.workspace_mount_mode)
        .context("failed to configure image-workspace devcontainer mount mode")
        .map(|manager| manager.with_access_point_port(options.access_point_port))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DevcontainerManagerLaunchOptions {
    container_name: String,
    workspace_mount_mode: WorkspaceMountMode,
    access_point_port: u16,
}

fn manager_launch_options_for_spec(
    spec: &DevcontainerOciLaunchSpec,
) -> DevcontainerManagerLaunchOptions {
    DevcontainerManagerLaunchOptions {
        container_name: spec.container_name.clone(),
        workspace_mount_mode: spec.workspace_mount_mode,
        access_point_port: spec.bootstrap_config.access_point_port,
    }
}

fn validate_launch_request(request: &ProviderNativeImageLaunchRequest) -> Result<String> {
    if request.runtime_type != RuntimeType::Devcontainer {
        bail!(
            "devcontainer OCI image launcher supports only runtime_type=devcontainer, got {:?}",
            request.runtime_type
        );
    }

    if request.artifact_kind != StartingPointArtifactKind::OciImage {
        bail!(
            "devcontainer OCI image launcher supports only artifact_kind=oci-image, got {}",
            request.artifact_kind.as_str()
        );
    }

    let provider = request.provider_ref.provider.trim().to_ascii_lowercase();
    if provider.is_empty() {
        bail!("devcontainer OCI image launcher requires a non-empty provider");
    }

    if !matches!(
        provider.as_str(),
        "docker" | "podman" | "oci" | "devcontainer"
    ) {
        bail!(
            "unsupported OCI image provider `{}` for devcontainer launcher; \
             supported providers are docker, podman, oci, and devcontainer",
            request.provider_ref.provider
        );
    }

    let image_reference = request.provider_ref.reference.trim();
    if image_reference.is_empty() {
        bail!("devcontainer OCI image launcher requires a non-empty OCI image reference");
    }

    Ok(image_reference.to_string())
}

fn devcontainer_config_for_image(image_reference: &str) -> DevcontainerConfig {
    DevcontainerConfig {
        name: Some("Agent Harbor starting-point image".to_string()),
        image: Some(image_reference.to_string()),
        build: None,
        container_env: HashMap::new(),
        mounts: Vec::new(),
        forward_ports: Vec::new(),
        post_create_command: None,
        post_start_command: None,
        remote_user: None,
        features: HashMap::new(),
    }
}

fn deterministic_container_name_for_launch_id(launch_id: &str) -> String {
    let digest = blake3::hash(launch_id.as_bytes()).to_hex().to_string();
    format!(
        "{IMAGE_LAUNCH_CONTAINER_NAME_PREFIX}{}",
        &digest[..IMAGE_LAUNCH_CONTAINER_HASH_HEX_LEN]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::starting_point_image_launcher::{
        ProviderNativeImageLaunchHandoff, RoutedProviderNativeImageLauncher,
    };
    use ah_core::WorkingCopyMode;
    use ah_domain_types::starting_point::ProviderNativeArtifactRef;
    use ah_local_db::TenantContext;
    use std::collections::BTreeMap;
    use std::collections::HashSet;
    use std::io::Write as _;
    use std::path::Path;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn create(test_name: &str) -> Self {
            let log_dir = PathBuf::from("target")
                .join("test-logs")
                .join("ah-rest-server")
                .join("devcontainer-image-launcher");
            std::fs::create_dir_all(&log_dir).expect("create test log directory");
            let path = log_dir.join(format!("{}-{}.log", test_name, uuid::Uuid::new_v4()));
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

    #[derive(Default)]
    struct FakeDevcontainerOciLaunchRuntime {
        calls: StdMutex<Vec<DevcontainerOciLaunchSpec>>,
        cleanup_calls: StdMutex<Vec<String>>,
        cleanup_existing_names: StdMutex<HashSet<String>>,
        cleanup_fail_message: StdMutex<Option<String>>,
        fail_message: StdMutex<Option<String>>,
        bootstrap_success: StdMutex<bool>,
        retained_handle_drops: Arc<AtomicUsize>,
        host_port: u16,
    }

    impl FakeDevcontainerOciLaunchRuntime {
        fn new(host_port: u16) -> Self {
            Self {
                host_port,
                bootstrap_success: StdMutex::new(true),
                ..Self::default()
            }
        }

        fn calls(&self) -> Vec<DevcontainerOciLaunchSpec> {
            self.calls.lock().expect("calls mutex").clone()
        }

        fn cleanup_calls(&self) -> Vec<String> {
            self.cleanup_calls.lock().expect("cleanup calls mutex").clone()
        }

        fn mark_container_exists_for_cleanup(&self, container_name: &str) {
            self.cleanup_existing_names
                .lock()
                .expect("cleanup names mutex")
                .insert(container_name.to_string());
        }

        fn fail_with(&self, message: &str) {
            *self.fail_message.lock().expect("fail mutex") = Some(message.to_string());
        }

        fn fail_cleanup_with(&self, message: &str) {
            *self.cleanup_fail_message.lock().expect("cleanup fail mutex") =
                Some(message.to_string());
        }

        fn set_bootstrap_success(&self, success: bool) {
            *self.bootstrap_success.lock().expect("bootstrap mutex") = success;
        }

        fn retained_handle_drop_count(&self) -> usize {
            self.retained_handle_drops.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl DevcontainerOciLaunchRuntime for FakeDevcontainerOciLaunchRuntime {
        async fn launch(
            &self,
            spec: DevcontainerOciLaunchSpec,
        ) -> Result<DevcontainerOciRuntimeLaunch> {
            self.calls.lock().expect("calls mutex").push(spec);

            if let Some(message) = self.fail_message.lock().expect("fail mutex").clone() {
                bail!("{message}");
            }

            Ok(DevcontainerOciRuntimeLaunch {
                host_port: self.host_port,
                bootstrap_success: *self.bootstrap_success.lock().expect("bootstrap mutex"),
                retained_handle: Box::new(FakeRetainedHandle {
                    drops: Arc::clone(&self.retained_handle_drops),
                }),
            })
        }

        async fn cleanup_container_name(&self, container_name: &str) -> Result<bool> {
            self.cleanup_calls
                .lock()
                .expect("cleanup calls mutex")
                .push(container_name.to_string());

            if let Some(message) =
                self.cleanup_fail_message.lock().expect("cleanup fail mutex").clone()
            {
                bail!("{message}");
            }

            Ok(self
                .cleanup_existing_names
                .lock()
                .expect("cleanup names mutex")
                .remove(container_name))
        }
    }

    struct FakeRetainedHandle {
        drops: Arc<AtomicUsize>,
    }

    impl Drop for FakeRetainedHandle {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn provider_ref(provider: &str, reference: &str) -> ProviderNativeArtifactRef {
        ProviderNativeArtifactRef {
            provider: provider.to_string(),
            reference: reference.to_string(),
            metadata: BTreeMap::new(),
        }
    }

    fn launch_request(
        runtime_type: RuntimeType,
        artifact_kind: StartingPointArtifactKind,
        provider: &str,
        reference: &str,
    ) -> ProviderNativeImageLaunchRequest {
        ProviderNativeImageLaunchRequest {
            session_id: Some("session-devcontainer-oci".to_string()),
            tenant: TenantContext::default(),
            project_id: Some("project-1".to_string()),
            runtime_type,
            source_workspace_path: PathBuf::from("/host/source"),
            working_copy_mode: WorkingCopyMode::Isolated,
            selected_starting_point_id: "sp-1".to_string(),
            selected_artifact_id: "artifact-1".to_string(),
            artifact_kind,
            provider_ref: provider_ref(provider, reference),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn launches_devcontainer_oci_image_with_image_workspace_mount_mode() {
        let mut log =
            TestLog::create("launches_devcontainer_oci_image_with_image_workspace_mount_mode");
        let runtime = Arc::new(FakeDevcontainerOciLaunchRuntime::new(49152));
        let registry = Arc::new(DevcontainerImageLaunchRegistry::new());
        let launcher =
            DevcontainerOciImageLauncher::with_runtime_for_testing(runtime.clone(), registry);
        let request = launch_request(
            RuntimeType::Devcontainer,
            StartingPointArtifactKind::OciImage,
            "oci",
            "registry.example.test/app:sp",
        );
        log.record(format!(
            "launching provider_ref={}:{}",
            request.provider_ref.provider, request.provider_ref.reference
        ));

        let outcome = launcher
            .launch_image_starting_point(request)
            .await
            .expect("launch should succeed");
        log.record(format!("outcome={outcome:?}"));

        assert_eq!(
            outcome.handoff,
            ProviderNativeImageLaunchHandoff::RemoteRestAccessPoint {
                target_rest_url: "http://127.0.0.1:49152".to_string(),
                target_workspace_identity: IMAGE_WORKSPACE_IDENTITY.to_string(),
            },
            "{}",
            log.context()
        );
        assert_eq!(
            outcome.delta_apply_rest_url.as_deref(),
            Some("http://127.0.0.1:49152"),
            "{}",
            log.context()
        );

        let calls = runtime.calls();
        assert_eq!(calls.len(), 1, "{}", log.context());
        assert_eq!(
            calls[0].config.image.as_deref(),
            Some("registry.example.test/app:sp"),
            "{}",
            log.context()
        );
        assert_eq!(
            calls[0].source_workspace_path,
            PathBuf::from("/host/source"),
            "{}",
            log.context()
        );
        assert_eq!(
            calls[0].workspace_mount_mode,
            WorkspaceMountMode::ImageWorkspace,
            "{}",
            log.context()
        );
        assert_eq!(
            calls[0].bootstrap_config.access_point_port,
            BootstrapConfig::default().access_point_port,
            "{}",
            log.context()
        );
        assert_eq!(
            calls[0].container_name,
            deterministic_container_name_for_launch_id("session-devcontainer-oci"),
            "{}",
            log.context()
        );
        assert!(
            calls[0].container_name.starts_with(IMAGE_LAUNCH_CONTAINER_NAME_PREFIX),
            "{}",
            log.context()
        );
        assert!(
            !calls[0].container_name.contains("session-devcontainer-oci"),
            "container name must not expose raw session text. name={}; {}",
            calls[0].container_name,
            log.context()
        );

        let infos = launcher.retained_launch_registry().launch_infos().await;
        assert_eq!(infos.len(), 1, "{}", log.context());
        assert_eq!(
            infos[0].launch_id,
            "session-devcontainer-oci",
            "{}",
            log.context()
        );
        assert_eq!(
            infos[0].session_id.as_deref(),
            Some("session-devcontainer-oci"),
            "{}",
            log.context()
        );
        assert_eq!(
            infos[0].container_name,
            deterministic_container_name_for_launch_id("session-devcontainer-oci"),
            "{}",
            log.context()
        );
        assert_eq!(
            infos[0].image_reference,
            "registry.example.test/app:sp",
            "{}",
            log.context()
        );
        assert_eq!(
            infos[0].target_rest_url,
            "http://127.0.0.1:49152",
            "{}",
            log.context()
        );
        assert_eq!(
            infos[0].target_workspace_identity,
            IMAGE_WORKSPACE_IDENTITY,
            "{}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn custom_bootstrap_access_point_port_reaches_launch_spec() {
        let mut log = TestLog::create("custom_bootstrap_access_point_port_reaches_launch_spec");
        let runtime = Arc::new(FakeDevcontainerOciLaunchRuntime::new(49280));
        let registry = Arc::new(DevcontainerImageLaunchRegistry::new());
        let bootstrap_config = BootstrapConfig {
            access_point_port: 49280,
            ..BootstrapConfig::default()
        };
        let launcher =
            DevcontainerOciImageLauncher::with_runtime_for_testing(runtime.clone(), registry)
                .with_bootstrap_config(bootstrap_config);

        let outcome = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Devcontainer,
                StartingPointArtifactKind::OciImage,
                "docker",
                "registry.example.test/app:custom-port",
            ))
            .await
            .expect("launch with custom bootstrap port should succeed");
        log.record(format!("outcome={outcome:?}"));

        let calls = runtime.calls();
        assert_eq!(calls.len(), 1, "{}", log.context());
        assert_eq!(
            calls[0].bootstrap_config.access_point_port,
            49280,
            "custom bootstrap port must be carried into the runtime launch spec. {}",
            log.context()
        );
        assert_eq!(
            outcome.delta_apply_rest_url.as_deref(),
            Some("http://127.0.0.1:49280"),
            "{}",
            log.context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn real_runtime_manager_options_use_custom_bootstrap_access_point_port() {
        let mut log =
            TestLog::create("real_runtime_manager_options_use_custom_bootstrap_access_point_port");
        let spec = DevcontainerOciLaunchSpec {
            config: devcontainer_config_for_image("registry.example.test/app:manager-port"),
            source_workspace_path: PathBuf::from("/host/source"),
            workspace_mount_mode: WorkspaceMountMode::ImageWorkspace,
            bootstrap_config: BootstrapConfig {
                access_point_port: 49281,
                ..BootstrapConfig::default()
            },
            container_name: "ah-devcontainer-sp-test-manager-port".to_string(),
        };
        let options = manager_launch_options_for_spec(&spec);
        log.record(format!("manager_options={options:?}"));

        assert_eq!(
            options.access_point_port,
            49281,
            "the real runtime manager path must publish the same port \
             passed to bootstrap_access_point. {}",
            log.context()
        );
        assert_eq!(
            options.workspace_mount_mode,
            WorkspaceMountMode::ImageWorkspace,
            "{}",
            log.context()
        );
        assert_eq!(
            options.container_name,
            "ah-devcontainer-sp-test-manager-port",
            "{}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn routed_launcher_preserves_devcontainer_oci_remote_rest_handoff() {
        let mut log =
            TestLog::create("routed_launcher_preserves_devcontainer_oci_remote_rest_handoff");
        let runtime = Arc::new(FakeDevcontainerOciLaunchRuntime::new(49157));
        let registry = Arc::new(DevcontainerImageLaunchRegistry::new());
        let devcontainer_launcher = Arc::new(
            DevcontainerOciImageLauncher::with_runtime_for_testing(runtime.clone(), registry),
        );
        let router = RoutedProviderNativeImageLauncher::devcontainer_oci(devcontainer_launcher);
        let request = launch_request(
            RuntimeType::Devcontainer,
            StartingPointArtifactKind::OciImage,
            "docker",
            "registry.example.test/app:sp",
        );

        let outcome = router
            .launch_image_starting_point(request)
            .await
            .expect("routed launch should succeed");
        log.record(format!("outcome={outcome:?}"));

        assert_eq!(
            outcome.handoff,
            ProviderNativeImageLaunchHandoff::RemoteRestAccessPoint {
                target_rest_url: "http://127.0.0.1:49157".to_string(),
                target_workspace_identity: IMAGE_WORKSPACE_IDENTITY.to_string(),
            },
            "{}",
            log.context()
        );
        assert_eq!(
            outcome.delta_apply_rest_url.as_deref(),
            Some("http://127.0.0.1:49157"),
            "{}",
            log.context()
        );
        let calls = runtime.calls();
        assert_eq!(calls.len(), 1, "{}", log.context());
        assert_eq!(
            calls[0].workspace_mount_mode,
            WorkspaceMountMode::ImageWorkspace,
            "{}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn launch_spec_carries_stable_deterministic_container_name() {
        let mut log = TestLog::create("launch_spec_carries_stable_deterministic_container_name");
        let runtime = Arc::new(FakeDevcontainerOciLaunchRuntime::new(49154));
        let registry = Arc::new(DevcontainerImageLaunchRegistry::new());
        let launcher =
            DevcontainerOciImageLauncher::with_runtime_for_testing(runtime.clone(), registry);
        let mut request = launch_request(
            RuntimeType::Devcontainer,
            StartingPointArtifactKind::OciImage,
            "oci",
            "registry.example.test/app:stable",
        );
        let unsafe_launch_id = "session with spaces/and/slashes";
        request.session_id = Some(unsafe_launch_id.to_string());
        log.record(format!("launch_id={unsafe_launch_id:?}"));

        launcher
            .launch_image_starting_point(request.clone())
            .await
            .expect("first launch should succeed");
        launcher
            .launch_image_starting_point(request)
            .await
            .expect("second launch should succeed");
        let mut different_request = launch_request(
            RuntimeType::Devcontainer,
            StartingPointArtifactKind::OciImage,
            "oci",
            "registry.example.test/app:stable",
        );
        different_request.session_id = Some("different-launch-id".to_string());
        launcher
            .launch_image_starting_point(different_request)
            .await
            .expect("different launch id should succeed");

        let calls = runtime.calls();
        assert_eq!(calls.len(), 3, "{}", log.context());
        let expected_name = deterministic_container_name_for_launch_id(unsafe_launch_id);
        assert_eq!(calls[0].container_name, expected_name, "{}", log.context());
        assert_eq!(
            calls[1].container_name,
            calls[0].container_name,
            "same launch id must produce a stable container name. {}",
            log.context()
        );
        assert_ne!(
            calls[2].container_name,
            calls[0].container_name,
            "different launch ids must produce different container names. {}",
            log.context()
        );
        assert!(
            calls[0].container_name.starts_with(IMAGE_LAUNCH_CONTAINER_NAME_PREFIX),
            "{}",
            log.context()
        );
        assert!(
            !calls[0].container_name.contains(' ')
                && !calls[0].container_name.contains('/')
                && !calls[0].container_name.contains("session"),
            "deterministic runtime name must not expose unsafe raw launch text. name={}; {}",
            calls[0].container_name,
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_removes_retained_launch_and_drops_handle_idempotently() {
        let mut log =
            TestLog::create("cleanup_removes_retained_launch_and_drops_handle_idempotently");
        let runtime = Arc::new(FakeDevcontainerOciLaunchRuntime::new(49153));
        let registry = Arc::new(DevcontainerImageLaunchRegistry::new());
        let launcher =
            DevcontainerOciImageLauncher::with_runtime_for_testing(runtime.clone(), registry);

        launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Devcontainer,
                StartingPointArtifactKind::OciImage,
                "oci",
                "registry.example.test/app:cleanup",
            ))
            .await
            .expect("launch should be retained before cleanup");
        assert!(
            launcher
                .retained_launch_registry()
                .contains_launch("session-devcontainer-oci")
                .await,
            "{}",
            log.context()
        );
        assert_eq!(runtime.retained_handle_drop_count(), 0, "{}", log.context());

        let removed = launcher
            .cleanup_image_launch("session-devcontainer-oci")
            .await
            .expect("cleanup should succeed");
        log.record(format!("first_cleanup_removed={removed}"));

        assert!(removed, "{}", log.context());
        assert!(
            runtime.cleanup_calls().is_empty(),
            "retained registry cleanup should not call provider fallback. {}",
            log.context()
        );
        assert!(
            !launcher
                .retained_launch_registry()
                .contains_launch("session-devcontainer-oci")
                .await,
            "{}",
            log.context()
        );
        assert_eq!(runtime.retained_handle_drop_count(), 1, "{}", log.context());

        let removed_again = launcher
            .cleanup_image_launch("session-devcontainer-oci")
            .await
            .expect("repeated cleanup should be idempotent");
        let removed_unknown = launcher
            .cleanup_image_launch("unknown-session")
            .await
            .expect("unknown cleanup should be idempotent");
        let removed_empty = launcher
            .cleanup_image_launch(" ")
            .await
            .expect("empty cleanup should be idempotent");
        log.record(format!(
            "removed_again={removed_again} removed_unknown={removed_unknown} removed_empty={removed_empty}"
        ));

        assert!(!removed_again, "{}", log.context());
        assert!(!removed_unknown, "{}", log.context());
        assert!(!removed_empty, "{}", log.context());
        assert_eq!(
            runtime.cleanup_calls(),
            vec![
                deterministic_container_name_for_launch_id("session-devcontainer-oci"),
                deterministic_container_name_for_launch_id("unknown-session"),
            ],
            "{}",
            log.context()
        );
        assert_eq!(runtime.retained_handle_drop_count(), 1, "{}", log.context());
        assert_eq!(
            launcher.retained_launch_count().await,
            0,
            "{}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_after_registry_miss_uses_deterministic_container_name_idempotently() {
        let mut log =
            TestLog::create("cleanup_after_registry_miss_uses_deterministic_container_name");
        let runtime = Arc::new(FakeDevcontainerOciLaunchRuntime::new(49155));
        let launcher = DevcontainerOciImageLauncher::with_runtime_for_testing(
            runtime.clone(),
            Arc::new(DevcontainerImageLaunchRegistry::new()),
        );
        let launch_id = "session-devcontainer-oci";
        let expected_container_name = deterministic_container_name_for_launch_id(launch_id);
        runtime.mark_container_exists_for_cleanup(&expected_container_name);
        log.record(format!(
            "launch_id={launch_id} expected_container_name={expected_container_name}"
        ));

        let removed_empty = launcher
            .cleanup_image_launch("")
            .await
            .expect("empty cleanup should succeed without fallback");
        let removed = launcher
            .cleanup_image_launch(launch_id)
            .await
            .expect("fallback cleanup should succeed");
        let removed_again = launcher
            .cleanup_image_launch(launch_id)
            .await
            .expect("repeated fallback cleanup should remain idempotent");

        assert!(!removed_empty, "{}", log.context());
        assert!(removed, "{}", log.context());
        assert!(!removed_again, "{}", log.context());
        assert_eq!(
            runtime.cleanup_calls(),
            vec![
                expected_container_name.clone(),
                expected_container_name.clone(),
            ],
            "{}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_after_registry_miss_surfaces_runtime_errors() {
        let mut log = TestLog::create("cleanup_after_registry_miss_surfaces_runtime_errors");
        let runtime = Arc::new(FakeDevcontainerOciLaunchRuntime::new(49156));
        runtime.fail_cleanup_with("Docker/Podman probe failed");
        let launcher = DevcontainerOciImageLauncher::with_runtime_for_testing(
            runtime.clone(),
            Arc::new(DevcontainerImageLaunchRegistry::new()),
        );
        let launch_id = "session-devcontainer-oci";
        let expected_container_name = deterministic_container_name_for_launch_id(launch_id);

        let error = launcher
            .cleanup_image_launch(launch_id)
            .await
            .expect_err("fallback runtime cleanup errors must propagate");
        log.record(format!("error={error:#}"));

        assert!(
            format!("{error:#}")
                .contains("failed to clean up devcontainer OCI starting-point launch container"),
            "{}",
            log.context()
        );
        assert!(
            format!("{error:#}").contains("Docker/Podman probe failed"),
            "{}",
            log.context()
        );
        assert_eq!(
            runtime.cleanup_calls(),
            vec![expected_container_name],
            "{}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rejects_non_devcontainer_runtime_before_runtime_launch() {
        let mut log = TestLog::create("rejects_non_devcontainer_runtime_before_runtime_launch");
        let runtime = Arc::new(FakeDevcontainerOciLaunchRuntime::new(49152));
        let launcher = DevcontainerOciImageLauncher::with_runtime_for_testing(
            runtime.clone(),
            Arc::new(DevcontainerImageLaunchRegistry::new()),
        );

        let error = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Local,
                StartingPointArtifactKind::OciImage,
                "oci",
                "repo/app:tag",
            ))
            .await
            .expect_err("local runtime must be rejected");
        log.record(format!("error={error:#}"));

        assert!(
            error.to_string().contains("runtime_type=devcontainer"),
            "{}",
            log.context()
        );
        assert!(runtime.calls().is_empty(), "{}", log.context());
        assert_eq!(
            launcher.retained_launch_count().await,
            0,
            "{}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rejects_non_oci_artifact_before_runtime_launch() {
        let mut log = TestLog::create("rejects_non_oci_artifact_before_runtime_launch");
        let runtime = Arc::new(FakeDevcontainerOciLaunchRuntime::new(49152));
        let launcher = DevcontainerOciImageLauncher::with_runtime_for_testing(
            runtime.clone(),
            Arc::new(DevcontainerImageLaunchRegistry::new()),
        );

        let error = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Devcontainer,
                StartingPointArtifactKind::CloudVmImage,
                "oci",
                "repo/app:tag",
            ))
            .await
            .expect_err("cloud VM artifact must be rejected");
        log.record(format!("error={error:#}"));

        assert!(
            error.to_string().contains("artifact_kind=oci-image"),
            "{}",
            log.context()
        );
        assert!(runtime.calls().is_empty(), "{}", log.context());
        assert_eq!(
            launcher.retained_launch_count().await,
            0,
            "{}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rejects_empty_provider_ref_fields_and_unsupported_provider() {
        let mut log = TestLog::create("rejects_empty_provider_ref_fields_and_unsupported_provider");
        let runtime = Arc::new(FakeDevcontainerOciLaunchRuntime::new(49152));
        let launcher = DevcontainerOciImageLauncher::with_runtime_for_testing(
            runtime.clone(),
            Arc::new(DevcontainerImageLaunchRegistry::new()),
        );

        let empty_reference_error = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Devcontainer,
                StartingPointArtifactKind::OciImage,
                "docker",
                " ",
            ))
            .await
            .expect_err("empty image reference must be rejected");
        log.record(format!("empty_reference_error={empty_reference_error:#}"));
        assert!(
            empty_reference_error.to_string().contains("non-empty OCI image reference"),
            "{}",
            log.context()
        );

        let empty_provider_error = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Devcontainer,
                StartingPointArtifactKind::OciImage,
                " ",
                "repo/app:tag",
            ))
            .await
            .expect_err("empty provider must be rejected");
        log.record(format!("empty_provider_error={empty_provider_error:#}"));
        assert!(
            empty_provider_error.to_string().contains("non-empty provider"),
            "{}",
            log.context()
        );

        let unsupported_provider_error = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Devcontainer,
                StartingPointArtifactKind::OciImage,
                "aws-ec2",
                "ami-123",
            ))
            .await
            .expect_err("unsupported provider must be rejected");
        log.record(format!(
            "unsupported_provider_error={unsupported_provider_error:#}"
        ));
        assert!(
            unsupported_provider_error
                .to_string()
                .contains("unsupported OCI image provider"),
            "{}",
            log.context()
        );

        assert!(runtime.calls().is_empty(), "{}", log.context());
        assert_eq!(
            launcher.retained_launch_count().await,
            0,
            "{}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn does_not_retain_launch_when_runtime_launch_fails() {
        let mut log = TestLog::create("does_not_retain_launch_when_runtime_launch_fails");
        let runtime = Arc::new(FakeDevcontainerOciLaunchRuntime::new(49152));
        runtime.fail_with("runtime unavailable");
        let launcher = DevcontainerOciImageLauncher::with_runtime_for_testing(
            runtime.clone(),
            Arc::new(DevcontainerImageLaunchRegistry::new()),
        );

        let error = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Devcontainer,
                StartingPointArtifactKind::OciImage,
                "podman",
                "repo/app:tag",
            ))
            .await
            .expect_err("runtime failure should propagate");
        log.record(format!("error={error:#}"));

        assert!(
            format!("{error:#}").contains("runtime unavailable"),
            "{}",
            log.context()
        );
        assert_eq!(runtime.calls().len(), 1, "{}", log.context());
        assert_eq!(
            launcher.retained_launch_count().await,
            0,
            "{}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn does_not_retain_launch_when_bootstrap_reports_failure() {
        let mut log = TestLog::create("does_not_retain_launch_when_bootstrap_reports_failure");
        let runtime = Arc::new(FakeDevcontainerOciLaunchRuntime::new(49152));
        runtime.set_bootstrap_success(false);
        let launcher = DevcontainerOciImageLauncher::with_runtime_for_testing(
            runtime.clone(),
            Arc::new(DevcontainerImageLaunchRegistry::new()),
        );

        let error = launcher
            .launch_image_starting_point(launch_request(
                RuntimeType::Devcontainer,
                StartingPointArtifactKind::OciImage,
                "podman",
                "repo/app:tag",
            ))
            .await
            .expect_err("bootstrap failure should fail closed");
        log.record(format!("error={error:#}"));

        assert!(
            error.to_string().contains("bootstrap reported failure"),
            "{}",
            log.context()
        );
        assert_eq!(runtime.calls().len(), 1, "{}", log.context());
        assert_eq!(
            launcher.retained_launch_count().await,
            0,
            "{}",
            log.context()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn accepts_supported_oci_provider_names_case_insensitively() {
        let mut log = TestLog::create("accepts_supported_oci_provider_names_case_insensitively");
        for provider in ["docker", "podman", "oci", "devcontainer", "Docker"] {
            let request = launch_request(
                RuntimeType::Devcontainer,
                StartingPointArtifactKind::OciImage,
                provider,
                "repo/app:tag",
            );
            log.record(format!("validating provider={provider}"));
            assert_eq!(
                validate_launch_request(&request).expect("provider should be accepted"),
                "repo/app:tag",
                "{}",
                log.context()
            );
        }
    }
}
