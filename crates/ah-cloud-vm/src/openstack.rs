// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Generic OpenStack adapter.
//!
//! Drives an OpenStack Nova endpoint via its REST API. Authentication
//! goes through Keystone v3 (`/v3/auth/tokens`), which mints a
//! `X-Subject-Token` header the adapter forwards on every subsequent
//! Nova call.
//!
//! - Bootstrap ships via Nova `user_data` (base64-encoded per the
//!   OpenStack row of Cloud-VM-Bootstrap-Wire.md §3). The recommended
//!   delivery is config_drive (for SSRF isolation); the adapter sets
//!   `config_drive: true` on the server create.
//! - Image discovery: Glance images tagged `agent-harbor-base-<arch>`
//!   per Cloud-VM-Base-Images.md §4.
//! - Credentials: Keystone v3 (`OS_*` env vars or
//!   `~/.config/openstack/clouds.yaml`).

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

/// Configuration for the OpenStack orchestrator.
#[derive(Debug, Clone)]
pub struct OpenStackConfig {
    /// Keystone v3 auth URL (`https://keystone.example/v3`).
    pub auth_url: String,
    /// Project / tenant name or id.
    pub project: String,
    /// Username for Keystone v3.
    pub username: String,
    /// Password.
    pub password: String,
    /// Region (`RegionOne`, …).
    pub region: String,
    /// Nova service endpoint. When `None`, the adapter discovers it
    /// from the Keystone token's `service_catalog`. Tests provide an
    /// explicit endpoint to bypass token discovery.
    pub nova_endpoint_override: Option<String>,
    /// Pre-minted Keystone token for tests (skip `/auth/tokens`).
    pub token_override: Option<String>,
}

impl OpenStackConfig {
    /// Convenience constructor.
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
            nova_endpoint_override: None,
            token_override: None,
        }
    }
}

/// OpenStack orchestrator.
pub struct OpenStackOrchestrator {
    config: OpenStackConfig,
    http: reqwest::blocking::Client,
    /// Cached token + Nova endpoint resolved at construction time.
    token: Mutex<Option<TokenState>>,
    cache: Mutex<HashMap<String, CachedInstance>>,
}

#[derive(Debug, Clone)]
struct TokenState {
    token: String,
    nova_endpoint: String,
}

#[derive(Debug, Clone)]
struct CachedInstance {
    state: VmState,
    name: String,
    #[allow(dead_code)]
    flavor: String,
}

impl OpenStackOrchestrator {
    /// Construct an orchestrator. If `token_override` is set, no
    /// Keystone call is made; otherwise the first request authenticates
    /// lazily.
    pub fn new(config: OpenStackConfig) -> Self {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("build http client");
        let token = if let (Some(t), Some(ep)) = (
            config.token_override.clone(),
            config.nova_endpoint_override.clone(),
        ) {
            Some(TokenState {
                token: t,
                nova_endpoint: ep,
            })
        } else {
            None
        };
        Self {
            config,
            http,
            token: Mutex::new(token),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Convenience: 5-arg constructor matching the spec preamble.
    pub fn from_keystone(
        auth_url: impl Into<String>,
        project: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
        region: impl Into<String>,
    ) -> Self {
        Self::new(OpenStackConfig::new(
            auth_url, project, username, password, region,
        ))
    }

    /// Configured Keystone URL.
    pub fn auth_url(&self) -> &str {
        &self.config.auth_url
    }
    /// Project.
    pub fn project(&self) -> &str {
        &self.config.project
    }
    /// Region.
    pub fn region(&self) -> &str {
        &self.config.region
    }

    /// Authenticate against Keystone and cache the token + Nova
    /// endpoint. Skipped when `token_override` was supplied.
    fn ensure_token(&self) -> Result<TokenState, VmError> {
        if let Some(t) = self.token.lock().unwrap().clone() {
            return Ok(t);
        }
        let body = json!({
            "auth": {
                "identity": {
                    "methods": ["password"],
                    "password": {
                        "user": {
                            "name": self.config.username,
                            "domain": {"name": "Default"},
                            "password": self.config.password,
                        }
                    }
                },
                "scope": {
                    "project": {
                        "name": self.config.project,
                        "domain": {"name": "Default"},
                    }
                }
            }
        });
        let url = format!("{}/auth/tokens", self.config.auth_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .map_err(|e| VmError::OperationFailed(format!("keystone auth: {e}")))?;
        let status = resp.status();
        let token = resp
            .headers()
            .get("X-Subject-Token")
            .or_else(|| resp.headers().get("x-subject-token"))
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .ok_or_else(|| {
                VmError::OperationFailed(format!(
                    "keystone returned no X-Subject-Token (status {status})"
                ))
            })?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "keystone returned HTTP {status}"
            )));
        }
        // Discover the Nova endpoint from the service-catalog. When
        // `nova_endpoint_override` is set, prefer that.
        let nova_endpoint = if let Some(o) = &self.config.nova_endpoint_override {
            o.clone()
        } else {
            let body: serde_json::Value = resp
                .json()
                .map_err(|e| VmError::OperationFailed(format!("decode keystone body: {e}")))?;
            extract_nova_endpoint(&body, &self.config.region)
                .unwrap_or_else(|| format!("https://nova.{}.example/v2.1", self.config.region))
        };
        let state = TokenState {
            token,
            nova_endpoint,
        };
        *self.token.lock().unwrap() = Some(state.clone());
        Ok(state)
    }

    fn auth(
        &self,
        token: &str,
        req: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        req.header("X-Auth-Token", token)
    }
}

fn extract_nova_endpoint(body: &serde_json::Value, region: &str) -> Option<String> {
    let svcs = body.get("token")?.get("catalog")?.as_array()?;
    for s in svcs {
        if s.get("type").and_then(|v| v.as_str()) == Some("compute") {
            for ep in s.get("endpoints")?.as_array()? {
                if ep.get("interface").and_then(|v| v.as_str()) == Some("public")
                    && ep.get("region").and_then(|v| v.as_str()).unwrap_or("") == region
                {
                    return ep.get("url").and_then(|v| v.as_str()).map(str::to_string);
                }
            }
        }
    }
    None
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
        self.create_vm_with_bootstrap(opts, &payload, &std::collections::BTreeMap::new())
    }
    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        let token = self.ensure_token()?;
        let url = format!("{}/servers/{vm}/action", token.nova_endpoint);
        let resp = self
            .auth(
                &token.token,
                self.http.post(&url).json(&json!({"os-start": null})),
            )
            .send()
            .map_err(|e| VmError::OperationFailed(format!("openstack start: {e}")))?;
        if !resp.status().is_success() && resp.status().as_u16() != 202 {
            return Err(VmError::OperationFailed(format!(
                "openstack start HTTP {}",
                resp.status()
            )));
        }
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Running;
        }
        Ok(())
    }
    fn stop_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let token = self.ensure_token()?;
        let url = format!("{}/servers/{vm}/action", token.nova_endpoint);
        let resp = self
            .auth(
                &token.token,
                self.http.post(&url).json(&json!({"os-stop": null})),
            )
            .send()
            .map_err(|e| VmError::OperationFailed(format!("openstack stop: {e}")))?;
        if !resp.status().is_success() && resp.status().as_u16() != 202 {
            return Err(VmError::OperationFailed(format!(
                "openstack stop HTTP {}",
                resp.status()
            )));
        }
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Stopped;
        }
        Ok(())
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let token = self.ensure_token()?;
        let url = format!("{}/servers/{vm}", token.nova_endpoint);
        let resp = self
            .auth(&token.token, self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("openstack delete: {e}")))?;
        if !resp.status().is_success() && resp.status().as_u16() != 204 {
            return Err(VmError::OperationFailed(format!(
                "openstack delete HTTP {}",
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

impl CloudOrchestrator for OpenStackOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "openstack"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        let cp = choose_carrier(Platform::OpenStack, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        let user_data_b64 = match &cp.carrier {
            BootstrapCarrier::UserData { .. } => cp.carrier.user_data_base64().unwrap_or_default(),
            BootstrapCarrier::SecondStageDescriptor { json_bytes, .. } => {
                ah_cloud_bootstrap::base64_encode(json_bytes)
            }
            other => {
                return Err(VmError::OperationFailed(format!(
                    "OpenStack expects UserData carrier; got {:?}",
                    other
                )));
            }
        };

        let name = opts
            .name
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("ah-vm-{}", uuid::Uuid::new_v4()));
        let flavor = if let Some(cpus) = opts.cpus {
            if cpus >= 8 {
                "m1.large"
            } else if cpus >= 4 {
                "m1.medium"
            } else {
                "m1.small"
            }
        } else {
            "m1.small"
        };

        let token = self.ensure_token()?;
        // I2 (Durable-Execution-State-and-HA §2): stamp the durable-lease tag
        // map (`ah-lease-id` + `ah-owner`, from `ah_local_db::lease_tags`) into
        // the server `metadata` alongside the built-in `ah-vm-id`. OpenStack
        // Nova server metadata is a string->string map (values <=255 chars,
        // arbitrary content), so keys/values are stored verbatim; the
        // reconciler matches a discovered server back to its lease via the
        // metadata `ah-lease-id`/`ah-owner` entries.
        let mut metadata = serde_json::Map::new();
        metadata.insert("ah-vm-id".to_string(), json!(bootstrap.vm_id.clone()));
        for (k, v) in tags {
            metadata.insert(k.clone(), json!(v));
        }
        let body = json!({
            "server": {
                "name": name,
                "imageRef": opts.image,
                "flavorRef": flavor,
                "user_data": user_data_b64,
                "config_drive": true,
                "metadata": serde_json::Value::Object(metadata),
            }
        });
        let url = format!("{}/servers", token.nova_endpoint);
        let resp = self
            .auth(&token.token, self.http.post(&url).json(&body))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("openstack create: {e}")))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| VmError::OperationFailed(format!("read body: {e}")))?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "openstack POST /servers HTTP {status}: {text}"
            )));
        }
        let body: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        // The create response MUST carry the new server id. If it doesn't, we
        // must NOT fabricate one (a bogus id persisted on the lease defeats the
        // reconciler): signal `StateUnknown` so the worker marks the op
        // uncertain and the reconciler adopts the real server by its I2 metadata.
        let Some(id) = body
            .get("server")
            .and_then(|v| v.get("id"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
        else {
            return Err(VmError::StateUnknown(format!(
                "openstack POST /servers for '{name}' returned no server id; reconcile via tagged list"
            )));
        };
        self.cache.lock().unwrap().insert(
            id.clone(),
            CachedInstance {
                state: VmState::Starting,
                name,
                flavor: flavor.to_string(),
            },
        );
        Ok(id)
    }

    /// Reconciler inventory: Nova `GET /servers/detail`, then filter in-process
    /// by the server `metadata` map M2 wrote verbatim. Nova's `/servers/detail`
    /// does accept `metadata`-key query params, but support is inconsistent
    /// across deployments, so we list with detail and AND-match every entry of
    /// `filter.tags` against the server `metadata` in-process. State is mapped
    /// from the Nova `status`; DELETED/SOFT_DELETED servers are skipped.
    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        let token = self.ensure_token()?;
        let url = format!("{}/servers/detail", token.nova_endpoint);
        let resp = self
            .auth(&token.token, self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("openstack list servers: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "openstack GET /servers/detail HTTP {status}"
            )));
        }
        let body: serde_json::Value =
            resp.json().map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let mut out = Vec::new();
        if let Some(arr) = body.get("servers").and_then(|v| v.as_array()) {
            for srv in arr {
                let Some(id) = srv.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let nova_status = srv.get("status").and_then(|v| v.as_str()).unwrap_or("");
                if nova_status == "DELETED" || nova_status == "SOFT_DELETED" {
                    continue;
                }
                let mut tags = std::collections::BTreeMap::new();
                if let Some(map) = srv.get("metadata").and_then(|v| v.as_object()) {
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
                    cloud_resource_uri: Some(format!("{}/servers/{id}", token.nova_endpoint)),
                    state: openstack_status_to_vmstate(nova_status),
                    tags,
                    session_group_id: None,
                    created_at: srv.get("created").and_then(|v| v.as_str()).map(str::to_string),
                });
            }
        }
        Ok(out)
    }
}

/// Map a Nova server `status` to the adapter's [`VmState`].
fn openstack_status_to_vmstate(status: &str) -> VmState {
    match status {
        "ACTIVE" => VmState::Running,
        "SHUTOFF" | "STOPPED" | "SUSPENDED" => VmState::Stopped,
        "BUILD" | "BUILDING" => VmState::Starting,
        "ERROR" => VmState::Error,
        _ => VmState::Starting,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http::{CannedResponse, Method, MockServer};

    fn make_orch(nova_endpoint: &str) -> OpenStackOrchestrator {
        let cfg = OpenStackConfig {
            auth_url: "http://localhost:0/v3".to_string(),
            project: "ah-test".to_string(),
            username: "ah".to_string(),
            password: "secret".to_string(),
            region: "RegionOne".to_string(),
            nova_endpoint_override: Some(nova_endpoint.to_string()),
            token_override: Some("TESTTOKEN".to_string()),
        };
        OpenStackOrchestrator::new(cfg)
    }

    #[test]
    fn id_and_project() {
        let orch = make_orch("http://localhost:0/v2.1");
        assert_eq!(orch.project(), "ah-test");
        assert_eq!(orch.region(), "RegionOne");
        assert_eq!(orch.id(), "openstack");
    }

    /// S7-cloud synthetic-id: a create response without `server.id` must yield
    /// `StateUnknown` (not a fabricated id from the name), so the worker marks
    /// the op uncertain and the reconciler adopts the server by its metadata.
    #[test]
    fn create_without_id_yields_state_unknown() {
        let server = MockServer::start();
        server.route(Method::Post, "/servers", |_| {
            CannedResponse::ok_json(serde_json::json!({"server": {}}))
        });
        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("os-vm"),
            image: "img-1",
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
    fn create_vm_posts_to_servers_with_b64_user_data_and_config_drive() {
        let server = MockServer::start();
        server.route(Method::Post, "/servers", |_| {
            CannedResponse::ok_json(serde_json::json!({"server": {"id": "uuid-1"}}))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("os-vm"),
            image: "img-1",
            cpus: Some(4),
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).unwrap();
        assert_eq!(id, "uuid-1");

        let captured = server.captured();
        let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        assert_eq!(body["server"]["name"], "os-vm");
        assert_eq!(body["server"]["imageRef"], "img-1");
        assert_eq!(body["server"]["flavorRef"], "m1.medium");
        assert_eq!(body["server"]["config_drive"], true);
        let user_data = body["server"]["user_data"].as_str().unwrap();
        let decoded = ah_cloud_bootstrap::base64_decode(user_data).unwrap();
        let yaml = String::from_utf8(decoded).unwrap();
        assert!(yaml.starts_with("#cloud-config"));
        // Auth header.
        assert_eq!(
            captured[0].headers.get("x-auth-token").map(String::as_str),
            Some("TESTTOKEN")
        );
    }

    /// Durable-Execution-State-and-HA M2 / I2: the lease+owner tag map is
    /// stamped into the Nova server `metadata` so the reconciler can match the
    /// created server back to its lease via metadata.
    #[test]
    fn create_vm_with_bootstrap_stamps_lease_and_owner_tags() {
        let server = MockServer::start();
        server.route(Method::Post, "/servers", |_| {
            CannedResponse::ok_json(serde_json::json!({"server": {"id": "uuid-tagged"}}))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("tagged"),
            image: "img-1",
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
        let meta = body["server"]["metadata"].as_object().expect("metadata object");
        assert_eq!(
            meta.get("ah-lease-id").and_then(|v| v.as_str()),
            Some("lease-abc123"),
            "I2: ah-lease-id metadata; got: {body}"
        );
        assert_eq!(
            meta.get("ah-owner").and_then(|v| v.as_str()),
            Some("deploy-xyz"),
            "I2: ah-owner metadata; got: {body}"
        );
    }

    /// Durable-Execution-State-and-HA M3: `list_tagged` lists `/servers/detail`
    /// and filters in-process by the `ah-owner` metadata entry, parsing
    /// `ah-lease-id`/`ah-owner` back out of the server `metadata`. The
    /// other-owner and DELETED servers are dropped.
    #[test]
    fn list_tagged_returns_owner_matching_with_parsed_lease() {
        let server = MockServer::start();
        server.route(Method::Get, "/servers/detail", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "servers": [
                    {
                        "id": "uuid-owned",
                        "status": "ACTIVE",
                        "metadata": {
                            "ah-vm-id": "vm-1",
                            "ah-owner": "deploy-xyz",
                            "ah-lease-id": "lease-abc123"
                        }
                    },
                    {
                        "id": "uuid-other",
                        "status": "ACTIVE",
                        "metadata": {"ah-owner": "other-deploy", "ah-lease-id": "lease-z"}
                    },
                    {
                        "id": "uuid-gone",
                        "status": "DELETED",
                        "metadata": {"ah-owner": "deploy-xyz"}
                    }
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
            "owner match, deleted dropped; got: {found:?}"
        );
        let r = &found[0];
        assert_eq!(r.vm_id, "uuid-owned");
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
    fn lifecycle_dispatches_os_action_endpoints() {
        let server = MockServer::start();
        server.route(Method::Post, "/servers/uuid-1/action", |_| CannedResponse {
            status: 202,
            body: String::new(),
            content_type: "application/json",
        });
        server.route(Method::Post, "/servers", |_| {
            CannedResponse::ok_json(serde_json::json!({"server": {"id": "uuid-1"}}))
        });
        server.route(Method::Delete, "/servers/uuid-1", |_| CannedResponse {
            status: 204,
            body: String::new(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("life"),
            image: "img-1",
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
            .filter(|r| r.uri.ends_with("/action"))
            .filter_map(|r| serde_json::from_slice(&r.body).ok())
            .collect();
        assert!(action_bodies.iter().any(|b| b.get("os-start").is_some()));
        assert!(action_bodies.iter().any(|b| b.get("os-stop").is_some()));
    }
}
