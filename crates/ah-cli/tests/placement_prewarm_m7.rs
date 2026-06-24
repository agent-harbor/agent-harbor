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

use std::sync::{Arc, Mutex};

use ah_cli::agent::placement::{
    PlacementError, PlacementPolicy, SessionProfile, SubstrateCandidate, TenantBudget,
};
use ah_cli::agent::prewarm::{PreWarmConfig, PreWarmer, WarmOutcome, WarmPool};
use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{Database, ScheduledTasksStore};
use ah_scheduled_tasks_runtime::stubs::StubClock;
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
    async fn warm(&self, tenant_id: &str, warm_key: &str) -> Result<WarmOutcome, String> {
        use ah_scheduled_tasks_runtime::Clock;
        let now = self.clock.now();
        let mut standing = self.standing_by.lock().unwrap();
        let newly_warmed = standing.insert(warm_key.to_string());
        if newly_warmed {
            self.warmed
                .lock()
                .unwrap()
                .push((tenant_id.to_string(), warm_key.to_string(), now));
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
        tenant_id: TENANT_A.to_string(),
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
