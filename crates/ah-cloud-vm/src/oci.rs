// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Oracle Cloud Infrastructure (OCI) Compute adapter.
//!
//! Drives OCI Compute via its REST API at
//! `https://iaas.<region>.oraclecloud.com/20160918`.
//!
//! - Bootstrap ships via `metadata.user_data` (base64-encoded per the
//!   OCI row of Cloud-VM-Bootstrap-Wire.md §3).
//! - Every launch disables the instance metadata service's legacy (v1)
//!   endpoints (`instanceOptions.areLegacyImdsEndpointsDisabled`), which
//!   would hand that `user_data`, the enrollment token included, to any
//!   request without a header. Only the host's `[cloud.oci]` configuration
//!   can opt out ([`OciLaunchOptions`]).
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

/// The `[cloud.oci]` keys.
pub const OCI_LAUNCH_CONFIG_KEYS: &[&str] = &["require-imdsv2"];

/// The OCI launch settings of the host's `[cloud.oci]` table
/// ([`Self::from_config_table`]), given to the adapter when it is built
/// ([`OciComputeOrchestrator::with_launch_options`]).
///
/// A launch has no options of its own that override them, so the host
/// configuration is the only place an operator can weaken an instance's
/// metadata service. Whoever builds the adapter must read the table from the
/// host's own configuration layers only, as `[cloud.aws]` is read, never from
/// a workspace or repository layer. The `ah` CLI builds the OCI adapter from
/// environment variables and does not read `[cloud.oci]` yet, so no launch
/// opts out today.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OciLaunchOptions {
    /// IMDSv2 only (`require-imdsv2`). Every launch sends
    /// `instanceOptions.areLegacyImdsEndpointsDisabled`: `true` when this is
    /// unset or `true`, so the instance metadata service answers only its v2
    /// endpoints (`/opc/v2/`), which require the `Authorization: Bearer
    /// Oracle` header and refuse forwarded requests. Only an explicit
    /// `false`, the operator's opt-out, sends `false`: the legacy endpoints
    /// (`/opc/v1/`, `/openstack/`) then hand the instance's `user_data`, a
    /// session's enrollment token included, to any request, with no header,
    /// an SSRF-forged `GET` included
    /// (<https://docs.oracle.com/en-us/iaas/Content/Compute/Tasks/gettingmetadata.htm>).
    pub require_imdsv2: Option<bool>,
}

impl OciLaunchOptions {
    /// Read the `[cloud.oci]` table (as JSON, the merged configuration's
    /// shape; no table is the defaults). An unknown key or a value of the
    /// wrong type is an error naming the key, so a misspelt or mistyped
    /// opt-out never launches with a silently chosen metadata setting.
    pub fn from_config_table(table: &serde_json::Value) -> Result<Self, String> {
        let Some(map) = table.as_object() else {
            if table.is_null() {
                return Ok(Self::default());
            }
            return Err(format!("cloud.oci must be a table, not {table}"));
        };
        if let Some(unknown) = map.keys().find(|k| !OCI_LAUNCH_CONFIG_KEYS.contains(&k.as_str())) {
            return Err(format!(
                "cloud.oci.{unknown} is not a known key (known: {})",
                OCI_LAUNCH_CONFIG_KEYS.join(", ")
            ));
        }
        let require_imdsv2 = match map.get("require-imdsv2") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Bool(b)) => Some(*b),
            // `ah config set` writes strings for keys outside the schema.
            Some(serde_json::Value::String(s)) if s == "true" => Some(true),
            Some(serde_json::Value::String(s)) if s == "false" => Some(false),
            Some(other) => {
                return Err(format!(
                    "cloud.oci.require-imdsv2 must be true or false, not {other}"
                ));
            }
        };
        Ok(Self { require_imdsv2 })
    }

    /// Whether a launch disables the legacy instance metadata endpoints:
    /// always, unless [`Self::require_imdsv2`] is an explicit `false`.
    pub fn legacy_imds_endpoints_disabled(&self) -> bool {
        self.require_imdsv2.unwrap_or(true)
    }
}

/// OCI Compute orchestrator.
pub struct OciComputeOrchestrator {
    tenancy_ocid: String,
    compartment_ocid: String,
    region: String,
    endpoint: String,
    /// Pre-baked signature header set by the live-oci feature; tests
    /// leave this empty and the mock server skips signature verification.
    signature_header: Option<String>,
    /// The host's `[cloud.oci]` launch settings, used by every launch.
    launch: OciLaunchOptions,
    http: reqwest::blocking::Client,
    cache: Mutex<HashMap<String, CachedInstance>>,
}

/// A `LaunchInstance` request as the adapter builds it, before it is sent.
///
/// Deliberately not `Debug`: its body holds the `user_data`, a session's
/// enrollment token included, which no log line may carry.
struct LaunchInstanceRequest {
    /// The instance's `displayName`.
    display_name: String,
    /// The instance's `shape`.
    shape: &'static str,
    /// The `LaunchInstanceDetails` body
    /// (<https://docs.oracle.com/en-us/iaas/api/#/en/iaas/20160918/datatypes/LaunchInstanceDetails>).
    body: serde_json::Value,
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
            launch: OciLaunchOptions::default(),
            http,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Use the host's `[cloud.oci]` launch settings
    /// ([`OciLaunchOptions::from_config_table`]) for every launch. They are
    /// the only way to opt a launch out of disabling the legacy instance
    /// metadata endpoints: a launch's own options carry no metadata setting.
    pub fn with_launch_options(mut self, launch: OciLaunchOptions) -> Self {
        self.launch = launch;
        self
    }

    /// The launch settings every launch uses.
    pub fn launch_options(&self) -> &OciLaunchOptions {
        &self.launch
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

    /// The `LaunchInstance` request (`POST /instances`) for a launch, built
    /// without sending it.
    ///
    /// The bootstrap payload travels in `metadata.user_data`, so the request
    /// always states `instanceOptions.areLegacyImdsEndpointsDisabled`
    /// (<https://docs.oracle.com/en-us/iaas/api/#/en/iaas/20160918/datatypes/InstanceOptions>:
    /// "Whether to disable the legacy (/v1) instance metadata service
    /// endpoints. [...] Default is false."). It is `true` unless the host's
    /// `[cloud.oci]` configuration opts out ([`OciLaunchOptions`]); with it,
    /// requests to the v1 endpoints "are rejected with a 404 not found
    /// error" and the metadata, `user_data` included, is served only to
    /// requests carrying the v2 header
    /// (<https://docs.oracle.com/en-us/iaas/Content/Compute/Tasks/gettingmetadata.htm>).
    /// The image must read the v2 endpoints: cloud-init's Oracle datasource
    /// tries v2 first (Oracle: cloud-init 20.3 or later), and the in-guest
    /// `iid_oci` enrollment reads `/opc/v2/identity/`
    /// (`specs/Cloud-VM-Adapter-Protocol.md`).
    fn launch_instance_request(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<LaunchInstanceRequest, VmError> {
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
        let legacy_imds_endpoints_disabled = self.launch.legacy_imds_endpoints_disabled();
        if !legacy_imds_endpoints_disabled {
            tracing::warn!(
                "this OCI launch leaves the legacy instance metadata endpoints enabled \
                 (require-imdsv2 = false): they hand the instance's user_data, the \
                 enrollment token included, to any request without a header"
            );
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
            // Stated on every launch, `false` included, so the request says
            // which endpoints the instance serves.
            "instanceOptions": {
                "areLegacyImdsEndpointsDisabled": legacy_imds_endpoints_disabled,
            },
        });
        Ok(LaunchInstanceRequest {
            display_name: name,
            shape,
            body,
        })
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
        let LaunchInstanceRequest {
            display_name: name,
            shape,
            body,
        } = self.launch_instance_request(opts, bootstrap, tags)?;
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

    /// The enrollment token of [`enrollment_payload`]: a canary, not a real
    /// token, so a test can tell where the token travels.
    const ENROLLMENT_TOKEN: &str = "oci-enrollment-jwt-canary";

    /// A session's bootstrap payload whose enrollment token is
    /// [`ENROLLMENT_TOKEN`].
    fn enrollment_payload(opts: &VmCreateOptions) -> BootstrapPayload {
        let mut payload = crate::aws::stub_bootstrap(opts);
        payload.enrollment.token = Some(ENROLLMENT_TOKEN.to_string());
        payload
    }

    /// A session's enrollment token travels in the instance's
    /// `metadata.user_data`, and OCI's legacy (v1) instance metadata
    /// endpoints answer any request, with no header, an SSRF-forged `GET`
    /// included
    /// (<https://docs.oracle.com/en-us/iaas/Content/Compute/Tasks/gettingmetadata.htm>:
    /// "No header is necessary"). So the `LaunchInstance` request the
    /// adapter sends for a launch whose host configuration names no IMDS
    /// setting disables them: `instanceOptions.areLegacyImdsEndpointsDisabled`
    /// is `true`, and only the v2 endpoints, which require the
    /// `Authorization: Bearer Oracle` header, serve the `user_data`. This is
    /// the request as it reaches the wire, at a local recording endpoint.
    /// Vacuity guard: the same request's `user_data` carries the enrollment
    /// token.
    #[test]
    fn create_vm_disables_legacy_imds_endpoints_by_default() {
        let server = MockServer::start();
        server.route(Method::Post, "/instances", |_| {
            CannedResponse::ok_json(serde_json::json!({"id": "ocid1.instance.oc1..imds"}))
        });
        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("imds"),
            image: "ocid1.image.oc1..img",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let payload = enrollment_payload(&opts);
        orch.create_vm_with_bootstrap(&opts, &payload, &std::collections::BTreeMap::new())
            .expect("launch");

        let captured = server.captured();
        assert_eq!(captured.len(), 1, "one LaunchInstance request");
        let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        let user_data = body["metadata"]["user_data"].as_str().expect("metadata.user_data");
        let cloud_config =
            String::from_utf8(ah_cloud_bootstrap::base64_decode(user_data).unwrap()).unwrap();
        assert!(
            cloud_config.contains(ENROLLMENT_TOKEN),
            "the user_data carries the session's enrollment token"
        );
        assert_eq!(
            body["instanceOptions"],
            serde_json::json!({ "areLegacyImdsEndpointsDisabled": true }),
            "a launch with no IMDS setting disables the legacy IMDS endpoints; sent: {body}"
        );
    }

    /// The `LaunchInstance` request the adapter builds, inspected before it
    /// is sent (no request is made): with no `[cloud.oci]` launch options, a
    /// table without the key, and `require-imdsv2 = true`, it disables the
    /// legacy (v1) instance metadata endpoints
    /// (`instanceOptions.areLegacyImdsEndpointsDisabled = true`; the
    /// field's default, when left out, is `false`). Control: only the host
    /// configuration's explicit `require-imdsv2 = false` produces them
    /// enabled, and the request then says so explicitly (`false`).
    ///
    /// Falsifying mutation (run once, 2026-12-10): leaving `instanceOptions`
    /// out of the request turns this test and
    /// `create_vm_disables_legacy_imds_endpoints_by_default` red.
    #[test]
    fn launch_request_disables_legacy_imds_endpoints_unless_host_config_opts_out() {
        let opts = VmCreateOptions {
            name: Some("imds"),
            image: "ocid1.image.oc1..img",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let payload = enrollment_payload(&opts);
        let tags = std::collections::BTreeMap::new();
        // The request's `instanceOptions`, as an adapter with `launch` builds it.
        let instance_options = |launch: OciLaunchOptions| -> serde_json::Value {
            let orch = make_orch("http://localhost:0").with_launch_options(launch);
            let request = orch.launch_instance_request(&opts, &payload, &tags).expect("request");
            request.body["instanceOptions"].clone()
        };
        let config = |table: serde_json::Value| {
            OciLaunchOptions::from_config_table(&table).expect("a valid [cloud.oci] table")
        };
        let disabled = serde_json::json!({ "areLegacyImdsEndpointsDisabled": true });
        let enabled = serde_json::json!({ "areLegacyImdsEndpointsDisabled": false });

        // No override: an adapter built without launch options.
        let orch = make_orch("http://localhost:0");
        assert_eq!(orch.launch_options(), &OciLaunchOptions::default());
        let request = orch.launch_instance_request(&opts, &payload, &tags).expect("request");
        assert_eq!(
            request.body["instanceOptions"], disabled,
            "a launch with no IMDS setting disables the legacy endpoints"
        );
        // Vacuity guard: the same request's user_data carries the token.
        let user_data = request.body["metadata"]["user_data"].as_str().expect("user_data");
        let cloud_config =
            String::from_utf8(ah_cloud_bootstrap::base64_decode(user_data).unwrap()).unwrap();
        assert!(cloud_config.contains(ENROLLMENT_TOKEN));

        // No `[cloud.oci]` table, or one that does not name the key.
        for table in [serde_json::Value::Null, serde_json::json!({})] {
            let launch = config(table.clone());
            assert_eq!(launch.require_imdsv2, None, "{table} names no IMDS setting");
            assert_eq!(instance_options(launch), disabled, "{table}");
        }
        // Asking for IMDSv2 explicitly changes nothing.
        for table in [
            serde_json::json!({ "require-imdsv2": true }),
            serde_json::json!({ "require-imdsv2": "true" }),
        ] {
            assert_eq!(instance_options(config(table.clone())), disabled, "{table}");
        }

        // Control: the host configuration's explicit opt-out (a boolean, or
        // the string `ah config set` writes), built under a subscriber of
        // this test's own ([`with_captured_warnings`]), with one warning per
        // request.
        for table in [
            serde_json::json!({ "require-imdsv2": false }),
            serde_json::json!({ "require-imdsv2": "false" }),
        ] {
            let (options, warnings) =
                with_captured_warnings(|| instance_options(config(table.clone())));
            assert_eq!(
                options, enabled,
                "{table} leaves the legacy endpoints enabled"
            );
            assert_eq!(
                warnings.matches("WARN").count(),
                1,
                "{table}: one warning: {warnings}"
            );
        }
    }

    /// A log sink for a test's own subscriber.
    #[derive(Clone, Default)]
    struct CapturedLogs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for CapturedLogs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl CapturedLogs {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    /// Run `f` under a subscriber of this thread's own that records WARN
    /// events, and return its result with the text recorded.
    ///
    /// Every test that can reach the opt-out warning runs it under one. A
    /// callsite first reached on a thread with no subscriber, while exactly
    /// one subscriber exists on another thread, is cached as disabled for
    /// every thread (tracing-core's `Rebuilder::JustOne` asks only the
    /// registering thread's default), and the capturing test would then see
    /// no warning at all.
    fn with_captured_warnings<T>(f: impl FnOnce() -> T) -> (T, String) {
        let logs = CapturedLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer({
                let logs = logs.clone();
                move || logs.clone()
            })
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .finish();
        let out = tracing::subscriber::with_default(subscriber, f);
        (out, logs.text())
    }

    /// The host configuration's opt-out as it reaches the wire, and its
    /// warning: a default launch and a launch by an adapter given
    /// `require-imdsv2 = false`, both sent to a local recording endpoint.
    /// The default launch sends `areLegacyImdsEndpointsDisabled: true` and
    /// logs nothing; the opted-out one sends `false` and logs exactly one
    /// warning that names the opt-out. Each launch runs under a subscriber of
    /// this test's own ([`with_captured_warnings`]).
    ///
    /// Falsifying mutation (run once, 2026-12-10): removing the warning
    /// turns this test and
    /// `launch_request_disables_legacy_imds_endpoints_unless_host_config_opts_out`
    /// red.
    #[test]
    fn host_opt_out_reaches_the_wire_and_warns_once_per_launch() {
        let server = MockServer::start();
        server.route(Method::Post, "/instances", |_| {
            CannedResponse::ok_json(serde_json::json!({"id": "ocid1.instance.oc1..optout"}))
        });
        let opts = VmCreateOptions {
            name: Some("imds"),
            image: "ocid1.image.oc1..img",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let payload = enrollment_payload(&opts);
        let tags = std::collections::BTreeMap::new();
        let opted_out =
            OciLaunchOptions::from_config_table(&serde_json::json!({ "require-imdsv2": false }))
                .expect("a valid [cloud.oci] table");

        let (_, default_warnings) = with_captured_warnings(|| {
            make_orch(&server.base_url)
                .create_vm_with_bootstrap(&opts, &payload, &tags)
                .expect("the default launch")
        });
        assert_eq!(default_warnings, "", "a default launch logs no warning");
        let (_, warnings) = with_captured_warnings(|| {
            make_orch(&server.base_url)
                .with_launch_options(opted_out)
                .create_vm_with_bootstrap(&opts, &payload, &tags)
                .expect("the opted-out launch")
        });

        let sent: Vec<serde_json::Value> = server
            .captured()
            .iter()
            .map(|request| serde_json::from_slice(&request.body).expect("a JSON body"))
            .collect();
        assert_eq!(sent.len(), 2, "two LaunchInstance requests");
        assert_eq!(
            sent[0]["instanceOptions"],
            serde_json::json!({ "areLegacyImdsEndpointsDisabled": true }),
            "the default launch"
        );
        assert_eq!(
            sent[1]["instanceOptions"],
            serde_json::json!({ "areLegacyImdsEndpointsDisabled": false }),
            "the opted-out launch"
        );
        assert_eq!(
            warnings.matches("WARN").count(),
            1,
            "one warning, for the opted-out launch: {warnings}"
        );
        assert!(
            warnings.contains("require-imdsv2 = false"),
            "the warning names the opt-out: {warnings}"
        );
    }

    /// A `[cloud.oci]` table the adapter cannot read is refused with the key
    /// named, so a misspelt or mistyped opt-out never launches with a
    /// silently chosen metadata setting, either way.
    #[test]
    fn oci_config_table_refuses_unknown_keys_and_malformed_values() {
        let refused = |table: serde_json::Value| {
            OciLaunchOptions::from_config_table(&table).expect_err(&format!("{table} is refused"))
        };
        let err = refused(serde_json::json!({ "require-imdsv1": false }));
        assert!(err.contains("cloud.oci.require-imdsv1"), "{err}");
        for value in [
            serde_json::json!("no"),
            serde_json::json!(0),
            serde_json::json!(["false"]),
        ] {
            let err = refused(serde_json::json!({ "require-imdsv2": value }));
            assert!(err.contains("cloud.oci.require-imdsv2"), "{err}");
        }
        let err = refused(serde_json::json!("require-imdsv2 = false"));
        assert!(err.contains("cloud.oci"), "{err}");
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
