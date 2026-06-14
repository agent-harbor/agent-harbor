// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Oracle Cloud Infrastructure (OCI) Compute adapter — see crate-level docs.

use std::path::Path;

use ah_cloud_bootstrap::{BootstrapPayload, Platform, RenderContext};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
};

use crate::CloudOrchestrator;
use crate::carrier::{BootstrapCarrier, choose_carrier};

/// Placeholder OCI orchestrator. Real implementation lands in commit 4.
pub struct OciComputeOrchestrator {
    tenancy_ocid: String,
    compartment_ocid: String,
    region: String,
}

impl OciComputeOrchestrator {
    /// Construct with tenancy + compartment + region.
    pub fn new(
        tenancy_ocid: impl Into<String>,
        compartment_ocid: impl Into<String>,
        region: impl Into<String>,
    ) -> Self {
        Self {
            tenancy_ocid: tenancy_ocid.into(),
            compartment_ocid: compartment_ocid.into(),
            region: region.into(),
        }
    }

    /// Tenancy OCID.
    pub fn tenancy_ocid(&self) -> &str {
        &self.tenancy_ocid
    }

    /// Compartment OCID.
    pub fn compartment_ocid(&self) -> &str {
        &self.compartment_ocid
    }

    /// Configured region.
    pub fn region(&self) -> &str {
        &self.region
    }
}

impl VmOrchestrator for OciComputeOrchestrator {
    fn id(&self) -> &'static str {
        "oci-compute"
    }
    fn name(&self) -> &'static str {
        "Oracle Cloud Infrastructure Compute"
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

impl CloudOrchestrator for OciComputeOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "oci-compute"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
    ) -> Result<VmId, VmError> {
        let cp = choose_carrier(Platform::Oci, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        match &cp.carrier {
            BootstrapCarrier::UserData { .. } => {}
            other => {
                return Err(VmError::OperationFailed(format!(
                    "OCI expects UserData carrier; got {:?}",
                    other
                )));
            }
        }
        let _ = (
            opts,
            &self.tenancy_ocid,
            &self.compartment_ocid,
            &self.region,
        );
        Err(VmError::NotAvailable(self.id()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_records_ocids_and_region() {
        let orch = OciComputeOrchestrator::new("ten", "comp", "uk-london-1");
        assert_eq!(orch.region(), "uk-london-1");
        assert_eq!(orch.tenancy_ocid(), "ten");
        assert_eq!(orch.compartment_ocid(), "comp");
        assert_eq!(orch.id(), "oci-compute");
    }
}
