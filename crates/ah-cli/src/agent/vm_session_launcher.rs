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

/// Default base-image name when `AH_VM_BASE_IMAGE` isn't set. Matches
/// the LR3 dev image produced by `scripts/dev-vm/build-tart-image.sh`.
const DEFAULT_BASE_IMAGE: &str = "ah-test-runner-macos-v2";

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

    fn base_image() -> String {
        std::env::var("AH_VM_BASE_IMAGE").unwrap_or_else(|_| DEFAULT_BASE_IMAGE.to_string())
    }
}

#[async_trait]
impl VmSessionLauncher for TartVmSessionLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        if spec.vm_orchestrator != "tart" && spec.vm_orchestrator != "auto" {
            return Err(format!(
                "LR3 production launcher supports tart only; got '{}' (other backends \
                 land in a follow-up milestone)",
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
        //     then start it. `create_vm_with_bootstrap` runs both the
        //     `tart create` and the `stage_bootstrap_share` step in
        //     one go; we drive `start_vm` separately so failures at
        //     each stage report distinct error messages.
        let image = Self::base_image();
        let name_owned = spec.vm_name.clone();
        let opts = VmCreateOptions {
            name: Some(name_owned.as_str()),
            image: image.as_str(),
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: Vec::new(),
            cloud_init: None,
        };
        let vm_id = self
            .orchestrator
            .create_vm_with_bootstrap(&opts, &payload)
            .map_err(|e| format!("create_vm_with_bootstrap for '{}': {e}", spec.vm_name))?;
        self.orchestrator
            .start_vm(&vm_id)
            .map_err(|e| format!("start_vm for '{}': {e}", spec.vm_name))?;
        Ok(())
    }
}
