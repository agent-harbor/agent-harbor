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

use crate::carrier::{BootstrapCarrier, choose_carrier};
use crate::{CloudOrchestrator, ListFilter, TaggedResource, deterministic_vm_name};

/// Fixed namespace UUID for deriving a deterministic GCP `requestId` from an
/// AH idempotency token. GCP `instances.insert` requires `requestId` to be a
/// valid RFC 4122 UUID and rejects anything else (HTTP 400), so the stable AH
/// token (`ah-op-...`) cannot be sent verbatim. We map it to a DETERMINISTIC
/// UUIDv5 over this namespace + the token, so a retry with the SAME token
/// always sends the SAME valid UUID (provider idempotency holds).
const GCP_REQUEST_ID_NAMESPACE: uuid::Uuid = uuid::uuid!("6f8d6f1e-2c4a-5b3d-9e7f-1a2b3c4d5e6f");

/// Map a stable AH idempotency token to a deterministic RFC 4122 UUID suitable
/// for GCP's `requestId` query parameter. The mapping is pure, so a retry with
/// the same token yields the same UUID (a provider no-op rather than a second
/// instance).
fn gcp_request_id(token: &str) -> String {
    uuid::Uuid::new_v5(&GCP_REQUEST_ID_NAMESPACE, token.as_bytes()).to_string()
}

/// Sanitize a string for use as a GCP Compute label key or value.
///
/// GCP labels require keys/values to match `[a-z0-9_-]` (lowercase only),
/// be at most 63 characters, and keys must begin with a lowercase letter.
/// We lowercase, replace every disallowed character with `_`, prepend `k_`
/// if the first character is not a lowercase letter (so a leading digit or
/// `-` becomes a valid key), and clamp to 63 chars. The transform is
/// deterministic so the reconciler can reproduce it when building a
/// label-filtered `list` query; the unsanitized value remains available in
/// instance metadata for exact matching.
fn sanitize_gcp_label(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| {
            let lc = c.to_ascii_lowercase();
            if lc.is_ascii_lowercase() || lc.is_ascii_digit() || lc == '-' || lc == '_' {
                lc
            } else {
                '_'
            }
        })
        .collect();
    if !out.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
        out.insert_str(0, "k_");
    }
    if out.len() > 63 {
        out.truncate(63);
    }
    out
}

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

    fn delete_json(&self, url: &str) -> Result<serde_json::Value, VmError> {
        let mut req = self.http.delete(url);
        if let Some(tok) = &self.bearer_token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        let resp = req.send().map_err(|e| VmError::OperationFailed(format!("gcp delete: {e}")))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| VmError::OperationFailed(format!("read body: {e}")))?;
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(VmError::NotFound(url.to_string()));
        }
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "gcp delete returned HTTP {status}: {text}"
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
        self.delete_json(&url)?;
        self.cache.lock().unwrap().remove(vm);
        Ok(())
    }

    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        let url = format!(
            "{}/projects/{}/global/images/{image}",
            self.endpoint, self.project
        );
        self.delete_json(&url)?;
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

    fn delete_image_in_region(&self, image: &str, region: Option<&str>) -> Result<(), VmError> {
        let Some(region) = region.map(str::trim).filter(|region| !region.is_empty()) else {
            return self.delete_image(image);
        };

        // GCP Compute custom images are project-global. AH image metadata may
        // still carry the requested launch zone/region from creation, so allow
        // the configured zone, its derived region, or the literal global scope.
        // Any other explicit scope is a mismatch and must not silently become a
        // global project delete.
        let configured_region = self.zone.rsplit_once('-').map(|(region, _)| region);
        if region == "global" || region == self.zone || configured_region == Some(region) {
            return self.delete_image(image);
        }

        Err(VmError::OperationFailed(format!(
            "gcp-compute images are project-global; refusing to delete '{image}' for requested scope '{region}' with orchestrator zone '{}'",
            self.zone
        )))
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        // No idempotency token (the non-outbox caller path): empty token ⇒ no
        // `requestId` query param.
        self.create_vm_with_idempotency(opts, bootstrap, tags, "")
    }

    fn idempotency_capability(&self, _op: crate::OpKind) -> crate::IdempotencyCapability {
        // GCP requestId is honoured for ~24 hours.
        crate::IdempotencyCapability::native(std::time::Duration::from_secs(24 * 3600))
    }

    /// M4 §4/§5: GCP Compute `instances.insert` accepts a `requestId` query
    /// param (a caller-supplied idempotency token, honoured for ~24h). A retry
    /// with the SAME token is a provider no-op — so a duplicate create from a
    /// stale shard owner does not launch a second instance.
    fn create_vm_with_idempotency(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
        idempotency_token: &str,
    ) -> Result<VmId, VmError> {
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
        //
        // M4 §4/§5 deterministic-name backstop: when an idempotency token is
        // present, force the instance name to the DETERMINISTIC name derived
        // from the token (not `ah-vm-{random uuid}`). GCP instance names are
        // unique within a zone, so a retry that targets the SAME name collides
        // at the provider — a second create cannot succeed even if the
        // `requestId` window expired or the token was rejected. The reconciler
        // then adopts the existing instance by its I2 tags. An explicit
        // `opts.name` still wins (callers/tests that pin a name).
        let name = if let Some(n) = opts.name {
            n.to_string()
        } else if !idempotency_token.is_empty() {
            deterministic_vm_name(idempotency_token)
        } else {
            format!("ah-vm-{}", uuid::Uuid::new_v4())
        };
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

        // I2 (Durable-Execution-State-and-HA §2): stamp the durable-lease tag
        // map (`ah-lease-id` + `ah-owner`, from `ah_local_db::lease_tags`) onto
        // the instance so the reconciler can match a discovered instance back
        // to its lease. GCP `labels` are charset-restricted (keys/values must
        // match `[a-z0-9_-]`, <=63 chars, key must start with a letter), which
        // would mangle arbitrary deployment/lease ids. We therefore stamp the
        // tags on BOTH surfaces, with distinct roles:
        //   * `labels` carries a SANITIZED copy (lowercased, every disallowed
        //     char -> `_`, clamped to 63 chars) so the reconciler can do a
        //     server-side `list` filtered on `labels.ah-lease-id`/`ah-owner`.
        //   * instance `metadata` carries the RAW verbatim value (metadata
        //     values accept arbitrary strings), so the reconciler can recover
        //     the exact lease/owner id after a label-filtered list narrows the
        //     candidate set. The metadata keys are prefixed `ah-` and are the
        //     authoritative copy for matching.
        let mut labels = serde_json::Map::new();
        let mut metadata_items: Vec<serde_json::Value> = vec![
            json!({"key": "user-data", "value": user_data}),
            json!({"key": "ah-vm-id", "value": bootstrap.vm_id.clone()}),
        ];
        for (k, v) in tags {
            let label_key = sanitize_gcp_label(k);
            let label_val = sanitize_gcp_label(v);
            labels.insert(label_key, json!(label_val));
            // Raw, unsanitized value for exact reconciler matching.
            metadata_items.push(json!({"key": k.clone(), "value": v.clone()}));
        }
        let body = json!({
            "name": name,
            "machineType": format!("zones/{}/machineTypes/{}", self.zone, machine_type),
            "labels": serde_json::Value::Object(labels),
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
                "items": metadata_items,
            },
        });

        // M4 §4/§5: thread the stable idempotency token through `requestId`.
        // GCP requires `requestId` to be a valid RFC 4122 UUID and rejects
        // anything else (HTTP 400), so the stable AH token is mapped to a
        // DETERMINISTIC UUIDv5 (same token → same UUID across retries) and
        // url-encoded before it goes on the query string.
        let url = if idempotency_token.is_empty() {
            self.instances_url("")
        } else {
            let request_id = urlencode(&gcp_request_id(idempotency_token));
            self.instances_url(&format!("?requestId={request_id}"))
        };
        let resp = self.post_json(&url, &body)?;
        // The provider create may not echo the numeric `targetId` (e.g. an
        // async operation handle). We must NOT fabricate an id from the name —
        // a bogus id persisted on the lease would defeat the reconciler. Signal
        // `StateUnknown` so the worker marks the op uncertain and the
        // reconciler adopts by tag (the deterministic name + I2 tags backstop
        // the duplicate). With no idempotency token (the non-outbox path) we
        // keep the legacy name fallback for callers/tests that don't reconcile.
        let instance_id = match resp.get("targetId").and_then(|v| v.as_str()) {
            Some(id) => id.to_string(),
            None if idempotency_token.is_empty() => name.clone(),
            None => {
                return Err(VmError::StateUnknown(format!(
                    "gcp instances.insert for '{name}' returned no targetId; reconcile via tagged list"
                )));
            }
        };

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

    /// Reconciler inventory. M2 stamped the lease tags on TWO surfaces: a
    /// SANITIZED copy in instance `labels` (charset-restricted) and the RAW
    /// verbatim value in instance `metadata` items. This `list_tagged`:
    ///
    /// 1. issues a SERVER-SIDE `filter=labels.<key>=<sanitized-value>` list
    ///    (reproducing the M2 sanitizer so the query matches the stored label),
    ///    which narrows the candidate set with one API call; then
    /// 2. recovers the EXACT, unsanitized `ah-lease-id`/`ah-owner` values from
    ///    each instance's `metadata.items` (the authoritative copy) and matches
    ///    in-process against the raw `filter.tags` so a label-collision after
    ///    sanitization can never produce a false match.
    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        // 1. Build the server-side label filter from the SANITIZED tags.
        let mut clauses: Vec<String> = Vec::new();
        for (k, v) in &filter.tags {
            clauses.push(format!(
                "labels.{}={}",
                sanitize_gcp_label(k),
                sanitize_gcp_label(v)
            ));
        }
        let url = if clauses.is_empty() {
            self.instances_url("")
        } else {
            // GCE list filter AND-joins space-separated clauses.
            format!(
                "{}?filter={}",
                self.instances_url(""),
                urlencode(&clauses.join(" "))
            )
        };
        let body = self.get_json(&url)?;
        let mut out = Vec::new();
        if let Some(items) = body.get("items").and_then(|v| v.as_array()) {
            for inst in items {
                let Some(name) = inst.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                // Recover the RAW lease tags from metadata.items (verbatim).
                let mut tags = std::collections::BTreeMap::new();
                if let Some(meta_items) =
                    inst.get("metadata").and_then(|m| m.get("items")).and_then(|v| v.as_array())
                {
                    for item in meta_items {
                        let key = item.get("key").and_then(|v| v.as_str());
                        let val = item.get("value").and_then(|v| v.as_str());
                        if let (Some(k), Some(v)) = (key, val) {
                            // The M2 raw lease-tag metadata items are exactly the
                            // tag keys (e.g. `ah-lease-id`, `ah-owner`); skip the
                            // bootstrap user-data blob.
                            if k == "user-data" {
                                continue;
                            }
                            tags.insert(k.to_string(), v.to_string());
                        }
                    }
                }
                // In-process exact match against the RAW requested tags.
                if !filter.tags.iter().all(|(k, v)| tags.get(k) == Some(v)) {
                    continue;
                }
                let state = inst
                    .get("status")
                    .and_then(|v| v.as_str())
                    .map(gcp_status_to_vmstate)
                    .unwrap_or(VmState::Starting);
                // Address the instance by NAME: GCE lifecycle ops
                // (`delete_vm`/`stop_vm`) target `instances/<name>`, so the
                // reconciler's reap-by-id must use the name, not the numeric id.
                out.push(TaggedResource {
                    vm_id: name.to_string(),
                    cloud_resource_uri: inst
                        .get("selfLink")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    state,
                    tags,
                    session_group_id: None,
                    created_at: inst
                        .get("creationTimestamp")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                });
            }
        }
        Ok(out)
    }
}

/// Map a GCE instance `status` to the adapter's [`VmState`].
fn gcp_status_to_vmstate(status: &str) -> VmState {
    match status {
        "RUNNING" => VmState::Running,
        "TERMINATED" | "STOPPED" | "STOPPING" | "SUSPENDED" => VmState::Stopped,
        "PROVISIONING" | "STAGING" => VmState::Starting,
        _ => VmState::Starting,
    }
}

/// Minimal percent-encoding for a GCE list `filter` query value.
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

    /// Durable-Execution-State-and-HA M2 / I2: the lease+owner tag map is
    /// stamped onto the GCP instance — sanitized into `labels` (so the
    /// reconciler can label-filter a `list`) and verbatim into `metadata`
    /// items (so the exact lease/owner id is recoverable). Uses an uppercased
    /// owner id to prove the label sanitizer fires while metadata stays raw.
    #[test]
    fn create_vm_with_bootstrap_stamps_lease_and_owner_tags() {
        let server = MockServer::start();
        server.route(
            Method::Post,
            "/projects/ah-test/zones/us-central1-a/instances",
            |_| CannedResponse::ok_json(serde_json::json!({"targetId": "tagged-1"})),
        );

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
        // Uppercase + colon are NOT valid GCP label chars → must be sanitized
        // in labels but kept verbatim in metadata.
        tags.insert("ah-owner".to_string(), "Deploy:XYZ".to_string());
        orch.create_vm_with_bootstrap(&opts, &payload, &tags).unwrap();

        let captured = server.captured();
        let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();

        // Labels: sanitized copy for server-side filtering.
        let labels = body["labels"].as_object().expect("labels object");
        assert_eq!(
            labels.get("ah-lease-id").and_then(|v| v.as_str()),
            Some("lease-abc123"),
            "I2: ah-lease-id label; got: {body}"
        );
        assert_eq!(
            labels.get("ah-owner").and_then(|v| v.as_str()),
            Some("deploy_xyz"),
            "I2: ah-owner label must be sanitized (lowercase, no colon); got: {body}"
        );

        // Metadata items: raw verbatim copy for exact matching.
        let items = body["metadata"]["items"].as_array().expect("items");
        let raw_owner =
            items.iter().find(|i| i["key"] == "ah-owner").and_then(|i| i["value"].as_str());
        assert_eq!(
            raw_owner,
            Some("Deploy:XYZ"),
            "I2: ah-owner metadata must keep the raw value; got: {body}"
        );
        let raw_lease = items
            .iter()
            .find(|i| i["key"] == "ah-lease-id")
            .and_then(|i| i["value"].as_str());
        assert_eq!(raw_lease, Some("lease-abc123"), "got: {body}");
    }

    /// Durable-Execution-State-and-HA M3: `list_tagged` issues a server-side
    /// `filter=labels.ah-owner=<sanitized>` list and then recovers the EXACT
    /// `ah-owner`/`ah-lease-id` from each instance's `metadata.items` (the raw
    /// copy). Uses an owner value with chars the GCP label sanitizer mangles
    /// (`Deploy:XYZ`) to prove the filter is sanitized while the matched value
    /// is the raw metadata value. The other-owner instance is dropped.
    #[test]
    fn list_tagged_filters_by_label_and_parses_raw_metadata() {
        let server = MockServer::start();
        server.route(
            Method::Get,
            "/projects/ah-test/zones/us-central1-a/instances",
            |req| {
                // The server-side label filter must use the SANITIZED owner
                // (lowercase, colon -> `_`): `labels.ah-owner=deploy_xyz`.
                assert!(
                    req.uri.contains("filter=") && req.uri.contains("labels.ah-owner%3Ddeploy_xyz"),
                    "list must filter by sanitized label; got uri: {}",
                    req.uri
                );
                CannedResponse::ok_json(serde_json::json!({
                    "items": [
                        {
                            "name": "gcp-owned",
                            "id": "555",
                            "status": "RUNNING",
                            "selfLink": "https://.../instances/gcp-owned",
                            "labels": {"ah-owner": "deploy_xyz", "ah-lease-id": "lease-abc123"},
                            "metadata": {"items": [
                                {"key": "user-data", "value": "#cloud-config\n"},
                                {"key": "ah-owner", "value": "Deploy:XYZ"},
                                {"key": "ah-lease-id", "value": "lease-abc123"}
                            ]}
                        }
                    ]
                }))
            },
        );

        let orch = make_orch(&server.base_url);
        let mut tags = std::collections::BTreeMap::new();
        // The reconciler filters by the RAW owner value.
        tags.insert("ah-owner".to_string(), "Deploy:XYZ".to_string());
        let found = orch.list_tagged(&ListFilter { tags }).expect("list_tagged");
        assert_eq!(
            found.len(),
            1,
            "only the owner-matching instance; got: {found:?}"
        );
        let r = &found[0];
        // vm_id is the instance NAME (lifecycle ops address by name).
        assert_eq!(r.vm_id, "gcp-owned");
        assert_eq!(r.state, VmState::Running);
        // The RAW (unsanitized) values are recovered from metadata.
        assert_eq!(
            r.tags.get("ah-owner").map(String::as_str),
            Some("Deploy:XYZ"),
            "raw owner must be recovered from metadata, not the sanitized label"
        );
        assert_eq!(
            r.tags.get("ah-lease-id").map(String::as_str),
            Some("lease-abc123")
        );
    }

    /// When the mock returns a non-matching instance too, the in-process exact
    /// match on the RAW metadata drops it — proving the match is real.
    #[test]
    fn list_tagged_drops_non_matching_raw_owner() {
        let server = MockServer::start();
        server.route(
            Method::Get,
            "/projects/ah-test/zones/us-central1-a/instances",
            |_| {
                CannedResponse::ok_json(serde_json::json!({
                    "items": [
                        {"name": "a", "id": "1", "status": "RUNNING",
                         "metadata": {"items": [
                             {"key": "ah-owner", "value": "Deploy:XYZ"},
                             {"key": "ah-lease-id", "value": "lease-1"}]}},
                        {"name": "b", "id": "2", "status": "RUNNING",
                         "metadata": {"items": [
                             {"key": "ah-owner", "value": "other"},
                             {"key": "ah-lease-id", "value": "lease-2"}]}}
                    ]
                }))
            },
        );
        let orch = make_orch(&server.base_url);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-owner".to_string(), "Deploy:XYZ".to_string());
        let found = orch.list_tagged(&ListFilter { tags }).expect("list_tagged");
        assert_eq!(found.len(), 1, "only instance a matches; got: {found:?}");
        assert_eq!(found[0].vm_id, "a");
        assert_eq!(
            found[0].tags.get("ah-lease-id").map(String::as_str),
            Some("lease-1")
        );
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
            ssh_user: None,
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
    fn delete_image_sends_compute_image_delete_with_auth() {
        let server = MockServer::start();
        server.route(
            Method::Delete,
            "/projects/ah-test/global/images/custom-delete-me",
            |_| CannedResponse::ok_json(serde_json::json!({"status": "DONE"})),
        );

        let orch = make_orch(&server.base_url);
        orch.delete_image("custom-delete-me").expect("delete image");

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method, Method::Delete);
        assert_eq!(
            captured[0].uri,
            "/projects/ah-test/global/images/custom-delete-me"
        );
        assert!(
            captured[0]
                .headers
                .get("authorization")
                .map(|s| s == "Bearer TESTTOKEN")
                .unwrap_or(false),
            "auth header missing"
        );
    }

    #[test]
    fn delete_image_in_region_allows_global_image_scope() {
        let server = MockServer::start();
        server.route(
            Method::Delete,
            "/projects/ah-test/global/images/custom-global-image",
            |_| CannedResponse::ok_json(serde_json::json!({"status": "DONE"})),
        );

        let orch = make_orch(&server.base_url);
        orch.delete_image_in_region("custom-global-image", Some("us-central1"))
            .expect("configured region should map to global image delete");

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method, Method::Delete);
        assert_eq!(
            captured[0].uri,
            "/projects/ah-test/global/images/custom-global-image"
        );
    }

    #[test]
    fn delete_image_in_region_rejects_unrelated_gcp_scope() {
        let server = MockServer::start();
        let orch = make_orch(&server.base_url);

        let err = orch
            .delete_image_in_region("custom-global-image", Some("europe-west1"))
            .expect_err("unrelated explicit scope should fail closed");

        assert!(
            matches!(err, VmError::OperationFailed(ref message) if message.contains("project-global")),
            "unexpected error: {err}"
        );
        assert!(
            server.captured().is_empty(),
            "rejected scope must not issue a global delete"
        );
    }

    /// S5: GCP `requestId` must be a valid RFC 4122 UUID derived DETERMINISTICALLY
    /// from the stable AH idempotency token (so a retry sends the SAME valid
    /// UUID — a provider no-op), and the create name is forced to the
    /// deterministic name from the token (the name-uniqueness backstop). A
    /// second create with the SAME token reuses the SAME name + UUID.
    #[test]
    fn idempotent_create_uses_deterministic_uuid_request_id_and_name() {
        let server = MockServer::start();
        server.route(
            Method::Post,
            "/projects/ah-test/zones/us-central1-a/instances",
            |_| CannedResponse::ok_json(serde_json::json!({"targetId": "id-1"})),
        );
        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: None, // force the deterministic-name path
            image: "agent-harbor-base-x86_64",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let payload = crate::aws::stub_bootstrap(&opts);
        let tags = std::collections::BTreeMap::new();
        let token = "ah-op-create-deadbeef";

        let id1 = orch
            .create_vm_with_idempotency(&opts, &payload, &tags, token)
            .expect("first create");
        let id2 = orch
            .create_vm_with_idempotency(&opts, &payload, &tags, token)
            .expect("retry create");
        assert_eq!(id1, "id-1");
        assert_eq!(id2, "id-1");

        let captured = server.captured();
        assert_eq!(
            captured.len(),
            2,
            "two POSTs (mock has no native idempotency)"
        );

        // The requestId must be a valid UUID and stable across the retry.
        let expected_uuid = gcp_request_id(token);
        assert!(
            uuid::Uuid::parse_str(&expected_uuid).is_ok(),
            "derived requestId must be a valid RFC 4122 UUID; got: {expected_uuid}"
        );
        for cap in &captured {
            assert!(
                cap.uri.contains(&format!("requestId={expected_uuid}")),
                "requestId must be the deterministic UUID (url-safe); got uri: {}",
                cap.uri
            );
            // The create name must be the deterministic name from the token,
            // NOT a random ah-vm-{uuid}.
            let body: serde_json::Value = serde_json::from_slice(&cap.body).unwrap();
            assert_eq!(
                body["name"].as_str().unwrap(),
                deterministic_vm_name(token),
                "create name must be the deterministic token name; got: {body}"
            );
        }
    }

    /// S5: the GCP idempotency capability descriptor is truthful — after the
    /// UUID fix the requestId path is a real native token, so `native_token`
    /// and `safe_retry_after_timeout` are both advertised.
    #[test]
    fn idempotency_capability_is_native_and_truthful() {
        let orch = GcpComputeOrchestrator::from_project_zone("ah-test", "us-central1-a");
        let cap = orch.idempotency_capability(crate::OpKind::Create);
        assert!(
            cap.native_token,
            "GCP requestId is a native idempotency token"
        );
        assert!(cap.safe_retry_after_timeout);
        assert!(cap.lookup_by_tag);
        assert_eq!(
            cap.token_retention,
            Some(std::time::Duration::from_secs(24 * 3600))
        );
    }

    /// S7-cloud synthetic-id: a create response missing `targetId` (under an
    /// idempotency token) yields `StateUnknown` rather than a fabricated id, so
    /// the worker marks the op uncertain and the reconciler adopts by tag.
    #[test]
    fn create_without_target_id_yields_state_unknown() {
        let server = MockServer::start();
        server.route(
            Method::Post,
            "/projects/ah-test/zones/us-central1-a/instances",
            |_| CannedResponse::ok_json(serde_json::json!({"status": "DONE"})),
        );
        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: None,
            image: "agent-harbor-base-x86_64",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let payload = crate::aws::stub_bootstrap(&opts);
        let tags = std::collections::BTreeMap::new();
        match orch.create_vm_with_idempotency(&opts, &payload, &tags, "ah-op-xyz") {
            Err(VmError::StateUnknown(_)) => {}
            other => panic!("expected StateUnknown, got {other:?}"),
        }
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
            ssh_user: None,
            cloud_init: None,
        };
        match orch.create_vm(&opts) {
            Err(VmError::OperationFailed(msg)) => assert!(msg.contains("HTTP 503")),
            other => panic!("expected OperationFailed, got {other:?}"),
        }
    }
}
