// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A stateful cloud simulator: EC2 `RunInstances` / `TerminateInstances` /
//! `DescribeInstances` lifecycle, confined to the substrate boundary, with an
//! ordered call log so a scenario can prove "terminate strictly before the
//! replacement create" and "no duplicate side effects".
//!
//! Shared by the Task-Resource-Management M11 STONITH scenario
//! (`session_stonith_m11.rs`) and the substrate cases of the Agent Session
//! Supervision fence contract suite (`session_supervision_substrate_fence.rs`).
//! Like EC2, it gives every instance a new id (ids are never reused); a
//! create through the ledger dedupes by name and lease tag (native
//! idempotency), while [`StatefulCloud::run_named`] creates under any name, as
//! another owner can on EC2, where names are not unique. Every instance carries a
//! birth serial no other instance shares, which the inventory reports as its
//! creation identity, and [`StatefulCloud::vanish`] removes one the way a
//! crash and the provider's own clean-up would.

#![allow(dead_code)] // each test binary uses the part it needs

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

#[derive(Clone)]
struct SimInstance {
    vm_id: String,
    name: Option<String>,
    state: VmState,
    tags: BTreeMap<String, String>,
    /// The creation serial: no two instances share it, whatever they reuse.
    birth: u64,
}

pub struct StatefulCloud {
    cloud_id: &'static str,
    instances: Mutex<Vec<SimInstance>>,
    /// Ordered log of substrate mutations: `run:<vm>` / `terminate:<vm>`.
    call_log: Mutex<Vec<String>>,
    seq: Mutex<u64>,
}

impl StatefulCloud {
    pub fn new(cloud_id: &'static str) -> Arc<Self> {
        Arc::new(Self {
            cloud_id,
            instances: Mutex::new(Vec::new()),
            call_log: Mutex::new(Vec::new()),
            seq: Mutex::new(0),
        })
    }

    pub fn call_log(&self) -> Vec<String> {
        self.call_log.lock().unwrap().clone()
    }

    /// The next instance id and its birth serial.
    fn next_vm_id(&self) -> (String, u64) {
        let mut s = self.seq.lock().unwrap();
        *s += 1;
        (format!("i-{}-{:04}", self.cloud_id, *s), *s)
    }

    /// The birth serial of the instance listed under `vm_id`, `None` when none
    /// is listed: the inventory as an observer reads it, beside any
    /// controller.
    pub fn birth_of(&self, vm_id: &str) -> Option<u64> {
        let rs = self.instances.lock().unwrap();
        rs.iter().find(|r| r.vm_id == vm_id).map(|r| r.birth)
    }

    /// The name the instance listed under `vm_id` runs under, as
    /// `DescribeInstances` reports it.
    pub fn name_of(&self, vm_id: &str) -> Option<String> {
        let rs = self.instances.lock().unwrap();
        rs.iter().find(|r| r.vm_id == vm_id).map(|r| sim_vm_info(r).name)
    }

    /// `RunInstances` by someone other than AH's ledger (another owner, a
    /// console): a new instance named `name`, with no AH tags, logged as
    /// `run:<vm>`. EC2 does not keep names unique, so it is created even
    /// when the name is taken. Its id and birth serial.
    pub fn run_named(&self, name: &str) -> (String, u64) {
        let (vm_id, birth) = self.next_vm_id();
        self.instances.lock().unwrap().push(SimInstance {
            vm_id: vm_id.clone(),
            name: Some(name.to_string()),
            state: VmState::Running,
            tags: BTreeMap::new(),
            birth,
        });
        self.call_log.lock().unwrap().push(format!("run:{vm_id}"));
        (vm_id, birth)
    }

    /// Remove `vm_id` as a crash and the provider's own clean-up would,
    /// outside every AH path; logged as `vanish:<vm>`. `false` when no such
    /// instance is listed.
    pub fn vanish(&self, vm_id: &str) -> bool {
        let mut rs = self.instances.lock().unwrap();
        let Some(pos) = rs.iter().position(|r| r.vm_id == vm_id) else {
            return false;
        };
        rs.remove(pos);
        self.call_log.lock().unwrap().push(format!("vanish:{vm_id}"));
        true
    }
}

fn sim_vm_info(r: &SimInstance) -> VmInfo {
    let (id, state) = (r.vm_id.as_str(), r.state);
    VmInfo {
        id: id.to_string(),
        // The name the instance was created under, as DescribeInstances
        // reports its `Name` tag; the id when it was created without one.
        name: r.name.clone().unwrap_or_else(|| id.to_string()),
        state,
        arch: Some("x86_64".to_string()),
        os: Some("linux".to_string()),
        ssh_endpoint: None,
    }
}

impl VmOrchestrator for StatefulCloud {
    fn id(&self) -> &'static str {
        self.cloud_id
    }
    fn name(&self) -> &'static str {
        "M11 stateful cloud simulator"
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
        Err(VmError::NotAvailable(self.cloud_id))
    }
    fn start_vm(&self, _vm: &VmId) -> Result<(), VmError> {
        Ok(())
    }
    fn stop_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Ok(())
    }
    // TerminateInstances: remove the instance and log it. Idempotent — a repeat
    // (already gone) is a NotFound, which the worker treats as success-equivalent.
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let mut rs = self.instances.lock().unwrap();
        if let Some(pos) = rs.iter().position(|r| &r.vm_id == vm) {
            rs.remove(pos);
            self.call_log.lock().unwrap().push(format!("terminate:{vm}"));
            Ok(())
        } else {
            Err(VmError::NotFound(vm.clone()))
        }
    }
    // DescribeInstances (single).
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        let rs = self.instances.lock().unwrap();
        match rs.iter().find(|r| &r.vm_id == vm) {
            Some(r) => Ok(sim_vm_info(r)),
            None => Err(VmError::NotFound(vm.clone())),
        }
    }
    // DescribeInstances (all).
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        Ok(self.instances.lock().unwrap().iter().map(sim_vm_info).collect())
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

impl CloudOrchestrator for StatefulCloud {
    fn cloud_id(&self) -> &'static str {
        self.cloud_id
    }
    // RunInstances: create a new instance, dedupe by deterministic name and by the
    // durable ah-lease-id tag (native-idempotency), and log the run.
    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        _b: &ah_cloud_bootstrap::BootstrapPayload,
        tags: &BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        let want_name = opts.name.map(str::to_string);
        {
            let rs = self.instances.lock().unwrap();
            if let Some(name) = want_name.as_ref() {
                if let Some(existing) = rs.iter().find(|r| r.name.as_deref() == Some(name)) {
                    return Ok(existing.vm_id.clone());
                }
            }
            if let Some(lease_id) = tags.get("ah-lease-id") {
                if let Some(existing) =
                    rs.iter().find(|r| r.tags.get("ah-lease-id") == Some(lease_id))
                {
                    return Ok(existing.vm_id.clone());
                }
            }
        }
        let (vm_id, birth) = self.next_vm_id();
        self.instances.lock().unwrap().push(SimInstance {
            vm_id: vm_id.clone(),
            name: want_name,
            state: VmState::Running,
            tags: tags.clone(),
            birth,
        });
        self.call_log.lock().unwrap().push(format!("run:{vm_id}"));
        Ok(vm_id)
    }

    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        Ok(self
            .instances
            .lock()
            .unwrap()
            .iter()
            .filter(|r| filter.tags.iter().all(|(k, v)| r.tags.get(k) == Some(v)))
            .map(|r| TaggedResource {
                vm_id: r.vm_id.clone(),
                cloud_resource_uri: Some(format!("sim://{}/{}", self.cloud_id, r.vm_id)),
                state: r.state,
                tags: r.tags.clone(),
                session_group_id: None,
                created_at: None,
            })
            .collect())
    }
}
