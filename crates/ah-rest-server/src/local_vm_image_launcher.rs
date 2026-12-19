// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local-VM-backed provider-native launcher for Layer-4 VM image artifacts.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::net::TcpListener;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_domain_types::starting_point::StartingPointArtifactKind;
use ah_rest_api_contract::RuntimeType;
use ah_vm::{SshEndpoint, VmCreateOptions, VmError, VmId, VmOrchestrator};
use anyhow::{Context, Result};
use async_trait::async_trait;
use thiserror::Error;
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::time::sleep;

use crate::starting_point_image_launcher::{
    ProviderNativeImageLaunchOutcome, ProviderNativeImageLaunchRequest, ProviderNativeImageLauncher,
};

pub const TARGET_REST_URL_METADATA_KEY: &str = "targetRestUrl";
pub const TARGET_WORKSPACE_IDENTITY_METADATA_KEY: &str = "targetWorkspaceIdentity";
pub const TARGET_SSH_USER_METADATA_KEY: &str = "targetSshUser";

const IMAGE_LAUNCH_VM_NAME_PREFIX: &str = "ah-local-vm-sp-";
const IMAGE_LAUNCH_VM_HASH_HEX_LEN: usize = 32;
const BOOTSTRAPPED_GUEST_REST_PORT: u16 = 18080;
const DEFAULT_BOOTSTRAPPED_GUEST_SSH_USER: &str = "ah";
/// Layer-4 local VM images currently expose their task workspace at `/workspace`.
const BOOTSTRAPPED_TARGET_WORKSPACE_IDENTITY: &str = "/workspace";
const SSH_TUNNEL_STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const SSH_TUNNEL_STARTUP_POLL: Duration = Duration::from_millis(25);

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

    #[error("local VM provider-native launch metadata key `{key}` is missing or empty")]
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

    #[error(
        "local VM provider-native launch could not reserve a loopback REST tunnel port: {reason}"
    )]
    HostPortUnavailable { reason: String },

    #[error("local VM provider-native launch could not discover the VM SSH endpoint after start")]
    SshEndpointUnavailable,

    #[error(
        "local VM provider-native launch could not open the SSH loopback REST tunnel: {reason}"
    )]
    TunnelOpenFailed { reason: String },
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
    tunnel: Option<Box<dyn RetainedLocalVmRestTunnel>>,
}

/// Provider-native launcher for local VM image starting points.
pub struct LocalVmImageLauncher {
    orchestrator: Option<Arc<dyn VmOrchestrator>>,
    unavailable_reason: Option<String>,
    registry: Arc<LocalVmImageLaunchRegistry>,
    tunnel_opener: Arc<dyn LocalVmRestTunnelOpener>,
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
            tunnel_opener: Arc::new(RealSshLocalRestTunnelOpener),
        }
    }

    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            orchestrator: None,
            unavailable_reason: Some(reason.into()),
            registry: Arc::new(LocalVmImageLaunchRegistry::new()),
            tunnel_opener: Arc::new(RealSshLocalRestTunnelOpener),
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

    #[cfg(test)]
    fn with_registry_and_tunnel_opener(
        orchestrator: Arc<dyn VmOrchestrator>,
        registry: Arc<LocalVmImageLaunchRegistry>,
        tunnel_opener: Arc<dyn LocalVmRestTunnelOpener>,
    ) -> Self {
        Self {
            orchestrator: Some(orchestrator),
            unavailable_reason: None,
            registry,
            tunnel_opener,
        }
    }
}

#[async_trait]
impl ProviderNativeImageLauncher for LocalVmImageLauncher {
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
        let validated = validate_launch_request(&request)?;
        let orchestrator = self.orchestrator()?;
        let launch_id = request
            .session_id
            .as_deref()
            .filter(|session_id| !session_id.trim().is_empty())
            .map(|session_id| session_id.trim().to_string())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let vm_name = deterministic_vm_name_for_launch_id(&launch_id);

        let (cloud_init_user_data, ssh_user) = match &validated.access_point_plan {
            LocalVmAccessPointPlan::Explicit(_) => (None, None),
            LocalVmAccessPointPlan::Bootstrap(bootstrap) => (
                Some(local_vm_rest_bootstrap_cloud_init_user_data(
                    bootstrap.guest_port,
                    &bootstrap.guest_user,
                )),
                Some(bootstrap.guest_user.clone()),
            ),
        };
        let vm_id = create_and_start_vm(
            Arc::clone(&orchestrator),
            vm_name.clone(),
            validated.image_reference.clone(),
            cloud_init_user_data,
            ssh_user,
        )
        .await
        .with_context(|| {
            format!(
                "failed to launch local VM starting-point image `{}` with provider `{}`",
                validated.image_reference, validated.provider
            )
        })?;

        let (access_point, tunnel) = match validated.access_point_plan {
            LocalVmAccessPointPlan::Explicit(access_point) => (access_point, None),
            LocalVmAccessPointPlan::Bootstrap(bootstrap) => {
                match bootstrap_local_vm_rest_access_point(
                    Arc::clone(&orchestrator),
                    Arc::clone(&self.tunnel_opener),
                    vm_id.clone(),
                    bootstrap,
                )
                .await
                {
                    Ok((access_point, tunnel)) => (access_point, Some(tunnel)),
                    Err(error) => {
                        let delete_result =
                            delete_vm(Arc::clone(&orchestrator), vm_id.clone()).await;
                        if let Err(delete_error) = delete_result {
                            return Err(error).with_context(|| {
                                format!(
                                    "failed to bootstrap local VM REST access point and failed \
                                     to delete just-created VM `{vm_id}`: {delete_error}"
                                )
                            });
                        }
                        return Err(error).context(
                            "failed to bootstrap local VM REST access point for image-backed launch",
                        );
                    }
                }
            }
        };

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
                        target_rest_url: access_point.target_rest_url.clone(),
                        target_workspace_identity: access_point.target_workspace_identity.clone(),
                    },
                    tunnel,
                },
            )
            .await;

        Ok(ProviderNativeImageLaunchOutcome::remote_rest_access_point(
            access_point.target_rest_url,
            access_point.target_workspace_identity,
        ))
    }

    async fn cleanup_image_launch(&self, session_id: &str) -> Result<bool> {
        let launch_id = session_id.trim();
        if launch_id.is_empty() {
            return Ok(false);
        }

        let Some(mut launch) = self.registry.take_launch(launch_id).await else {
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
            Ok(()) | Err(VmError::NotFound(_)) => {
                if let Some(tunnel) = launch.tunnel.as_mut() {
                    tunnel.close().await;
                }
                Ok(true)
            }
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
    access_point_plan: LocalVmAccessPointPlan,
}

enum LocalVmAccessPointPlan {
    Explicit(LocalVmRemoteRestAccessPoint),
    Bootstrap(LocalVmRestBootstrap),
}

struct LocalVmRestBootstrap {
    guest_port: u16,
    guest_user: String,
    target_workspace_identity: String,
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
        access_point_plan: access_point_plan_from_metadata(&request.provider_ref.metadata)?,
    })
}

fn is_supported_local_vm_provider(provider: &str) -> bool {
    matches!(
        provider,
        "qemu" | "qemu-linux" | "qemu-kvm" | "qemu-default"
    )
}

fn access_point_plan_from_metadata(
    metadata: &BTreeMap<String, String>,
) -> Result<LocalVmAccessPointPlan> {
    let target_rest_url = optional_metadata(metadata, TARGET_REST_URL_METADATA_KEY);
    let target_workspace_identity =
        optional_metadata(metadata, TARGET_WORKSPACE_IDENTITY_METADATA_KEY);
    let target_ssh_user = optional_metadata(metadata, TARGET_SSH_USER_METADATA_KEY)
        .map(validate_target_ssh_user)
        .transpose()?
        .unwrap_or_else(|| DEFAULT_BOOTSTRAPPED_GUEST_SSH_USER.to_string());

    match (target_rest_url, target_workspace_identity) {
        (None, None) => Ok(LocalVmAccessPointPlan::Bootstrap(LocalVmRestBootstrap {
            guest_port: BOOTSTRAPPED_GUEST_REST_PORT,
            guest_user: target_ssh_user,
            target_workspace_identity: BOOTSTRAPPED_TARGET_WORKSPACE_IDENTITY.to_string(),
        })),
        (Some(target_rest_url), Some(target_workspace_identity)) => Ok(
            LocalVmAccessPointPlan::Explicit(LocalVmRemoteRestAccessPoint {
                target_rest_url: validate_target_rest_url(target_rest_url)?,
                target_workspace_identity: validate_target_workspace_identity(
                    target_workspace_identity,
                )?,
            }),
        ),
        (None, Some(_)) => Err(LocalVmImageLaunchError::MissingAccessPointMetadata {
            key: TARGET_REST_URL_METADATA_KEY,
        }
        .into()),
        (Some(_), None) => Err(LocalVmImageLaunchError::MissingAccessPointMetadata {
            key: TARGET_WORKSPACE_IDENTITY_METADATA_KEY,
        }
        .into()),
    }
}

fn optional_metadata<'a>(metadata: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    metadata.get(key).map(|value| value.trim()).filter(|value| !value.is_empty())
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

fn validate_target_ssh_user(value: &str) -> Result<String> {
    let value = value.trim();
    let starts_with_safe_name_byte = value
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    let valid = !value.is_empty()
        && value.len() <= 64
        && starts_with_safe_name_byte
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    if !valid {
        return Err(anyhow::anyhow!(
            "local VM provider-native launch metadata key `{}` must be a non-empty POSIX-like user name that starts with an ASCII letter, digit, or '_' and contains only ASCII letters, digits, '_' or '-'",
            TARGET_SSH_USER_METADATA_KEY
        ));
    }
    Ok(value.to_string())
}

async fn create_and_start_vm(
    orchestrator: Arc<dyn VmOrchestrator>,
    vm_name: String,
    image_reference: String,
    cloud_init_user_data: Option<String>,
    ssh_user: Option<String>,
) -> Result<VmId> {
    tokio::task::spawn_blocking(move || {
        let cloud_init_dir = if cloud_init_user_data.is_some() {
            Some(tempfile::Builder::new().prefix("ah-local-vm-rest-").tempdir()?)
        } else {
            None
        };
        let cloud_init_path = match (cloud_init_dir.as_ref(), cloud_init_user_data.as_ref()) {
            (Some(dir), Some(user_data)) => {
                let path = dir.path().join("user-data.yaml");
                std::fs::write(&path, user_data)?;
                Some(path)
            }
            _ => None,
        };
        let opts = VmCreateOptions {
            name: Some(&vm_name),
            image: &image_reference,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: Vec::new(),
            ssh_user: ssh_user.as_deref(),
            cloud_init: cloud_init_path.as_deref(),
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

async fn bootstrap_local_vm_rest_access_point(
    orchestrator: Arc<dyn VmOrchestrator>,
    tunnel_opener: Arc<dyn LocalVmRestTunnelOpener>,
    vm_id: VmId,
    bootstrap: LocalVmRestBootstrap,
) -> Result<(
    LocalVmRemoteRestAccessPoint,
    Box<dyn RetainedLocalVmRestTunnel>,
)> {
    let ssh_endpoint = ssh_endpoint_for_vm(Arc::clone(&orchestrator), vm_id.clone()).await?;
    let host_port = reserve_loopback_port()?;
    let request = LocalVmRestTunnelRequest {
        ssh_endpoint,
        host_port,
        guest_port: bootstrap.guest_port,
    };
    let tunnel = tunnel_opener.open(request).await.map_err(|error| {
        LocalVmImageLaunchError::TunnelOpenFailed {
            reason: error.to_string(),
        }
    })?;
    Ok((
        LocalVmRemoteRestAccessPoint {
            target_rest_url: format!("http://127.0.0.1:{host_port}"),
            target_workspace_identity: bootstrap.target_workspace_identity,
        },
        tunnel,
    ))
}

async fn ssh_endpoint_for_vm(
    orchestrator: Arc<dyn VmOrchestrator>,
    vm_id: VmId,
) -> Result<SshEndpoint> {
    tokio::task::spawn_blocking(move || orchestrator.ssh_endpoint(&vm_id))
        .await
        .context("local VM SSH endpoint task panicked")?
        .map_err(|error| match error {
            VmError::SshFailed(_) | VmError::NotAvailable(_) => {
                LocalVmImageLaunchError::SshEndpointUnavailable.into()
            }
            other => anyhow::Error::new(other),
        })
}

fn reserve_loopback_port() -> Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|error| {
        LocalVmImageLaunchError::HostPortUnavailable {
            reason: error.to_string(),
        }
    })?;
    Ok(listener
        .local_addr()
        .map_err(|error| LocalVmImageLaunchError::HostPortUnavailable {
            reason: error.to_string(),
        })?
        .port())
}

fn local_vm_rest_bootstrap_cloud_init_user_data(guest_port: u16, guest_user: &str) -> String {
    let home = format!("/home/{guest_user}");
    let ah_home = format!("{home}/.local/share/agent-harbor");
    let ah_state = format!("{home}/.local/state/agent-harbor");
    let socket_dir = format!("{ah_state}/sockets");
    let runtime_dir = format!("{ah_state}/runtime");
    let control_sock = format!("{socket_dir}/daemon.sock");
    let acp_sock = format!("{socket_dir}/acp.sock");
    format!(
        r#"#cloud-config
runcmd:
  - [ mkdir, -p, /workspace, /var/log/agent-harbor, /run/agent-harbor, {home}/.cache, {home}/.config, {home}/.local/share, {home}/.local/state, {ah_home}, {ah_state}, {socket_dir}, {runtime_dir} ]
  - [ chown, -R, '{guest_user}:', /workspace, /var/log/agent-harbor, /run/agent-harbor, {home}/.cache, {home}/.config, {home}/.local ]
  - [ sh, -lc, 'sudo -H -u {guest_user} env HOME={home} AH_HOME={ah_home} AH_SOCKET_DIR={socket_dir} AH_DAEMON_CONTROL_SOCK={control_sock} XDG_RUNTIME_DIR={runtime_dir} XDG_CACHE_HOME={home}/.cache XDG_CONFIG_HOME={home}/.config XDG_DATA_HOME={home}/.local/share XDG_STATE_HOME={home}/.local/state nohup ah server start --no-access-point-loop --acp-uds {acp_sock} --rest-host 127.0.0.1 --rest-port {guest_port} >/var/log/agent-harbor/local-vm-rest.log 2>&1 & echo $! >/run/agent-harbor/local-vm-rest.pid' ]
"#
    )
}

#[derive(Clone, Debug)]
struct LocalVmRestTunnelRequest {
    ssh_endpoint: SshEndpoint,
    host_port: u16,
    guest_port: u16,
}

#[async_trait]
trait LocalVmRestTunnelOpener: Send + Sync {
    async fn open(
        &self,
        request: LocalVmRestTunnelRequest,
    ) -> Result<Box<dyn RetainedLocalVmRestTunnel>>;
}

#[async_trait]
trait RetainedLocalVmRestTunnel: Send {
    async fn close(&mut self);
}

struct RealSshLocalRestTunnelOpener;

#[async_trait]
impl LocalVmRestTunnelOpener for RealSshLocalRestTunnelOpener {
    async fn open(
        &self,
        request: LocalVmRestTunnelRequest,
    ) -> Result<Box<dyn RetainedLocalVmRestTunnel>> {
        RealSshLocalRestTunnel::open(request).await.map(|tunnel| Box::new(tunnel) as _)
    }
}

struct RealSshLocalRestTunnel {
    child: Option<Child>,
}

/// `ssh`: a user's `ProxyCommand` and `LocalCommand` run under it.
fn ssh_tunnel_command() -> Command {
    let mut command = Command::new("ssh");
    ah_core::server_secrets::scrub_tokio(&mut command);
    command
}

impl RealSshLocalRestTunnel {
    async fn open(request: LocalVmRestTunnelRequest) -> Result<Self> {
        let argv = build_local_rest_tunnel_argv(
            &request.ssh_endpoint,
            request.host_port,
            request.guest_port,
        );
        let mut command = ssh_tunnel_command();
        command.kill_on_drop(true);
        command.args(&argv);
        command.stdin(Stdio::null());
        command.stdout(Stdio::null());
        command.stderr(Stdio::null());

        let mut child =
            command.spawn().map_err(|error| LocalVmImageLaunchError::TunnelOpenFailed {
                reason: format!("failed to spawn ssh tunnel process: {error}"),
            })?;

        let deadline = Instant::now() + SSH_TUNNEL_STARTUP_TIMEOUT;
        let mut last_connect_error = None;
        loop {
            if let Some(status) =
                child.try_wait().map_err(|error| LocalVmImageLaunchError::TunnelOpenFailed {
                    reason: format!("failed to inspect ssh tunnel process: {error}"),
                })?
            {
                return Err(LocalVmImageLaunchError::TunnelOpenFailed {
                    reason: format!(
                        "ssh tunnel process exited before the forward was ready ({status})"
                    ),
                }
                .into());
            }
            if Instant::now() >= deadline {
                let _ = child.start_kill();
                let _ = child.wait().await;
                let reason = match last_connect_error {
                    Some(error) => format!(
                        "ssh tunnel did not open loopback listener on 127.0.0.1:{} within {:?}: {error}",
                        request.host_port, SSH_TUNNEL_STARTUP_TIMEOUT
                    ),
                    None => format!(
                        "ssh tunnel did not open loopback listener on 127.0.0.1:{} within {:?}",
                        request.host_port, SSH_TUNNEL_STARTUP_TIMEOUT
                    ),
                };
                return Err(LocalVmImageLaunchError::TunnelOpenFailed { reason }.into());
            }
            match TcpStream::connect(("127.0.0.1", request.host_port)).await {
                Ok(stream) => {
                    drop(stream);
                    return Ok(Self { child: Some(child) });
                }
                Err(error) => {
                    last_connect_error = Some(error);
                }
            }
            sleep(SSH_TUNNEL_STARTUP_POLL).await;
        }
    }
}

#[async_trait]
impl RetainedLocalVmRestTunnel for RealSshLocalRestTunnel {
    async fn close(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

impl Drop for RealSshLocalRestTunnel {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
    }
}

fn build_local_rest_tunnel_argv(
    endpoint: &SshEndpoint,
    host_port: u16,
    guest_port: u16,
) -> Vec<OsString> {
    let mut argv = vec![
        OsString::from("-p"),
        OsString::from(endpoint.port.to_string()),
        OsString::from("-o"),
        OsString::from("ExitOnForwardFailure=yes"),
        OsString::from("-o"),
        OsString::from("BatchMode=yes"),
        OsString::from("-o"),
        OsString::from("StrictHostKeyChecking=no"),
        OsString::from("-o"),
        OsString::from("UserKnownHostsFile=/dev/null"),
        OsString::from("-o"),
        OsString::from("LogLevel=ERROR"),
    ];
    if let Some(identity_file) = &endpoint.identity_file {
        argv.push(OsString::from("-i"));
        argv.push(identity_file.as_os_str().to_os_string());
        argv.push(OsString::from("-o"));
        argv.push(OsString::from("IdentitiesOnly=yes"));
    }
    argv.extend([
        OsString::from("-N"),
        OsString::from("-L"),
        OsString::from(format!("127.0.0.1:{host_port}:127.0.0.1:{guest_port}")),
        OsString::from(format!("{}@{}", endpoint.user, endpoint.host)),
    ]);
    argv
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
    #[test]
    #[serial_test::parallel(env)]
    fn the_ssh_tunnel_inherits_no_server_secret() {
        let command = super::ssh_tunnel_command();
        assert!(ah_core::server_secrets::command_is_scrubbed(
            command.as_std()
        ));
    }

    use super::*;
    use crate::starting_point_image_launcher::ProviderNativeImageLaunchHandoff;
    use ah_core::WorkingCopyMode;
    use ah_domain_types::starting_point::ProviderNativeArtifactRef;
    use ah_local_db::TenantContext;
    use ah_vm::mock::MockVmOrchestrator;
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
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

    fn launcher_with_mock_and_tunnel(
        image: &str,
    ) -> (
        LocalVmImageLauncher,
        Arc<MockVmOrchestrator>,
        Arc<LocalVmImageLaunchRegistry>,
        Arc<RecordingTunnelOpener>,
    ) {
        let orchestrator = Arc::new(MockVmOrchestrator::new().with_image(image));
        let registry = Arc::new(LocalVmImageLaunchRegistry::new());
        let tunnel_opener = Arc::new(RecordingTunnelOpener::default());
        let orchestrator_trait: Arc<dyn VmOrchestrator> = orchestrator.clone();
        let tunnel_opener_trait: Arc<dyn LocalVmRestTunnelOpener> = tunnel_opener.clone();
        (
            LocalVmImageLauncher::with_registry_and_tunnel_opener(
                orchestrator_trait,
                Arc::clone(&registry),
                tunnel_opener_trait,
            ),
            orchestrator,
            registry,
            tunnel_opener,
        )
    }

    #[derive(Default)]
    struct RecordingTunnelOpener {
        requests: StdMutex<Vec<LocalVmRestTunnelRequest>>,
        fail_with: StdMutex<Option<String>>,
        close_count: Arc<AtomicUsize>,
        drop_count: Arc<AtomicUsize>,
    }

    impl RecordingTunnelOpener {
        fn fail_next_open(&self, message: impl Into<String>) {
            *self.fail_with.lock().expect("lock poisoned") = Some(message.into());
        }

        fn requests(&self) -> Vec<LocalVmRestTunnelRequest> {
            self.requests.lock().expect("lock poisoned").clone()
        }

        fn close_count(&self) -> usize {
            self.close_count.load(Ordering::SeqCst)
        }

        fn drop_count(&self) -> usize {
            self.drop_count.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl LocalVmRestTunnelOpener for RecordingTunnelOpener {
        async fn open(
            &self,
            request: LocalVmRestTunnelRequest,
        ) -> Result<Box<dyn RetainedLocalVmRestTunnel>> {
            self.requests.lock().expect("lock poisoned").push(request);
            if let Some(message) = self.fail_with.lock().expect("lock poisoned").take() {
                anyhow::bail!(message);
            }
            Ok(Box::new(RecordingTunnelHandle {
                close_count: Arc::clone(&self.close_count),
                drop_count: Arc::clone(&self.drop_count),
                closed: false,
            }))
        }
    }

    struct RecordingTunnelHandle {
        close_count: Arc<AtomicUsize>,
        drop_count: Arc<AtomicUsize>,
        closed: bool,
    }

    #[async_trait]
    impl RetainedLocalVmRestTunnel for RecordingTunnelHandle {
        async fn close(&mut self) {
            if !self.closed {
                self.close_count.fetch_add(1, Ordering::SeqCst);
                self.closed = true;
            }
        }
    }

    impl Drop for RecordingTunnelHandle {
        fn drop(&mut self) {
            self.drop_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn local_vm_image_launches_with_metadata_and_retains_vm() {
        let mut log = TestLog::create("local_vm_image_launches_with_metadata_and_retains_vm");
        let (launcher, orchestrator, registry, tunnel_opener) =
            launcher_with_mock_and_tunnel("layer4.qcow2");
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
            orchestrator.calls_for("create_vm_with_bootstrap_carrier_policy").is_empty(),
            "production local task launch must use ordinary strict create_vm and cannot select the recipe-builder exception. {}",
            log.context()
        );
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
        assert!(
            orchestrator.calls_for("ssh_endpoint").is_empty(),
            "explicit metadata must not need SSH endpoint discovery. {}",
            log.context()
        );
        assert!(
            tunnel_opener.requests().is_empty(),
            "explicit metadata must not open an SSH tunnel. {}",
            log.context()
        );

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
    #[serial_test::parallel(env)]
    async fn local_vm_image_cleanup_deletes_retained_vm_and_is_idempotent() {
        let mut log =
            TestLog::create("local_vm_image_cleanup_deletes_retained_vm_and_is_idempotent");
        let (launcher, orchestrator, registry, tunnel_opener) =
            launcher_with_mock_and_tunnel("cleanup-layer4.qcow2");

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
        assert!(
            tunnel_opener.requests().is_empty(),
            "explicit metadata cleanup must not have opened a tunnel. {}",
            log.context()
        );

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
    #[serial_test::parallel(env)]
    async fn local_vm_image_missing_access_metadata_bootstraps_rest_tunnel_and_cleanup() {
        let mut log = TestLog::create(
            "local_vm_image_missing_access_metadata_bootstraps_rest_tunnel_and_cleanup",
        );
        let (launcher, orchestrator, registry, tunnel_opener) =
            launcher_with_mock_and_tunnel("missing-metadata.qcow2");
        let bootstrap_user = "agent";

        let outcome = launcher
            .launch_image_starting_point(launch_request(
                "session-missing-metadata",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                "qemu",
                "missing-metadata.qcow2",
                BTreeMap::from([(
                    TARGET_SSH_USER_METADATA_KEY.to_string(),
                    bootstrap_user.to_string(),
                )]),
            ))
            .await
            .expect("missing explicit metadata should bootstrap a REST tunnel");
        log.record(format!("outcome={outcome:?}"));

        let target_rest_url = match outcome.handoff {
            ProviderNativeImageLaunchHandoff::RemoteRestAccessPoint {
                target_rest_url,
                target_workspace_identity,
            } => {
                assert_eq!(
                    target_workspace_identity,
                    BOOTSTRAPPED_TARGET_WORKSPACE_IDENTITY,
                    "{}",
                    log.context()
                );
                target_rest_url
            }
            other => panic!(
                "expected remote REST handoff, got {other:?}; {}",
                log.context()
            ),
        };
        let parsed = url::Url::parse(&target_rest_url).expect("target REST URL should parse");
        assert_eq!(parsed.scheme(), "http", "{}", log.context());
        assert_eq!(parsed.host_str(), Some("127.0.0.1"), "{}", log.context());
        let host_port = parsed.port().expect("host REST URL should include port");
        assert_eq!(
            outcome.delta_apply_rest_url.as_deref(),
            Some(target_rest_url.as_str()),
            "{}",
            log.context()
        );

        let infos = registry.launch_infos().await;
        assert_eq!(infos.len(), 1, "{}", log.context());
        let vm_id = infos[0].vm_id.clone();
        assert_eq!(
            infos[0].target_rest_url,
            target_rest_url,
            "{}",
            log.context()
        );
        assert_eq!(
            infos[0].target_workspace_identity,
            BOOTSTRAPPED_TARGET_WORKSPACE_IDENTITY,
            "{}",
            log.context()
        );

        let create_calls = orchestrator.calls_for("create_vm");
        assert_eq!(create_calls.len(), 1, "{}", log.context());
        assert!(
            create_calls[0]
                .args
                .iter()
                .any(|arg| arg.starts_with("cloud_init=") && arg != "cloud_init=<none>"),
            "bootstrap launch must pass cloud-init user-data. {}",
            log.context()
        );
        assert!(
            create_calls[0].args.contains(&format!("ssh_user={bootstrap_user}")),
            "bootstrap launch must pin the VM SSH/bootstrap user. {}",
            log.context()
        );
        let user_data = orchestrator
            .cloud_init_user_data_for_vm(&vm_id)
            .expect("mock should capture bootstrap cloud-init user-data");
        assert!(
            user_data.contains(&format!(
                "ah server start --no-access-point-loop --acp-uds /home/{bootstrap_user}/.local/state/agent-harbor/sockets/acp.sock --rest-host 127.0.0.1 --rest-port {BOOTSTRAPPED_GUEST_REST_PORT}"
            )),
            "cloud-init must start a loopback AH server on the guest port. user_data={user_data:?}; {}",
            log.context()
        );
        assert!(
            user_data.contains(&format!("sudo -H -u {bootstrap_user}")),
            "cloud-init must start target REST as the VM user, not root. user_data={user_data:?}; {}",
            log.context()
        );
        assert!(
            user_data.contains(&format!(
                "AH_HOME=/home/{bootstrap_user}/.local/share/agent-harbor"
            )),
            "cloud-init must give the target REST process user-scoped AH state. user_data={user_data:?}; {}",
            log.context()
        );
        assert!(
            user_data.contains(&format!(
                "AH_SOCKET_DIR=/home/{bootstrap_user}/.local/state/agent-harbor/sockets"
            )),
            "cloud-init must keep daemon sockets under the VM user's writable state directory. user_data={user_data:?}; {}",
            log.context()
        );
        assert!(
            user_data.contains(&format!(
                "AH_DAEMON_CONTROL_SOCK=/home/{bootstrap_user}/.local/state/agent-harbor/sockets/daemon.sock"
            )),
            "cloud-init must keep the daemon control socket under the VM user's writable state directory. user_data={user_data:?}; {}",
            log.context()
        );
        assert!(
            user_data.contains(&format!(
                "XDG_RUNTIME_DIR=/home/{bootstrap_user}/.local/state/agent-harbor/runtime"
            )),
            "cloud-init must give the daemon a user-writable runtime directory. user_data={user_data:?}; {}",
            log.context()
        );
        assert!(
            user_data.contains("mkdir, -p, /workspace,"),
            "cloud-init must create the advertised task workspace. user_data={user_data:?}; {}",
            log.context()
        );
        assert!(
            user_data.contains(&format!("'{bootstrap_user}:', /workspace,")),
            "cloud-init must make the advertised task workspace writable by the target user. user_data={user_data:?}; {}",
            log.context()
        );
        assert!(
            user_data.contains("/var/log/agent-harbor/local-vm-rest.log"),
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
            orchestrator.calls_for("ssh_endpoint").len(),
            1,
            "{}",
            log.context()
        );
        let tunnel_requests = tunnel_opener.requests();
        assert_eq!(tunnel_requests.len(), 1, "{}", log.context());
        assert_eq!(
            tunnel_requests[0].ssh_endpoint.host,
            "127.0.0.1",
            "{}",
            log.context()
        );
        assert_eq!(
            tunnel_requests[0].ssh_endpoint.user,
            bootstrap_user,
            "{}",
            log.context()
        );
        assert_eq!(tunnel_requests[0].host_port, host_port, "{}", log.context());
        assert_eq!(
            tunnel_requests[0].guest_port,
            BOOTSTRAPPED_GUEST_REST_PORT,
            "{}",
            log.context()
        );
        assert_eq!(orchestrator.vm_count(), 1, "{}", log.context());

        let cleaned = launcher
            .cleanup_image_launch("session-missing-metadata")
            .await
            .expect("cleanup should delete VM and close retained tunnel");
        assert!(cleaned, "{}", log.context());
        assert_eq!(orchestrator.vm_count(), 0, "{}", log.context());
        assert!(registry.is_empty().await, "{}", log.context());
        assert_eq!(tunnel_opener.close_count(), 1, "{}", log.context());
        assert_eq!(tunnel_opener.drop_count(), 1, "{}", log.context());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    async fn local_vm_image_rejects_option_like_target_ssh_user_before_vm_create() {
        let mut log =
            TestLog::create("local_vm_image_rejects_option_like_target_ssh_user_before_vm_create");
        let (launcher, orchestrator, registry) = launcher_with_mock("invalid-user.qcow2");

        let error = launcher
            .launch_image_starting_point(launch_request(
                "session-invalid-user",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                "qemu",
                "invalid-user.qcow2",
                BTreeMap::from([(
                    TARGET_SSH_USER_METADATA_KEY.to_string(),
                    "-oProxyCommand=bad".to_string(),
                )]),
            ))
            .await
            .expect_err("option-like target SSH user must fail closed");
        log.record(format!("error={error:#}"));
        let message = error.to_string();

        assert!(
            message.contains(TARGET_SSH_USER_METADATA_KEY),
            "{}",
            log.context()
        );
        assert!(
            message.contains("starts with an ASCII letter, digit, or '_'"),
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    async fn local_vm_image_tunnel_open_failure_deletes_vm_and_retains_nothing() {
        let mut log =
            TestLog::create("local_vm_image_tunnel_open_failure_deletes_vm_and_retains_nothing");
        let (launcher, orchestrator, registry, tunnel_opener) =
            launcher_with_mock_and_tunnel("tunnel-failure.qcow2");
        tunnel_opener.fail_next_open("simulated tunnel failure");

        let error = launcher
            .launch_image_starting_point(launch_request(
                "session-tunnel-failure",
                RuntimeType::Local,
                StartingPointArtifactKind::LocalVmImage,
                "qemu",
                "tunnel-failure.qcow2",
                BTreeMap::new(),
            ))
            .await
            .expect_err("tunnel-open failure should fail the launch");
        log.record(format!("error={error:#}"));
        let message = error.to_string();

        assert!(
            message.contains("failed to bootstrap local VM REST access point"),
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
            orchestrator.calls_for("ssh_endpoint").len(),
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
        assert_eq!(tunnel_opener.requests().len(), 1, "{}", log.context());
        assert_eq!(tunnel_opener.close_count(), 0, "{}", log.context());
        assert_eq!(tunnel_opener.drop_count(), 0, "{}", log.context());
        assert_eq!(orchestrator.vm_count(), 0, "{}", log.context());
        assert!(registry.is_empty().await, "{}", log.context());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn local_vm_rest_tunnel_argv_binds_loopback_and_exits_on_forward_failure() {
        let log = TestLog::create(
            "local_vm_rest_tunnel_argv_binds_loopback_and_exits_on_forward_failure",
        );
        let argv = build_local_rest_tunnel_argv(
            &SshEndpoint {
                host: "127.0.0.1".to_string(),
                port: 2201,
                user: "agent".to_string(),
                identity_file: Some(PathBuf::from("/tmp/test-id")),
            },
            49152,
            BOOTSTRAPPED_GUEST_REST_PORT,
        );
        let argv: Vec<String> = argv.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();

        let forward_index =
            argv.iter().position(|arg| arg == "-L").expect("ssh argv should include -L");
        assert_eq!(
            argv[forward_index + 1],
            format!("127.0.0.1:49152:127.0.0.1:{BOOTSTRAPPED_GUEST_REST_PORT}"),
            "{}",
            log.context()
        );
        assert!(
            argv.iter().any(|arg| arg == "ExitOnForwardFailure=yes"),
            "{}",
            log.context()
        );
        assert!(
            argv.iter().any(|arg| arg == "BatchMode=yes"),
            "{}",
            log.context()
        );
        assert_eq!(argv.last().map(String::as_str), Some("agent@127.0.0.1"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn local_vm_image_cleanup_orchestrator_unavailable_preserves_retained_launch() {
        let log = TestLog::create(
            "local_vm_image_cleanup_orchestrator_unavailable_preserves_retained_launch",
        );
        let registry = Arc::new(LocalVmImageLaunchRegistry::new());
        let launcher = LocalVmImageLauncher {
            orchestrator: None,
            unavailable_reason: Some("test orchestrator unavailable".to_string()),
            registry: Arc::clone(&registry),
            tunnel_opener: Arc::new(RealSshLocalRestTunnelOpener),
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
                    tunnel: None,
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
