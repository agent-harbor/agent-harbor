// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AH6: the `cloud-vm` substrate of direct sandbox jobs.
//!
//! Spec: `specs/REST-Service/Direct-Sandbox-Launch.md` § "The `cloud-vm`
//! substrate (AH6)". A job is one cloud instance, created for the job and
//! terminated with it. The substrate binds every job to the resource
//! management the daemon already runs for cloud sessions
//! (`specs/Task-Resource-Management.md`, `specs/Durable-Execution-State-and-HA.md`):
//!
//! - the **instance lease** (`instance_leases`, lease id = job id) is committed
//!   before the provider create (R1/I1), receives the instance id as soon as it
//!   is known (R2), and is moved to `terminated` only once an inventory no
//!   longer lists the instance (I3);
//! - every instance and its volumes carry `ah-owner`, `ah-lease-id`,
//!   `ah-job-id`, `ah-server-id` and `ah-expires-at` (R3/I2), so the lease
//!   reconciler, a cleanup token, and the stateless expiry reaper
//!   ([`reap_expired`], `ah gc cloud-vms`) can each find it alone;
//! - the lease reconciler decides "live owner" for these leases through
//!   [`SandboxJobLiveness`]: a lease is live exactly while the job ledger has
//!   the job non-terminal.
//!
//! The substrate knows nothing about what the job's command is for.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource, UserDataLaunch};
use ah_local_db::{
    AH_LEASE_TAG, AH_OWNER_TAG, AnyPool, InstanceLease, IntendParams, LeaseError, LeaseKind,
    LeaseStore, lease_tags,
};
use ah_rest_api_contract::sandbox_jobs::{SandboxCleanupOutcome, SandboxSubstrate};
use ah_rest_server::sandbox_jobs::{JobControl, JobExit, SpawnSpec, SpawnedJob, SubstrateBackend};
use ah_vm::{VmCreateOptions, VmError, VmState};
use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use base64::Engine as _;
use tracing::{info, warn};

/// Tracing target for every cloud-vm lifecycle event, including the
/// divergence alerts the spec names.
pub const LOG_TARGET: &str = "ah::sandbox_jobs::cloud_vm";

/// Tag: the job id.
pub const TAG_JOB_ID: &str = "ah-job-id";
/// Tag: the issuing server's id.
pub const TAG_SERVER_ID: &str = "ah-server-id";
/// Tag: the job's `expiresAt`, Unix seconds.
pub const TAG_EXPIRES_AT: &str = "ah-expires-at";
/// Lease `attributes` key marking a sandbox-job lease (value: the job id).
pub const LEASE_ATTR_SANDBOX_JOB: &str = "sandboxJobId";

/// Reserved tag keys a caller label can never override.
const RESERVED_TAGS: &[&str] = &[
    AH_OWNER_TAG,
    AH_LEASE_TAG,
    TAG_JOB_ID,
    TAG_SERVER_ID,
    TAG_EXPIRES_AT,
    "Name",
    "ah-vm-id",
];

/// Environment-derived configuration (spec § Configuration).
#[derive(Debug, Clone)]
pub struct CloudVmConfig {
    /// Cloud orchestrator id (`aws-ec2`, …).
    pub orchestrator_id: String,
    /// Default image for jobs that do not name one.
    pub default_image: String,
    /// `ah-owner` value (`AH_DEPLOYMENT_ID`).
    pub deployment_id: String,
    /// Operator's description of the independent expiry reaper.
    pub expiry_reaper: String,
    /// How often a running job's instance is inventoried.
    pub poll_interval: Duration,
    /// How long a teardown waits for the provider to confirm the instance gone.
    pub confirm_timeout: Duration,
}

/// Env: orchestrator id.
pub const ENV_ORCHESTRATOR: &str = "AH_SANDBOX_CLOUD_VM_ORCHESTRATOR";
/// Env: default image.
pub const ENV_IMAGE: &str = "AH_SANDBOX_CLOUD_VM_IMAGE";
/// Env: independent expiry reaper declaration.
pub const ENV_EXPIRY_REAPER: &str = "AH_SANDBOX_CLOUD_VM_EXPIRY_REAPER";
/// Env: instance poll interval, seconds (default 15).
pub const ENV_POLL_SECS: &str = "AH_SANDBOX_CLOUD_VM_POLL_SECS";
/// Env: teardown confirm timeout, seconds (default 300).
pub const ENV_CONFIRM_SECS: &str = "AH_SANDBOX_CLOUD_VM_CONFIRM_TIMEOUT_SECS";

/// The deployment id every AH-created cloud resource is stamped with.
pub fn deployment_id_from_env() -> String {
    ah_domain_types::replica_ids::deployment_id_from_env()
}

fn env_secs(key: &str, default: u64) -> Duration {
    Duration::from_secs(
        std::env::var(key)
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|s| *s > 0)
            .unwrap_or(default),
    )
}

impl CloudVmConfig {
    /// `Ok(None)`: the substrate is not configured. `Err(reason)`: it is
    /// configured incompletely and must stay unavailable, with this reason.
    pub fn from_env() -> std::result::Result<Option<Self>, String> {
        let get = |k: &str| std::env::var(k).ok().filter(|s| !s.trim().is_empty());
        let Some(orchestrator_id) = get(ENV_ORCHESTRATOR) else {
            return Ok(None);
        };
        let Some(default_image) = get(ENV_IMAGE) else {
            return Err(format!("{ENV_IMAGE} is not set"));
        };
        let Some(expiry_reaper) = get(ENV_EXPIRY_REAPER) else {
            return Err(format!(
                "{ENV_EXPIRY_REAPER} is not set: a cloud-vm instance must be bounded by a reaper \
                 that survives this server (e.g. a timer running `ah gc cloud-vms --apply`)"
            ));
        };
        Ok(Some(Self {
            orchestrator_id,
            default_image,
            deployment_id: deployment_id_from_env(),
            expiry_reaper,
            poll_interval: env_secs(ENV_POLL_SECS, 15),
            confirm_timeout: env_secs(ENV_CONFIRM_SECS, 300),
        }))
    }
}

/// Run a blocking orchestrator call off the async runtime.
async fn blocking<T, F>(f: F) -> std::result::Result<T, VmError>
where
    T: Send + 'static,
    F: FnOnce() -> std::result::Result<T, VmError> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| Err(VmError::OperationFailed(format!("orchestrator task: {e}"))))
}

/// POSIX single-quote a string.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn valid_env_key(k: &str) -> bool {
    let mut chars = k.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Render the first-boot script (spec § Payload): arm the in-guest expiry
/// power-off, run the command with the job's stdin and environment, then power
/// the instance off (which terminates it).
pub fn render_user_data(spec: &SpawnSpec, now: chrono::DateTime<chrono::Utc>) -> Result<String> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let remaining = (spec.expires_at - now).num_seconds().max(60);
    let minutes = (remaining + 59) / 60;
    let mut s = String::new();
    s.push_str("#!/bin/sh\n");
    s.push_str(&format!(
        "# Agent Harbor sandbox job {} (cloud-vm substrate)\n",
        spec.job_id
    ));
    s.push_str("# In-guest expiry: power off (= terminate) at the job's expiresAt.\n");
    s.push_str(&format!(
        "shutdown -P +{minutes} >/dev/null 2>&1 || (sleep {remaining} && poweroff -f) &\n"
    ));
    s.push_str("ah_job_dir=/var/lib/ah-sandbox-job\nmkdir -p \"$ah_job_dir\" && chmod 700 \"$ah_job_dir\"\n");
    match &spec.stdin {
        Some(stdin) => s.push_str(&format!(
            "printf '%s' {} | base64 -d > \"$ah_job_dir/stdin\"\n",
            sh_quote(&b64.encode(stdin.as_bytes()))
        )),
        None => s.push_str(": > \"$ah_job_dir/stdin\"\n"),
    }
    s.push_str("(\n");
    for (k, v) in &spec.request_env {
        if !valid_env_key(k) {
            bail!("environment variable name '{k}' cannot be exported to a cloud-vm job");
        }
        s.push_str(&format!("  export {k}={}\n", sh_quote(v)));
    }
    s.push_str("  cd \"$ah_job_dir\" || exit 1\n");
    let argv: Vec<String> = spec.command.iter().map(|a| sh_quote(a)).collect();
    s.push_str(&format!(
        "  exec {} < \"$ah_job_dir/stdin\"\n",
        argv.join(" ")
    ));
    s.push_str(")\n");
    s.push_str(
        "echo \"ah-sandbox-job: command exited with status $?\" >/dev/console 2>/dev/null\n",
    );
    s.push_str("poweroff || shutdown -P now\n");
    Ok(s)
}

/// The full tag map stamped on a job's instance and volumes.
pub fn job_tags(deployment_id: &str, spec: &SpawnSpec) -> BTreeMap<String, String> {
    let labels = spec
        .labels
        .iter()
        .filter(|(k, _)| !RESERVED_TAGS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()));
    let mut extra: BTreeMap<String, String> = labels.collect();
    extra.insert(TAG_JOB_ID.into(), spec.job_id.clone());
    extra.insert(TAG_SERVER_ID.into(), spec.server_id.clone());
    extra.insert(
        TAG_EXPIRES_AT.into(),
        spec.expires_at.timestamp().to_string(),
    );
    lease_tags(deployment_id, &spec.job_id, extra)
}

/// Shared state of the backend and its job handles.
struct Shared {
    cfg: CloudVmConfig,
    orch: Arc<dyn CloudOrchestrator>,
    pool: AnyPool,
}

impl Shared {
    /// Instances of `job_id` issued by `server_id` (the token-reuse guard: an
    /// instance carrying another server's id is never ours to terminate).
    async fn job_instances(
        &self,
        job_id: &str,
        server_id: &str,
    ) -> std::result::Result<Vec<TaggedResource>, VmError> {
        let mut tags = BTreeMap::new();
        tags.insert(AH_OWNER_TAG.to_string(), self.cfg.deployment_id.clone());
        tags.insert(TAG_JOB_ID.to_string(), job_id.to_string());
        let orch = self.orch.clone();
        let found = blocking(move || orch.list_tagged(&ListFilter { tags })).await?;
        Ok(found
            .into_iter()
            .filter(|r| r.tags.get(TAG_SERVER_ID).map(String::as_str) == Some(server_id))
            .collect())
    }

    /// Spec § Teardown: durable `desired=terminated`, terminate every instance
    /// of the job, then confirm with an inventory before marking the lease
    /// terminated. Returns whether anything was found to terminate, or an
    /// error when the provider could not confirm the instance gone (the lease
    /// keeps `desired=terminated`, so the reconciler finishes it).
    async fn terminate_job(
        &self,
        job_id: &str,
        server_id: &str,
        known_vm_id: Option<&str>,
    ) -> Result<bool> {
        let lease_id = job_id;
        let store = LeaseStore::new(&self.pool);
        match store.mark_desired_terminated(lease_id).await {
            Ok(()) | Err(LeaseError::NotFound(_)) => {}
            Err(e) => {
                warn!(target: LOG_TARGET, job_id, error = %e, "could not record desired=terminated")
            }
        }
        let lease_vm = match store.get(lease_id).await {
            Ok(Some(l)) => l.vm_id.filter(|v| !v.is_empty()),
            _ => None,
        };
        let mut targets: Vec<String> = known_vm_id.map(str::to_string).into_iter().collect();
        targets.extend(lease_vm);
        let listed = self.job_instances(job_id, server_id).await;
        match &listed {
            Ok(found) => targets.extend(found.iter().map(|r| r.vm_id.clone())),
            Err(e) => {
                warn!(target: LOG_TARGET, job_id, error = %e, "inventory failed during teardown")
            }
        }
        targets.sort();
        targets.dedup();
        let had_any = !targets.is_empty();
        for vm in &targets {
            let orch = self.orch.clone();
            let id = vm.clone();
            match blocking(move || orch.delete_vm(&id, true)).await {
                Ok(()) | Err(VmError::NotFound(_)) => {
                    info!(target: LOG_TARGET, job_id, vm_id = %vm, "terminate issued");
                }
                Err(e) => {
                    warn!(target: LOG_TARGET, job_id, vm_id = %vm, error = %e, "terminate failed")
                }
            }
        }
        // Confirm gone (I3) by inventory, bounded.
        let deadline = Instant::now() + self.cfg.confirm_timeout;
        loop {
            match self.job_instances(job_id, server_id).await {
                Ok(found) if found.is_empty() => break,
                Ok(found) => {
                    if Instant::now() >= deadline {
                        bail!(
                            "provider still lists {} instance(s) of job {job_id} after terminate",
                            found.len()
                        );
                    }
                }
                Err(e) => {
                    if Instant::now() >= deadline {
                        return Err(anyhow!(e)).context("confirming the job's instances gone");
                    }
                }
            }
            tokio::time::sleep(self.cfg.poll_interval.min(Duration::from_secs(2))).await;
        }
        match store.mark_terminated(lease_id, true).await {
            Ok(()) | Err(LeaseError::NotFound(_)) => {}
            Err(e) => {
                warn!(target: LOG_TARGET, job_id, error = %e, "could not mark the lease terminated")
            }
        }
        Ok(had_any)
    }
}

/// The `cloud-vm` [`SubstrateBackend`].
pub struct CloudVmSubstrateBackend {
    shared: Arc<Shared>,
}

impl CloudVmSubstrateBackend {
    /// Build from configuration, an orchestrator and the daemon's lease DB.
    pub fn new(cfg: CloudVmConfig, orch: Arc<dyn CloudOrchestrator>, pool: AnyPool) -> Self {
        Self {
            shared: Arc::new(Shared { cfg, orch, pool }),
        }
    }
}

struct CloudVmJob {
    shared: Arc<Shared>,
    job_id: String,
    server_id: String,
    vm_id: String,
    stop: tokio::sync::watch::Sender<bool>,
}

#[async_trait]
impl JobControl for CloudVmJob {
    async fn terminate(&self, _grace: Duration) {
        let _ = self.stop.send(true);
        if let Err(e) = self
            .shared
            .terminate_job(&self.job_id, &self.server_id, Some(&self.vm_id))
            .await
        {
            warn!(
                target: LOG_TARGET,
                job_id = %self.job_id,
                error = %format!("{e:#}"),
                "DIVERGENCE: instance not confirmed gone; the lease reconciler will finish it"
            );
        }
    }
}

#[async_trait]
impl SubstrateBackend for CloudVmSubstrateBackend {
    fn substrate(&self) -> SandboxSubstrate {
        SandboxSubstrate::CloudVm
    }

    fn isolation(&self) -> Vec<String> {
        vec!["dedicated-instance".into()]
    }

    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnedJob> {
        let shared = self.shared.clone();
        let cfg = &shared.cfg;
        let user_data = render_user_data(&spec, chrono::Utc::now())?;
        let tags = job_tags(&cfg.deployment_id, &spec);
        let image = spec
            .image
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| cfg.default_image.clone());

        // R1/I1: the lease is durable before the provider is called.
        let store = LeaseStore::new(&shared.pool);
        store
            .intend(&IntendParams {
                lease_id: spec.job_id.clone(),
                org_id: spec.tenant.clone(),
                team_id: None,
                orchestrator: cfg.orchestrator_id.clone(),
                lease_kind: LeaseKind::SessionInstance,
                session_id: Some(spec.job_id.clone()),
                session_group_id: None,
                shard_id: None,
                region: None,
                attributes: Some(
                    serde_json::json!({ LEASE_ATTR_SANDBOX_JOB: spec.job_id }).to_string(),
                ),
                expires_at: None,
            })
            .await
            .context("recording the instance lease before the provider create")?;

        let launch = UserDataLaunch {
            user_data,
            flavor: spec.flavor.clone().filter(|s| !s.is_empty()),
            terminate_on_guest_shutdown: true,
        };
        let orch = shared.orch.clone();
        let token = spec.job_id.clone();
        let name = format!("ah-{}", spec.job_id);
        let create_tags = tags.clone();
        let created = blocking(move || {
            let opts = VmCreateOptions {
                name: Some(&name),
                image: &image,
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: vec![],
                ssh_user: None,
                cloud_init: None,
            };
            orch.create_vm_with_user_data(&opts, &launch, &create_tags, &token)
        })
        .await;
        let vm_id = match created {
            Ok(id) => id,
            Err(e) => {
                // The outcome may be uncertain (a lost response): sweep by tag
                // before reporting the failure, so nothing is left behind.
                if let Err(te) = shared.terminate_job(&spec.job_id, &spec.server_id, None).await {
                    warn!(target: LOG_TARGET, job_id = %spec.job_id, error = %format!("{te:#}"), "post-failure sweep incomplete; the reconciler finishes it");
                }
                return Err(anyhow!(e)).context("cloud-vm create failed");
            }
        };
        // R2: write the identity back as soon as it is known.
        if let Err(e) = store.record_substrate_id(&spec.job_id, Some(&vm_id), None).await {
            warn!(target: LOG_TARGET, job_id = %spec.job_id, error = %e, "could not record the instance id (the tags still identify it)");
        }
        let _ = store.mark_running(&spec.job_id, None).await;
        info!(target: LOG_TARGET, job_id = %spec.job_id, vm_id = %vm_id, "cloud-vm job instance created");

        let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
        let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
        let poll = shared.clone();
        let job_id = spec.job_id.clone();
        let server_id = spec.server_id.clone();
        let poll_vm = vm_id.clone();
        tokio::spawn(async move {
            let mut absent = 0u32;
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => return,
                    _ = tokio::time::sleep(poll.cfg.poll_interval) => {}
                }
                if *stop_rx.borrow() {
                    return;
                }
                let powered_off = match poll.job_instances(&job_id, &server_id).await {
                    Ok(found) if found.is_empty() => {
                        absent += 1;
                        absent >= 2
                    }
                    Ok(found) => {
                        absent = 0;
                        found.iter().all(|r| matches!(r.state, VmState::Stopped))
                    }
                    Err(e) => {
                        warn!(target: LOG_TARGET, job_id = %job_id, error = %e, "instance inventory failed; retrying");
                        false
                    }
                };
                if powered_off {
                    // R2: free on completion (terminate a merely-stopped instance too).
                    if let Err(e) = poll.terminate_job(&job_id, &server_id, Some(&poll_vm)).await {
                        warn!(target: LOG_TARGET, job_id = %job_id, error = %format!("{e:#}"), "DIVERGENCE: finished job's instance not confirmed gone");
                    }
                    let _ = exit_tx.send(JobExit {
                        exit_code: None,
                        detail: Some("the instance powered off".into()),
                        command: None,
                    });
                    return;
                }
            }
        });

        let payload = serde_json::json!({
            "jobId": spec.job_id,
            "leaseId": spec.job_id,
            "orchestrator": shared.cfg.orchestrator_id,
            "vmId": vm_id,
        });
        Ok(SpawnedJob {
            cleanup_payload: payload,
            control: Arc::new(CloudVmJob {
                shared,
                job_id: spec.job_id,
                server_id: spec.server_id,
                vm_id,
                stop: stop_tx,
            }),
            exit: exit_rx,
        })
    }

    async fn cleanup_from_token(
        &self,
        payload: &serde_json::Value,
        _grace: Duration,
    ) -> Result<SandboxCleanupOutcome> {
        let job_id = payload
            .get("jobId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("cloud-vm cleanup payload has no jobId"))?;
        let server_id = payload
            .get("serverId")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("cloud-vm cleanup payload has no serverId"))?;
        let vm_id = payload.get("vmId").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
        let had_any = self.shared.terminate_job(job_id, server_id, vm_id).await?;
        Ok(if had_any {
            SandboxCleanupOutcome::Freed
        } else {
            SandboxCleanupOutcome::AlreadyFreed
        })
    }
}

/// The reconciler's liveness for sandbox-job leases (spec § Reconcile): live
/// exactly while the job ledger has the job non-terminal. Leases that are not
/// sandbox-job leases are answered by `fallback`.
pub struct SandboxJobLiveness {
    manager: ah_rest_server::state::SandboxJobsSlot,
    fallback: Arc<dyn crate::agent::reconciler::SessionLiveness>,
}

impl SandboxJobLiveness {
    /// Wrap `fallback` (the executor-presence liveness). `manager` may still
    /// be opening (an image started by an in-place hand-over opens it in the
    /// background after its commit): a sandbox-job lease then counts as live,
    /// so nothing is reaped before the ledger can say, and a later pass
    /// decides. It never waits for the manager: the reconciler's startup pass
    /// runs before the commit, which the manager's opening waits for.
    pub fn new(
        manager: ah_rest_server::state::SandboxJobsSlot,
        fallback: Arc<dyn crate::agent::reconciler::SessionLiveness>,
    ) -> Arc<Self> {
        Arc::new(Self { manager, fallback })
    }
}

/// The job id of a sandbox-job lease, if `lease` is one.
pub fn sandbox_job_of(lease: &InstanceLease) -> Option<String> {
    let attrs: serde_json::Value = serde_json::from_str(lease.attributes.as_deref()?).ok()?;
    attrs.get(LEASE_ATTR_SANDBOX_JOB)?.as_str().map(str::to_string)
}

#[async_trait]
impl crate::agent::reconciler::SessionLiveness for SandboxJobLiveness {
    async fn is_live(&self, lease: &InstanceLease, salvage_window: Duration) -> bool {
        match sandbox_job_of(lease) {
            Some(job_id) => match self.manager.try_get() {
                Some(Some(manager)) => manager.job_liveness(&job_id) == Some(true),
                // No manager installed: as before, presence decides.
                Some(None) => self.fallback.is_live(lease, salvage_window).await,
                // Still opening: not reaped now; a later pass decides.
                None => true,
            },
            None => self.fallback.is_live(lease, salvage_window).await,
        }
    }
}

/// One instance the expiry reaper looked at.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiredInstance {
    pub vm_id: String,
    pub job_id: Option<String>,
    pub expires_at: i64,
    pub overdue_seconds: i64,
    pub terminated: bool,
    pub error: Option<String>,
}

/// Result of [`reap_expired`].
#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReapReport {
    /// Instances with both `ah-owner` and `ah-expires-at` that were inspected.
    pub inspected: usize,
    /// Instances past `ah-expires-at` + grace.
    pub expired: Vec<ExpiredInstance>,
}

impl ReapReport {
    /// `true` when no expired instance is left (all were terminated).
    pub fn clean(&self) -> bool {
        self.expired.iter().all(|e| e.terminated)
    }
}

/// The stateless, independent expiry reaper (spec § Independent expiry
/// reaper, R6). Needs only the orchestrator: no ledger, no lease DB, no
/// server. Terminates (when `apply`) every instance carrying
/// `ah-owner=<deployment_id>` whose `ah-expires-at` lies more than `grace` in
/// the past. An instance without a parsable `ah-expires-at` is never touched.
pub async fn reap_expired(
    orch: Arc<dyn CloudOrchestrator>,
    deployment_id: &str,
    grace: Duration,
    apply: bool,
) -> Result<ReapReport> {
    let mut tags = BTreeMap::new();
    tags.insert(AH_OWNER_TAG.to_string(), deployment_id.to_string());
    let list_orch = orch.clone();
    let found = blocking(move || list_orch.list_tagged(&ListFilter { tags }))
        .await
        .map_err(|e| anyhow!(e))
        .context("listing the deployment's instances")?;
    let now = chrono::Utc::now().timestamp();
    let mut report = ReapReport::default();
    for r in found {
        let Some(expires_at) = r.tags.get(TAG_EXPIRES_AT).and_then(|v| v.parse::<i64>().ok())
        else {
            continue;
        };
        if r.tags.get(AH_OWNER_TAG).map(String::as_str) != Some(deployment_id) {
            continue;
        }
        report.inspected += 1;
        let overdue = now - expires_at;
        if overdue <= grace.as_secs() as i64 {
            continue;
        }
        let mut item = ExpiredInstance {
            vm_id: r.vm_id.clone(),
            job_id: r.tags.get(TAG_JOB_ID).cloned(),
            expires_at,
            overdue_seconds: overdue,
            terminated: false,
            error: None,
        };
        warn!(
            target: LOG_TARGET,
            vm_id = %r.vm_id,
            job_id = ?item.job_id,
            overdue_seconds = overdue,
            "DIVERGENCE: instance past its ah-expires-at"
        );
        if apply {
            let del = orch.clone();
            let id = r.vm_id.clone();
            match blocking(move || del.delete_vm(&id, true)).await {
                Ok(()) | Err(VmError::NotFound(_)) => item.terminated = true,
                Err(e) => item.error = Some(e.to_string()),
            }
        }
        report.expired.push(item);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> SpawnSpec {
        let mut labels = BTreeMap::new();
        labels.insert("garm-pool-id".to_string(), "p1".to_string());
        labels.insert("ah-job-id".to_string(), "forged".to_string());
        let mut request_env = BTreeMap::new();
        request_env.insert("RUNNER_X".to_string(), "it's".to_string());
        SpawnSpec {
            job_id: "sbj_1".into(),
            name: "n".into(),
            command: vec!["bash".into(), "-s".into()],
            stdin: Some("echo 'hi'\n".into()),
            env: BTreeMap::new(),
            workload_env: request_env.clone(),
            workload_env_path: "/w/workload-env.json".into(),
            request_env,
            tenant: "t".into(),
            server_id: "ahsrv-1".into(),
            expires_at: chrono::DateTime::from_timestamp(1_000_000 + 3600, 0).unwrap(),
            working_directory: "/w".into(),
            opened_working_directory: None,
            options: Default::default(),
            labels,
            image: None,
            flavor: None,
            stdout_path: "/o".into(),
            stderr_path: "/e".into(),
            command_status_path: "/s".into(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn tags_reserved_keys_win_over_labels() {
        let tags = job_tags("dep", &spec());
        assert_eq!(tags[TAG_JOB_ID], "sbj_1");
        assert_eq!(tags[AH_LEASE_TAG], "sbj_1");
        assert_eq!(tags[AH_OWNER_TAG], "dep");
        assert_eq!(tags[TAG_SERVER_ID], "ahsrv-1");
        assert_eq!(tags[TAG_EXPIRES_AT], "1003600");
        assert_eq!(tags["garm-pool-id"], "p1");
    }

    /// A liveness that says "gone": the presence fallback, which a
    /// sandbox-job lease reaches only when no manager is installed.
    struct Gone;

    #[async_trait]
    impl crate::agent::reconciler::SessionLiveness for Gone {
        async fn is_live(&self, _lease: &InstanceLease, _salvage_window: Duration) -> bool {
            false
        }
    }

    fn sandbox_job_lease(job_id: &str) -> InstanceLease {
        let now = ah_local_db::instance_leases::now_iso8601_pub();
        InstanceLease {
            lease_id: format!("lease-{job_id}"),
            org_id: "org".to_string(),
            session_id: None,
            session_group_id: None,
            orchestrator: "aws-ec2".to_string(),
            lease_kind: LeaseKind::SessionInstance,
            state: ah_local_db::LeaseState::Running,
            desired: ah_local_db::DesiredState::Running,
            cloud_resource_uri: None,
            vm_id: None,
            executor_id: None,
            region: None,
            team_id: None,
            shard_id: None,
            last_seen_at: None,
            attributes: Some(serde_json::json!({ LEASE_ATTR_SANDBOX_JOB: job_id }).to_string()),
            created_at: now.clone(),
            updated_at: now,
            expires_at: None,
        }
    }

    /// While the sandbox-job manager is still opening (an image started by
    /// an in-place hand-over opens it after its commit), a sandbox-job lease
    /// counts as live at once: the reconciler's startup pass, which runs
    /// before that commit, must never wait for the manager, or the start
    /// would never reach the commit. Once the slot says no manager is
    /// installed, presence decides, as before.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_sandbox_job_lease_is_live_without_waiting_while_the_manager_opens() {
        use crate::agent::reconciler::SessionLiveness as _;
        let (slot, init) = ah_rest_server::state::SandboxJobsSlot::pending();
        let liveness = SandboxJobLiveness::new(slot, Arc::new(Gone));
        let lease = sandbox_job_lease("sbj_pending");
        let live = tokio::time::timeout(
            Duration::from_secs(5),
            liveness.is_live(&lease, Duration::from_secs(60)),
        )
        .await
        .expect("the liveness of a sandbox-job lease does not wait for the manager");
        assert!(live, "not reaped while the manager is still opening");
        init.set(None);
        assert!(
            !liveness.is_live(&lease, Duration::from_secs(60)).await,
            "with no manager installed, presence decides"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn user_data_arms_expiry_runs_command_and_powers_off() {
        let now = chrono::DateTime::from_timestamp(1_000_000, 0).unwrap();
        let ud = render_user_data(&spec(), now).unwrap();
        assert!(ud.starts_with("#!/bin/sh\n"));
        assert!(ud.contains("shutdown -P +60 "), "{ud}");
        assert!(ud.contains("export RUNNER_X='it'\\''s'"), "{ud}");
        assert!(
            ud.contains("exec 'bash' '-s' < \"$ah_job_dir/stdin\""),
            "{ud}"
        );
        assert!(ud.trim_end().ends_with("poweroff || shutdown -P now"));
        // The server's own environment never reaches the guest.
        assert!(!ud.contains("PATH="));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn user_data_rejects_unexportable_env_names() {
        let mut s = spec();
        s.request_env.insert("BAD-NAME".into(), "x".into());
        assert!(render_user_data(&s, chrono::Utc::now()).is_err());
    }
}
