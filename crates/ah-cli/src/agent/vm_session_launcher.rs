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

use std::sync::Arc;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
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
}

impl TartVmSessionLauncher {
    /// Build a launcher around the supplied [`TartOrchestrator`]. The
    /// daemon passes the same handle to its other VM-management code
    /// paths so the bootstrap share's tempdir survives across the
    /// VM's lifetime.
    pub fn new(orchestrator: Arc<TartOrchestrator>) -> Arc<Self> {
        Arc::new(Self { orchestrator })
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

        // (1) Build the BI1 BootstrapPayload using the JWT the handler
        //     minted on the live token issuer.
        let creator = CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "admin".to_string(),
            purpose: "break-glass (LR3 production launcher)".to_string(),
        };
        let enrollment = EnrollmentDetails {
            server_url: spec.server_url.clone(),
            // SC3: when the caller passes a separate `fleet_url`, the
            // in-VM enrollment daemon dials that endpoint for the QUIC
            // channel (REST + QUIC are not co-located in the
            // consolidated `ah server start`: REST runs on TCP and
            // fleet QUIC on UDP, typically at the same host but
            // different ports). `None` keeps the legacy behavior of
            // dialing `server_url` for both.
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
        let payload = BootstrapPayload::new(
            &spec.vm_name,
            &spec.tenant_id,
            &project_id,
            creator,
            enrollment,
        );

        // (2) + (3) Create the VM with the bootstrap share attached,
        //     then start it. `spec.vm_name` is interpreted as the BASE
        //     image (must already exist as a prepared Tart image with
        //     the LaunchDaemons installed); the launcher clones it to
        //     a session-unique target so multiple sessions can share
        //     one base. The session name is `<base>-s-<jti-prefix>`
        //     which fits within Tart's name length and remains debuggable.
        //
        //     If `AH_VM_BASE_IMAGE` is set in the env, that overrides
        //     `spec.vm_name` as the source — keeping the request shape
        //     stable for callers that don't know which base to use.
        let image = std::env::var("AH_VM_BASE_IMAGE").unwrap_or_else(|_| spec.vm_name.clone());
        let jti_prefix: String = spec.bootstrap_jti.chars().take(8).collect();
        let session_name = format!("{}-s-{}", spec.vm_name, jti_prefix);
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
        self.orchestrator
            .start_vm(&vm_id)
            .map_err(|e| format!("start_vm for session '{}': {e}", session_name))?;
        Ok(())
    }
}
