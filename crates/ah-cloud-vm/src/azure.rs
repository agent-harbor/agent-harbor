// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Microsoft Azure VM adapter.
//!
//! Drives Azure Resource Manager (ARM) via `https://management.azure.com`.
//!
//! - Bootstrap ships via `properties.osProfile.customData` (base64
//!   per BI1 §3, Azure row).
//! - Image discovery: Shared Image Gallery (ACG) "latest" reference
//!   per Cloud-VM-Base-Images.md §4.
//! - Credentials: AZURE_CLIENT_ID/AZURE_TENANT_ID/AZURE_CLIENT_SECRET
//!   (live-azure feature) or a pre-minted Bearer token in tests.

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

/// Configuration for the Azure VM orchestrator.
#[derive(Debug, Clone)]
pub struct AzureVmConfig {
    /// Subscription id (GUID).
    pub subscription_id: String,
    /// Resource group the VMs live in.
    pub resource_group: String,
    /// Azure region (`eastus`, `westeurope`, …).
    pub location: String,
    /// Endpoint override (defaults to `https://management.azure.com`).
    pub endpoint_override: Option<String>,
    /// OAuth2 bearer token from `https://login.microsoftonline.com/<tenant>/oauth2/v2.0/token`.
    pub bearer_token: Option<String>,
    /// Default VM size if `VmCreateOptions.cpus` is None.
    pub default_vm_size: String,
}

impl AzureVmConfig {
    /// Convenience constructor with sensible defaults.
    pub fn new(
        subscription_id: impl Into<String>,
        resource_group: impl Into<String>,
        location: impl Into<String>,
    ) -> Self {
        Self {
            subscription_id: subscription_id.into(),
            resource_group: resource_group.into(),
            location: location.into(),
            endpoint_override: None,
            bearer_token: None,
            default_vm_size: "Standard_B2ms".to_string(),
        }
    }
}

/// Azure VM orchestrator.
pub struct AzureVmOrchestrator {
    config: AzureVmConfig,
    endpoint: String,
    http: reqwest::blocking::Client,
    cache: Mutex<HashMap<String, CachedInstance>>,
}

#[derive(Debug, Clone)]
struct CachedInstance {
    state: VmState,
    name: String,
    #[allow(dead_code)]
    vm_size: String,
}

impl AzureVmOrchestrator {
    /// Construct from a config.
    pub fn new(config: AzureVmConfig) -> Result<Self, VmError> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| VmError::OperationFailed(format!("build http client: {e}")))?;
        let endpoint = config
            .endpoint_override
            .clone()
            .unwrap_or_else(|| "https://management.azure.com".to_string());
        Ok(Self {
            config,
            endpoint,
            http,
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// Subscription.
    pub fn subscription_id(&self) -> &str {
        &self.config.subscription_id
    }

    /// Resource group.
    pub fn resource_group(&self) -> &str {
        &self.config.resource_group
    }

    /// Location.
    pub fn location(&self) -> &str {
        &self.config.location
    }

    fn vm_url(&self, vm_name: &str) -> String {
        format!(
            "{}/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Compute/virtualMachines/{vm_name}?api-version=2024-03-01",
            self.endpoint, self.config.subscription_id, self.config.resource_group
        )
    }

    fn vm_action_url(&self, vm_name: &str, action: &str) -> String {
        format!(
            "{}/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Compute/virtualMachines/{vm_name}/{action}?api-version=2024-03-01",
            self.endpoint, self.config.subscription_id, self.config.resource_group
        )
    }

    fn managed_image_url(&self, image_name: &str) -> String {
        let image_name = azure_path_segment(image_name);
        format!(
            "{}/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Compute/images/{image_name}?api-version=2024-03-01",
            self.endpoint, self.config.subscription_id, self.config.resource_group
        )
    }

    fn auth_req(
        &self,
        mut req: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        if let Some(tok) = &self.config.bearer_token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        req
    }

    fn put_json(&self, url: &str, body: &serde_json::Value) -> Result<serde_json::Value, VmError> {
        let resp = self
            .auth_req(self.http.put(url).json(body))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("azure put: {e}")))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| VmError::OperationFailed(format!("read body: {e}")))?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "azure PUT returned HTTP {status}: {text}"
            )));
        }
        serde_json::from_str(&text).or_else(|_| Ok(serde_json::json!({"raw": text})))
    }

    fn post_action(&self, url: &str) -> Result<(), VmError> {
        let resp = self
            .auth_req(self.http.post(url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("azure post: {e}")))?;
        let status = resp.status();
        if !status.is_success() && status.as_u16() != 202 {
            let text = resp.text().unwrap_or_default();
            return Err(VmError::OperationFailed(format!(
                "azure POST returned HTTP {status}: {text}"
            )));
        }
        Ok(())
    }
}

impl VmOrchestrator for AzureVmOrchestrator {
    fn id(&self) -> &'static str {
        "azure-vm"
    }
    fn name(&self) -> &'static str {
        "Azure Virtual Machines"
    }
    fn supported_platforms(&self) -> &'static [&'static str] {
        &["linux", "windows"]
    }
    fn is_available(&self) -> bool {
        true
    }
    fn list_images(&self) -> Result<Vec<String>, VmError> {
        Ok(vec![])
    }

    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        let url = self.managed_image_url(image);
        let resp = self
            .auth_req(self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("azure delete image: {e}")))?;
        let status = resp.status();
        match status.as_u16() {
            200 | 202 => Ok(()),
            204 | 404 => Err(VmError::NotFound(image.to_string())),
            _ => {
                let text = resp.text().unwrap_or_default();
                Err(VmError::OperationFailed(format!(
                    "azure DELETE managed image '{image}' HTTP {status}: {text}"
                )))
            }
        }
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        let payload = crate::aws::stub_bootstrap(opts);
        self.create_vm_with_bootstrap(opts, &payload, &std::collections::BTreeMap::new())
    }

    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        self.post_action(&self.vm_action_url(vm, "start"))?;
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Running;
        }
        Ok(())
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let action = if force { "powerOff" } else { "deallocate" };
        self.post_action(&self.vm_action_url(vm, action))?;
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Stopped;
        }
        Ok(())
    }

    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let url = self.vm_url(vm);
        let resp = self
            .auth_req(self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("azure delete: {e}")))?;
        if !resp.status().is_success() && resp.status().as_u16() != 202 {
            return Err(VmError::OperationFailed(format!(
                "azure delete returned HTTP {}",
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
        let url = self.managed_image_url(image);
        let resp = self
            .auth_req(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("azure get image: {e}")))?;
        let status = resp.status();
        if status.as_u16() == 404 {
            return Err(VmError::NotFound(image.to_string()));
        }
        if !status.is_success() {
            let text = resp.text().unwrap_or_default();
            return Err(VmError::OperationFailed(format!(
                "azure GET managed image '{image}' HTTP {status}: {text}"
            )));
        }
        let body: serde_json::Value = resp
            .json()
            .map_err(|e| VmError::OperationFailed(format!("decode image: {e}")))?;
        let id = body.get("id").and_then(|value| value.as_str());
        match id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => Ok(id.to_string()),
            None => Err(VmError::OperationFailed(format!(
                "azure GET managed image '{image}' returned no stable id"
            ))),
        }
    }
}

impl CloudOrchestrator for AzureVmOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "azure-vm"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        let cp = choose_carrier(Platform::Azure, bootstrap, &RenderContext::default())
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        let custom_data_b64 = match &cp.carrier {
            BootstrapCarrier::UserData { .. } => cp.carrier.user_data_base64().unwrap_or_default(),
            BootstrapCarrier::SecondStageDescriptor { json_bytes, .. } => {
                ah_cloud_bootstrap::base64_encode(json_bytes)
            }
            other => {
                return Err(VmError::OperationFailed(format!(
                    "Azure expects UserData carrier; got {:?}",
                    other
                )));
            }
        };

        let name = opts
            .name
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("ah-vm-{}", uuid::Uuid::new_v4()));
        let vm_size = if let Some(cpus) = opts.cpus {
            if cpus >= 8 {
                "Standard_D8s_v5"
            } else if cpus >= 4 {
                "Standard_D4s_v5"
            } else {
                "Standard_B2ms"
            }
        } else {
            self.config.default_vm_size.as_str()
        };

        // Azure VM resource. The image reference uses ACG ("latest") per
        // Cloud-VM-Base-Images.md §4.
        let image_reference = if opts.image.contains('/') {
            // Full ACG version path.
            json!({"id": opts.image})
        } else {
            json!({
                "id": format!(
                    "/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Compute/galleries/ahgallery/images/{}/versions/latest",
                    self.config.subscription_id, self.config.resource_group,
                    opts.image.split('@').next().unwrap_or(opts.image)
                )
            })
        };
        // I2 (Durable-Execution-State-and-HA §2): stamp the durable-lease tag
        // map (`ah-lease-id` + `ah-owner`, from `ah_local_db::lease_tags`) onto
        // the Azure VM `tags` map alongside the built-in `ah-vm-id`. Azure tag
        // keys/values accept arbitrary strings (key <=512, value <=256 chars),
        // so the raw `ah-lease-id`/`ah-owner` keys and `<deployment-id>` values
        // are stored verbatim; the reconciler matches a discovered VM back to
        // its lease by these tags.
        let mut tag_map = serde_json::Map::new();
        tag_map.insert("ah-vm-id".to_string(), json!(bootstrap.vm_id.clone()));
        for (k, v) in tags {
            tag_map.insert(k.clone(), json!(v));
        }
        let body = json!({
            "location": self.config.location,
            "tags": serde_json::Value::Object(tag_map),
            "properties": {
                "hardwareProfile": {"vmSize": vm_size},
                "storageProfile": {
                    "imageReference": image_reference,
                    "osDisk": {
                        "createOption": "FromImage",
                        "managedDisk": {"storageAccountType": "Premium_LRS"},
                    },
                },
                "osProfile": {
                    "computerName": name,
                    "adminUsername": "admin",
                    "customData": custom_data_b64,
                    "linuxConfiguration": {
                        "disablePasswordAuthentication": true,
                        "ssh": {
                            "publicKeys": [{
                                "path": "/home/admin/.ssh/authorized_keys",
                                "keyData": bootstrap.creator.ssh_authorized_key.clone(),
                            }],
                        },
                    },
                },
                "networkProfile": {
                    "networkInterfaces": [{
                        "id": format!(
                            "/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Network/networkInterfaces/{}",
                            self.config.subscription_id, self.config.resource_group, name
                        ),
                    }],
                },
            },
        });
        let url = self.vm_url(&name);
        self.put_json(&url, &body)?;

        self.cache.lock().unwrap().insert(
            name.clone(),
            CachedInstance {
                state: VmState::Starting,
                name: name.clone(),
                vm_size: vm_size.to_string(),
            },
        );
        Ok(name)
    }

    fn list_regions(&self) -> Result<Vec<String>, VmError> {
        let url = format!(
            "{}/subscriptions/{}/locations?api-version=2022-12-01",
            self.endpoint, self.config.subscription_id
        );
        let resp = self
            .auth_req(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("azure regions: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "azure regions returned HTTP {}",
                resp.status()
            )));
        }
        let body: serde_json::Value =
            resp.json().map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let mut out = Vec::new();
        if let Some(items) = body.get("value").and_then(|v| v.as_array()) {
            for it in items {
                if let Some(n) = it.get("name").and_then(|v| v.as_str()) {
                    out.push(n.to_string());
                }
            }
        }
        Ok(out)
    }

    /// Azure managed images are scoped to a resource group and location. GC may
    /// omit scope, pass `global` from provider-neutral metadata, or pass the
    /// configured image location; any other explicit scope is refused before
    /// issuing the resource-group DELETE.
    fn delete_image_in_region(&self, image: &str, region: Option<&str>) -> Result<(), VmError> {
        let requested_region = region.map(str::trim).filter(|region| !region.is_empty());
        if let Some(region) = requested_region {
            if region != "global" && region != self.config.location {
                return Err(VmError::OperationFailed(format!(
                    "azure managed image deletion for '{image}' requested scope '{region}', but orchestrator location is '{}'",
                    self.config.location
                )));
            }
        }
        self.delete_image(image)
    }

    /// Reconciler inventory: list every VM in the resource group and match by
    /// the `tags` map M2 wrote verbatim. ARM's resource-group VM list
    /// (`.../virtualMachines`) has no server-side tag predicate, so this is a
    /// LIST-then-filter-in-process pass: every entry of `filter.tags` must be
    /// present and equal on the VM's `tags` (AND-combined). The `ah-lease-id`/
    /// `ah-owner` values are read straight back out of `tags` (Azure stores
    /// them verbatim).
    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        // `$expand=instanceView` is REQUIRED: the resource-group VM list omits
        // `properties.instanceView` by default, so without it `instanceView.
        // statuses` (read below for the power state + creation time) is always
        // absent — every VM would then report `Starting`, and the reconciler
        // could never observe running/stopped/gone.
        let url = format!(
            "{}/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Compute/virtualMachines?api-version=2024-03-01&$expand=instanceView",
            self.endpoint, self.config.subscription_id, self.config.resource_group
        );
        let resp = self
            .auth_req(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("azure list vms: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "azure list VMs HTTP {status}"
            )));
        }
        let body: serde_json::Value =
            resp.json().map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let mut out = Vec::new();
        if let Some(items) = body.get("value").and_then(|v| v.as_array()) {
            for vm in items {
                let Some(name) = vm.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let mut tags = std::collections::BTreeMap::new();
                if let Some(map) = vm.get("tags").and_then(|v| v.as_object()) {
                    for (k, v) in map {
                        if let Some(s) = v.as_str() {
                            tags.insert(k.clone(), s.to_string());
                        }
                    }
                }
                if !filter.tags.iter().all(|(k, v)| tags.get(k) == Some(v)) {
                    continue;
                }
                let statuses = vm
                    .get("properties")
                    .and_then(|p| p.get("instanceView"))
                    .and_then(|iv| iv.get("statuses"))
                    .and_then(|s| s.as_array());
                let power = statuses.and_then(|arr| {
                    arr.iter().find_map(|st| {
                        st.get("code")
                            .and_then(|c| c.as_str())
                            .filter(|c| c.starts_with("PowerState/"))
                            .map(|c| c.trim_start_matches("PowerState/").to_string())
                    })
                });
                let state =
                    power.as_deref().map(azure_power_to_vmstate).unwrap_or(VmState::Starting);
                // Creation time: the `ProvisioningState/succeeded` (or
                // `ProvisioningState/creating`) instance-view status carries a
                // `time` (RFC-3339) marking when provisioning reached that
                // state — the closest creation timestamp Azure exposes on the
                // expanded list. Now that we request `$expand=instanceView`, the
                // restore runbook gets a real `created_at` instead of routing
                // every Azure resource to operator approval.
                let created_at = statuses.and_then(|arr| {
                    arr.iter()
                        .filter(|st| {
                            st.get("code")
                                .and_then(|c| c.as_str())
                                .is_some_and(|c| c.starts_with("ProvisioningState/"))
                        })
                        .find_map(|st| st.get("time").and_then(|t| t.as_str()).map(str::to_string))
                });
                out.push(TaggedResource {
                    vm_id: name.to_string(),
                    cloud_resource_uri: vm.get("id").and_then(|v| v.as_str()).map(str::to_string),
                    state,
                    tags,
                    session_group_id: None,
                    created_at,
                });
            }
        }
        Ok(out)
    }
}

/// Map an Azure `PowerState/<x>` code to the adapter's [`VmState`].
fn azure_power_to_vmstate(power: &str) -> VmState {
    match power {
        "running" => VmState::Running,
        "stopped" | "deallocated" => VmState::Stopped,
        "starting" => VmState::Starting,
        _ => VmState::Starting,
    }
}

fn azure_path_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http::{CannedResponse, Method, MockServer};

    fn make_orch(endpoint: &str) -> AzureVmOrchestrator {
        let mut cfg =
            AzureVmConfig::new("00000000-0000-0000-0000-000000000000", "rg-test", "eastus");
        cfg.endpoint_override = Some(endpoint.to_string());
        cfg.bearer_token = Some("TESTTOKEN".to_string());
        AzureVmOrchestrator::new(cfg).unwrap()
    }

    #[test]
    fn stub_records_subscription_and_rg() {
        let orch = make_orch("http://localhost:0");
        assert_eq!(orch.resource_group(), "rg-test");
        assert_eq!(orch.location(), "eastus");
        assert_eq!(orch.id(), "azure-vm");
    }

    #[test]
    fn create_vm_puts_with_custom_data_base64() {
        let server = MockServer::start();
        server.route(Method::Put, "/subscriptions/", |_| {
            CannedResponse::ok_json(
                serde_json::json!({"properties": {"provisioningState": "Creating"}}),
            )
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("az-vm"),
            image: "agent-harbor-base-x86_64",
            cpus: Some(4),
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).unwrap();
        assert_eq!(id, "az-vm");

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        let custom_data =
            body["properties"]["osProfile"]["customData"].as_str().expect("customData");
        assert!(!custom_data.is_empty());
        // Should be base64-decodable.
        let decoded = ah_cloud_bootstrap::base64_decode(custom_data).unwrap();
        let yaml = String::from_utf8(decoded).unwrap();
        assert!(yaml.starts_with("#cloud-config"));
    }

    /// Durable-Execution-State-and-HA M2 / I2: the lease+owner tag map is
    /// stamped onto the Azure VM `tags` map so the reconciler can match the
    /// created VM back to its lease by tag.
    #[test]
    fn create_vm_with_bootstrap_stamps_lease_and_owner_tags() {
        let server = MockServer::start();
        server.route(Method::Put, "/subscriptions/", |_| {
            CannedResponse::ok_json(
                serde_json::json!({"properties": {"provisioningState": "Creating"}}),
            )
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("tagged"),
            image: "agent-harbor-base-x86_64",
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

        let captured = server.captured();
        let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        let vm_tags = body["tags"].as_object().expect("tags object");
        assert_eq!(
            vm_tags.get("ah-lease-id").and_then(|v| v.as_str()),
            Some("lease-abc123"),
            "I2: ah-lease-id must be on the VM tags; got: {body}"
        );
        assert_eq!(
            vm_tags.get("ah-owner").and_then(|v| v.as_str()),
            Some("deploy-xyz"),
            "I2: ah-owner must be on the VM tags; got: {body}"
        );
    }

    /// Durable-Execution-State-and-HA M3: `list_tagged` lists the resource
    /// group's VMs and filters in-process by the `ah-owner` tag, parsing the
    /// `ah-lease-id`/`ah-owner` back out of the VM `tags` map. The other-owner
    /// VM is dropped; only the matching VM comes back with the parsed lease.
    #[test]
    fn list_tagged_returns_owner_matching_with_parsed_lease() {
        let server = MockServer::start();
        server.route(Method::Get, "/subscriptions/", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "value": [
                    {
                        "name": "vm-owned",
                        "id": "/subscriptions/x/.../vm-owned",
                        "tags": {
                            "ah-vm-id": "vm-1",
                            "ah-owner": "deploy-xyz",
                            "ah-lease-id": "lease-abc123"
                        },
                        "properties": {
                            "instanceView": {
                                "statuses": [
                                    {"code": "ProvisioningState/succeeded"},
                                    {"code": "PowerState/running"}
                                ]
                            }
                        }
                    },
                    {
                        "name": "vm-other",
                        "id": "/subscriptions/x/.../vm-other",
                        "tags": {"ah-owner": "other-deploy", "ah-lease-id": "lease-zzz"}
                    },
                    {"name": "vm-untagged", "tags": {}}
                ]
            }))
        });

        let orch = make_orch(&server.base_url);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-owner".to_string(), "deploy-xyz".to_string());
        let found = orch.list_tagged(&ListFilter { tags }).expect("list_tagged");
        assert_eq!(found.len(), 1, "only the owner-matching VM; got: {found:?}");
        let r = &found[0];
        assert_eq!(r.vm_id, "vm-owned");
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

    /// S7-cloud Azure: `list_tagged` MUST request `$expand=instanceView` (or the
    /// power state is always absent → every VM wrongly reports `Starting`), and
    /// it must map the power state + populate `created_at` from the
    /// instance-view statuses.
    #[test]
    fn list_tagged_expands_instance_view_and_populates_created_at() {
        let server = MockServer::start();
        server.route(Method::Get, "/subscriptions/", |req| {
            assert!(
                req.uri.contains("$expand=instanceView"),
                "list URL must request $expand=instanceView; got uri: {}",
                req.uri
            );
            CannedResponse::ok_json(serde_json::json!({
                "value": [
                    {
                        "name": "vm-owned",
                        "id": "/subscriptions/x/.../vm-owned",
                        "tags": {"ah-owner": "deploy-xyz", "ah-lease-id": "lease-abc"},
                        "properties": {
                            "instanceView": {
                                "statuses": [
                                    {"code": "ProvisioningState/succeeded",
                                     "time": "2026-06-01T12:34:56Z"},
                                    {"code": "PowerState/running"}
                                ]
                            }
                        }
                    }
                ]
            }))
        });
        let orch = make_orch(&server.base_url);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-owner".to_string(), "deploy-xyz".to_string());
        let found = orch.list_tagged(&ListFilter { tags }).expect("list_tagged");
        assert_eq!(found.len(), 1);
        let r = &found[0];
        assert_eq!(
            r.state,
            VmState::Running,
            "power must map from instanceView"
        );
        assert_eq!(
            r.created_at.as_deref(),
            Some("2026-06-01T12:34:56Z"),
            "created_at must come from the ProvisioningState status time"
        );
    }

    #[test]
    fn image_digest_gets_managed_image_with_bearer_auth() {
        let server = MockServer::start();
        server.route(Method::Get, "/subscriptions/", |req| {
            assert_eq!(
                req.uri,
                "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-test/providers/Microsoft.Compute/images/managed-image-1?api-version=2024-03-01"
            );
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer TESTTOKEN")
            );
            CannedResponse::ok_json(serde_json::json!({
                "id": "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-test/providers/Microsoft.Compute/images/managed-image-1",
                "name": "managed-image-1",
                "location": "eastus"
            }))
        });

        let orch = make_orch(&server.base_url);
        let digest = orch.image_digest("managed-image-1").expect("resolve managed image digest");
        assert_eq!(
            digest,
            "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-test/providers/Microsoft.Compute/images/managed-image-1"
        );
    }

    #[test]
    fn image_digest_fails_closed_without_stable_id() {
        let server = MockServer::start();
        server.route(Method::Get, "/subscriptions/", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "name": "managed-image-1",
                "location": "eastus"
            }))
        });

        let orch = make_orch(&server.base_url);
        let err = orch
            .image_digest("managed-image-1")
            .expect_err("successful response without id must fail closed");
        assert!(matches!(err, VmError::OperationFailed(_)), "{err:?}");
    }

    #[test]
    fn image_digest_maps_404_to_not_found() {
        let server = MockServer::start();
        server.route(Method::Get, "/subscriptions/", |_| {
            CannedResponse::err(404, "not found")
        });

        let orch = make_orch(&server.base_url);
        let err = orch
            .image_digest("managed-image-1")
            .expect_err("missing managed image should be NotFound");
        assert!(matches!(err, VmError::NotFound(id) if id == "managed-image-1"));
    }

    #[test]
    fn delete_image_deletes_managed_image_with_bearer_auth() {
        let server = MockServer::start();
        server.route(Method::Delete, "/subscriptions/", |req| {
            assert_eq!(
                req.uri,
                "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg-test/providers/Microsoft.Compute/images/managed-image-1?api-version=2024-03-01"
            );
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer TESTTOKEN")
            );
            CannedResponse {
                status: 202,
                body: "{}".to_string(),
                content_type: "application/json",
            }
        });

        let orch = make_orch(&server.base_url);
        orch.delete_image("managed-image-1").expect("delete managed image");

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method, Method::Delete);
    }

    #[test]
    fn delete_image_maps_204_and_404_to_not_found() {
        for status in [204, 404] {
            let server = MockServer::start();
            server.route(Method::Delete, "/subscriptions/", move |_| CannedResponse {
                status,
                body: String::new(),
                content_type: "application/json",
            });

            let orch = make_orch(&server.base_url);
            let err = orch
                .delete_image("managed-image-1")
                .expect_err("missing managed image should be NotFound");
            assert!(
                matches!(err, VmError::NotFound(ref id) if id == "managed-image-1"),
                "status {status} returned {err:?}"
            );
        }
    }

    #[test]
    fn delete_image_in_region_allows_global_or_configured_location_only() {
        let server = MockServer::start();
        server.route(Method::Delete, "/subscriptions/", |_| CannedResponse {
            status: 202,
            body: "{}".to_string(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        orch.delete_image_in_region("managed-image-1", None)
            .expect("delete without explicit scope");
        orch.delete_image_in_region("managed-image-1", Some("global"))
            .expect("delete with global scope");
        orch.delete_image_in_region("managed-image-1", Some("eastus"))
            .expect("delete with configured location");
        let err = orch
            .delete_image_in_region("managed-image-1", Some("westeurope"))
            .expect_err("unrelated explicit region must fail closed");
        assert!(matches!(err, VmError::OperationFailed(_)), "{err:?}");
        assert_eq!(
            server.captured().len(),
            3,
            "region guard must reject before DELETE"
        );
    }

    #[test]
    fn start_force_stop_dispatches_power_off() {
        let server = MockServer::start();
        server.route(Method::Put, "/", |_| {
            CannedResponse::ok_json(serde_json::json!({}))
        });
        server.route(Method::Post, "/", |_| CannedResponse {
            status: 202,
            body: "{}".to_string(),
            content_type: "application/json",
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("life"),
            image: "agent-harbor-base-x86_64",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).unwrap();
        orch.start_vm(&id).unwrap();
        orch.stop_vm(&id, true).unwrap(); // force=true → powerOff

        let uris: Vec<String> = server.captured().iter().map(|r| r.uri.clone()).collect();
        assert!(uris.iter().any(|u| u.contains("/start")));
        assert!(uris.iter().any(|u| u.contains("/powerOff")));
    }
}
