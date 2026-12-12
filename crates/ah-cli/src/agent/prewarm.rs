// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA **M7**: the **predictive warm pool**.
//!
//! The other AH-specific signal a generic reactive autoscaler lacks is the
//! **Scheduled-Tasks queue**: AH knows, ahead of time, when a scheduled task
//! will fire and therefore when it will need executor capacity. The
//! [`PreWarmer`] reads that queue ([`ScheduledTasksStore::list_all_enabled_tasks`],
//! whose rows carry `next_fire_at`) and, for every task whose fire time is
//! within a configurable **lead window** of *now* (per an injected
//! [`Clock`]), issues a REAL pre-warm action against the substrate
//! abstraction so the capacity is hot **before** the task fires.
//!
//! # Why a clock is injected
//!
//! The whole point of predictive pre-warm is the relationship between *now*
//! and a *future* fire time. To test that deterministically — "did we warm
//! BEFORE the fire time?" — the clock is the [`Clock`] trait shared with the
//! scheduler runtime: production uses
//! [`SystemClock`](ah_scheduled_tasks_runtime::SystemClock); the
//! `prewarm_before_scheduled_task_fires` test uses
//! [`StubClock`](ah_scheduled_tasks_runtime::stubs::StubClock) so it can pin
//! *now* relative to a task scheduled in the (stub) future and assert the warm
//! fires inside the lead window.
//!
//! # The pre-warm action is real
//!
//! [`WarmPool::warm`] is the substrate-facing action. The production
//! implementation, [`CloudWarmPool`], drives the SAME
//! [`CloudOrchestrator`](ah_cloud_vm::CloudOrchestrator) substrate abstraction
//! the session launcher uses: it creates a tagged warm VM (an idle, enrolled
//! instance the next session can claim) via `create_vm_with_bootstrap`, with
//! an `ah-warm-pool` tag so the reconciler/operator can tell warm capacity
//! apart from live sessions. Warming is idempotent per `(tenant, warm-key)`:
//! [`CloudWarmPool`] first checks its tagged inventory and does not create a
//! second warm instance if one is already standing by for that key.

use std::collections::BTreeMap;
use std::sync::Arc;

use std::time::Duration;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_cloud_vm::{CloudOrchestrator, LEASE_OWNER_KEY, ListFilter};
use ah_local_db::{AnyPool, ScheduledTasksStore};
use ah_scheduled_tasks_runtime::{Clock, SystemClock};
use ah_vm::VmCreateOptions;
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use tracing::{debug, info, warn};

/// Default cadence between [`PreWarmer::tick`] passes in production. A task is
/// warmed once `now ∈ [fire_at - lead, fire_at)` (a 5-minute lead window by
/// default), so a 30-second tick is frequent enough to catch a fire within the
/// window with margin, yet far cheaper than the per-second scheduler poll. The
/// tick is idempotent (the [`WarmPool`] coalesces per `(task, fire)`), so a
/// slightly eager cadence never stands up duplicate capacity.
pub const DEFAULT_PREWARM_TICK_INTERVAL: Duration = Duration::from_secs(30);

/// The tag key stamped onto every pre-warmed instance so it is
/// distinguishable from a live session's VM in the substrate inventory.
pub const WARM_POOL_TAG_KEY: &str = "ah-warm-pool";

/// One unit of capacity the [`PreWarmer`] decided to warm for an upcoming
/// scheduled task. Returned from [`PreWarmer::tick`] so callers (and the
/// mock-clock test) can observe exactly what was warmed and when.
#[derive(Debug, Clone, PartialEq)]
pub struct WarmRequest {
    /// The scheduled task whose imminent fire drove this warm.
    pub scheduled_task_id: String,
    /// The tenant the task (and therefore the warm capacity) belongs to.
    pub org_id: String,
    /// The substrate the capacity was warmed on.
    pub cloud_id: String,
    /// When the task is due to fire (`next_fire_at`).
    pub fire_at: DateTime<Utc>,
    /// *Now* (per the injected clock) at the instant the warm was issued.
    /// Always `<= fire_at` for a warm that the [`PreWarmer`] emits, which is
    /// exactly the property the predictive-warm test asserts.
    pub warmed_at: DateTime<Utc>,
}

impl WarmRequest {
    /// How far ahead of the fire time this warm happened. Always
    /// non-negative for a warm the [`PreWarmer`] emits.
    pub fn lead(&self) -> ChronoDuration {
        self.fire_at - self.warmed_at
    }
}

/// The result of a [`WarmPool::warm`] call: the substrate id of the warm
/// instance and whether *this* call is the one that newly stood it up (as
/// opposed to finding one already standing by). The `newly_warmed` flag is what
/// lets [`PreWarmer::tick`] stay idempotent at its OWN layer — it only reports a
/// [`WarmRequest`] for capacity it actually caused to come up, so a repeated
/// tick inside the same lead window neither creates nor re-reports a warm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmOutcome {
    /// The substrate id of the warm instance (created or already standing by).
    pub vm_id: String,
    /// `true` iff this call created the warm instance; `false` iff one was
    /// already standing by for `warm_key`.
    pub newly_warmed: bool,
}

/// The substrate-facing pre-warm action.
///
/// `warm` is asked to make capacity hot for a tenant on a substrate, keyed by
/// `warm_key` (so repeated ticks for the same upcoming task are idempotent).
/// It returns a [`WarmOutcome`] carrying the substrate id of the warm instance
/// (created or already standing by) and whether this call newly stood it up.
/// Errors are surfaced so the [`PreWarmer`] can log + continue with the next
/// task rather than aborting the whole tick.
#[async_trait]
pub trait WarmPool: Send + Sync {
    /// Make warm capacity available for `org_id` on this substrate, keyed
    /// by `warm_key`. Idempotent: a second call with the same key while a warm
    /// instance is still standing by must not create a second (and reports
    /// `newly_warmed: false`).
    async fn warm(&self, org_id: &str, warm_key: &str) -> Result<WarmOutcome, String>;

    /// The cloud id this warm pool targets (recorded on the [`WarmRequest`]).
    fn cloud_id(&self) -> String;
}

/// Production [`WarmPool`]: warms capacity by creating a tagged idle VM on a
/// real [`CloudOrchestrator`] substrate.
pub struct CloudWarmPool {
    orchestrator: Arc<dyn CloudOrchestrator>,
    /// `ah-owner` deployment id stamped on warm instances so they are
    /// enumerable + reconcilable alongside session VMs.
    deployment_id: String,
    /// REST URL warm instances dial to enroll once booted.
    server_url: String,
    /// TLS leaf-cert pin warm instances check before trusting `server_url`.
    server_ca_pin_sha256: String,
}

impl CloudWarmPool {
    /// Construct a cloud warm pool over a substrate adapter + the deployment's
    /// enrollment coordinates.
    pub fn new(
        orchestrator: Arc<dyn CloudOrchestrator>,
        deployment_id: String,
        server_url: String,
        server_ca_pin_sha256: String,
    ) -> Arc<Self> {
        Arc::new(Self {
            orchestrator,
            deployment_id,
            server_url,
            server_ca_pin_sha256,
        })
    }

    /// Tag map a warm instance carries: the `ah-owner` deployment id + the
    /// `ah-warm-pool` key so the reconciler/operator can tell warm capacity
    /// from live sessions.
    fn warm_tags(&self, warm_key: &str) -> BTreeMap<String, String> {
        let mut tags = BTreeMap::new();
        tags.insert(LEASE_OWNER_KEY.to_string(), self.deployment_id.clone());
        tags.insert(WARM_POOL_TAG_KEY.to_string(), warm_key.to_string());
        tags
    }
}

#[async_trait]
impl WarmPool for CloudWarmPool {
    async fn warm(&self, org_id: &str, warm_key: &str) -> Result<WarmOutcome, String> {
        let orchestrator = self.orchestrator.clone();
        let tags = self.warm_tags(warm_key);
        let vm_name = ah_cloud_vm::deterministic_vm_name(&format!("warm-{warm_key}"));
        let server_url = self.server_url.clone();
        let ca_pin = self.server_ca_pin_sha256.clone();
        let tenant = org_id.to_string();
        let warm_key = warm_key.to_string();

        // The cloud adapters' create/list calls are synchronous blocking HTTP,
        // so run them on a blocking thread (the same discipline the session
        // launcher uses), and keep the whole warm op idempotent per warm_key.
        tokio::task::spawn_blocking(move || -> Result<WarmOutcome, String> {
            // Idempotency: if a warm instance already stands by for this key,
            // return it (newly_warmed=false) instead of creating a second.
            let mut filter_tags = BTreeMap::new();
            filter_tags.insert(WARM_POOL_TAG_KEY.to_string(), warm_key.to_string());
            match orchestrator.list_tagged(&ListFilter { tags: filter_tags }) {
                Ok(found) => {
                    if let Some(existing) = found.into_iter().find(|r| {
                        r.tags.get(WARM_POOL_TAG_KEY).map(String::as_str) == Some(warm_key.as_str())
                    }) {
                        return Ok(WarmOutcome {
                            vm_id: existing.vm_id,
                            newly_warmed: false,
                        });
                    }
                }
                // Adapter has no tagged-list surface wired: fall through and
                // create. The deterministic name keeps a repeated create from
                // standing up two instances for the same key on providers that
                // honour name collisions.
                Err(ah_vm::VmError::StateUnknown(_)) => {}
                Err(e) => return Err(format!("warm-pool inventory: {e}")),
            }

            let creator = CreatorCredential {
                ssh_authorized_key: String::new(),
                ssh_from_cidrs: vec![],
                ssh_user: "agent".to_string(),
                purpose: "M7 predictive warm-pool instance".to_string(),
            };
            let enrollment = EnrollmentDetails {
                server_url,
                fleet_url: None,
                server_spiffe_id: format!("spiffe://ah.local/ah/serve/{vm_name}"),
                server_tls_pin_sha256: ca_pin,
                method: EnrollmentMethod::JwtToken,
                token: None,
                token_jti: None,
                token_expires_at: None,
                iid_attestor: None,
                feature_set_hint: vec![],
            };
            let payload =
                BootstrapPayload::new(&vm_name, &tenant, "ah-warm-pool", creator, enrollment);
            let opts = VmCreateOptions {
                name: Some(vm_name.as_str()),
                image: vm_name.as_str(),
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: Some("agent"),
                cloud_init: None,
            };
            orchestrator
                .create_vm_with_bootstrap(&opts, &payload, &tags)
                .map(|vm_id| WarmOutcome {
                    vm_id,
                    newly_warmed: true,
                })
                .map_err(|e| format!("warm-pool create: {e}"))
        })
        .await
        .map_err(|e| format!("warm-pool join: {e}"))?
    }

    fn cloud_id(&self) -> String {
        self.orchestrator.cloud_id().to_string()
    }
}

/// Configuration for the [`PreWarmer`].
#[derive(Debug, Clone)]
pub struct PreWarmConfig {
    /// How far ahead of a task's `next_fire_at` capacity should be warmed.
    /// A task is warmed on a tick when `now >= next_fire_at - lead` AND
    /// `now < next_fire_at` (we don't warm for a fire that is already due —
    /// the scheduler will dispatch that immediately).
    pub lead: ChronoDuration,
}

impl Default for PreWarmConfig {
    fn default() -> Self {
        // Five minutes is a sensible default: enough to boot + enroll a cloud
        // VM before the task needs it, short enough not to hold idle capacity
        // for hours.
        Self {
            lead: ChronoDuration::minutes(5),
        }
    }
}

/// `true` when a task firing at `fire_at` is inside the `lead` window for
/// `now` — i.e. it should be warmed now: `now ∈ [fire_at - lead, fire_at)`.
/// A fire that is already due (`now >= fire_at`) is NOT warmed: the scheduler
/// dispatches that immediately. Pure arithmetic, so it is unit-testable
/// without a connection pool.
pub fn is_within_lead_window(
    now: DateTime<Utc>,
    fire_at: DateTime<Utc>,
    lead: ChronoDuration,
) -> bool {
    let warm_from = fire_at - lead;
    now >= warm_from && now < fire_at
}

/// The predictive warm pool driver.
///
/// Holds the connection pool it reads the scheduled-tasks queue through, the
/// substrate-facing [`WarmPool`], the injected [`Clock`], and the lead window.
/// Call [`PreWarmer::tick`] on a cadence (the host spawns it next to the
/// scheduler Runner); it returns the set of warms it issued this tick.
pub struct PreWarmer<C: Clock> {
    pool: AnyPool,
    warm_pool: Arc<dyn WarmPool>,
    clock: C,
    config: PreWarmConfig,
    /// The pre-warm job's lease store and this replica's node id, when the
    /// job runs under a singleton lease (FHA-M8): every claim, which gates a
    /// cloud create, is then fenced on the term the replica holds.
    fence: Option<(ah_local_db::SingletonLeaseStore, String)>,
}

/// The pre-warm job's name in `singleton_leases`.
pub const PREWARM_JOB: &str = "prewarm";

impl<C: Clock> PreWarmer<C> {
    /// Construct a pre-warmer over a pool, a substrate warm pool, an injected
    /// clock, and a lead-window config.
    pub fn new(
        pool: AnyPool,
        warm_pool: Arc<dyn WarmPool>,
        clock: C,
        config: PreWarmConfig,
    ) -> Self {
        Self {
            pool,
            warm_pool,
            clock,
            config,
            fence: None,
        }
    }

    /// Fence every claim on the pre-warm job's lease held by `node_id`
    /// ([`Self::tick_as`]; `ah_local_db::PrewarmClaimStore::claim_fenced`).
    pub fn with_fence(mut self, leases: ah_local_db::SingletonLeaseStore, node_id: String) -> Self {
        self.fence = Some((leases, node_id));
        self
    }

    /// `true` when a task firing at `fire_at` is inside the lead window for
    /// `now` (i.e. it should be warmed now): `now ∈ [fire_at - lead, fire_at)`.
    fn within_lead_window(&self, now: DateTime<Utc>, fire_at: DateTime<Utc>) -> bool {
        is_within_lead_window(now, fire_at, self.config.lead)
    }

    /// Run one pre-warm pass: read the enabled scheduled tasks, and for every
    /// one whose `next_fire_at` is inside the lead window of *now*, issue a
    /// real [`WarmPool::warm`]. Returns the warms it issued (so the caller /
    /// the mock-clock test can observe them).
    ///
    /// Idempotency is delegated to the [`WarmPool`] (keyed on
    /// `(scheduled_task_id, fire_at)`), so calling `tick` repeatedly inside
    /// the lead window does not stand up duplicate capacity.
    pub async fn tick(&self) -> Result<Vec<WarmRequest>, String> {
        self.tick_as(None).await
    }

    /// [`Self::tick`] as the holder of the pre-warm job's lease at `term`.
    /// With a fence ([`Self::with_fence`]) and a term, each claim is written
    /// only while that term still holds the lease; once a claim is refused the
    /// replica has lost the job, and the pass stops without warming anything
    /// more.
    pub async fn tick_as(
        &self,
        term: Option<ah_local_db::LeaseTerm>,
    ) -> Result<Vec<WarmRequest>, String> {
        let now = self.clock.now();
        let store = ScheduledTasksStore::new(&self.pool);
        let tasks = store
            .list_all_enabled_tasks()
            .await
            .map_err(|e| format!("list scheduled tasks: {e}"))?;

        let mut warmed = Vec::new();
        for task in tasks {
            let Some(fire_at) = task.next_fire_at else {
                // Schedule exhausted — nothing to warm for.
                continue;
            };
            if !self.within_lead_window(now, fire_at) {
                continue;
            }
            // Stable warm key per (task, fire) so repeated ticks coalesce.
            let warm_key = format!("{}-{}", task.id, fire_at.timestamp());
            // FHA-M8: claim the key durably first, so two pre-warmers (hub
            // replicas overlapping across a lease handover) never both find
            // no warm instance and create one each. A later tick finds the
            // claim and skips without asking the cloud again.
            let claims = ah_local_db::PrewarmClaimStore::new(&self.pool);
            let claimed = match (&self.fence, term) {
                (Some((leases, node_id)), Some(term)) => {
                    let token = ah_local_db::FencingToken {
                        job: PREWARM_JOB.to_string(),
                        node_id: node_id.clone(),
                        term,
                    };
                    claims.claim_fenced(leases, &token, &warm_key, &task.org_id).await.map(
                        |outcome| match outcome {
                            ah_local_db::FencedClaim::Claimed => Some(true),
                            ah_local_db::FencedClaim::AlreadyClaimed => Some(false),
                            ah_local_db::FencedClaim::Fenced => None,
                        },
                    )
                }
                _ => claims.claim(&warm_key, &task.org_id).await.map(Some),
            };
            match claimed {
                Ok(Some(true)) => {}
                Ok(Some(false)) => continue,
                Ok(None) => {
                    warn!(
                        scheduled_task_id = %task.id,
                        term = term.map(|t| t.0),
                        "M7: this replica no longer holds the pre-warm lease at its term; \
                         stopping the pass"
                    );
                    break;
                }
                Err(e) => {
                    warn!(
                        scheduled_task_id = %task.id,
                        error = %e,
                        "M7: could not claim the warm key; skipping this tick"
                    );
                    continue;
                }
            }
            match self.warm_pool.warm(&task.org_id, &warm_key).await {
                Ok(outcome) => {
                    if !outcome.newly_warmed {
                        // Capacity was already standing by for this (task, fire)
                        // from an earlier tick — don't re-report it, so a
                        // repeated tick inside the lead window is a no-op.
                        debug!(
                            scheduled_task_id = %task.id,
                            warm_vm = %outcome.vm_id,
                            "M7: warm capacity already standing by; skipping re-report"
                        );
                        continue;
                    }
                    info!(
                        scheduled_task_id = %task.id,
                        org_id = %task.org_id,
                        fire_at = %fire_at,
                        now = %now,
                        warm_vm = %outcome.vm_id,
                        "M7: pre-warmed capacity ahead of scheduled task fire"
                    );
                    warmed.push(WarmRequest {
                        scheduled_task_id: task.id.clone(),
                        org_id: task.org_id.clone(),
                        cloud_id: self.warm_pool.cloud_id(),
                        fire_at,
                        warmed_at: now,
                    });
                }
                Err(e) => {
                    // Give the claim up so a later tick retries this fire.
                    if let Err(release) = claims.release(&warm_key).await {
                        warn!(
                            scheduled_task_id = %task.id,
                            error = %release,
                            "M7: could not release the warm key after a failed warm"
                        );
                    }
                    // A warm failure is non-fatal: the session can still be
                    // launched on demand when the task fires; just log + move on.
                    warn!(
                        scheduled_task_id = %task.id,
                        org_id = %task.org_id,
                        error = %e,
                        "M7: pre-warm failed; the task will fall back to on-demand launch"
                    );
                }
            }
        }
        debug!(count = warmed.len(), now = %now, "M7: pre-warm tick complete");
        Ok(warmed)
    }
}

/// Durable-Execution-State-and-HA **M7**: spawn the production predictive
/// pre-warm cadence loop as a detached background task, mirroring the M3/M4/M5
/// durable-HA workers' spawn pattern in `daemon::runtime` (detached tokio task,
/// fixed-cadence interval with `Skip` missed-tick behaviour, every error caught
/// + logged at `warn`, never panics, runs for the lifetime of the daemon).
///
/// This is the wiring that closes the library-only gap: before this, the
/// [`PreWarmer`] was a real, tested type that was NEVER spawned anywhere in
/// `src/`, so no production pre-warm ever happened. With this loop running next
/// to the reconciler + operations/command workers, the daemon reads the
/// Scheduled-Tasks queue on a cadence and warms capacity ahead of each imminent
/// task's fire, exactly as the M7 deliverable claims.
///
/// `clock` is injected (the [`Clock`] trait shared with the scheduler runtime)
/// so production passes [`SystemClock`] while tests pin a `StubClock`; this
/// keeps the predictive-warm property ("warmed BEFORE the fire") deterministic.
/// Returns the [`tokio::task::JoinHandle`] so the caller can hold/abort it.
pub fn spawn_prewarmer<C: Clock + Send + Sync + 'static>(
    pool: AnyPool,
    warm_pool: Arc<dyn WarmPool>,
    clock: C,
    config: PreWarmConfig,
    interval: Duration,
    gate: crate::daemon::replica::SingletonGate,
) -> tokio::task::JoinHandle<()> {
    let prewarmer = PreWarmer::new(pool, warm_pool, clock, config);
    // FHA-M8: with peers, every claim is fenced on the term this replica
    // holds the job at; a single node needs no fence.
    let prewarmer = match gate.fence() {
        Some((leases, node_id)) => prewarmer.with_fence(leases, node_id),
        None => prewarmer,
    };
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            // FHA-M8 (G5): one hub replica at a time pre-warms, and its
            // claims carry the term it holds the job at.
            let Some(term) = gate.held() else {
                continue;
            };
            // A whole-tick failure (e.g. the scheduled-tasks query failed) is
            // non-fatal: log + continue so a transient DB hiccup never kills the
            // loop. Per-task warm failures are already swallowed inside `tick`.
            match prewarmer.tick_as(Some(term)).await {
                Ok(warmed) if !warmed.is_empty() => {
                    info!(
                        count = warmed.len(),
                        "M7: predictive pre-warm pass warmed capacity ahead of scheduled tasks"
                    );
                }
                Ok(_) => {}
                Err(e) => {
                    warn!(
                        error = %e,
                        "M7: predictive pre-warm tick failed; will retry next cadence"
                    );
                }
            }
        }
    })
}

/// Convenience over [`spawn_prewarmer`] for the production daemon: a
/// [`SystemClock`] and the [`DEFAULT_PREWARM_TICK_INTERVAL`] cadence. Kept so
/// the daemon-runtime wiring stays a single call mirroring `spawn_reconciler` /
/// `spawn_operations_worker`.
pub fn spawn_prewarmer_with_system_clock(
    pool: AnyPool,
    warm_pool: Arc<dyn WarmPool>,
    config: PreWarmConfig,
    gate: crate::daemon::replica::SingletonGate,
) -> tokio::task::JoinHandle<()> {
    spawn_prewarmer(
        pool,
        warm_pool,
        SystemClock,
        config,
        DEFAULT_PREWARM_TICK_INTERVAL,
        gate,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lead-window predicate is the heart of "warm BEFORE the fire". Tested
    /// against a FIXED instant (no wall clock, no DB) so the boundaries are
    /// deterministic: a task is warmed iff `now ∈ [fire - lead, fire)`.
    #[test]
    #[serial_test::parallel(env)]
    fn within_lead_window_logic() {
        let lead = ChronoDuration::minutes(5);
        let fire = DateTime::parse_from_rfc3339("2026-06-11T01:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        // 3 min before fire, lead is 5 min → inside the window (warm now).
        assert!(is_within_lead_window(
            fire - ChronoDuration::minutes(3),
            fire,
            lead
        ));
        // Exactly at the window's leading edge (fire - lead) → inside (inclusive).
        assert!(is_within_lead_window(fire - lead, fire, lead));
        // 7 min before fire → outside (too early to warm).
        assert!(!is_within_lead_window(
            fire - ChronoDuration::minutes(7),
            fire,
            lead
        ));
        // Exactly at the fire time → outside (already due; the scheduler
        // dispatches it immediately, no pre-warm).
        assert!(!is_within_lead_window(fire, fire, lead));
        // After the fire time → outside.
        assert!(!is_within_lead_window(
            fire + ChronoDuration::seconds(1),
            fire,
            lead
        ));
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct RecordedWarmCreate {
        ssh_user: Option<String>,
        bootstrap_ssh_user: String,
        tags: BTreeMap<String, String>,
    }

    #[derive(Default)]
    struct RecordingCloudOrchestrator {
        creates: std::sync::Mutex<Vec<RecordedWarmCreate>>,
        list_filters: std::sync::Mutex<Vec<BTreeMap<String, String>>>,
    }

    impl ah_vm::VmOrchestrator for RecordingCloudOrchestrator {
        fn id(&self) -> &'static str {
            "recording-cloud"
        }

        fn name(&self) -> &'static str {
            "Recording Cloud"
        }

        fn supported_platforms(&self) -> &'static [&'static str] {
            &["linux"]
        }

        fn is_available(&self) -> bool {
            true
        }

        fn list_images(&self) -> Result<Vec<String>, ah_vm::VmError> {
            Ok(vec![])
        }

        fn create_vm(
            &self,
            _opts: &ah_vm::VmCreateOptions<'_>,
        ) -> Result<ah_vm::VmId, ah_vm::VmError> {
            Err(ah_vm::VmError::NotAvailable(self.id()))
        }

        fn start_vm(&self, _vm: &ah_vm::VmId) -> Result<(), ah_vm::VmError> {
            Err(ah_vm::VmError::NotAvailable(self.id()))
        }

        fn stop_vm(&self, _vm: &ah_vm::VmId, _force: bool) -> Result<(), ah_vm::VmError> {
            Err(ah_vm::VmError::NotAvailable(self.id()))
        }

        fn delete_vm(&self, _vm: &ah_vm::VmId, _force: bool) -> Result<(), ah_vm::VmError> {
            Err(ah_vm::VmError::NotAvailable(self.id()))
        }

        fn get_vm(&self, _vm: &ah_vm::VmId) -> Result<ah_vm::VmInfo, ah_vm::VmError> {
            Err(ah_vm::VmError::NotAvailable(self.id()))
        }

        fn list_vms(&self) -> Result<Vec<ah_vm::VmInfo>, ah_vm::VmError> {
            Ok(vec![])
        }

        fn exec(
            &self,
            _vm: &ah_vm::VmId,
            _cmd: &[&str],
            _opts: &ah_vm::ExecOptions,
        ) -> Result<ah_vm::ExecResult, ah_vm::VmError> {
            Err(ah_vm::VmError::NotAvailable(self.id()))
        }

        fn copy_to_vm(
            &self,
            _vm: &ah_vm::VmId,
            _host_path: &std::path::Path,
            _guest_path: &str,
        ) -> Result<(), ah_vm::VmError> {
            Err(ah_vm::VmError::NotAvailable(self.id()))
        }

        fn copy_from_vm(
            &self,
            _vm: &ah_vm::VmId,
            _guest_path: &str,
            _host_path: &std::path::Path,
        ) -> Result<(), ah_vm::VmError> {
            Err(ah_vm::VmError::NotAvailable(self.id()))
        }

        fn ssh_endpoint(&self, _vm: &ah_vm::VmId) -> Result<ah_vm::SshEndpoint, ah_vm::VmError> {
            Err(ah_vm::VmError::NotAvailable(self.id()))
        }
    }

    impl CloudOrchestrator for RecordingCloudOrchestrator {
        fn cloud_id(&self) -> &'static str {
            "recording-cloud"
        }

        fn create_vm_with_bootstrap(
            &self,
            opts: &VmCreateOptions<'_>,
            bootstrap: &BootstrapPayload,
            tags: &BTreeMap<String, String>,
        ) -> Result<ah_vm::VmId, ah_vm::VmError> {
            self.creates.lock().unwrap().push(RecordedWarmCreate {
                ssh_user: opts.ssh_user.map(str::to_string),
                bootstrap_ssh_user: bootstrap.creator.ssh_user.clone(),
                tags: tags.clone(),
            });
            Ok("warm-vm-created".to_string())
        }

        fn list_tagged(
            &self,
            filter: &ListFilter,
        ) -> Result<Vec<ah_cloud_vm::TaggedResource>, ah_vm::VmError> {
            self.list_filters.lock().unwrap().push(filter.tags.clone());
            Ok(vec![])
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cloud_warm_pool_creates_agent_ssh_user_vm() {
        let cloud = Arc::new(RecordingCloudOrchestrator::default());
        let orchestrator: Arc<dyn CloudOrchestrator> = cloud.clone();
        let pool = CloudWarmPool::new(
            orchestrator,
            "deployment-1".to_string(),
            "https://server.example".to_string(),
            "pin".to_string(),
        );

        let outcome = pool.warm("tenant-a", "task-123").await.unwrap();

        assert_eq!(
            outcome,
            WarmOutcome {
                vm_id: "warm-vm-created".to_string(),
                newly_warmed: true,
            }
        );
        assert_eq!(
            cloud.list_filters.lock().unwrap().as_slice(),
            &[BTreeMap::from([(
                WARM_POOL_TAG_KEY.to_string(),
                "task-123".to_string()
            )])]
        );
        let creates = cloud.creates.lock().unwrap();
        assert_eq!(creates.len(), 1);
        let create = &creates[0];
        assert_eq!(create.ssh_user.as_deref(), Some("agent"));
        assert_eq!(create.bootstrap_ssh_user, "agent");
        assert_eq!(
            create.tags,
            BTreeMap::from([
                (LEASE_OWNER_KEY.to_string(), "deployment-1".to_string()),
                (WARM_POOL_TAG_KEY.to_string(), "task-123".to_string()),
            ])
        );
    }
}
