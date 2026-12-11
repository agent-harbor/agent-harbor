// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task-Resource-Management **M12** — non-cooperative crash in the multi-replica
//! cell (§9). The two verification gates:
//!
//! - [`e2e_noncoop_crash_two_replica_takeover_and_fence_cell`]
//! - [`e2e_noncoop_crash_salvages_reconnecting_agents_live_cell`]
//!
//! # What runs here vs. what is Linux/Incus-CI-gated
//!
//! Each gate has TWO rungs:
//!
//! 1. **The real-stores backbone (runs on every host, unconditionally).** Two
//!    server replicas share ONE durable DB — a REAL Postgres when `DATABASE_URL`
//!    names one (the "HA-Postgres" half of the §9 cell; run under
//!    `scripts/with-ephemeral-postgres.sh`), else in-memory SQLite. Two nodes are
//!    registered in `server_nodes`, one owning the session shard. The shard owner
//!    is non-cooperatively crashed by expiring its shard lease in DB time (a
//!    genuine SIGKILL leaves exactly this state — the lease is never renewed). The
//!    PEER then runs the **LIVE**
//!    [`ah_cli::agent::crash_recovery::crash_recovery_pass`] — the exact loop the
//!    daemon spawns — which takes over the shard on lease expiry (bumping the shard
//!    epoch), runs the production reconcile/salvage pass, and fences the recovered
//!    sessions' durable epoch via the §8 RestartCoordinator. The gate then proves
//!    the revived owner is fenced at BOTH the real `ExecutorEpochStore`
//!    (server-level) AND the real `SessionEpochStore` (session-level) — no
//!    split-brain — and that a reconnecting agent is re-adopted while a silent one
//!    is recovered. This drives the REAL stores + the REAL reconciler through the
//!    REAL live-wiring; only the executor/substrate transport is a confined fake
//!    (the M3–M9 convention). All DB-keyed ids are namespaced per-gate (`uniq()`)
//!    so both gates share one Postgres database without colliding.
//!
//! 2. **The live two-replica Incus cell (gated behind `AH_M12_RUN_LIVE=1`).** The
//!    same crash story against two AH replicas launched as real Incus containers
//!    via [`ah_m15_substrate`] (macOS-via-Tart / Linux-direct). On the Linux lane
//!    each container hosts a GENUINE long-lived `ah server start` process — the
//!    native release `ah` ELF, made runnable by sharing the host `/nix/store`
//!    read-only so it resolves its interpreter + `.so` closure — and the
//!    shard-owner replica's `ah server` is GENUINELY `kill -9`ed while the peer's
//!    survives (on macOS-Tart / with no binary it falls back to a `sleep` stand-in
//!    with identical SIGKILL fidelity). This rung is resource-heavy (boots
//!    containers) so it is env-gated: unset → detect-and-skip (logged), never
//!    booting a VM in CI by accident; it NEVER fakes a pass. Teardown (containers +
//!    guest) is mandatory on success and failure; a post-run leak scan asserts zero
//!    residue.
//!
//!    The takeover + dual-fence itself is proven by rung 1 over the REAL durable
//!    store; binding an in-container replica's OWN crash-recovery loop to that
//!    shared Postgres is a product change (the daemon runtime's loop is
//!    sqlite-per-replica by design — see `crates/ah-cli/src/daemon/runtime.rs`) and
//!    is documented, not wired here. The two backbone gates use a cross-process
//!    file lock because a production reconcile pass scans every active lease in
//!    the deployment; unique row ids cannot isolate concurrent nextest processes
//!    that intentionally share one ephemeral Postgres database.
//!
//! Respects `AH_TEST_RESOURCE_GUARD=1`: when set, the live rung is skipped even
//! if `AH_M12_RUN_LIVE=1`, so a resource-guarded CI shard never boots a VM.

// Test diagnostics print skip/pass reasons straight to stderr.
#![allow(clippy::disallowed_methods)]

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_cli::agent::crash_recovery::{
    CrashRecoveryFence, crash_recovery_pass, crash_recovery_pass_as,
};
use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource};
use ah_local_db::{
    AnyPool, Database, DatabaseBackend, EpochCheck, ExecutorEpochStore, FenceDecision,
    IntendParams, LeaseKind, LeaseState, LeaseStore, ServerNodeStore, SessionEpoch,
    SessionEpochStore, ShardStore,
    connection::{PoolConfig, PostgresConfig, SslMode},
    lease_tags, shard_id_for,
};
use ah_rest_server::config::DeploymentMode;
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

const DEPLOYMENT: &str = "deploy-m12";

/// Process-unique suffix so both gates (and reruns) against the SAME Postgres
/// database never collide on primary keys (cell/shard/session/lease/node ids).
fn uniq() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}-{}", N.fetch_add(1, Ordering::Relaxed))
}

/// Open the durable store the takeover/dual-fence backbone runs against.
///
/// Real **Postgres** when `DATABASE_URL` names one (fail-not-skip on
/// open/migration error — a configured-but-unreachable Postgres is a FAILURE,
/// not a skip); in-memory SQLite otherwise. Either way the SAME production
/// stores + [`crash_recovery_pass`] run over the `Any` pool, so pointing this at
/// the ephemeral HA Postgres (`scripts/with-ephemeral-postgres.sh`) makes the
/// §9 backbone genuinely exercise the real Durable-§9 store — the "HA-Postgres"
/// half of the M12 cell.
async fn open_db() -> Database {
    match std::env::var("DATABASE_URL").ok() {
        Some(url) if url.starts_with("postgres://") || url.starts_with("postgresql://") => {
            let config = PostgresConfig {
                pool: PoolConfig {
                    min_connections: 1,
                    max_connections: 5,
                    connect_timeout: 10,
                    ..Default::default()
                },
                ssl_mode: SslMode::Prefer,
                require_ssl: false,
                ..Default::default()
            };
            let db = Database::open_postgres(&url, &config).await.unwrap_or_else(|e| {
                panic!(
                    "DATABASE_URL is set ({url}) but opening/migrating Postgres failed: {e}. \
                     A configured Postgres URL that cannot be opened/migrated is a test \
                     FAILURE, not a skip."
                )
            });
            assert_eq!(db.backend(), DatabaseBackend::Postgres);
            db
        }
        _ => Database::open_in_memory().await.expect("in-memory sqlite"),
    }
}

/// True when the backbone is running against a real Postgres (used to log which
/// store the gate proved the property on).
fn using_postgres() -> bool {
    std::env::var("DATABASE_URL")
        .map(|u| u.starts_with("postgres://") || u.starts_with("postgresql://"))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Mock cloud orchestrator (same shape as the M3/M6/M9 suites): an in-memory
// resource table with the reconciler-facing tagged list + delete/list confirm.
// This is the CONFINED substrate-transport fake; every store/reconciler/loop it
// drives is the real production code.
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MockResource {
    vm_id: String,
    state: VmState,
    tags: BTreeMap<String, String>,
}

struct MockCloud {
    cloud_id: &'static str,
    resources: Mutex<Vec<MockResource>>,
    calls: Mutex<Vec<String>>,
}

impl MockCloud {
    fn new(cloud_id: &'static str) -> Arc<Self> {
        Arc::new(Self {
            cloud_id,
            resources: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn seed_tagged(&self, vm_id: &str, lease_id: &str, state: VmState) {
        let tags = lease_tags(DEPLOYMENT, lease_id, []).into_iter().collect();
        self.resources.lock().unwrap().push(MockResource {
            vm_id: vm_id.to_string(),
            state,
            tags,
        });
    }

    fn present(&self, vm_id: &str) -> bool {
        self.resources.lock().unwrap().iter().any(|r| r.vm_id == vm_id)
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl VmOrchestrator for MockCloud {
    fn id(&self) -> &'static str {
        self.cloud_id
    }
    fn name(&self) -> &'static str {
        "Mock Cloud (M12)"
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
    fn create_vm(&self, _opts: &VmCreateOptions) -> Result<VmId, VmError> {
        Err(VmError::NotAvailable(self.cloud_id))
    }
    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        let mut rs = self.resources.lock().unwrap();
        match rs.iter_mut().find(|r| &r.vm_id == vm) {
            Some(r) => {
                r.state = VmState::Running;
                Ok(())
            }
            None => Err(VmError::NotFound(vm.clone())),
        }
    }
    fn stop_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        let mut rs = self.resources.lock().unwrap();
        match rs.iter_mut().find(|r| &r.vm_id == vm) {
            Some(r) => {
                r.state = VmState::Stopped;
                Ok(())
            }
            None => Err(VmError::NotFound(vm.clone())),
        }
    }
    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        self.calls.lock().unwrap().push(format!("delete_vm:{vm}"));
        let mut rs = self.resources.lock().unwrap();
        if let Some(pos) = rs.iter().position(|r| &r.vm_id == vm) {
            rs.remove(pos);
            Ok(())
        } else {
            Err(VmError::NotFound(vm.clone()))
        }
    }
    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        match self.resources.lock().unwrap().iter().find(|r| &r.vm_id == vm) {
            Some(r) => Ok(vm_info(&r.vm_id, r.state)),
            None => Err(VmError::NotFound(vm.clone())),
        }
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        self.calls.lock().unwrap().push("list_vms".to_string());
        Ok(self
            .resources
            .lock()
            .unwrap()
            .iter()
            .map(|r| vm_info(&r.vm_id, r.state))
            .collect())
    }
    fn exec(&self, _vm: &VmId, _cmd: &[&str], _o: &ExecOptions) -> Result<ExecResult, VmError> {
        Ok(ExecResult {
            exit_code: 0,
            stdout: vec![],
            stderr: vec![],
        })
    }
    fn copy_to_vm(&self, _v: &VmId, _h: &std::path::Path, _g: &str) -> Result<(), VmError> {
        Ok(())
    }
    fn copy_from_vm(&self, _v: &VmId, _g: &str, _h: &std::path::Path) -> Result<(), VmError> {
        Ok(())
    }
    fn ssh_endpoint(&self, _v: &VmId) -> Result<SshEndpoint, VmError> {
        Err(VmError::NotAvailable(self.cloud_id))
    }
}

impl CloudOrchestrator for MockCloud {
    fn cloud_id(&self) -> &'static str {
        self.cloud_id
    }
    fn create_vm_with_bootstrap(
        &self,
        _opts: &VmCreateOptions,
        _b: &ah_cloud_bootstrap::BootstrapPayload,
        _tags: &BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        Err(VmError::NotAvailable(self.cloud_id))
    }

    fn list_tagged(&self, filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        self.calls.lock().unwrap().push("list_tagged".to_string());
        Ok(self
            .resources
            .lock()
            .unwrap()
            .iter()
            .filter(|r| filter.tags.iter().all(|(k, v)| r.tags.get(k) == Some(v)))
            .map(|r| TaggedResource {
                vm_id: r.vm_id.clone(),
                cloud_resource_uri: Some(format!("mock://{}/{}", self.cloud_id, r.vm_id)),
                state: r.state,
                tags: r.tags.clone(),
                session_group_id: None,
                created_at: None,
            })
            .collect())
    }
}

fn vm_info(id: &str, state: VmState) -> VmInfo {
    VmInfo {
        id: id.to_string(),
        name: id.to_string(),
        state,
        arch: Some("x86_64".to_string()),
        os: Some("linux".to_string()),
        ssh_endpoint: None,
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn orchestrators(cloud: Arc<MockCloud>) -> HashMap<String, Arc<dyn CloudOrchestrator>> {
    let mut m: HashMap<String, Arc<dyn CloudOrchestrator>> = HashMap::new();
    m.insert(cloud.cloud_id().to_string(), cloud);
    m
}

/// Advance the presence FSM at successively later instants; `keep_alive`
/// executors receive a heartbeat at each tick so they stay reattachable while
/// every other executor ages out to `Reaped`. (Mirrors the M9 salvage test.)
async fn advance_presence(
    registry: &ExecutorPresenceRegistry,
    base: Instant,
    reattach_window: Duration,
    keep_alive: &[&str],
) {
    for i in 1..=8 {
        let at = base + reattach_window * 2 * i;
        for exec in keep_alive {
            registry.record_heartbeat(exec, at).await;
        }
        registry.tick_all(at).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn intend_running_lease(
    store: &LeaseStore<'_>,
    org: &str,
    lease_id: &str,
    vm_id: &str,
    executor_id: &str,
    session_id: &str,
    orchestrator: &str,
) {
    store
        .intend(&IntendParams {
            lease_id: lease_id.to_string(),
            org_id: "tenant-1".to_string(),
            team_id: None,
            orchestrator: orchestrator.to_string(),
            lease_kind: LeaseKind::SessionInstance,
            session_id: Some(session_id.to_string()),
            session_group_id: None,
            shard_id: Some(shard_id_for(org, "session", "0")),
            region: Some("us-east-1".to_string()),
            attributes: None,
            expires_at: None,
        })
        .await
        .expect("intend");
    store.record_substrate_id(lease_id, Some(vm_id), None).await.expect("record id");
    store.mark_running(lease_id, Some(executor_id)).await.expect("mark running");
}

fn short_window_registry() -> Arc<ExecutorPresenceRegistry> {
    Arc::new(ExecutorPresenceRegistry::new(PresenceConfig {
        degraded_after: Duration::from_millis(40),
        lost_after: Duration::from_millis(80),
        reattach_window: Duration::from_millis(200),
    }))
}

fn live_requested() -> bool {
    std::env::var("AH_M12_RUN_LIVE")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false)
}

fn resource_guarded() -> bool {
    std::env::var("AH_TEST_RESOURCE_GUARD")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false)
}

/// Locate a real, runnable `ah` binary for the Linux-direct substrate (the
/// Linux-CI lane). The binary is a dynamically-linked native ELF whose
/// interpreter + `.so` closure live under the host's `/nix/store`, so it runs
/// inside an Incus container by sharing that store read-only (see
/// [`provision_ah_replica`]). That only works on [`SubstrateKind::LinuxNative`],
/// where `incus` runs on the same host that built the binary. On macOS-via-Tart
/// the guest is a different arch with no host `/nix/store`, so the rung keeps the
/// long-lived process stand-in (identical SIGKILL fidelity). Resolution:
/// `AH_M12_AH_BIN` → the workspace's `target/release/ah`.
fn real_ah_binary(sref: &dyn ah_m15_substrate::IncusSubstrate) -> Option<String> {
    if sref.kind() != ah_m15_substrate::SubstrateKind::LinuxNative {
        return None;
    }
    if let Ok(explicit) = std::env::var("AH_M12_AH_BIN") {
        if !explicit.is_empty() && std::path::Path::new(&explicit).is_file() {
            return Some(explicit);
        }
    }
    let candidate = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/release/ah")
        .canonicalize()
        .ok()?;
    candidate.is_file().then(|| candidate.to_string_lossy().into_owned())
}

/// Provision a REAL `ah server` replica in container `name`, writing its PID to
/// `/run/ah.pid`. When a real binary is available (Linux lane) this shares the
/// host `/nix/store` read-only so the native `ah` ELF resolves its interpreter +
/// `.so` closure, pushes the binary, and starts a genuine long-lived
/// `ah server start` access-point process (rest-server + ACP dispatch), verified
/// up before returning. Otherwise it falls back to a long-lived `sleep` stand-in
/// with identical process-death fidelity. Returns the workload label.
fn provision_ah_replica(
    sref: &dyn ah_m15_substrate::IncusSubstrate,
    ah_bin: Option<&str>,
    name: &str,
) -> Result<&'static str, String> {
    if let Some(ah_bin) = ah_bin {
        let dev = sref
            .incus_cli(&[
                "config",
                "device",
                "add",
                name,
                "nixstore",
                "disk",
                "source=/nix/store",
                "path=/nix/store",
                "readonly=true",
            ])
            .map_err(|e| format!("share /nix/store into {name}: {e}"))?;
        if !dev.ok() {
            return Err(format!(
                "incus config device add nixstore ({name}) failed (exit {}): {}",
                dev.exit_code,
                dev.stderr.trim()
            ));
        }
        let push = sref
            .incus_cli(&["file", "push", ah_bin, &format!("{name}/root/ah")])
            .map_err(|e| format!("push ah binary into {name}: {e}"))?;
        if !push.ok() {
            return Err(format!(
                "incus file push ah ({name}) failed (exit {}): {}",
                push.exit_code,
                push.stderr.trim()
            ));
        }
        // Each replica is a genuine `ah server start`. The two containers are
        // network-isolated (separate netns), so both bind the default port + a
        // container-local ACP UDS without clashing.
        let start = sref
            .exec_in_container(
                name,
                &[
                    "sh",
                    "-c",
                    "export AH_HOME=/tmp/ah-home; mkdir -p \"$AH_HOME\"; \
                     /root/ah server start --acp-uds /tmp/ah-acp.sock \
                       --acp-agent-cmd cat --acp-standard-agents false \
                       >/tmp/ah-server.log 2>&1 & \
                     echo $! > /run/ah.pid; \
                     sleep 4; \
                     if kill -0 \"$(cat /run/ah.pid)\" 2>/dev/null; then echo ah-server-alive; \
                     else echo ah-server-died; tail -20 /tmp/ah-server.log; fi",
                ],
            )
            .map_err(|e| format!("ah server spawn ({name}): {e}"))?;
        if !start.stdout.contains("ah-server-alive") {
            return Err(format!(
                "real `ah server` in {name} did not stay alive: {} / {}",
                start.stdout.trim(),
                start.stderr.trim()
            ));
        }
        return Ok("real `ah server` process (native binary + shared /nix/store)");
    }

    sref.exec_in_container(name, &["sh", "-c", "sleep 3600 & echo $! > /run/ah.pid"])
        .map_err(|e| format!("agent spawn ({name}): {e}"))?;
    Ok("long-lived process stand-in")
}

/// The live two-replica Incus cell rung. Boots the M15 substrate, launches two
/// **real `ah` server** replica containers (Linux lane; a stand-in on
/// macOS-Tart), GENUINELY `kill -9`s the shard-owner replica's `ah` process, and
/// asserts the peer replica survives — with mandatory teardown + a zero-residue
/// leak scan. Returns `Ok(true)` if the live rung actually ran, `Ok(false)` if it
/// was skipped (with a logged reason), `Err` on a genuine failure.
///
/// The takeover + dual-fence itself is proven by the gate's backbone above,
/// which runs the exact production [`crash_recovery_pass`] over the REAL durable
/// store (HA-Postgres when `DATABASE_URL` is set). Binding an in-container
/// replica's OWN crash-recovery loop to that shared Postgres is a product change
/// (the daemon runtime's loop is sqlite-per-replica by design — see
/// `crates/ah-cli/src/daemon/runtime.rs`) and is documented, not wired here.
async fn run_live_two_replica_cell(gate: &str) -> Result<bool, String> {
    use ah_m15_substrate::{DEFAULT_CONTAINER_IMAGE, TEST_PREFIX, detect};

    if !live_requested() {
        eprintln!(
            "[m12] SKIP {gate} live-cell rung — AH_M12_RUN_LIVE not set (the real-stores backbone \
             above already proved takeover+fence; set AH_M12_RUN_LIVE=1 on an Apple-Silicon macOS \
             host with tart, or a Linux host with incus, to boot the real two-replica cell)."
        );
        return Ok(false);
    }
    if resource_guarded() {
        eprintln!(
            "[m12] SKIP {gate} live-cell rung — AH_TEST_RESOURCE_GUARD=1 forbids booting a VM/container."
        );
        return Ok(false);
    }

    let mut substrate = match detect() {
        Ok(s) => s,
        Err(absent) => {
            eprintln!("[m12] SKIP {gate} live-cell rung — {}", absent.reason);
            return Ok(false);
        }
    };

    let owner = format!("{TEST_PREFIX}-m12-owner-{}", std::process::id());
    let peer = format!("{TEST_PREFIX}-m12-peer-{}", std::process::id());

    let outcome = (|| -> Result<(), String> {
        substrate.ensure_ready().map_err(|e| format!("ensure_ready: {e}"))?;
        let sref: &dyn ah_m15_substrate::IncusSubstrate = substrate.as_ref();
        let ah_bin = real_ah_binary(sref);

        // Two AH server replicas as two Incus containers.
        sref.launch_container(&owner, DEFAULT_CONTAINER_IMAGE)
            .map_err(|e| format!("launch owner: {e}"))?;
        sref.launch_container(&peer, DEFAULT_CONTAINER_IMAGE)
            .map_err(|e| format!("launch peer: {e}"))?;
        sref.wait_container_ready(&owner, Duration::from_secs(120))
            .map_err(|e| format!("owner ready: {e}"))?;
        sref.wait_container_ready(&peer, Duration::from_secs(120))
            .map_err(|e| format!("peer ready: {e}"))?;

        // Start the two REAL `ah server` replicas; then GENUINELY SIGKILL the
        // owner's process — the non-cooperative crash (no graceful successor / no
        // lease renewal).
        let owner_workload = provision_ah_replica(sref, ah_bin.as_deref(), &owner)?;
        let peer_workload = provision_ah_replica(sref, ah_bin.as_deref(), &peer)?;
        let kill = sref
            .exec_in_container(
                &owner,
                &["sh", "-c", "kill -9 $(cat /run/ah.pid); echo killed"],
            )
            .map_err(|e| format!("owner SIGKILL: {e}"))?;
        if !kill.stdout.contains("killed") {
            return Err(format!(
                "owner SIGKILL did not confirm: {}",
                kill.stdout.trim()
            ));
        }
        // The owner's process is genuinely gone.
        let dead = sref
            .exec_in_container(
                &owner,
                &[
                    "sh",
                    "-c",
                    "kill -0 $(cat /run/ah.pid) 2>/dev/null && echo alive || echo dead",
                ],
            )
            .map_err(|e| format!("owner liveness probe: {e}"))?;
        if !dead.stdout.contains("dead") {
            return Err(format!(
                "owner replica still alive after SIGKILL: {}",
                dead.stdout.trim()
            ));
        }
        // The peer replica must still be alive and serving after the owner's crash
        // (it is the replica that takes over the shard on lease expiry).
        let alive = sref
            .exec_in_container(
                &peer,
                &["sh", "-c", "kill -0 $(cat /run/ah.pid) && echo peer-alive"],
            )
            .map_err(|e| format!("peer liveness: {e}"))?;
        if !alive.stdout.contains("peer-alive") {
            return Err("peer replica did not survive the owner crash".to_string());
        }
        eprintln!(
            "[m12] {gate} live-cell: SIGKILLed shard-owner replica ({owner}, {owner_workload}); \
             peer replica ({peer}, {peer_workload}) survived — takeover+dual-fence is exercised by \
             the real-stores backbone above (the REAL durable store the property is proven on)."
        );
        Ok(())
    })();

    // TEARDOWN — mandatory on both paths.
    let _ = substrate.destroy_container(&owner);
    let _ = substrate.destroy_container(&peer);
    let _ = substrate.teardown();

    // Zero-residue leak scan.
    if let Ok(leaks) = substrate.leak_scan() {
        if !leaks.is_empty() {
            let _ = substrate.teardown();
            return Err(format!(
                "leaked harness containers after teardown: {leaks:?}"
            ));
        }
    }

    outcome.map(|()| true)
}

// ---------------------------------------------------------------------------
// M12 gate 1: e2e_noncoop_crash_two_replica_takeover_and_fence_cell
// ---------------------------------------------------------------------------

/// SIGKILLing the shard owner leads a peer to take over on lease expiry (via the
/// LIVE crash-recovery loop) and the revived owner's operations are rejected as
/// stale by BOTH the real `ExecutorEpochStore` (server level) AND the real
/// `SessionEpochStore` (session level) — no split-brain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::file_serial(noncoop_crash_two_replica_m12)]
async fn e2e_noncoop_crash_two_replica_takeover_and_fence_cell() {
    // The backbone runs against REAL Postgres when DATABASE_URL names one (the
    // "HA-Postgres" half of the §9 cell), else in-memory sqlite. All DB-keyed ids
    // are namespaced with a process-unique suffix so both gates can share one
    // Postgres database without colliding.
    let db = open_db().await;
    let pool: AnyPool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");
    let registry = short_window_registry();

    let sfx = uniq();
    let cell = format!("cell-m12-{sfx}");
    let org = format!("org-{sfx}");
    let owner_node = format!("owner-crashed-{sfx}");
    let peer_node = format!("peer-new-owner-{sfx}");
    let session = format!("sess-crash-{sfx}");
    let lease = format!("lease-crash-{sfx}");

    // --- Two replicas share one durable DB; the owner holds the session shard. ---
    let sid = shard_id_for(&org, "session", "0");
    let nodes = ServerNodeStore::new(&pool);
    nodes.register(&owner_node, "v1", &format!("e-crashed-{sfx}")).await.unwrap();
    nodes.register(&peer_node, "v1", &format!("e-new-{sfx}")).await.unwrap();
    let shards = ShardStore::new(&pool);
    shards.ensure(&cell, &sid, &org, "0").await.unwrap();
    let owner_claim = shards.claim(&cell, &sid, &owner_node, 300).await.unwrap();
    assert!(owner_claim.claimed);
    let owner_epoch = owner_claim.epoch;

    // The executor accepted the owner's shard epoch before the crash (the
    // server-level high-water mark the executor fence enforces).
    let exec_epochs = ExecutorEpochStore::new(&pool);
    assert!(matches!(
        exec_epochs.check_and_record(&cell, &sid, owner_epoch).await.unwrap(),
        EpochCheck::Accepted
    ));

    // --- One in-flight cloud session owned by the crashed server. Its agent is
    //     unreachable after the crash → it will be recovered (reaped) + fenced. --
    intend_running_lease(&store, &org, &lease, "vm-1", "exec-1", &session, "aws-ec2").await;
    cloud.seed_tagged("vm-1", &lease, VmState::Running);
    // The session ran at the initial epoch before the crash.
    assert_eq!(
        SessionEpochStore::new(&pool).current(&session).await.unwrap(),
        SessionEpoch::INITIAL
    );

    // The executor is enrolled, then goes SILENT after the crash (SIGKILL: the
    // owner never renews and the agent stops heartbeating). Age it to Reaped.
    let t0 = Instant::now();
    registry.register("exec-1", "vm-1", t0).await;
    advance_presence(&registry, t0, registry.cfg().reattach_window, &[]).await;

    // --- SIGKILL the shard OWNER: model the non-cooperative crash by expiring its
    //     shard lease in DB time (a real kill -9 leaves exactly this — no renewal,
    //     no published successor). ---
    shards.set_deadline_for_test(&cell, &sid, -30).await.unwrap();
    // Let the real wall-clock pass the salvage window so a silent executor reads
    // not-live.
    tokio::time::sleep(Duration::from_millis(600)).await;

    // --- The PEER runs the LIVE crash-recovery loop (the exact daemon wiring). --
    let default_salvage = registry.cfg().reattach_window;
    let report = crash_recovery_pass(
        &pool,
        &cell,
        &peer_node,
        DEPLOYMENT,
        DeploymentMode::SingleUser,
        registry.clone(),
        orchestrators(cloud.clone()),
        300,
        default_salvage,
    )
    .await;

    // The peer took over the crashed owner's shard and bumped the epoch.
    assert!(
        report.shards_taken_over.contains(&sid),
        "the peer must take over the crashed owner's shard; report={report:?}"
    );
    let new_epoch = shards.current_epoch(&cell, &sid).await.unwrap().unwrap();
    assert_eq!(new_epoch, owner_epoch + 1, "takeover bumps the shard epoch");
    let shard_now = shards.get(&cell, &sid).await.unwrap().unwrap();
    assert_eq!(
        shard_now.owner_node.as_deref(),
        Some(peer_node.as_str()),
        "the peer now owns the shard"
    );

    // The unreachable agent was recovered (reaped) and its session fenced.
    assert!(
        report.recovered_leases.contains(&lease),
        "the unreachable agent must be recovered; report={report:?}"
    );
    assert!(
        report.sessions_fenced.contains(&session),
        "the recovered session must be fenced (durable epoch bumped); report={report:?}"
    );

    // --- FENCE PROOF (no split-brain). The executor accepts the NEW owner's
    //     higher epoch (it reconnected to the peer), then the REVIVED old owner
    //     tries to act at its OLD epoch. ---
    assert!(matches!(
        exec_epochs.check_and_record(&cell, &sid, new_epoch).await.unwrap(),
        EpochCheck::Accepted
    ));

    // (1) Server-level fence: the revived owner's RPC at the OLD shard epoch is
    //     REJECTED by the real ExecutorEpochStore.
    match exec_epochs.check_and_record(&cell, &sid, owner_epoch).await.unwrap() {
        EpochCheck::Rejected { highest_accepted } => {
            assert_eq!(
                highest_accepted, new_epoch,
                "the executor rejects the revived owner against the new owner's epoch"
            );
        }
        EpochCheck::Accepted => panic!("the revived owner's stale-epoch RPC MUST be rejected"),
    }

    // (2) Session-level fence: the revived owner's session output at the OLD
    //     session epoch is REJECTED by the real SessionEpochStore (the loop's
    //     RestartCoordinator fence bumped the mark above INITIAL).
    let sess_epochs = SessionEpochStore::new(&pool);
    let bumped = sess_epochs.current(&session).await.unwrap();
    assert!(
        bumped > SessionEpoch::INITIAL,
        "the recovered session's durable epoch was bumped by the fence"
    );
    match sess_epochs.admit(&session, SessionEpoch::INITIAL).await.unwrap() {
        FenceDecision::RejectedStale {
            highest_accepted, ..
        } => {
            assert_eq!(
                highest_accepted, bumped,
                "the revived owner's stale-epoch session output is rejected at the new mark"
            );
        }
        other => panic!("the revived owner's stale session output MUST be rejected, got {other:?}"),
    }
    // The replacement's output at the bumped epoch is admitted.
    assert!(sess_epochs.admit(&session, bumped).await.unwrap().is_admitted());

    // The recovered agent's abandoned resource is gone (confirmed via the real
    // reconcile/reap path the loop drove).
    assert!(
        !cloud.present("vm-1"),
        "the recovered agent's resource is deleted"
    );
    assert!(cloud.calls().iter().any(|c| c == "delete_vm:vm-1"));
    assert_eq!(
        store.get(&lease).await.unwrap().unwrap().state,
        LeaseState::Terminated,
    );

    eprintln!(
        "[m12] PASS e2e_noncoop_crash_two_replica_takeover_and_fence_cell ({} backbone: \
         peer took over shard epoch {owner_epoch}->{new_epoch}, revived owner fenced at BOTH the \
         executor-epoch and session-epoch stores)",
        if using_postgres() {
            "REAL HA-Postgres"
        } else {
            "in-memory-sqlite real-stores"
        }
    );

    // --- Optional live two-replica Incus cell rung (env-gated). ---
    match run_live_two_replica_cell("e2e_noncoop_crash_two_replica_takeover_and_fence_cell").await {
        Ok(true) => eprintln!("[m12] PASS live two-replica Incus cell rung (real SIGKILL)"),
        Ok(false) => {}
        Err(e) => panic!("M12 live two-replica cell rung failed: {e}"),
    }
}

// ---------------------------------------------------------------------------
// M12 gate 2: e2e_noncoop_crash_salvages_reconnecting_agents_live_cell
// ---------------------------------------------------------------------------

/// After the non-cooperative crash takeover (via the LIVE crash-recovery loop),
/// an agent that re-heartbeats within the salvage window is re-adopted (renewed,
/// NOT reaped) while one still unreachable past it is recovered (reaped + fenced).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::file_serial(noncoop_crash_two_replica_m12)]
async fn e2e_noncoop_crash_salvages_reconnecting_agents_live_cell() {
    let db = open_db().await;
    let pool: AnyPool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");
    let registry = short_window_registry();

    let sfx = uniq();
    let cell = format!("cell-m12-{sfx}");
    let org = format!("org-{sfx}");
    let owner_node = format!("owner-crashed-{sfx}");
    let peer_node = format!("peer-new-owner-{sfx}");
    let session_a = format!("sess-A-{sfx}");
    let session_b = format!("sess-B-{sfx}");
    let lease_a = format!("lease-salvage-A-{sfx}");
    let lease_b = format!("lease-recover-B-{sfx}");

    // Agent A re-heartbeats within the salvage window → SALVAGED (re-adopted).
    // Agent B never returns → RECOVERED (reaped) via the §8 path.
    intend_running_lease(
        &store, &org, &lease_a, "vm-A", "exec-A", &session_a, "aws-ec2",
    )
    .await;
    intend_running_lease(
        &store, &org, &lease_b, "vm-B", "exec-B", &session_b, "aws-ec2",
    )
    .await;
    cloud.seed_tagged("vm-A", &lease_a, VmState::Running);
    cloud.seed_tagged("vm-B", &lease_b, VmState::Running);

    // The crashed owner held the session shard; register + expire it in DB time.
    let sid = shard_id_for(&org, "session", "0");
    let nodes = ServerNodeStore::new(&pool);
    nodes.register(&owner_node, "v1", &format!("e-crashed-{sfx}")).await.unwrap();
    nodes.register(&peer_node, "v1", &format!("e-new-{sfx}")).await.unwrap();
    let shards = ShardStore::new(&pool);
    shards.ensure(&cell, &sid, &org, "0").await.unwrap();
    let owner_claim = shards.claim(&cell, &sid, &owner_node, 300).await.unwrap();
    assert!(owner_claim.claimed);
    shards.set_deadline_for_test(&cell, &sid, -30).await.unwrap();

    // After the crash: agent A keeps reconnecting (heartbeats), agent B stays
    // silent and the FSM ticks it toward Reaped.
    let t0 = Instant::now();
    registry.register("exec-A", "vm-A", t0).await;
    registry.register("exec-B", "vm-B", t0).await;
    advance_presence(&registry, t0, registry.cfg().reattach_window, &["exec-A"]).await;

    // Real wall-clock passes the salvage window; then A re-heartbeats (the salvage
    // signal), B does not.
    tokio::time::sleep(Duration::from_millis(600)).await;
    registry.record_heartbeat("exec-A", Instant::now()).await;

    // The PEER runs the LIVE crash-recovery loop.
    let default_salvage = registry.cfg().reattach_window;
    let report = crash_recovery_pass(
        &pool,
        &cell,
        &peer_node,
        DEPLOYMENT,
        DeploymentMode::SingleUser,
        registry.clone(),
        orchestrators(cloud.clone()),
        300,
        default_salvage,
    )
    .await;

    assert!(
        report.shards_taken_over.contains(&sid),
        "peer takes over the crashed shard"
    );
    assert_eq!(report.salvage_window_secs, Some(default_salvage.as_secs()));

    // Agent A is SALVAGED — re-adopted (renewed), NOT reaped; its resource lives.
    assert!(
        report.salvaged_leases.contains(&lease_a),
        "the reconnecting agent must be salvaged (renewed); report={report:?}"
    );
    assert!(
        !report.recovered_leases.contains(&lease_a),
        "the reconnecting agent must NOT be recovered; report={report:?}"
    );
    assert!(
        cloud.present("vm-A"),
        "the salvaged agent's resource survives"
    );
    assert!(!cloud.calls().iter().any(|c| c == "delete_vm:vm-A"));
    assert_eq!(
        store.get(&lease_a).await.unwrap().unwrap().state,
        LeaseState::Running
    );
    // A salvaged (still-live) session is NOT fenced.
    assert!(
        !report.sessions_fenced.contains(&session_a),
        "a salvaged session must not be fenced; report={report:?}"
    );

    // Agent B is RECOVERED — reaped past the window + its session fenced.
    assert!(
        report.recovered_leases.contains(&lease_b),
        "the still-unreachable agent must be recovered (reaped); report={report:?}"
    );
    assert!(report.sessions_fenced.contains(&session_b));
    assert!(
        !cloud.present("vm-B"),
        "the recovered agent's abandoned resource is deleted"
    );
    assert_eq!(
        store.get(&lease_b).await.unwrap().unwrap().state,
        LeaseState::Terminated
    );

    eprintln!(
        "[m12] PASS e2e_noncoop_crash_salvages_reconnecting_agents_live_cell ({} backbone: \
         reconnecting agent re-adopted, silent agent recovered+fenced)",
        if using_postgres() {
            "REAL HA-Postgres"
        } else {
            "in-memory-sqlite real-stores"
        }
    );

    // --- Optional live two-replica Incus cell rung (env-gated). ---
    match run_live_two_replica_cell("e2e_noncoop_crash_salvages_reconnecting_agents_live_cell")
        .await
    {
        Ok(true) => eprintln!("[m12] PASS live two-replica Incus cell rung (real SIGKILL)"),
        Ok(false) => {}
        Err(e) => panic!("M12 live two-replica cell rung failed: {e}"),
    }
}

/// FHA-M8 (G5), FHA-AREQ8: crash recovery's reconcile carries the term of
/// crash recovery's singleton lease. A replica whose term a peer superseded
/// still takes the crashed shard over (that claim is fenced by the shard epoch
/// it bumps), but its reconcile takes no effect: the crashed owner's resource
/// stays for the current holder. Fails if the pass reaps under a stale term.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::file_serial(noncoop_crash_two_replica_m12)]
async fn a_crash_recovery_pass_under_a_superseded_term_reaps_nothing() {
    use ah_local_db::SingletonLeaseStore;

    let db = open_db().await;
    let pool: AnyPool = db.pool().clone();
    let store = LeaseStore::new(&pool);
    let cloud = MockCloud::new("aws-ec2");
    let registry = short_window_registry();

    let sfx = uniq();
    let cell = format!("cell-m12-fence-{sfx}");
    let org = format!("org-fence-{sfx}");
    let owner_node = format!("owner-crashed-{sfx}");
    let peer_node = format!("peer-stale-{sfx}");
    let session = format!("sess-fence-{sfx}");
    let lease = format!("lease-fence-{sfx}");
    let job = format!("crash-recovery-{sfx}");

    let sid = shard_id_for(&org, "session", "0");
    let nodes = ServerNodeStore::new(&pool);
    nodes.register(&owner_node, "v1", &format!("e-crashed-{sfx}")).await.unwrap();
    nodes.register(&peer_node, "v1", &format!("e-peer-{sfx}")).await.unwrap();
    let shards = ShardStore::new(&pool);
    shards.ensure(&cell, &sid, &org, "0").await.unwrap();
    assert!(shards.claim(&cell, &sid, &owner_node, 300).await.unwrap().claimed);
    intend_running_lease(&store, &org, &lease, "vm-1", "exec-1", &session, "aws-ec2").await;
    cloud.seed_tagged("vm-1", &lease, VmState::Running);
    let t0 = Instant::now();
    registry.register("exec-1", "vm-1", t0).await;
    advance_presence(&registry, t0, registry.cfg().reattach_window, &[]).await;
    shards.set_deadline_for_test(&cell, &sid, -30).await.unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;

    // The peer held crash recovery's lease, then lost it to another replica.
    let leases = SingletonLeaseStore::new(&pool, DEPLOYMENT);
    let stale_term = leases.claim(&job, &peer_node, 30).await.unwrap().expect("peer holds");
    assert!(leases.release(&job, &peer_node, stale_term).await.unwrap());
    leases
        .claim(&job, "someone-else", 30)
        .await
        .unwrap()
        .expect("another replica holds");

    let job: &'static str = Box::leak(job.into_boxed_str());
    let report = crash_recovery_pass_as(
        &pool,
        &cell,
        &peer_node,
        DEPLOYMENT,
        DeploymentMode::SingleUser,
        registry.clone(),
        orchestrators(cloud.clone()),
        300,
        registry.cfg().reattach_window,
        Some(CrashRecoveryFence {
            job,
            leases,
            term: stale_term,
        }),
    )
    .await;
    assert!(report.shards_taken_over.contains(&sid), "report={report:?}");
    assert!(report.recovered_leases.is_empty(), "report={report:?}");
    assert!(cloud.present("vm-1"), "the stale holder reaped nothing");
    assert!(
        !cloud.calls().iter().any(|c| c.starts_with("delete_vm")),
        "calls={:?}",
        cloud.calls()
    );
}
