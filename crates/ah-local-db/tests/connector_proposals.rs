// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The connector proposal store (`specs/Department-SaaS-Connectors.md`
//! § Approval Proposals, "The proposal store is what runs"; migration
//! `20261112000200_connector_proposals`) on both database backends.
//!
//! What it proves, at the storage layer the REST server's state machine runs
//! on: a proposal is recorded once; of many writers racing one revision
//! exactly one is written, and the claim it takes is logged with it; only the
//! holder of the live claim can record an outcome, and a superseded executor's
//! outcome is kept in its own effect-log row without touching the proposal;
//! the database itself refuses a claim token without an `executing` state;
//! every read is scoped to the organization; and everything is still there
//! after the database is closed and opened again.
//!
//! # Mocks
//!
//! None. Every scenario runs against the real migrated schema, on a SQLite
//! file and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by
//! the ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each scenario uses fresh
//! proposal ids and a fresh organization, so scenarios sharing the cluster's
//! database never see each other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use std::path::Path;

use ah_local_db::{
    ConnectorProposalFilter, ConnectorProposalRow, ConnectorProposalStore, Database, EffectOutcome,
    NewEffectClaim, PoolConfig, PostgresConfig, ProposalOutcomeWrite, SslMode,
};
use test_log::TestLog;

async fn open_sqlite(path: &Path) -> Database {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open SQLite")
}

fn postgres_url() -> String {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    url
}

async fn open_postgres() -> Database {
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
    Database::open_postgres(&postgres_url(), &config)
        .await
        .expect("postgres opens and migrates")
}

fn fresh(prefix: &str) -> String {
    format!("{prefix}{}", uuid::Uuid::new_v4().simple())
}

fn pending(id: &str, org: &str, department: &str) -> ConnectorProposalRow {
    ConnectorProposalRow {
        id: id.to_string(),
        org_id: org.to_string(),
        session_id: Some("session-1".to_string()),
        extension: "stripe-finance".to_string(),
        department: department.to_string(),
        tool: "stripe.refunds.create".to_string(),
        status: "pending".to_string(),
        execution_state: "not_started".to_string(),
        claim_token: None,
        revision: 1,
        document: format!("{{\"id\":\"{id}\",\"status\":\"pending\"}}"),
        created_at: "2026-11-12T10:00:00Z".to_string(),
        updated_at: "2026-11-12T10:00:00Z".to_string(),
    }
}

/// `row` claimed under `token`, one revision on.
fn claimed(row: &ConnectorProposalRow, token: &str) -> ConnectorProposalRow {
    ConnectorProposalRow {
        status: "approved".to_string(),
        execution_state: "executing".to_string(),
        claim_token: Some(token.to_string()),
        revision: row.revision + 1,
        document: format!("{{\"id\":\"{}\",\"claim\":\"{token}\"}}", row.id),
        updated_at: "2026-11-12T10:01:00Z".to_string(),
        ..row.clone()
    }
}

fn claim(token: &str, at: &str) -> NewEffectClaim {
    NewEffectClaim {
        claim_token: token.to_string(),
        claimed_at: at.to_string(),
        lease_seconds: 180,
    }
}

/// `row` with its effect ended as `state`, one revision on.
fn ended(row: &ConnectorProposalRow, state: &str) -> ConnectorProposalRow {
    ConnectorProposalRow {
        execution_state: state.to_string(),
        claim_token: None,
        revision: row.revision + 1,
        document: format!("{{\"id\":\"{}\",\"state\":\"{state}\"}}", row.id),
        updated_at: "2026-11-12T10:02:00Z".to_string(),
        ..row.clone()
    }
}

fn outcome(state: &str, note: &str) -> EffectOutcome {
    EffectOutcome {
        outcome: state.to_string(),
        result: format!("{{\"note\":\"{note}\"}}"),
        recorded_at: "2026-11-12T10:02:00Z".to_string(),
    }
}

/// A proposal is recorded once and read back exactly; another organization's
/// store sees none of it; the list filters by status and department.
async fn insert_once_and_scope(log: &mut TestLog, db: &Database) {
    let (org, other_org) = (fresh("org-"), fresh("org-"));
    let store = ConnectorProposalStore::new(db.pool(), &org);
    let first = pending(&fresh("prop_"), &org, "finance");
    let second = pending(&fresh("prop_"), &org, "marketing");
    assert!(store.insert(&first).await.expect("insert"));
    assert!(store.insert(&second).await.expect("insert"));
    let mut duplicate = first.clone();
    duplicate.document = "{\"replaced\":true}".to_string();
    assert!(
        !store.insert(&duplicate).await.expect("insert"),
        "an id that exists is not recorded again"
    );
    assert_eq!(
        store.get(&first.id).await.expect("get"),
        Some(first.clone())
    );

    let foreign = ConnectorProposalStore::new(db.pool(), &other_org);
    assert_eq!(foreign.get(&first.id).await.expect("get"), None);
    assert!(
        foreign
            .list(&ConnectorProposalFilter::default())
            .await
            .expect("list")
            .is_empty()
    );
    // Its own row under the same id, as another organization's store writes
    // it: the `org_id = ?` scope matches nothing, so nothing changes.
    let mut as_foreign = claimed(&first, "foreign");
    as_foreign.org_id = other_org.clone();
    assert!(
        !foreign
            .compare_and_swap(
                &as_foreign,
                1,
                Some(&claim("foreign", "2026-11-12T10:01:00Z"))
            )
            .await
            .expect("swap"),
        "another organization cannot change it"
    );
    assert!(
        store.effects(&first.id).await.expect("effects").is_empty(),
        "nor log a claim"
    );
    // And a store refuses outright a row naming another organization.
    assert!(foreign.compare_and_swap(&claimed(&first, "x"), 1, None).await.is_err());

    let all = store.list(&ConnectorProposalFilter::default()).await.expect("list");
    log.record(format!(
        "listed: {:?}",
        all.iter().map(|row| &row.id).collect::<Vec<_>>()
    ));
    let mut expected = vec![first.clone(), second.clone()];
    expected.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(all, expected);
    let finance = store
        .list(&ConnectorProposalFilter {
            department: Some("finance".to_string()),
            ..Default::default()
        })
        .await
        .expect("list");
    assert_eq!(finance, vec![first.clone()]);
    let approved = store
        .list(&ConnectorProposalFilter {
            status: Some("approved".to_string()),
            ..Default::default()
        })
        .await
        .expect("list");
    assert!(approved.is_empty());
}

/// Many writers race one revision, each taking its own claim: exactly one is
/// written, and the effect log holds exactly its claim.
async fn concurrent_claims(log: &mut TestLog, db: &Database) {
    let org = fresh("org-");
    let row = pending(&fresh("prop_"), &org, "finance");
    ConnectorProposalStore::new(db.pool(), &org).insert(&row).await.expect("insert");
    let mut writers = Vec::new();
    for writer in 0..16 {
        let (db, org, row) = (db.clone(), org.clone(), row.clone());
        writers.push(tokio::spawn(async move {
            let token = format!("token-{writer}");
            let next = claimed(&row, &token);
            let won = ConnectorProposalStore::new(db.pool(), &org)
                .compare_and_swap(
                    &next,
                    row.revision,
                    Some(&claim(&token, "2026-11-12T10:01:00Z")),
                )
                .await
                .expect("swap");
            (token, won)
        }));
    }
    let mut winners = Vec::new();
    for writer in writers {
        let (token, won) = writer.await.expect("writer task");
        if won {
            winners.push(token);
        }
    }
    log.record(format!("winners: {winners:?}"));
    assert_eq!(
        winners.len(),
        1,
        "exactly one claim is written: {winners:?}"
    );
    let store = ConnectorProposalStore::new(db.pool(), &org);
    let stored = store.get(&row.id).await.expect("get").expect("row");
    assert_eq!(stored.claim_token.as_deref(), Some(winners[0].as_str()));
    assert_eq!(stored.revision, 2);
    let effects = store.effects(&row.id).await.expect("effects");
    assert_eq!(effects.len(), 1, "{effects:?}");
    assert_eq!(effects[0].claim_token, winners[0]);
    assert_eq!(effects[0].lease_seconds, 180);
    assert_eq!(effects[0].outcome, None);
}

/// Only the live claim records an outcome. A takeover by a later claim makes
/// the first executor's outcome stale: it is refused on the proposal and kept,
/// superseded, in its own effect-log row; the newer claim records normally,
/// once.
async fn only_the_live_claim_records(log: &mut TestLog, db: &Database) {
    let org = fresh("org-");
    let store = ConnectorProposalStore::new(db.pool(), &org);
    let row = pending(&fresh("prop_"), &org, "finance");
    store.insert(&row).await.expect("insert");

    let a = claimed(&row, "token-a");
    assert!(
        store
            .compare_and_swap(&a, 1, Some(&claim("token-a", "2026-11-12T10:01:00Z")))
            .await
            .unwrap()
    );
    // A wrong token, or a stale revision, records nothing.
    assert_eq!(
        store
            .record_outcome(
                &ended(&a, "executed"),
                a.revision,
                "token-x",
                &outcome("executed", "x")
            )
            .await
            .unwrap(),
        ProposalOutcomeWrite::Conflict
    );
    assert_eq!(
        store
            .record_outcome(
                &ended(&a, "executed"),
                1,
                "token-a",
                &outcome("executed", "old")
            )
            .await
            .unwrap(),
        ProposalOutcomeWrite::Conflict,
        "the right token with a revision the row has moved past records nothing"
    );
    assert!(store.effects(&row.id).await.unwrap()[0].outcome.is_none());

    // A later approval takes the claim over (the lease lapsed).
    let b = ConnectorProposalRow {
        claim_token: Some("token-b".to_string()),
        revision: a.revision + 1,
        document: "{\"claim\":\"token-b\"}".to_string(),
        ..a.clone()
    };
    assert!(
        store
            .compare_and_swap(
                &b,
                a.revision,
                Some(&claim("token-b", "2026-11-12T10:05:00Z"))
            )
            .await
            .unwrap()
    );

    // A's outcome arrives: refused on the proposal, kept in its row.
    assert_eq!(
        store
            .record_outcome(
                &ended(&a, "executed"),
                a.revision,
                "token-a",
                &outcome("executed", "late")
            )
            .await
            .unwrap(),
        ProposalOutcomeWrite::Conflict
    );
    assert_eq!(
        store
            .record_outcome(
                &ended(&b, "executed"),
                b.revision,
                "token-a",
                &outcome("executed", "late")
            )
            .await
            .unwrap(),
        ProposalOutcomeWrite::Conflict,
        "the current revision with the superseded token is refused too"
    );
    assert!(
        store
            .record_superseded(&row.id, "token-a", &outcome("executed", "late"))
            .await
            .unwrap()
    );
    assert!(
        !store
            .record_superseded(&row.id, "token-a", &outcome("failed", "again"))
            .await
            .unwrap(),
        "an outcome is recorded once"
    );
    assert_eq!(
        store.get(&row.id).await.unwrap().unwrap(),
        b,
        "the newer claim stands"
    );

    // B records its outcome, once.
    let done = ended(&b, "executed");
    assert_eq!(
        store
            .record_outcome(&done, b.revision, "token-b", &outcome("executed", "b"))
            .await
            .unwrap(),
        ProposalOutcomeWrite::Recorded
    );
    assert_eq!(
        store
            .record_outcome(
                &ended(&done, "failed"),
                done.revision,
                "token-b",
                &outcome("failed", "b2")
            )
            .await
            .unwrap(),
        ProposalOutcomeWrite::Conflict,
        "an ended effect has no live claim"
    );
    assert_eq!(store.get(&row.id).await.unwrap().unwrap(), done);

    let effects = store.effects(&row.id).await.unwrap();
    log.record(format!("effects: {effects:#?}"));
    assert_eq!(effects.len(), 2);
    assert_eq!(effects[0].claim_token, "token-a");
    assert!(effects[0].superseded);
    assert_eq!(effects[0].outcome, Some(outcome("executed", "late")));
    assert_eq!(effects[1].claim_token, "token-b");
    assert!(!effects[1].superseded);
    assert_eq!(effects[1].outcome, Some(outcome("executed", "b")));
}

/// The database refuses a row whose claim token and execution state disagree,
/// and a status or state outside the vocabulary.
async fn the_schema_refuses_inconsistent_rows(db: &Database) {
    let org = fresh("org-");
    let store = ConnectorProposalStore::new(db.pool(), &org);
    let row = pending(&fresh("prop_"), &org, "finance");
    store.insert(&row).await.expect("insert");
    let mut unclaimed_executing = claimed(&row, "t");
    unclaimed_executing.claim_token = None;
    assert!(store.compare_and_swap(&unclaimed_executing, 1, None).await.is_err());
    let mut claimed_pending = pending(&row.id, &org, "finance");
    claimed_pending.revision = 2;
    claimed_pending.claim_token = Some("t".to_string());
    assert!(store.compare_and_swap(&claimed_pending, 1, None).await.is_err());
    let mut unknown = pending(&row.id, &org, "finance");
    unknown.revision = 2;
    unknown.status = "maybe".to_string();
    assert!(store.compare_and_swap(&unknown, 1, None).await.is_err());
    assert_eq!(
        store.get(&row.id).await.unwrap().unwrap(),
        row,
        "nothing was written"
    );
}

/// Seed one proposal mid-execution for [`survives_reopening`].
async fn seed_claimed(db: &Database, org: &str) -> ConnectorProposalRow {
    let store = ConnectorProposalStore::new(db.pool(), org);
    let row = pending(&fresh("prop_"), org, "finance");
    store.insert(&row).await.expect("insert");
    let next = claimed(&row, "token-live");
    assert!(
        store
            .compare_and_swap(&next, 1, Some(&claim("token-live", "2026-11-12T10:01:00Z")))
            .await
            .unwrap()
    );
    next
}

/// After the database is opened again, the claimed proposal and its open
/// effect-log row are exactly as written, and the claim can still be
/// completed by its holder.
async fn survives_reopening(db: &Database, org: &str, expected: &ConnectorProposalRow) {
    let store = ConnectorProposalStore::new(db.pool(), org);
    assert_eq!(
        store.get(&expected.id).await.unwrap().as_ref(),
        Some(expected)
    );
    let effects = store.effects(&expected.id).await.unwrap();
    assert_eq!(effects.len(), 1);
    assert_eq!(
        effects[0].outcome, None,
        "the claim's outcome is still open"
    );
    assert_eq!(
        store
            .record_outcome(
                &ended(expected, "ambiguous"),
                expected.revision,
                "token-live",
                &outcome("ambiguous", "no answer")
            )
            .await
            .unwrap(),
        ProposalOutcomeWrite::Recorded
    );
}

async fn all(log: &mut TestLog, db: &Database) {
    insert_once_and_scope(log, db).await;
    concurrent_claims(log, db).await;
    only_the_live_claim_records(log, db).await;
    the_schema_refuses_inconsistent_rows(db).await;
}

#[tokio::test]
async fn connector_proposal_store_on_sqlite() {
    let mut log = TestLog::new("connector-proposals-sqlite");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.sqlite");
    let db = open_sqlite(&path).await;
    all(&mut log, &db).await;
    let org = fresh("org-");
    let seeded = seed_claimed(&db, &org).await;
    db.pool().close().await;
    drop(db);
    let reopened = open_sqlite(&path).await;
    survives_reopening(&reopened, &org, &seeded).await;
}

#[tokio::test]
async fn connector_proposal_store_on_postgres() {
    let mut log = TestLog::new("connector-proposals-postgres");
    let db = open_postgres().await;
    all(&mut log, &db).await;
    let org = fresh("org-");
    let seeded = seed_claimed(&db, &org).await;
    db.pool().close().await;
    drop(db);
    let reopened = open_postgres().await;
    survives_reopening(&reopened, &org, &seeded).await;
}
