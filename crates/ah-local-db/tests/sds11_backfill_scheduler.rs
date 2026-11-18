// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS11: the daemon's background chat-history backfill scheduler, driven
//! deterministically against the real status store.
//!
//! What is real and what is faked, and why. The scheduler's decision core
//! (`ah_local_db::chat_history::backfill_scheduler`) runs for real — these
//! tests exercise its scheduling logic, not a stub of it. The outcomes it
//! produces are written into, and read back from, a **real**
//! `EncryptedChatHistoryStore` over a real SQLite `daemon.sqlite` in a
//! `tempfile::tempdir()` (deliverable 2: the outcome shows in `ah chat-history
//! status`, whose data source is `list_backfill_profile_statuses`). Only the
//! two boundaries the milestone names injectable are faked, and each is
//! justified:
//!
//! - **the clock** — every scheduler entry point takes `now`, so time is
//!   advanced by passing later timestamps rather than sleeping on real
//!   intervals (the milestone forbids wall-clock sleeps);
//! - **the provider/network sweep** — a closure stands in for one run of the
//!   real `chat_history_sync::run_sweep` engine (which drives an Electron
//!   automation host against a live provider, unavailable and non-deterministic
//!   in a unit test), returning an invented [`SweepResult`]. The daemon seam
//!   that binds the real engine as the runner is the deferred live wiring
//!   (SDS11 Outstanding Tasks); the scheduling the tests check is identical.
//!
//! No test touches the real daemon database, the OS keyring, HOME, a display or
//! `XDG_RUNTIME_DIR`. Every provider, profile, account and fingerprint is an
//! invented fixture; no real account name, token or secret appears and nothing
//! prints key or secret bytes.

use std::path::{Path, PathBuf};

use ah_local_db::chat_history::backfill_scheduler::{
    BackfillScheduler, ProfileKey, ProfileSnapshot, SchedulerConfig, SessionAuth, SweepResult,
};
use ah_local_db::chat_history::{BackfillProfileStatus, EncryptedChatHistoryStore, SweepReason};
use ah_local_db::{Database, PoolConfig, SymmetricKey};
use chrono::{DateTime, Duration, Utc};

/// A fixed test master key; production provisions one from the OS keystore.
const KEY: [u8; 32] = [0x5d; 32];
/// An arbitrary, stable epoch base so timestamps are reproducible.
const BASE: i64 = 1_800_000_000;

/// A real temp `daemon.sqlite` and the chat-history store over it.
struct TestStore {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl TestStore {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        Self { _dir: dir, path }
    }

    /// Open the store as the CLI does (schema creation runs in this call).
    async fn open(&self) -> EncryptedChatHistoryStore {
        let db = open_database(&self.path).await;
        EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(KEY),
        )
        .await
        .expect("open the chat history store")
    }
}

async fn open_database(path: &Path) -> Database {
    Database::open(
        &format!("sqlite:{}", path.display()),
        &PoolConfig {
            min_connections: 1,
            max_connections: 2,
            ..PoolConfig::default()
        },
    )
    .await
    .expect("open the SQLite database")
}

/// A scheduler configuration with a 60-second interval and the given on/off
/// state.
fn cfg(enabled: bool) -> SchedulerConfig {
    SchedulerConfig {
        enabled,
        interval: Duration::seconds(60),
        batch_limit: 25,
    }
}

/// An authenticated, unlocked, un-throttled snapshot for `(provider, profile)`
/// with its own account and fingerprint `fp-1`.
fn snap(provider: &str, profile: &str) -> ProfileSnapshot {
    ProfileSnapshot {
        key: ProfileKey::new(provider, profile),
        account_key: Some(format!("id:{provider}-{profile}")),
        auth: SessionAuth::Authenticated,
        credential_fingerprint: "fp-1".to_string(),
        blocked_by_lock: false,
        throttled_until: None,
    }
}

fn key(provider: &str, profile: &str) -> ProfileKey {
    ProfileKey::new(provider, profile)
}

/// `BASE + secs`, as a UTC time.
fn t(secs: i64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(BASE + secs, 0).expect("valid timestamp")
}

/// Run one scheduler tick against the store: poll, then drain the runnable
/// sweeps, run the fake provider sweep for each, feed the outcome back, and —
/// as the daemon would — persist it for `ah chat-history status`. Returns the
/// profiles swept this tick, sorted.
async fn drive_tick<F>(
    sched: &mut BackfillScheduler,
    store: &EncryptedChatHistoryStore,
    now: DateTime<Utc>,
    snapshots: &[ProfileSnapshot],
    mut outcome_for: F,
) -> Vec<ProfileKey>
where
    F: FnMut(&ProfileKey) -> SweepResult,
{
    sched.poll(now, snapshots);
    let mut swept = Vec::new();
    while let Some(target) = sched.next_to_run(snapshots) {
        let result = outcome_for(&target);
        let fingerprint = snapshots
            .iter()
            .find(|s| s.key == target)
            .map(|s| s.credential_fingerprint.clone())
            .unwrap_or_default();
        let record = sched.record_result(&target, now, &fingerprint, &result);
        // Deliverable 2: the outcome is recorded per (provider, profile) in
        // the same columns `ah chat-history status` reads.
        store
            .record_backfill_sweep_report(&target.provider, &target.profile_name, &record)
            .await
            .expect("record the sweep outcome");
        swept.push(target);
    }
    swept.sort();
    swept
}

/// The recorded status of one `(provider, profile)`, as `ah chat-history
/// status` reads it.
async fn profile_status(
    store: &EncryptedChatHistoryStore,
    provider: &str,
    profile: &str,
) -> BackfillProfileStatus {
    store
        .list_backfill_profile_statuses()
        .await
        .expect("list statuses")
        .into_iter()
        .find(|s| s.provider == provider && s.profile_name == profile)
        .unwrap_or_else(|| panic!("no recorded status for {provider}/{profile}"))
}

/// Deliverable 1: with `[ask] backfill-history` off, no sweep runs over several
/// intervals; turning it on schedules a sweep per profile; turning it off
/// cancels pending sweeps.
#[tokio::test]
async fn test_daemon_backfill_schedules_only_when_enabled() {
    let store = TestStore::new();
    let store = store.open().await;
    let snaps = vec![snap("claude", "work"), snap("chatgpt", "work")];

    // Off by default: no sweep runs over several intervals, however much time
    // passes. The fake runner would panic if it were ever consulted.
    let mut sched = BackfillScheduler::new(cfg(false));
    assert!(!sched.is_enabled());
    for i in 0..4 {
        let swept = drive_tick(&mut sched, &store, t(i * 60), &snaps, |target| {
            panic!("the disabled scheduler ran a sweep for {target:?}")
        })
        .await;
        assert!(swept.is_empty(), "disabled scheduler swept at interval {i}");
    }

    // Turning it on schedules one sweep per profile.
    sched.reconfigure(cfg(true));
    let swept = drive_tick(&mut sched, &store, t(300), &snaps, |_| SweepResult::ok()).await;
    assert_eq!(swept, vec![key("chatgpt", "work"), key("claude", "work")]);

    // Within the interval neither profile is due again.
    let swept = drive_tick(&mut sched, &store, t(330), &snaps, |target| {
        panic!("swept {target:?} again within the interval")
    })
    .await;
    assert!(swept.is_empty());

    // After the interval both are due once more.
    let swept = drive_tick(&mut sched, &store, t(360), &snaps, |_| SweepResult::ok()).await;
    assert_eq!(swept, vec![key("chatgpt", "work"), key("claude", "work")]);

    // Turning it off cancels pending sweeps: a poll queues both (the interval
    // has long since passed), then disabling empties the queue before any run.
    sched.reconfigure(cfg(true));
    assert_eq!(
        sched.poll(t(10_000), &snaps).len(),
        2,
        "both should be pending"
    );
    sched.reconfigure(cfg(false));
    assert!(
        sched.poll(t(10_000), &snaps).is_empty(),
        "disabling did not cancel the pending sweeps"
    );
    assert!(
        sched.next_to_run(&snaps).is_none(),
        "a cancelled sweep still ran"
    );
}

/// Deliverable 3 / the required negative-control test: a profile whose last
/// recorded sweep ended `not-authenticated` is not swept again until its
/// credentials change.
#[tokio::test]
async fn test_daemon_backfill_skips_not_authenticated_profiles() {
    let store = TestStore::new();
    let store = store.open().await;

    let mut sched = BackfillScheduler::new(cfg(true));
    // One profile, credentials fingerprint `fp-1`. Its pre-sweep auth snapshot
    // looks fine; the sweep itself discovers it is signed out.
    let before = snap("claude", "work");
    let snaps = vec![before.clone()];

    // First sweep runs and reports not-authenticated; the outcome is recorded
    // for `ah chat-history status`.
    let swept = drive_tick(&mut sched, &store, t(0), &snaps, |_| {
        SweepResult::with_reason(SweepReason::SignedOut)
    })
    .await;
    assert_eq!(swept, vec![key("claude", "work")]);
    assert_eq!(
        profile_status(&store, "claude", "work").await.effective_outcome(),
        Some("not-authenticated"),
    );

    // It is not swept again while its credentials are unchanged, even after
    // several intervals pass. The fake runner panics if the scheduler sweeps.
    for i in 1..=4 {
        let swept = drive_tick(&mut sched, &store, t(i * 60), &snaps, |target| {
            panic!("swept not-authenticated {target:?} without a credential change")
        })
        .await;
        assert!(
            swept.is_empty(),
            "not-authenticated profile swept again at interval {i}"
        );
    }

    // Its credentials change (a refreshed session, a new fingerprint): it is
    // eligible again and the next sweep runs and succeeds.
    let mut refreshed = before.clone();
    refreshed.credential_fingerprint = "fp-2".to_string();
    let snaps2 = vec![refreshed];
    let swept = drive_tick(&mut sched, &store, t(600), &snaps2, |_| SweepResult::ok()).await;
    assert_eq!(swept, vec![key("claude", "work")]);
    assert_eq!(
        profile_status(&store, "claude", "work").await.effective_outcome(),
        Some("ok"),
    );
}
