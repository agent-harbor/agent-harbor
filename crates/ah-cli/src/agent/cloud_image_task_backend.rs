// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP10: the daemon's backend for the REST `cloud-vm-image` route.
//!
//! A task whose selected starting-point artifact is a `cloud-vm-image` of
//! provider `aws-ec2` reaches
//! [`ah_rest_server::cloud_vm_image_launcher::CloudVmImageLauncher`], which
//! hands it to this backend. The backend launches the artifact's AMI the way
//! `ah agent start --sandbox vm --vm-orchestrator aws-ec2` does: through the
//! daemon's own `POST /api/v1/vm-sessions/launch` handler, called in process
//! with the daemon's state. That handler mints the instance's bootstrap
//! token, reserves its lease, and calls the daemon's cloud launcher
//! ([`crate::agent::cloud_vm_session_launcher::DaemonCloudVmSessionLauncher`]),
//! which derives the guest's callback URLs from `cloud.public-address` and the
//! server TLS pin from the fleet listener's certificate, and enqueues the
//! create the operations worker performs (`RunInstances` with the artifact's
//! `ImageId` and the BI1 payload as `UserData`). The handler then waits for the
//! guest to enroll, runs the session's agent there as a child VM session of
//! the task's session, and tears the instance down.
//!
//! The task's session is the child's parent (`parent_session_id`), and the
//! backend returns
//! [`ah_rest_server::starting_point_image_launcher::ProviderNativeImageLaunchHandoff::DelegatedVmSession`],
//! so the task executor finishes the session with the child's outcome
//! instead of running an agent on this host.
//!
//! What is not carried (`specs/Cloud-VM-Adapters.md` § "Cloud VM image
//! starting points"): agent credentials and Extras (`ah agent start` gathers
//! those on the client), and per-session launch options.

use std::path::PathBuf;
use std::sync::Arc;

use ah_local_db::{TeamContext, TenantContext};
use ah_rest_api_contract::StartingPointSelection;
use ah_rest_server::cloud_vm_image_launcher::CloudVmImageLaunchBackend;
use ah_rest_server::handlers::vm_sessions::{VmSessionLaunchRequest, launch_in_process};
use ah_rest_server::starting_point_image_launcher::{
    ProviderNativeImageLaunchOutcome, ProviderNativeImageLaunchRequest,
};
use ah_rest_server::state::AppState;
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use sha2::{Digest, Sha256};

/// The providers this backend launches: the ones whose guest callbacks the
/// daemon's cloud launcher derives from the configured public address
/// (`cloud_vm_session_launcher::PUBLIC_CALLBACK_ORCHESTRATOR_IDS`).
pub const SERVED_PROVIDERS: &[&str] = &["aws-ec2"];

/// Where the daemon's REST and fleet endpoints are found at launch time.
#[derive(Debug, Clone)]
pub enum DaemonEndpoints {
    /// Read from the daemon's PID file, where the REST server and the fleet
    /// listener publish their bound addresses.
    PidFile(PathBuf),
    /// Fixed URLs (tests).
    Fixed {
        /// The REST base URL.
        rest_url: String,
        /// The fleet QUIC URL.
        fleet_url: Option<String>,
    },
}

impl DaemonEndpoints {
    fn resolve(&self) -> Result<(String, Option<String>)> {
        match self {
            Self::Fixed {
                rest_url,
                fleet_url,
            } => Ok((rest_url.clone(), fleet_url.clone())),
            Self::PidFile(path) => {
                let pid = crate::daemon::read_pid_file_opt(path)?.with_context(|| {
                    format!("the daemon PID file {} is missing", path.display())
                })?;
                let rest = pid.rest.as_ref().with_context(|| {
                    format!(
                        "the daemon PID file {} names no REST endpoint",
                        path.display()
                    )
                })?;
                let url = |scheme: &str, e: &crate::daemon::RestEndpoint| {
                    let host = if e.host.contains(':') && !e.host.starts_with('[') {
                        format!("[{}]", e.host)
                    } else {
                        e.host.clone()
                    };
                    format!("{scheme}://{host}:{}", e.port)
                };
                Ok((
                    url("http", rest),
                    pid.fleet.as_ref().map(|f| url("https", f)),
                ))
            }
        }
    }
}

/// The daemon's `cloud-vm-image` backend. See the module docs.
pub struct DaemonCloudImageTaskBackend {
    state: AppState,
    endpoints: DaemonEndpoints,
}

impl DaemonCloudImageTaskBackend {
    /// A backend launching through `state` (the daemon's final REST state,
    /// with its cloud VM session launcher installed).
    pub fn new(state: AppState, endpoints: DaemonEndpoints) -> Arc<Self> {
        Arc::new(Self { state, endpoints })
    }
}

/// The resource name of the instance a session's image launch boots. It is
/// derived from the session so a retried launch names the same instance.
pub fn vm_name_for_session(session_id: &str) -> String {
    let digest = Sha256::digest(session_id.as_bytes());
    let hex: String = digest.iter().take(10).map(|b| format!("{b:02x}")).collect();
    format!("ah-cloud-sp-{hex}")
}

#[async_trait]
impl CloudVmImageLaunchBackend for DaemonCloudImageTaskBackend {
    fn serves(&self, provider: &str) -> bool {
        SERVED_PROVIDERS.contains(&provider)
    }

    async fn launch(
        &self,
        request: ProviderNativeImageLaunchRequest,
    ) -> Result<ProviderNativeImageLaunchOutcome> {
        let session_id = request
            .session_id
            .clone()
            .filter(|id| !id.trim().is_empty())
            .context("a cloud VM image launch needs the session it runs")?;
        let parent = self
            .state
            .session_store
            .get_session(&session_id)
            .await?
            .with_context(|| format!("session {session_id} is not recorded"))?;
        let (rest_url, fleet_url) = self.endpoints.resolve()?;
        let fleet_url = fleet_url.context(
            "the daemon publishes no fleet QUIC endpoint, so a cloud guest could not connect \
             back; run the daemon with its fleet listener (`ah server start`)",
        )?;
        let provider = request.provider_ref.provider.trim().to_ascii_lowercase();
        let image = request.provider_ref.reference.trim().to_string();
        let vm_name = vm_name_for_session(&session_id);
        let agent = parent.session.agent.agent.software.to_string();
        let model =
            Some(parent.session.agent.model.clone()).filter(|m| !m.is_empty() && m != "default");
        let launch = VmSessionLaunchRequest {
            vm_orchestrator: provider.clone(),
            vm_name: vm_name.clone(),
            allow_kvm: None,
            base_image: Some(image.clone()),
            starting_point_selection: Some(StartingPointSelection::image_backed(
                request.selected_starting_point_id.clone(),
                request.selected_artifact_id.clone(),
                None,
            )),
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            agent,
            prompt: Some(parent.session.task.prompt.clone()),
            task_label: None,
            task_id: None,
            parent_session_id: Some(session_id.clone()),
            cwd: None,
            model,
            acp_agent_cmd: None,
            fs_snapshots: None,
            // The daemon's own URLs; the cloud launcher replaces their host
            // with `cloud.public-address` and derives the server TLS pin.
            server_url: rest_url.clone(),
            owner_rest_base_url: Some(rest_url),
            fleet_url: Some(fleet_url),
            server_ca_pin_sha256: String::new(),
            org_id: Some(request.tenant.org_id().as_str().to_string()),
            project_id: request.project_id.clone(),
            enrollment_timeout_ms: None,
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            runtime_env: Default::default(),
            output_files: Vec::new(),
        };
        tracing::info!(
            session_id = %session_id,
            vm_name = %vm_name,
            provider = %provider,
            image = %image,
            "launching a cloud VM image starting point through the cloud launcher"
        );
        let tenant: TenantContext = request.tenant.clone();
        let response = launch_in_process(
            self.state.clone(),
            tenant.clone(),
            TeamContext::new(tenant, None),
            launch,
        )
        .await
        .map_err(|(status, detail)| {
            anyhow::anyhow!(
                "the cloud launch of image `{image}` ({provider}) was refused ({status}): {detail}"
            )
        })?;
        if response.status == "error" || response.status == "timeout" {
            bail!(
                "the cloud launch of image `{image}` ({provider}) as {} did not run the \
                 session ({}): {}",
                response.session_id,
                response.status,
                response.detail
            );
        }
        Ok(ProviderNativeImageLaunchOutcome::delegated_vm_session(
            response.session_id,
            response.executor_id,
            response.status,
            response.exit_code,
            response.detail,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_names_are_stable_per_session_and_distinct() {
        assert_eq!(vm_name_for_session("s-1"), vm_name_for_session("s-1"));
        assert_ne!(vm_name_for_session("s-1"), vm_name_for_session("s-2"));
        assert!(vm_name_for_session("s-1").starts_with("ah-cloud-sp-"));
    }
}
