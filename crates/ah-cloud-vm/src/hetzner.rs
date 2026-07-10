// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hetzner Cloud adapter.
//!
//! Drives Hetzner Cloud via its REST API at `https://api.hetzner.cloud/v1`.
//!
//! - Bootstrap ships via the `user_data` field on `POST /servers`
//!   (utf-8 cloud-init YAML, no base64 wrap — per the Hetzner row of
//!   Cloud-VM-Bootstrap-Wire.md §3). The image MUST firewall IMDS
//!   aggressively because Hetzner IMDS is unauthenticated.
//! - Image discovery: per-tenant snapshot import via the OCI fallback
//!   per Cloud-VM-Base-Images.md §4 (no cross-tenant marketplace).
//! - Credentials: `HCLOUD_TOKEN` env var.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use ah_cloud_bootstrap::{BootstrapPayload, Platform, RenderContext};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};
use serde_json::json;

use crate::carrier::{BootstrapCarrier, choose_carrier};
use crate::{BuildImageOutcome, BuildImageRequest, CloudOrchestrator, ListFilter, TaggedResource};

/// Hetzner Cloud orchestrator.
pub struct HetznerCloudOrchestrator {
    api_token: String,
    location: String,
    endpoint: String,
    http: reqwest::blocking::Client,
    cache: Mutex<HashMap<String, CachedInstance>>,
    /// Path to the `build_image` snapshot-id cache (`<arch>-<version>` →
    /// Hetzner snapshot id). When `None`, falls back to the per-user
    /// cache dir. See [`Self::with_image_cache_path`].
    image_cache_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct CachedInstance {
    state: VmState,
    name: String,
    #[allow(dead_code)]
    server_type: String,
}

impl HetznerCloudOrchestrator {
    /// Construct with API token + location.
    pub fn new(api_token: impl Into<String>, location: impl Into<String>) -> Self {
        Self::with_endpoint(
            api_token,
            location,
            "https://api.hetzner.cloud/v1".to_string(),
        )
    }

    /// Same but with an endpoint override (used by tests).
    pub fn with_endpoint(
        api_token: impl Into<String>,
        location: impl Into<String>,
        endpoint: String,
    ) -> Self {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("build http client");
        Self {
            api_token: api_token.into(),
            location: location.into(),
            endpoint,
            http,
            cache: Mutex::new(HashMap::new()),
            image_cache_path: None,
        }
    }

    /// Override the `build_image` snapshot-id cache path (tests point
    /// this at a tempdir; production uses the per-user cache dir).
    pub fn with_image_cache_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.image_cache_path = Some(path.into());
        self
    }

    /// Configured location.
    pub fn location(&self) -> &str {
        &self.location
    }

    fn auth(&self, req: reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder {
        req.header("Authorization", format!("Bearer {}", self.api_token))
    }

    /// Resolve the `build_image` snapshot-id cache file.
    fn image_cache_file(&self) -> PathBuf {
        self.image_cache_path.clone().unwrap_or_else(|| {
            let base = std::env::var_os("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
                .unwrap_or_else(std::env::temp_dir);
            base.join("agent-harbor").join("hetzner-images.json")
        })
    }

    /// Look up a previously-cached snapshot id by `<arch>-<version>` key.
    fn read_cached_snapshot(&self, key: &str) -> Option<String> {
        let data = std::fs::read_to_string(self.image_cache_file()).ok()?;
        let map: serde_json::Value = serde_json::from_str(&data).ok()?;
        map.get(key).and_then(|v| v.as_str()).map(str::to_string)
    }

    /// Persist `<arch>-<version>` → snapshot id, merging into any
    /// existing cache file.
    fn write_cached_snapshot(&self, key: &str, id: &str) {
        let path = self.image_cache_file();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut map = std::fs::read_to_string(&path)
            .ok()
            .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        map.insert(key.to_string(), serde_json::Value::String(id.to_string()));
        if let Ok(s) = serde_json::to_string_pretty(&serde_json::Value::Object(map)) {
            let _ = std::fs::write(&path, s);
        }
    }

    /// Find an existing Hetzner snapshot whose `description` matches the
    /// AH-canonical image name (idempotent reuse of a prior import).
    /// Hetzner snapshot ids are integers; returned stringified.
    fn find_snapshot_by_description(&self, name: &str) -> Result<Option<String>, VmError> {
        let url = format!("{}/images?type=snapshot", self.endpoint);
        let resp = self
            .auth(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("hetzner list images: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "hetzner GET /images HTTP {}",
                resp.status()
            )));
        }
        let body: serde_json::Value = resp
            .json()
            .map_err(|e| VmError::OperationFailed(format!("decode images: {e}")))?;
        if let Some(arr) = body.get("images").and_then(|v| v.as_array()) {
            for img in arr {
                if img.get("description").and_then(|v| v.as_str()) == Some(name) {
                    if let Some(id) = img.get("id") {
                        if let Some(n) = id.as_i64() {
                            return Ok(Some(n.to_string()));
                        }
                        if let Some(s) = id.as_str() {
                            return Ok(Some(s.to_string()));
                        }
                    }
                }
            }
        }
        Ok(None)
    }
}

impl VmOrchestrator for HetznerCloudOrchestrator {
    fn id(&self) -> &'static str {
        "hetzner-cloud"
    }
    fn name(&self) -> &'static str {
        "Hetzner Cloud"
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
    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        let url = format!("{}/images/{image}", self.endpoint);
        let resp = self
            .auth(self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("hetzner delete image: {e}")))?;
        let status = resp.status();
        if status.as_u16() == 404 {
            return Err(VmError::NotFound(image.to_string()));
        }
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "hetzner DELETE /images/{image} HTTP {status}"
            )));
        }
        Ok(())
    }
    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        let payload = crate::aws::stub_bootstrap(opts);
        self.create_vm_with_bootstrap(opts, &payload, &std::collections::BTreeMap::new())
    }
    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        let url = format!("{}/servers/{vm}/actions/poweron", self.endpoint);
        let resp = self
            .auth(self.http.post(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("hetzner poweron: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "hetzner poweron HTTP {}",
                resp.status()
            )));
        }
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Running;
        }
        Ok(())
    }
    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let action = if force { "poweroff" } else { "shutdown" };
        let url = format!("{}/servers/{vm}/actions/{action}", self.endpoint);
        let resp = self
            .auth(self.http.post(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("hetzner stop: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "hetzner {action} HTTP {}",
                resp.status()
            )));
        }
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Stopped;
        }
        Ok(())
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let url = format!("{}/servers/{vm}", self.endpoint);
        let resp = self
            .auth(self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("hetzner delete: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "hetzner delete HTTP {}",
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
            .map_err(|e| VmError::OperationFailed(format!("hetzner get image: {e}")))?;
        let status = resp.status();
        if status.as_u16() == 404 {
            return Err(VmError::NotFound(image.to_string()));
        }
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "hetzner GET /images/{image} HTTP {status}"
            )));
        }
        let body: serde_json::Value = resp
            .json()
            .map_err(|e| VmError::OperationFailed(format!("decode image: {e}")))?;
        let Some(image_body) = body.get("image").and_then(|value| value.as_object()) else {
            return Err(VmError::OperationFailed(format!(
                "hetzner GET /images/{image} returned no image object"
            )));
        };
        let resolved_id = provider_id_to_string(image_body.get("id")).ok_or_else(|| {
            VmError::OperationFailed(format!("hetzner GET /images/{image} returned no image id"))
        })?;
        if resolved_id != image {
            return Err(VmError::OperationFailed(format!(
                "hetzner GET /images/{image} returned different image id '{resolved_id}'"
            )));
        }
        if let Some(image_type) = image_body.get("type").and_then(|value| value.as_str()) {
            if image_type != "snapshot" {
                return Err(VmError::OperationFailed(format!(
                    "hetzner image '{image}' has type '{image_type}', not snapshot"
                )));
            }
        }
        Ok(resolved_id)
    }
}

impl CloudOrchestrator for HetznerCloudOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "hetzner-cloud"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        let cp = choose_carrier(Platform::Hetzner, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        let user_data = match &cp.carrier {
            BootstrapCarrier::UserData { .. } => cp.carrier.user_data_string().unwrap_or_default(),
            BootstrapCarrier::SecondStageDescriptor { json_bytes, .. } => {
                String::from_utf8_lossy(json_bytes).to_string()
            }
            other => {
                return Err(VmError::OperationFailed(format!(
                    "Hetzner expects UserData carrier; got {:?}",
                    other
                )));
            }
        };

        let name = opts
            .name
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("ah-vm-{}", uuid::Uuid::new_v4()));
        let server_type = if let Some(cpus) = opts.cpus {
            if cpus >= 8 {
                "cpx41"
            } else if cpus >= 4 {
                "cpx31"
            } else {
                "cpx21"
            }
        } else {
            "cpx21"
        };
        // I2 (Durable-Execution-State-and-HA §2): stamp the durable-lease tag
        // map (`ah-lease-id` + `ah-owner`, from `ah_local_db::lease_tags`) onto
        // the Hetzner server `labels` alongside the built-in `ah-vm-id`.
        // Hetzner label values accept `[A-Za-z0-9_.-]` (<=63 chars), which
        // comfortably covers the `ah-lease-id`/`ah-owner` keys and the
        // deployment/lease id values, so they are stored verbatim. The
        // reconciler matches a discovered server back to its lease via a
        // label-selector `list` on these labels.
        let mut labels = serde_json::Map::new();
        labels.insert("ah-vm-id".to_string(), json!(bootstrap.vm_id.clone()));
        for (k, v) in tags {
            labels.insert(k.clone(), json!(v));
        }
        let body = json!({
            "name": name,
            "server_type": server_type,
            "location": self.location,
            "image": opts.image,
            "user_data": user_data,
            "labels": serde_json::Value::Object(labels),
        });
        let url = format!("{}/servers", self.endpoint);
        let resp = self
            .auth(self.http.post(&url).json(&body))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("hetzner create: {e}")))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| VmError::OperationFailed(format!("read body: {e}")))?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "hetzner POST /servers HTTP {status}: {text}"
            )));
        }
        let body: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        // The create response MUST carry the new server id. If it doesn't, we
        // must NOT fabricate one (a bogus id persisted on the lease defeats the
        // reconciler): signal `StateUnknown` so the worker marks the op
        // uncertain and the reconciler adopts the real server by its I2 labels.
        let Some(id) = body
            .get("server")
            .and_then(|v| v.get("id"))
            .and_then(|v| v.as_i64())
            .map(|n| n.to_string())
        else {
            return Err(VmError::StateUnknown(format!(
                "hetzner POST /servers for '{name}' returned no server id; reconcile via tagged list"
            )));
        };
        self.cache.lock().unwrap().insert(
            id.clone(),
            CachedInstance {
                state: VmState::Starting,
                name,
                server_type: server_type.to_string(),
            },
        );
        Ok(id)
    }

    fn list_regions(&self) -> Result<Vec<String>, VmError> {
        let url = format!("{}/locations", self.endpoint);
        let resp = self
            .auth(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("hetzner locations: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "hetzner locations HTTP {}",
                resp.status()
            )));
        }
        let body: serde_json::Value =
            resp.json().map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let mut out = Vec::new();
        if let Some(arr) = body.get("locations").and_then(|v| v.as_array()) {
            for it in arr {
                if let Some(n) = it.get("name").and_then(|v| v.as_str()) {
                    out.push(n.to_string());
                }
            }
        }
        Ok(out)
    }

    /// Hetzner snapshots are account-scoped image records. GC may pass the
    /// configured location from durable metadata, but any other explicit scope
    /// is refused before calling the global `DELETE /images/{id}` API.
    fn delete_image_in_region(&self, image: &str, region: Option<&str>) -> Result<(), VmError> {
        let requested_region = region.map(str::trim).filter(|region| !region.is_empty());
        if let Some(region) = requested_region {
            if region != self.location {
                return Err(VmError::OperationFailed(format!(
                    "hetzner image deletion for '{image}' requested scope '{region}', but orchestrator location is '{}'",
                    self.location
                )));
            }
        }
        self.delete_image(image)
    }

    /// SC29 (AF 4.2): Hetzner has no native URL-import API, so this is the
    /// §5.2 "per-tenant import via adapter helper" pattern. The expensive
    /// part — boot a temp server, `dd` the §6 fallback artifact, snapshot,
    /// delete — is performed by `hcloud-upload-image` against a live
    /// project. `build_image` makes that idempotent and cached:
    ///
    /// 1. return the cached snapshot id for `<arch>-<version>` if present;
    /// 2. else reuse an existing snapshot whose description matches the
    ///    canonical name (a prior import) and cache it;
    /// 3. else report that the per-tenant import must run first.
    ///
    /// Kept distinct from [`Self::upload_image`] per the build/upload
    /// split — `build_image` produces/locates the snapshot; uploading the
    /// source artifact is a separate concern handled by the publishing
    /// pipeline (§6 / §7).
    fn build_image(&self, req: &BuildImageRequest) -> Result<BuildImageOutcome, VmError> {
        let cache_key = format!("{}-{}", req.architecture, req.version);

        if let Some(image_id) = self.read_cached_snapshot(&cache_key) {
            return Ok(BuildImageOutcome {
                image_id,
                replicated_to: Vec::new(),
                cached: true,
            });
        }

        if let Some(image_id) = self.find_snapshot_by_description(&req.name)? {
            self.write_cached_snapshot(&cache_key, &image_id);
            return Ok(BuildImageOutcome {
                image_id,
                replicated_to: Vec::new(),
                cached: false,
            });
        }

        Err(VmError::OperationFailed(format!(
            "hetzner build_image: no snapshot described '{}' in this project. \
             Hetzner has no URL-import API; run the per-tenant import first, e.g. \
             `hcloud-upload-image --image-url {} --architecture {} --description {}`, \
             then re-run build_image to cache the snapshot id (Cloud-VM-Base-Images.md §5.2).",
            req.name, req.source_url, req.architecture, req.name
        )))
    }

    /// Reconciler inventory: `GET /servers?label_selector=ah-owner=<value>`.
    /// Hetzner servers carry the lease tags VERBATIM in `labels` (M2), and the
    /// servers-list endpoint supports a SERVER-SIDE `label_selector`
    /// (AND-joined `k=v,k2=v2`). We build the selector from `filter.tags` and
    /// read each server's `labels` map straight back out. An in-process
    /// AND-check guards against a mock/endpoint that ignores the selector.
    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        let url = if filter.tags.is_empty() {
            format!("{}/servers", self.endpoint)
        } else {
            let selector = filter
                .tags
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(",");
            format!(
                "{}/servers?label_selector={}",
                self.endpoint,
                urlencode(&selector)
            )
        };
        let resp = self
            .auth(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("hetzner list servers: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "hetzner GET /servers HTTP {status}"
            )));
        }
        let body: serde_json::Value =
            resp.json().map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let mut out = Vec::new();
        if let Some(arr) = body.get("servers").and_then(|v| v.as_array()) {
            for srv in arr {
                let id = srv
                    .get("id")
                    .and_then(|v| v.as_i64())
                    .map(|n| n.to_string())
                    .or_else(|| srv.get("id").and_then(|v| v.as_str()).map(str::to_string));
                let Some(id) = id else { continue };
                let mut tags = std::collections::BTreeMap::new();
                if let Some(map) = srv.get("labels").and_then(|v| v.as_object()) {
                    for (k, v) in map {
                        if let Some(s) = v.as_str() {
                            tags.insert(k.clone(), s.to_string());
                        }
                    }
                }
                if !filter.tags.iter().all(|(k, v)| tags.get(k) == Some(v)) {
                    continue;
                }
                let state = srv
                    .get("status")
                    .and_then(|v| v.as_str())
                    .map(hetzner_status_to_vmstate)
                    .unwrap_or(VmState::Starting);
                out.push(TaggedResource {
                    vm_id: id.clone(),
                    cloud_resource_uri: Some(format!("{}/servers/{id}", self.endpoint)),
                    state,
                    tags,
                    session_group_id: None,
                    created_at: srv.get("created").and_then(|v| v.as_str()).map(str::to_string),
                });
            }
        }
        Ok(out)
    }
}

/// Map a Hetzner server `status` to the adapter's [`VmState`].
fn hetzner_status_to_vmstate(status: &str) -> VmState {
    match status {
        "running" => VmState::Running,
        "off" | "stopping" => VmState::Stopped,
        "starting" | "initializing" => VmState::Starting,
        _ => VmState::Starting,
    }
}

fn provider_id_to_string(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(|value| value.as_u64().map(|id| id.to_string()))
        .or_else(|| value.and_then(|value| value.as_str().map(str::to_string)))
        .filter(|id| !id.is_empty())
}

/// Minimal percent-encoding for a Hetzner `label_selector` query value.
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

    fn make_orch(endpoint: &str) -> HetznerCloudOrchestrator {
        HetznerCloudOrchestrator::with_endpoint("TESTTOKEN", "fsn1", endpoint.to_string())
    }

    #[test]
    fn id_and_location() {
        let orch = make_orch("http://localhost:0");
        assert_eq!(orch.location(), "fsn1");
        assert_eq!(orch.id(), "hetzner-cloud");
    }

    #[test]
    fn image_digest_gets_snapshot_with_bearer_auth() {
        let server = MockServer::start();
        server.route(Method::Get, "/images/4242", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "image": {
                    "id": 4242,
                    "type": "snapshot",
                    "description": "agent-harbor-base-x86_64-2026.06.10"
                }
            }))
        });

        let orch = make_orch(&server.base_url);
        let digest = orch.image_digest("4242").expect("resolve image digest");

        assert_eq!(digest, "4242");
        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method, Method::Get);
        assert_eq!(captured[0].uri, "/images/4242");
        assert_eq!(
            captured[0].headers.get("authorization").map(String::as_str),
            Some("Bearer TESTTOKEN")
        );
    }

    #[test]
    fn image_digest_maps_404_to_not_found() {
        let server = MockServer::start();
        server.route(Method::Get, "/images/4242", |_| CannedResponse {
            status: 404,
            body: String::new(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        let err = orch.image_digest("4242").expect_err("missing snapshot should be NotFound");

        assert!(matches!(err, VmError::NotFound(image) if image == "4242"));
    }

    #[test]
    fn delete_image_deletes_snapshot_with_bearer_auth() {
        let server = MockServer::start();
        server.route(Method::Delete, "/images/4242", |_| CannedResponse {
            status: 204,
            body: String::new(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        orch.delete_image("4242").expect("delete snapshot");

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method, Method::Delete);
        assert_eq!(captured[0].uri, "/images/4242");
        assert_eq!(
            captured[0].headers.get("authorization").map(String::as_str),
            Some("Bearer TESTTOKEN")
        );
    }

    #[test]
    fn delete_image_maps_404_to_not_found() {
        let server = MockServer::start();
        server.route(Method::Delete, "/images/4242", |_| CannedResponse {
            status: 404,
            body: String::new(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        let err = orch.delete_image("4242").expect_err("missing snapshot should be NotFound");

        assert!(matches!(err, VmError::NotFound(image) if image == "4242"));
        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method, Method::Delete);
        assert_eq!(captured[0].uri, "/images/4242");
        assert_eq!(
            captured[0].headers.get("authorization").map(String::as_str),
            Some("Bearer TESTTOKEN")
        );
    }

    #[test]
    fn delete_image_in_region_allows_configured_location_only() {
        let server = MockServer::start();
        server.route(Method::Delete, "/images/4242", |_| CannedResponse {
            status: 204,
            body: String::new(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        orch.delete_image_in_region("4242", Some("fsn1"))
            .expect("configured location scope should be allowed");
        let err = orch
            .delete_image_in_region("4242", Some("nbg1"))
            .expect_err("unrelated location scope should fail closed");

        assert!(format!("{err}").contains("requested scope 'nbg1'"));
        assert_eq!(
            server.captured().len(),
            1,
            "unrelated scope must not call DELETE"
        );
    }

    /// S7-cloud synthetic-id: a create response without `server.id` must yield
    /// `StateUnknown` (not a fabricated id from the name), so the worker marks
    /// the op uncertain and the reconciler adopts the server by its labels.
    #[test]
    fn create_without_id_yields_state_unknown() {
        let server = MockServer::start();
        server.route(Method::Post, "/servers", |_| {
            CannedResponse::ok_json(serde_json::json!({"server": {}}))
        });
        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("ht-vm"),
            image: "ubuntu-24.04",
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
    fn create_vm_posts_to_servers_with_user_data_utf8() {
        let server = MockServer::start();
        server.route(Method::Post, "/servers", |_| {
            CannedResponse::ok_json(serde_json::json!({"server": {"id": 12345}}))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("ht-vm"),
            image: "ubuntu-24.04",
            cpus: Some(2),
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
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
                .unwrap_or(false)
        );
        let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        assert_eq!(body["name"], "ht-vm");
        assert_eq!(body["image"], "ubuntu-24.04");
        let user_data = body["user_data"].as_str().unwrap();
        assert!(user_data.starts_with("#cloud-config"), "got: {user_data}");
    }

    /// Durable-Execution-State-and-HA M2 / I2: the lease+owner tag map is
    /// stamped onto the Hetzner server `labels` so the reconciler can match
    /// the created server back to its lease by a label-selector `list`.
    #[test]
    fn create_vm_with_bootstrap_stamps_lease_and_owner_tags() {
        let server = MockServer::start();
        server.route(Method::Post, "/servers", |_| {
            CannedResponse::ok_json(serde_json::json!({"server": {"id": 12345}}))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("tagged"),
            image: "ubuntu-24.04",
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
        let labels = body["labels"].as_object().expect("labels object");
        assert_eq!(
            labels.get("ah-lease-id").and_then(|v| v.as_str()),
            Some("lease-abc123"),
            "I2: ah-lease-id label; got: {body}"
        );
        assert_eq!(
            labels.get("ah-owner").and_then(|v| v.as_str()),
            Some("deploy-xyz"),
            "I2: ah-owner label; got: {body}"
        );
    }

    /// Durable-Execution-State-and-HA M3: `list_tagged` issues a server-side
    /// `label_selector=ah-owner=<value>` list and parses the verbatim
    /// `ah-lease-id`/`ah-owner` back out of each server's `labels`. Only the
    /// owner-matching server (returned by the selector) comes back.
    #[test]
    fn list_tagged_returns_owner_matching_with_parsed_lease() {
        let server = MockServer::start();
        server.route(Method::Get, "/servers", |req| {
            assert!(
                req.uri.contains("label_selector=") && req.uri.contains("ah-owner%3Ddeploy-xyz"),
                "list must use label_selector=ah-owner=deploy-xyz; got uri: {}",
                req.uri
            );
            CannedResponse::ok_json(serde_json::json!({
                "servers": [{
                    "id": 12345,
                    "status": "running",
                    "labels": {
                        "ah-vm-id": "vm-1",
                        "ah-owner": "deploy-xyz",
                        "ah-lease-id": "lease-abc123"
                    }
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
            "only the owner-matching server; got: {found:?}"
        );
        let r = &found[0];
        assert_eq!(r.vm_id, "12345");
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

    /// The in-process AND filter drops a server whose owner label differs,
    /// proving the parse+match is real.
    #[test]
    fn list_tagged_drops_other_owner() {
        let server = MockServer::start();
        server.route(Method::Get, "/servers", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "servers": [
                    {"id": 1, "status": "running",
                     "labels": {"ah-owner": "deploy-xyz", "ah-lease-id": "lease-1"}},
                    {"id": 2, "status": "running",
                     "labels": {"ah-owner": "other", "ah-lease-id": "lease-2"}}
                ]
            }))
        });
        let orch = make_orch(&server.base_url);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-owner".to_string(), "deploy-xyz".to_string());
        let found = orch.list_tagged(&ListFilter { tags }).expect("list_tagged");
        assert_eq!(found.len(), 1, "only server 1; got: {found:?}");
        assert_eq!(found[0].vm_id, "1");
        assert_eq!(
            found[0].tags.get("ah-lease-id").map(String::as_str),
            Some("lease-1")
        );
    }

    #[test]
    fn lifecycle_round_trip() {
        let server = MockServer::start();
        server.route(Method::Post, "/servers/12345/actions/", |_| {
            CannedResponse::ok_json(serde_json::json!({"action": {"id": 1}}))
        });
        server.route(Method::Post, "/servers", |_| {
            CannedResponse::ok_json(serde_json::json!({"server": {"id": 12345}}))
        });
        server.route(Method::Delete, "/servers/12345", |_| {
            CannedResponse::ok_json(serde_json::json!({}))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("life"),
            image: "ubuntu-24.04",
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
        assert!(uris.iter().any(|u| u == "/servers"));
        assert!(uris.iter().any(|u| u.ends_with("/poweron")));
        assert!(uris.iter().any(|u| u.ends_with("/poweroff")));
        assert!(uris.iter().any(|u| u == "/servers/12345"));
    }

    // SC29 (AF 4.2): build_image — per-tenant snapshot import (§5.2).
    fn build_req() -> BuildImageRequest {
        BuildImageRequest {
            source_url: "https://ghcr.io/v2/agent-harbor/cloud-vm-base-x86_64/blobs/sha256:abc"
                .to_string(),
            source_sha256: None,
            name: "agent-harbor-base-x86_64-2026.06.10".to_string(),
            architecture: "x86_64".to_string(),
            version: "2026.06.10".to_string(),
        }
    }

    #[test]
    fn build_image_reuses_existing_snapshot_and_caches() {
        let server = MockServer::start();
        server.route(Method::Get, "/images", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "images": [
                    {"id": 111, "type": "snapshot", "description": "some-other-image"},
                    {"id": 4242, "type": "snapshot",
                     "description": "agent-harbor-base-x86_64-2026.06.10"}
                ]
            }))
        });
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("hetzner-images.json");
        let orch =
            HetznerCloudOrchestrator::with_endpoint("TESTTOKEN", "fsn1", server.base_url.clone())
                .with_image_cache_path(&cache);

        let out = orch.build_image(&build_req()).unwrap();
        assert_eq!(out.image_id, "4242", "matches the snapshot by description");
        assert!(!out.cached, "first build is a fresh API lookup");
        assert!(cache.exists(), "snapshot id is cached to meta.json");

        // A second orchestrator whose endpoint would refuse connections
        // proves the second build is served from the cache, not the API.
        let orch2 = HetznerCloudOrchestrator::with_endpoint(
            "TESTTOKEN",
            "fsn1",
            "http://127.0.0.1:1".to_string(),
        )
        .with_image_cache_path(&cache);
        let out2 = orch2.build_image(&build_req()).unwrap();
        assert_eq!(out2.image_id, "4242");
        assert!(out2.cached, "second build is served from the cache");
    }

    #[test]
    fn build_image_errors_when_no_snapshot_exists() {
        let server = MockServer::start();
        server.route(Method::Get, "/images", |_| {
            CannedResponse::ok_json(serde_json::json!({"images": []}))
        });
        let tmp = tempfile::tempdir().unwrap();
        let orch =
            HetznerCloudOrchestrator::with_endpoint("TESTTOKEN", "fsn1", server.base_url.clone())
                .with_image_cache_path(tmp.path().join("c.json"));
        let err = orch.build_image(&build_req()).unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("hcloud-upload-image") && msg.contains("§5.2"),
            "error should point at the per-tenant import; got: {msg}"
        );
    }
}
