// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Microsoft Azure VM adapter — see crate-level docs.

use std::path::Path;

use ah_cloud_bootstrap::{BootstrapPayload, Platform, RenderContext};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
};

use crate::CloudOrchestrator;
use crate::carrier::{BootstrapCarrier, choose_carrier};

/// Placeholder Azure VM orchestrator. Real implementation lands in commit 3.
pub struct AzureVmOrchestrator {
    subscription_id: String,
    resource_group: String,
    location: String,
}

impl AzureVmOrchestrator {
    /// Construct with subscription + resource-group + location.
    pub fn new(
        subscription_id: impl Into<String>,
        resource_group: impl Into<String>,
        location: impl Into<String>,
    ) -> Self {
        Self {
            subscription_id: subscription_id.into(),
            resource_group: resource_group.into(),
            location: location.into(),
        }
    }

    /// Subscription id.
    pub fn subscription_id(&self) -> &str {
        &self.subscription_id
    }

    /// Resource group.
    pub fn resource_group(&self) -> &str {
        &self.resource_group
    }

    /// Configured location (region).
    pub fn location(&self) -> &str {
        &self.location
    }
}

impl VmOrchestrator for AzureVmOrchestrator {
    fn id(&self) -> &'static str {
        "azure-vm"
    }
    fn name(&self) -> &'static str {
        "Azure Virtual Machines"
    }
    fn supported_platforms(&self) -> &'static [&'static str] {
        &["linux", "windows"]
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

impl CloudOrchestrator for AzureVmOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "azure-vm"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
    ) -> Result<VmId, VmError> {
        let cp = choose_carrier(Platform::Azure, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        match &cp.carrier {
            BootstrapCarrier::UserData { .. } => {}
            other => {
                return Err(VmError::OperationFailed(format!(
                    "Azure expects UserData carrier; got {:?}",
                    other
                )));
            }
        }
        let _ = (
            opts,
            &self.subscription_id,
            &self.resource_group,
            &self.location,
        );
        Err(VmError::NotAvailable(self.id()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_records_subscription_and_rg() {
        let orch = AzureVmOrchestrator::new("sub-1", "rg-1", "eastus");
        assert_eq!(orch.subscription_id(), "sub-1");
        assert_eq!(orch.resource_group(), "rg-1");
        assert_eq!(orch.location(), "eastus");
        assert_eq!(orch.id(), "azure-vm");
    }
}
