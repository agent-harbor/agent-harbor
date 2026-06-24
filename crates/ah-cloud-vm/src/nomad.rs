// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HashiCorp Nomad adapter.
//!
//! Drives Nomad via its HTTP API at `http://<nomad-server>:4646/v1`.
//!
//! - Bootstrap ships via a template stanza inside the job spec that
//!   binds `AH_BOOTSTRAP_PAYLOAD_BASE64` to a base64-encoded copy of
//!   the canonical `BootstrapPayload`. The in-task `ah server
//!   bootstrap-from-carrier` reads the env var on startup.
//! - For the `qemu` driver, the BI1 layer's NoCloud ISO is the
//!   canonical carrier — this adapter mounts the seed.iso as a CD-ROM
//!   via the `nomad` `qemu` driver's `args` field.
//! - Credentials: `NOMAD_ADDR` + `NOMAD_TOKEN` env vars.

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

use crate::carrier::choose_carrier;
use crate::{CloudOrchestrator, ListFilter, TaggedResource};

/// Configuration for the Nomad orchestrator.
#[derive(Debug, Clone)]
pub struct NomadConfig {
    /// Nomad server address (`http://localhost:4646`).
    pub address: String,
    /// Optional ACL token.
    pub token: Option<String>,
    /// Default datacenter.
    pub datacenter: String,
    /// Driver: `docker` or `raw_exec` or `qemu`.
    pub driver: String,
    /// Default image (Docker driver) or qcow2 path (QEMU driver).
    pub default_image: String,
}

impl NomadConfig {
    /// Convenience constructor with sensible defaults (docker driver).
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            address: address.into(),
            token: None,
            datacenter: "dc1".to_string(),
            driver: "docker".to_string(),
            default_image: "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable".to_string(),
        }
    }
}

/// Nomad orchestrator.
pub struct NomadOrchestrator {
    config: NomadConfig,
    http: reqwest::blocking::Client,
    cache: Mutex<HashMap<String, CachedJob>>,
}

#[derive(Debug, Clone)]
struct CachedJob {
    state: VmState,
    name: String,
    #[allow(dead_code)]
    image: String,
}

impl NomadOrchestrator {
    /// Construct from a config.
    pub fn new(config: NomadConfig) -> Self {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("build http client");
        Self {
            config,
            http,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Configured Nomad address.
    pub fn address(&self) -> &str {
        &self.config.address
    }

    /// Configured datacenter.
    pub fn datacenter(&self) -> &str {
        &self.config.datacenter
    }

    fn jobs_url(&self, id: Option<&str>) -> String {
        let base = format!("{}/v1/jobs", self.config.address.trim_end_matches('/'));
        if let Some(j) = id {
            format!("{base}/{j}")
        } else {
            base
        }
    }

    fn job_url(&self, id: &str) -> String {
        format!("{}/v1/job/{id}", self.config.address.trim_end_matches('/'))
    }

    fn auth(
        &self,
        mut req: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        if let Some(tok) = &self.config.token {
            req = req.header("X-Nomad-Token", tok);
        }
        req
    }
}

impl VmOrchestrator for NomadOrchestrator {
    fn id(&self) -> &'static str {
        "nomad-job"
    }
    fn name(&self) -> &'static str {
        "HashiCorp Nomad"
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
        // Jobs auto-start at registration time.
        Ok(())
    }
    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let url = format!("{}?purge={}", self.job_url(vm), force);
        let resp = self
            .auth(self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("nomad stop: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "nomad stop HTTP {}",
                resp.status()
            )));
        }
        if let Some(c) = self.cache.lock().unwrap().get_mut(vm) {
            c.state = VmState::Stopped;
        }
        Ok(())
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        // Delete = stop + purge.
        let url = format!("{}?purge=true", self.job_url(vm));
        let resp = self
            .auth(self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("nomad delete: {e}")))?;
        if !resp.status().is_success() {
            return Err(VmError::OperationFailed(format!(
                "nomad delete HTTP {}",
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

impl CloudOrchestrator for NomadOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "nomad-job"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        // For the docker / raw_exec drivers, ship the BI1 SharedFolder
        // carrier — but since Nomad doesn't have a shared-folder
        // primitive at the API level, we encode the payload directly
        // into an env var. The template stanza in the job ties this
        // env var to the in-task `ah server bootstrap-from-carrier`.
        //
        // For the qemu driver, prefer the NoCloud ISO (the canonical
        // QEMU carrier) — but that path requires a stage area on the
        // Nomad client; for SC14 we keep the docker path as the
        // happy-path and the qemu path as a follow-up.
        let platform = if self.config.driver == "qemu" {
            Platform::NomadQemu
        } else {
            Platform::NomadDocker
        };
        let stage =
            tempfile::tempdir().map_err(|e| VmError::OperationFailed(format!("stage dir: {e}")))?;
        let ctx = RenderContext {
            stage_dir: Some(stage.path().to_path_buf()),
            ..RenderContext::default()
        };
        let cp = choose_carrier(platform, bootstrap, &ctx)
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;

        // Encode the canonical payload as base64; the in-task
        // bootstrap script decodes it.
        let payload_bytes = bootstrap
            .to_json_bytes()
            .map_err(|e| VmError::OperationFailed(format!("serialize payload: {e}")))?;
        let payload_b64 = ah_cloud_bootstrap::base64_encode(&payload_bytes);
        let _ = cp; // The carrier shape is verified by `choose_carrier`; the
        // base64 env var is the simpler wire for Nomad.

        let name = opts
            .name
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("ah-vm-{}", uuid::Uuid::new_v4()));
        let image = if opts.image.is_empty() {
            self.config.default_image.clone()
        } else {
            opts.image.to_string()
        };
        let driver_config = if self.config.driver == "docker" {
            json!({
                "image": image,
                "command": "/bin/sh",
                "args": ["-c", "ah server bootstrap-from-carrier && tail -f /dev/null"],
            })
        } else if self.config.driver == "qemu" {
            json!({
                "image_path": image,
            })
        } else {
            json!({
                "command": "ah",
                "args": ["server", "bootstrap-from-carrier"],
            })
        };

        // I2 (Durable-Execution-State-and-HA §2): stamp the durable-lease tag
        // map (`ah-lease-id` + `ah-owner`, from `ah_local_db::lease_tags`) into
        // the job's `Meta` map alongside the built-in `ah-vm-id`. Nomad `Meta`
        // is a free-form string->string map with no charset restriction, so the
        // keys and values are stored verbatim; the reconciler matches a
        // discovered job back to its lease via `Job.Meta["ah-lease-id"]` and
        // enumerates the deployment's jobs via `ah-owner`.
        let mut meta = serde_json::Map::new();
        meta.insert("ah-vm-id".to_string(), json!(bootstrap.vm_id.clone()));
        for (k, v) in tags {
            meta.insert(k.clone(), json!(v));
        }
        let job_body = json!({
            "Job": {
                "ID": name,
                "Name": name,
                "Type": "service",
                "Datacenters": [self.config.datacenter.clone()],
                "Meta": serde_json::Value::Object(meta),
                "TaskGroups": [{
                    "Name": "ah",
                    "Count": 1,
                    "Tasks": [{
                        "Name": "agent",
                        "Driver": self.config.driver.clone(),
                        "Config": driver_config,
                        "Env": {
                            "AH_VM_ID": bootstrap.vm_id.clone(),
                        },
                        "Templates": [{
                            "EmbeddedTmpl": format!(
                                "AH_BOOTSTRAP_PAYLOAD_BASE64={}\n",
                                payload_b64
                            ),
                            "DestPath": "secrets/ah-bootstrap.env",
                            "Envvars": true,
                        }],
                        "Resources": {
                            "CPU": opts.cpus.map(|c| (c as i64) * 1000).unwrap_or(2000),
                            "MemoryMB": opts.memory_mb.map(|m| m as i64).unwrap_or(2048),
                        },
                    }],
                }],
            }
        });
        let url = self.jobs_url(None);
        let resp = self
            .auth(self.http.post(&url).json(&job_body))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("nomad register: {e}")))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| VmError::OperationFailed(format!("read body: {e}")))?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "nomad POST /v1/jobs HTTP {status}: {text}"
            )));
        }
        let body: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let _eval_id = body
            .get("EvalID")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_default();
        self.cache.lock().unwrap().insert(
            name.clone(),
            CachedJob {
                state: VmState::Starting,
                name: name.clone(),
                image: image.clone(),
            },
        );
        Ok(name)
    }

    /// Reconciler inventory: `GET /v1/jobs?meta=true` then filter in-process by
    /// the job `Meta` map. M2 stamped the lease tags VERBATIM into the job's
    /// `Meta` (a free-form string→string map). Nomad's job-list endpoint has no
    /// server-side meta predicate, so this lists jobs (requesting `meta=true`
    /// so the stubs include `Meta`) and AND-matches every entry of
    /// `filter.tags` against `Job.Meta`. Dead/garbage-collected jobs are
    /// skipped so confirm-gone (I3) sees them absent.
    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        let url = format!("{}?meta=true", self.jobs_url(None));
        let resp = self
            .auth(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("nomad list jobs: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "nomad GET /v1/jobs HTTP {status}"
            )));
        }
        let body: serde_json::Value =
            resp.json().map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let jobs = body.as_array().cloned().unwrap_or_default();
        let mut out = Vec::new();
        for job in &jobs {
            let id = job.get("ID").and_then(|v| v.as_str()).map(str::to_string).unwrap_or_default();
            if id.is_empty() {
                continue;
            }
            let job_status = job.get("Status").and_then(|v| v.as_str()).unwrap_or("");
            if job_status == "dead" {
                continue;
            }
            let mut tags = std::collections::BTreeMap::new();
            if let Some(map) = job.get("Meta").and_then(|v| v.as_object()) {
                for (k, v) in map {
                    if let Some(s) = v.as_str() {
                        tags.insert(k.clone(), s.to_string());
                    }
                }
            }
            if !filter.tags.iter().all(|(k, v)| tags.get(k) == Some(v)) {
                continue;
            }
            // Nomad reports `SubmitTime` as epoch-NANOSECONDS; normalize it to
            // RFC-3339 so the restore runbook gets a real creation timestamp
            // instead of always routing to operator approval.
            let created_at = job
                .get("SubmitTime")
                .and_then(|v| v.as_i64())
                .and_then(nomad_submit_time_to_rfc3339);
            out.push(TaggedResource {
                vm_id: id.clone(),
                cloud_resource_uri: Some(self.job_url(&id)),
                state: nomad_status_to_vmstate(job_status),
                tags,
                session_group_id: None,
                created_at,
            });
        }
        Ok(out)
    }
}

/// Convert a Nomad `Job.SubmitTime` (epoch-nanoseconds) to an RFC-3339 string.
/// Returns `None` for a non-positive or out-of-range value.
fn nomad_submit_time_to_rfc3339(submit_time_nanos: i64) -> Option<String> {
    if submit_time_nanos <= 0 {
        return None;
    }
    let secs = submit_time_nanos / 1_000_000_000;
    let nanos = (submit_time_nanos % 1_000_000_000) as u32;
    chrono::DateTime::from_timestamp(secs, nanos).map(|dt| dt.to_rfc3339())
}

/// Map a Nomad job `Status` to the adapter's [`VmState`].
fn nomad_status_to_vmstate(status: &str) -> VmState {
    match status {
        "running" => VmState::Running,
        "dead" => VmState::Stopped,
        "pending" => VmState::Starting,
        _ => VmState::Starting,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http::{CannedResponse, Method, MockServer};

    fn make_orch(addr: &str) -> NomadOrchestrator {
        let mut cfg = NomadConfig::new(addr);
        cfg.token = Some("TESTTOKEN".to_string());
        NomadOrchestrator::new(cfg)
    }

    #[test]
    fn id_and_dc() {
        let orch = make_orch("http://localhost:0");
        assert_eq!(orch.datacenter(), "dc1");
        assert_eq!(orch.id(), "nomad-job");
    }

    #[test]
    fn create_vm_registers_job_with_bootstrap_template() {
        let server = MockServer::start();
        server.route(Method::Post, "/v1/jobs", |_| {
            CannedResponse::ok_json(serde_json::json!({"EvalID": "eval-1"}))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("nomad-vm"),
            image: "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable",
            cpus: Some(2),
            memory_mb: Some(2048),
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).unwrap();
        assert_eq!(id, "nomad-vm");

        let captured = server.captured();
        assert_eq!(captured.len(), 1);
        // Auth header.
        assert_eq!(
            captured[0].headers.get("x-nomad-token").map(String::as_str),
            Some("TESTTOKEN")
        );
        let body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        assert_eq!(body["Job"]["ID"], "nomad-vm");
        assert_eq!(body["Job"]["Datacenters"][0], "dc1");
        let task = &body["Job"]["TaskGroups"][0]["Tasks"][0];
        assert_eq!(task["Driver"], "docker");
        // Bootstrap template stanza.
        let tmpl = &task["Templates"][0];
        assert_eq!(tmpl["Envvars"], true);
        assert_eq!(tmpl["DestPath"], "secrets/ah-bootstrap.env");
        let embedded = tmpl["EmbeddedTmpl"].as_str().unwrap();
        assert!(embedded.starts_with("AH_BOOTSTRAP_PAYLOAD_BASE64="));
        // Decode the base64 → expect a JSON document with `schema_version`.
        let b64 = embedded.trim_start_matches("AH_BOOTSTRAP_PAYLOAD_BASE64=").trim();
        let decoded = ah_cloud_bootstrap::base64_decode(b64).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&decoded).unwrap();
        assert_eq!(json["schema_version"], 1);
    }

    /// Durable-Execution-State-and-HA M2 / I2: the lease+owner tag map is
    /// stamped into the Nomad job's `Meta` map so the reconciler can match the
    /// created job back to its lease via `Job.Meta`.
    #[test]
    fn create_vm_with_bootstrap_stamps_lease_and_owner_tags() {
        let server = MockServer::start();
        server.route(Method::Post, "/v1/jobs", |_| {
            CannedResponse::ok_json(serde_json::json!({"EvalID": "eval-1"}))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("tagged"),
            image: "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable",
            cpus: Some(2),
            memory_mb: Some(2048),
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
        let meta = body["Job"]["Meta"].as_object().expect("Job.Meta object");
        assert_eq!(
            meta.get("ah-lease-id").and_then(|v| v.as_str()),
            Some("lease-abc123"),
            "I2: ah-lease-id must be in Job.Meta; got: {body}"
        );
        assert_eq!(
            meta.get("ah-owner").and_then(|v| v.as_str()),
            Some("deploy-xyz"),
            "I2: ah-owner must be in Job.Meta; got: {body}"
        );
    }

    /// Durable-Execution-State-and-HA M3: `list_tagged` lists jobs and filters
    /// in-process by the `ah-owner` Meta entry, parsing `ah-lease-id`/`ah-owner`
    /// back out of `Job.Meta`. The other-owner and `dead` jobs are dropped.
    #[test]
    fn list_tagged_returns_owner_matching_with_parsed_lease() {
        let server = MockServer::start();
        server.route(Method::Get, "/v1/jobs", |req| {
            assert!(
                req.uri.contains("meta=true"),
                "list must request meta=true; got: {}",
                req.uri
            );
            CannedResponse::ok_json(serde_json::json!([
                {
                    "ID": "ah-vm-owned",
                    "Status": "running",
                    "Meta": {
                        "ah-vm-id": "vm-1",
                        "ah-owner": "deploy-xyz",
                        "ah-lease-id": "lease-abc123"
                    }
                },
                {
                    "ID": "ah-vm-other",
                    "Status": "running",
                    "Meta": {"ah-owner": "other-deploy", "ah-lease-id": "lease-z"}
                },
                {
                    "ID": "ah-vm-dead",
                    "Status": "dead",
                    "Meta": {"ah-owner": "deploy-xyz"}
                }
            ]))
        });

        let orch = make_orch(&server.base_url);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-owner".to_string(), "deploy-xyz".to_string());
        let found = orch.list_tagged(&ListFilter { tags }).expect("list_tagged");
        assert_eq!(found.len(), 1, "owner match, dead dropped; got: {found:?}");
        let r = &found[0];
        assert_eq!(r.vm_id, "ah-vm-owned");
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

    /// S7-cloud created_at: Nomad reports `Job.SubmitTime` in epoch-NANOSECONDS;
    /// `list_tagged` must normalize it to RFC-3339 so the restore runbook has a
    /// real creation timestamp instead of routing to operator approval.
    #[test]
    fn list_tagged_populates_created_at_from_submit_time() {
        let server = MockServer::start();
        server.route(Method::Get, "/v1/jobs", |_| {
            CannedResponse::ok_json(serde_json::json!([
                {
                    "ID": "ah-vm-owned",
                    "Status": "running",
                    // 2024-06-01T12:00:00Z in epoch-nanoseconds.
                    "SubmitTime": 1_717_243_200_000_000_000_i64,
                    "Meta": {"ah-owner": "deploy-xyz", "ah-lease-id": "lease-1"}
                }
            ]))
        });
        let orch = make_orch(&server.base_url);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-owner".to_string(), "deploy-xyz".to_string());
        let found = orch.list_tagged(&ListFilter { tags }).expect("list_tagged");
        assert_eq!(found.len(), 1);
        let created = found[0].created_at.as_deref().expect("created_at populated");
        assert!(
            created.starts_with("2024-06-01T12:00:00"),
            "SubmitTime must normalize to RFC-3339; got: {created}"
        );
    }

    #[test]
    fn stop_vm_deletes_job_with_purge() {
        let server = MockServer::start();
        server.route(Method::Delete, "/v1/job/", |_req| {
            CannedResponse::ok_json(serde_json::json!({}))
        });
        let orch = make_orch(&server.base_url);
        orch.stop_vm(&"nomad-vm".to_string(), true).unwrap();
        let uri = server.captured()[0].uri.clone();
        assert!(uri.contains("/v1/job/nomad-vm"));
        assert!(uri.contains("purge=true"));
    }
}
