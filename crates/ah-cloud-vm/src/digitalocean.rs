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

use crate::carrier::{BootstrapCarrier, choose_carrier};
use crate::{CloudOrchestrator, ListFilter, TaggedResource};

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
    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        let url = format!("{}/images/{image}", self.endpoint);
        let resp = self
            .auth(self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("do delete image: {e}")))?;
        let status = resp.status();
        if status.as_u16() == 404 {
            return Err(VmError::NotFound(image.to_string()));
        }
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "do DELETE /v2/images/{image} HTTP {status}"
            )));
        }
        Ok(())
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
    fn image_digest(&self, image: &str) -> Result<String, VmError> {
        let url = format!("{}/images/{image}", self.endpoint);
        let resp = self
            .auth(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("do get image: {e}")))?;
        let status = resp.status();
        if status.as_u16() == 404 {
            return Err(VmError::NotFound(image.to_string()));
        }
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "do GET /v2/images/{image} HTTP {status}"
            )));
        }
        let body: serde_json::Value = resp
            .json()
            .map_err(|e| VmError::OperationFailed(format!("decode image: {e}")))?;
        let Some(image_body) = body.get("image").and_then(|value| value.as_object()) else {
            return Err(VmError::OperationFailed(format!(
                "do GET /v2/images/{image} returned no image object"
            )));
        };
        let resolved_id = provider_id_to_string(image_body.get("id")).ok_or_else(|| {
            VmError::OperationFailed(format!("do GET /v2/images/{image} returned no image id"))
        })?;
        if resolved_id != image {
            return Err(VmError::OperationFailed(format!(
                "do GET /v2/images/{image} returned different image id '{resolved_id}'"
            )));
        }
        if let Some(image_type) = image_body.get("type").and_then(|value| value.as_str()) {
            if image_type != "custom" {
                return Err(VmError::OperationFailed(format!(
                    "do image '{image}' has type '{image_type}', not custom"
                )));
            }
        }
        Ok(image_body
            .get("checksum")
            .and_then(|value| value.as_str())
            .filter(|checksum| !checksum.is_empty())
            .map(str::to_string)
            .unwrap_or(resolved_id))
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
        // The create response MUST carry the new droplet id. If it doesn't, we
        // must NOT fabricate one (a bogus id persisted on the lease defeats the
        // reconciler): signal `StateUnknown` so the worker marks the op
        // uncertain and the reconciler adopts the real droplet by its I2 tags.
        let Some(id) = body
            .get("droplet")
            .and_then(|v| v.get("id"))
            .and_then(|v| v.as_i64())
            .map(|n| n.to_string())
        else {
            return Err(VmError::StateUnknown(format!(
                "do POST /droplets for '{name}' returned no droplet id; reconcile via tagged list"
            )));
        };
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

    /// DigitalOcean custom images are account-scoped image records. GC may
    /// pass the configured droplet region from durable metadata, but any other
    /// explicit scope is refused before calling the global
    /// `DELETE /v2/images/{id}` API.
    fn delete_image_in_region(&self, image: &str, region: Option<&str>) -> Result<(), VmError> {
        let requested_region = region.map(str::trim).filter(|region| !region.is_empty());
        if let Some(region) = requested_region {
            if region != self.region {
                return Err(VmError::OperationFailed(format!(
                    "do image deletion for '{image}' requested scope '{region}', but orchestrator region is '{}'",
                    self.region
                )));
            }
        }
        self.delete_image(image)
    }

    /// Reconciler inventory: `GET /droplets?tag_name=<ah-owner-encoded>`.
    /// DigitalOcean's droplet-list supports a SERVER-SIDE `tag_name` filter
    /// that takes a single tag string. M2 encoded the durable-lease tags as
    /// flat `key:value` strings in the droplet `tags` array (DO tags have no
    /// separate value field), so the owner tag is `ah-owner:<deployment-id>`;
    /// we pass exactly that as `tag_name`. Each returned droplet's `tags`
    /// array is parsed back into a key→value map by splitting on the FIRST
    /// `:` (so a value that itself contains `:` is preserved), reversing the
    /// M2 encoding. If `filter.tags` carries no `ah-owner` we list unfiltered
    /// and post-filter in-process against every requested tag.
    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        let owner = filter.tags.get(crate::lease_owner_key());
        let url = match owner {
            Some(v) => format!(
                "{}/droplets?tag_name={}",
                self.endpoint,
                urlencode(&format!("{}:{}", crate::lease_owner_key(), v))
            ),
            None => format!("{}/droplets", self.endpoint),
        };
        let resp = self
            .auth(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("do list droplets: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "do GET /droplets HTTP {status}"
            )));
        }
        let body: serde_json::Value =
            resp.json().map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let mut out = Vec::new();
        if let Some(arr) = body.get("droplets").and_then(|v| v.as_array()) {
            for d in arr {
                let id = d
                    .get("id")
                    .and_then(|v| v.as_i64())
                    .map(|n| n.to_string())
                    .or_else(|| d.get("id").and_then(|v| v.as_str()).map(str::to_string));
                let Some(id) = id else { continue };
                // Parse the flat `key:value` tag strings back into a map.
                let mut tags = std::collections::BTreeMap::new();
                if let Some(ts) = d.get("tags").and_then(|v| v.as_array()) {
                    for t in ts {
                        if let Some(s) = t.as_str() {
                            if let Some((k, v)) = s.split_once(':') {
                                tags.insert(k.to_string(), v.to_string());
                            }
                        }
                    }
                }
                // AND-combined in-process safety net: every requested tag must
                // match (server-side filter already narrows by owner).
                if !filter.tags.iter().all(|(k, v)| tags.get(k) == Some(v)) {
                    continue;
                }
                let state = d
                    .get("status")
                    .and_then(|v| v.as_str())
                    .map(do_status_to_vmstate)
                    .unwrap_or(VmState::Starting);
                out.push(TaggedResource {
                    vm_id: id.clone(),
                    cloud_resource_uri: Some(format!("{}/droplets/{id}", self.endpoint)),
                    state,
                    tags,
                    session_group_id: None,
                    created_at: d.get("created_at").and_then(|v| v.as_str()).map(str::to_string),
                });
            }
        }
        Ok(out)
    }
}

/// Map a DigitalOcean droplet `status` to the adapter's [`VmState`].
fn do_status_to_vmstate(status: &str) -> VmState {
    match status {
        "active" => VmState::Running,
        "off" => VmState::Stopped,
        "new" => VmState::Starting,
        _ => VmState::Starting,
    }
}

fn provider_id_to_string(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(|value| value.as_u64().map(|id| id.to_string()))
        .or_else(|| value.and_then(|value| value.as_str().map(str::to_string)))
        .filter(|id| !id.is_empty())
}

/// Minimal percent-encoding for a query-string value (DO `tag_name` may
/// contain `:`). Encodes everything outside the unreserved set.
fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => {
                use std::fmt::Write;
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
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
    fn image_digest_gets_custom_image_with_bearer_auth() {
        let server = MockServer::start();
        server.route(Method::Get, "/images/314159", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "image": {
                    "id": 314159,
                    "name": "agent-harbor-base-x86_64-2026.06.10",
                    "type": "custom",
                    "checksum": "sha256:abc123"
                }
            }))
        });

        let orch = make_orch(&server.base_url);
        let digest = orch.image_digest("314159").expect("resolve image digest");

        assert_eq!(digest, "sha256:abc123");
        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method, Method::Get);
        assert_eq!(captured[0].uri, "/images/314159");
        assert_eq!(
            captured[0].headers.get("authorization").map(String::as_str),
            Some("Bearer TESTTOKEN")
        );
    }

    #[test]
    fn image_digest_falls_back_to_id_without_checksum() {
        let server = MockServer::start();
        server.route(Method::Get, "/images/314159", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "image": {
                    "id": 314159,
                    "name": "agent-harbor-base-x86_64-2026.06.10",
                    "type": "custom"
                }
            }))
        });

        let orch = make_orch(&server.base_url);
        let digest = orch.image_digest("314159").expect("resolve image digest");

        assert_eq!(digest, "314159");
    }

    #[test]
    fn image_digest_rejects_non_custom_image_type() {
        let server = MockServer::start();
        server.route(Method::Get, "/images/314159", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "image": {
                    "id": 314159,
                    "name": "ubuntu-24-04-x64",
                    "type": "distribution"
                }
            }))
        });

        let orch = make_orch(&server.base_url);
        let err = orch
            .image_digest("314159")
            .expect_err("non-custom image must not resolve as custom");

        assert!(format!("{err}").contains("not custom"));
    }

    #[test]
    fn image_digest_maps_404_to_not_found() {
        let server = MockServer::start();
        server.route(Method::Get, "/images/314159", |_| CannedResponse {
            status: 404,
            body: String::new(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        let err = orch
            .image_digest("314159")
            .expect_err("missing custom image should be NotFound");

        assert!(matches!(err, VmError::NotFound(image) if image == "314159"));
    }

    #[test]
    fn delete_image_deletes_custom_image_with_bearer_auth() {
        let server = MockServer::start();
        server.route(Method::Delete, "/images/314159", |_| CannedResponse {
            status: 204,
            body: String::new(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        orch.delete_image("314159").expect("delete custom image");

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method, Method::Delete);
        assert_eq!(captured[0].uri, "/images/314159");
        assert_eq!(
            captured[0].headers.get("authorization").map(String::as_str),
            Some("Bearer TESTTOKEN")
        );
    }

    #[test]
    fn delete_image_maps_404_to_not_found() {
        let server = MockServer::start();
        server.route(Method::Delete, "/images/314159", |_| CannedResponse {
            status: 404,
            body: String::new(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        let err = orch
            .delete_image("314159")
            .expect_err("missing custom image should be NotFound");

        assert!(matches!(err, VmError::NotFound(image) if image == "314159"));
        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method, Method::Delete);
        assert_eq!(captured[0].uri, "/images/314159");
        assert_eq!(
            captured[0].headers.get("authorization").map(String::as_str),
            Some("Bearer TESTTOKEN")
        );
    }

    #[test]
    fn delete_image_in_region_allows_configured_region_only() {
        let server = MockServer::start();
        server.route(Method::Delete, "/images/314159", |_| CannedResponse {
            status: 204,
            body: String::new(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        orch.delete_image_in_region("314159", Some("nyc3"))
            .expect("configured region scope should be allowed");
        let err = orch
            .delete_image_in_region("314159", Some("sfo3"))
            .expect_err("unrelated region scope should fail closed");

        assert!(format!("{err}").contains("requested scope 'sfo3'"));
        assert_eq!(
            server.captured().len(),
            1,
            "unrelated scope must not call DELETE"
        );
    }

    /// S7-cloud synthetic-id: a create response without `droplet.id` must yield
    /// `StateUnknown` (not a fabricated id from the name), so the worker marks
    /// the op uncertain and the reconciler adopts the droplet by its tags.
    #[test]
    fn create_without_id_yields_state_unknown() {
        let server = MockServer::start();
        server.route(Method::Post, "/droplets", |_| {
            CannedResponse::ok_json(serde_json::json!({"droplet": {}}))
        });
        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("do-vm"),
            image: "ubuntu-24-04-x64",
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
            ssh_user: None,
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

    /// Durable-Execution-State-and-HA M3: `list_tagged` filters droplets by the
    /// `ah-owner:<deployment>` tag (server-side `tag_name`) and parses the flat
    /// `key:value` droplet tags back into a map. Only the owner-matching droplet
    /// is returned, with its `ah-lease-id` recovered.
    #[test]
    fn list_tagged_returns_owner_matching_with_parsed_lease() {
        let server = MockServer::start();
        server.route(Method::Get, "/droplets", |req| {
            // The adapter must request the server-side owner tag filter.
            assert!(
                req.uri.contains("tag_name=ah-owner") && req.uri.contains("deploy-xyz"),
                "list must filter by tag_name=ah-owner:deploy-xyz; got uri: {}",
                req.uri
            );
            // Simulate server-side filtering: return ONLY the matching droplet
            // (the other-owner droplet is excluded by the tag_name filter).
            CannedResponse::ok_json(serde_json::json!({
                "droplets": [{
                    "id": 7777,
                    "status": "active",
                    "tags": [
                        "ah-vm-id:vm-1",
                        "ah-owner:deploy-xyz",
                        "ah-lease-id:lease-abc123"
                    ],
                }]
            }))
        });

        let orch = make_orch(&server.base_url);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-owner".to_string(), "deploy-xyz".to_string());
        let found = orch.list_tagged(&ListFilter { tags }).expect("list_tagged");
        assert_eq!(
            found.len(),
            1,
            "only the owner-matching droplet; got: {found:?}"
        );
        let r = &found[0];
        assert_eq!(r.vm_id, "7777");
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

    /// The in-process AND filter drops a droplet whose owner does not match
    /// (e.g. when the mock returns extra droplets), proving the parse+match is
    /// real and not a trivial pass-through.
    #[test]
    fn list_tagged_in_process_filter_drops_other_owner() {
        let server = MockServer::start();
        server.route(Method::Get, "/droplets", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "droplets": [
                    {"id": 1, "status": "active",
                     "tags": ["ah-owner:deploy-xyz", "ah-lease-id:lease-1"]},
                    {"id": 2, "status": "active",
                     "tags": ["ah-owner:other-deploy", "ah-lease-id:lease-2"]},
                    {"id": 3, "status": "off", "tags": ["no-owner-tag"]}
                ]
            }))
        });
        let orch = make_orch(&server.base_url);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-owner".to_string(), "deploy-xyz".to_string());
        let found = orch.list_tagged(&ListFilter { tags }).expect("list_tagged");
        assert_eq!(
            found.len(),
            1,
            "only droplet 1 matches owner; got: {found:?}"
        );
        assert_eq!(found[0].vm_id, "1");
        assert_eq!(
            found[0].tags.get("ah-lease-id").map(String::as_str),
            Some("lease-1")
        );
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
            ssh_user: None,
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
