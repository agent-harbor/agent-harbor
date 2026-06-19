// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GCP Compute Engine adapter.
//!
//! Drives Compute Engine via its public REST surface at
//! `https://compute.googleapis.com/compute/v1`.
//!
//! - Bootstrap is shipped via `metadata.items[{"key":"user-data",...}]`
//!   per BI1 §3 (GCP row); the AH carrier is utf-8 cloud-init YAML
//!   (no base64 wrap on GCP).
//! - Image discovery: GCE Image Families
//!   (`projects/agent-harbor-public/global/images/family/agent-harbor-base-<arch>`)
//!   per Cloud-VM-Base-Images.md §4.
//! - Credentials: GOOGLE_APPLICATION_CREDENTIALS / ADC.
//!
//! The HTTP wiring is deliberately thin (no Google IAM/JWT signing in
//! this MVP) — the live-gcp feature would add the JWT bearer flow on
//! top. Without `live-gcp` the adapter still drives the mock server
//! through the full REST shape, which is enough to validate the
//! BI1-carrier wiring and the lifecycle dispatch.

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

/// GCP Compute Engine orchestrator.
pub struct GcpComputeOrchestrator {
    project: String,
    zone: String,
    endpoint: String,
    bearer_token: Option<String>,
    http: reqwest::blocking::Client,
    cache: Mutex<HashMap<String, CachedInstance>>,
}

#[derive(Debug, Clone)]
struct CachedInstance {
    state: VmState,
    name: String,
    #[allow(dead_code)]
    machine_type: String,
}

/// Configuration for the GCP orchestrator.
#[derive(Debug, Clone)]
pub struct GcpComputeConfig {
    /// Project id.
    pub project: String,
    /// Compute zone (`us-central1-a`).
    pub zone: String,
    /// Endpoint override for tests.
    pub endpoint_override: Option<String>,
    /// OAuth2 access token (set by the live-gcp path).
    pub bearer_token: Option<String>,
    /// Default machine type when `VmCreateOptions.cpus` is `None`.
    pub default_machine_type: String,
}

impl GcpComputeConfig {
    /// Convenience: build from project + zone with sensible defaults.
    pub fn new(project: impl Into<String>, zone: impl Into<String>) -> Self {
        Self {
            project: project.into(),
            zone: zone.into(),
            endpoint_override: None,
            bearer_token: None,
            default_machine_type: "e2-medium".to_string(),
        }
    }
}

impl GcpComputeOrchestrator {
    /// Construct from a config.
    pub fn new(config: GcpComputeConfig) -> Result<Self, VmError> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| VmError::OperationFailed(format!("build http client: {e}")))?;
        let endpoint = config
            .endpoint_override
            .unwrap_or_else(|| "https://compute.googleapis.com/compute/v1".to_string());
        Ok(Self {
            project: config.project,
            zone: config.zone,
            endpoint,
            bearer_token: config.bearer_token,
            http,
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// Construct with project + zone, no endpoint override, no bearer.
    pub fn from_project_zone(project: impl Into<String>, zone: impl Into<String>) -> Self {
        Self::new(GcpComputeConfig::new(project, zone)).expect("build gcp http client")
    }

    /// Project id.
    pub fn project(&self) -> &str {
        &self.project
    }

    /// Compute zone.
    pub fn zone(&self) -> &str {
        &self.zone
    }

    fn instances_url(&self, op: &str) -> String {
        format!(
            "{}/projects/{}/zones/{}/instances{}",
            self.endpoint, self.project, self.zone, op
        )
    }

    fn post_json(&self, url: &str, body: &serde_json::Value) -> Result<serde_json::Value, VmError> {
        let mut req = self.http.post(url).json(body);
        if let Some(tok) = &self.bearer_token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        let resp = req.send().map_err(|e| VmError::OperationFailed(format!("gcp request: {e}")))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| VmError::OperationFailed(format!("read body: {e}")))?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "gcp returned HTTP {status}: {text}"
            )));
        }
        serde_json::from_str(&text).or_else(|_| Ok(serde_json::json!({"raw": text})))
    }

    fn get_json(&self, url: &str) -> Result<serde_json::Value, VmError> {
        let mut req = self.http.get(url);
        if let Some(tok) = &self.bearer_token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        let resp = req.send().map_err(|e| VmError::OperationFailed(format!("gcp request: {e}")))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| VmError::OperationFailed(format!("read body: {e}")))?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "gcp returned HTTP {status}: {text}"
            )));
        }
        serde_json::from_str(&text).or_else(|_| Ok(serde_json::json!({"raw": text})))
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
        // Resolve via the public AH image family.
        let url = format!(
            "{}/projects/agent-harbor-public/global/images/family/agent-harbor-base-x86_64",
            self.endpoint
        );
        let body = self.get_json(&url)?;
        if let Some(name) = body.get("name").and_then(|v| v.as_str()) {
            Ok(vec![name.to_string()])
        } else {
            Ok(vec![])
        }
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        let payload = crate::aws::stub_bootstrap(opts);
        self.create_vm_with_bootstrap(opts, &payload, &std::collections::BTreeMap::new())
    }

    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        let url = self.instances_url(&format!("/{vm}/start"));
        self.post_json(&url, &json!({}))?;
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Running;
        }
        Ok(())
    }

    fn stop_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let url = self.instances_url(&format!("/{vm}/stop"));
        self.post_json(&url, &json!({}))?;
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Stopped;
        }
        Ok(())
    }

    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let url = self.instances_url(&format!("/{vm}"));
        let mut req = self.http.delete(&url);
        if let Some(tok) = &self.bearer_token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        let resp = req.send().map_err(|e| VmError::OperationFailed(format!("gcp delete: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "gcp delete returned HTTP {}",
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

    fn image_digest(&self, image: &str) -> Result<String, VmError> {
        let url = format!(
            "{}/projects/agent-harbor-public/global/images/{image}",
            self.endpoint
        );
        let body = self.get_json(&url)?;
        if let Some(d) = body.get("sourceImageDigest").and_then(|v| v.as_str()) {
            return Ok(d.to_string());
        }
        if let Some(d) = body.get("id").and_then(|v| v.as_str()) {
            return Ok(d.to_string());
        }
        Err(VmError::NotFound(image.to_string()))
    }

    fn finalize_as_image(&self, vm: &VmId, image_name: &str) -> Result<String, VmError> {
        let url = format!("{}/projects/{}/global/images", self.endpoint, self.project);
        let body = json!({
            "name": image_name,
            "sourceDisk": format!("/projects/{}/zones/{}/disks/{}", self.project, self.zone, vm),
            "labels": {
                "ah-name": image_name,
            },
        });
        self.post_json(&url, &body)?;
        Ok(image_name.to_string())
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
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        // TODO(M2-tags): I2 lease+owner tags are accepted but not yet
        // stamped onto this provider's native tag/label/metadata surface.
        // AWS (TagSpecifications) + DigitalOcean (droplet tags) are wired as
        // the M2 proof; extending the rest is mechanical follow-up work and
        // does not change this call site's signature.
        let _ = tags;
        // 1. Render BI1 carrier for GCP (utf-8 user-data).
        let cp = choose_carrier(Platform::Gcp, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        let user_data = match &cp.carrier {
            BootstrapCarrier::UserData { .. } => cp.carrier.user_data_string().unwrap_or_default(),
            BootstrapCarrier::SecondStageDescriptor { json_bytes, .. } => {
                String::from_utf8_lossy(json_bytes).to_string()
            }
            other => {
                return Err(VmError::OperationFailed(format!(
                    "GCP expects UserData carrier; got {:?}",
                    other
                )));
            }
        };

        // 2. Compose Instance resource.
        let name = opts
            .name
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("ah-vm-{}", uuid::Uuid::new_v4()));
        let machine_type = if let Some(cpus) = opts.cpus {
            if cpus >= 8 {
                "e2-standard-8"
            } else if cpus >= 4 {
                "e2-standard-4"
            } else {
                "e2-medium"
            }
        } else {
            "e2-medium"
        };
        let image_source = if opts.image.starts_with("projects/") {
            opts.image.to_string()
        } else if opts.image.starts_with("agent-harbor-base-") {
            format!(
                "projects/agent-harbor-public/global/images/family/{}",
                opts.image.split('@').next().unwrap_or(opts.image)
            )
        } else {
            format!("projects/{}/global/images/{}", self.project, opts.image)
        };

        let body = json!({
            "name": name,
            "machineType": format!("zones/{}/machineTypes/{}", self.zone, machine_type),
            "disks": [{
                "boot": true,
                "autoDelete": true,
                "initializeParams": {
                    "sourceImage": image_source,
                },
            }],
            "networkInterfaces": [{
                "network": "global/networks/default",
                "accessConfigs": [{"type": "ONE_TO_ONE_NAT", "name": "External NAT"}],
            }],
            "metadata": {
                "items": [
                    {"key": "user-data", "value": user_data},
                    {"key": "ah-vm-id", "value": bootstrap.vm_id.clone()},
                ],
            },
        });

        let url = self.instances_url("");
        let resp = self.post_json(&url, &body)?;
        let instance_id =
            resp.get("targetId").and_then(|v| v.as_str()).unwrap_or(&name).to_string();

        self.cache.lock().unwrap().insert(
            instance_id.clone(),
            CachedInstance {
                state: VmState::Starting,
                name,
                machine_type: machine_type.to_string(),
            },
        );
        Ok(instance_id)
    }

    fn list_regions(&self) -> Result<Vec<String>, VmError> {
        let url = format!("{}/projects/{}/regions", self.endpoint, self.project);
        let body = self.get_json(&url)?;
        let mut out = Vec::new();
        if let Some(items) = body.get("items").and_then(|v| v.as_array()) {
            for it in items {
                if let Some(n) = it.get("name").and_then(|v| v.as_str()) {
                    out.push(n.to_string());
                }
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http::{CannedResponse, Method, MockServer};

    fn make_orch(endpoint: &str) -> GcpComputeOrchestrator {
        let cfg = GcpComputeConfig {
            project: "ah-test".to_string(),
            zone: "us-central1-a".to_string(),
            endpoint_override: Some(endpoint.to_string()),
            bearer_token: Some("TESTTOKEN".to_string()),
            default_machine_type: "e2-medium".to_string(),
        };
        GcpComputeOrchestrator::new(cfg).unwrap()
    }

    #[test]
    fn project_and_zone_recorded() {
        let orch = GcpComputeOrchestrator::from_project_zone("ah-test", "us-central1-a");
        assert_eq!(orch.project(), "ah-test");
        assert_eq!(orch.zone(), "us-central1-a");
        assert_eq!(orch.id(), "gcp-compute");
    }

    #[test]
    fn create_vm_posts_to_zone_instances_endpoint_with_user_data() {
        let server = MockServer::start();
        server.route(
            Method::Post,
            "/projects/ah-test/zones/us-central1-a/instances",
            |_| CannedResponse::ok_json(serde_json::json!({"targetId": "12345"})),
        );

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("gcp-vm"),
            image: "agent-harbor-base-x86_64",
            cpus: Some(4),
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).expect("create");
        assert_eq!(id, "12345");

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        assert!(
            captured[0]
                .headers
                .get("authorization")
                .map(|s| s.starts_with("Bearer"))
                .unwrap_or(false),
            "auth header missing"
        );
        let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        assert_eq!(body["name"], "gcp-vm");
        assert!(
            body["machineType"].as_str().unwrap().ends_with("e2-standard-4"),
            "machine type wrong: {}",
            body["machineType"]
        );
        let items = body["metadata"]["items"].as_array().expect("items");
        assert!(items.iter().any(|i| i["key"] == "user-data"));
        assert!(items.iter().any(|i| i["key"] == "ah-vm-id"));
        let user_data = items
            .iter()
            .find(|i| i["key"] == "user-data")
            .and_then(|i| i["value"].as_str())
            .unwrap();
        assert!(user_data.starts_with("#cloud-config"), "got: {user_data}");
    }

    #[test]
    fn start_stop_delete_round_trip() {
        let server = MockServer::start();
        server.route(
            Method::Post,
            "/projects/ah-test/zones/us-central1-a/instances/",
            |_| CannedResponse::ok_json(serde_json::json!({"status": "DONE"})),
        );
        server.route(
            Method::Post,
            "/projects/ah-test/zones/us-central1-a/instances",
            |_| CannedResponse::ok_json(serde_json::json!({"targetId": "vm-1"})),
        );
        server.route(
            Method::Delete,
            "/projects/ah-test/zones/us-central1-a/instances/vm-1",
            |_| CannedResponse::ok_json(serde_json::json!({"status": "DONE"})),
        );

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("life"),
            image: "agent-harbor-base-x86_64",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).unwrap();
        orch.start_vm(&id).unwrap();
        orch.stop_vm(&id, false).unwrap();
        orch.delete_vm(&id, true).unwrap();

        let uris: Vec<String> = server.captured().iter().map(|r| r.uri.clone()).collect();
        assert!(uris.iter().any(|u| u.ends_with("/instances")));
        assert!(uris.iter().any(|u| u.ends_with("/start")));
        assert!(uris.iter().any(|u| u.ends_with("/stop")));
        assert!(uris.iter().any(|u| u.ends_with("/vm-1")));
    }

    #[test]
    fn http_error_surfaces_as_operation_failed() {
        let server = MockServer::start();
        server.route(Method::Post, "/", |_req| {
            CannedResponse::err(503, "throttled")
        });
        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("e"),
            image: "agent-harbor-base-x86_64",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };
        match orch.create_vm(&opts) {
            Err(VmError::OperationFailed(msg)) => assert!(msg.contains("HTTP 503")),
            other => panic!("expected OperationFailed, got {other:?}"),
        }
    }
}
