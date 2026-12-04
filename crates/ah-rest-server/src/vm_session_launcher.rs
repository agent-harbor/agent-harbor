// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR3: pluggable VM-session launcher hook.
//!
//! The `POST /api/v1/vm-sessions/launch` REST endpoint
//! ([`crate::handlers::vm_sessions::launch`]) co-locates four steps that
//! used to live in the separate `ah agent start` process:
//!
//! 1. Mint a per-VM bootstrap JWT against the SERVER's
//!    [`crate::enrollment::tokens::BootstrapTokenIssuer`].
//! 2. Stage the BI1 bootstrap share for the VM orchestrator.
//! 3. Call into the VM orchestrator to boot the VM with that share
//!    (e.g. `TartOrchestrator::create_vm_with_bootstrap`).
//! 4. Await the in-VM daemon's enrollment via the SERVER's live
//!    [`crate::executor_presence::ExecutorPresenceRegistry`].
//!
//! Steps 1 and 4 require the server-process's in-memory state, which is
//! exactly why the LR2 dispatcher (running in the CLI process) timed
//! out — it polled an ephemeral, per-launch registry that no in-VM
//! daemon could reach. LR3 fixes this by routing all four steps through
//! the daemon and exposing the result over REST.
//!
//! The implementation of step 2 + 3 belongs to the CLI binary (the only
//! place that pulls in `ah-vm` and `ah-cloud-bootstrap`), so we expose
//! the hook as a [`VmSessionLauncher`] trait the daemon installs on
//! [`crate::state::AppState`] at startup. The handler then drives the
//! flow against that trait, owning steps 1 + 4 itself.

use std::collections::BTreeMap;
use std::sync::Arc;

use ah_rest_api_contract::StartingPointSelection;
use async_trait::async_trait;

use crate::executor_presence::ExecutorPresenceRegistry;

/// Inputs to one [`VmSessionLauncher::launch`] call.
///
/// The `bootstrap_jwt` field is the JWT minted by the handler against
/// the server's [`BootstrapTokenIssuer`]; the launcher is responsible
/// for staging it into the BI1 payload and booting the VM with that
/// payload attached.
#[derive(Debug, Clone)]
pub struct VmLaunchSpec {
    /// `"tart"` | `"lima"` | `"qemu"` — selects the VM backend.
    pub vm_orchestrator: String,
    /// Stable VM identifier (also used as the executor_id key the
    /// in-VM daemon registers under). This is the resource NAME, never
    /// the image reference.
    pub vm_name: String,
    /// Explicit host KVM policy from the launch caller.
    ///
    /// `None` preserves existing backend defaults. `Some(false)` is an
    /// authoritative denial and launchers that require `/dev/kvm` must fail
    /// instead of silently starting an accelerated VM.
    pub allow_kvm: Option<bool>,
    /// Optional base-image reference the cloud adapter boots from
    /// (e.g. an AMI id, a GCE image family, an Azure ACG version).
    /// `None` lets the adapter resolve its own default base image
    /// (e.g. AWS `resolve_base_image`); it MUST NOT be defaulted to the
    /// session id / `vm_name`, which is a resource name, not an image —
    /// passing the session id as the image makes GCP/OCI/Hetzner/Azure/
    /// DO/OpenStack fail with image-not-found.
    pub base_image: Option<String>,
    /// Server-validated starting-point provenance for the selected image.
    /// Launchers must not replace an attributed image with deployment-level
    /// image overrides, because doing so would make session provenance false.
    pub starting_point_selection: Option<StartingPointSelection>,
    /// Optional vCPU count for the launched VM. `None` lets the launcher
    /// apply its deployment default.
    pub cpus: Option<u32>,
    /// Optional guest memory size in MiB. `None` lets the launcher apply its
    /// deployment default.
    pub memory_mb: Option<u32>,
    /// Optional guest disk size in GiB. `None` lets the launcher apply its
    /// deployment default.
    pub disk_gb: Option<u32>,
    /// Bootstrap JWT the in-VM daemon will redeem.
    pub bootstrap_jwt: String,
    /// JTI of `bootstrap_jwt` — surfaced so the handler can verify the
    /// launcher staged the right token.
    pub bootstrap_jti: String,
    /// REST URL the in-VM daemon dials to redeem the JWT via
    /// `POST /api/v1/executors/enroll`.
    pub server_url: String,
    /// SC3: fleet QUIC URL the in-VM daemon dials for the long-lived
    /// mTLS connection. `None` falls back to `server_url` for
    /// backward compatibility with deployments that co-locate REST
    /// and QUIC at the same `host:port` (uncommon — the consolidated
    /// `ah server start` runs REST on a TCP port and QUIC on a
    /// separate UDP port).
    pub fleet_url: Option<String>,
    /// TLS leaf-cert pin (sha-256 hex) the in-VM daemon checks before
    /// trusting `server_url`.
    pub server_ca_pin_sha256: String,
    /// Tenant id stamped into the JWT scope and the BI1 payload.
    pub org_id: String,
    /// Optional project id stamped into the JWT scope and the BI1
    /// payload.
    pub project_id: Option<String>,
    /// Non-secret runtime environment needed before the executor-side
    /// agent process exists. Project VM recipes use this for selectors
    /// such as `AH_NIX_DEVSHELL` so the enrollment daemon can launch
    /// agents inside the cached agent devshell.
    pub runtime_env: BTreeMap<String, String>,
    /// The session the VM is launched for (`/vm-sessions/launch` derives it
    /// from the VM name and the token's `jti`). A launcher that keeps a
    /// `session_instance` lease records it as the lease's `session_id`
    /// (Durable-Execution-State-and-HA §2); the VM's resource name is
    /// [`Self::vm_name`]. `None` from a caller with no session.
    pub session_id: Option<String>,
    /// The session's hard deadline, Unix seconds (Executor-Enrollment
    /// §3.1.1, K2, decision D5): the launch time plus the maximum session
    /// lifetime. The bootstrap token carries the same value, so the VM's SVID
    /// never outlives it, and a launcher that keeps a lease records it as the
    /// lease's `expires_at`, which the reaper enforces.
    pub session_deadline_unix: Option<i64>,
    /// The launch's requested snapshot provider, as the request named it
    /// (`auto`, `disable`, a provider name, or `None`). A devcontainer
    /// launcher passes a named provider to the container as
    /// `AH_FS_SNAPSHOTS` and grants FUSE privileges only to a named
    /// `agentharborfs-fuse` (`specs/Nix-Devcontainer/Devcontainer-Design.md`
    /// § Requirements on a devcontainer definition, items 3 and 7).
    pub fs_snapshots: Option<String>,
}

/// Pluggable hook the [`crate::handlers::vm_sessions::launch`] handler
/// consults to stage + boot a VM with a pre-minted bootstrap JWT.
///
/// Production wires this to the CLI's `vm_provisioning` module via
/// [`ah_cli::agent::vm_session_launcher`] (which holds the live
/// `TartOrchestrator`). Tests inject a stub that simulates the boot
/// step and synthetically registers the VM with the presence registry
/// the handler is going to poll.
#[async_trait]
pub trait VmSessionLauncher: Send + Sync {
    /// Stage the bootstrap share and boot `spec.vm_name`. The launcher
    /// MUST NOT call into the presence registry — the handler polls it
    /// itself after this method returns so the timing is consistent
    /// across launcher implementations.
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String>;

    /// Durable-Execution-State-and-HA §2 **I1, ahead of the token**: record
    /// the `session_instance` lease this launch will run under and return its
    /// id, or `None` for a launcher that keeps no lease.
    ///
    /// The handler calls this **before** it mints the bootstrap token, so the
    /// token names the lease (`lease_id`, Executor-Enrollment §3.1.1) and the
    /// SVID the VM redeems records it (`issued_svids.lease_id`). `spec`
    /// therefore carries an empty `bootstrap_jwt`; every other field, the
    /// `bootstrap_jti` included, is the one [`Self::launch`] will receive.
    ///
    /// The intent must be committed when this returns `Ok(Some(_))`, and
    /// [`Self::launch`] must then reuse it rather than record a second one.
    /// A reservation the handler abandons (the session is never recorded, or
    /// the mint fails) is released through [`Self::teardown`], which must
    /// accept a lease that never reached the substrate.
    ///
    /// Default: no lease (`Ok(None)`). Only the cloud launcher records
    /// instance leases today; Tart, devcontainer and the unconfigured
    /// launcher do not.
    async fn reserve_instance_lease(&self, spec: &VmLaunchSpec) -> Result<Option<String>, String> {
        let _ = spec;
        Ok(None)
    }

    /// The longest deadline the substrate this launch runs on admits,
    /// counted from the launch, or `None` for no such limit.
    ///
    /// The handler clamps the session's lifetime deadline (its launch plus
    /// the maximum session lifetime, Executor-Enrollment §3.1.1 D5) to now
    /// plus this **before** it reserves the lease and mints the token, so the
    /// lease's `expires_at`, the token and SVID, the launch response and the
    /// instance's own deadline all carry the deadline the instance really
    /// has. The cloud launcher answers the AWS adapter's `limits.max_deadline`
    /// when the adapter mints contract sessions
    /// (`specs/Cloud-VM-AWS-Account-Contract.md` § "Tags and the deadline").
    ///
    /// Default: `None`.
    async fn max_instance_deadline(&self, spec: &VmLaunchSpec) -> Option<std::time::Duration> {
        let _ = spec;
        None
    }

    /// Durable-Execution-State-and-HA M2 (§5 step 3): the handler invokes
    /// this **after** it observes the in-VM executor enroll in the
    /// presence registry. The cloud launcher advances its durable lease
    /// from `creating` → `running` and links the `executor_id` here, so a
    /// real cloud session's lease is no longer stuck in `creating`.
    ///
    /// Default: a no-op. Non-cloud launchers (Tart / devcontainer /
    /// unconfigured) hold no lease, so they need no lifecycle work.
    /// Returning `Err` is non-fatal to the session — the handler logs it
    /// and the reconciler resolves the lease — so the agent run still
    /// proceeds.
    async fn on_enrolled(
        &self,
        spec: &VmLaunchSpec,
        executor_id: Option<&str>,
    ) -> Result<(), String> {
        let _ = (spec, executor_id);
        Ok(())
    }

    /// Durable-Execution-State-and-HA M2 (§5 steps 4–5): the handler
    /// invokes this once the session is finished (the agent run completed
    /// or the launch/await failed after a resource was created). The
    /// cloud launcher drives `mark_desired_terminated` → `delete_vm` →
    /// confirm-gone-via-tagged-`list` → `mark_terminated` (I3) so the
    /// substrate resource is reaped and the lease reaches a terminal
    /// state instead of leaking.
    ///
    /// Default: a no-op for launchers that hold no lease.
    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        let _ = spec;
        Ok(())
    }
}

/// Default launcher used in default-state builds. Returns a clear
/// "not configured" error so deployments that forgot to wire the
/// production hook surface a 503 instead of timing out at the
/// presence-poll step. Tests inject a real launcher implementation.
pub struct UnconfiguredVmSessionLauncher;

#[async_trait]
impl VmSessionLauncher for UnconfiguredVmSessionLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        Err(format!(
            "no VmSessionLauncher configured; cannot launch VM '{}' (orchestrator '{}')",
            spec.vm_name, spec.vm_orchestrator
        ))
    }
}

/// Convenience: build the default unconfigured launcher.
pub fn unconfigured_launcher() -> Arc<dyn VmSessionLauncher> {
    Arc::new(UnconfiguredVmSessionLauncher)
}

/// A launcher still being set up in the background
/// ([`crate::deferred_capability`]): an image started by an in-place
/// hand-over answers before its VM launchers are probed (`tart --version` can
/// take its full 15 s). Each call waits for the launcher (the VM capability
/// only), then delegates; when the setup ended without one, the call answers
/// as the unconfigured launcher does.
pub struct DeferredVmSessionLauncher {
    launcher: crate::deferred_capability::Deferred<Arc<dyn VmSessionLauncher>>,
}

impl DeferredVmSessionLauncher {
    /// Wrap the launcher `launcher` will hold, as a shared launcher.
    pub fn shared(
        launcher: crate::deferred_capability::Deferred<Arc<dyn VmSessionLauncher>>,
    ) -> Arc<dyn VmSessionLauncher> {
        Arc::new(Self { launcher })
    }

    async fn resolved(&self) -> Arc<dyn VmSessionLauncher> {
        self.launcher.get().await.unwrap_or_else(unconfigured_launcher)
    }
}

#[async_trait]
impl VmSessionLauncher for DeferredVmSessionLauncher {
    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        self.resolved().await.launch(spec).await
    }

    async fn reserve_instance_lease(&self, spec: &VmLaunchSpec) -> Result<Option<String>, String> {
        self.resolved().await.reserve_instance_lease(spec).await
    }

    async fn max_instance_deadline(&self, spec: &VmLaunchSpec) -> Option<std::time::Duration> {
        self.resolved().await.max_instance_deadline(spec).await
    }

    async fn on_enrolled(
        &self,
        spec: &VmLaunchSpec,
        executor_id: Option<&str>,
    ) -> Result<(), String> {
        self.resolved().await.on_enrolled(spec, executor_id).await
    }

    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        self.resolved().await.teardown(spec).await
    }
}

// =============================================================================
// Test stub
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StubVmSessionLaunchCall {
    pub vm_name: String,
    pub bootstrap_jwt: String,
    pub bootstrap_jti: String,
    pub org_id: String,
    pub project_id: Option<String>,
    pub allow_kvm: Option<bool>,
    pub base_image: Option<String>,
    pub starting_point_selection: Option<StartingPointSelection>,
    pub cpus: Option<u32>,
    pub memory_mb: Option<u32>,
    pub disk_gb: Option<u32>,
    pub runtime_env: BTreeMap<String, String>,
    /// The session the launch is for ([`VmLaunchSpec::session_id`]).
    pub session_id: Option<String>,
    /// The session's hard deadline ([`VmLaunchSpec::session_deadline_unix`]).
    pub session_deadline_unix: Option<i64>,
}

/// Test launcher that records every `launch()` invocation and registers
/// the VM with a pre-supplied [`ExecutorPresenceRegistry`] so the
/// handler's enrollment-await loop completes synthetically.
///
/// Lives in the production crate (not behind `#[cfg(test)]`) so the
/// integration tests in `ah-rest-server/tests/` can construct one
/// without going through `dev-dependencies`.
pub struct StubVmSessionLauncher {
    /// The registry the launcher writes a synthetic enrollment into
    /// once `launch()` is called. The handler's await-enrollment loop
    /// polls THIS same registry (it's the live `AppState` registry).
    presence: Arc<ExecutorPresenceRegistry>,
    /// Recorded launch details per `launch()` call.
    pub calls: tokio::sync::Mutex<Vec<StubVmSessionLaunchCall>>,
    /// Recorded `on_enrolled()` calls.
    on_enrolled_calls: tokio::sync::Mutex<Vec<(String, Option<String>)>>,
    /// Recorded `teardown()` calls.
    teardown_calls: tokio::sync::Mutex<Vec<String>>,
    /// When `true`, the launcher returns `Err(...)` instead of
    /// registering — tests use this to exercise the boot-error path.
    pub fail_boot: tokio::sync::Mutex<bool>,
    /// Delay before the synthetic enrollment lands. Defaults to zero;
    /// tests use a non-zero value to verify the handler waits.
    pub register_delay: tokio::sync::Mutex<std::time::Duration>,
    /// Delay inside `launch()` before it records the call and returns.
    /// Lifecycle/cancellation tests use this to make the handler's
    /// `launch().await` block long enough to drop the request future
    /// while a launch is "in flight".
    pub launch_delay: tokio::sync::Mutex<std::time::Duration>,
    /// How `reserve_instance_lease()` answers: `None` (the default) keeps no
    /// lease, as the non-cloud launchers do; `Some(Ok(()))` reserves
    /// `lease-<jti>`, as the cloud launcher names its leases; `Some(Err(_))`
    /// fails the reservation.
    pub instance_lease: tokio::sync::Mutex<Option<Result<(), String>>>,
    /// Recorded `reserve_instance_lease()` calls: the launch's `jti` and the
    /// `bootstrap_jwt` the spec carried at that moment (empty when the
    /// handler reserved before minting).
    reservation_calls: tokio::sync::Mutex<Vec<(String, String)>>,
    /// How `max_instance_deadline()` answers; `None` (the default) is no
    /// limit, as the non-cloud launchers answer.
    pub max_instance_deadline: tokio::sync::Mutex<Option<std::time::Duration>>,
}

impl StubVmSessionLauncher {
    pub fn new(presence: Arc<ExecutorPresenceRegistry>) -> Arc<Self> {
        Arc::new(Self {
            presence,
            calls: tokio::sync::Mutex::new(Vec::new()),
            on_enrolled_calls: tokio::sync::Mutex::new(Vec::new()),
            teardown_calls: tokio::sync::Mutex::new(Vec::new()),
            fail_boot: tokio::sync::Mutex::new(false),
            register_delay: tokio::sync::Mutex::new(std::time::Duration::from_millis(0)),
            launch_delay: tokio::sync::Mutex::new(std::time::Duration::from_millis(0)),
            instance_lease: tokio::sync::Mutex::new(None),
            reservation_calls: tokio::sync::Mutex::new(Vec::new()),
            max_instance_deadline: tokio::sync::Mutex::new(None),
        })
    }

    /// Make `max_instance_deadline()` answer `cap`.
    pub async fn set_max_instance_deadline(&self, cap: Option<std::time::Duration>) {
        *self.max_instance_deadline.lock().await = cap;
    }

    /// Make `reserve_instance_lease()` reserve `lease-<jti>` (`Ok(())`) or
    /// fail (`Err(_)`), or keep no lease (`None`).
    pub async fn set_instance_lease(&self, lease: Option<Result<(), String>>) {
        *self.instance_lease.lock().await = lease;
    }

    /// The `(jti, bootstrap_jwt)` of every `reserve_instance_lease()` call.
    pub async fn recorded_reservation_calls(&self) -> Vec<(String, String)> {
        self.reservation_calls.lock().await.clone()
    }

    pub async fn set_fail_boot(&self, v: bool) {
        *self.fail_boot.lock().await = v;
    }

    pub async fn set_register_delay(&self, delay: std::time::Duration) {
        *self.register_delay.lock().await = delay;
    }

    pub async fn set_launch_delay(&self, delay: std::time::Duration) {
        *self.launch_delay.lock().await = delay;
    }

    pub async fn recorded_calls(&self) -> Vec<(String, String)> {
        self.calls
            .lock()
            .await
            .iter()
            .map(|call| (call.vm_name.clone(), call.bootstrap_jti.clone()))
            .collect()
    }

    pub async fn recorded_launch_calls(&self) -> Vec<StubVmSessionLaunchCall> {
        self.calls.lock().await.clone()
    }

    pub async fn recorded_on_enrolled_calls(&self) -> Vec<(String, Option<String>)> {
        self.on_enrolled_calls.lock().await.clone()
    }

    pub async fn recorded_teardown_calls(&self) -> Vec<String> {
        self.teardown_calls.lock().await.clone()
    }
}

#[async_trait]
impl VmSessionLauncher for StubVmSessionLauncher {
    async fn max_instance_deadline(&self, _spec: &VmLaunchSpec) -> Option<std::time::Duration> {
        *self.max_instance_deadline.lock().await
    }

    async fn launch(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        // Lifecycle tests can force `launch()` to block at an `.await` so
        // the handler future can be dropped mid-launch.
        let launch_delay = *self.launch_delay.lock().await;
        if !launch_delay.is_zero() {
            tokio::time::sleep(launch_delay).await;
        }
        self.calls.lock().await.push(StubVmSessionLaunchCall {
            vm_name: spec.vm_name.clone(),
            bootstrap_jwt: spec.bootstrap_jwt.clone(),
            bootstrap_jti: spec.bootstrap_jti.clone(),
            org_id: spec.org_id.clone(),
            project_id: spec.project_id.clone(),
            allow_kvm: spec.allow_kvm,
            base_image: spec.base_image.clone(),
            starting_point_selection: spec.starting_point_selection.clone(),
            cpus: spec.cpus,
            memory_mb: spec.memory_mb,
            disk_gb: spec.disk_gb,
            runtime_env: spec.runtime_env.clone(),
            session_id: spec.session_id.clone(),
            session_deadline_unix: spec.session_deadline_unix,
        });
        if *self.fail_boot.lock().await {
            return Err(format!(
                "stub launcher: forced failure for '{}'",
                spec.vm_name
            ));
        }
        let delay = *self.register_delay.lock().await;
        let presence = self.presence.clone();
        let vm_id = spec.vm_name.clone();
        // Spawn the synthetic enrollment so `launch()` returns before
        // the handler's poll loop starts — this matches the production
        // ordering where the boot step kicks off and the in-VM daemon
        // enrolls asynchronously a few seconds later.
        tokio::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            presence.register(&vm_id, &vm_id, std::time::Instant::now()).await;
        });
        Ok(())
    }

    async fn reserve_instance_lease(&self, spec: &VmLaunchSpec) -> Result<Option<String>, String> {
        self.reservation_calls
            .lock()
            .await
            .push((spec.bootstrap_jti.clone(), spec.bootstrap_jwt.clone()));
        match self.instance_lease.lock().await.clone() {
            None => Ok(None),
            Some(Ok(())) => Ok(Some(format!("lease-{}", spec.bootstrap_jti))),
            Some(Err(detail)) => Err(detail),
        }
    }

    async fn on_enrolled(
        &self,
        spec: &VmLaunchSpec,
        executor_id: Option<&str>,
    ) -> Result<(), String> {
        self.on_enrolled_calls
            .lock()
            .await
            .push((spec.vm_name.clone(), executor_id.map(str::to_string)));
        Ok(())
    }

    async fn teardown(&self, spec: &VmLaunchSpec) -> Result<(), String> {
        self.teardown_calls.lock().await.push(spec.vm_name.clone());
        Ok(())
    }
}
