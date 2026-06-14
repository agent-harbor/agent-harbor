// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GCP Compute Engine adapter — see crate-level docs.

use std::path::Path;

use ah_cloud_bootstrap::{BootstrapPayload, Platform, RenderContext};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
};

use crate::CloudOrchestrator;
use crate::carrier::{BootstrapCarrier, choose_carrier};

/// Placeholder GCP orchestrator. The real one is implemented in
/// commit 3; this stub exists so the crate compiles before that lands.
pub struct GcpComputeOrchestrator {
    project: String,
    zone: String,
}

impl GcpComputeOrchestrator {
    /// Construct with the target project + zone.
    pub fn new(project: impl Into<String>, zone: impl Into<String>) -> Self {
        Self {
            project: project.into(),
            zone: zone.into(),
        }
    }

    /// Discovered project, e.g. `"agent-harbor-public"`.
    pub fn project(&self) -> &str {
        &self.project
    }

    /// Configured zone (`"us-central1-a"`).
    pub fn zone(&self) -> &str {
        &self.zone
    }
}

impl VmOrchestrator for GcpComputeOrchestrator {
    fn id(&self) -> &'static str {
        "gcp-compute"
    }
    fn name(&self) -> &'static str {
        "GCP Compute Engine"
    }
    fn supported_platforms(&self) -> &'static [&'static str] {
        &["linux"]
    }
    fn is_available(&self) -> bool {
        true
    }
    fn list_images(&self) -> Result<Vec<String>, VmError> {
        Ok(vec![])
    }
    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        let payload = crate::aws::stub_bootstrap(opts);
        self.create_vm_with_bootstrap(opts, &payload)
    }
    fn start_vm(&self, _vm: &VmId) -> Result<(), VmError> {
        Err(VmError::NotAvailable(self.id()))
    }
    fn stop_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Err(VmError::NotAvailable(self.id()))
    }
    fn delete_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Err(VmError::NotAvailable(self.id()))
    }
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        Err(VmError::NotFound(vm.clone()))
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        Ok(vec![])
    }
    fn exec(&self, _vm: &VmId, _cmd: &[&str], _opts: &ExecOptions) -> Result<ExecResult, VmError> {
        Err(VmError::NotAvailable(self.id()))
    }
    fn copy_to_vm(&self, _vm: &VmId, _host_path: &Path, _guest_path: &str) -> Result<(), VmError> {
        Err(VmError::NotAvailable(self.id()))
    }
    fn copy_from_vm(
        &self,
        _vm: &VmId,
        _guest_path: &str,
        _host_path: &Path,
    ) -> Result<(), VmError> {
        Err(VmError::NotAvailable(self.id()))
    }
    fn ssh_endpoint(&self, _vm: &VmId) -> Result<SshEndpoint, VmError> {
        Err(VmError::NotAvailable(self.id()))
    }
}

impl CloudOrchestrator for GcpComputeOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "gcp-compute"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
    ) -> Result<VmId, VmError> {
        // Render the BI1 carrier just to confirm wire-shape conformance;
        // the real Compute Engine call lands in commit 3.
        let cp = choose_carrier(Platform::Gcp, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        match &cp.carrier {
            BootstrapCarrier::UserData { .. } => {}
            other => {
                return Err(VmError::OperationFailed(format!(
                    "GCP expects UserData carrier; got {:?}",
                    other
                )));
            }
        }
        let _ = (opts, &self.project, &self.zone);
        Err(VmError::NotAvailable(self.id()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_records_project_and_zone() {
        let orch = GcpComputeOrchestrator::new("ah-test", "us-central1-a");
        assert_eq!(orch.project(), "ah-test");
        assert_eq!(orch.zone(), "us-central1-a");
        assert_eq!(orch.id(), "gcp-compute");
    }
}
