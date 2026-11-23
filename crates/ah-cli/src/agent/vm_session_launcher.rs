// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR3 host-side production launcher.
//!
//! Implements [`ah_rest_server::vm_session_launcher::VmSessionLauncher`]
//! against the live Tart orchestrator from `ah-vm`. The daemon
//! (`ah server start`) installs one of these at startup so the new
//! `POST /api/v1/vm-sessions/launch` REST endpoint can drive the
//! mint + stage + boot chain end-to-end inside the server process.
//!
//! Steps performed per `launch()`:
//!
//! 1. Build the BI1 [`BootstrapPayload`] using the JWT the handler
//!    already minted against the live token issuer.
//! 2. Hand the payload to
//!    [`TartOrchestrator::stage_bootstrap_share`] to materialize the
//!    virtio-fs share.
//! 3. Call [`TartOrchestrator::create_vm_with_bootstrap`] (which both
//!    stages and creates the VM) and then [`TartOrchestrator::start_vm`]
//!    to boot it.
//!
//! The handler then polls
//! [`ExecutorPresenceRegistry::snapshot`] (the daemon's live registry)
//! until the in-VM daemon registers; nothing on the launcher side
//! needs to wait.
//!
//! Backends other than `tart` are not wired at LR3 — the launcher
//! surfaces a clear "not implemented" error in that case so the
//! `vm-sessions/launch` handler returns `200 + status="error"` with
//! a useful detail line.
//!
//! # Image selection
//!
//! The launcher needs a base image to pass to [`VmCreateOptions::image`].
//! Legacy launches may use the `AH_VM_BASE_IMAGE` deployment override.
//! Server-validated starting-point launches always use their attributed
//! `base_image`, because silently replacing it would falsify session
//! provenance.

use std::collections::{BTreeMap, HashMap, hash_map::DefaultHasher, hash_map::Entry};
use std::ffi::OsString;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
    GUEST_BOOTSTRAP_JSON_PATH, render_cloud_init_yaml,
};
use ah_rest_server::vm_session_launcher::{VmLaunchSpec, VmSessionLauncher};
use ah_vm::VmCreateOptions;
use ah_vm::backends::tart::TartOrchestrator;
use ah_vm::orchestrator::VmOrchestrator;
use async_trait::async_trait;

const DEFAULT_VM_SESSION_CPUS: u32 = 4;
const DEFAULT_VM_SESSION_MEMORY_MB: u32 = 8192;
const DEFAULT_VM_SESSION_DISK_GB: u32 = 160;
const ENROLLMENT_RUNTIME_ENV_DROPIN_PATH: &str =
    "/run/systemd/system/ah-enrollment-daemon.service.d/10-agent-harbor-runtime-env.conf";

/// Production launcher backed by a long-lived [`TartOrchestrator`].
///
/// Held inside an [`Arc`] on [`ah_rest_server::state::AppState`]; the
/// daemon constructs one at startup and shares it across all
/// concurrent `vm-sessions/launch` requests.
pub struct TartVmSessionLauncher {
    orchestrator: Arc<TartOrchestrator>,
    active_vms: Mutex<HashMap<String, ActiveVm>>,
    cleanup_watchdog: VmSessionCleanupWatchdog,
}

impl TartVmSessionLauncher {
    /// Build a launcher around the supplied [`TartOrchestrator`]. The
    /// daemon passes the same handle to its other VM-management code
    /// paths so the bootstrap share's tempdir survives across the
    /// VM's lifetime.
    pub fn new(orchestrator: Arc<TartOrchestrator>) -> Arc<Self> {
        Arc::new(Self {
            orchestrator,
            active_vms: Mutex::new(HashMap::new()),
            cleanup_watchdog: VmSessionCleanupWatchdog::production(),
        })
    }
}

#[async_trait]
impl VmSessionLauncher for TartVmSessionLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        // SC13: in addition to tart/auto, accept the eight cloud
        // orchestrator ids. The actual launch dispatch for cloud
        // orchestrators happens through `create_vm_orchestrator` in
        // `agent::start::Args`; this launcher just builds the BI1
        // payload + carrier and hands off.
        const ALLOWED: &[&str] = &[
            "tart",
            "auto",
            "aws-ec2",
            "gcp-compute",
            "azure-vm",
            "oci-compute",
            "hetzner-cloud",
            "digitalocean",
            "ovh-cloud",
            "openstack",
            // SC14
            "kube-pod",
            "kubevirt",
            "nomad-job",
        ];
        if !ALLOWED.contains(&spec.vm_orchestrator.as_str()) {
            return Err(format!(
                "production launcher supports {ALLOWED:?}; got '{}' \
                 (other backends land in a follow-up milestone)",
                spec.vm_orchestrator
            ));
        }

        let payload =
            build_bootstrap_payload(spec, "admin", "break-glass (LR3 production launcher)");

        // (2) + (3) Create the VM with the bootstrap share attached,
        //     then start it. New callers send `base_image` so
        //     `spec.vm_name` remains the executor identity. Legacy
        //     callers that lack `base_image` keep the old behavior of
        //     using `spec.vm_name` as both image and identity.
        let image = image_for_vm_launch(spec)?;
        let jti_prefix: String = spec.bootstrap_jti.chars().take(8).collect();
        let session_name = if spec.base_image.is_some() {
            spec.vm_name.clone()
        } else {
            format!("{}-s-{}", spec.vm_name, jti_prefix)
        };
        let opts = VmCreateOptions {
            name: Some(session_name.as_str()),
            image: image.as_str(),
            cpus: Some(vm_session_resource_u32(
                spec.cpus,
                "AH_VM_SESSION_CPUS",
                DEFAULT_VM_SESSION_CPUS,
            )),
            memory_mb: Some(vm_session_resource_u32(
                spec.memory_mb,
                "AH_VM_SESSION_MEMORY_MB",
                DEFAULT_VM_SESSION_MEMORY_MB,
            )),
            disk_gb: Some(vm_session_resource_u32(
                spec.disk_gb,
                "AH_VM_SESSION_DISK_GB",
                DEFAULT_VM_SESSION_DISK_GB,
            )),
            mounts: Vec::new(),
            ssh_user: None,
            cloud_init: None,
        };
        let vm_id = self.orchestrator.create_vm_with_bootstrap(&opts, &payload).map_err(|e| {
            format!(
                "create_vm_with_bootstrap for session '{}': {e}",
                session_name
            )
        })?;
        if let Err(err) = self.orchestrator.start_vm(&vm_id) {
            let _ = self.orchestrator.delete_vm(&vm_id, true);
            return Err(format!("start_vm for session '{}': {err}", session_name));
        }
        let cleanup_cancel_file = match self.cleanup_watchdog.register(&vm_id, "tart") {
            Ok(path) => path,
            Err(err) => {
                let _ = self.orchestrator.delete_vm(&vm_id, true);
                return Err(err);
            }
        };
        let active_vm = ActiveVm {
            vm_id,
            cleanup_cancel_file,
        };
        if let Err(err) = remember_active_vm(&self.active_vms, spec, active_vm.clone()) {
            let _ = self.orchestrator.delete_vm(&active_vm.vm_id, true);
            signal_vm_cleanup_watchdog_cancel(&active_vm.cleanup_cancel_file);
            return Err(err);
        }
        Ok(())
    }

    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        let Some(active_vm) = take_active_vm(&self.active_vms, spec)? else {
            return Ok(());
        };
        self.orchestrator
            .delete_vm(&active_vm.vm_id, true)
            .map_err(|e| format!("delete Tart VM '{}' after session: {e}", active_vm.vm_id))?;
        signal_vm_cleanup_watchdog_cancel(&active_vm.cleanup_cancel_file);
        Ok(())
    }
}

/// Production launcher for VM backends that accept cloud-init user-data.
///
/// QEMU/KVM uses this path on Linux. The launcher writes the Agent Harbor
/// bootstrap payload as cloud-init YAML, asks the backend to attach it through
/// its normal NoCloud mechanism, starts the VM, then tracks the backend VM id
/// so [`VmSessionLauncher::teardown`] can delete it after the REST handler
/// reaches a terminal session state.
pub struct CloudInitVmSessionLauncher {
    orchestrator: Arc<dyn VmOrchestrator>,
    active_vms: Mutex<HashMap<String, ActiveVm>>,
    diagnostics_root: Option<PathBuf>,
    cleanup_watchdog: VmSessionCleanupWatchdog,
}

impl CloudInitVmSessionLauncher {
    pub fn new(orchestrator: Arc<dyn VmOrchestrator>) -> Arc<Self> {
        Arc::new(Self {
            orchestrator,
            active_vms: Mutex::new(HashMap::new()),
            diagnostics_root: default_vm_diagnostics_root(),
            cleanup_watchdog: VmSessionCleanupWatchdog::production(),
        })
    }

    #[cfg(test)]
    fn new_with_diagnostics_root(
        orchestrator: Arc<dyn VmOrchestrator>,
        diagnostics_root: PathBuf,
    ) -> Arc<Self> {
        Self::new_with_test_runtime(
            orchestrator,
            Some(diagnostics_root),
            VmSessionCleanupWatchdog::noop_for_tests(),
        )
    }

    #[cfg(test)]
    fn new_with_test_runtime(
        orchestrator: Arc<dyn VmOrchestrator>,
        diagnostics_root: Option<PathBuf>,
        cleanup_watchdog: VmSessionCleanupWatchdog,
    ) -> Arc<Self> {
        Arc::new(Self {
            orchestrator,
            active_vms: Mutex::new(HashMap::new()),
            diagnostics_root,
            cleanup_watchdog,
        })
    }
}

#[async_trait]
impl VmSessionLauncher for CloudInitVmSessionLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        // `gosti` is accepted alongside `qemu`/`auto`: this launcher is
        // orchestrator-agnostic in mechanism (it stages cloud-init and drives a
        // `VmOrchestrator`), and gosti forwards the same cloud-init/ssh-user
        // inputs. When the daemon is opted onto gosti
        // (`AH_SANDBOX_VM_ORCHESTRATOR=gosti`) the underlying orchestrator is a
        // `GostiOrchestrator`; requests still arriving as `qemu`/`auto` remain
        // serviced by whichever orchestrator this launcher wraps.
        if !matches!(spec.vm_orchestrator.as_str(), "qemu" | "auto" | "gosti") {
            return Err(format!(
                "cloud-init VM launcher supports [\"qemu\", \"auto\", \"gosti\"]; got '{}'",
                spec.vm_orchestrator
            ));
        }
        if spec.allow_kvm == Some(false) {
            return Err(
                "cloud-init QEMU sessions require KVM acceleration, but launch policy set \
                 allow_kvm=false; rerun with --allow-kvm true or choose a non-KVM backend"
                    .to_string(),
            );
        }

        let payload =
            build_bootstrap_payload(spec, "agent", "break-glass (LR3 cloud-init VM launcher)");
        let user_data = render_cloud_init_yaml_for_vm_session(&payload, &spec.runtime_env)
            .map_err(|e| format!("render cloud-init bootstrap for '{}': {e}", spec.vm_name))?;
        let temp = tempfile::tempdir().map_err(|e| {
            format!(
                "create temporary cloud-init dir for '{}': {e}",
                spec.vm_name
            )
        })?;
        let user_data_path = temp.path().join("user-data");
        fs::write(&user_data_path, user_data)
            .map_err(|e| format!("write cloud-init user-data for '{}': {e}", spec.vm_name))?;

        let image = image_for_vm_launch(spec)?;
        let opts = VmCreateOptions {
            name: Some(spec.vm_name.as_str()),
            image: image.as_str(),
            cpus: Some(vm_session_resource_u32(
                spec.cpus,
                "AH_VM_SESSION_CPUS",
                DEFAULT_VM_SESSION_CPUS,
            )),
            memory_mb: Some(vm_session_resource_u32(
                spec.memory_mb,
                "AH_VM_SESSION_MEMORY_MB",
                DEFAULT_VM_SESSION_MEMORY_MB,
            )),
            disk_gb: Some(vm_session_resource_u32(
                spec.disk_gb,
                "AH_VM_SESSION_DISK_GB",
                DEFAULT_VM_SESSION_DISK_GB,
            )),
            mounts: Vec::new(),
            ssh_user: Some("agent"),
            cloud_init: Some(user_data_path.as_path()),
        };
        let vm_id = self
            .orchestrator
            .create_vm(&opts)
            .map_err(|e| format!("create VM '{}' from image '{}': {e}", spec.vm_name, image))?;
        if let Err(err) = self.orchestrator.start_vm(&vm_id) {
            let diagnostics = self
                .diagnostics_root
                .as_deref()
                .and_then(|root| collect_vm_launch_diagnostics(&*self.orchestrator, &vm_id, root));
            let _ = self.orchestrator.delete_vm(&vm_id, true);
            let mut detail = format!("start VM '{}' for '{}': {err}", vm_id, spec.vm_name);
            if let Some(diagnostics) = diagnostics {
                detail.push_str(&format!(
                    "; diagnostics preserved at {}",
                    diagnostics.display()
                ));
            }
            return Err(detail);
        }
        // The cleanup watchdog is a separate `ah vm --orchestrator <id>`
        // failsafe reaper that force-deletes the VM if the daemon dies
        // mid-session. It MUST name the orchestrator that actually created the
        // VM — the wrapped instance's real `id()` — not the request token.
        //
        // This is load-bearing for leak-proof cleanup under the gosti opt-in:
        // when the daemon is opted onto gosti
        // (`AH_SANDBOX_VM_ORCHESTRATOR=gosti`), requests still arrive as
        // `qemu`/`auto`, but the VM is created by gosti. Arming the reaper from
        // the request token would spawn `ah vm --orchestrator qemu
        // cleanup-watchdog` against a gosti-created VM, which cannot delete it
        // and would LEAK the VM on daemon death. Deriving from
        // `self.orchestrator.id()` arms `gosti` for a gosti-backed launcher and
        // `qemu` for a QEMU-backed one, so the reaper always targets the real
        // backend. (For the default QEMU path the id is `"qemu"`, unchanged.)
        let orchestrator_arg = self.orchestrator.id();
        let cleanup_cancel_file = match self.cleanup_watchdog.register(&vm_id, orchestrator_arg) {
            Ok(path) => path,
            Err(err) => {
                let _ = self.orchestrator.delete_vm(&vm_id, true);
                return Err(err);
            }
        };
        let active_vm = ActiveVm {
            vm_id,
            cleanup_cancel_file,
        };
        if let Err(err) = remember_active_vm(&self.active_vms, spec, active_vm.clone()) {
            let _ = self.orchestrator.delete_vm(&active_vm.vm_id, true);
            signal_vm_cleanup_watchdog_cancel(&active_vm.cleanup_cancel_file);
            return Err(err);
        }
        Ok(())
    }

    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        let Some(active_vm) = take_active_vm(&self.active_vms, spec)? else {
            return Ok(());
        };
        self.orchestrator
            .delete_vm(&active_vm.vm_id, true)
            .map_err(|e| format!("delete VM '{}' after session: {e}", active_vm.vm_id))?;
        signal_vm_cleanup_watchdog_cancel(&active_vm.cleanup_cancel_file);
        Ok(())
    }
}

fn build_bootstrap_payload(spec: &VmLaunchSpec, ssh_user: &str, purpose: &str) -> BootstrapPayload {
    let creator = CreatorCredential {
        ssh_authorized_key: String::new(),
        ssh_from_cidrs: vec![],
        ssh_user: ssh_user.to_string(),
        purpose: purpose.to_string(),
    };
    let enrollment = EnrollmentDetails {
        server_url: spec.server_url.clone(),
        // SC3: when the caller passes a separate `fleet_url`, the in-VM
        // enrollment daemon dials that endpoint for the QUIC channel.
        fleet_url: spec.fleet_url.clone(),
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

fn render_cloud_init_yaml_for_vm_session(
    payload: &BootstrapPayload,
    runtime_env: &BTreeMap<String, String>,
) -> Result<String, String> {
    if runtime_env.is_empty() {
        return render_cloud_init_yaml(payload).map_err(|error| error.to_string());
    }

    let bootstrap_json = serde_json::to_string(payload).map_err(|error| error.to_string())?;
    let dropin = systemd_runtime_env_dropin(runtime_env)?;
    let mut write_files = vec![cloud_init_write_file(
        GUEST_BOOTSTRAP_JSON_PATH,
        "0600",
        "root:root",
        &bootstrap_json,
    )];
    write_files.push(cloud_init_write_file(
        ENROLLMENT_RUNTIME_ENV_DROPIN_PATH,
        "0644",
        "root:root",
        &dropin,
    ));

    let mut root = serde_yaml::Mapping::new();
    root.insert(
        serde_yaml::Value::String("write_files".to_string()),
        serde_yaml::Value::Sequence(write_files),
    );
    root.insert(
        serde_yaml::Value::String("runcmd".to_string()),
        serde_yaml::Value::Sequence(vec![
            serde_yaml::Value::Sequence(vec![
                serde_yaml::Value::String("systemctl".to_string()),
                serde_yaml::Value::String("daemon-reload".to_string()),
            ]),
            serde_yaml::Value::Sequence(vec![
                serde_yaml::Value::String("systemctl".to_string()),
                serde_yaml::Value::String("try-restart".to_string()),
                serde_yaml::Value::String("--no-block".to_string()),
                serde_yaml::Value::String("ah-enrollment-daemon.service".to_string()),
            ]),
        ]),
    );
    let yaml = serde_yaml::to_string(&serde_yaml::Value::Mapping(root))
        .map_err(|error| error.to_string())?;
    Ok(format!("#cloud-config\n{yaml}"))
}

fn cloud_init_write_file(
    path: &str,
    permissions: &str,
    owner: &str,
    content: &str,
) -> serde_yaml::Value {
    let mut file = serde_yaml::Mapping::new();
    file.insert(
        serde_yaml::Value::String("path".to_string()),
        serde_yaml::Value::String(path.to_string()),
    );
    file.insert(
        serde_yaml::Value::String("permissions".to_string()),
        serde_yaml::Value::String(permissions.to_string()),
    );
    file.insert(
        serde_yaml::Value::String("owner".to_string()),
        serde_yaml::Value::String(owner.to_string()),
    );
    file.insert(
        serde_yaml::Value::String("content".to_string()),
        serde_yaml::Value::String(content.to_string()),
    );
    serde_yaml::Value::Mapping(file)
}

fn systemd_runtime_env_dropin(runtime_env: &BTreeMap<String, String>) -> Result<String, String> {
    let mut dropin = String::from("[Service]\n");
    for (key, value) in runtime_env {
        validate_runtime_env_key(key)?;
        if value.contains(['\0', '\n', '\r']) {
            return Err(format!(
                "runtime env value for {key} must not contain NUL or newlines"
            ));
        }
        dropin.push_str("Environment=\"");
        dropin.push_str(key);
        dropin.push('=');
        dropin.push_str(&systemd_environment_value_escape(value));
        dropin.push_str("\"\n");
    }
    Ok(dropin)
}

fn validate_runtime_env_key(key: &str) -> Result<(), String> {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return Err("runtime env key must not be empty".to_string());
    };
    if !(first == '_' || first.is_ascii_alphabetic()) {
        return Err(format!(
            "runtime env key '{key}' is not a valid env identifier"
        ));
    }
    if chars.any(|ch| !(ch == '_' || ch.is_ascii_alphanumeric())) {
        return Err(format!(
            "runtime env key '{key}' is not a valid env identifier"
        ));
    }
    Ok(())
}

fn systemd_environment_value_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%")
}

fn active_vm_key(spec: &VmLaunchSpec) -> String {
    format!("{}:{}", spec.vm_name, spec.bootstrap_jti)
}

#[derive(Debug, Clone)]
struct ActiveVm {
    vm_id: String,
    cleanup_cancel_file: PathBuf,
}

fn remember_active_vm(
    active_vms: &Mutex<HashMap<String, ActiveVm>>,
    spec: &VmLaunchSpec,
    active_vm: ActiveVm,
) -> Result<(), String> {
    let key = active_vm_key(spec);
    let mut guard = active_vms.lock().map_err(|_| "active VM map lock poisoned".to_string())?;
    match guard.entry(key) {
        Entry::Vacant(slot) => {
            slot.insert(active_vm);
            Ok(())
        }
        Entry::Occupied(_) => Err(format!(
            "VM session '{}' with the same bootstrap credential is already active",
            spec.vm_name
        )),
    }
}

fn take_active_vm(
    active_vms: &Mutex<HashMap<String, ActiveVm>>,
    spec: &VmLaunchSpec,
) -> Result<Option<ActiveVm>, String> {
    Ok(active_vms
        .lock()
        .map_err(|_| "active VM map lock poisoned".to_string())?
        .remove(&active_vm_key(spec)))
}

type SpawnVmCleanupWatchdog = dyn Fn(Vec<OsString>) -> Result<u32, String> + Send + Sync;

#[derive(Clone)]
struct VmSessionCleanupWatchdog {
    root: PathBuf,
    parent_pid: u32,
    spawn: Arc<SpawnVmCleanupWatchdog>,
}

impl VmSessionCleanupWatchdog {
    fn production() -> Self {
        Self {
            root: default_vm_cleanup_watchdog_root(),
            parent_pid: std::process::id(),
            spawn: Arc::new(spawn_vm_cleanup_watchdog_command),
        }
    }

    fn register(&self, vm_id: &str, orchestrator_id: &str) -> Result<PathBuf, String> {
        let cancel_file =
            vm_session_cleanup_watchdog_cancel_file(&self.root, vm_id, self.parent_pid);
        if let Some(parent) = cancel_file.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "create VM cleanup watchdog directory '{}': {e}",
                    parent.display()
                )
            })?;
        }
        if cancel_file.exists() {
            fs::remove_file(&cancel_file).map_err(|e| {
                format!(
                    "remove stale VM cleanup watchdog sentinel '{}': {e}",
                    cancel_file.display()
                )
            })?;
        }

        let args =
            vm_session_cleanup_watchdog_args(vm_id, orchestrator_id, self.parent_pid, &cancel_file);
        let watchdog_pid = (self.spawn)(args).map_err(|e| {
            format!("spawn cleanup watchdog for temporary VM '{vm_id}' ({orchestrator_id}): {e}")
        })?;
        tracing::info!(
            vm_id,
            orchestrator_id,
            parent_pid = self.parent_pid,
            watchdog_pid,
            cancel_file = %cancel_file.display(),
            "spawned daemon-backed VM cleanup watchdog"
        );
        Ok(cancel_file)
    }

    #[cfg(test)]
    fn noop_for_tests() -> Self {
        Self {
            root: std::env::temp_dir().join(format!(
                "ah-vm-cleanup-watchdog-test-{}",
                std::process::id()
            )),
            parent_pid: 1,
            spawn: Arc::new(|_| Ok(0)),
        }
    }

    /// The production spawn, with `executable` standing in for the current
    /// `ah` binary (which, in a unit test, is the test binary itself).
    ///
    /// Gated like its one caller,
    /// `the_cleanup_watchdog_outlives_the_launch_and_is_reaped_after_teardown`,
    /// which is `#[cfg(target_os = "linux")]`. Under plain `#[cfg(test)]` this
    /// compiles on macOS with nothing calling it, and the `-D warnings` the
    /// clippy hook passes turns that dead_code warning into an error -- so no
    /// commit could be made from a macOS worktree at all. CI never saw it
    /// because `lint` runs on Linux, where the caller exists.
    #[cfg(all(test, target_os = "linux"))]
    fn spawning_for_tests(root: PathBuf, parent_pid: u32, executable: PathBuf) -> Self {
        Self {
            root,
            parent_pid,
            spawn: Arc::new(move |args| {
                spawn_vm_cleanup_watchdog_process(&executable, &args).map_err(|e| e.to_string())
            }),
        }
    }

    #[cfg(test)]
    fn recording_for_tests(
        root: PathBuf,
        parent_pid: u32,
        calls: Arc<Mutex<Vec<Vec<OsString>>>>,
    ) -> Self {
        Self {
            root,
            parent_pid,
            spawn: Arc::new(move |args| {
                calls.lock().expect("watchdog calls").push(args);
                Ok(2468)
            }),
        }
    }
}

fn spawn_vm_cleanup_watchdog_command(args: Vec<OsString>) -> Result<u32, String> {
    let executable = std::env::current_exe()
        .map_err(|e| format!("resolve current ah executable for cleanup watchdog: {e}"))?;
    spawn_vm_cleanup_watchdog_process(&executable, &args)
        .map_err(|e| format!("execute hidden `ah vm cleanup-watchdog`: {e}"))
}

/// Start the hidden `ah vm cleanup-watchdog` (`executable` with `args`) and
/// return its pid. Shared by the daemon's VM session launchers and
/// `ah agent start`'s temporary VM.
///
/// The watchdog outlives this call on purpose and is never waited for here.
/// Its handle is dropped as a [`ReapOnDrop`](ah_proc_contain::ReapOnDrop), so
/// once teardown's cancel file (or the parent's exit) ends it, it is reaped
/// rather than left a zombie of the daemon for every VM session
/// (`specs/Auto-Daemonization.md` § "Reaping what a long-lived process
/// spawns"). From then on the reaper owns the pid: the cancel file is the only
/// way teardown reaches the watchdog.
pub(crate) fn spawn_vm_cleanup_watchdog_process(
    executable: &Path,
    args: &[OsString],
) -> std::io::Result<u32> {
    let mut command = Command::new(executable);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ah_proc_contain::ReapOnDrop::spawn(&mut command).map(|child| child.id())
}

fn signal_vm_cleanup_watchdog_cancel(cancel_file: &Path) {
    if let Some(parent) = cancel_file.parent() {
        if let Err(err) = fs::create_dir_all(parent) {
            tracing::warn!(
                cancel_file = %cancel_file.display(),
                error = %err,
                "failed to create VM cleanup watchdog cancel directory"
            );
            return;
        }
    }
    if let Err(err) = fs::write(cancel_file, b"normal teardown completed\n") {
        tracing::warn!(
            cancel_file = %cancel_file.display(),
            error = %err,
            "failed to signal VM cleanup watchdog cancellation"
        );
    }
}

fn vm_session_cleanup_watchdog_args(
    vm_id: &str,
    orchestrator_id: &str,
    parent_pid: u32,
    cancel_file: &Path,
) -> Vec<OsString> {
    vec![
        OsString::from("vm"),
        OsString::from("--orchestrator"),
        OsString::from(orchestrator_id),
        OsString::from("cleanup-watchdog"),
        OsString::from(vm_id),
        OsString::from("--parent-pid"),
        OsString::from(parent_pid.to_string()),
        OsString::from("--cancel-file"),
        cancel_file.as_os_str().to_os_string(),
    ]
}

fn vm_session_cleanup_watchdog_cancel_file(root: &Path, vm_id: &str, parent_pid: u32) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    vm_id.hash(&mut hasher);
    parent_pid.hash(&mut hasher);
    let hash = hasher.finish();
    let stem = sanitized_watchdog_file_stem(vm_id);
    root.join(format!("{parent_pid}-{stem}-{hash:016x}.cancel"))
}

fn sanitized_watchdog_file_stem(value: &str) -> String {
    let stem: String = value
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '_' | '-' => ch,
            _ => '-',
        })
        .take(72)
        .collect();
    if stem.is_empty() {
        "vm".to_string()
    } else {
        stem
    }
}

fn default_vm_cleanup_watchdog_root() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("agent-harbor")
        .join("vm-cleanup-watchdogs")
}

fn default_vm_diagnostics_root() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AH_VM_DIAGNOSTICS_DIR").filter(|value| !value.is_empty())
    {
        return Some(PathBuf::from(path));
    }
    if let Some(path) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(path).join("agent-harbor").join("vm-diagnostics"));
    }
    std::env::var_os("HOME").filter(|value| !value.is_empty()).map(|home| {
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("agent-harbor")
            .join("vm-diagnostics")
    })
}

fn image_for_vm_launch(spec: &VmLaunchSpec) -> Result<String, String> {
    if spec.starting_point_selection.is_some() {
        return spec
            .base_image
            .as_deref()
            .map(str::trim)
            .filter(|image| !image.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                "server-validated starting-point VM launch is missing its base image".to_string()
            });
    }
    Ok(std::env::var("AH_VM_BASE_IMAGE")
        .ok()
        .filter(|image| !image.trim().is_empty())
        .or_else(|| spec.base_image.clone())
        .unwrap_or_else(|| spec.vm_name.clone()))
}

fn vm_session_resource_u32(requested: Option<u32>, env_name: &str, default: u32) -> u32 {
    if let Some(requested) = requested.filter(|value| *value > 0) {
        return requested;
    }
    std::env::var(env_name)
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn collect_vm_launch_diagnostics(
    orchestrator: &dyn VmOrchestrator,
    vm_id: &str,
    root: &Path,
) -> Option<PathBuf> {
    match orchestrator.collect_diagnostics(&vm_id.to_string(), root) {
        Ok(path) => path,
        Err(err) => {
            tracing::warn!(
                vm_id = %vm_id,
                error = %err,
                diagnostics_root = %root.display(),
                "failed to collect VM launch diagnostics"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_vm::mock::MockVmOrchestrator;
    use std::ffi::OsStr;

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
            if let Some(value) = &self.old {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    fn sample_spec() -> VmLaunchSpec {
        VmLaunchSpec {
            vm_orchestrator: "qemu".to_string(),
            vm_name: "ah-agent-test".to_string(),
            allow_kvm: None,
            base_image: Some("ah-linux-nixos-24.11-agent-harbor:startingpoint-test".to_string()),
            starting_point_selection: None,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            bootstrap_jwt: "test-jwt".to_string(),
            bootstrap_jti: "test-jti-12345678".to_string(),
            server_url: "http://127.0.0.1:41029".to_string(),
            fleet_url: Some("https://127.0.0.1:34160".to_string()),
            server_ca_pin_sha256: String::new(),
            org_id: "00000000-0000-0000-0000-000000000000".to_string(),
            project_id: Some("ah-local-default".to_string()),
            runtime_env: BTreeMap::new(),
            session_id: None,
            session_deadline_unix: None,
            fs_snapshots: None,
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn validated_starting_point_image_cannot_be_replaced_by_environment_override() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = std::env::temp_dir().join(format!(
            "ah-vm-launcher-validated-image-{}.log",
            uuid::Uuid::new_v4()
        ));
        fs::write(&log_path, "checking validated image override protection\n")
            .expect("create unique test log");
        let _override = EnvGuard::set("AH_VM_BASE_IMAGE", "attacker-controlled-override");
        let mut spec = sample_spec();
        spec.starting_point_selection =
            Some(ah_rest_api_contract::StartingPointSelection::image_backed(
                "sp-validated",
                "sp-artifact-sha256-validated",
                None,
            ));

        let selected = image_for_vm_launch(&spec)
            .unwrap_or_else(|error| panic!("{error}; log={}", log_path.display()));
        assert_eq!(
            selected,
            spec.base_image.as_deref().expect("sample base image"),
            "validated provenance must bind the actual VM image; log={}",
            log_path.display()
        );
        assert_ne!(
            selected,
            "attacker-controlled-override",
            "deployment overrides must not falsify provenance; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn cloud_init_launcher_uses_base_image_identity_and_teardown() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _cpus = EnvGuard::set("AH_VM_SESSION_CPUS", "4");
        let _memory = EnvGuard::set("AH_VM_SESSION_MEMORY_MB", "8192");
        let _disk = EnvGuard::set("AH_VM_SESSION_DISK_GB", "160");
        let image = "ah-linux-nixos-24.11-agent-harbor:startingpoint-test";
        let mock = Arc::new(MockVmOrchestrator::new().with_image(image));
        let orchestrator: Arc<dyn VmOrchestrator> = mock.clone();
        let watchdog_root = tempfile::tempdir().expect("watchdog root");
        let watchdog_calls = Arc::new(Mutex::new(Vec::new()));
        let cleanup_watchdog = VmSessionCleanupWatchdog::recording_for_tests(
            watchdog_root.path().to_path_buf(),
            4242,
            watchdog_calls.clone(),
        );
        let launcher =
            CloudInitVmSessionLauncher::new_with_test_runtime(orchestrator, None, cleanup_watchdog);
        let spec = sample_spec();

        launcher.launch(&spec).await.expect("launch through mock");

        let create_calls = mock.calls_for("create_vm");
        assert_eq!(create_calls.len(), 1, "one VM should be created");
        assert!(
            mock.calls_for("create_vm_with_bootstrap_carrier_policy").is_empty(),
            "production task sessions must use strict create_vm with a supplied carrier, never the local image-build exception"
        );
        let create_args = &create_calls[0].args;
        assert!(
            create_args.iter().any(|arg| arg == &format!("image={image}")),
            "create_vm must use the Layer-4 base image, got {create_args:?}"
        );
        assert!(
            create_args.iter().any(|arg| arg == "name=ah-agent-test"),
            "create_vm must preserve the executor identity as VM name, got {create_args:?}"
        );
        assert!(
            create_args.iter().any(|arg| arg == "ssh_user=agent"),
            "cloud-init VM sessions should use the Linux project image user, got {create_args:?}"
        );
        assert!(
            create_args.iter().any(|arg| arg == "cpus=4"),
            "daemon-backed VM sessions must pass recipe-grade vCPUs, got {create_args:?}"
        );
        assert!(
            create_args.iter().any(|arg| arg == "memory_mb=8192"),
            "daemon-backed VM sessions must not fall back to QEMU's 2 GiB default, got {create_args:?}"
        );
        assert!(
            create_args.iter().any(|arg| arg == "disk_gb=160"),
            "daemon-backed VM sessions must pass enough disk for Nix/Cargo caches, got {create_args:?}"
        );
        assert!(
            create_args
                .iter()
                .any(|arg| arg.starts_with("cloud_init=") && arg != "cloud_init=<none>"),
            "cloud-init bootstrap carrier must be supplied, got {create_args:?}"
        );

        let start_calls = mock.calls_for("start_vm");
        assert_eq!(start_calls.len(), 1, "created VM should be started");
        let backend_vm_id = start_calls[0].args[0].clone();
        let watchdog_calls = watchdog_calls.lock().expect("watchdog calls").clone();
        assert_eq!(
            watchdog_calls.len(),
            1,
            "successful daemon-backed VM launches must arm a cleanup watchdog"
        );
        let expected_cancel_file =
            vm_session_cleanup_watchdog_cancel_file(watchdog_root.path(), &backend_vm_id, 4242);
        let watchdog_args: Vec<&OsStr> =
            watchdog_calls[0].iter().map(OsString::as_os_str).collect();
        // The failsafe reaper must name the orchestrator that actually created
        // the VM — the wrapped instance's `id()` — so the orphan-reap can delete
        // it. Here the wrapped orchestrator is the mock (id "mock"); asserting
        // against `mock.id()` (rather than a hardcoded "qemu") pins that the
        // watchdog tracks the real backend, which is what keeps gosti-created
        // VMs from leaking on daemon death.
        assert_eq!(
            watchdog_args,
            vec![
                OsStr::new("vm"),
                OsStr::new("--orchestrator"),
                OsStr::new(mock.id()),
                OsStr::new("cleanup-watchdog"),
                OsStr::new(backend_vm_id.as_str()),
                OsStr::new("--parent-pid"),
                OsStr::new("4242"),
                OsStr::new("--cancel-file"),
                expected_cancel_file.as_os_str(),
            ],
            "daemon-backed VM sessions must arm the hidden cleanup watchdog with a cancel sentinel"
        );
        assert!(
            !expected_cancel_file.exists(),
            "cancel sentinel should not exist before normal teardown finishes"
        );

        launcher.teardown(&spec).await.expect("teardown through mock");

        let delete_calls = mock.calls_for("delete_vm");
        assert_eq!(
            delete_calls.len(),
            1,
            "terminal sessions should delete the VM"
        );
        assert_eq!(delete_calls[0].args[0], backend_vm_id);
        assert!(
            delete_calls[0].args.iter().any(|arg| arg == "force=true"),
            "teardown should force-delete the created VM, got {:?}",
            delete_calls[0].args
        );
        assert!(
            expected_cancel_file.exists(),
            "normal teardown should signal the watchdog only after deleting the VM"
        );
    }

    /// Leak-proof cleanup under the gosti opt-in: when the launcher wraps a
    /// gosti orchestrator (as it does with `AH_SANDBOX_VM_ORCHESTRATOR=gosti`),
    /// the failsafe cleanup watchdog must be armed with `--orchestrator gosti`
    /// even though the launch request still arrives with the `qemu` token —
    /// because the VM was created by gosti and only `ah vm --orchestrator gosti`
    /// can reap it if the daemon dies mid-session. Arming it from the request
    /// token would leak the gosti VM.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cloud_init_launcher_arms_watchdog_with_gosti_when_backend_is_gosti() {
        let image = "ah-linux-nixos-24.11-agent-harbor:startingpoint-test";
        // A gosti-backed launcher, modeled by a mock whose id is "gosti".
        let mock = Arc::new(MockVmOrchestrator::new().with_id("gosti").with_image(image));
        let orchestrator: Arc<dyn VmOrchestrator> = mock.clone();
        let watchdog_root = tempfile::tempdir().expect("watchdog root");
        let watchdog_calls = Arc::new(Mutex::new(Vec::new()));
        let cleanup_watchdog = VmSessionCleanupWatchdog::recording_for_tests(
            watchdog_root.path().to_path_buf(),
            4242,
            watchdog_calls.clone(),
        );
        let launcher =
            CloudInitVmSessionLauncher::new_with_test_runtime(orchestrator, None, cleanup_watchdog);
        // The request still carries the `qemu` token — exactly the daemon
        // opt-in case where the swap happens under the covers.
        let spec = sample_spec();
        assert_eq!(
            spec.vm_orchestrator, "qemu",
            "test premise: the request token is qemu while the backend is gosti"
        );

        launcher.launch(&spec).await.expect("launch through mock");

        let watchdog_calls = watchdog_calls.lock().expect("watchdog calls").clone();
        assert_eq!(watchdog_calls.len(), 1, "launch must arm one watchdog");
        let orchestrator_arg = watchdog_calls[0]
            .iter()
            .skip_while(|arg| arg.as_os_str() != OsStr::new("--orchestrator"))
            .nth(1)
            .cloned()
            .expect("watchdog invocation must carry --orchestrator <id>");
        assert_eq!(
            orchestrator_arg,
            OsString::from("gosti"),
            "gosti-backed launcher must arm the reaper with gosti (not the qemu request token) so the gosti VM cannot leak; got {watchdog_calls:?}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cloud_init_launcher_rejects_explicit_kvm_denial() {
        let image = "ah-linux-nixos-24.11-agent-harbor:startingpoint-test";
        let mock = Arc::new(MockVmOrchestrator::new().with_image(image));
        let orchestrator: Arc<dyn VmOrchestrator> = mock.clone();
        let launcher = CloudInitVmSessionLauncher::new_with_test_runtime(
            orchestrator,
            None,
            VmSessionCleanupWatchdog::noop_for_tests(),
        );
        let mut spec = sample_spec();
        spec.allow_kvm = Some(false);

        let err = launcher
            .launch(&spec)
            .await
            .expect_err("explicit KVM denial must prevent QEMU launch");

        assert!(
            err.contains("allow_kvm=false"),
            "error should mention explicit policy denial, got {err}"
        );
        assert!(
            mock.calls_for("create_vm").is_empty(),
            "launcher must reject before creating a VM"
        );
        assert!(
            mock.calls_for("start_vm").is_empty(),
            "launcher must reject before starting a VM"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cloud_init_launcher_accepts_gosti_request_token() {
        // GOSTI opt-in: when the daemon wraps a gosti orchestrator in this
        // launcher, a request whose token is `gosti` (or `qemu`/`auto`) must be
        // accepted, not rejected by the accept-check. Prove `gosti` reaches the
        // create/start chain against a mock orchestrator.
        let image = "ah-linux-nixos-24.11-agent-harbor:startingpoint-test";
        let mock = Arc::new(MockVmOrchestrator::new().with_image(image));
        let orchestrator: Arc<dyn VmOrchestrator> = mock.clone();
        let launcher = CloudInitVmSessionLauncher::new_with_test_runtime(
            orchestrator,
            None,
            VmSessionCleanupWatchdog::noop_for_tests(),
        );
        let mut spec = sample_spec();
        spec.vm_orchestrator = "gosti".to_string();

        launcher
            .launch(&spec)
            .await
            .expect("cloud-init launcher must accept the gosti request token");
        assert!(
            !mock.calls_for("create_vm").is_empty(),
            "accepted gosti request must reach create_vm"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cloud_init_launcher_rejects_unsupported_orchestrator_token() {
        let image = "ah-linux-nixos-24.11-agent-harbor:startingpoint-test";
        let mock = Arc::new(MockVmOrchestrator::new().with_image(image));
        let orchestrator: Arc<dyn VmOrchestrator> = mock.clone();
        let launcher = CloudInitVmSessionLauncher::new_with_test_runtime(
            orchestrator,
            None,
            VmSessionCleanupWatchdog::noop_for_tests(),
        );
        let mut spec = sample_spec();
        spec.vm_orchestrator = "lima".to_string();

        let err = launcher
            .launch(&spec)
            .await
            .expect_err("cloud-init launcher must reject non-qemu/auto/gosti tokens");
        assert!(
            err.contains("qemu") && err.contains("gosti") && err.contains("lima"),
            "rejection must name the supported set and the offending token, got: {err}"
        );
        assert!(
            mock.calls_for("create_vm").is_empty(),
            "launcher must reject before creating a VM"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cloud_init_runtime_env_writes_systemd_dropin_for_ci_shell() {
        let mut spec = sample_spec();
        spec.runtime_env.insert("AH_NIX_DEVSHELL".to_string(), "ci".to_string());
        spec.runtime_env
            .insert("AH_AGENT_NIX_DEVELOP".to_string(), "always".to_string());
        let payload =
            build_bootstrap_payload(&spec, "agent", "break-glass (LR3 cloud-init VM launcher)");

        let user_data = render_cloud_init_yaml_for_vm_session(&payload, &spec.runtime_env)
            .expect("runtime env cloud-init renders");
        let cloud_config: serde_yaml::Value =
            serde_yaml::from_str(user_data.strip_prefix("#cloud-config\n").unwrap_or(&user_data))
                .expect("rendered cloud-init parses");
        let bootstrap_file = cloud_config
            .get("write_files")
            .and_then(serde_yaml::Value::as_sequence)
            .and_then(|files| {
                files.iter().find(|file| {
                    file.get("path").and_then(serde_yaml::Value::as_str)
                        == Some(GUEST_BOOTSTRAP_JSON_PATH)
                })
            })
            .expect("canonical transient bootstrap write_files entry");
        assert_eq!(
            bootstrap_file.get("permissions").and_then(serde_yaml::Value::as_str),
            Some("0600")
        );
        assert_eq!(
            bootstrap_file.get("owner").and_then(serde_yaml::Value::as_str),
            Some("root:root"),
            "the root oneshot must not trust a handoff writable by ah-enroll"
        );

        assert!(
            user_data.contains(ENROLLMENT_RUNTIME_ENV_DROPIN_PATH),
            "cloud-init must install an enrollment-daemon runtime systemd drop-in: {user_data}"
        );
        assert!(
            user_data.contains(GUEST_BOOTSTRAP_JSON_PATH),
            "cloud-init must preserve the canonical transient bootstrap handoff path: {user_data}"
        );
        assert!(
            !user_data.contains(
                "/etc/systemd/system/ah-enrollment-daemon.service.d/10-agent-harbor-runtime-env.conf"
            ),
            "session runtime env must not depend on mutable /etc systemd drop-ins because NixOS images may mount /etc read-only: {user_data}"
        );
        assert!(
            user_data.contains("AH_NIX_DEVSHELL=ci"),
            "drop-in must preserve the project CI devshell selector: {user_data}"
        );
        assert!(
            user_data.contains("AH_AGENT_NIX_DEVELOP=always"),
            "drop-in must force runtime agent launches into the cached shell: {user_data}"
        );
        assert!(
            user_data.contains("try-restart") && user_data.contains("ah-enrollment-daemon.service"),
            "cloud-init must reload/restart an already-active enrollment daemon: {user_data}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cloud_init_runtime_env_rejects_multiline_values() {
        let mut env = BTreeMap::new();
        env.insert("AH_NIX_DEVSHELL".to_string(), "ci\nBAD=1".to_string());

        let err = systemd_runtime_env_dropin(&env).expect_err("newlines must be rejected");

        assert!(
            err.contains("must not contain NUL or newlines"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn active_vm_map_rejects_duplicate_session_without_replacing_original() {
        let log_path = {
            let dir = PathBuf::from("target/test-logs/ah-cli-vm-session-launcher");
            fs::create_dir_all(&dir).expect("create test log dir");
            let path = dir.join(format!(
                "active-vm-map-rejects-duplicate-{}-{}.log",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("system time")
                    .as_nanos()
            ));
            fs::write(
                &path,
                "verifies duplicate active VM session keys cannot replace the original teardown handle\n",
            )
            .expect("write test log");
            path
        };
        let image = "ah-linux-nixos-24.11-agent-harbor:startingpoint-test";
        let mock = Arc::new(MockVmOrchestrator::new().with_image(image));
        let orchestrator: Arc<dyn VmOrchestrator> = mock.clone();
        let watchdog_root = tempfile::tempdir().expect("watchdog root");
        let cleanup_watchdog = VmSessionCleanupWatchdog::recording_for_tests(
            watchdog_root.path().to_path_buf(),
            5150,
            Arc::new(Mutex::new(Vec::new())),
        );
        let launcher =
            CloudInitVmSessionLauncher::new_with_test_runtime(orchestrator, None, cleanup_watchdog);
        let spec = sample_spec();
        let original_cancel = watchdog_root.path().join("original.cancel");
        remember_active_vm(
            &launcher.active_vms,
            &spec,
            ActiveVm {
                vm_id: "original-vm".to_string(),
                cleanup_cancel_file: original_cancel.clone(),
            },
        )
        .expect("preload original active VM");

        let err = launcher.launch(&spec).await.expect_err("duplicate active key must be rejected");

        assert!(
            err.contains("already active"),
            "duplicate launch should explain the active-session collision: {err}; log={} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert!(
            !err.contains(&spec.bootstrap_jti),
            "duplicate launch errors must not expose bootstrap credential identifiers: {err}; log={} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        let delete_calls = mock.calls_for("delete_vm");
        assert_eq!(
            delete_calls.len(),
            1,
            "duplicate launch must delete the newly created VM instead of orphaning it; log={} ({} bytes)",
            log_path.display(),
            fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
        );
        assert_eq!(
            delete_calls[0].args[0], "mock-vm-1",
            "only the duplicate VM created by this launch should be deleted"
        );

        let active = take_active_vm(&launcher.active_vms, &spec)
            .expect("take active VM")
            .expect("original active VM should remain registered");
        assert_eq!(
            active.vm_id, "original-vm",
            "duplicate launch must not replace the original teardown handle"
        );
        assert!(
            !original_cancel.exists(),
            "rejecting a duplicate must not signal the original session's watchdog"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cloud_init_launcher_preserves_diagnostics_before_delete_on_start_failure() {
        let image = "ah-linux-nixos-24.11-agent-harbor:startingpoint-test";
        let diagnostics_root = tempfile::tempdir().expect("diagnostics root");
        let mock = Arc::new(
            MockVmOrchestrator::new()
                .with_image(image)
                .with_start_error("timed out waiting for ssh")
                .with_diagnostic_file("serial.log", b"boot log"),
        );
        let orchestrator: Arc<dyn VmOrchestrator> = mock.clone();
        let launcher = CloudInitVmSessionLauncher::new_with_diagnostics_root(
            orchestrator,
            diagnostics_root.path().to_path_buf(),
        );
        let spec = sample_spec();

        let err = launcher.launch(&spec).await.expect_err("start should fail");

        assert!(
            err.contains("timed out waiting for ssh"),
            "start failure should be preserved in error detail: {err}"
        );
        assert!(
            err.contains("diagnostics preserved at"),
            "launcher should surface the preserved diagnostics path: {err}"
        );
        let diagnostic_log = diagnostics_root.path().join("mock-vm-1").join("serial.log");
        assert_eq!(
            fs::read(&diagnostic_log).expect("read preserved serial log"),
            b"boot log"
        );

        let calls = mock.calls();
        let collect_index = calls
            .iter()
            .position(|call| call.method == "collect_diagnostics")
            .expect("diagnostics should be collected");
        let delete_index = calls
            .iter()
            .position(|call| call.method == "delete_vm")
            .expect("failed VM should still be deleted");
        assert!(
            collect_index < delete_index,
            "diagnostics must be copied before deleting the failed VM: {calls:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bootstrap_payload_identity_is_not_base_image() {
        let spec = sample_spec();
        let payload = build_bootstrap_payload(&spec, "ah", "test purpose");

        assert_eq!(payload.vm_id, "ah-agent-test");
        assert_eq!(
            payload.enrollment.token.as_deref(),
            Some("test-jwt"),
            "bootstrap payload must carry the minted token"
        );
        assert_eq!(
            payload.enrollment.fleet_url.as_deref(),
            Some("https://127.0.0.1:34160")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cleanup_watchdog_cancel_file_stays_under_runtime_root() {
        let root = PathBuf::from("/tmp/ah-watchdog-root");
        let path = vm_session_cleanup_watchdog_cancel_file(&root, "../../vm/id with spaces", 99);

        assert!(
            path.starts_with(&root),
            "watchdog cancel files must stay below the runtime root: {}",
            path.display()
        );
        let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
        assert!(
            !file_name.contains('/'),
            "cancel file name must not preserve path separators: {file_name}"
        );
        assert!(
            file_name.starts_with("99-..-..-vm-id-with-spaces-"),
            "unexpected sanitized cancel file name: {file_name}"
        );
    }

    /// A daemon-launched VM session leaves no zombie of its cleanup watchdog.
    ///
    /// The watchdog is a separate process that outlives the launch on purpose
    /// and exits once teardown writes its cancel file. The launcher used to
    /// keep only its pid, so in the long-lived daemon every VM session left one
    /// `ah vm cleanup-watchdog` zombie behind
    /// (`issues/2026-11-03-long-lived-ah-processes-leave-a-zombie-for-every-helper-they-start-and-drop.org`,
    /// case 2; `specs/Auto-Daemonization.md` § "Reaping what a long-lived
    /// process spawns"). The stand-in watchdog behaves like the real one: it
    /// runs until the cancel file it was given exists.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn the_cleanup_watchdog_outlives_the_launch_and_is_reaped_after_teardown() {
        use ah_test_process_tree::children::{assert_reaped_within_budget, is_live_child};

        let _env = crate::test_env::EnvSnapshot::take();
        let image = "ah-linux-nixos-24.11-agent-harbor:startingpoint-test";
        let mock = Arc::new(MockVmOrchestrator::new().with_image(image));
        let orchestrator: Arc<dyn VmOrchestrator> = mock.clone();
        let dir = tempfile::tempdir().expect("tempdir");
        let pids_file = dir.path().join("watchdog-pids");
        let stand_in = dir.path().join("ah-watchdog-stand-in");
        // The cancel file is the last argument, as in
        // `vm_session_cleanup_watchdog_args`.
        ah_test_process_tree::write_executable(
            &stand_in,
            format!(
                "#!/bin/sh\necho $$ >> '{}'\neval \"cancel=\\${{$#}}\"\n\
                 while [ ! -e \"$cancel\" ]; do sleep 0.02; done\nexit 0\n",
                pids_file.display()
            ),
        )
        .expect("write watchdog stand-in");
        let cleanup_watchdog = VmSessionCleanupWatchdog::spawning_for_tests(
            dir.path().join("watchdogs"),
            std::process::id(),
            stand_in,
        );
        let launcher =
            CloudInitVmSessionLauncher::new_with_test_runtime(orchestrator, None, cleanup_watchdog);
        let spec = sample_spec();

        launcher.launch(&spec).await.expect("launch through mock");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let pid = loop {
            let recorded = std::fs::read_to_string(&pids_file).unwrap_or_default();
            if let Some(pid) = recorded.lines().find_map(|line| line.trim().parse::<u32>().ok()) {
                break pid;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the watchdog stand-in never started; dir {}",
                dir.path().display()
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(
            is_live_child(pid),
            "the watchdog {pid} must keep running after the launch returns"
        );

        launcher.teardown(&spec).await.expect("teardown through mock");

        assert_reaped_within_budget(&[pid], "the VM cleanup watchdog after teardown");
    }
}
