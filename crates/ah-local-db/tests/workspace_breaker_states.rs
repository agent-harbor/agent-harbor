// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorded state of each workspace's spend circuit breaker
//! (`workspace_breaker_states`, `specs/Spend-Circuit-Breakers.md`
//! §"Workspace-Template Circuit Breaker", milestone M6), through
//! [`WorkspaceBreakerStore`].
//!
//! What the store promises (module docs of `workspace_breakers`):
//!
//! - one row per window epoch (`window_start_ms`) of each `daily` or `monthly`
//!   window, and no other window kind;
//! - only a transition writes: the first measurement of an epoch, or one in
//!   another state than the recorded one, and `record` returns `true` for
//!   exactly that call;
//! - reads return the reading of the last transition, oldest epoch first.
//!
//! # Mocks
//!
//! None: every test runs against the real migrated schema of an in-memory
//! SQLite database.

#[path = "support/test_log.rs"]
mod test_log;

use ah_domain_types::spend::SpendWindowKind;
use ah_local_db::{
    Database, WorkspaceBreakerReading, WorkspaceBreakerRecord, WorkspaceBreakerState,
    WorkspaceBreakerStore,
};
use test_log::TestLog;

/// 2026-10-01T00:00:00Z, the start of a month and of a day.
const OCT_1: i64 = 1_790_812_800_000;
const DAY_MS: i64 = 86_400_000;

fn reading(
    org_id: &str,
    workspace_uid: &str,
    window_kind: SpendWindowKind,
    window_start_ms: i64,
    state: WorkspaceBreakerState,
    measured_at_ms: i64,
) -> WorkspaceBreakerReading {
    let ceiling_microdollars = match state {
        WorkspaceBreakerState::Unlimited => None,
        _ => Some(5_000_000),
    };
    let spent_microdollars = match state {
        WorkspaceBreakerState::Tripped => 5_250_000,
        _ => 1_250_000,
    };
    WorkspaceBreakerReading {
        org_id: org_id.to_string(),
        workspace_uid: workspace_uid.to_string(),
        window_kind,
        window_start_ms,
        state,
        ceiling_microdollars,
        spent_microdollars,
        measured_at_ms,
    }
}

fn readings(records: &[WorkspaceBreakerRecord]) -> Vec<WorkspaceBreakerReading> {
    records.iter().map(|record| record.reading.clone()).collect()
}

/// Fails if the stored spelling of a breaker state stops round-tripping, or
/// if an unknown spelling parses.
#[test]
fn breaker_states_round_trip_through_their_stored_spelling() {
    let mut log = TestLog::new("workspace_breaker_state_spellings");
    for (state, spelling) in [
        (WorkspaceBreakerState::Unlimited, "unlimited"),
        (WorkspaceBreakerState::Armed, "armed"),
        (WorkspaceBreakerState::Tripped, "tripped"),
    ] {
        log.record(format!("{state:?} is stored as {spelling:?}"));
        assert_eq!(state.as_str(), spelling);
        assert_eq!(WorkspaceBreakerState::parse(spelling), Some(state));
    }
    for unknown in ["", "Armed", "trip", "open"] {
        assert_eq!(WorkspaceBreakerState::parse(unknown), None, "{unknown:?}");
    }
}

/// Fails if the first measurement of an epoch is not recorded (and reported)
/// as a transition, or if any field of the reading is not stored as given.
#[tokio::test]
async fn the_first_measurement_of_an_epoch_is_recorded_whole() {
    let mut log = TestLog::new("workspace_breaker_first_measurement");
    let db = Database::open_in_memory().await.expect("open database");
    let store = WorkspaceBreakerStore::new(db.pool());

    let armed = reading(
        "org-a",
        "ws_01",
        SpendWindowKind::Daily,
        OCT_1,
        WorkspaceBreakerState::Armed,
        OCT_1 + 60_000,
    );
    assert!(
        store.record(&armed).await.expect("record"),
        "first measurement"
    );
    let unlimited = reading(
        "org-a",
        "ws_01",
        SpendWindowKind::Monthly,
        OCT_1,
        WorkspaceBreakerState::Unlimited,
        OCT_1 + 61_000,
    );
    assert!(
        store.record(&unlimited).await.expect("record"),
        "another window"
    );

    let got = store
        .get("org-a", "ws_01", SpendWindowKind::Daily, OCT_1)
        .await
        .expect("get")
        .expect("the daily epoch is recorded");
    log.record(format!("daily: {got:?}"));
    assert_eq!(got.reading, armed);
    let got = store
        .get("org-a", "ws_01", SpendWindowKind::Monthly, OCT_1)
        .await
        .expect("get")
        .expect("the monthly epoch is recorded");
    log.record(format!("monthly: {got:?}"));
    assert_eq!(got.reading, unlimited, "an unlimited window has no ceiling");
    assert_eq!(got.reading.ceiling_microdollars, None);
}

/// Fails if a measurement in the recorded state writes (or reports a
/// transition), or if a change of state is not written and reported once.
#[tokio::test]
async fn only_a_transition_writes_and_is_reported() {
    let mut log = TestLog::new("workspace_breaker_transitions");
    let db = Database::open_in_memory().await.expect("open database");
    let store = WorkspaceBreakerStore::new(db.pool());

    let first = reading(
        "org-a",
        "ws_01",
        SpendWindowKind::Daily,
        OCT_1,
        WorkspaceBreakerState::Armed,
        OCT_1 + 1_000,
    );
    assert!(store.record(&first).await.expect("record"));

    // The same state measured later, with more spend: no transition.
    let same = WorkspaceBreakerReading {
        spent_microdollars: 2_000_000,
        measured_at_ms: OCT_1 + 2_000,
        ..first.clone()
    };
    assert!(!store.record(&same).await.expect("record"), "no transition");
    let stored = store
        .get("org-a", "ws_01", SpendWindowKind::Daily, OCT_1)
        .await
        .expect("get")
        .expect("recorded");
    log.record(format!("after a same-state measurement: {stored:?}"));
    assert_eq!(
        stored.reading, first,
        "a same-state measurement writes nothing"
    );

    // The trip of the epoch is a transition, recorded once.
    let tripped = reading(
        "org-a",
        "ws_01",
        SpendWindowKind::Daily,
        OCT_1,
        WorkspaceBreakerState::Tripped,
        OCT_1 + 3_000,
    );
    assert!(store.record(&tripped).await.expect("record"), "the trip");
    let again = WorkspaceBreakerReading {
        measured_at_ms: OCT_1 + 4_000,
        ..tripped.clone()
    };
    assert!(
        !store.record(&again).await.expect("record"),
        "the trip is recorded once"
    );
    let stored = store
        .get("org-a", "ws_01", SpendWindowKind::Daily, OCT_1)
        .await
        .expect("get")
        .expect("recorded");
    log.record(format!("after the trip: {stored:?}"));
    assert_eq!(
        stored.reading, tripped,
        "the reading of the last transition"
    );

    // A raised ceiling re-arms the epoch: another transition.
    let rearmed = WorkspaceBreakerReading {
        state: WorkspaceBreakerState::Armed,
        ceiling_microdollars: Some(10_000_000),
        measured_at_ms: OCT_1 + 5_000,
        ..tripped.clone()
    };
    assert!(store.record(&rearmed).await.expect("record"), "re-armed");
    let stored = store
        .get("org-a", "ws_01", SpendWindowKind::Daily, OCT_1)
        .await
        .expect("get")
        .expect("recorded");
    assert_eq!(stored.reading, rearmed);

    // The next epoch starts with a row of its own; the old one keeps its state.
    let next_day = reading(
        "org-a",
        "ws_01",
        SpendWindowKind::Daily,
        OCT_1 + DAY_MS,
        WorkspaceBreakerState::Armed,
        OCT_1 + DAY_MS + 1,
    );
    assert!(
        store.record(&next_day).await.expect("record"),
        "a new epoch"
    );
    let listed = store.list("org-a", "ws_01").await.expect("list");
    log.record(format!("list: {listed:?}"));
    assert_eq!(readings(&listed), vec![rearmed, next_day]);
}

/// Fails if the reads stop being scoped to their organization, workspace,
/// window kind and epoch, or if `list` stops ordering by epoch and then by
/// window kind.
#[tokio::test]
async fn reads_are_scoped_and_ordered() {
    let mut log = TestLog::new("workspace_breaker_reads");
    let db = Database::open_in_memory().await.expect("open database");
    let store = WorkspaceBreakerStore::new(db.pool());

    let monthly = reading(
        "org-a",
        "ws_01",
        SpendWindowKind::Monthly,
        OCT_1,
        WorkspaceBreakerState::Armed,
        OCT_1 + 10,
    );
    let second_day = reading(
        "org-a",
        "ws_01",
        SpendWindowKind::Daily,
        OCT_1 + DAY_MS,
        WorkspaceBreakerState::Tripped,
        OCT_1 + DAY_MS + 10,
    );
    let first_day = reading(
        "org-a",
        "ws_01",
        SpendWindowKind::Daily,
        OCT_1,
        WorkspaceBreakerState::Armed,
        OCT_1 + 20,
    );
    let other_workspace = reading(
        "org-a",
        "ws_02",
        SpendWindowKind::Daily,
        OCT_1,
        WorkspaceBreakerState::Tripped,
        OCT_1 + 30,
    );
    let other_org = reading(
        "org-b",
        "ws_01",
        SpendWindowKind::Daily,
        OCT_1,
        WorkspaceBreakerState::Unlimited,
        OCT_1 + 40,
    );
    for written in [
        &monthly,
        &second_day,
        &first_day,
        &other_workspace,
        &other_org,
    ] {
        assert!(store.record(written).await.expect("record"));
    }

    let listed = store.list("org-a", "ws_01").await.expect("list");
    log.record(format!("org-a/ws_01: {listed:?}"));
    assert_eq!(
        readings(&listed),
        vec![first_day.clone(), monthly.clone(), second_day.clone()],
        "oldest epoch first, daily before monthly at the same start"
    );
    assert_eq!(
        readings(&store.list("org-b", "ws_01").await.expect("list")),
        vec![other_org.clone()]
    );
    assert!(store.list("org-c", "ws_01").await.expect("list").is_empty());

    for (org, workspace, kind, start) in [
        ("org-a", "ws_01", SpendWindowKind::Monthly, OCT_1 + DAY_MS),
        ("org-a", "ws_03", SpendWindowKind::Daily, OCT_1),
        ("org-c", "ws_01", SpendWindowKind::Daily, OCT_1),
    ] {
        assert_eq!(
            store.get(org, workspace, kind, start).await.expect("get"),
            None,
            "{org}/{workspace}/{kind:?}/{start}"
        );
    }
    assert_eq!(
        store
            .get("org-b", "ws_01", SpendWindowKind::Daily, OCT_1)
            .await
            .expect("get")
            .map(|record| record.reading),
        Some(other_org)
    );
}

/// Fails if `list_tripped_since` returns an epoch that is not tripped or that
/// starts before the bound, misses one that starts exactly at it, or stops
/// ordering by organization, workspace, epoch and window kind.
#[tokio::test]
async fn tripped_epochs_since_a_bound_span_every_workspace() {
    let mut log = TestLog::new("workspace_breaker_tripped_since");
    let db = Database::open_in_memory().await.expect("open database");
    let store = WorkspaceBreakerStore::new(db.pool());

    let before_bound = reading(
        "org-a",
        "ws_01",
        SpendWindowKind::Daily,
        OCT_1 - DAY_MS,
        WorkspaceBreakerState::Tripped,
        OCT_1 - 1,
    );
    let at_bound_monthly = reading(
        "org-b",
        "ws_09",
        SpendWindowKind::Monthly,
        OCT_1,
        WorkspaceBreakerState::Tripped,
        OCT_1 + 1,
    );
    let at_bound_daily = reading(
        "org-b",
        "ws_09",
        SpendWindowKind::Daily,
        OCT_1,
        WorkspaceBreakerState::Tripped,
        OCT_1 + 2,
    );
    let later = reading(
        "org-a",
        "ws_02",
        SpendWindowKind::Daily,
        OCT_1 + DAY_MS,
        WorkspaceBreakerState::Tripped,
        OCT_1 + DAY_MS,
    );
    let armed = reading(
        "org-a",
        "ws_01",
        SpendWindowKind::Daily,
        OCT_1,
        WorkspaceBreakerState::Armed,
        OCT_1 + 3,
    );
    let unlimited = reading(
        "org-a",
        "ws_01",
        SpendWindowKind::Monthly,
        OCT_1,
        WorkspaceBreakerState::Unlimited,
        OCT_1 + 4,
    );
    for written in [
        &before_bound,
        &at_bound_monthly,
        &at_bound_daily,
        &later,
        &armed,
        &unlimited,
    ] {
        assert!(store.record(written).await.expect("record"));
    }

    let tripped = store.list_tripped_since(OCT_1).await.expect("list tripped");
    log.record(format!("tripped since {OCT_1}: {tripped:?}"));
    assert_eq!(
        readings(&tripped),
        vec![later, at_bound_daily, at_bound_monthly],
        "ordered by organization, workspace, epoch and window kind"
    );
    assert_eq!(
        store.list_tripped_since(OCT_1 - DAY_MS).await.expect("list tripped").len(),
        4,
        "the earlier epoch starts exactly at the lower bound"
    );
}

/// Fails if a reading the breaker cannot hold is accepted: a window kind other
/// than daily or monthly, a missing organization or workspace, or an amount
/// beyond the stored range.
#[tokio::test]
async fn readings_the_breaker_cannot_hold_are_refused() {
    let mut log = TestLog::new("workspace_breaker_refusals");
    let db = Database::open_in_memory().await.expect("open database");
    let store = WorkspaceBreakerStore::new(db.pool());
    let valid = reading(
        "org-a",
        "ws_01",
        SpendWindowKind::Daily,
        OCT_1,
        WorkspaceBreakerState::Armed,
        OCT_1,
    );

    let mut refused = Vec::new();
    for kind in [
        SpendWindowKind::Weekly,
        SpendWindowKind::PerBranch,
        SpendWindowKind::PerCampaign,
    ] {
        refused.push((
            format!("{kind:?} window"),
            WorkspaceBreakerReading {
                window_kind: kind,
                ..valid.clone()
            },
        ));
    }
    refused.push((
        "no organization".to_string(),
        WorkspaceBreakerReading {
            org_id: String::new(),
            ..valid.clone()
        },
    ));
    refused.push((
        "no workspace".to_string(),
        WorkspaceBreakerReading {
            workspace_uid: String::new(),
            ..valid.clone()
        },
    ));
    refused.push((
        "a ceiling beyond i64".to_string(),
        WorkspaceBreakerReading {
            ceiling_microdollars: Some(u64::MAX),
            ..valid.clone()
        },
    ));
    refused.push((
        "spend beyond i64".to_string(),
        WorkspaceBreakerReading {
            spent_microdollars: u64::try_from(i64::MAX).expect("fits") + 1,
            ..valid.clone()
        },
    ));
    for (what, reading) in &refused {
        let outcome = store.record(reading).await;
        log.record(format!("{what}: {outcome:?}"));
        assert!(outcome.is_err(), "{what} must be refused, got {outcome:?}");
    }
    assert!(
        store.list("org-a", "ws_01").await.expect("list").is_empty(),
        "a refused reading writes nothing"
    );

    // The largest amounts the column holds are accepted and read back.
    let largest = WorkspaceBreakerReading {
        ceiling_microdollars: Some(u64::try_from(i64::MAX).expect("fits")),
        spent_microdollars: u64::try_from(i64::MAX).expect("fits"),
        ..valid
    };
    assert!(store.record(&largest).await.expect("record"));
    assert_eq!(
        readings(&store.list("org-a", "ws_01").await.expect("list")),
        vec![largest]
    );
}
