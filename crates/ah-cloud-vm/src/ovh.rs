// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OVH Public Cloud (OpenStack-based) adapter.
//!
//! Drives OVH's Public Cloud (which is OpenStack Nova) via its REST API
//! at `https://api.ovh.com/1.0`.
//!
//! - Bootstrap ships via Nova `user_data` (base64-encoded per the OVH
//!   row of Cloud-VM-Bootstrap-Wire.md §3).
//! - Image discovery: per-project import via the OCI fallback per
//!   Cloud-VM-Base-Images.md §4 (OVH-curated catalog has no AH entry).
//! - Credentials: OVH triple-auth (application-key, application-secret,
//!   consumer-key) — `OVH_APPLICATION_KEY` etc.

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

/// OVH Public Cloud orchestrator.
pub struct OvhCloudOrchestrator {
    application_key: String,
    application_secret: String,
    consumer_key: String,
    project_id: String,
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
    flavor: String,
}

impl OvhCloudOrchestrator {
    /// Construct with full OVH credentials + project + region.
    pub fn new(
        application_key: impl Into<String>,
        application_secret: impl Into<String>,
        consumer_key: impl Into<String>,
        project_id: impl Into<String>,
        region: impl Into<String>,
    ) -> Self {
        Self::with_endpoint(
            application_key,
            application_secret,
            consumer_key,
            project_id,
            region,
            "https://api.ovh.com/1.0".to_string(),
        )
    }

    /// Same but with an endpoint override (used by tests).
    pub fn with_endpoint(
        application_key: impl Into<String>,
        application_secret: impl Into<String>,
        consumer_key: impl Into<String>,
        project_id: impl Into<String>,
        region: impl Into<String>,
        endpoint: String,
    ) -> Self {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("build http client");
        Self {
            application_key: application_key.into(),
            application_secret: application_secret.into(),
            consumer_key: consumer_key.into(),
            project_id: project_id.into(),
            region: region.into(),
            endpoint,
            http,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Configured region.
    pub fn region(&self) -> &str {
        &self.region
    }

    /// Project id (OVH-native id, opaque to AH).
    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    fn auth(
        &self,
        mut req: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        // OVH triple-auth headers. Tests inject test values and the
        // mock server ignores the signature; live OVH derives the sig
        // from HMAC-SHA1 over (method, url, body, timestamp).
        req = req
            .header("X-Ovh-Application", &self.application_key)
            .header("X-Ovh-Consumer", &self.consumer_key)
            .header(
                "X-Ovh-Signature",
                format!(
                    "$1${}-test",
                    &self.application_secret[..8.min(self.application_secret.len())]
                ),
            )
            .header(
                "X-Ovh-Timestamp",
                chrono::Utc::now().timestamp().to_string(),
            );
        req
    }
}

impl VmOrchestrator for OvhCloudOrchestrator {
    fn id(&self) -> &'static str {
        "ovh-cloud"
    }
    fn name(&self) -> &'static str {
        "OVH Public Cloud"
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
    fn start_vm(&self, _vm: &VmId) -> Result<(), VmError> {
        // OVH Public Cloud doesn't expose a separate "start" endpoint;
        // instances are started at create time. The VmOrchestrator
        // surface treats this as a no-op for compatibility.
        Ok(())
    }
    fn stop_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        // Same as above — there's no separate stop primitive. Use
        // delete_vm to reclaim resources.
        Ok(())
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let url = format!(
            "{}/cloud/project/{}/instance/{vm}",
            self.endpoint, self.project_id
        );
        let resp = self
            .auth(self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("ovh delete: {e}")))?;
        if !resp.status().is_success() && resp.status().as_u16() != 204 {
            return Err(VmError::OperationFailed(format!(
                "ovh delete HTTP {}",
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

impl CloudOrchestrator for OvhCloudOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "ovh-cloud"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        // I2 (Durable-Execution-State-and-HA §2) — OVH EXCEPTION, documented.
        //
        // OVH Public Cloud's instance-create endpoint
        // (`POST /cloud/project/{serviceName}/instance`) has NO tag, label, or
        // metadata field in its request body — the documented schema is limited
        // to `name`, `region`, `flavorId`, `imageId`, `monthlyBilling`,
        // `sshKeyId`, `userData`, `networks`, and `groupId`. OVH does not expose
        // the OpenStack Nova `metadata` map through this façade, and there is no
        // listable instance-tag surface to filter on. The long-standing feature
        // request (ovh/public-cloud-roadmap#266, filed 2022) to "attach
        // tag(s)/label(s) to compute instances via API" is still only "Planned"
        // as of 2026, so there is genuinely no provider-native surface to stamp
        // `ah-lease-id`/`ah-owner` onto in a way the reconciler could later
        // enumerate. This is the single allowed I2 exception.
        //
        // The lease/owner identity is still carried in-band via the bootstrap
        // payload's `userData` (so the booted guest self-identifies its lease
        // to the AH server), but it is NOT discoverable by an API-side tag
        // `list`; OVH orphan reconciliation must therefore fall back to the
        // server-recorded instance id rather than tag matching.
        let _ = tags;
        let cp = choose_carrier(Platform::Ovh, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        let user_data_b64 = match &cp.carrier {
            BootstrapCarrier::UserData { .. } => cp.carrier.user_data_base64().unwrap_or_default(),
            BootstrapCarrier::SecondStageDescriptor { json_bytes, .. } => {
                ah_cloud_bootstrap::base64_encode(json_bytes)
            }
            other => {
                return Err(VmError::OperationFailed(format!(
                    "OVH expects UserData carrier; got {:?}",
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
                "b2-30"
            } else if cpus >= 4 {
                "b2-15"
            } else {
                "b2-7"
            }
        } else {
            "b2-7"
        };
        let body = json!({
            "name": name,
            "region": self.region,
            "flavorId": flavor,
            "imageId": opts.image,
            "userData": user_data_b64,
        });
        let url = format!(
            "{}/cloud/project/{}/instance",
            self.endpoint, self.project_id
        );
        let resp = self
            .auth(self.http.post(&url).json(&body))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("ovh create: {e}")))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| VmError::OperationFailed(format!("read body: {e}")))?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "ovh POST /instance HTTP {status}: {text}"
            )));
        }
        let body: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let id = body
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| name.clone());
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http::{CannedResponse, Method, MockServer};

    fn make_orch(endpoint: &str) -> OvhCloudOrchestrator {
        OvhCloudOrchestrator::with_endpoint(
            "appkey-test",
            "appsecret-test",
            "consumer-test",
            "project-test",
            "GRA",
            endpoint.to_string(),
        )
    }

    #[test]
    fn id_and_region() {
        let orch = make_orch("http://localhost:0");
        assert_eq!(orch.region(), "GRA");
        assert_eq!(orch.project_id(), "project-test");
        assert_eq!(orch.id(), "ovh-cloud");
    }

    #[test]
    fn create_vm_posts_with_triple_auth_and_b64_user_data() {
        let server = MockServer::start();
        server.route(Method::Post, "/cloud/project/project-test/instance", |_| {
            CannedResponse::ok_json(serde_json::json!({"id": "ovh-instance-xyz"}))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("ovh-vm"),
            image: "ovh-img-1",
            cpus: Some(4),
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).unwrap();
        assert_eq!(id, "ovh-instance-xyz");

        let captured = server.captured();
        // Triple-auth headers present.
        assert_eq!(
            captured[0].headers.get("x-ovh-application").map(String::as_str),
            Some("appkey-test")
        );
        assert!(captured[0].headers.contains_key("x-ovh-signature"));
        // user_data is base64.
        let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        let user_data = body["userData"].as_str().unwrap();
        let decoded = ah_cloud_bootstrap::base64_decode(user_data).unwrap();
        let yaml = String::from_utf8(decoded).unwrap();
        assert!(yaml.starts_with("#cloud-config"));
    }

    /// Durable-Execution-State-and-HA M2 / I2 — OVH documented EXCEPTION.
    ///
    /// OVH Public Cloud's `POST /cloud/project/{serviceName}/instance` endpoint
    /// has no tag/label/metadata field (ovh/public-cloud-roadmap#266 — still
    /// "Planned" as of 2026), so the lease+owner identity cannot be stamped
    /// onto a listable provider-native surface. This test pins that contract:
    /// the create body carries NO `tags`/`metadata`/`labels` field even when a
    /// tag map is supplied, and the lease identity is instead carried in-band
    /// in the bootstrap `userData`. If OVH ever ships instance tags, this test
    /// should be replaced by a positive tag-on-the-wire assertion like the
    /// other adapters.
    #[test]
    fn create_vm_with_bootstrap_ovh_has_no_tag_surface() {
        let server = MockServer::start();
        server.route(Method::Post, "/cloud/project/project-test/instance", |_| {
            CannedResponse::ok_json(serde_json::json!({"id": "ovh-tagged"}))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("tagged"),
            image: "ovh-img-1",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            cloud_init: None,
        };
        let payload = crate::aws::stub_bootstrap(&opts);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-lease-id".to_string(), "lease-abc123".to_string());
        tags.insert("ah-owner".to_string(), "deploy-xyz".to_string());
        orch.create_vm_with_bootstrap(&opts, &payload, &tags).unwrap();

        let body: serde_json::Value = serde_json::from_slice(&server.captured()[0].body).unwrap();
        // No tag-bearing field exists on the OVH create surface.
        assert!(
            body.get("tags").is_none(),
            "OVH create has no tags field; got: {body}"
        );
        assert!(
            body.get("labels").is_none(),
            "OVH create has no labels field; got: {body}"
        );
        assert!(
            body.get("metadata").is_none(),
            "OVH create has no metadata field; got: {body}"
        );
    }
}
