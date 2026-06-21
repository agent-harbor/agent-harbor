// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC10 host-side launcher that boots a devcontainer instead of a VM.
//!
//! Implements [`ah_rest_server::vm_session_launcher::VmSessionLauncher`]
//! against the host's Docker / Podman runtime so the unified
//! `POST /api/v1/vm-sessions/launch` endpoint can drive the same
//! mint + stage + boot + await-enrollment + ExecuteAgent dispatch
//! chain that VMs use after SC2-SC9. The only difference is the
//! substrate: a Docker container instead of a Tart VM.
//!
//! # Pipeline
//!
//! For each `launch()` call the launcher:
//!
//! 1. Builds the BI1 [`BootstrapPayload`] using the JWT the handler
//!    minted against the live token issuer (identical to
//!    [`crate::agent::vm_session_launcher::TartVmSessionLauncher`]).
//! 2. Serializes the payload to JSON, base64-encodes it, and sets
//!    `AH_BOOTSTRAP_PAYLOAD_BASE64=<…>` on the `docker run`
//!    invocation. The in-container
//!    [`crate::server::bootstrap_from_carrier`] reads this env var
//!    BEFORE the canonical §4 paths and proceeds identically to the
//!    in-VM path.
//! 3. Starts a fresh container from `spec.vm_name` (interpreted as
//!    an OCI image reference; the field is reused verbatim to keep
//!    the `VmLaunchSpec` shape stable across substrates) with
//!    `--network host` so the in-container enrollment-daemon can
//!    dial the host's fleet QUIC port without per-port forwarding.
//!    The container is started in the background; the handler's
//!    presence-poll loop waits for the enrollment-daemon to dial
//!    back over QUIC.
//!
//! # Image selection
//!
//! `spec.vm_name` is the project image's OCI reference (e.g.
//! `ah-linux-debian-12-agent-harbor:latest`). The env var
//! `AH_DEVCONTAINER_IMAGE_OVERRIDE` overrides it per-deployment, the
//! same way `AH_VM_BASE_IMAGE` overrides for the VM launcher.
//!
//! # Failure modes
//!
//! - When neither `docker` nor `podman` is on PATH, `launch()`
//!   returns a clear error so the handler surfaces a
//!   `200 + status="error"` response with the diagnostic verbatim.
//! - When `docker run` fails, the captured stderr is returned to the
//!   handler in the error string.

use std::collections::HashMap;
use std::sync::Arc;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_rest_server::vm_session_launcher::{VmLaunchSpec, VmSessionLauncher};
use async_trait::async_trait;
use base64::Engine as _;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

/// Production launcher backed by the host's Docker / Podman runtime.
///
/// The launcher is stateless aside from the chosen runtime binary
/// (`docker` or `podman`). Construction probes `PATH` once; subsequent
/// `launch()` calls reuse the resolved binary.
pub struct DevcontainerSessionLauncher {
    runtime_bin: String,
    launched_containers: Mutex<HashMap<String, String>>,
}

impl DevcontainerSessionLauncher {
    /// Probe the host for `docker`, then `podman`. Returns `None` when
    /// neither is on PATH so the daemon can fall back to the
    /// `UnconfiguredVmSessionLauncher`.
    pub fn detect() -> Option<Arc<Self>> {
        if which::which("docker").is_ok() {
            return Some(Arc::new(Self {
                runtime_bin: "docker".to_string(),
                launched_containers: Mutex::new(HashMap::new()),
            }));
        }
        if which::which("podman").is_ok() {
            return Some(Arc::new(Self {
                runtime_bin: "podman".to_string(),
                launched_containers: Mutex::new(HashMap::new()),
            }));
        }
        None
    }

    /// Construct a launcher around a specific runtime binary. Tests
    /// pass `"docker"` or `"podman"` explicitly so the construction
    /// step doesn't depend on the host's PATH.
    pub fn with_runtime(runtime_bin: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            runtime_bin: runtime_bin.into(),
            launched_containers: Mutex::new(HashMap::new()),
        })
    }

    /// Public for tests: the resolved runtime binary name.
    pub fn runtime_bin(&self) -> &str {
        &self.runtime_bin
    }

    /// Build the BI1 BootstrapPayload from a `VmLaunchSpec`. Public so
    /// the unit tests can assert on the payload shape without spinning
    /// up a real container.
    pub fn build_bootstrap_payload(spec: &VmLaunchSpec) -> BootstrapPayload {
        let creator = CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "agent".to_string(),
            purpose: "SC10 devcontainer launcher".to_string(),
        };
        let enrollment = EnrollmentDetails {
            server_url: spec.server_url.clone(),
            fleet_url: spec.fleet_url.clone(),
            // The in-container daemon uses the JWT path, not SPIFFE
            // attestation, so the SPIFFE id is informational only.
            server_spiffe_id: format!("spiffe://ah.local/ah/serve/{}", spec.vm_name),
            server_tls_pin_sha256: spec.server_ca_pin_sha256.clone(),
            method: EnrollmentMethod::JwtToken,
            token: Some(spec.bootstrap_jwt.clone()),
            token_jti: Some(spec.bootstrap_jti.clone()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        };
        let project_id = spec.project_id.clone().unwrap_or_else(|| "ah-local-default".to_string());
        BootstrapPayload::new(
            &spec.vm_name,
            &spec.tenant_id,
            &project_id,
            creator,
            enrollment,
        )
    }

    /// Serialize + base64-encode the BI1 payload. Public so unit
    /// tests can verify the encoding matches the bootstrap-from-
    /// carrier decoder.
    pub fn encode_payload_env_value(payload: &BootstrapPayload) -> String {
        let json = serde_json::to_vec(payload).expect("BootstrapPayload serializes");
        base64::engine::general_purpose::STANDARD.encode(json)
    }

    /// Build the argv for the `docker run` invocation. Split out so
    /// unit tests can assert on the argv shape without invoking the
    /// container runtime.
    pub fn build_run_argv(&self, spec: &VmLaunchSpec, env_b64: &str) -> Vec<String> {
        let image = std::env::var("AH_DEVCONTAINER_IMAGE_OVERRIDE")
            .unwrap_or_else(|_| spec.vm_name.clone());
        let container_name = container_name_for_spec(spec);

        // `--network host` lets the in-container enrollment-daemon
        // dial the host's fleet QUIC port without per-port forwarding
        // (the host's REST + fleet URLs the launcher passes in are
        // `127.0.0.1:<port>`-style or LAN addresses). On macOS the
        // user can override with `AH_DEVCONTAINER_NETWORK=bridge` and
        // arrange port forwarding themselves; the launcher honours
        // the env var verbatim.
        let network =
            std::env::var("AH_DEVCONTAINER_NETWORK").unwrap_or_else(|_| "host".to_string());

        let mut argv: Vec<String> = vec![
            "run".to_string(),
            "--detach".to_string(),
            "--name".to_string(),
            container_name,
            "--network".to_string(),
            network,
            "--env".to_string(),
            format!("AH_BOOTSTRAP_PAYLOAD_BASE64={env_b64}"),
        ];

        // Recipe-authoring projects may want to inject extra env vars
        // via `AH_DEVCONTAINER_EXTRA_ENV` (semicolon-separated
        // `KEY=VALUE`); the launcher relays them verbatim.
        if let Ok(extra) = std::env::var("AH_DEVCONTAINER_EXTRA_ENV") {
            for kv in extra.split(';').filter(|s| !s.trim().is_empty()) {
                argv.push("--env".to_string());
                argv.push(kv.trim().to_string());
            }
        }

        argv.push(image);
        argv
    }

    async fn remember_launched_container(&self, spec: &VmLaunchSpec) {
        self.launched_containers
            .lock()
            .await
            .insert(spec.bootstrap_jti.clone(), container_name_for_spec(spec));
    }

    async fn take_launched_container(&self, spec: &VmLaunchSpec) -> String {
        self.launched_containers
            .lock()
            .await
            .remove(&spec.bootstrap_jti)
            .unwrap_or_else(|| container_name_for_spec(spec))
    }

    async fn remove_container(
        &self,
        spec: &VmLaunchSpec,
        container_name: &str,
    ) -> Result<(), String> {
        let output = tokio::process::Command::new(&self.runtime_bin)
            .args(["rm", "-f", container_name])
            .output()
            .await
            .map_err(|e| format!("spawn {} rm -f {container_name}: {e}", self.runtime_bin))?;

        if output.status.success() {
            return Ok(());
        }

        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = format!(
            "{} rm -f '{}' for devcontainer session '{}' failed: {} (stdout: {}; stderr: {})",
            self.runtime_bin,
            container_name,
            spec.vm_name,
            output.status,
            stdout.trim(),
            stderr.trim()
        );
        Err(detail)
    }
}

#[async_trait]
impl VmSessionLauncher for DevcontainerSessionLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        // SC10: accept both "devcontainer" and the legacy "docker" /
        // "podman" tokens so existing callers that pass the runtime
        // name directly continue to work; the handler dispatches by
        // the same string.
        let kind = spec.vm_orchestrator.as_str();
        if !matches!(kind, "devcontainer" | "docker" | "podman") {
            return Err(format!(
                "DevcontainerSessionLauncher: expected vm_orchestrator in \
                 [\"devcontainer\", \"docker\", \"podman\"]; got '{kind}'"
            ));
        }

        let payload = Self::build_bootstrap_payload(spec);
        let env_b64 = Self::encode_payload_env_value(&payload);
        let argv = self.build_run_argv(spec, &env_b64);

        info!(
            vm_id = %spec.vm_name,
            runtime = %self.runtime_bin,
            "SC10: launching devcontainer session"
        );
        debug!(
            vm_id = %spec.vm_name,
            argv = ?argv,
            "SC10: docker/podman argv"
        );

        let output = tokio::process::Command::new(&self.runtime_bin)
            .args(&argv)
            .output()
            .await
            .map_err(|e| format!("spawn {}: {e}", self.runtime_bin))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let container_name = container_name_for_spec(spec);
            if let Err(err) = self.remove_container(spec, &container_name).await {
                debug!(
                    vm_id = %spec.vm_name,
                    container = %container_name,
                    error = %err,
                    "SC10: best-effort cleanup after failed devcontainer run did not complete"
                );
            }
            warn!(
                vm_id = %spec.vm_name,
                status = ?output.status,
                stderr = %stderr,
                "SC10: devcontainer run failed"
            );
            return Err(format!(
                "{} run failed for '{}': {} (stderr: {})",
                self.runtime_bin,
                spec.vm_name,
                output.status,
                stderr.trim()
            ));
        }
        self.remember_launched_container(spec).await;
        Ok(())
    }

    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        let container_name = self.take_launched_container(spec).await;
        info!(
            vm_id = %spec.vm_name,
            container = %container_name,
            runtime = %self.runtime_bin,
            "SC10: tearing down devcontainer session"
        );
        self.remove_container(spec, &container_name).await
    }
}

/// SC10 / Durable-Execution-State-and-HA M2 routing launcher: dispatches
/// incoming `launch()` calls to the local-VM, container, or cloud-VM
/// launcher based on [`VmLaunchSpec::vm_orchestrator`]. This lets the
/// daemon install ONE `dyn VmSessionLauncher` on `AppState` while still
/// supporting every substrate from the same `/api/v1/vm-sessions/launch`
/// endpoint.
///
/// Routing table:
///
/// - `"devcontainer"`, `"docker"`, `"podman"` → the container
///   launcher (when present; otherwise an error).
/// - the cloud orchestrator ids
///   (`aws-ec2`/`gcp-compute`/`azure-vm`/`oci-compute`/`hetzner-cloud`/
///   `digitalocean`/`ovh-cloud`/`openstack`/`kube-pod`/`kubevirt`/
///   `nomad-job`) → the M2 [`crate::agent::cloud_vm_session_launcher::CloudVmSessionLauncher`]
///   (when present; otherwise an error).
/// - Anything else (`tart`/`auto`/…) → the local VM launcher (today:
///   Tart on macOS; `UnconfiguredVmSessionLauncher` elsewhere).
pub struct RoutingVmSessionLauncher {
    vm: Arc<dyn VmSessionLauncher>,
    devcontainer: Option<Arc<dyn VmSessionLauncher>>,
    cloud: Option<Arc<dyn VmSessionLauncher>>,
}

impl RoutingVmSessionLauncher {
    /// Construct a router around the local-VM + container launchers.
    /// Equivalent to [`Self::with_cloud`] with no cloud launcher; kept
    /// for callers that don't wire the cloud substrate.
    pub fn new(
        vm: Arc<dyn VmSessionLauncher>,
        devcontainer: Option<Arc<dyn VmSessionLauncher>>,
    ) -> Arc<Self> {
        Self::with_cloud(vm, devcontainer, None)
    }

    /// Construct a router around the local-VM, container, and cloud-VM
    /// launchers. The M2 daemon runtime calls this so cloud orchestrator
    /// ids reach the [`crate::agent::cloud_vm_session_launcher::CloudVmSessionLauncher`].
    pub fn with_cloud(
        vm: Arc<dyn VmSessionLauncher>,
        devcontainer: Option<Arc<dyn VmSessionLauncher>>,
        cloud: Option<Arc<dyn VmSessionLauncher>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            vm,
            devcontainer,
            cloud,
        })
    }
}

impl RoutingVmSessionLauncher {
    /// Resolve which inner launcher a spec routes to, mirroring the
    /// dispatch in [`VmSessionLauncher::launch`]. Shared so the lifecycle
    /// hooks (`on_enrolled` / `teardown`) reach the SAME launcher the
    /// `launch()` call did — the cloud launcher for cloud ids, the
    /// container launcher for containers, the local VM launcher otherwise.
    fn route(&self, spec: &VmLaunchSpec) -> Result<&Arc<dyn VmSessionLauncher>, String> {
        let is_container = matches!(
            spec.vm_orchestrator.as_str(),
            "devcontainer" | "docker" | "podman"
        );
        if is_container {
            return self.devcontainer.as_ref().ok_or_else(|| {
                format!(
                    "SC10: vm_orchestrator='{}' requested but no devcontainer \
                     launcher is configured (Docker/Podman not on PATH?)",
                    spec.vm_orchestrator
                )
            });
        }
        if crate::agent::cloud_vm_session_launcher::is_cloud_orchestrator(&spec.vm_orchestrator) {
            return self.cloud.as_ref().ok_or_else(|| {
                format!(
                    "M2: vm_orchestrator='{}' is a cloud orchestrator but no cloud \
                     launcher is configured on this deployment",
                    spec.vm_orchestrator
                )
            });
        }
        Ok(&self.vm)
    }
}

#[async_trait]
impl VmSessionLauncher for RoutingVmSessionLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        self.route(spec)?.launch(spec).await
    }

    async fn on_enrolled(
        &self,
        spec: &VmLaunchSpec,
        executor_id: Option<&str>,
    ) -> Result<(), String> {
        self.route(spec)?.on_enrolled(spec, executor_id).await
    }

    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        self.route(spec)?.teardown(spec).await
    }
}

/// SC10: container names must match `[a-zA-Z0-9][a-zA-Z0-9_.-]*` for
/// both Docker and Podman. We sanitize the (potentially OCI-shaped)
/// `vm_name` value by replacing every disallowed character with `-`
/// and clamping the length so the final
/// `ah-dc-<sanitized>-<jti-prefix>` fits within the 253-char limit.
fn sanitize_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    // Container names cannot start with `.` or `-`.
    while out.starts_with('-') || out.starts_with('.') {
        out.remove(0);
    }
    // Hard-cap so `ah-dc-<sanitized>-<jti>` fits within the 253-char
    // limit. 64 is plenty of headroom.
    if out.len() > 64 {
        out.truncate(64);
    }
    if out.is_empty() {
        out.push_str("sandbox");
    }
    out
}

fn container_name_for_spec(spec: &VmLaunchSpec) -> String {
    let jti_prefix: String = spec.bootstrap_jti.chars().take(8).collect();
    format!("ah-dc-{}-{}", sanitize_name(&spec.vm_name), jti_prefix)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ah_cloud_bootstrap::SCHEMA_VERSION;
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn sample_spec() -> VmLaunchSpec {
        VmLaunchSpec {
            vm_orchestrator: "devcontainer".to_string(),
            vm_name: "ah-linux-debian-12-test:latest".to_string(),
            bootstrap_jwt: "test-jwt".to_string(),
            bootstrap_jti: "test-jti-12345678".to_string(),
            server_url: "https://127.0.0.1:4111".to_string(),
            fleet_url: Some("https://127.0.0.1:4433".to_string()),
            server_ca_pin_sha256: String::new(),
            tenant_id: "ah-local".to_string(),
            project_id: Some("project-x".to_string()),
        }
    }

    /// SC10: the launcher refuses to launch when handed a non-
    /// devcontainer orchestrator string. Without this check, a stray
    /// `vm_orchestrator = "tart"` would silently dispatch into the
    /// Docker code path.
    #[tokio::test]
    async fn rejects_non_devcontainer_orchestrator() {
        let mut spec = sample_spec();
        spec.vm_orchestrator = "tart".to_string();
        let launcher = DevcontainerSessionLauncher::with_runtime("echo");
        let err = launcher.launch(&spec).await.expect_err("should reject");
        assert!(err.contains("vm_orchestrator"), "got: {err}");
    }

    /// SC10: the BI1 payload built by the devcontainer launcher
    /// carries the same fields the Tart launcher builds, so the
    /// in-container enrollment-daemon's redemption path matches the
    /// in-VM one verbatim.
    #[test]
    fn builds_bi1_payload_with_jwt_and_fleet_url() {
        let spec = sample_spec();
        let payload = DevcontainerSessionLauncher::build_bootstrap_payload(&spec);
        assert_eq!(payload.schema_version, SCHEMA_VERSION);
        assert_eq!(payload.vm_id, spec.vm_name);
        assert_eq!(payload.tenant_id, spec.tenant_id);
        assert_eq!(payload.project_id, "project-x");
        assert_eq!(payload.enrollment.token.as_deref(), Some("test-jwt"));
        assert_eq!(
            payload.enrollment.token_jti.as_deref(),
            Some("test-jti-12345678")
        );
        assert_eq!(
            payload.enrollment.fleet_url.as_deref(),
            Some("https://127.0.0.1:4433")
        );
    }

    /// SC10: the base64 env-value is round-trippable through the
    /// bootstrap-from-carrier decoder shape (standard base64 alphabet,
    /// padding allowed).
    #[test]
    fn encode_payload_env_value_is_standard_base64() {
        let spec = sample_spec();
        let payload = DevcontainerSessionLauncher::build_bootstrap_payload(&spec);
        let encoded = DevcontainerSessionLauncher::encode_payload_env_value(&payload);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&encoded)
            .expect("standard base64 round-trip");
        let parsed: BootstrapPayload =
            serde_json::from_slice(&decoded).expect("parse round-tripped payload");
        assert_eq!(parsed.vm_id, spec.vm_name);
    }

    /// SC10: the docker run argv contains the env var, the image
    /// name, and a `--detach` flag so the container starts in the
    /// background.
    #[test]
    fn build_run_argv_carries_env_and_image() {
        let spec = sample_spec();
        let launcher = DevcontainerSessionLauncher::with_runtime("docker");
        let argv = launcher.build_run_argv(&spec, "BASE64_BLOB");
        assert!(argv.contains(&"run".to_string()));
        assert!(argv.contains(&"--detach".to_string()));
        assert!(argv.contains(&"--name".to_string()));
        assert!(
            argv.iter().any(|a| a == "AH_BOOTSTRAP_PAYLOAD_BASE64=BASE64_BLOB"),
            "missing env arg in {argv:?}"
        );
        // The image is the last argument.
        assert_eq!(argv.last().unwrap(), &spec.vm_name);
    }

    /// SC10: container-name sanitization replaces disallowed chars
    /// and trims leading `.`/`-`. Required because `vm_name` is
    /// typically `repo/image:tag` (slashes + colons are illegal in
    /// container names).
    #[test]
    fn sanitize_name_replaces_slashes_and_colons() {
        assert_eq!(
            sanitize_name("mcr.microsoft.com/devcontainers/base:ubuntu-24.04"),
            "mcr.microsoft.com-devcontainers-base-ubuntu-24.04"
        );
        assert_eq!(sanitize_name("---weird"), "weird");
        assert_eq!(sanitize_name(""), "sandbox");
    }

    /// Regression: the unified REST handler calls `teardown()` after an
    /// enrollment timeout. A devcontainer launch creates an actual
    /// Docker/Podman container whose name is derived from the image and
    /// bootstrap JTI, so teardown must remove that container rather than
    /// trying to remove the image ref carried in `spec.vm_name`.
    #[cfg(unix)]
    #[tokio::test]
    async fn teardown_removes_container_created_for_bootstrap_jti() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-test-devcontainer-teardown-{}.log",
            std::process::id()
        ));
        let _ = fs::remove_file(&log_path);

        let temp = tempfile::tempdir().expect("tempdir");
        let runtime_path = temp.path().join("fake-docker");
        let mut script = fs::File::create(&runtime_path).expect("create fake runtime");
        writeln!(
            script,
            r#"#!/bin/sh
LOG='{}'
printf '%s\n' "$*" >> "$LOG"
case "$1" in
  run)
    printf 'fake-container-id\n'
    exit 0
    ;;
  rm)
    exit 0
    ;;
  *)
    printf 'unexpected command: %s\n' "$*" >&2
    exit 64
    ;;
esac
"#,
            log_path.display()
        )
        .expect("write fake runtime");
        drop(script);
        let mut perms = fs::metadata(&runtime_path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&runtime_path, perms).expect("chmod fake runtime");

        let launcher =
            DevcontainerSessionLauncher::with_runtime(runtime_path.display().to_string());
        let spec = sample_spec();
        let expected_container = container_name_for_spec(&spec);

        launcher.launch(&spec).await.expect("launch");
        launcher.teardown(&spec).await.expect("teardown");

        let log = fs::read_to_string(&log_path).expect("read test log");
        assert!(
            log.contains(&format!("--name {expected_container}")),
            "run command should use deterministic session container name; log:\n{log}"
        );
        assert!(
            log.lines().any(|line| line == format!("rm -f {expected_container}")),
            "teardown must remove the session container by name; log:\n{log}"
        );
        assert!(
            !log.lines().any(|line| line == format!("rm -f {}", spec.vm_name)),
            "teardown must not try to remove the image ref as a container; log:\n{log}"
        );
    }
}
