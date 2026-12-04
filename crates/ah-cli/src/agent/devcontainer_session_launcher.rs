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
//! For each `launch()` call the launcher ensures one fresh container
//! exists for the requested project image:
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
//! 3. Removes any stale container for the same per-launch bootstrap JTI,
//!    then starts the project image (interpreted as an OCI image reference;
//!    the field is reused verbatim to keep the `VmLaunchSpec` shape stable
//!    across substrates) with `--network host` so the in-container
//!    enrollment-daemon can dial the host's fleet QUIC port without per-port
//!    forwarding. The container is started in the background; the handler's
//!    presence-poll loop waits for the enrollment-daemon to dial back over
//!    QUIC.
//!
//! # Image selection
//!
//! `spec.vm_name` is the project image's OCI reference (e.g.
//! `ah-linux-debian-12-agent-harbor:latest`). The env var
//! `AH_DEVCONTAINER_IMAGE_OVERRIDE` overrides it only for legacy unattributed
//! launches. Server-validated starting-point launches keep the selected image
//! so recorded provenance remains truthful.
//!
//! # Failure modes
//!
//! - When neither `docker` nor `podman` is on PATH, `launch()`
//!   returns a clear error so the handler surfaces a
//!   `200 + status="error"` response with the diagnostic verbatim.
//! - When `docker run` fails, the captured stderr is returned to the
//!   handler in the error string.

use std::sync::Arc;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_rest_server::vm_session_launcher::{VmLaunchSpec, VmSessionLauncher};
use async_trait::async_trait;
use base64::Engine as _;
use tracing::{debug, info, warn};

/// Production launcher backed by the host's Docker / Podman runtime.
///
/// The launcher is stateless aside from the chosen runtime binary
/// (`docker` or `podman`). Construction probes `PATH` once; subsequent
/// `launch()` calls reuse the resolved binary.
pub struct DevcontainerSessionLauncher {
    runtime_bin: String,
}

const ENROLLMENT_STATE_DIR: &str = "/var/lib/ah/enrollment-daemon";

impl DevcontainerSessionLauncher {
    /// Probe the host for `docker`, then `podman`. Returns `None` when
    /// neither is on PATH so the daemon can fall back to the
    /// `UnconfiguredVmSessionLauncher`.
    pub fn detect() -> Option<Arc<Self>> {
        if which::which("docker").is_ok() {
            return Some(Arc::new(Self {
                runtime_bin: "docker".to_string(),
            }));
        }
        if which::which("podman").is_ok() {
            return Some(Arc::new(Self {
                runtime_bin: "podman".to_string(),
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
            &spec.org_id,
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
        let image = if spec.starting_point_selection.is_some() {
            spec.vm_name.clone()
        } else {
            std::env::var("AH_DEVCONTAINER_IMAGE_OVERRIDE")
                .ok()
                .filter(|image| !image.trim().is_empty())
                .unwrap_or_else(|| spec.vm_name.clone())
        };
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
        let seccomp = std::env::var("AH_DEVCONTAINER_SECCOMP")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "unconfined".to_string());

        let mut argv: Vec<String> = vec![
            "run".to_string(),
            "--detach".to_string(),
            "--name".to_string(),
            container_name,
            "--network".to_string(),
            network,
        ];

        // Codex's command sandbox uses bubblewrap, which creates a user
        // namespace inside the container. Docker's default seccomp allowlist
        // blocks the namespace syscalls bubblewrap needs; see
        // https://docs.docker.com/engine/security/seccomp/ . Keep the
        // container otherwise unprivileged: no SYS_ADMIN or privileged mode is
        // required. Set AH_DEVCONTAINER_SECCOMP=default to opt back into the
        // runtime default profile when nested sandboxing is not needed.
        if seccomp != "default" {
            argv.push("--security-opt".to_string());
            argv.push(format!("seccomp={seccomp}"));
        }

        // Devcontainer-Design.md § Requirements on a devcontainer definition,
        // item 7: the branch provider every container runs needs no added
        // capability or device. Only a launch that names
        // `agentharborfs-fuse` gets the FUSE device, `SYS_ADMIN` and the
        // AppArmor relaxation the FUSE host needs.
        let requested = requested_snapshot_provider(spec.fs_snapshots.as_deref());
        if requested == Some("agentharborfs-fuse") {
            argv.extend([
                "--device".to_string(),
                "/dev/fuse".to_string(),
                "--cap-add".to_string(),
                "SYS_ADMIN".to_string(),
                "--security-opt".to_string(),
                "apparmor=unconfined".to_string(),
            ]);
        }

        argv.extend([
            "--user".to_string(),
            "root".to_string(),
            // Item 2: the execution-environment marker, restated by the
            // launcher whatever the image sets.
            "--env".to_string(),
            "AH_EXECUTION_ENVIRONMENT=devcontainer".to_string(),
            "--env".to_string(),
            format!("AH_BOOTSTRAP_PAYLOAD_BASE64={env_b64}"),
            "--env".to_string(),
            "HOME=/var/lib/ah/bootstrap".to_string(),
            "--env".to_string(),
            "XDG_DATA_HOME=/var/lib/ah/bootstrap/.local/share".to_string(),
            "--env".to_string(),
            "XDG_STATE_HOME=/var/lib/ah/bootstrap/.local/state".to_string(),
            "--env".to_string(),
            "XDG_CACHE_HOME=/var/lib/ah/bootstrap/.cache".to_string(),
        ]);
        // Item 3: a named provider requests fs-snapshots for every session
        // the container serves; `auto` and `disable` request nothing.
        if let Some(provider) = requested {
            argv.push("--env".to_string());
            argv.push(format!("AH_FS_SNAPSHOTS={provider}"));
        }
        for (key, value) in &spec.runtime_env {
            argv.push("--env".to_string());
            argv.push(format!("{key}={value}"));
        }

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
        argv.extend(enrollment_agent_command());
        argv
    }

    async fn container_is_running(&self, container_name: &str) -> Result<bool, String> {
        let output = tokio::process::Command::new(&self.runtime_bin)
            .args(["inspect", "--format", "{{.State.Running}}", container_name])
            .output()
            .await
            .map_err(|e| format!("spawn {} inspect: {e}", self.runtime_bin))?;
        if !output.status.success() {
            return Ok(false);
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim() == "true")
    }

    async fn remove_stale_container(&self, container_name: &str) {
        let output = tokio::process::Command::new(&self.runtime_bin)
            .args(["rm", "-f", container_name])
            .output()
            .await;
        match output {
            Ok(output) if output.status.success() => {
                debug!(
                    container = %container_name,
                    runtime = %self.runtime_bin,
                    "SC10: removed stale devcontainer before launch"
                );
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                debug!(
                    container = %container_name,
                    runtime = %self.runtime_bin,
                    status = ?output.status,
                    stderr = %stderr.trim(),
                    "SC10: stale devcontainer removal was unnecessary or failed benignly"
                );
            }
            Err(err) => {
                debug!(
                    container = %container_name,
                    runtime = %self.runtime_bin,
                    error = %err,
                    "SC10: failed to spawn stale devcontainer removal"
                );
            }
        }
    }

    async fn remove_container_for_teardown(&self, container_name: &str) -> Result<(), String> {
        let output = tokio::process::Command::new(&self.runtime_bin)
            .args(["rm", "-f", container_name])
            .output()
            .await
            .map_err(|e| format!("spawn {} rm -f: {e}", self.runtime_bin))?;
        if output.status.success() {
            info!(
                container = %container_name,
                runtime = %self.runtime_bin,
                "SC10: removed devcontainer executor during teardown"
            );
            return Ok(());
        }

        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_missing_container_error(&stderr) {
            debug!(
                container = %container_name,
                runtime = %self.runtime_bin,
                stderr = %stderr.trim(),
                "SC10: devcontainer executor was already absent during teardown"
            );
            return Ok(());
        }

        Err(format!(
            "{} rm -f '{}' failed: {} (stderr: {})",
            self.runtime_bin,
            container_name,
            output.status,
            stderr.trim()
        ))
    }
}

/// The provider a launch names, if it names one: `None` for no value, an
/// empty one, `auto` or `disable`, which request nothing
/// (`specs/CLI-FS-Snapshot-Provider-Selection.md` § Inside a devcontainer).
fn requested_snapshot_provider(fs_snapshots: Option<&str>) -> Option<&str> {
    fs_snapshots
        .map(str::trim)
        .filter(|value| !value.is_empty() && !matches!(*value, "auto" | "disable"))
}

fn enrollment_agent_command() -> Vec<String> {
    vec![
        "/bin/sh".to_string(),
        "-lc".to_string(),
        format!(
            "export PATH=\"/usr/local/bin:$PATH\"; \
             exec sudo -n -u ah-enroll -- env \
             HOME=\"{ENROLLMENT_STATE_DIR}\" \
             XDG_DATA_HOME=\"{ENROLLMENT_STATE_DIR}/.local/share\" \
             XDG_STATE_HOME=\"{ENROLLMENT_STATE_DIR}/.local/state\" \
             XDG_CACHE_HOME=\"{ENROLLMENT_STATE_DIR}/.cache\" \
             PATH=\"$PATH\" \
             SSL_CERT_FILE=\"${{SSL_CERT_FILE:-}}\" \
             NIX_SSL_CERT_FILE=\"${{NIX_SSL_CERT_FILE:-}}\" \
             NIX_CONFIG=\"${{NIX_CONFIG:-}}\" \
             AH_NIX_DEVSHELL=\"${{AH_NIX_DEVSHELL:-}}\" \
             AH_AGENT_NIX_DEVELOP=\"${{AH_AGENT_NIX_DEVELOP:-}}\" \
             AGENTHARBORFS_INTERPOSE_SOCKET=\"${{AGENTHARBORFS_INTERPOSE_SOCKET:-}}\" \
             AH_EXECUTION_ENVIRONMENT=\"${{AH_EXECUTION_ENVIRONMENT:-}}\" \
             AH_FS_SNAPSHOTS=\"${{AH_FS_SNAPSHOTS:-}}\" \
             AH_EXTRAS_BUNDLE_BASE64=\"${{AH_EXTRAS_BUNDLE_BASE64:-}}\" \
             ah server enrollment-agent --state-dir {ENROLLMENT_STATE_DIR}"
        ),
    ]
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
        let container_name = container_name_for_spec(spec);

        if self.container_is_running(&container_name).await? {
            warn!(
                vm_id = %spec.vm_name,
                container = %container_name,
                runtime = %self.runtime_bin,
                "SC10: replacing running devcontainer executor to avoid stale bootstrap state"
            );
        }
        self.remove_stale_container(&container_name).await;

        info!(
            vm_id = %spec.vm_name,
            container = %container_name,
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
        Ok(())
    }

    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        let kind = spec.vm_orchestrator.as_str();
        if !matches!(kind, "devcontainer" | "docker" | "podman") {
            return Err(format!(
                "DevcontainerSessionLauncher: expected vm_orchestrator in \
                 [\"devcontainer\", \"docker\", \"podman\"]; got '{kind}'"
            ));
        }

        let container_name = container_name_for_spec(spec);
        self.remove_container_for_teardown(&container_name).await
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
    /// hooks (`reserve_instance_lease` / `on_enrolled` / `teardown`) reach
    /// the SAME launcher the `launch()` call did — the cloud launcher for
    /// cloud ids, the container launcher for containers, the local VM
    /// launcher otherwise.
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

    /// A spec no launcher is configured for reserves nothing: the launch that
    /// follows reports the routing error exactly as it did before leases were
    /// reserved, with the session recorded as failed, rather than the
    /// reservation answering it as a lease-store outage.
    async fn reserve_instance_lease(&self, spec: &VmLaunchSpec) -> Result<Option<String>, String> {
        match self.route(spec) {
            Ok(launcher) => launcher.reserve_instance_lease(spec).await,
            Err(_) => Ok(None),
        }
    }

    async fn max_instance_deadline(&self, spec: &VmLaunchSpec) -> Option<std::time::Duration> {
        self.route(spec).ok()?.max_instance_deadline(spec).await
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
/// and clamping the length so the final per-launch container name fits
/// within the 253-char limit.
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
    // Hard-cap individual components so `ah-dc-<image>-<jti>` stays
    // comfortably within Docker/Podman's 253-char limit.
    if out.len() > 64 {
        out.truncate(64);
    }
    if out.is_empty() {
        out.push_str("sandbox");
    }
    out
}

fn container_name_for_spec(spec: &VmLaunchSpec) -> String {
    container_name_for_launch(&spec.vm_name, &spec.bootstrap_jti)
}

fn container_name_for_launch(vm_name: &str, bootstrap_jti: &str) -> String {
    let mut jti = sanitize_name(bootstrap_jti);
    if jti.len() > 48 {
        jti.truncate(48);
    }
    format!("ah-dc-{}-{jti}", sanitize_name(vm_name))
}

fn is_missing_container_error(stderr: &str) -> bool {
    let normalized = stderr.to_ascii_lowercase();
    normalized.contains("no such container")
        || normalized.contains("no container with name")
        || normalized.contains("no container with id")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ah_cloud_bootstrap::SCHEMA_VERSION;
    use std::io::Write as _;
    // `fs` and `PathBuf` are only consumed from the `#[cfg(unix)]` tests below
    // (fake-runtime script installation, argv capture files); gate the imports
    // to match.
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::path::PathBuf;

    fn sample_spec() -> VmLaunchSpec {
        VmLaunchSpec {
            vm_orchestrator: "devcontainer".to_string(),
            vm_name: "ah-linux-debian-12-test:latest".to_string(),
            allow_kvm: None,
            base_image: None,
            starting_point_selection: None,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            bootstrap_jwt: "test-jwt".to_string(),
            bootstrap_jti: "test-jti-12345678".to_string(),
            server_url: "https://127.0.0.1:4111".to_string(),
            fleet_url: Some("https://127.0.0.1:4433".to_string()),
            server_ca_pin_sha256: String::new(),
            org_id: "ah-local".to_string(),
            project_id: Some("project-x".to_string()),
            runtime_env: std::collections::BTreeMap::new(),
            session_id: None,
            session_deadline_unix: None,
            fs_snapshots: None,
        }
    }

    struct EnvGuard {
        key: &'static str,
        old: Option<String>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let old = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, old }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            if let Some(value) = self.old.as_deref() {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn validated_starting_point_image_ignores_devcontainer_override() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = std::env::temp_dir().join(format!(
            "ah-devcontainer-launcher-validated-image-{}.log",
            uuid::Uuid::new_v4()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create unique test log");
        writeln!(log, "checking validated image override protection")
            .expect("write unique test log");
        let _override = EnvGuard::set(
            "AH_DEVCONTAINER_IMAGE_OVERRIDE",
            "attacker-controlled-override:latest",
        );
        let mut spec = sample_spec();
        spec.starting_point_selection =
            Some(ah_rest_api_contract::StartingPointSelection::image_backed(
                "sp-validated",
                "sp-artifact-sha256-validated",
                None,
            ));

        let launcher = DevcontainerSessionLauncher::with_runtime("docker");
        let argv = launcher.build_run_argv(&spec, "BASE64_BLOB");
        assert!(
            argv.iter().any(|arg| arg == &spec.vm_name),
            "validated OCI image must be launched; log={}; argv={argv:?}",
            log_path.display()
        );
        assert!(
            !argv.iter().any(|arg| arg == "attacker-controlled-override:latest"),
            "deployment override must not falsify provenance; log={}; argv={argv:?}",
            log_path.display()
        );
    }

    /// Whether `argv` holds `flag` immediately followed by `value`.
    fn has_pair(argv: &[String], flag: &str, value: &str) -> bool {
        argv.windows(2).any(|pair| pair[0] == flag && pair[1] == value)
    }

    /// WA3f (Devcontainer-Design.md § Requirements on a devcontainer
    /// definition, items 2, 3 and 7): with nothing requested the container
    /// carries the devcontainer marker and nothing else — no
    /// `AH_FS_SNAPSHOTS`, no `/dev/fuse`, no `SYS_ADMIN`, no AppArmor
    /// relaxation; `auto` and `disable` are not requests.
    #[test]
    #[serial_test::serial(env)]
    fn test_devcontainer_launcher_run_argv_by_requested_provider() {
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::remove_var("AH_DEVCONTAINER_EXTRA_ENV");
        let launcher = DevcontainerSessionLauncher::with_runtime("docker");
        for requested in [None, Some("auto"), Some("disable"), Some("")] {
            let mut spec = sample_spec();
            spec.fs_snapshots = requested.map(str::to_string);
            let argv = launcher.build_run_argv(&spec, "B64");
            assert!(
                has_pair(&argv, "--env", "AH_EXECUTION_ENVIRONMENT=devcontainer"),
                "{requested:?}: {argv:?}"
            );
            assert!(
                !argv.iter().any(|arg| arg.starts_with("AH_FS_SNAPSHOTS=")),
                "{requested:?}: {argv:?}"
            );
            assert!(
                !has_pair(&argv, "--device", "/dev/fuse"),
                "{requested:?}: {argv:?}"
            );
            assert!(
                !has_pair(&argv, "--cap-add", "SYS_ADMIN"),
                "{requested:?}: {argv:?}"
            );
            assert!(
                !has_pair(&argv, "--security-opt", "apparmor=unconfined"),
                "{requested:?}: {argv:?}"
            );
            assert!(
                !argv.iter().any(|arg| arg == "--privileged"),
                "{requested:?}: {argv:?}"
            );
        }

        // A named interpose provider is passed on, with no privilege.
        let mut spec = sample_spec();
        spec.fs_snapshots = Some("agentharborfs-interpose".to_string());
        let argv = launcher.build_run_argv(&spec, "B64");
        assert!(
            has_pair(&argv, "--env", "AH_FS_SNAPSHOTS=agentharborfs-interpose"),
            "{argv:?}"
        );
        assert!(!has_pair(&argv, "--device", "/dev/fuse"), "{argv:?}");
        assert!(!has_pair(&argv, "--cap-add", "SYS_ADMIN"), "{argv:?}");
        assert!(
            !has_pair(&argv, "--security-opt", "apparmor=unconfined"),
            "{argv:?}"
        );

        // Only a named agentharborfs-fuse gets the device, the capability
        // and the AppArmor option, and they precede the image.
        let mut spec = sample_spec();
        spec.fs_snapshots = Some("agentharborfs-fuse".to_string());
        let argv = launcher.build_run_argv(&spec, "B64");
        assert!(
            has_pair(&argv, "--env", "AH_FS_SNAPSHOTS=agentharborfs-fuse"),
            "{argv:?}"
        );
        let image_at = argv.iter().position(|arg| arg == &spec.vm_name).expect("image");
        let head = &argv[..image_at];
        assert!(has_pair(head, "--device", "/dev/fuse"), "{argv:?}");
        assert!(has_pair(head, "--cap-add", "SYS_ADMIN"), "{argv:?}");
        assert!(
            has_pair(head, "--security-opt", "apparmor=unconfined"),
            "{argv:?}"
        );
    }

    /// SC10: the launcher refuses to launch when handed a non-
    /// devcontainer orchestrator string. Without this check, a stray
    /// `vm_orchestrator = "tart"` would silently dispatch into the
    /// Docker code path.
    #[tokio::test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn builds_bi1_payload_with_jwt_and_fleet_url() {
        let spec = sample_spec();
        let payload = DevcontainerSessionLauncher::build_bootstrap_payload(&spec);
        assert_eq!(payload.schema_version, SCHEMA_VERSION);
        assert_eq!(payload.vm_id, spec.vm_name);
        assert_eq!(payload.org_id, spec.org_id);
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn build_run_argv_carries_env_and_image() {
        let mut spec = sample_spec();
        spec.runtime_env.insert("AH_NIX_DEVSHELL".to_string(), "ci".to_string());
        spec.runtime_env
            .insert("AH_AGENT_NIX_DEVELOP".to_string(), "always".to_string());
        let launcher = DevcontainerSessionLauncher::with_runtime("docker");
        let argv = launcher.build_run_argv(&spec, "BASE64_BLOB");
        assert!(argv.contains(&"run".to_string()));
        assert!(argv.contains(&"--detach".to_string()));
        assert!(argv.contains(&"--name".to_string()));
        let name_pos = argv
            .iter()
            .position(|arg| arg == "--name")
            .expect("name flag should be present");
        assert_eq!(
            argv.get(name_pos + 1).map(String::as_str),
            Some("ah-dc-ah-linux-debian-12-test-latest-test-jti-12345678"),
            "devcontainer executor name must include the per-launch bootstrap JTI"
        );
        assert!(
            argv.iter().any(|a| a == "AH_BOOTSTRAP_PAYLOAD_BASE64=BASE64_BLOB"),
            "missing env arg in {argv:?}"
        );
        assert!(
            argv.iter().any(|a| a == "HOME=/var/lib/ah/bootstrap"),
            "carrier bootstrap must not inherit /home/agent while running as root: {argv:?}"
        );
        assert!(
            argv.windows(2).any(|pair| pair == ["--env", "AH_NIX_DEVSHELL=ci"]),
            "runtime env must expose the recipe devshell selector to the enrollment daemon: {argv:?}"
        );
        assert!(
            argv.windows(2).any(|pair| pair == ["--env", "AH_AGENT_NIX_DEVELOP=always"]),
            "runtime env must preserve the recipe nix-develop mode: {argv:?}"
        );
        assert!(
            argv.iter().any(|a| a == "XDG_DATA_HOME=/var/lib/ah/bootstrap/.local/share"),
            "root bootstrap logs/data must stay out of the agent home: {argv:?}"
        );
        assert!(
            argv.windows(2).any(|pair| pair == ["--user", "root"]),
            "session launcher must run the entrypoint as root so carrier bootstrap can chown /var/lib/ah: {argv:?}"
        );
        assert!(
            argv.windows(2).any(|pair| pair == ["--security-opt", "seccomp=unconfined"]),
            "devcontainer launcher must allow nested bubblewrap/user-namespace sandboxing without privileged mode: {argv:?}"
        );
        assert!(
            !argv.iter().any(|arg| arg == "--privileged"),
            "devcontainer launcher should not use broad privileged mode for nested sandboxing: {argv:?}"
        );
        let image_pos = argv
            .iter()
            .position(|arg| arg == &spec.vm_name)
            .expect("image arg should be present");
        assert_eq!(
            &argv[image_pos + 1..image_pos + 3],
            ["/bin/sh", "-lc"],
            "launcher should override the interactive image CMD with the enrollment daemon command"
        );
        assert!(
            argv[image_pos + 3].contains("sudo -n -u ah-enroll"),
            "daemon command should drop privileges after bootstrap: {argv:?}"
        );
        assert!(
            argv[image_pos + 3].contains("HOME=\"/var/lib/ah/enrollment-daemon\""),
            "enrollment daemon must not inherit /home/agent while privileged: {argv:?}"
        );
        assert!(
            argv[image_pos + 3]
                .contains("XDG_DATA_HOME=\"/var/lib/ah/enrollment-daemon/.local/share\""),
            "enrollment daemon logging/data dirs must stay out of the agent home: {argv:?}"
        );
        assert!(
            argv[image_pos + 3]
                .contains("XDG_STATE_HOME=\"/var/lib/ah/enrollment-daemon/.local/state\""),
            "enrollment daemon state dirs must stay out of the agent home: {argv:?}"
        );
        assert!(
            !argv[image_pos + 3].contains("HOME=\"/home/agent\""),
            "privileged enrollment startup must reserve /home/agent for the final agent process: {argv:?}"
        );
        assert!(
            argv[image_pos + 3].contains("AH_NIX_DEVSHELL=\"${AH_NIX_DEVSHELL:-}\""),
            "daemon command should preserve the project devshell selector for in-VM agent launches: {argv:?}"
        );
        assert!(
            argv[image_pos + 3].contains("AH_AGENT_NIX_DEVELOP=\"${AH_AGENT_NIX_DEVELOP:-}\""),
            "daemon command should preserve the nix-develop mode for in-VM agent launches: {argv:?}"
        );
        assert!(
            argv[image_pos + 3].contains("--state-dir /var/lib/ah/enrollment-daemon"),
            "daemon command should use the spec state dir: {argv:?}"
        );
    }

    /// SC10: container-name sanitization replaces disallowed chars
    /// and trims leading `.`/`-`. Required because `vm_name` is
    /// typically `repo/image:tag` (slashes + colons are illegal in
    /// container names).
    #[test]
    #[serial_test::parallel(env)]
    fn sanitize_name_replaces_slashes_and_colons() {
        assert_eq!(
            sanitize_name("mcr.microsoft.com/devcontainers/base:ubuntu-24.04"),
            "mcr.microsoft.com-devcontainers-base-ubuntu-24.04"
        );
        assert_eq!(sanitize_name("---weird"), "weird");
        assert_eq!(sanitize_name(""), "sandbox");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn container_name_includes_bootstrap_jti_to_isolate_concurrent_sessions() {
        let first = container_name_for_launch("debian:12-slim", "jti-session-a");
        let second = container_name_for_launch("debian:12-slim", "jti-session-b");

        assert_ne!(
            first, second,
            "two devcontainer sessions for the same image must not share a cleanup handle"
        );
        assert_eq!(first, "ah-dc-debian-12-slim-jti-session-a");
        assert_eq!(second, "ah-dc-debian-12-slim-jti-session-b");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn build_run_argv_uses_distinct_container_names_for_same_image_sessions() {
        let launcher = DevcontainerSessionLauncher::with_runtime("docker");
        let mut first = sample_spec();
        let mut second = sample_spec();
        first.bootstrap_jti = "jti-session-a".to_string();
        second.bootstrap_jti = "jti-session-b".to_string();

        let first_argv = launcher.build_run_argv(&first, "FIRST");
        let second_argv = launcher.build_run_argv(&second, "SECOND");
        let first_name = first_argv
            .windows(2)
            .find_map(|pair| (pair[0] == "--name").then_some(pair[1].as_str()))
            .expect("first run argv should include a container name");
        let second_name = second_argv
            .windows(2)
            .find_map(|pair| (pair[0] == "--name").then_some(pair[1].as_str()))
            .expect("second run argv should include a container name");

        assert_ne!(
            first_name, second_name,
            "same-image devcontainer sessions must not share a runtime container name"
        );
        assert_eq!(
            first_name,
            "ah-dc-ah-linux-debian-12-test-latest-jti-session-a"
        );
        assert_eq!(
            second_name,
            "ah-dc-ah-linux-debian-12-test-latest-jti-session-b"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    async fn teardown_removes_only_per_launch_container_name() {
        let temp = tempfile::tempdir().expect("tempdir");
        let runtime = temp.path().join("runtime");
        let log = temp.path().join("argv.log");
        ah_test_process_tree::write_executable(
            &runtime,
            format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", log.display()),
        )
        .expect("write fake runtime");

        let launcher = DevcontainerSessionLauncher::with_runtime(runtime.display().to_string());
        launcher
            .teardown(&sample_spec())
            .await
            .expect("teardown should call fake runtime successfully");

        let argv = fs::read_to_string(&log).expect("read fake runtime argv");
        assert_eq!(
            argv.lines().collect::<Vec<_>>(),
            vec![
                "rm",
                "-f",
                "ah-dc-ah-linux-debian-12-test-latest-test-jti-12345678"
            ],
            "teardown must force-remove only the per-launch container used by this session"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    async fn teardown_treats_missing_container_as_idempotent_success() {
        let temp = tempfile::tempdir().expect("tempdir");
        let runtime = temp.path().join("runtime");
        ah_test_process_tree::write_executable(
            &runtime,
            "#!/bin/sh\necho 'Error: No such container: test' >&2\nexit 1\n",
        )
        .expect("write fake runtime");

        let launcher = DevcontainerSessionLauncher::with_runtime(runtime.display().to_string());
        launcher
            .teardown(&sample_spec())
            .await
            .expect("missing container should be a no-op teardown");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    async fn launch_replaces_running_container_before_staging_new_bootstrap_capability() {
        let log_path = {
            let dir = PathBuf::from("target/test-logs/ah-cli-devcontainer-session-launcher");
            fs::create_dir_all(&dir).expect("create test log dir");
            dir.join(format!(
                "launch-replaces-running-container-{}-{}.log",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("system time")
                    .as_nanos()
            ))
        };
        fs::write(
            &log_path,
            "verifies a stale running devcontainer is removed before a new bootstrap JWT is staged\n",
        )
        .expect("write test log");

        let temp = tempfile::tempdir().expect("tempdir");
        let runtime = temp.path().join("runtime");
        let calls = temp.path().join("calls.log");
        ah_test_process_tree::write_executable(
            &runtime,
            format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$@\" >> '{calls}'\n\
                 case \"$1\" in\n\
                   inspect) printf 'true\\n' ;;\n\
                   rm) exit 0 ;;\n\
                   run) exit 0 ;;\n\
                   *) exit 99 ;;\n\
                 esac\n",
                calls = calls.display()
            ),
        )
        .expect("write fake runtime");

        let launcher = DevcontainerSessionLauncher::with_runtime(runtime.display().to_string());
        launcher.launch(&sample_spec()).await.unwrap_or_else(|err| {
            panic!(
                "launch should replace stale container: {err}; log={} ({} bytes)",
                log_path.display(),
                fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
            )
        });

        let recorded = fs::read_to_string(&calls).expect("read runtime call log");
        let commands = recorded.lines().collect::<Vec<_>>();
        let rm_pos = commands
            .windows(3)
            .position(|window| {
                window
                    == [
                        "rm",
                        "-f",
                        "ah-dc-ah-linux-debian-12-test-latest-test-jti-12345678",
                    ]
            })
            .expect("running stale container for the same launch must be removed before launch");
        let run_pos = commands
            .iter()
            .position(|line| *line == "run")
            .expect("fresh container should be launched");
        assert!(
            rm_pos < run_pos,
            "rm -f must happen before docker run so stale enrollment state cannot authorize the new session: {commands:?}; log={} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert!(
            commands.iter().any(|line| line.starts_with("AH_BOOTSTRAP_PAYLOAD_BASE64=")),
            "fresh launch must stage the new bootstrap capability into the replacement container: {commands:?}; log={} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
    }
}
