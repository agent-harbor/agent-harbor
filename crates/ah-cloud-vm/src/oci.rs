// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Oracle Cloud Infrastructure (OCI) Compute adapter.
//!
//! Drives OCI Compute via its REST API at
//! `https://iaas.<region>.oraclecloud.com/20160918`.
//!
//! - Bootstrap ships via `metadata.user_data` (base64-encoded per the
//!   OCI row of Cloud-VM-Bootstrap-Wire.md §3).
//! - Image discovery: tag query `--lifecycle-state=AVAILABLE
//!   --display-name-contains=agent-harbor-base-<arch>` per
//!   Cloud-VM-Base-Images.md §4.
//! - Credentials: `~/.oci/config` (live-oci feature) or a pre-minted
//!   request-signature in tests.
//!
//! # SDK choice
//!
//! OCI's request-signing is HMAC-based (similar to AWS SigV4) but uses
//! a per-tenancy RSA key — the signature spec is published at
//! <https://docs.oracle.com/en-us/iaas/Content/API/Concepts/signingrequests.htm>.
//! Implementing it from scratch in this MVP would be a 200-LOC commit
//! on its own; we wire the REST shape and leave the signer for the
//! live-oci feature to plug in (a `Box<dyn Signer>` field on the
//! orchestrator).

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

use crate::carrier::{BootstrapCarrier, choose_carrier};
use crate::{CloudOrchestrator, ListFilter, TaggedResource};

/// OCI Compute orchestrator.
pub struct OciComputeOrchestrator {
    tenancy_ocid: String,
    compartment_ocid: String,
    region: String,
    endpoint: String,
    /// Pre-baked signature header set by the live-oci feature; tests
    /// leave this empty and the mock server skips signature verification.
    signature_header: Option<String>,
    http: reqwest::blocking::Client,
    cache: Mutex<HashMap<String, CachedInstance>>,
}

#[derive(Debug, Clone)]
struct CachedInstance {
    state: VmState,
    name: String,
    #[allow(dead_code)]
    shape: String,
}

impl OciComputeOrchestrator {
    /// Construct with tenancy + compartment + region.
    pub fn new(
        tenancy_ocid: impl Into<String>,
        compartment_ocid: impl Into<String>,
        region: impl Into<String>,
    ) -> Self {
        let region: String = region.into();
        let endpoint = format!("https://iaas.{}.oraclecloud.com/20160918", region);
        Self::with_endpoint(tenancy_ocid, compartment_ocid, region, endpoint)
    }

    /// Construct with an explicit endpoint (used by tests).
    pub fn with_endpoint(
        tenancy_ocid: impl Into<String>,
        compartment_ocid: impl Into<String>,
        region: impl Into<String>,
        endpoint: String,
    ) -> Self {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("build http client");
        Self {
            tenancy_ocid: tenancy_ocid.into(),
            compartment_ocid: compartment_ocid.into(),
            region: region.into(),
            endpoint,
            signature_header: None,
            http,
            cache: Mutex::new(HashMap::new()),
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

    /// Region.
    pub fn region(&self) -> &str {
        &self.region
    }

    fn auth(
        &self,
        mut req: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        // Tests bypass signing; live OCI flow attaches the
        // `Signature` header here.
        if let Some(sig) = &self.signature_header {
            req = req.header("Authorization", sig);
        } else {
            req = req.header("Authorization", "OCI-Test");
        }
        req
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
        self.create_vm_with_bootstrap(opts, &payload, &std::collections::BTreeMap::new())
    }
    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        let url = format!("{}/instances/{vm}?action=START", self.endpoint);
        let resp = self
            .auth(self.http.post(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("oci start: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "oci start HTTP {}",
                resp.status()
            )));
        }
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Running;
        }
        Ok(())
    }
    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let action = if force { "STOP" } else { "SOFTSTOP" };
        let url = format!("{}/instances/{vm}?action={action}", self.endpoint);
        let resp = self
            .auth(self.http.post(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("oci stop: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "oci stop HTTP {}",
                resp.status()
            )));
        }
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Stopped;
        }
        Ok(())
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let url = format!("{}/instances/{vm}", self.endpoint);
        let resp = self
            .auth(self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("oci delete: {e}")))?;
        if !resp.status().is_success() && resp.status().as_u16() != 204 {
            return Err(VmError::OperationFailed(format!(
                "oci delete HTTP {}",
                resp.status()
            )));
        }
        self.cache.lock().unwrap().remove(vm);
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

impl CloudOrchestrator for OciComputeOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "oci-compute"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        let cp = choose_carrier(Platform::Oci, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        let user_data_b64 = match &cp.carrier {
            BootstrapCarrier::UserData { .. } => cp.carrier.user_data_base64().unwrap_or_default(),
            BootstrapCarrier::SecondStageDescriptor { json_bytes, .. } => {
                ah_cloud_bootstrap::base64_encode(json_bytes)
            }
            other => {
                return Err(VmError::OperationFailed(format!(
                    "OCI expects UserData carrier; got {:?}",
                    other
                )));
            }
        };

        let name = opts
            .name
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("ah-vm-{}", uuid::Uuid::new_v4()));
        let shape = if let Some(cpus) = opts.cpus {
            if cpus >= 8 {
                "VM.Standard.E4.Flex"
            } else if cpus >= 4 {
                "VM.Standard.E3.Flex"
            } else {
                "VM.Standard.E2.1.Micro"
            }
        } else {
            "VM.Standard.E2.1.Micro"
        };
        // I2 (Durable-Execution-State-and-HA §2): stamp the durable-lease tag
        // map (`ah-lease-id` + `ah-owner`, from `ah_local_db::lease_tags`) onto
        // the instance `freeformTags` alongside the built-in `ah-vm-id`. OCI
        // freeform tag keys/values are arbitrary unicode strings (key <=100,
        // value <=256 chars), so they are stored verbatim; the reconciler
        // matches a discovered instance back to its lease via a freeform-tag
        // filtered `ListInstances`.
        let mut freeform = serde_json::Map::new();
        freeform.insert("ah-vm-id".to_string(), json!(bootstrap.vm_id.clone()));
        for (k, v) in tags {
            freeform.insert(k.clone(), json!(v));
        }
        let body = json!({
            "displayName": name,
            "compartmentId": self.compartment_ocid,
            "shape": shape,
            "sourceDetails": {
                "sourceType": "image",
                "imageId": opts.image,
            },
            "metadata": {
                "user_data": user_data_b64,
                "ah_vm_id": bootstrap.vm_id.clone(),
            },
            "freeformTags": serde_json::Value::Object(freeform),
        });
        let url = format!("{}/instances", self.endpoint);
        let resp = self
            .auth(self.http.post(&url).json(&body))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("oci create: {e}")))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| VmError::OperationFailed(format!("read body: {e}")))?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "oci POST /instances HTTP {status}: {text}"
            )));
        }
        let body: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        // The create response MUST carry the instance OCID. If it doesn't, we
        // must NOT fabricate one (a bogus id persisted on the lease defeats the
        // reconciler): signal `StateUnknown` so the worker marks the op
        // uncertain and the reconciler adopts the real instance by its I2 tags.
        let Some(id) = body.get("id").and_then(|v| v.as_str()).map(str::to_string) else {
            return Err(VmError::StateUnknown(format!(
                "oci LaunchInstance for '{name}' returned no instance id; reconcile via tagged list"
            )));
        };
        self.cache.lock().unwrap().insert(
            id.clone(),
            CachedInstance {
                state: VmState::Starting,
                name,
                shape: shape.to_string(),
            },
        );
        Ok(id)
    }

    /// Reconciler inventory: `GET /instances?compartmentId=<c>` (Core
    /// `ListInstances`), then filter in-process by `freeformTags`. OCI's
    /// `ListInstances` has no freeform-tag query parameter (freeform-tag search
    /// is only available through the separate Search service), so this is a
    /// LIST-then-filter pass: every entry of `filter.tags` must be present and
    /// equal in the instance `freeformTags` map M2 wrote verbatim. Lifecycle
    /// state is mapped from `lifecycleState`; TERMINATED/TERMINATING instances
    /// are skipped so confirm-gone (I3) sees them absent.
    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        let url = format!(
            "{}/instances?compartmentId={}",
            self.endpoint, self.compartment_ocid
        );
        let resp = self
            .auth(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("oci list instances: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "oci GET /instances HTTP {status}"
            )));
        }
        let body: serde_json::Value =
            resp.json().map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        // ListInstances returns a top-level JSON array of instances.
        let items: Vec<serde_json::Value> = match body {
            serde_json::Value::Array(a) => a,
            serde_json::Value::Object(ref o) => {
                o.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default()
            }
            _ => Vec::new(),
        };
        let mut out = Vec::new();
        for inst in &items {
            let Some(id) = inst.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            let lifecycle = inst.get("lifecycleState").and_then(|v| v.as_str()).unwrap_or("");
            if lifecycle == "TERMINATED" || lifecycle == "TERMINATING" {
                continue;
            }
            let mut tags = std::collections::BTreeMap::new();
            if let Some(map) = inst.get("freeformTags").and_then(|v| v.as_object()) {
                for (k, v) in map {
                    if let Some(s) = v.as_str() {
                        tags.insert(k.clone(), s.to_string());
                    }
                }
            }
            if !filter.tags.iter().all(|(k, v)| tags.get(k) == Some(v)) {
                continue;
            }
            out.push(TaggedResource {
                vm_id: id.to_string(),
                cloud_resource_uri: Some(id.to_string()),
                state: oci_state_to_vmstate(lifecycle),
                tags,
                session_group_id: None,
                created_at: inst.get("timeCreated").and_then(|v| v.as_str()).map(str::to_string),
            });
        }
        Ok(out)
    }
}

/// Map an OCI instance `lifecycleState` to the adapter's [`VmState`].
fn oci_state_to_vmstate(state: &str) -> VmState {
    match state {
        "RUNNING" => VmState::Running,
        "STOPPED" | "STOPPING" => VmState::Stopped,
        "PROVISIONING" | "STARTING" | "CREATING_IMAGE" => VmState::Starting,
        _ => VmState::Starting,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http::{CannedResponse, Method, MockServer};

    fn make_orch(endpoint: &str) -> OciComputeOrchestrator {
        OciComputeOrchestrator::with_endpoint(
            "ocid1.tenancy.oc1..ten",
            "ocid1.compartment.oc1..comp",
            "uk-london-1",
            endpoint.to_string(),
        )
    }

    #[test]
    fn id_and_compartment() {
        let orch = make_orch("http://localhost:0");
        assert_eq!(orch.region(), "uk-london-1");
        assert_eq!(orch.compartment_ocid(), "ocid1.compartment.oc1..comp");
        assert_eq!(orch.id(), "oci-compute");
    }

    #[test]
    fn create_vm_posts_to_instances_with_b64_user_data() {
        let server = MockServer::start();
        server.route(Method::Post, "/instances", |_| {
            CannedResponse::ok_json(serde_json::json!({"id": "ocid1.instance.oc1..x"}))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("oci-vm"),
            image: "ocid1.image.oc1..img",
            cpus: Some(4),
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).unwrap();
        assert_eq!(id, "ocid1.instance.oc1..x");

        let captured = server.captured();
        let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        assert_eq!(body["displayName"], "oci-vm");
        assert_eq!(body["shape"], "VM.Standard.E3.Flex");
        let user_data = body["metadata"]["user_data"].as_str().unwrap();
        // base64-decodable into a cloud-init YAML.
        let decoded = ah_cloud_bootstrap::base64_decode(user_data).unwrap();
        let yaml = String::from_utf8(decoded).unwrap();
        assert!(yaml.starts_with("#cloud-config"));
    }

    /// S7-cloud synthetic-id: a LaunchInstance response missing the instance
    /// `id` must yield `StateUnknown` (not a fabricated `ocid1.instance...`), so
    /// the worker marks the op uncertain and the reconciler adopts by tag.
    #[test]
    fn create_without_id_yields_state_unknown() {
        let server = MockServer::start();
        server.route(Method::Post, "/instances", |_| {
            CannedResponse::ok_json(serde_json::json!({"lifecycleState": "PROVISIONING"}))
        });
        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("oci-vm"),
            image: "ocid1.image.oc1..img",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        match orch.create_vm(&opts) {
            Err(VmError::StateUnknown(_)) => {}
            other => panic!("expected StateUnknown, got {other:?}"),
        }
    }

    /// Durable-Execution-State-and-HA M2 / I2: the lease+owner tag map is
    /// stamped onto the OCI instance `freeformTags` so the reconciler can match
    /// the created instance back to its lease via a freeform-tag filter.
    #[test]
    fn create_vm_with_bootstrap_stamps_lease_and_owner_tags() {
        let server = MockServer::start();
        server.route(Method::Post, "/instances", |_| {
            CannedResponse::ok_json(serde_json::json!({"id": "ocid1.instance.oc1..tagged"}))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("tagged"),
            image: "ocid1.image.oc1..img",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let payload = crate::aws::stub_bootstrap(&opts);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-lease-id".to_string(), "lease-abc123".to_string());
        tags.insert("ah-owner".to_string(), "deploy-xyz".to_string());
        orch.create_vm_with_bootstrap(&opts, &payload, &tags).unwrap();

        let body: serde_json::Value = serde_json::from_slice(&server.captured()[0].body).unwrap();
        let ff = body["freeformTags"].as_object().expect("freeformTags object");
        assert_eq!(
            ff.get("ah-lease-id").and_then(|v| v.as_str()),
            Some("lease-abc123"),
            "I2: ah-lease-id freeform tag; got: {body}"
        );
        assert_eq!(
            ff.get("ah-owner").and_then(|v| v.as_str()),
            Some("deploy-xyz"),
            "I2: ah-owner freeform tag; got: {body}"
        );
    }

    /// Durable-Execution-State-and-HA M3: `list_tagged` lists the compartment's
    /// instances and filters in-process by the `ah-owner` freeform tag, parsing
    /// `ah-lease-id`/`ah-owner` back out of `freeformTags`. The other-owner and
    /// TERMINATED instances are dropped.
    #[test]
    fn list_tagged_returns_owner_matching_with_parsed_lease() {
        let server = MockServer::start();
        server.route(Method::Get, "/instances", |req| {
            assert!(
                req.uri.contains("compartmentId="),
                "list must scope by compartmentId; got uri: {}",
                req.uri
            );
            CannedResponse::ok_json(serde_json::json!([
                {
                    "id": "ocid1.instance.oc1..owned",
                    "lifecycleState": "RUNNING",
                    "freeformTags": {
                        "ah-vm-id": "vm-1",
                        "ah-owner": "deploy-xyz",
                        "ah-lease-id": "lease-abc123"
                    }
                },
                {
                    "id": "ocid1.instance.oc1..other",
                    "lifecycleState": "RUNNING",
                    "freeformTags": {"ah-owner": "other-deploy", "ah-lease-id": "lease-z"}
                },
                {
                    "id": "ocid1.instance.oc1..gone",
                    "lifecycleState": "TERMINATED",
                    "freeformTags": {"ah-owner": "deploy-xyz"}
                }
            ]))
        });

        let orch = make_orch(&server.base_url);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-owner".to_string(), "deploy-xyz".to_string());
        let found = orch.list_tagged(&ListFilter { tags }).expect("list_tagged");
        assert_eq!(
            found.len(),
            1,
            "owner match, terminated dropped; got: {found:?}"
        );
        let r = &found[0];
        assert_eq!(r.vm_id, "ocid1.instance.oc1..owned");
        assert_eq!(r.state, VmState::Running);
        assert_eq!(
            r.tags.get("ah-lease-id").map(String::as_str),
            Some("lease-abc123")
        );
        assert_eq!(
            r.tags.get("ah-owner").map(String::as_str),
            Some("deploy-xyz")
        );
    }

    #[test]
    fn lifecycle_round_trip() {
        let server = MockServer::start();
        server.route(Method::Post, "/instances?action=", |_| {
            CannedResponse::ok_json(serde_json::json!({}))
        });
        server.route(Method::Post, "/instances", |_| {
            CannedResponse::ok_json(serde_json::json!({"id": "ocid1.instance.x"}))
        });
        server.route(Method::Delete, "/instances/", |_| CannedResponse {
            status: 204,
            body: String::new(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("life"),
            image: "ocid1.image..x",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).unwrap();
        orch.start_vm(&id).unwrap();
        orch.stop_vm(&id, true).unwrap();
        orch.delete_vm(&id, true).unwrap();

        let uris: Vec<String> = server.captured().iter().map(|r| r.uri.clone()).collect();
        assert!(uris.iter().any(|u| u.contains("action=START")));
        assert!(uris.iter().any(|u| u.contains("action=STOP")));
    }
}
