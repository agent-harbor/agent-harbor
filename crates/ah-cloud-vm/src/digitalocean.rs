// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! DigitalOcean adapter — see crate-level docs.

use std::path::Path;

use ah_cloud_bootstrap::{BootstrapPayload, Platform, RenderContext};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
};

use crate::CloudOrchestrator;
use crate::carrier::{BootstrapCarrier, choose_carrier};

/// Placeholder DigitalOcean orchestrator. Real implementation lands in commit 4.
pub struct DigitalOceanOrchestrator {
    api_token: String,
    region: String,
}

impl DigitalOceanOrchestrator {
    /// Construct with API token + region (e.g. `"nyc3"`, `"sfo3"`, `"fra1"`).
    pub fn new(api_token: impl Into<String>, region: impl Into<String>) -> Self {
        Self {
            api_token: api_token.into(),
            region: region.into(),
        }
    }

    /// Region.
    pub fn region(&self) -> &str {
        &self.region
    }
}

impl VmOrchestrator for DigitalOceanOrchestrator {
    fn id(&self) -> &'static str {
        "digitalocean"
    }
    fn name(&self) -> &'static str {
        "DigitalOcean"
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

impl CloudOrchestrator for DigitalOceanOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "digitalocean"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
    ) -> Result<VmId, VmError> {
        let cp = choose_carrier(Platform::DigitalOcean, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        match &cp.carrier {
            BootstrapCarrier::UserData { .. } => {}
            other => {
                return Err(VmError::OperationFailed(format!(
                    "DigitalOcean expects UserData carrier; got {:?}",
                    other
                )));
            }
        }
        let _ = (opts, &self.api_token, &self.region);
        Err(VmError::NotAvailable(self.id()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_records_region() {
        let orch = DigitalOceanOrchestrator::new("tok", "nyc3");
        assert_eq!(orch.region(), "nyc3");
        assert_eq!(orch.id(), "digitalocean");
    }
}
