// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! KubeVirt adapter (true VMs on Kubernetes).
//!
//! Sister to [`crate::kubernetes`]: where the `kube-pod` adapter
//! launches a plain Pod for the SC10-style devcontainer-in-cluster
//! execution model, this adapter posts a KubeVirt
//! `VirtualMachineInstance` (VMI) resource — the cluster's KubeVirt
//! operator then schedules a real virtualization-backed VM (KVM under
//! the hood, exposed as a libvirt domain inside the `virt-launcher`
//! pod).
//!
//! API surface:
//!
//! ```text
//! POST /apis/kubevirt.io/v1/namespaces/<ns>/virtualmachineinstances
//! DELETE /apis/kubevirt.io/v1/namespaces/<ns>/virtualmachineinstances/<name>
//! ```
//!
//! Bootstrap shipping:
//!
//! - The same BI1 [`Platform::KubeVirt`] carrier the `kube-pod`
//!   adapter uses: a `Secret` whose `userdata` key holds the base64
//!   of the canonical cloud-init NoCloud `user-data` document.
//! - The VMI spec references the Secret via a
//!   `cloudInitNoCloud.userDataSecretRef`. KubeVirt's `cloud-init`
//!   helper inside the guest reads it via the NoCloud datasource on
//!   first boot — the canonical, vendor-blessed path (much smaller
//!   surface than the env-carrier hack the `kube-pod` adapter uses).
//! - Image source: a KubeVirt `containerDisk` referencing
//!   `ghcr.io/agent-harbor/cloud-vm-base-<arch>` (per
//!   Cloud-VM-Base-Images.md §4 row "Kubernetes"). The same image
//!   the OCI registry holds — KubeVirt's CDI re-uses the layer cache.
//!
//! Differences vs [`crate::kubernetes`]:
//!
//! - True VM (full guest kernel, KVM-accelerated where supported),
//!   not just a containerised user-space process. The trace-replay
//!   stack the agent-harbor pipeline needs (perf-counters, rr) is
//!   only viable here, not under the plain Pod path.
//! - Lifecycle has explicit `start_vm` / `stop_vm` via subresource
//!   actions (KubeVirt distinguishes the persistent `VirtualMachine`
//!   from the running `VirtualMachineInstance`). For SC14 we ship
//!   the VMI path directly — every create yields a running VMI —
//!   so `start_vm` is a no-op (KubeVirt auto-starts VMIs at create
//!   time) and `stop_vm` deletes the VMI.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use ah_cloud_bootstrap::{BootstrapPayload, Platform, RenderContext};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};
use serde_json::json;

use crate::CloudOrchestrator;
use crate::carrier::{BootstrapCarrier, choose_carrier};

/// SC29 (AF 2.2): how the orchestrator materializes a guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KubeVirtCreateMode {
    /// SC14 default — POST a `VirtualMachineInstance` directly. The VMI
    /// is the running entity; `stop_vm` deletes it (no graceful stop).
    #[default]
    Vmi,
    /// POST a persistent `VirtualMachine` (`spec.running = true`) that
    /// owns a VMI template. `stop_vm` patches `spec.running = false`
    /// (graceful shutdown, VM resource retained) and `start_vm` patches
    /// it back to `true`; `delete_vm` removes the parent VM, which
    /// garbage-collects its VMI.
    VirtualMachine,
}

/// Configuration for the KubeVirt orchestrator.
#[derive(Debug, Clone)]
pub struct KubeVirtConfig {
    /// API server URL (e.g. `https://10.0.0.1:6443`).
    pub api_server: String,
    /// Namespace VMIs land in.
    pub namespace: String,
    /// Bearer token for the API server (in-cluster: the SA token).
    pub bearer_token: Option<String>,
    /// Default container-disk image. The image must follow KubeVirt's
    /// `containerDisk` layout (a tiny OCI image whose first layer is a
    /// qcow2 at `/disk/`).
    pub default_image: String,
    /// vCPU count default.
    pub default_cpus: u32,
    /// Memory default (Mi).
    pub default_memory_mi: u32,
    /// SC29 (AF 2.2): VMI-only vs VirtualMachine + VMI split.
    pub create_mode: KubeVirtCreateMode,
}

impl KubeVirtConfig {
    /// Build with defaults.
    pub fn new(api_server: impl Into<String>, namespace: impl Into<String>) -> Self {
        Self {
            api_server: api_server.into(),
            namespace: namespace.into(),
            bearer_token: None,
            default_image: "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable".to_string(),
            default_cpus: 2,
            default_memory_mi: 2048,
            create_mode: KubeVirtCreateMode::Vmi,
        }
    }
}

/// KubeVirt orchestrator.
pub struct KubeVirtOrchestrator {
    config: KubeVirtConfig,
    http: reqwest::blocking::Client,
    cache: Mutex<HashMap<String, CachedVmi>>,
}

#[derive(Debug, Clone)]
struct CachedVmi {
    state: VmState,
    name: String,
    #[allow(dead_code)]
    image: String,
}

impl KubeVirtOrchestrator {
    /// Construct from a config.
    pub fn new(config: KubeVirtConfig) -> Self {
        let http = reqwest::blocking::Client::builder()
            .danger_accept_invalid_certs(true) // in-cluster SA cert pin is set by callers
            .timeout(Duration::from_secs(30))
            .build()
            .expect("build http client");
        Self {
            config,
            http,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Configured namespace.
    pub fn namespace(&self) -> &str {
        &self.config.namespace
    }

    /// Configured API server.
    pub fn api_server(&self) -> &str {
        &self.config.api_server
    }

    fn vmis_url(&self, name: Option<&str>) -> String {
        let base = format!(
            "{}/apis/kubevirt.io/v1/namespaces/{}/virtualmachineinstances",
            self.config.api_server.trim_end_matches('/'),
            self.config.namespace
        );
        if let Some(n) = name {
            format!("{base}/{n}")
        } else {
            base
        }
    }

    fn virtualmachines_url(&self, name: Option<&str>) -> String {
        let base = format!(
            "{}/apis/kubevirt.io/v1/namespaces/{}/virtualmachines",
            self.config.api_server.trim_end_matches('/'),
            self.config.namespace
        );
        if let Some(n) = name {
            format!("{base}/{n}")
        } else {
            base
        }
    }

    /// SC29 (AF 2.2): graceful start/stop of a `VirtualMachine` via a
    /// `spec.running` merge-patch (only valid in
    /// [`KubeVirtCreateMode::VirtualMachine`]).
    fn patch_vm_running(&self, vm: &VmId, running: bool) -> Result<(), VmError> {
        let url = self.virtualmachines_url(Some(vm));
        let body = json!({ "spec": { "running": running } }).to_string();
        let resp = self
            .auth(
                self.http
                    .patch(&url)
                    .header("Content-Type", "application/merge-patch+json")
                    .body(body),
            )
            .send()
            .map_err(|e| VmError::OperationFailed(format!("kubevirt patch VM running: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "kubevirt patch VirtualMachine spec.running={running} HTTP {}",
                resp.status()
            )));
        }
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = if running {
                VmState::Starting
            } else {
                VmState::Stopped
            };
        }
        Ok(())
    }

    fn secrets_url(&self, name: Option<&str>) -> String {
        let base = format!(
            "{}/api/v1/namespaces/{}/secrets",
            self.config.api_server.trim_end_matches('/'),
            self.config.namespace
        );
        if let Some(n) = name {
            format!("{base}/{n}")
        } else {
            base
        }
    }

    fn auth(
        &self,
        mut req: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        if let Some(tok) = &self.config.bearer_token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        req
    }
}

impl VmOrchestrator for KubeVirtOrchestrator {
    fn id(&self) -> &'static str {
        "kubevirt"
    }
    fn name(&self) -> &'static str {
        "KubeVirt VirtualMachineInstance"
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
        self.create_vm_with_bootstrap(opts, &payload, &std::collections::BTreeMap::new())
    }
    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        match self.config.create_mode {
            // VMIs auto-start at create time; nothing to do.
            KubeVirtCreateMode::Vmi => Ok(()),
            // AF 2.2: re-start a stopped VirtualMachine.
            KubeVirtCreateMode::VirtualMachine => self.patch_vm_running(vm, true),
        }
    }
    fn stop_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        match self.config.create_mode {
            // SC14 VMI-only: the VMI is the running entity, so stop is
            // modeled as delete (no graceful stop without a parent VM).
            KubeVirtCreateMode::Vmi => self.delete_vm(vm, false),
            // AF 2.2: graceful stop — patch the parent VM's
            // `spec.running=false`; the VM resource (and its config)
            // is retained so `start_vm` can bring it back.
            KubeVirtCreateMode::VirtualMachine => self.patch_vm_running(vm, false),
        }
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        // In VirtualMachine mode, deleting the parent VM garbage-collects
        // the owned VMI; in VMI-only mode we delete the VMI directly.
        let url = match self.config.create_mode {
            KubeVirtCreateMode::Vmi => self.vmis_url(Some(vm)),
            KubeVirtCreateMode::VirtualMachine => self.virtualmachines_url(Some(vm)),
        };
        let resp = self
            .auth(self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("kubevirt delete: {e}")))?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            return Err(VmError::OperationFailed(format!(
                "kubevirt delete VMI HTTP {}",
                resp.status()
            )));
        }
        self.cache.lock().unwrap().remove(vm);
        // Best-effort: delete the bootstrap Secret too.
        let sname = format!("ah-bootstrap-{vm}");
        let _ = self.auth(self.http.delete(self.secrets_url(Some(&sname)).as_str())).send();
        Ok(())
    }
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        let cache = self.cache.lock().unwrap();
        if let Some(c) = cache.get(vm) {
            return Ok(VmInfo {
                id: vm.clone(),
                name: c.name.clone(),
                state: c.state,
                arch: Some("x86_64".to_string()),
                os: Some("linux".to_string()),
                ssh_endpoint: None,
            });
        }
        Err(VmError::NotFound(vm.clone()))
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        let cache = self.cache.lock().unwrap();
        Ok(cache
            .iter()
            .map(|(id, c)| VmInfo {
                id: id.clone(),
                name: c.name.clone(),
                state: c.state,
                arch: Some("x86_64".to_string()),
                os: Some("linux".to_string()),
                ssh_endpoint: None,
            })
            .collect())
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

impl CloudOrchestrator for KubeVirtOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "kubevirt"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        // TODO(M2-tags): I2 lease+owner tags are accepted but not yet
        // stamped onto this provider's native tag/label/metadata surface.
        // AWS (TagSpecifications) + DigitalOcean (droplet tags) are wired as
        // the M2 proof; extending the rest is mechanical follow-up work and
        // does not change this call site's signature.
        let _ = tags;
        // 1. Render the BI1 K8s Secret carrier (same as kube-pod).
        let ctx = RenderContext {
            k8s_namespace: Some(self.config.namespace.clone()),
            k8s_secret_name: Some(format!("ah-bootstrap-{}", bootstrap.vm_id)),
            ..RenderContext::default()
        };
        let cp = choose_carrier(Platform::KubeVirt, bootstrap, &ctx)
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        let (secret_name, base64_user_data) = match &cp.carrier {
            BootstrapCarrier::K8sSecretNoCloud {
                secret_name,
                base64_user_data,
                ..
            } => (secret_name.clone(), base64_user_data.clone()),
            other => {
                return Err(VmError::OperationFailed(format!(
                    "KubeVirt expects K8sSecretNoCloud carrier; got {:?}",
                    other
                )));
            }
        };

        // 2. POST the Secret. KubeVirt's `cloudInitNoCloud` reads the
        //    `userdata` key (not `bootstrap` as the plain-pod adapter
        //    uses). The Secret is `Opaque`; the data values are already
        //    base64-encoded as Kubernetes requires.
        let secret_body = json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": {
                "name": secret_name,
                "namespace": self.config.namespace,
                "labels": {"ah-vm-id": bootstrap.vm_id.clone()},
            },
            "type": "Opaque",
            "data": {
                "userdata": base64_user_data,
            },
        });
        let secret_url = self.secrets_url(None);
        let secret_resp = self
            .auth(self.http.post(&secret_url).json(&secret_body))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("create secret: {e}")))?;
        // 409 is OK — secret already exists (idempotent retry).
        if !secret_resp.status().is_success() && secret_resp.status().as_u16() != 409 {
            return Err(VmError::OperationFailed(format!(
                "kubevirt create Secret HTTP {}",
                secret_resp.status()
            )));
        }

        // 3. POST the VirtualMachineInstance. The cloud-init NoCloud
        //    volume binds the Secret to a virtual CD-ROM the guest's
        //    cloud-init reads on first boot.
        let vmi_name = opts
            .name
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("ah-vmi-{}", uuid::Uuid::new_v4()));
        let image = opts.image.strip_prefix("docker://").unwrap_or(opts.image).to_string();
        let cpus = opts.cpus.unwrap_or(self.config.default_cpus);
        let memory_mi = opts.memory_mb.unwrap_or(self.config.default_memory_mi);

        // The `spec` is shared between the bare-VMI path and the
        // `VirtualMachine.spec.template.spec` path (AF 2.2), so the two
        // modes never drift.
        let vmi_spec = json!({
            "domain": {
                "cpu": {"cores": cpus},
                "resources": {
                    "requests": {
                        "memory": format!("{memory_mi}Mi"),
                    },
                },
                "devices": {
                    "disks": [
                        {
                            "name": "containerdisk",
                            "disk": {"bus": "virtio"},
                        },
                        {
                            "name": "cloudinitdisk",
                            "disk": {"bus": "virtio"},
                        },
                    ],
                    "interfaces": [{
                        "name": "default",
                        "masquerade": {},
                    }],
                },
            },
            "networks": [{
                "name": "default",
                "pod": {},
            }],
            "terminationGracePeriodSeconds": 30,
            "volumes": [
                {
                    "name": "containerdisk",
                    "containerDisk": {
                        "image": image,
                    },
                },
                {
                    "name": "cloudinitdisk",
                    "cloudInitNoCloud": {
                        "userDataSecretRef": {
                            "name": secret_name,
                        },
                    },
                },
            ],
        });

        let labels = json!({"ah-vm-id": bootstrap.vm_id.clone()});
        let (url, body, kind) = match self.config.create_mode {
            KubeVirtCreateMode::Vmi => (
                self.vmis_url(None),
                json!({
                    "apiVersion": "kubevirt.io/v1",
                    "kind": "VirtualMachineInstance",
                    "metadata": {
                        "name": vmi_name,
                        "namespace": self.config.namespace,
                        "labels": labels,
                    },
                    "spec": vmi_spec,
                }),
                "VMI",
            ),
            // AF 2.2: a persistent VirtualMachine owning the VMI template.
            // `running: true` brings the VMI up immediately, matching the
            // VMI-only path's semantics while retaining a parent resource
            // that `stop_vm`/`start_vm` can patch.
            KubeVirtCreateMode::VirtualMachine => (
                self.virtualmachines_url(None),
                json!({
                    "apiVersion": "kubevirt.io/v1",
                    "kind": "VirtualMachine",
                    "metadata": {
                        "name": vmi_name,
                        "namespace": self.config.namespace,
                        "labels": labels,
                    },
                    "spec": {
                        "running": true,
                        "template": {
                            "metadata": {"labels": labels},
                            "spec": vmi_spec,
                        },
                    },
                }),
                "VirtualMachine",
            ),
        };
        let resp = self
            .auth(self.http.post(&url).json(&body))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("create {kind}: {e}")))?;
        let status = resp.status();
        let text = resp
            .text()
            .map_err(|e| VmError::OperationFailed(format!("read {kind} body: {e}")))?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "kubevirt create {kind} HTTP {status}: {text}"
            )));
        }
        self.cache.lock().unwrap().insert(
            vmi_name.clone(),
            CachedVmi {
                state: VmState::Starting,
                name: vmi_name.clone(),
                image: image.clone(),
            },
        );
        Ok(vmi_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http::{CannedResponse, Method, MockServer};

    fn make_orch(api: &str) -> KubeVirtOrchestrator {
        let mut cfg = KubeVirtConfig::new(api, "ah-test");
        cfg.bearer_token = Some("TESTTOKEN".to_string());
        KubeVirtOrchestrator::new(cfg)
    }

    #[test]
    fn id_and_namespace() {
        let orch = make_orch("http://localhost:0");
        assert_eq!(orch.namespace(), "ah-test");
        assert_eq!(orch.id(), "kubevirt");
    }

    #[test]
    fn create_vm_posts_secret_then_vmi() {
        let server = MockServer::start();
        server.route(Method::Post, "/api/v1/namespaces/ah-test/secrets", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "metadata": {"name": "ah-bootstrap-x", "namespace": "ah-test"},
            }))
        });
        server.route(
            Method::Post,
            "/apis/kubevirt.io/v1/namespaces/ah-test/virtualmachineinstances",
            |_| {
                CannedResponse::ok_json(serde_json::json!({
                    "metadata": {"name": "kv-vm", "uid": "uid-1"},
                }))
            },
        );

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("kv-vm"),
            image: "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable",
            cpus: Some(4),
            memory_mb: Some(4096),
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).unwrap();
        assert_eq!(id, "kv-vm");

        let captured = server.captured();
        assert_eq!(captured.len(), 2);
        // First call: Secret POST with NoCloud `userdata` key.
        let secret_body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        assert_eq!(secret_body["kind"], "Secret");
        assert!(
            secret_body["data"]["userdata"].as_str().is_some(),
            "KubeVirt secret must hold cloud-init under `userdata` (not `bootstrap`)",
        );
        // Second call: VMI POST.
        let vmi_body: serde_json::Value = serde_json::from_slice(&captured[1].body).unwrap();
        assert_eq!(vmi_body["apiVersion"], "kubevirt.io/v1");
        assert_eq!(vmi_body["kind"], "VirtualMachineInstance");
        let spec = &vmi_body["spec"];
        assert_eq!(spec["domain"]["cpu"]["cores"], 4);
        assert_eq!(spec["domain"]["resources"]["requests"]["memory"], "4096Mi");
        // Two volumes: containerdisk + cloudinitdisk.
        let vols = spec["volumes"].as_array().unwrap();
        assert_eq!(vols.len(), 2);
        let cdisk = vols.iter().find(|v| v["name"] == "containerdisk").unwrap();
        assert_eq!(
            cdisk["containerDisk"]["image"],
            "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable"
        );
        let cidisk = vols.iter().find(|v| v["name"] == "cloudinitdisk").unwrap();
        assert_eq!(
            cidisk["cloudInitNoCloud"]["userDataSecretRef"]["name"],
            "ah-bootstrap-kv-vm"
        );
        // Both calls authenticated.
        for r in &captured {
            assert_eq!(
                r.headers.get("authorization").map(String::as_str),
                Some("Bearer TESTTOKEN")
            );
        }
    }

    // SC29 (AF 2.2): VirtualMachine + VMI split mode.
    fn make_vm_orch(api: &str) -> KubeVirtOrchestrator {
        let mut cfg = KubeVirtConfig::new(api, "ah-test");
        cfg.bearer_token = Some("TESTTOKEN".to_string());
        cfg.create_mode = KubeVirtCreateMode::VirtualMachine;
        KubeVirtOrchestrator::new(cfg)
    }

    #[test]
    fn vm_mode_create_posts_virtualmachine_with_running_template() {
        let server = MockServer::start();
        server.route(Method::Post, "/api/v1/namespaces/ah-test/secrets", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "metadata": {"name": "ah-bootstrap-x"},
            }))
        });
        server.route(
            Method::Post,
            "/apis/kubevirt.io/v1/namespaces/ah-test/virtualmachines",
            |_| {
                CannedResponse::ok_json(serde_json::json!({
                    "metadata": {"name": "kv-vm", "uid": "uid-1"},
                }))
            },
        );

        let orch = make_vm_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("kv-vm"),
            image: "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable",
            cpus: Some(2),
            memory_mb: Some(2048),
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };
        assert_eq!(orch.create_vm(&opts).unwrap(), "kv-vm");

        let captured = server.captured();
        assert_eq!(captured.len(), 2, "secret POST then VirtualMachine POST");
        let vm_body: serde_json::Value = serde_json::from_slice(&captured[1].body).unwrap();
        assert_eq!(vm_body["kind"], "VirtualMachine");
        // VM is created already running…
        assert_eq!(vm_body["spec"]["running"], true);
        // …and the template carries the same VMI spec the VMI-only path
        // posts directly.
        let tspec = &vm_body["spec"]["template"]["spec"];
        assert_eq!(tspec["domain"]["cpu"]["cores"], 2);
        let vols = tspec["volumes"].as_array().unwrap();
        assert_eq!(vols.len(), 2);
    }

    #[test]
    fn vm_mode_stop_patches_running_false_instead_of_delete() {
        let server = MockServer::start();
        server.route(
            Method::Patch,
            "/apis/kubevirt.io/v1/namespaces/ah-test/virtualmachines/",
            |_| {
                CannedResponse::ok_json(serde_json::json!({
                    "metadata": {"name": "kv-vm"},
                }))
            },
        );
        let orch = make_vm_orch(&server.base_url);
        orch.stop_vm(&"kv-vm".to_string(), false).unwrap();

        let captured = server.captured();
        assert_eq!(
            captured.len(),
            1,
            "graceful stop is a single PATCH, no DELETE"
        );
        assert!(
            captured[0].uri.contains("/virtualmachines/kv-vm"),
            "stop must PATCH the parent VirtualMachine, got {}",
            captured[0].uri
        );
        let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        assert_eq!(body["spec"]["running"], false);
    }

    #[test]
    fn delete_vm_deletes_vmi_and_best_effort_secret() {
        let server = MockServer::start();
        server.route(
            Method::Delete,
            "/apis/kubevirt.io/v1/namespaces/ah-test/virtualmachineinstances/",
            |_| CannedResponse {
                status: 200,
                body: "{}".to_string(),
                content_type: "application/json",
            },
        );
        server.route(
            Method::Delete,
            "/api/v1/namespaces/ah-test/secrets/",
            |_| CannedResponse {
                status: 200,
                body: "{}".to_string(),
                content_type: "application/json",
            },
        );
        let orch = make_orch(&server.base_url);
        orch.delete_vm(&"kv-vm".to_string(), false).unwrap();
        let uris: Vec<String> = server.captured().iter().map(|r| r.uri.clone()).collect();
        assert!(uris.iter().any(|u| u.contains("/virtualmachineinstances/kv-vm")));
        assert!(uris.iter().any(|u| u.contains("/secrets/ah-bootstrap-kv-vm")));
    }

    #[test]
    fn stop_vm_falls_back_to_delete() {
        let server = MockServer::start();
        server.route(
            Method::Delete,
            "/apis/kubevirt.io/v1/namespaces/ah-test/virtualmachineinstances/",
            |_| CannedResponse {
                status: 200,
                body: "{}".to_string(),
                content_type: "application/json",
            },
        );
        server.route(
            Method::Delete,
            "/api/v1/namespaces/ah-test/secrets/",
            |_| CannedResponse {
                status: 200,
                body: "{}".to_string(),
                content_type: "application/json",
            },
        );
        let orch = make_orch(&server.base_url);
        orch.stop_vm(&"kv-vm".to_string(), false).unwrap();
        let uris: Vec<String> = server.captured().iter().map(|r| r.uri.clone()).collect();
        assert!(
            uris.iter().any(|u| u.contains("/virtualmachineinstances/kv-vm")),
            "stop_vm must DELETE the VMI for SC14",
        );
    }
}
