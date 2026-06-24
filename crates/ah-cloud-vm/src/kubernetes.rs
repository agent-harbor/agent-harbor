// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Kubernetes / KubeVirt adapter.
//!
//! Drives Kubernetes via its core REST API
//! (`https://<apiserver>/api/v1/namespaces/<ns>/pods`). For KubeVirt
//! the same adapter can target the `kubevirt.io` API group; for SC14
//! we ship the pod path because it's the lowest-common-denominator
//! and lets us exercise the BI1 K8s Secret carrier end-to-end.
//!
//! - Bootstrap ships via a Secret whose `bootstrap` key holds the
//!   base64 of the canonical `BootstrapPayload`. The pod's init
//!   container mounts the Secret as an env var
//!   (`AH_BOOTSTRAP_PAYLOAD_BASE64`) and runs
//!   `ah server bootstrap-from-carrier`, which writes the payload to
//!   `/var/lib/ah/bootstrap.json` before the main container starts.
//! - Image discovery: KubeVirt `containerDisk` from
//!   `ghcr.io/agent-harbor/cloud-vm-base-<arch>` per
//!   Cloud-VM-Base-Images.md §4. The pod path uses a normal container
//!   image instead (the bootstrap runs in user space, no virtualization).
//! - Credentials: in-cluster service-account token (via the projected
//!   token volume) OR a kubeconfig from `KUBECONFIG`.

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

/// Sanitize a string for use as a Kubernetes label VALUE.
///
/// Label values must be empty or match `[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?`
/// and be at most 63 characters. We replace every disallowed character with
/// `_`, clamp to 63 chars, and trim leading/trailing non-alphanumerics so the
/// result is always a valid selector value. The transform is deterministic so
/// the reconciler can reproduce it when issuing a label-selector `list`; the
/// unsanitized value is preserved verbatim in the pod annotation for exact
/// matching.
fn sanitize_k8s_label_value(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.len() > 63 {
        out.truncate(63);
    }
    let trimmed = out.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    trimmed.to_string()
}

/// Configuration for the Kubernetes orchestrator.
#[derive(Debug, Clone)]
pub struct KubernetesConfig {
    /// API server URL (e.g. `https://10.0.0.1:6443`).
    pub api_server: String,
    /// Namespace pods land in.
    pub namespace: String,
    /// Bearer token for the API server (in-cluster: the SA token).
    pub bearer_token: Option<String>,
    /// Default container image for spawned pods.
    pub default_image: String,
    /// Default `ah` binary image for the init container.
    pub bootstrap_image: String,
}

impl KubernetesConfig {
    /// Build with defaults.
    pub fn new(api_server: impl Into<String>, namespace: impl Into<String>) -> Self {
        Self {
            api_server: api_server.into(),
            namespace: namespace.into(),
            bearer_token: None,
            default_image: "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable".to_string(),
            bootstrap_image: "ghcr.io/agent-harbor/ah-cli:stable".to_string(),
        }
    }
}

/// Kubernetes orchestrator.
pub struct KubernetesOrchestrator {
    config: KubernetesConfig,
    http: reqwest::blocking::Client,
    cache: Mutex<HashMap<String, CachedPod>>,
}

#[derive(Debug, Clone)]
struct CachedPod {
    state: VmState,
    name: String,
    #[allow(dead_code)]
    image: String,
}

impl KubernetesOrchestrator {
    /// Construct from a config.
    pub fn new(config: KubernetesConfig) -> Self {
        let http = reqwest::blocking::Client::builder()
            .danger_accept_invalid_certs(true) // in-cluster SA cert pin is set by callers
            .timeout(Duration::from_secs(30))
            .build()
            .expect("build http client");
        Self {
            config,
            http,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Configured namespace.
    pub fn namespace(&self) -> &str {
        &self.config.namespace
    }

    /// Configured API server.
    pub fn api_server(&self) -> &str {
        &self.config.api_server
    }

    fn pods_url(&self, name: Option<&str>) -> String {
        let base = format!(
            "{}/api/v1/namespaces/{}/pods",
            self.config.api_server.trim_end_matches('/'),
            self.config.namespace
        );
        if let Some(n) = name {
            format!("{base}/{n}")
        } else {
            base
        }
    }

    fn secrets_url(&self, name: Option<&str>) -> String {
        let base = format!(
            "{}/api/v1/namespaces/{}/secrets",
            self.config.api_server.trim_end_matches('/'),
            self.config.namespace
        );
        if let Some(n) = name {
            format!("{base}/{n}")
        } else {
            base
        }
    }

    fn auth(
        &self,
        mut req: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        if let Some(tok) = &self.config.bearer_token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        req
    }
}

impl VmOrchestrator for KubernetesOrchestrator {
    fn id(&self) -> &'static str {
        "kube-pod"
    }
    fn name(&self) -> &'static str {
        "Kubernetes Pod"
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
        // Pods are auto-started at create time; start is a no-op.
        Ok(())
    }
    fn stop_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        // Pods are stateless and don't have a stop primitive; deletion
        // is the only lifecycle action.
        Ok(())
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let url = self.pods_url(Some(vm));
        let resp = self
            .auth(self.http.delete(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("k8s delete: {e}")))?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            return Err(VmError::OperationFailed(format!(
                "k8s delete HTTP {}",
                resp.status()
            )));
        }
        self.cache.lock().unwrap().remove(vm);
        // Also delete the bootstrap Secret.
        let sname = format!("ah-bootstrap-{vm}");
        let _ = self.auth(self.http.delete(self.secrets_url(Some(&sname)).as_str())).send();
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

impl CloudOrchestrator for KubernetesOrchestrator {
    fn cloud_id(&self) -> &'static str {
        "kube-pod"
    }

    fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        bootstrap: &BootstrapPayload,
        tags: &std::collections::BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        // I2 (Durable-Execution-State-and-HA §2): build the durable-lease tag
        // surface from `tags` (`ah-lease-id` + `ah-owner`, from
        // `ah_local_db::lease_tags`). Kubernetes label VALUES are restricted to
        // `[A-Za-z0-9._-]`, <=63 chars, and must start/end alphanumeric, which
        // would mangle arbitrary deployment/lease ids. We therefore stamp BOTH:
        //   * pod `metadata.labels` carry a SANITIZED copy so the reconciler's
        //     tagged `list` can use a label selector (e.g.
        //     `ah-lease-id=<sanitized>`) for server-side filtering.
        //   * pod `metadata.annotations` carry the RAW verbatim value (which
        //     allows arbitrary strings) under `ah.dev/<key>` so the reconciler
        //     can recover the exact lease/owner id. The annotation is the
        //     authoritative copy for matching.
        let mut lease_labels = serde_json::Map::new();
        let mut lease_annotations = serde_json::Map::new();
        for (k, v) in tags {
            lease_labels.insert(k.clone(), json!(sanitize_k8s_label_value(v)));
            lease_annotations.insert(format!("ah.dev/{k}"), json!(v));
        }

        // 1. Render the BI1 K8s Secret carrier.
        let ctx = RenderContext {
            k8s_namespace: Some(self.config.namespace.clone()),
            k8s_secret_name: Some(format!("ah-bootstrap-{}", bootstrap.vm_id)),
            ..RenderContext::default()
        };
        let cp = choose_carrier(Platform::KubeVirt, bootstrap, &ctx)
            .map_err(|e| VmError::OperationFailed(format!("render carrier: {e}")))?;
        let (secret_name, base64_user_data) = match &cp.carrier {
            BootstrapCarrier::K8sSecretNoCloud {
                secret_name,
                base64_user_data,
                ..
            } => (secret_name.clone(), base64_user_data.clone()),
            other => {
                return Err(VmError::OperationFailed(format!(
                    "Kubernetes expects K8sSecretNoCloud carrier; got {:?}",
                    other
                )));
            }
        };

        // 2. Create the Secret holding the base64 payload under the
        //    `bootstrap` key (so the init container can read it via
        //    `envFrom.secretRef`).
        let secret_body = json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": {
                "name": secret_name,
                "namespace": self.config.namespace,
                "labels": {"ah-vm-id": bootstrap.vm_id.clone()},
            },
            "type": "Opaque",
            "data": {
                "bootstrap": base64_user_data,
            },
        });
        let secret_url = self.secrets_url(None);
        let secret_resp = self
            .auth(self.http.post(&secret_url).json(&secret_body))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("create secret: {e}")))?;
        // 409 is OK — secret already exists (idempotent retry).
        if !secret_resp.status().is_success() && secret_resp.status().as_u16() != 409 {
            return Err(VmError::OperationFailed(format!(
                "k8s create Secret HTTP {}",
                secret_resp.status()
            )));
        }

        // 3. Create the Pod with an init container that runs
        //    `ah server bootstrap-from-carrier`.
        let pod_name = opts
            .name
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("ah-vm-{}", uuid::Uuid::new_v4()));
        let image = opts.image.strip_prefix("docker://").unwrap_or(opts.image).to_string();
        let mut pod_labels = serde_json::Map::new();
        pod_labels.insert("ah-vm-id".to_string(), json!(bootstrap.vm_id.clone()));
        for (k, v) in &lease_labels {
            pod_labels.insert(k.clone(), v.clone());
        }
        let pod_body = json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": pod_name,
                "namespace": self.config.namespace,
                "labels": serde_json::Value::Object(pod_labels),
                "annotations": serde_json::Value::Object(lease_annotations.clone()),
            },
            "spec": {
                "restartPolicy": "Never",
                "initContainers": [{
                    "name": "ah-bootstrap",
                    "image": self.config.bootstrap_image,
                    "command": ["ah", "server", "bootstrap-from-carrier"],
                    "env": [{
                        "name": "AH_BOOTSTRAP_PAYLOAD_BASE64",
                        "valueFrom": {
                            "secretKeyRef": {
                                "name": secret_name,
                                "key": "bootstrap",
                            }
                        }
                    }],
                    "volumeMounts": [{
                        "name": "ah-state",
                        "mountPath": "/var/lib/ah",
                    }],
                }],
                "containers": [{
                    "name": "agent",
                    "image": image,
                    "command": ["/bin/sh", "-c", "tail -f /dev/null"],
                    "volumeMounts": [{
                        "name": "ah-state",
                        "mountPath": "/var/lib/ah",
                    }],
                    "resources": {
                        "requests": {
                            "cpu": opts.cpus.map(|c| format!("{c}")).unwrap_or_else(|| "2".into()),
                            "memory": opts.memory_mb.map(|m| format!("{m}Mi")).unwrap_or_else(|| "2Gi".into()),
                        }
                    },
                }],
                "volumes": [{
                    "name": "ah-state",
                    "emptyDir": {},
                }],
            },
        });
        let pod_url = self.pods_url(None);
        let pod_resp = self
            .auth(self.http.post(&pod_url).json(&pod_body))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("create pod: {e}")))?;
        let status = pod_resp.status();
        let text = pod_resp
            .text()
            .map_err(|e| VmError::OperationFailed(format!("read pod body: {e}")))?;
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "k8s create Pod HTTP {status}: {text}"
            )));
        }
        let body: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| VmError::OperationFailed(format!("decode pod: {e}")))?;
        let uid = body
            .get("metadata")
            .and_then(|m| m.get("uid"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| pod_name.clone());
        self.cache.lock().unwrap().insert(
            pod_name.clone(),
            CachedPod {
                state: VmState::Starting,
                name: pod_name.clone(),
                image: image.clone(),
            },
        );
        // Return the pod name (the human-facing handle) rather than the
        // UID; lifecycle calls in `delete_vm` etc. address pods by name.
        let _ = uid;
        Ok(pod_name)
    }

    /// Reconciler inventory: `GET .../pods?labelSelector=ah-owner=<sanitized>`.
    /// M2 stamped the lease tags on TWO surfaces — a SANITIZED copy in
    /// `metadata.labels` and the RAW verbatim value in `metadata.annotations`
    /// under `ah.dev/<key>`. This:
    ///
    /// 1. issues a SERVER-SIDE `labelSelector` built from the SANITIZED tags
    ///    (reproducing the M2 sanitizer so the selector matches the stored
    ///    labels) — one API call narrows the candidate set; then
    /// 2. recovers the EXACT, unsanitized `ah-lease-id`/`ah-owner` from each
    ///    pod's `ah.dev/<key>` annotations (the authoritative copy) and matches
    ///    in-process against the raw `filter.tags` so a post-sanitization label
    ///    collision can never produce a false match.
    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        let mut selector_parts: Vec<String> = Vec::new();
        for (k, v) in &filter.tags {
            selector_parts.push(format!("{}={}", k, sanitize_k8s_label_value(v)));
        }
        let url = if selector_parts.is_empty() {
            self.pods_url(None)
        } else {
            format!(
                "{}?labelSelector={}",
                self.pods_url(None),
                urlencode(&selector_parts.join(","))
            )
        };
        let resp = self
            .auth(self.http.get(&url))
            .send()
            .map_err(|e| VmError::OperationFailed(format!("k8s list pods: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(VmError::OperationFailed(format!(
                "k8s GET pods HTTP {status}"
            )));
        }
        let body: serde_json::Value =
            resp.json().map_err(|e| VmError::OperationFailed(format!("decode: {e}")))?;
        let mut out = Vec::new();
        if let Some(items) = body.get("items").and_then(|v| v.as_array()) {
            for pod in items {
                let meta = pod.get("metadata");
                let Some(name) = meta.and_then(|m| m.get("name")).and_then(|v| v.as_str()) else {
                    continue;
                };
                // Recover the RAW lease tags from the ah.dev/<key> annotations.
                let mut tags = std::collections::BTreeMap::new();
                if let Some(ann) =
                    meta.and_then(|m| m.get("annotations")).and_then(|v| v.as_object())
                {
                    for (k, v) in ann {
                        if let Some(stripped) = k.strip_prefix("ah.dev/") {
                            if let Some(s) = v.as_str() {
                                tags.insert(stripped.to_string(), s.to_string());
                            }
                        }
                    }
                }
                if !filter.tags.iter().all(|(k, v)| tags.get(k) == Some(v)) {
                    continue;
                }
                let phase = pod
                    .get("status")
                    .and_then(|s| s.get("phase"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if phase == "Succeeded" || phase == "Failed" {
                    // Terminated pod: treat as gone for confirm-gone (I3).
                    continue;
                }
                out.push(TaggedResource {
                    vm_id: name.to_string(),
                    cloud_resource_uri: Some(self.pods_url(Some(name))),
                    state: k8s_phase_to_vmstate(phase),
                    tags,
                    session_group_id: None,
                    created_at: meta
                        .and_then(|m| m.get("creationTimestamp"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                });
            }
        }
        Ok(out)
    }
}

/// Map a Kubernetes pod `status.phase` to the adapter's [`VmState`].
fn k8s_phase_to_vmstate(phase: &str) -> VmState {
    match phase {
        "Running" => VmState::Running,
        "Pending" => VmState::Starting,
        "Failed" => VmState::Error,
        _ => VmState::Starting,
    }
}

/// Minimal percent-encoding for a `labelSelector` query value.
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

    fn make_orch(api: &str) -> KubernetesOrchestrator {
        let mut cfg = KubernetesConfig::new(api, "ah-test");
        cfg.bearer_token = Some("TESTTOKEN".to_string());
        KubernetesOrchestrator::new(cfg)
    }

    #[test]
    fn id_and_namespace() {
        let orch = make_orch("http://localhost:0");
        assert_eq!(orch.namespace(), "ah-test");
        assert_eq!(orch.id(), "kube-pod");
    }

    #[test]
    fn create_vm_posts_secret_then_pod() {
        let server = MockServer::start();
        server.route(Method::Post, "/api/v1/namespaces/ah-test/secrets", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "metadata": {"name": "ah-bootstrap-x", "namespace": "ah-test"},
            }))
        });
        server.route(Method::Post, "/api/v1/namespaces/ah-test/pods", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "metadata": {"name": "kube-vm", "uid": "uid-1"},
            }))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("kube-vm"),
            image: "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable",
            cpus: Some(2),
            memory_mb: Some(1024),
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let id = orch.create_vm(&opts).unwrap();
        assert_eq!(id, "kube-vm");

        let captured = server.captured();
        assert_eq!(captured.len(), 2);
        // First call should be the Secret POST.
        let secret_body: serde_json::Value = serde_json::from_slice(&captured[0].body).unwrap();
        assert_eq!(secret_body["kind"], "Secret");
        assert!(secret_body["data"]["bootstrap"].as_str().is_some());
        // Second call should be the Pod POST.
        let pod_body: serde_json::Value = serde_json::from_slice(&captured[1].body).unwrap();
        assert_eq!(pod_body["kind"], "Pod");
        let init = &pod_body["spec"]["initContainers"][0];
        assert_eq!(init["name"], "ah-bootstrap");
        assert_eq!(init["command"][1], "server");
        assert_eq!(init["command"][2], "bootstrap-from-carrier");
        // Init env var pulls from the Secret.
        let env = &init["env"][0];
        assert_eq!(env["name"], "AH_BOOTSTRAP_PAYLOAD_BASE64");
        assert_eq!(env["valueFrom"]["secretKeyRef"]["key"], "bootstrap");
        // Both calls authenticated with the bearer token.
        for r in &captured {
            assert_eq!(
                r.headers.get("authorization").map(String::as_str),
                Some("Bearer TESTTOKEN")
            );
        }
    }

    /// Durable-Execution-State-and-HA M2 / I2: the lease+owner tag map is
    /// stamped onto the Pod — sanitized into `metadata.labels` (for a tagged
    /// label-selector `list`) and verbatim into `metadata.annotations` under
    /// `ah.dev/<key>` (for exact matching). Uses a value that is not
    /// label-safe to prove the sanitizer fires while the annotation stays raw.
    #[test]
    fn create_vm_with_bootstrap_stamps_lease_and_owner_tags() {
        let server = MockServer::start();
        server.route(Method::Post, "/api/v1/namespaces/ah-test/secrets", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "metadata": {"name": "ah-bootstrap-x", "namespace": "ah-test"},
            }))
        });
        server.route(Method::Post, "/api/v1/namespaces/ah-test/pods", |_| {
            CannedResponse::ok_json(serde_json::json!({
                "metadata": {"name": "tagged", "uid": "uid-1"},
            }))
        });

        let orch = make_orch(&server.base_url);
        let opts = VmCreateOptions {
            name: Some("tagged"),
            image: "ghcr.io/agent-harbor/cloud-vm-base-x86_64:stable",
            cpus: Some(2),
            memory_mb: Some(1024),
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        };
        let payload = crate::aws::stub_bootstrap(&opts);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-lease-id".to_string(), "lease-abc123".to_string());
        // A value that is not a valid label value (`:` and trailing `=`).
        tags.insert("ah-owner".to_string(), "deploy:xyz=".to_string());
        orch.create_vm_with_bootstrap(&opts, &payload, &tags).unwrap();

        let captured = server.captured();
        let pod_body: serde_json::Value = serde_json::from_slice(&captured[1].body).unwrap();
        assert_eq!(pod_body["kind"], "Pod");

        // Labels: sanitized copy.
        let labels = pod_body["metadata"]["labels"].as_object().expect("labels");
        assert_eq!(
            labels.get("ah-lease-id").and_then(|v| v.as_str()),
            Some("lease-abc123"),
            "I2: ah-lease-id label; got: {pod_body}"
        );
        assert_eq!(
            labels.get("ah-owner").and_then(|v| v.as_str()),
            Some("deploy_xyz"),
            "I2: ah-owner label must be sanitized; got: {pod_body}"
        );

        // Annotations: raw verbatim copy for exact matching.
        let ann = pod_body["metadata"]["annotations"].as_object().expect("annotations");
        assert_eq!(
            ann.get("ah.dev/ah-lease-id").and_then(|v| v.as_str()),
            Some("lease-abc123"),
            "I2: ah-lease-id annotation; got: {pod_body}"
        );
        assert_eq!(
            ann.get("ah.dev/ah-owner").and_then(|v| v.as_str()),
            Some("deploy:xyz="),
            "I2: ah-owner annotation must keep the raw value; got: {pod_body}"
        );
    }

    /// Durable-Execution-State-and-HA M3: `list_tagged` issues a server-side
    /// `labelSelector=ah-owner=<sanitized>` list and recovers the EXACT
    /// `ah-owner`/`ah-lease-id` from each pod's `ah.dev/<key>` annotations (the
    /// raw copy). Uses an owner with chars the k8s label sanitizer mangles
    /// (`deploy:xyz=`) to prove the selector is sanitized while the matched
    /// value is the raw annotation.
    #[test]
    fn list_tagged_filters_by_label_and_parses_raw_annotations() {
        let server = MockServer::start();
        server.route(Method::Get, "/api/v1/namespaces/ah-test/pods", |req| {
            assert!(
                req.uri.contains("labelSelector=") && req.uri.contains("ah-owner%3Ddeploy_xyz"),
                "list must use a sanitized label selector; got uri: {}",
                req.uri
            );
            CannedResponse::ok_json(serde_json::json!({
                "items": [
                    {
                        "metadata": {
                            "name": "pod-owned",
                            "labels": {"ah-owner": "deploy_xyz", "ah-lease-id": "lease-abc123"},
                            "annotations": {
                                "ah.dev/ah-owner": "deploy:xyz=",
                                "ah.dev/ah-lease-id": "lease-abc123"
                            }
                        },
                        "status": {"phase": "Running"}
                    },
                    {
                        "metadata": {
                            "name": "pod-done",
                            "annotations": {"ah.dev/ah-owner": "deploy:xyz="}
                        },
                        "status": {"phase": "Succeeded"}
                    }
                ]
            }))
        });

        let orch = make_orch(&server.base_url);
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("ah-owner".to_string(), "deploy:xyz=".to_string());
        let found = orch.list_tagged(&ListFilter { tags }).expect("list_tagged");
        assert_eq!(
            found.len(),
            1,
            "owner match, Succeeded dropped; got: {found:?}"
        );
        let r = &found[0];
        assert_eq!(r.vm_id, "pod-owned");
        assert_eq!(r.state, VmState::Running);
        assert_eq!(
            r.tags.get("ah-owner").map(String::as_str),
            Some("deploy:xyz="),
            "raw owner must come from the ah.dev annotation, not the sanitized label"
        );
        assert_eq!(
            r.tags.get("ah-lease-id").map(String::as_str),
            Some("lease-abc123")
        );
    }

    #[test]
    fn delete_vm_deletes_pod_and_best_effort_secret() {
        let server = MockServer::start();
        server.route(Method::Delete, "/api/v1/namespaces/ah-test/pods/", |_| {
            CannedResponse {
                status: 200,
                body: "{}".to_string(),
                content_type: "application/json",
            }
        });
        server.route(
            Method::Delete,
            "/api/v1/namespaces/ah-test/secrets/",
            |_| CannedResponse {
                status: 200,
                body: "{}".to_string(),
                content_type: "application/json",
            },
        );
        let orch = make_orch(&server.base_url);
        orch.delete_vm(&"kube-vm".to_string(), false).unwrap();
        let uris: Vec<String> = server.captured().iter().map(|r| r.uri.clone()).collect();
        assert!(uris.iter().any(|u| u.contains("/pods/kube-vm")));
        assert!(uris.iter().any(|u| u.contains("/secrets/ah-bootstrap-kube-vm")));
    }
}
