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
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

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
    /// The session already ran, in a cloud VM launched from the image: the
    /// cloud launcher booted the instance with its bootstrap payload, the
    /// guest enrolled, and the agent ran there as a child VM session
    /// (`POST /api/v1/vm-sessions/launch`, which records the child with this
    /// session as its parent). The session hands its outcome off to that
    /// child instead of running an agent itself
    /// (`specs/Cloud-VM-Adapters.md` § "Cloud VM image starting points").
    DelegatedVmSession {
        /// The child session that ran the agent in the guest.
        child_session_id: String,
        /// The executor id the guest enrolled as.
        executor_id: String,
        /// The child launch's status: `agent_exited`, `ready`, `timeout` or
        /// `error`.
        status: String,
        /// The agent's exit code, when it ran.
        exit_code: Option<i32>,
        /// The child launch's detail; empty when it succeeded.
        detail: String,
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

    /// The outcome of a session that ran as a child VM session
    /// ([`ProviderNativeImageLaunchHandoff::DelegatedVmSession`]).
    pub fn delegated_vm_session(
        child_session_id: impl Into<String>,
        executor_id: impl Into<String>,
        status: impl Into<String>,
        exit_code: Option<i32>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            handoff: ProviderNativeImageLaunchHandoff::DelegatedVmSession {
                child_session_id: child_session_id.into(),
                executor_id: executor_id.into(),
                status: status.into(),
                exit_code,
                detail: detail.into(),
            },
            delta_apply_rest_url: None,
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

    /// Whether a launch of an artifact of this shape (the request's
    /// `runtime_type`, `artifact_kind` and `provider_ref.provider`) may return
    /// [`ProviderNativeImageLaunchHandoff::DelegatedVmSession`], that is, run
    /// the session's agent itself in a cloud VM before the executor sees the
    /// outcome.
    ///
    /// The executor asks before it launches (Department SaaS Connectors M7f
    /// S2): a remote REST access point receives the task's Extension
    /// selection (`dispatch_remote_rest_task`) and its server shields the
    /// connectors' data in the session's LLM proxy, but a delegated VM's
    /// guest is delivered no selection, so a task whose connectors declare
    /// `shield_patterns` is refused on a launch that may delegate.
    ///
    /// The default is `true`, so a launcher that does not say fails closed.
    /// A launcher returns `false` only when no launch it makes for that shape
    /// can return a delegated VM session (it returns a local workspace or a
    /// remote REST access point).
    fn may_run_in_delegated_vm(
        &self,
        _runtime_type: &RuntimeType,
        _artifact_kind: StartingPointArtifactKind,
        _provider: &str,
    ) -> bool {
        true
    }
}

/// Cloud VM orchestrator identifiers accepted by the provider-native cloud image route.
pub const CLOUD_VM_IMAGE_PROVIDER_IDS: [&str; 11] = [
    "aws-ec2",
    "gcp-compute",
    "azure-vm",
    "oci-compute",
    "hetzner-cloud",
    "digitalocean",
    "ovh-cloud",
    "openstack",
    "kube-pod",
    "kubevirt",
    "nomad-job",
];

/// Explicit route to a concrete provider-native image launcher.
///
/// Routes are intentionally keyed by provider-neutral artifact metadata before
/// concrete launchers see a request. This keeps unsupported runtime/artifact
/// combinations from falling into whichever launcher happens to be installed
/// first.
pub struct ProviderNativeImageLauncherRoute {
    name: String,
    runtime_type: RuntimeType,
    artifact_kind: StartingPointArtifactKind,
    provider_allowlist: Option<Vec<String>>,
    launcher: Arc<dyn ProviderNativeImageLauncher>,
}

impl ProviderNativeImageLauncherRoute {
    pub fn new(
        name: impl Into<String>,
        runtime_type: RuntimeType,
        artifact_kind: StartingPointArtifactKind,
        launcher: Arc<dyn ProviderNativeImageLauncher>,
    ) -> Self {
        Self {
            name: name.into(),
            runtime_type,
            artifact_kind,
            provider_allowlist: None,
            launcher,
        }
    }

    pub fn devcontainer_oci(launcher: Arc<dyn ProviderNativeImageLauncher>) -> Self {
        Self::new(
            "devcontainer/oci",
            RuntimeType::Devcontainer,
            StartingPointArtifactKind::OciImage,
            launcher,
        )
        .with_provider_allowlist(["docker", "podman", "oci", "devcontainer"])
    }

    pub fn local_vm_qemu(launcher: Arc<dyn ProviderNativeImageLauncher>) -> Self {
        Self::new(
            "local-vm/qemu",
            RuntimeType::Local,
            StartingPointArtifactKind::LocalVmImage,
            launcher,
        )
        .with_provider_allowlist(["qemu", "qemu-linux", "qemu-kvm", "qemu-default"])
    }

    pub fn cloud_vm_image(launcher: Arc<dyn ProviderNativeImageLauncher>) -> Self {
        Self::new(
            "cloud-vm/image",
            RuntimeType::Local,
            StartingPointArtifactKind::CloudVmImage,
            launcher,
        )
        .with_provider_allowlist(CLOUD_VM_IMAGE_PROVIDER_IDS)
    }

    pub fn with_provider_allowlist<I, S>(mut self, providers: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut normalized = providers
            .into_iter()
            .map(|provider| normalize_provider(provider.as_ref()))
            .filter(|provider| !provider.is_empty())
            .collect::<Vec<_>>();
        normalized.sort_unstable();
        normalized.dedup();
        self.provider_allowlist = Some(normalized);
        self
    }

    fn matches(&self, request: &ProviderNativeImageLaunchRequest) -> bool {
        self.matches_shape(
            &request.runtime_type,
            request.artifact_kind,
            &request.provider_ref.provider,
        )
    }

    /// [`Self::matches`] over the fields of a request it reads.
    fn matches_shape(
        &self,
        runtime_type: &RuntimeType,
        artifact_kind: StartingPointArtifactKind,
        provider: &str,
    ) -> bool {
        if &self.runtime_type != runtime_type || self.artifact_kind != artifact_kind {
            return false;
        }

        match &self.provider_allowlist {
            Some(providers) => {
                let provider = normalize_provider(provider);
                providers.iter().any(|candidate| candidate == &provider)
            }
            None => true,
        }
    }
}

/// Composite provider-native launcher that routes by explicit artifact shape.
pub struct RoutedProviderNativeImageLauncher {
    routes: Vec<ProviderNativeImageLauncherRoute>,
    session_routes: Arc<RwLock<HashMap<String, usize>>>,
}

impl RoutedProviderNativeImageLauncher {
    pub fn new(routes: Vec<ProviderNativeImageLauncherRoute>) -> Self {
        Self {
            routes,
            session_routes: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn devcontainer_oci(launcher: Arc<dyn ProviderNativeImageLauncher>) -> Self {
        Self::new(vec![ProviderNativeImageLauncherRoute::devcontainer_oci(
            launcher,
        )])
    }

    pub fn devcontainer_oci_and_local_vm_qemu(
        devcontainer_launcher: Arc<dyn ProviderNativeImageLauncher>,
        local_vm_launcher: Arc<dyn ProviderNativeImageLauncher>,
    ) -> Self {
        Self::new(vec![
            ProviderNativeImageLauncherRoute::devcontainer_oci(devcontainer_launcher),
            ProviderNativeImageLauncherRoute::local_vm_qemu(local_vm_launcher),
        ])
    }

    pub fn devcontainer_oci_local_vm_qemu_and_cloud_vm_image(
        devcontainer_launcher: Arc<dyn ProviderNativeImageLauncher>,
        local_vm_launcher: Arc<dyn ProviderNativeImageLauncher>,
        cloud_vm_launcher: Arc<dyn ProviderNativeImageLauncher>,
    ) -> Self {
        Self::new(vec![
            ProviderNativeImageLauncherRoute::devcontainer_oci(devcontainer_launcher),
            ProviderNativeImageLauncherRoute::local_vm_qemu(local_vm_launcher),
            ProviderNativeImageLauncherRoute::cloud_vm_image(cloud_vm_launcher),
        ])
    }

    fn find_route(
        &self,
        request: &ProviderNativeImageLaunchRequest,
    ) -> Option<(usize, &ProviderNativeImageLauncherRoute)> {
        self.routes.iter().enumerate().find(|(_, route)| route.matches(request))
    }

    fn no_route_error(request: &ProviderNativeImageLaunchRequest) -> anyhow::Error {
        anyhow::anyhow!(
            "no provider-native image launcher route registered for runtime {:?}, \
             artifact_kind={}, provider `{}`, provider_ref `{}`",
            request.runtime_type,
            request.artifact_kind.as_str(),
            request.provider_ref.provider,
            request.provider_ref.reference
        )
    }
}

#[async_trait]
impl ProviderNativeImageLauncher for RoutedProviderNativeImageLauncher {
    async fn launch_image_starting_point(
        &self,
        request: ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome> {
        let session_id = request
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|session_id| !session_id.is_empty())
            .map(ToOwned::to_owned);
        let Some((route_index, route)) = self.find_route(&request) else {
            return Err(Self::no_route_error(&request));
        };
        let route_name = route.name.clone();
        let launcher = Arc::clone(&route.launcher);

        let outcome = launcher.launch_image_starting_point(request).await.with_context(|| {
            format!("launch provider-native image starting point via route `{route_name}`")
        })?;
        if let Some(session_id) = session_id {
            self.session_routes.write().await.insert(session_id, route_index);
        }
        Ok(outcome)
    }

    /// The answer of the launcher the shape is routed to. A shape no route
    /// serves is answered `true` (fail closed), although its launch fails
    /// before anything runs.
    fn may_run_in_delegated_vm(
        &self,
        runtime_type: &RuntimeType,
        artifact_kind: StartingPointArtifactKind,
        provider: &str,
    ) -> bool {
        self.routes
            .iter()
            .find(|route| route.matches_shape(runtime_type, artifact_kind, provider))
            .is_none_or(|route| {
                route.launcher.may_run_in_delegated_vm(runtime_type, artifact_kind, provider)
            })
    }

    async fn cleanup_image_launch(&self, session_id: &str) -> Result<bool> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Ok(false);
        }

        // Drop the lookup guard before awaiting provider cleanup or acquiring
        // the write lock below. An if-let scrutinee retains its temporary read
        // guard throughout the success branch and would deadlock on removal.
        let route_index = self.session_routes.read().await.get(session_id).copied();
        if let Some(route_index) = route_index {
            let route = &self.routes[route_index];
            let removed = route
                .launcher
                .cleanup_image_launch(session_id)
                .await
                .with_context(|| {
                    format!(
                        "cleanup provider-native image launch for session `{session_id}` via route `{}`",
                        route.name
                    )
                })?;
            if removed {
                self.session_routes.write().await.remove(session_id);
            }
            return Ok(removed);
        }

        let mut first_error = None;
        for route in &self.routes {
            match route.launcher.cleanup_image_launch(session_id).await {
                Ok(true) => return Ok(true),
                Ok(false) => {}
                Err(error) => {
                    let error = error.context(format!(
                        "cleanup provider-native image launch for session `{session_id}` via route `{}`",
                        route.name
                    ));
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }

        if let Some(error) = first_error {
            bail!(error);
        }
        Ok(false)
    }
}

fn normalize_provider(provider: &str) -> String {
    provider.trim().to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::WorkingCopyMode;
    use ah_domain_types::starting_point::ProviderNativeArtifactRef;
    use ah_local_db::TenantContext;
    use std::collections::{BTreeMap, VecDeque};
    use std::io::Write as _;
    use std::path::Path;
    use std::sync::Mutex;

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn create(test_name: &str) -> Self {
            let log_dir = PathBuf::from("target")
                .join("test-logs")
                .join("ah-rest-server")
                .join("starting-point-image-launcher");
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

    struct FakeImageLauncher {
        launch_requests: Mutex<Vec<ProviderNativeImageLaunchRequest>>,
        cleanup_calls: Mutex<Vec<String>>,
        cleanup_results: Mutex<VecDeque<bool>>,
        outcome: ProviderNativeImageLaunchOutcome,
    }

    impl FakeImageLauncher {
        fn new(outcome: ProviderNativeImageLaunchOutcome) -> Self {
            Self {
                launch_requests: Mutex::new(Vec::new()),
                cleanup_calls: Mutex::new(Vec::new()),
                cleanup_results: Mutex::new(VecDeque::new()),
                outcome,
            }
        }

        fn launch_request_count(&self) -> usize {
            self.launch_requests.lock().expect("launch requests mutex").len()
        }

        fn cleanup_calls(&self) -> Vec<String> {
            self.cleanup_calls.lock().expect("cleanup calls mutex").clone()
        }
    }

    #[async_trait]
    impl ProviderNativeImageLauncher for FakeImageLauncher {
        async fn launch_image_starting_point(
            &self,
            request: ProviderNativeImageLaunchRequest,
        ) -> Result<ProviderNativeImageLaunchOutcome> {
            self.launch_requests.lock().expect("launch requests mutex").push(request);
            Ok(self.outcome.clone())
        }

        async fn cleanup_image_launch(&self, session_id: &str) -> Result<bool> {
            self.cleanup_calls
                .lock()
                .expect("cleanup calls mutex")
                .push(session_id.to_string());
            Ok(self
                .cleanup_results
                .lock()
                .expect("cleanup results mutex")
                .pop_front()
                .unwrap_or(false))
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
        session_id: &str,
        runtime_type: RuntimeType,
        artifact_kind: StartingPointArtifactKind,
        provider: &str,
        reference: &str,
    ) -> ProviderNativeImageLaunchRequest {
        ProviderNativeImageLaunchRequest {
            session_id: Some(session_id.to_string()),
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

    fn fake_route(
        name: &str,
        runtime_type: RuntimeType,
        artifact_kind: StartingPointArtifactKind,
        providers: impl IntoIterator<Item = &'static str>,
        launcher: Arc<dyn ProviderNativeImageLauncher>,
    ) -> ProviderNativeImageLauncherRoute {
        ProviderNativeImageLauncherRoute::new(name, runtime_type, artifact_kind, launcher)
            .with_provider_allowlist(providers)
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn local_vm_and_cloud_vm_artifacts_fail_before_devcontainer_launcher() {
        let mut log =
            TestLog::create("local_vm_and_cloud_vm_artifacts_fail_before_devcontainer_launcher");
        let devcontainer = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::remote_rest_access_point(
                "http://127.0.0.1:49152",
                "/workspace",
            ),
        ));
        let router = RoutedProviderNativeImageLauncher::devcontainer_oci(devcontainer.clone());

        let local_vm_error = router
            .launch_image_starting_point(launch_request(
                "session-local-vm",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                "qemu",
                "local.qcow2",
            ))
            .await
            .expect_err("local VM image must fail before devcontainer launcher");
        log.record(format!("local_vm_error={local_vm_error:#}"));
        let cloud_vm_error = router
            .launch_image_starting_point(launch_request(
                "session-cloud-vm",
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                "aws-ec2",
                "ami-1234567890abcdef0",
            ))
            .await
            .expect_err("cloud VM image must fail before devcontainer launcher");
        log.record(format!("cloud_vm_error={cloud_vm_error:#}"));

        let local_vm_message = local_vm_error.to_string();
        assert!(
            local_vm_message.contains("no provider-native image launcher route registered"),
            "{}",
            log.context()
        );
        assert!(local_vm_message.contains("Local"), "{}", log.context());
        assert!(
            local_vm_message.contains("local-vm-image"),
            "{}",
            log.context()
        );
        assert!(local_vm_message.contains("qemu"), "{}", log.context());
        assert!(
            local_vm_message.contains("local.qcow2"),
            "{}",
            log.context()
        );
        let cloud_vm_message = cloud_vm_error.to_string();
        assert!(
            cloud_vm_message.contains("no provider-native image launcher route registered"),
            "{}",
            log.context()
        );
        assert!(
            cloud_vm_message.contains("cloud-vm-image"),
            "{}",
            log.context()
        );
        assert!(cloud_vm_message.contains("aws-ec2"), "{}", log.context());
        assert!(
            cloud_vm_message.contains("ami-1234567890abcdef0"),
            "{}",
            log.context()
        );
        assert_eq!(devcontainer.launch_request_count(), 0, "{}", log.context());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn local_vm_route_selects_local_launcher_without_devcontainer_fallback() {
        let mut log =
            TestLog::create("local_vm_route_selects_local_launcher_without_devcontainer_fallback");
        let devcontainer = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::remote_rest_access_point(
                "http://127.0.0.1:49152",
                "/workspace",
            ),
        ));
        let local_vm = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::remote_rest_access_point(
                "http://127.0.0.1:49160",
                "/workspace",
            ),
        ));
        let router = RoutedProviderNativeImageLauncher::devcontainer_oci_and_local_vm_qemu(
            devcontainer.clone(),
            local_vm.clone(),
        );

        let outcome = router
            .launch_image_starting_point(launch_request(
                "session-local-vm",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                "qemu-kvm",
                "local.qcow2",
            ))
            .await
            .expect("local VM image should route to the local VM launcher");
        log.record(format!("local_vm_outcome={outcome:?}"));

        assert_eq!(
            outcome.handoff,
            ProviderNativeImageLaunchHandoff::RemoteRestAccessPoint {
                target_rest_url: "http://127.0.0.1:49160".to_string(),
                target_workspace_identity: "/workspace".to_string(),
            },
            "{}",
            log.context()
        );
        assert_eq!(local_vm.launch_request_count(), 1, "{}", log.context());
        assert_eq!(devcontainer.launch_request_count(), 0, "{}", log.context());

        let cloud_error = router
            .launch_image_starting_point(launch_request(
                "session-cloud-vm",
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                "aws-ec2",
                "ami-1234567890abcdef0",
            ))
            .await
            .expect_err("cloud VM image must not route to local VM or devcontainer launchers");
        log.record(format!("cloud_error={cloud_error:#}"));
        assert!(
            cloud_error
                .to_string()
                .contains("no provider-native image launcher route registered"),
            "{}",
            log.context()
        );
        assert_eq!(
            local_vm.launch_request_count(),
            1,
            "cloud artifact must not call local VM launcher. {}",
            log.context()
        );
        assert_eq!(
            devcontainer.launch_request_count(),
            0,
            "cloud artifact must not call devcontainer launcher. {}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cloud_vm_route_selects_cloud_launcher_without_devcontainer_or_local_fallback() {
        let mut log = TestLog::create(
            "cloud_vm_route_selects_cloud_launcher_without_devcontainer_or_local_fallback",
        );
        let devcontainer = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::remote_rest_access_point(
                "http://127.0.0.1:49152",
                "/workspace",
            ),
        ));
        let local_vm = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::remote_rest_access_point(
                "http://127.0.0.1:49160",
                "/workspace",
            ),
        ));
        let cloud_vm = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::remote_rest_access_point(
                "http://127.0.0.1:49170",
                "/workspace",
            ),
        ));
        let router =
            RoutedProviderNativeImageLauncher::devcontainer_oci_local_vm_qemu_and_cloud_vm_image(
                devcontainer.clone(),
                local_vm.clone(),
                cloud_vm.clone(),
            );

        let outcome = router
            .launch_image_starting_point(launch_request(
                "session-cloud-vm",
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                "aws-ec2",
                "ami-1234567890abcdef0",
            ))
            .await
            .expect("cloud VM image should route to the cloud VM launcher");
        log.record(format!("cloud_vm_outcome={outcome:?}"));

        assert_eq!(
            outcome.handoff,
            ProviderNativeImageLaunchHandoff::RemoteRestAccessPoint {
                target_rest_url: "http://127.0.0.1:49170".to_string(),
                target_workspace_identity: "/workspace".to_string(),
            },
            "{}",
            log.context()
        );
        assert_eq!(cloud_vm.launch_request_count(), 1, "{}", log.context());
        assert_eq!(local_vm.launch_request_count(), 0, "{}", log.context());
        assert_eq!(devcontainer.launch_request_count(), 0, "{}", log.context());

        let unsupported_error = router
            .launch_image_starting_point(launch_request(
                "session-unsupported-cloud-vm",
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                "unsupported-cloud",
                "image-1",
            ))
            .await
            .expect_err("unsupported cloud provider must fail before any launcher is called");
        log.record(format!("unsupported_error={unsupported_error:#}"));
        let unsupported_message = unsupported_error.to_string();
        assert!(
            unsupported_message.contains("no provider-native image launcher route registered"),
            "{}",
            log.context()
        );
        assert!(
            unsupported_message.contains("unsupported-cloud"),
            "{}",
            log.context()
        );
        assert_eq!(
            cloud_vm.launch_request_count(),
            1,
            "unsupported provider must not call cloud launcher. {}",
            log.context()
        );
        assert_eq!(local_vm.launch_request_count(), 0, "{}", log.context());
        assert_eq!(devcontainer.launch_request_count(), 0, "{}", log.context());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_after_successful_cloud_route_invokes_only_owner() {
        let mut log = TestLog::create("cleanup_after_successful_cloud_route_invokes_only_owner");
        let devcontainer = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::local_workspace("/tmp/devcontainer"),
        ));
        devcontainer
            .cleanup_results
            .lock()
            .expect("cleanup results mutex")
            .push_back(true);
        let local_vm = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::local_workspace("/tmp/local-vm"),
        ));
        local_vm.cleanup_results.lock().expect("cleanup results mutex").push_back(true);
        let cloud_vm = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::local_workspace("/tmp/cloud-vm"),
        ));
        cloud_vm.cleanup_results.lock().expect("cleanup results mutex").push_back(false);
        let router = RoutedProviderNativeImageLauncher::new(vec![
            fake_route(
                "devcontainer/oci",
                RuntimeType::Devcontainer,
                StartingPointArtifactKind::OciImage,
                ["oci"],
                devcontainer.clone(),
            ),
            fake_route(
                "local-vm/qemu",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                ["qemu"],
                local_vm.clone(),
            ),
            fake_route(
                "cloud-vm/image",
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                ["aws-ec2"],
                cloud_vm.clone(),
            ),
        ]);

        router
            .launch_image_starting_point(launch_request(
                "session-owned",
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                "aws-ec2",
                "ami-1234567890abcdef0",
            ))
            .await
            .expect("route launch should succeed");
        let cleaned = router
            .cleanup_image_launch("session-owned")
            .await
            .expect("cleanup should not error");
        log.record(format!("cleaned={cleaned}"));

        assert!(!cleaned, "{}", log.context());
        assert_eq!(
            cloud_vm.cleanup_calls(),
            vec!["session-owned".to_string()],
            "{}",
            log.context()
        );
        assert!(devcontainer.cleanup_calls().is_empty(), "{}", log.context());
        assert!(local_vm.cleanup_calls().is_empty(), "{}", log.context());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn successful_owned_cleanup_releases_route_lock() {
        let mut log = TestLog::create("successful_owned_cleanup_releases_route_lock");
        let owner = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::local_workspace("/tmp/cloud-vm"),
        ));
        owner.cleanup_results.lock().expect("cleanup results mutex").push_back(true);
        let router = RoutedProviderNativeImageLauncher::new(vec![fake_route(
            "cloud-vm/image",
            RuntimeType::Local,
            StartingPointArtifactKind::CloudVmImage,
            ["aws-ec2"],
            owner.clone(),
        )]);
        router
            .launch_image_starting_point(launch_request(
                "session-cleanup",
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                "aws-ec2",
                "ami-1234567890abcdef0",
            ))
            .await
            .expect("route launch should succeed");

        // Successful provider cleanup also removes the ownership record. The
        // lookup's read guard must be gone before that write lock is acquired.
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            router.cleanup_image_launch("session-cleanup"),
        )
        .await;
        log.record(format!("cleanup result={result:?}"));
        assert!(result.is_ok(), "cleanup deadlocked: {}", log.context());
        assert!(
            result.unwrap().expect("cleanup should succeed"),
            "{}",
            log.context()
        );
        assert!(
            router.session_routes.read().await.get("session-cleanup").is_none(),
            "successful cleanup must remove route ownership: {}",
            log.context()
        );
        assert_eq!(
            owner.cleanup_calls(),
            vec!["session-cleanup"],
            "{}",
            log.context()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn unknown_cleanup_tries_routes_and_requires_true_removal() {
        let mut log = TestLog::create("unknown_cleanup_tries_routes_and_requires_true_removal");
        let first = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::local_workspace("/tmp/first"),
        ));
        first.cleanup_results.lock().expect("cleanup results mutex").push_back(false);
        let second = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::local_workspace("/tmp/second"),
        ));
        second.cleanup_results.lock().expect("cleanup results mutex").push_back(false);
        let third = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::local_workspace("/tmp/third"),
        ));
        third.cleanup_results.lock().expect("cleanup results mutex").push_back(true);
        let router = RoutedProviderNativeImageLauncher::new(vec![
            fake_route(
                "devcontainer/oci",
                RuntimeType::Devcontainer,
                StartingPointArtifactKind::OciImage,
                ["oci"],
                first.clone(),
            ),
            fake_route(
                "local-vm/qemu",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                ["qemu"],
                second.clone(),
            ),
            fake_route(
                "cloud-vm/image",
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                ["aws-ec2"],
                third.clone(),
            ),
        ]);

        let cleaned = router
            .cleanup_image_launch("unknown-after-restart")
            .await
            .expect("unknown cleanup should not error");
        log.record(format!("cleaned={cleaned}"));

        assert!(cleaned, "{}", log.context());
        assert_eq!(
            first.cleanup_calls(),
            vec!["unknown-after-restart".to_string()],
            "{}",
            log.context()
        );
        assert_eq!(
            second.cleanup_calls(),
            vec!["unknown-after-restart".to_string()],
            "{}",
            log.context()
        );
        assert_eq!(
            third.cleanup_calls(),
            vec!["unknown-after-restart".to_string()],
            "{}",
            log.context()
        );

        let no_removal_first = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::local_workspace("/tmp/first"),
        ));
        let no_removal_second = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::local_workspace("/tmp/second"),
        ));
        let no_removal_third = Arc::new(FakeImageLauncher::new(
            ProviderNativeImageLaunchOutcome::local_workspace("/tmp/third"),
        ));
        let no_removal_router = RoutedProviderNativeImageLauncher::new(vec![
            fake_route(
                "devcontainer/oci",
                RuntimeType::Devcontainer,
                StartingPointArtifactKind::OciImage,
                ["oci"],
                no_removal_first,
            ),
            fake_route(
                "local-vm/qemu",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                ["qemu"],
                no_removal_second,
            ),
            fake_route(
                "cloud-vm/image",
                RuntimeType::Local,
                StartingPointArtifactKind::CloudVmImage,
                ["aws-ec2"],
                no_removal_third,
            ),
        ]);

        let cleaned = no_removal_router
            .cleanup_image_launch("unknown-not-owned")
            .await
            .expect("unknown cleanup should not error");
        assert!(!cleaned, "{}", log.context());
    }
}
