// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-process substrate mock orchestrator for the M8 fault-injection gates.
//!
//! This is the in-process equivalent of `tests/mock-cloud/` (Moto + wiremock):
//! it gives the REAL operations worker and the REAL reconciler a genuine
//! `CloudOrchestrator` to drive — `create_vm_with_bootstrap` actually stamps the
//! lease/owner tags onto the created resource and dedupes on the deterministic
//! name (so a retry of the same op is a provider no-op), and `list_tagged`
//! returns the tag-filtered inventory the reconciler diffs against the leases.
//!
//! The mock is NOT a stub for the property under test: each gate asserts the
//! REAL store/worker/reconciler behaviour; the mock only stands in for the cloud
//! API surface so no real provider bill is incurred inside the VM.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

const LEASE_ID_KEY: &str = "ah-lease-id";

#[derive(Clone)]
struct MockResource {
    vm_id: String,
    name: Option<String>,
    state: VmState,
    tags: BTreeMap<String, String>,
    created_at: Option<String>,
}

/// A deterministic substrate mock that genuinely dedupes creates by the
/// idempotency-derived name AND by the `ah-lease-id` tag, and records every
/// create/delete so a scenario can assert "exactly one instance / no leak".
pub struct MockCloud {
    cloud_id: &'static str,
    resources: Mutex<Vec<MockResource>>,
    /// Total number of create CALLS that resulted in a NEW resource (a deduped
    /// retry does not increment this). A scenario asserts this is exactly 1.
    creates: Mutex<u64>,
    deletes: Mutex<Vec<String>>,
    /// When set, the next create returns `StateUnknown` (an ambiguous timeout):
    /// the provider may or may not have created the resource. We model the
    /// "created but the response was lost" hazard by creating the resource AND
    /// returning the error, so the reconciler's adopt-by-tag is what resolves it.
    next_create_is_lost_response: Mutex<bool>,
    seq: Mutex<u64>,
}

impl MockCloud {
    pub fn new(cloud_id: &'static str) -> Arc<Self> {
        Arc::new(Self {
            cloud_id,
            resources: Mutex::new(Vec::new()),
            creates: Mutex::new(0),
            deletes: Mutex::new(Vec::new()),
            next_create_is_lost_response: Mutex::new(false),
            seq: Mutex::new(0),
        })
    }

    /// Arm the "provider created the resource but the HTTP response was lost"
    /// fault for the next create call.
    pub fn arm_lost_create_response(&self) {
        *self.next_create_is_lost_response.lock().unwrap() = true;
    }

    /// Number of resources currently tracked by the substrate.
    pub fn live_count(&self) -> usize {
        self.resources.lock().unwrap().len()
    }

    /// Number of distinct create operations that produced a NEW resource.
    pub fn create_count(&self) -> u64 {
        *self.creates.lock().unwrap()
    }

    pub fn deleted(&self) -> Vec<String> {
        self.deletes.lock().unwrap().clone()
    }

    pub fn present(&self, vm_id: &str) -> bool {
        self.resources.lock().unwrap().iter().any(|r| r.vm_id == vm_id)
    }

    /// Seed an owner-tagged resource directly (used to model a resource that
    /// already exists from before a DB restore / partition).
    pub fn seed(&self, vm_id: &str, tags: BTreeMap<String, String>, created_at: Option<&str>) {
        self.resources.lock().unwrap().push(MockResource {
            vm_id: vm_id.to_string(),
            name: Some(vm_id.to_string()),
            state: VmState::Running,
            tags,
            created_at: created_at.map(str::to_string),
        });
    }

    fn next_vm_id(&self) -> String {
        let mut seq = self.seq.lock().unwrap();
        *seq += 1;
        format!("{}-vm-{}", self.cloud_id, *seq)
    }
}

fn vm_info(id: &str, state: VmState) -> VmInfo {
    VmInfo {
        id: id.to_string(),
        name: id.to_string(),
        state,
        arch: Some("x86_64".to_string()),
        os: Some("linux".to_string()),
        ssh_endpoint: None,
    }
}

impl VmOrchestrator for MockCloud {
    fn id(&self) -> &'static str {
        self.cloud_id
    }
    fn name(&self) -> &'static str {
        "M8 fault-injection substrate mock"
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
    fn create_vm(&self, _opts: &VmCreateOptions) -> Result<VmId, VmError> {
        // The worker always goes through create_vm_with_bootstrap /
        // create_vm_with_idempotency; the bare path is unused here.
        Err(VmError::NotAvailable(self.cloud_id))
    }
    fn start_vm(&self, _vm: &VmId) -> Result<(), VmError> {
        Ok(())
    }
    fn stop_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Ok(())
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        self.deletes.lock().unwrap().push(vm.clone());
        let mut rs = self.resources.lock().unwrap();
        if let Some(pos) = rs.iter().position(|r| &r.vm_id == vm) {
            rs.remove(pos);
            Ok(())
        } else {
            // Idempotent delete: already gone is success-equivalent for the
            // confirm-gone path.
            Err(VmError::NotFound(vm.clone()))
        }
    }
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        if self.present(vm) {
            Ok(vm_info(vm, VmState::Running))
        } else {
            Err(VmError::NotFound(vm.clone()))
        }
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        Ok(self
            .resources
            .lock()
            .unwrap()
            .iter()
            .map(|r| vm_info(&r.vm_id, r.state))
            .collect())
    }
    fn exec(&self, _vm: &VmId, _cmd: &[&str], _o: &ExecOptions) -> Result<ExecResult, VmError> {
        Ok(ExecResult {
            exit_code: 0,
            stdout: vec![],
            stderr: vec![],
        })
    }
    fn copy_to_vm(&self, _v: &VmId, _h: &std::path::Path, _g: &str) -> Result<(), VmError> {
        Ok(())
    }
    fn copy_from_vm(&self, _v: &VmId, _g: &str, _h: &std::path::Path) -> Result<(), VmError> {
        Ok(())
    }
    fn ssh_endpoint(&self, _v: &VmId) -> Result<SshEndpoint, VmError> {
        Err(VmError::NotAvailable(self.cloud_id))
    }
}

impl CloudOrchestrator for MockCloud {
    fn cloud_id(&self) -> &'static str {
        self.cloud_id
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        _b: &ah_cloud_bootstrap::BootstrapPayload,
        tags: &BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        // Deterministic dedupe by the create name (the worker passes the
        // idempotency-derived deterministic name through opts.name): a second
        // create with the same name returns the SAME resource — a provider
        // no-op, exactly the native-idempotency guarantee.
        let want_name = opts.name.map(str::to_string);
        {
            let rs = self.resources.lock().unwrap();
            if let Some(name) = want_name.as_ref() {
                if let Some(existing) = rs.iter().find(|r| r.name.as_deref() == Some(name)) {
                    return Ok(existing.vm_id.clone());
                }
            }
        }
        // Also dedupe by the durable ah-lease-id tag (adopt-by-tag at the
        // provider layer), so a retry that lost its deterministic name still
        // collides on the lease tag.
        if let Some(lease_id) = tags.get(LEASE_ID_KEY) {
            let rs = self.resources.lock().unwrap();
            if let Some(existing) =
                rs.iter().find(|r| r.tags.get(LEASE_ID_KEY) == Some(lease_id))
            {
                return Ok(existing.vm_id.clone());
            }
        }

        let vm_id = self.next_vm_id();
        let now = ah_local_db::instance_leases::now_iso8601_pub();
        self.resources.lock().unwrap().push(MockResource {
            vm_id: vm_id.clone(),
            name: want_name,
            state: VmState::Running,
            tags: tags.clone(),
            created_at: Some(now),
        });
        *self.creates.lock().unwrap() += 1;

        // Model the lost-response hazard: the resource exists, but the provider
        // call appears to time out. The worker marks the op `uncertain`; the
        // reconciler adopts the resource by tag (never a blind re-create).
        if *self.next_create_is_lost_response.lock().unwrap() {
            *self.next_create_is_lost_response.lock().unwrap() = false;
            return Err(VmError::StateUnknown(
                "create succeeded but the response was lost (modelled)".to_string(),
            ));
        }
        Ok(vm_id)
    }

    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        Ok(self
            .resources
            .lock()
            .unwrap()
            .iter()
            .filter(|r| filter.tags.iter().all(|(k, v)| r.tags.get(k) == Some(v)))
            .map(|r| TaggedResource {
                vm_id: r.vm_id.clone(),
                cloud_resource_uri: Some(format!("mock://{}/{}", self.cloud_id, r.vm_id)),
                state: r.state,
                tags: r.tags.clone(),
                session_group_id: None,
                created_at: r.created_at.clone(),
            })
            .collect())
    }
}
