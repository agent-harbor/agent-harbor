// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The store of the Fleet Balance remedies, their snoozes and standing rules
//! (`fleet_remedies`, `fleet_remedy_snoozes`, `fleet_remedy_rules`;
//! `specs/Fleet-Balance/Remedies.md`, FBAL-M4).
//!
//! # Mocks
//!
//! None. Every test runs against the real migrated schema, on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each test uses fresh
//! organization ids, so tests sharing the cluster's database never see each
//! other's rows. The store runs in a transaction of a plain pooled
//! connection here; the forced tenant floor the hosted request role adds on
//! PostgreSQL is converged by `ah-migrate` (`REQUEST_SIGNED_TENANT_TABLES`)
//! and proved through the real request login in
//! `crates/ah-rest-server/tests/draft_store_request_role_pg.rs`.
//!
//! Records change through the balance model's lifecycle
//! (`ah_fleet_balance::remedies::lifecycle::apply`) inside
//! [`FleetRemedies::modify`], as the server does.

#[path = "support/test_log.rs"]
mod test_log;

use ah_fleet_balance::remedies::lifecycle::{ApplyRefused, RemedyEvent, apply};
use ah_local_db::{
    Database, FleetRemedies, PoolConfig, PostgresConfig, RemedyInserted, RemedyListFilter,
    RemedyModified, RemedyReplaced, RemedyRow, RemedySnooze, SslMode,
};
use ah_rest_api_contract::fleet_remedies::{
    AcceptedBy, Remedy, RemedyAutonomy, RemedyCategory, RemedyId, RemedyOption, RemedyStatus,
};
use chrono::{DateTime, Duration, SecondsFormat, TimeZone, Utc};
use test_log::TestLog;

fn org() -> String {
    format!("org-{}", uuid::Uuid::new_v4().simple())
}

async fn open_sqlite(path: &std::path::Path) -> Database {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open SQLite")
}

async fn open_postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 8,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 9, 8, 0, 0).single().expect("valid time")
}

fn stored(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

/// A remedy record `n` of `action` in `pool`.
fn remedy(n: u8, action: &str, pool: &str, status: RemedyStatus) -> Remedy {
    Remedy {
        id: RemedyId::from_parts(t0().timestamp_millis(), [n; 10]),
        kind: RemedyCategory::of_action(action).expect("catalogue name"),
        action: action.to_string(),
        pool: pool.to_string(),
        condition: format!("balance:deficit:{pool}:test"),
        options: vec![RemedyOption {
            effect_sessions: 4.0,
            time_to_effect_seconds: 600,
            price: None,
            detail: serde_json::json!({}),
        }],
        autonomy: RemedyAutonomy::Prepare,
        status,
        accepted_by: None,
        accepted_option: None,
        accepted_at: None,
        evidence: Vec::new(),
        created_at: t0(),
        updated_at: t0(),
        summary: "Get more throughput by testing".to_string(),
        runs_inline: false,
        href: None,
    }
}

/// The row of `remedy`, as the server writes it.
fn row(remedy: &Remedy, offer_rank: Option<i64>) -> RemedyRow {
    RemedyRow {
        id: remedy.id.to_string(),
        kind: remedy.kind.as_str().to_string(),
        action: remedy.action.clone(),
        pool: remedy.pool.clone(),
        status: remedy.status.as_str().to_string(),
        offer_rank,
        document: serde_json::to_string(remedy).expect("serialize"),
        created_at: stored(remedy.created_at),
        updated_at: stored(remedy.updated_at),
    }
}

/// The change the server makes: read the record, apply `event` at `now`
/// through the lifecycle, write it back.
fn step(
    event: RemedyEvent,
    now: DateTime<Utc>,
) -> impl FnOnce(RemedyRow) -> Result<RemedyRow, ApplyRefused> {
    move |current| {
        let mut remedy: Remedy = serde_json::from_str(&current.document).expect("a remedy");
        apply(&mut remedy, &event, now)?;
        Ok(row(&remedy, current.offer_rank))
    }
}

/// Insert, find, list with filters in rank order, the lifecycle through
/// `modify` with its compare-and-swap, snoozes and rules, and the scoping by
/// organization.
async fn remedies(log: &mut TestLog, db: &Database) {
    let (org_a, org_b) = (org(), org());
    let offered = remedy(1, "compute.rent_managed", "any", RemedyStatus::Offered);
    let first = remedy(2, "backlog.plan", "macos", RemedyStatus::Offered);
    let proposed = remedy(3, "inference.sign_in", "any", RemedyStatus::Proposed);
    let mut tx = db.pool().begin().await.expect("transaction A");
    for (record, rank) in [(&offered, Some(1)), (&first, Some(0)), (&proposed, None)] {
        let inserted = FleetRemedies::insert(tx.as_mut(), &org_a, &row(record, rank))
            .await
            .expect("insert");
        assert_eq!(inserted, RemedyInserted::Stored);
    }
    assert_eq!(
        FleetRemedies::insert(tx.as_mut(), &org_a, &row(&offered, None))
            .await
            .expect("insert"),
        RemedyInserted::IdTaken,
        "an id is stored once"
    );
    let mut empty = row(&offered, None);
    empty.pool.clear();
    assert!(FleetRemedies::insert(tx.as_mut(), &org_a, &empty).await.is_err());
    // The schema refuses an empty organization, on SQLite as on PostgreSQL.
    // In a transaction of its own: a refused statement aborts a PostgreSQL
    // transaction.
    {
        let mut refused = db.pool().begin().await.expect("transaction");
        assert!(
            FleetRemedies::insert(refused.as_mut(), "", &row(&proposed, None))
                .await
                .is_err(),
            "an empty org_id is refused"
        );
    }

    let all = FleetRemedies::list(tx.as_mut(), &org_a, &RemedyListFilter::default())
        .await
        .expect("list");
    log.record(format!(
        "listed: {:?}",
        all.iter().map(|r| &r.id).collect::<Vec<_>>()
    ));
    assert_eq!(
        all.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec![first.id.as_str(), offered.id.as_str(), proposed.id.as_str()],
        "rank order, the unranked last"
    );
    let offered_only = FleetRemedies::list(
        tx.as_mut(),
        &org_a,
        &RemedyListFilter {
            status: Some("offered".to_string()),
            kind: Some("compute".to_string()),
        },
    )
    .await
    .expect("filtered list");
    assert_eq!(offered_only, vec![row(&offered, Some(1))]);
    // The status filter alone: only the proposed row.
    let proposed_only = FleetRemedies::list(
        tx.as_mut(),
        &org_a,
        &RemedyListFilter {
            status: Some("proposed".to_string()),
            kind: None,
        },
    )
    .await
    .expect("status-filtered list");
    assert_eq!(proposed_only, vec![row(&proposed, None)]);

    // A lifecycle step through `modify`: accepted, with its option.
    let accept = RemedyEvent::Accepted {
        by: AcceptedBy::Person("alice".to_string()),
        option: 0,
    };
    let now = t0() + Duration::minutes(5);
    let modified =
        FleetRemedies::modify(tx.as_mut(), &org_a, offered.id.as_str(), step(accept, now))
            .await
            .expect("modify");
    let RemedyModified::Stored(after) = modified else {
        panic!("the step is stored: {modified:?}");
    };
    assert_eq!(after.status, "accepted");
    assert_eq!(after.updated_at, stored(now));
    assert_eq!(after.created_at, stored(t0()), "created_at never changes");
    let found = FleetRemedies::find(tx.as_mut(), &org_a, offered.id.as_str())
        .await
        .expect("find")
        .expect("present");
    assert_eq!(found, after);
    let reread: Remedy = serde_json::from_str(&found.document).expect("a remedy");
    assert_eq!(
        reread.accepted_by,
        Some(AcceptedBy::Person("alice".to_string()))
    );

    // A refused step changes nothing.
    let refused = FleetRemedies::modify(
        tx.as_mut(),
        &org_a,
        offered.id.as_str(),
        step(RemedyEvent::RankedIn, now),
    )
    .await
    .expect("modify");
    assert!(matches!(
        refused,
        RemedyModified::Refused(ApplyRefused::Transition(_))
    ));
    assert_eq!(
        FleetRemedies::find(tx.as_mut(), &org_a, offered.id.as_str())
            .await
            .expect("find"),
        Some(after.clone())
    );

    // The compare-and-swap: a write computed from the record before the
    // step is stale, even with the same clock reading.
    let mut lost = row(&offered, Some(1));
    lost.status = "dismissed".to_string();
    assert_eq!(
        FleetRemedies::replace(tx.as_mut(), &org_a, &row(&offered, Some(1)), &lost)
            .await
            .expect("replace"),
        RemedyReplaced::Stale
    );
    let mut same_clock = after.clone();
    same_clock.document = same_clock.document.replace("accepted", "accepted ");
    assert_eq!(
        FleetRemedies::replace(tx.as_mut(), &org_a, &same_clock, &lost)
            .await
            .expect("replace"),
        RemedyReplaced::Stale,
        "the document is part of the token"
    );
    assert_eq!(
        FleetRemedies::modify(
            tx.as_mut(),
            &org_a,
            "rem_missing",
            step(RemedyEvent::Started, now)
        )
        .await
        .expect("modify"),
        RemedyModified::NotFound
    );

    // Snoozes are kept per (pool, action) with who dismissed, and replaced
    // by a later one.
    let until = stored(now + Duration::hours(24));
    let snooze = |until: &str, remedy_id: &str, by: &str| RemedySnooze {
        pool: "any".to_string(),
        action: "compute.rent_managed".to_string(),
        snoozed_until: until.to_string(),
        remedy_id: remedy_id.to_string(),
        dismissed_by: by.to_string(),
    };
    FleetRemedies::snooze(tx.as_mut(), &org_a, &snooze(&until, "rem_1", "alice"))
        .await
        .expect("snooze");
    let later = stored(now + Duration::days(7));
    FleetRemedies::snooze(tx.as_mut(), &org_a, &snooze(&later, "rem_2", "bob"))
        .await
        .expect("snooze again");
    assert!(
        FleetRemedies::snooze(tx.as_mut(), &org_a, &snooze(&later, "rem_3", ""))
            .await
            .is_err(),
        "a dismissal names who dismissed it"
    );
    assert_eq!(
        FleetRemedies::snoozed_until(tx.as_mut(), &org_a, "any", "compute.rent_managed")
            .await
            .expect("read"),
        Some(later.clone())
    );
    assert_eq!(
        FleetRemedies::snooze_of(tx.as_mut(), &org_a, "any", "compute.rent_managed")
            .await
            .expect("read"),
        Some(snooze(&later, "rem_2", "bob"))
    );
    assert_eq!(
        FleetRemedies::snoozed_until(tx.as_mut(), &org_a, "macos", "compute.rent_managed")
            .await
            .expect("read"),
        None,
        "per pool"
    );

    // Rules: recorded once, listed, removed.
    assert!(
        FleetRemedies::add_rule(tx.as_mut(), &org_a, "any", "backlog.hunt", "alice", &until)
            .await
            .expect("rule")
    );
    assert!(
        !FleetRemedies::add_rule(tx.as_mut(), &org_a, "any", "backlog.hunt", "bob", &until)
            .await
            .expect("rule again")
    );
    assert!(
        FleetRemedies::add_rule(tx.as_mut(), &org_a, "any", "x.y", "", &until)
            .await
            .is_err()
    );
    assert!(
        FleetRemedies::has_rule(tx.as_mut(), &org_a, "any", "backlog.hunt")
            .await
            .expect("has")
    );
    let rules = FleetRemedies::list_rules(tx.as_mut(), &org_a).await.expect("rules");
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].created_by, "alice");
    tx.commit().await.expect("commit A");

    // Another organization sees and changes nothing of A's.
    let mut tx = db.pool().begin().await.expect("transaction B");
    assert!(
        FleetRemedies::list(tx.as_mut(), &org_b, &RemedyListFilter::default())
            .await
            .expect("list B")
            .is_empty()
    );
    assert_eq!(
        FleetRemedies::find(tx.as_mut(), &org_b, offered.id.as_str())
            .await
            .expect("find"),
        None
    );
    assert_eq!(
        FleetRemedies::modify(
            tx.as_mut(),
            &org_b,
            offered.id.as_str(),
            step(RemedyEvent::Started, now)
        )
        .await
        .expect("modify"),
        RemedyModified::NotFound
    );
    assert_eq!(
        FleetRemedies::replace(tx.as_mut(), &org_b, &after, &lost)
            .await
            .expect("replace"),
        RemedyReplaced::Stale
    );
    assert_eq!(
        FleetRemedies::snoozed_until(tx.as_mut(), &org_b, "any", "compute.rent_managed")
            .await
            .expect("read"),
        None
    );
    assert!(
        !FleetRemedies::has_rule(tx.as_mut(), &org_b, "any", "backlog.hunt")
            .await
            .expect("has")
    );
    assert!(
        !FleetRemedies::remove_rule(tx.as_mut(), &org_b, "any", "backlog.hunt")
            .await
            .expect("remove as B")
    );
    tx.commit().await.expect("commit B");

    let mut tx = db.pool().begin().await.expect("transaction A");
    assert!(
        FleetRemedies::remove_rule(tx.as_mut(), &org_a, "any", "backlog.hunt")
            .await
            .expect("remove")
    );
    assert!(
        !FleetRemedies::has_rule(tx.as_mut(), &org_a, "any", "backlog.hunt")
            .await
            .expect("has")
    );
    assert_eq!(
        FleetRemedies::find(tx.as_mut(), &org_a, offered.id.as_str())
            .await
            .expect("find")
            .map(|row| row.status),
        Some("accepted".to_string()),
        "B changed nothing"
    );
    tx.commit().await.expect("commit A");
}

#[tokio::test]
async fn fleet_remedy_store_sqlite() {
    let mut log = TestLog::new("fleet_remedy_store_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = open_sqlite(&dir.path().join("fleet-remedies.db")).await;
    remedies(&mut log, &db).await;
}

#[tokio::test]
async fn fleet_remedy_store_postgres() {
    let mut log = TestLog::new("fleet_remedy_store_postgres");
    let db = open_postgres().await;
    remedies(&mut log, &db).await;
}
