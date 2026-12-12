// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA **M7** verification tests.
//!
//! M7 replaces the retired CPU-threshold node autoscaler with AH-specific
//! session **placement** + a predictive **warm pool**. These two tests are the
//! milestone's named verification gates:
//!
//! - `placement_prefers_cached_starting_point` — given two eligible substrates,
//!   the one with the repo's starting-point snapshot cached is chosen by the
//!   real [`PlacementPolicy`]; the test also proves the policy falls back
//!   sensibly when neither caches it and when budget excludes the cached one.
//! - `prewarm_before_scheduled_task_fires` — the real [`PreWarmer`], driven off
//!   the Scheduled-Tasks queue and a **MOCK CLOCK** (`StubClock`), warms
//!   capacity STRICTLY BEFORE a scheduled task's fire time.
//!
//! Both drive production code paths (the policy used by the cloud session
//! launcher, and the pre-warmer reading the real `ScheduledTasksStore`), with
//! meaningful assertions and no skips.
//!
//! As of the M7 production-wiring closure, the two gates additionally exercise
//! the REAL launch/daemon entry points rather than the libraries in isolation:
//!
//! - `placement_reaches_durable_lease_through_launcher` drives placement
//!   THROUGH the production wiring: the same `PlacementFleetConfig::inputs_for`
//!   builder the daemon uses feeds `CloudVmSessionLauncher::with_placement`, and
//!   the REAL `launch_via_outbox` path commits the chosen `PlacementDecision`
//!   into the durable lease `attributes` — proving `PlacementPolicy::choose` now
//!   runs in production (`compute_placement` returns `Some`), not just in a unit
//!   test.
//! - `prewarm_loop_spawn_warms_before_fire` drives the SPAWNED pre-warm cadence
//!   loop (`prewarm::spawn_prewarmer`) — the same detached-task entry point the
//!   daemon runtime uses — rather than only `PreWarmer::tick` in isolation.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ah_cli::agent::cloud_vm_session_launcher::{
    CloudVmSessionLauncher, LeaseIdentity, PlacementFleetConfig,
};
use ah_cli::agent::placement::{
    PlacementError, PlacementPolicy, SessionProfile, SubstrateCandidate, TenantBudget,
};
use ah_cli::agent::prewarm::{PreWarmConfig, PreWarmer, WarmOutcome, WarmPool, spawn_prewarmer};
use ah_cloud_bootstrap::BootstrapPayload;
use ah_cloud_vm::{CloudOrchestrator, ListFilter, TaggedResource};
use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{Database, LeaseStore, ScheduledTasksStore};
use ah_rest_server::vm_session_launcher::VmLaunchSpec;
use ah_scheduled_tasks_runtime::stubs::StubClock;
use ah_vm::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
};
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::json;
use uuid::Uuid;

const TENANT_A: &str = "00000000-0000-0000-0000-00000000000a";

fn profile() -> SessionProfile {
    SessionProfile {
        repo_url: "https://example.com/acme/widgets.git".to_string(),
        starting_point_id: "sp-cafef00d".to_string(),
        min_cpus: 2,
        min_memory_mb: 4096,
        eligible_substrates: vec!["aws-ec2".to_string(), "gcp-compute".to_string()],
        required_region: None,
        preferred_region: None,
    }
}

fn candidate(cloud: &str, cached: bool, cost: f64) -> SubstrateCandidate {
    SubstrateCandidate {
        cloud_id: cloud.to_string(),
        instance_type: format!("{cloud}-std"),
        region: "us-east-1".to_string(),
        cpus: 4,
        memory_mb: 8192,
        hourly_cost_usd: cost,
        caches_starting_point: cached,
    }
}

// A minimal mock cloud adapter for the through-the-launcher placement check.
// The launcher's `launch` path commits the lease intent + a create op via the
// operations outbox; it never calls the provider inline (the worker does), so
// this mock only needs to satisfy the `CloudOrchestrator` shape with a stable
// `cloud_id`.
struct MockCloud {
    cloud_id: &'static str,
}

impl VmOrchestrator for MockCloud {
    fn id(&self) -> &'static str {
        self.cloud_id
    }
    fn name(&self) -> &'static str {
        "Mock Cloud"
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
    fn start_vm(&self, _vm: &VmId) -> Result<(), VmError> {
        Ok(())
    }
    fn stop_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Ok(())
    }
    fn delete_vm(&self, _vm: &VmId, _force: bool) -> Result<(), VmError> {
        Ok(())
    }
    fn get_vm(&self, _vm: &VmId) -> Result<VmInfo, VmError> {
        Err(VmError::NotAvailable(self.cloud_id))
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        Ok(vec![])
    }
    fn exec(&self, _vm: &VmId, _cmd: &[&str], _opts: &ExecOptions) -> Result<ExecResult, VmError> {
        Err(VmError::NotAvailable(self.cloud_id))
    }
    fn copy_to_vm(&self, _vm: &VmId, _host: &std::path::Path, _guest: &str) -> Result<(), VmError> {
        Ok(())
    }
    fn copy_from_vm(
        &self,
        _vm: &VmId,
        _guest: &str,
        _host: &std::path::Path,
    ) -> Result<(), VmError> {
        Ok(())
    }
    fn ssh_endpoint(&self, _vm: &VmId) -> Result<SshEndpoint, VmError> {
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
        _bootstrap: &BootstrapPayload,
        _tags: &BTreeMap<String, String>,
    ) -> Result<VmId, VmError> {
        Ok(format!("{}-vm", self.cloud_id))
    }
    fn list_tagged(&self, _filter: &ListFilter) -> Result<Vec<TaggedResource>, VmError> {
        Ok(vec![])
    }
}

fn launch_spec(orchestrator: &str, jti: &str) -> VmLaunchSpec {
    VmLaunchSpec {
        vm_orchestrator: orchestrator.to_string(),
        vm_name: format!("vm-{jti}"),
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: Some(2),
        memory_mb: Some(4096),
        disk_gb: None,
        bootstrap_jwt: "jwt".to_string(),
        bootstrap_jti: jti.to_string(),
        server_url: "https://127.0.0.1:4111".to_string(),
        fleet_url: Some("https://127.0.0.1:4433".to_string()),
        server_ca_pin_sha256: String::new(),
        org_id: "tenant-1".to_string(),
        project_id: Some("proj-1".to_string()),
        runtime_env: BTreeMap::new(),
        session_id: None,
        session_deadline_unix: None,
        fs_snapshots: None,
    }
}

fn launcher_identity() -> LeaseIdentity {
    LeaseIdentity {
        deployment_id: "deploy-m7".to_string(),
        org_id: "tenant-1".to_string(),
        team_id: "org-1".to_string(),
        region: Some("us-east-1".to_string()),
        tenant_trust: ah_cli::agent::session_isolation::TenantTrust::MutuallyUntrusted,
    }
}

/// M7 production-wiring gate: placement must run THROUGH the launcher and the
/// chosen substrate must reach the durable lease `attributes`. This drives the
/// SAME wiring the daemon now uses — the production `PlacementFleetConfig`
/// builds the `PlacementInputs`, those inputs construct the launcher via
/// `CloudVmSessionLauncher::with_placement`, and the REAL `launch_via_outbox`
/// path commits the decision — proving `compute_placement` returns `Some` in
/// production (the gap this closes) rather than `Ok(None)`.
///
/// The fleet offers a cheap-uncached `gcp-compute` and a pricier-cached
/// `aws-ec2`; locality must win, and the lease attrs must record `aws-ec2`.
#[tokio::test]
async fn placement_reaches_durable_lease_through_launcher() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let pool = db.pool().clone();

    // The fleet describes BOTH eligible substrates so the policy has a real
    // choice; aws-ec2 caches the starting point and must win despite costing
    // more, exactly as the locality preference dictates.
    let fleet = PlacementFleetConfig {
        candidates: vec![
            SubstrateCandidate {
                cloud_id: "gcp-compute".to_string(),
                instance_type: "e2-standard-2".to_string(),
                region: "us-east-1".to_string(),
                cpus: 4,
                memory_mb: 8192,
                hourly_cost_usd: 0.10,
                caches_starting_point: false,
            },
            SubstrateCandidate {
                cloud_id: "aws-ec2".to_string(),
                instance_type: "m6i.large".to_string(),
                region: "us-east-1".to_string(),
                cpus: 4,
                memory_mb: 8192,
                hourly_cost_usd: 0.50,
                caches_starting_point: true,
            },
        ],
        budget: TenantBudget::unlimited(),
    };

    let spec = launch_spec("aws-ec2", "jti-placement-1");

    // Production builder: turn the fleet + the launch spec into the exact
    // `PlacementInputs` the daemon hands to `with_placement` for each launch.
    let inputs = fleet
        .inputs_for(&spec, Some("us-east-1"))
        .expect("fleet is non-empty so placement inputs must be Some");

    // Inject a mock substrate (instead of a live cloud) but build the launcher
    // through the SAME `with_placement` constructor the daemon uses.
    let orchestrator: Arc<dyn CloudOrchestrator> = Arc::new(MockCloud {
        cloud_id: "aws-ec2",
    });
    let launcher = CloudVmSessionLauncher::with_placement(
        orchestrator,
        pool.clone(),
        launcher_identity(),
        inputs,
    );

    // Sanity: with placement wired, the launcher computes a real placement
    // (Some), not Ok(None) — the exact regression the M7 wiring closes.
    let decision = launcher
        .compute_placement()
        .expect("placement should succeed")
        .expect("placement must be Some in production (fleet wired)");
    assert_eq!(
        decision.cloud_id, "aws-ec2",
        "the cached substrate must win through the launcher's PlacementPolicy"
    );
    assert!(decision.starting_point_cached);

    // Drive the REAL outbox launch path end-to-end and assert the placement
    // landed on the durable lease attributes (where `intend_via_outbox` merges
    // it), so the decision is observable in production state, not just returned.
    launcher.launch_via_outbox(&spec).await.expect("cloud launch via outbox");

    let lease_id = format!("lease-{}", spec.bootstrap_jti);
    let lease = LeaseStore::new(&pool)
        .get(&lease_id)
        .await
        .expect("read lease")
        .expect("lease row must exist after launch");
    let attrs: serde_json::Value =
        serde_json::from_str(lease.attributes.as_deref().expect("lease has attributes"))
            .expect("attributes are JSON");
    assert_eq!(
        attrs["placement"]["cloud_id"], "aws-ec2",
        "the placement decision must be recorded on the durable lease attributes"
    );
    assert_eq!(attrs["placement"]["instance_type"], "m6i.large");
    assert_eq!(attrs["placement"]["starting_point_cached"], true);
}

// =============================================================================
// placement_prefers_cached_starting_point
// =============================================================================

/// M7 verification 1: given two eligible substrates, the one with the repo's
/// starting-point snapshot cached is chosen — even when it is more expensive
/// than the uncached alternative (locality dominates cost). The test then
/// proves the two documented fallbacks: no-cache → cheapest, and
/// budget-excludes-cached → the affordable uncached substrate.
#[test]
fn placement_prefers_cached_starting_point() {
    let policy = PlacementPolicy::new();

    // --- Primary property: cached substrate wins despite being pricier. ---
    // gcp-compute is cheaper ($0.10) but does NOT cache the snapshot;
    // aws-ec2 is pricier ($0.50) but DOES cache it. The cached one must win.
    let cands = vec![
        candidate("gcp-compute", false, 0.10),
        candidate("aws-ec2", true, 0.50),
    ];
    let decision = policy
        .choose(&profile(), &cands, TenantBudget::unlimited())
        .expect("placement should succeed with a cached substrate available");
    assert_eq!(
        decision.cloud_id, "aws-ec2",
        "the substrate caching the starting point must be chosen over a cheaper uncached one"
    );
    assert!(
        decision.starting_point_cached,
        "the decision must record that the chosen substrate had the snapshot cached"
    );
    assert_eq!(decision.starting_point_id, "sp-cafef00d");

    // --- Fallback A: when NEITHER caches the snapshot, fall back to the
    //     cheapest eligible substrate. ---
    let none_cached = vec![
        candidate("aws-ec2", false, 0.50),
        candidate("gcp-compute", false, 0.10),
    ];
    let decision = policy
        .choose(&profile(), &none_cached, TenantBudget::unlimited())
        .expect("placement should succeed even when nothing is cached");
    assert_eq!(
        decision.cloud_id, "gcp-compute",
        "with no locality, the cheapest eligible substrate must be chosen"
    );
    assert!(!decision.starting_point_cached);

    // --- Fallback B: when the cached substrate is OVER the tenant budget,
    //     the policy must fall back to the affordable (uncached) one rather
    //     than overspend. ---
    let cached_too_pricey = vec![
        candidate("aws-ec2", true, 1.00),      // cached, but over budget
        candidate("gcp-compute", false, 0.10), // uncached, affordable
    ];
    let decision = policy
        .choose(
            &profile(),
            &cached_too_pricey,
            TenantBudget::with_remaining(0.20),
        )
        .expect("placement should fall back to an affordable substrate");
    assert_eq!(
        decision.cloud_id, "gcp-compute",
        "budget must exclude the cached-but-too-expensive substrate"
    );
    assert!(!decision.starting_point_cached);

    // --- Fallback C: when EVERY eligible substrate is over budget, the policy
    //     fails loudly (never silently overspends). ---
    let all_pricey = vec![
        candidate("aws-ec2", true, 1.00),
        candidate("gcp-compute", false, 0.90),
    ];
    let err = policy
        .choose(&profile(), &all_pricey, TenantBudget::with_remaining(0.20))
        .expect_err("placement must fail rather than overspend");
    assert!(
        matches!(
            err,
            PlacementError::OverBudget {
                candidate_count: 2,
                ..
            }
        ),
        "expected an OverBudget error, got {err:?}"
    );
}

// =============================================================================
// prewarm_before_scheduled_task_fires
// =============================================================================

/// A [`WarmPool`] that records every `(tenant, warm_key)` warm and the
/// stub-clock instant it happened at, so the test can assert the warm fired
/// BEFORE the task's scheduled fire time. Idempotent per `warm_key`.
struct RecordingWarmPool {
    clock: StubClock,
    /// (tenant, warm_key, warmed_at) per distinct warm.
    warmed: Mutex<Vec<(String, String, DateTime<Utc>)>>,
    standing_by: Mutex<std::collections::HashSet<String>>,
}

impl RecordingWarmPool {
    fn new(clock: StubClock) -> Arc<Self> {
        Arc::new(Self {
            clock,
            warmed: Mutex::new(Vec::new()),
            standing_by: Mutex::new(std::collections::HashSet::new()),
        })
    }
}

#[async_trait]
impl WarmPool for RecordingWarmPool {
    async fn warm(&self, org_id: &str, warm_key: &str) -> Result<WarmOutcome, String> {
        use ah_scheduled_tasks_runtime::Clock;
        let now = self.clock.now();
        let mut standing = self.standing_by.lock().unwrap();
        let newly_warmed = standing.insert(warm_key.to_string());
        if newly_warmed {
            self.warmed
                .lock()
                .unwrap()
                .push((org_id.to_string(), warm_key.to_string(), now));
        }
        Ok(WarmOutcome {
            vm_id: format!("warm-vm-{warm_key}"),
            newly_warmed,
        })
    }

    fn cloud_id(&self) -> String {
        "aws-ec2".to_string()
    }
}

fn t0() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-06-11T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn enabled_task_firing_at(name: &str, fire_at: DateTime<Utc>) -> ScheduledTask {
    ScheduledTask {
        id: Uuid::now_v7().to_string(),
        org_id: TENANT_A.to_string(),
        name: name.to_string(),
        description: None,
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Interval {
                every_secs: 3600,
                anchor_at: Some(fire_at),
            },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: json!({ "prompt": "nightly", "workspace_id": "ws-test" }),
        },
        concurrency_policy: ConcurrencyPolicy::Allow,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention::default(),
        next_fire_at: Some(fire_at),
        last_fire_at: None,
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: None,
        notify_on_failure: false,
        created_at: t0(),
        updated_at: t0(),
        workspace_uid: None,
        repository_id: None,
        owner: None,
        retired_at: None,
    }
}

/// M7 verification 2: capacity is warmed AHEAD of a scheduled task's fire time,
/// using a MOCK CLOCK. The `StubClock` is pinned 3 minutes before a task that
/// fires at `t0 + 1h`, with a 5-minute lead window. The `PreWarmer` reads the
/// real `ScheduledTasksStore` and must issue a warm whose `warmed_at` is
/// strictly less than the task's `fire_at`. A task far in the future (outside
/// the lead window) must NOT be warmed.
#[tokio::test]
async fn prewarm_before_scheduled_task_fires() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let store = ScheduledTasksStore::new(db.pool());

    // The task fires one hour after t0; the imminent task fires within the
    // lead window relative to the mock clock.
    let fire_at = t0() + ChronoDuration::hours(1);
    let imminent = enabled_task_firing_at("nightly-build", fire_at);
    store.create_task(&imminent).await.expect("create imminent task");

    // A second task fires far in the future (well outside the 5-min lead
    // window) — it must NOT be warmed yet.
    let far_future = t0() + ChronoDuration::hours(8);
    let later = enabled_task_firing_at("weekly-report", far_future);
    store.create_task(&later).await.expect("create far-future task");

    // MOCK CLOCK: pin "now" to 3 minutes before the imminent task's fire,
    // i.e. INSIDE the 5-minute lead window. (fire_at - 3min).
    let clock = StubClock::new(fire_at - ChronoDuration::minutes(3));
    let warm_pool = RecordingWarmPool::new(clock.clone());

    let prewarmer = PreWarmer::new(
        db.pool().clone(),
        warm_pool.clone(),
        clock.clone(),
        PreWarmConfig {
            lead: ChronoDuration::minutes(5),
        },
    );

    // One pre-warm pass: it should warm exactly the imminent task.
    let warmed = prewarmer.tick().await.expect("pre-warm tick");
    assert_eq!(
        warmed.len(),
        1,
        "exactly the imminent task (inside the lead window) must be warmed; the far-future task must not"
    );
    let req = &warmed[0];
    assert_eq!(req.scheduled_task_id, imminent.id);
    assert_eq!(req.cloud_id, "aws-ec2");

    // THE CORE PROPERTY: the warm happened strictly BEFORE the fire time.
    assert!(
        req.warmed_at < req.fire_at,
        "capacity must be warmed BEFORE the task fires (warmed_at={} fire_at={})",
        req.warmed_at,
        req.fire_at
    );
    // And it is inside the configured lead window (positive, <= 5 min).
    let lead = req.lead();
    assert!(
        lead > ChronoDuration::zero() && lead <= ChronoDuration::minutes(5),
        "warm must land inside the lead window; lead was {lead}"
    );

    // The warm pool genuinely recorded a warm whose instant precedes fire_at.
    let recorded = warm_pool.warmed.lock().unwrap().clone();
    assert_eq!(
        recorded.len(),
        1,
        "the warm pool must have warmed exactly once"
    );
    let (tenant, _key, warmed_at) = &recorded[0];
    assert_eq!(tenant, TENANT_A);
    assert!(
        *warmed_at < fire_at,
        "the substrate warm action ran before the fire time"
    );

    // Idempotency: a second tick inside the same window must NOT warm again.
    let warmed_again = prewarmer.tick().await.expect("second pre-warm tick");
    assert!(
        warmed_again.is_empty(),
        "a repeated tick inside the lead window must not stand up duplicate capacity"
    );
    assert_eq!(
        warm_pool.warmed.lock().unwrap().len(),
        1,
        "the warm pool must remain idempotent across ticks for the same fire"
    );
}

/// FHA-M8: pre-warm dedupes by a unique key in the database, not by listing
/// the cloud and creating when nothing is found. Two pre-warmers on one
/// database (two hub replicas overlapping across a lease handover) each have
/// their own warm pool here, so neither pool's own check can see the other's
/// instance, which is exactly the list-then-create race.
///
/// Fails if both pre-warmers warm the same fire.
#[tokio::test]
async fn two_prewarmers_on_one_database_warm_each_fire_once() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let fire_at = t0() + ChronoDuration::hours(1);
    ScheduledTasksStore::new(db.pool())
        .create_task(&enabled_task_firing_at("nightly-build", fire_at))
        .await
        .expect("create task");
    let clock = StubClock::new(fire_at - ChronoDuration::minutes(3));
    let pools = [
        RecordingWarmPool::new(clock.clone()),
        RecordingWarmPool::new(clock.clone()),
    ];
    let mut warmed = 0;
    for pool in &pools {
        let prewarmer = PreWarmer::new(
            db.pool().clone(),
            pool.clone(),
            clock.clone(),
            PreWarmConfig {
                lead: ChronoDuration::minutes(5),
            },
        );
        warmed += prewarmer.tick().await.expect("pre-warm tick").len();
    }
    let created: usize = pools.iter().map(|pool| pool.warmed.lock().unwrap().len()).sum();
    assert_eq!(warmed, 1, "exactly one pre-warmer reports the warm");
    assert_eq!(created, 1, "exactly one warm instance exists for the fire");
}

/// M7 production-wiring gate: drive the SPAWNED pre-warm cadence loop
/// (`prewarm::spawn_prewarmer`) — the SAME detached-task entry point
/// `daemon::runtime` now uses — rather than calling `PreWarmer::tick` in
/// isolation. This proves the loop the daemon spawns actually warms capacity
/// ahead of a scheduled-task fire. The clock is still a `StubClock` (pinned
/// inside the lead window) so the "warmed BEFORE the fire" property stays
/// deterministic; only the DRIVER differs (the real spawn loop, on a short
/// cadence, vs. a hand-called tick).
#[tokio::test]
async fn prewarm_loop_spawn_warms_before_fire() {
    let db = Database::open_in_memory().await.expect("in-memory db");
    let store = ScheduledTasksStore::new(db.pool());

    let fire_at = t0() + ChronoDuration::hours(1);
    let imminent = enabled_task_firing_at("nightly-build", fire_at);
    store.create_task(&imminent).await.expect("create imminent task");

    // MOCK CLOCK pinned 3 minutes before the fire (inside the 5-min window).
    let clock = StubClock::new(fire_at - ChronoDuration::minutes(3));
    let warm_pool = RecordingWarmPool::new(clock.clone());

    // Spawn the REAL cadence loop on a short interval so the test is fast.
    let handle = spawn_prewarmer(
        db.pool().clone(),
        warm_pool.clone(),
        clock.clone(),
        PreWarmConfig {
            lead: ChronoDuration::minutes(5),
        },
        std::time::Duration::from_millis(20),
        ah_cli::daemon::replica::SingletonGate::always("prewarm"),
    );

    // Poll until the spawned loop warms the imminent task (bounded so a
    // regression fails rather than hangs).
    let mut warmed_at: Option<DateTime<Utc>> = None;
    for _ in 0..200 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let recorded = warm_pool.warmed.lock().unwrap();
        if let Some((tenant, _key, at)) = recorded.first() {
            assert_eq!(tenant, TENANT_A);
            warmed_at = Some(*at);
            break;
        }
    }
    handle.abort();

    let warmed_at = warmed_at.expect("the spawned pre-warm loop must warm the imminent task");
    assert!(
        warmed_at < fire_at,
        "the spawned loop must warm capacity BEFORE the task fires (warmed_at={warmed_at} fire_at={fire_at})"
    );

    // Idempotency across the loop's repeated ticks: still exactly one warm.
    assert_eq!(
        warm_pool.warmed.lock().unwrap().len(),
        1,
        "the spawned loop must stay idempotent across its repeated cadence ticks"
    );
}
