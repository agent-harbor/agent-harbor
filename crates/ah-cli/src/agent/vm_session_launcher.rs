// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR3 host-side production launcher.
//!
//! Implements [`ah_rest_server::vm_session_launcher::VmSessionLauncher`]
//! against the live Tart orchestrator from `ah-vm`. The daemon
//! (`ah server start`) installs one of these at startup so the new
//! `POST /api/v1/vm-sessions/launch` REST endpoint can drive the
//! mint + stage + boot chain end-to-end inside the server process.
//!
//! Steps performed per `launch()`:
//!
//! 1. Build the BI1 [`BootstrapPayload`] using the JWT the handler
//!    already minted against the live token issuer.
//! 2. Hand the payload to
//!    [`TartOrchestrator::stage_bootstrap_share`] to materialize the
//!    virtio-fs share.
//! 3. Call [`TartOrchestrator::create_vm_with_bootstrap`] (which both
//!    stages and creates the VM) and then [`TartOrchestrator::start_vm`]
//!    to boot it.
//!
//! The handler then polls
//! [`ExecutorPresenceRegistry::snapshot`] (the daemon's live registry)
//! until the in-VM daemon registers; nothing on the launcher side
//! needs to wait.
//!
//! Backends other than `tart` are not wired at LR3 — the launcher
//! surfaces a clear "not implemented" error in that case so the
//! `vm-sessions/launch` handler returns `200 + status="error"` with
//! a useful detail line.
//!
//! # Image selection
//!
//! The launcher needs a base image to pass to
//! [`VmCreateOptions::image`]. LR3 reads the image from
//! `AH_VM_BASE_IMAGE`, falling back to
//! `ah-test-runner-macos-v2` — the LR3 dev image name from
//! `scripts/dev-vm/build-tart-image.sh`. Operators can override per
//! deployment by exporting `AH_VM_BASE_IMAGE` before starting the
//! daemon.

use std::collections::HashMap;
use std::fs;
use std::sync::{Arc, Mutex};

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
    render_cloud_init_yaml,
};
use ah_rest_server::vm_session_launcher::{VmLaunchSpec, VmSessionLauncher};
use ah_vm::VmCreateOptions;
use ah_vm::backends::tart::TartOrchestrator;
use ah_vm::orchestrator::VmOrchestrator;
use async_trait::async_trait;

/// Production launcher backed by a long-lived [`TartOrchestrator`].
///
/// Held inside an [`Arc`] on [`ah_rest_server::state::AppState`]; the
/// daemon constructs one at startup and shares it across all
/// concurrent `vm-sessions/launch` requests.
pub struct TartVmSessionLauncher {
    orchestrator: Arc<TartOrchestrator>,
    active_vms: Mutex<HashMap<String, String>>,
}

impl TartVmSessionLauncher {
    /// Build a launcher around the supplied [`TartOrchestrator`]. The
    /// daemon passes the same handle to its other VM-management code
    /// paths so the bootstrap share's tempdir survives across the
    /// VM's lifetime.
    pub fn new(orchestrator: Arc<TartOrchestrator>) -> Arc<Self> {
        Arc::new(Self {
            orchestrator,
            active_vms: Mutex::new(HashMap::new()),
        })
    }
}

#[async_trait]
impl VmSessionLauncher for TartVmSessionLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        // SC13: in addition to tart/auto, accept the eight cloud
        // orchestrator ids. The actual launch dispatch for cloud
        // orchestrators happens through `create_vm_orchestrator` in
        // `agent::start::Args`; this launcher just builds the BI1
        // payload + carrier and hands off.
        const ALLOWED: &[&str] = &[
            "tart",
            "auto",
            "aws-ec2",
            "gcp-compute",
            "azure-vm",
            "oci-compute",
            "hetzner-cloud",
            "digitalocean",
            "ovh-cloud",
            "openstack",
            // SC14
            "kube-pod",
            "kubevirt",
            "nomad-job",
        ];
        if !ALLOWED.contains(&spec.vm_orchestrator.as_str()) {
            return Err(format!(
                "production launcher supports {ALLOWED:?}; got '{}' \
                 (other backends land in a follow-up milestone)",
                spec.vm_orchestrator
            ));
        }

        let payload =
            build_bootstrap_payload(spec, "admin", "break-glass (LR3 production launcher)");

        // (2) + (3) Create the VM with the bootstrap share attached,
        //     then start it. New callers send `base_image` so
        //     `spec.vm_name` remains the executor identity. Legacy
        //     callers that lack `base_image` keep the old behavior of
        //     using `spec.vm_name` as both image and identity.
        //
        //     If `AH_VM_BASE_IMAGE` is set in the env, that overrides
        //     request image selection per deployment.
        let image = std::env::var("AH_VM_BASE_IMAGE")
            .ok()
            .or_else(|| spec.base_image.clone())
            .unwrap_or_else(|| spec.vm_name.clone());
        let jti_prefix: String = spec.bootstrap_jti.chars().take(8).collect();
        let session_name = if spec.base_image.is_some() {
            spec.vm_name.clone()
        } else {
            format!("{}-s-{}", spec.vm_name, jti_prefix)
        };
        let opts = VmCreateOptions {
            name: Some(session_name.as_str()),
            image: image.as_str(),
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: Vec::new(),
            ssh_user: None,
            cloud_init: None,
        };
        let vm_id = self.orchestrator.create_vm_with_bootstrap(&opts, &payload).map_err(|e| {
            format!(
                "create_vm_with_bootstrap for session '{}': {e}",
                session_name
            )
        })?;
        if let Err(err) = self.orchestrator.start_vm(&vm_id) {
            let _ = self.orchestrator.delete_vm(&vm_id, true);
            return Err(format!("start_vm for session '{}': {err}", session_name));
        }
        remember_active_vm(&self.active_vms, spec, &vm_id)?;
        Ok(())
    }

    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        let Some(vm_id) = take_active_vm(&self.active_vms, spec)? else {
            return Ok(());
        };
        self.orchestrator
            .delete_vm(&vm_id, true)
            .map_err(|e| format!("delete Tart VM '{vm_id}' after session: {e}"))
    }
}

/// Production launcher for VM backends that accept cloud-init user-data.
///
/// QEMU/KVM uses this path on Linux. The launcher writes the Agent Harbor
/// bootstrap payload as cloud-init YAML, asks the backend to attach it through
/// its normal NoCloud mechanism, starts the VM, then tracks the backend VM id
/// so [`VmSessionLauncher::teardown`] can delete it after the REST handler
/// reaches a terminal session state.
pub struct CloudInitVmSessionLauncher {
    orchestrator: Arc<dyn VmOrchestrator>,
    active_vms: Mutex<HashMap<String, String>>,
}

impl CloudInitVmSessionLauncher {
    pub fn new(orchestrator: Arc<dyn VmOrchestrator>) -> Arc<Self> {
        Arc::new(Self {
            orchestrator,
            active_vms: Mutex::new(HashMap::new()),
        })
    }
}

#[async_trait]
impl VmSessionLauncher for CloudInitVmSessionLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        if !matches!(spec.vm_orchestrator.as_str(), "qemu" | "auto") {
            return Err(format!(
                "cloud-init VM launcher supports [\"qemu\", \"auto\"]; got '{}'",
                spec.vm_orchestrator
            ));
        }

        let payload =
            build_bootstrap_payload(spec, "agent", "break-glass (LR3 cloud-init VM launcher)");
        let user_data = render_cloud_init_yaml(&payload)
            .map_err(|e| format!("render cloud-init bootstrap for '{}': {e}", spec.vm_name))?;
        let temp = tempfile::tempdir().map_err(|e| {
            format!(
                "create temporary cloud-init dir for '{}': {e}",
                spec.vm_name
            )
        })?;
        let user_data_path = temp.path().join("user-data");
        fs::write(&user_data_path, user_data)
            .map_err(|e| format!("write cloud-init user-data for '{}': {e}", spec.vm_name))?;

        let image = std::env::var("AH_VM_BASE_IMAGE")
            .ok()
            .or_else(|| spec.base_image.clone())
            .unwrap_or_else(|| spec.vm_name.clone());
        let opts = VmCreateOptions {
            name: Some(spec.vm_name.as_str()),
            image: image.as_str(),
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: Vec::new(),
            ssh_user: Some("agent"),
            cloud_init: Some(user_data_path.as_path()),
        };
        let vm_id = self
            .orchestrator
            .create_vm(&opts)
            .map_err(|e| format!("create VM '{}' from image '{}': {e}", spec.vm_name, image))?;
        if let Err(err) = self.orchestrator.start_vm(&vm_id) {
            let _ = self.orchestrator.delete_vm(&vm_id, true);
            return Err(format!(
                "start VM '{}' for '{}': {err}",
                vm_id, spec.vm_name
            ));
        }
        remember_active_vm(&self.active_vms, spec, &vm_id)?;
        Ok(())
    }

    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        let Some(vm_id) = take_active_vm(&self.active_vms, spec)? else {
            return Ok(());
        };
        self.orchestrator
            .delete_vm(&vm_id, true)
            .map_err(|e| format!("delete VM '{vm_id}' after session: {e}"))
    }
}

fn build_bootstrap_payload(spec: &VmLaunchSpec, ssh_user: &str, purpose: &str) -> BootstrapPayload {
    let creator = CreatorCredential {
        ssh_authorized_key: String::new(),
        ssh_from_cidrs: vec![],
        ssh_user: ssh_user.to_string(),
        purpose: purpose.to_string(),
    };
    let enrollment = EnrollmentDetails {
        server_url: spec.server_url.clone(),
        // SC3: when the caller passes a separate `fleet_url`, the in-VM
        // enrollment daemon dials that endpoint for the QUIC channel.
        fleet_url: spec.fleet_url.clone(),
        server_spiffe_id: format!("spiffe://ah.local/ah/serve/{}", spec.vm_name),
        server_tls_pin_sha256: spec.server_ca_pin_sha256.clone(),
        method: EnrollmentMethod::JwtToken,
        token: Some(spec.bootstrap_jwt.clone()),
        token_jti: Some(spec.bootstrap_jti.clone()),
        token_expires_at: None,
        iid_attestor: None,
        feature_set_hint: vec![],
    };
    let project_id = spec.project_id.clone().unwrap_or_else(|| "ah-local-default".to_string());
    BootstrapPayload::new(
        &spec.vm_name,
        &spec.tenant_id,
        &project_id,
        creator,
        enrollment,
    )
}

fn active_vm_key(spec: &VmLaunchSpec) -> String {
    format!("{}:{}", spec.vm_name, spec.bootstrap_jti)
}

fn remember_active_vm(
    active_vms: &Mutex<HashMap<String, String>>,
    spec: &VmLaunchSpec,
    vm_id: &str,
) -> Result<(), String> {
    active_vms
        .lock()
        .map_err(|_| "active VM map lock poisoned".to_string())?
        .insert(active_vm_key(spec), vm_id.to_string());
    Ok(())
}

fn take_active_vm(
    active_vms: &Mutex<HashMap<String, String>>,
    spec: &VmLaunchSpec,
) -> Result<Option<String>, String> {
    Ok(active_vms
        .lock()
        .map_err(|_| "active VM map lock poisoned".to_string())?
        .remove(&active_vm_key(spec)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_vm::mock::MockVmOrchestrator;

    fn sample_spec() -> VmLaunchSpec {
        VmLaunchSpec {
            vm_orchestrator: "qemu".to_string(),
            vm_name: "ah-agent-test".to_string(),
            base_image: Some("ah-linux-nixos-24.11-agent-harbor:startingpoint-test".to_string()),
            bootstrap_jwt: "test-jwt".to_string(),
            bootstrap_jti: "test-jti-12345678".to_string(),
            server_url: "http://127.0.0.1:41029".to_string(),
            fleet_url: Some("https://127.0.0.1:34160".to_string()),
            server_ca_pin_sha256: String::new(),
            tenant_id: "00000000-0000-0000-0000-000000000000".to_string(),
            project_id: Some("ah-local-default".to_string()),
        }
    }

    #[tokio::test]
    async fn cloud_init_launcher_uses_base_image_identity_and_teardown() {
        let image = "ah-linux-nixos-24.11-agent-harbor:startingpoint-test";
        let mock = Arc::new(MockVmOrchestrator::new().with_image(image));
        let orchestrator: Arc<dyn VmOrchestrator> = mock.clone();
        let launcher = CloudInitVmSessionLauncher::new(orchestrator);
        let spec = sample_spec();

        launcher.launch(&spec).await.expect("launch through mock");

        let create_calls = mock.calls_for("create_vm");
        assert_eq!(create_calls.len(), 1, "one VM should be created");
        let create_args = &create_calls[0].args;
        assert!(
            create_args.iter().any(|arg| arg == &format!("image={image}")),
            "create_vm must use the Layer-4 base image, got {create_args:?}"
        );
        assert!(
            create_args.iter().any(|arg| arg == "name=ah-agent-test"),
            "create_vm must preserve the executor identity as VM name, got {create_args:?}"
        );
        assert!(
            create_args.iter().any(|arg| arg == "ssh_user=agent"),
            "cloud-init VM sessions should use the Linux project image user, got {create_args:?}"
        );
        assert!(
            create_args
                .iter()
                .any(|arg| arg.starts_with("cloud_init=") && arg != "cloud_init=<none>"),
            "cloud-init bootstrap carrier must be supplied, got {create_args:?}"
        );

        let start_calls = mock.calls_for("start_vm");
        assert_eq!(start_calls.len(), 1, "created VM should be started");
        let backend_vm_id = start_calls[0].args[0].clone();

        launcher.teardown(&spec).await.expect("teardown through mock");

        let delete_calls = mock.calls_for("delete_vm");
        assert_eq!(
            delete_calls.len(),
            1,
            "terminal sessions should delete the VM"
        );
        assert_eq!(delete_calls[0].args[0], backend_vm_id);
        assert!(
            delete_calls[0].args.iter().any(|arg| arg == "force=true"),
            "teardown should force-delete the created VM, got {:?}",
            delete_calls[0].args
        );
    }

    #[test]
    fn bootstrap_payload_identity_is_not_base_image() {
        let spec = sample_spec();
        let payload = build_bootstrap_payload(&spec, "ah", "test purpose");

        assert_eq!(payload.vm_id, "ah-agent-test");
        assert_eq!(
            payload.enrollment.token.as_deref(),
            Some("test-jwt"),
            "bootstrap payload must carry the minted token"
        );
        assert_eq!(
            payload.enrollment.fleet_url.as_deref(),
            Some("https://127.0.0.1:34160")
        );
    }
}
