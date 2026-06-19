// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! DigitalOcean adapter.
//!
//! Drives DigitalOcean via its REST API at `https://api.digitalocean.com/v2`.
//!
//! - Bootstrap ships via the `user_data` field on `POST /droplets`
//!   (utf-8 cloud-init YAML — per the DO row of
//!   Cloud-VM-Bootstrap-Wire.md §3). The image MUST firewall IMDS
//!   aggressively because DO IMDS is unauthenticated.
//! - Image discovery: account-scoped custom images, filtered by
//!   `description` containing `agent-harbor-base-<arch>` per
//!   Cloud-VM-Base-Images.md §4.
//! - Credentials: `DIGITALOCEAN_TOKEN` env var.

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

/// DigitalOcean orchestrator.
pub struct DigitalOceanOrchestrator {
    api_token: String,
    region: String,
    endpoint: String,
    http: reqwest::blocking::Client,
    cache: Mutex<HashMap<String, CachedInstance>>,
}

#[derive(Debug, Clone)]
struct CachedInstance {
    state: VmState,
    name: String,
    #[allow(dead_code)]
    size: String,
}

impl DigitalOceanOrchestrator {
    /// Construct with API token + region.
    pub fn new(api_token: impl Into<String>, region: impl Into<String>) -> Self {
        Self::with_endpoint(
            api_token,
            region,
            "https://api.digitalocean.com/v2".to_string(),
        )
    }

    /// Same but with an endpoint override (used by tests).
    pub fn with_endpoint(
        api_token: impl Into<String>,
        region: impl Into<String>,
        endpoint: String,
    ) -> Self {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("build http client");
        Self {
            api_token: api_token.into(),
            region: region.into(),
            endpoint,
            http,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Region.
    pub fn region(&self) -> &str {
        &self.region
    }

    fn auth(&self, req: reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder {
        req.header("Authorization", format!("Bearer {}", self.api_token))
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
        let url = format!("{}/images?type=custom", self.endpoint);
        let resp = self
            .auth(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("do images: {e}")))?;
        if !resp.status().is_success() {
            return Ok(vec![]);
        }
        let body: serde_json::Value =
            resp.json().map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let mut out = Vec::new();
        if let Some(arr) = body.get("images").and_then(|v| v.as_array()) {
            for img in arr {
                if let Some(n) = img.get("name").and_then(|v| v.as_str()) {
                    out.push(n.to_string());
                }
            }
        }
        Ok(out)
    }
    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        let payload = crate::aws::stub_bootstrap(opts);
        self.create_vm_with_bootstrap(opts, &payload, &std::collections::BTreeMap::new())
    }
    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        // DO uses POST /droplets/<id>/actions { type: "power_on" }.
        let url = format!("{}/droplets/{vm}/actions", self.endpoint);
        let resp = self
            .auth(self.http.post(&url).json(&json!({"type": "power_on"})))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("do power_on: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "do power_on HTTP {}",
                resp.status()
            )));
        }
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Running;
        }
        Ok(())
    }
    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let action = if force { "power_off" } else { "shutdown" };
        let url = format!("{}/droplets/{vm}/actions", self.endpoint);
        let resp = self
            .auth(self.http.post(&url).json(&json!({"type": action})))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("do {action}: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "do {action} HTTP {}",
                resp.status()
            )));
        }
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Stopped;
        }
        Ok(())
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let url = format!("{}/droplets/{vm}", self.endpoint);
        let resp = self
            .auth(self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("do delete: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "do delete HTTP {}",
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

impl CloudOrchestrator for DigitalOceanOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "digitalocean"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        let cp = choose_carrier(Platform::DigitalOcean, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        let user_data = match &cp.carrier {
            BootstrapCarrier::UserData { .. } => cp.carrier.user_data_string().unwrap_or_default(),
            BootstrapCarrier::SecondStageDescriptor { json_bytes, .. } => {
                String::from_utf8_lossy(json_bytes).to_string()
            }
            other => {
                return Err(VmError::OperationFailed(format!(
                    "DigitalOcean expects UserData carrier; got {:?}",
                    other
                )));
            }
        };

        let name = opts
            .name
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("ah-vm-{}", uuid::Uuid::new_v4()));
        let size = if let Some(cpus) = opts.cpus {
            if cpus >= 8 {
                "s-8vcpu-16gb"
            } else if cpus >= 4 {
                "s-4vcpu-8gb"
            } else {
                "s-2vcpu-4gb"
            }
        } else {
            "s-2vcpu-4gb"
        };
        // I2 (Durable-Execution-State-and-HA §2): DigitalOcean droplet tags
        // are flat strings, so the durable-lease tag map (`ah-lease-id` +
        // `ah-owner`, from `ah_local_db::lease_tags`) is encoded `key:value`
        // alongside the existing `ah-vm-id` tag. The reconciler matches a
        // discovered droplet back to its lease via the `ah-lease-id:<...>`
        // tag and enumerates the deployment's droplets via `ah-owner:<...>`.
        let mut do_tags: Vec<String> = vec![format!("ah-vm-id:{}", bootstrap.vm_id)];
        for (k, v) in tags {
            do_tags.push(format!("{k}:{v}"));
        }
        let body = json!({
            "name": name,
            "region": self.region,
            "size": size,
            "image": opts.image,
            "user_data": user_data,
            "tags": do_tags,
        });
        let url = format!("{}/droplets", self.endpoint);
        let resp = self
            .auth(self.http.post(&url).json(&body))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("do create: {e}")))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| VmError::OperationFailed(format!("read body: {e}")))?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "do POST /droplets HTTP {status}: {text}"
            )));
        }
        let body: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let id = body
            .get("droplet")
            .and_then(|v| v.get("id"))
            .and_then(|v| v.as_i64())
            .map(|n| n.to_string())
            .unwrap_or_else(|| name.clone());
        self.cache.lock().unwrap().insert(
            id.clone(),
            CachedInstance {
                state: VmState::Starting,
                name,
                size: size.to_string(),
            },
        );
        Ok(id)
    }

    fn list_regions(&self) -> Result<Vec<String>, VmError> {
        let url = format!("{}/regions", self.endpoint);
        let resp = self
            .auth(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("do regions: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "do regions HTTP {}",
                resp.status()
            )));
        }
        let body: serde_json::Value =
            resp.json().map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let mut out = Vec::new();
        if let Some(arr) = body.get("regions").and_then(|v| v.as_array()) {
            for it in arr {
                if let Some(n) = it.get("slug").and_then(|v| v.as_str()) {
                    out.push(n.to_string());
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http::{CannedResponse, Method, MockServer};

    fn make_orch(endpoint: &str) -> DigitalOceanOrchestrator {
        DigitalOceanOrchestrator::with_endpoint("TESTTOKEN", "nyc3", endpoint.to_string())
    }

    #[test]
    fn id_and_region() {
        let orch = make_orch("http://localhost:0");
        assert_eq!(orch.region(), "nyc3");
        assert_eq!(orch.id(), "digitalocean");
    }

    #[test]
    fn create_vm_posts_to_droplets_with_user_data_utf8() {
        let server = MockServer::start();
        server.route(Method::Post, "/droplets", |_| {
            CannedResponse::ok_json(serde_json::json!({"droplet": {"id": 7777}}))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("do-vm"),
            image: "ubuntu-24-04-x64",
            cpus: Some(4),
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).unwrap();
        assert_eq!(id, "7777");

        let captured = server.captured();
        let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        assert_eq!(body["name"], "do-vm");
        assert_eq!(body["region"], "nyc3");
        assert_eq!(body["size"], "s-4vcpu-8gb");
        assert!(body["user_data"].as_str().unwrap().starts_with("#cloud-config"));
    }

    #[test]
    fn lifecycle_round_trip() {
        let server = MockServer::start();
        server.route(Method::Post, "/droplets/7777/actions", |_| {
            CannedResponse::ok_json(serde_json::json!({"action": {"id": 1}}))
        });
        server.route(Method::Post, "/droplets", |_| {
            CannedResponse::ok_json(serde_json::json!({"droplet": {"id": 7777}}))
        });
        server.route(Method::Delete, "/droplets/7777", |_| CannedResponse {
            status: 204,
            body: String::new(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("life"),
            image: "ubuntu-24-04-x64",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).unwrap();
        orch.start_vm(&id).unwrap();
        orch.stop_vm(&id, true).unwrap();
        orch.delete_vm(&id, true).unwrap();

        let captured = server.captured();
        let action_bodies: Vec<serde_json::Value> = captured
            .iter()
            .filter(|r| r.uri.ends_with("/actions"))
            .filter_map(|r| serde_json::from_slice(&r.body).ok())
            .collect();
        assert!(action_bodies.iter().any(|b| b["type"] == "power_on"));
        assert!(action_bodies.iter().any(|b| b["type"] == "power_off"));
    }
}
