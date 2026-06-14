// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Generic OpenStack adapter — see crate-level docs.

use std::path::Path;

use ah_cloud_bootstrap::{BootstrapPayload, Platform, RenderContext};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
};

use crate::CloudOrchestrator;
use crate::carrier::{BootstrapCarrier, choose_carrier};

/// Placeholder OpenStack orchestrator. Real implementation lands in commit 5.
pub struct OpenStackOrchestrator {
    auth_url: String,
    project: String,
    username: String,
    password: String,
    region: String,
}

impl OpenStackOrchestrator {
    /// Construct from Keystone v3 credentials.
    pub fn new(
        auth_url: impl Into<String>,
        project: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
        region: impl Into<String>,
    ) -> Self {
        Self {
            auth_url: auth_url.into(),
            project: project.into(),
            username: username.into(),
            password: password.into(),
            region: region.into(),
        }
    }

    /// Configured Keystone auth URL.
    pub fn auth_url(&self) -> &str {
        &self.auth_url
    }

    /// Project.
    pub fn project(&self) -> &str {
        &self.project
    }

    /// Region.
    pub fn region(&self) -> &str {
        &self.region
    }
}

impl VmOrchestrator for OpenStackOrchestrator {
    fn id(&self) -> &'static str {
        "openstack"
    }
    fn name(&self) -> &'static str {
        "OpenStack"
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

impl CloudOrchestrator for OpenStackOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "openstack"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
    ) -> Result<VmId, VmError> {
        let cp = choose_carrier(Platform::OpenStack, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        match &cp.carrier {
            BootstrapCarrier::UserData { .. } => {}
            other => {
                return Err(VmError::OperationFailed(format!(
                    "OpenStack expects UserData carrier; got {:?}",
                    other
                )));
            }
        }
        let _ = (
            opts,
            &self.auth_url,
            &self.project,
            &self.username,
            &self.password,
            &self.region,
        );
        Err(VmError::NotAvailable(self.id()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_records_auth_url_and_project() {
        let orch = OpenStackOrchestrator::new("https://k", "p", "u", "pw", "RegionOne");
        assert_eq!(orch.auth_url(), "https://k");
        assert_eq!(orch.project(), "p");
        assert_eq!(orch.region(), "RegionOne");
        assert_eq!(orch.id(), "openstack");
    }
}
