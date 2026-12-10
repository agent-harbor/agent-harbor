// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's call records (`voice_call_records`; `specs/Voice-Channel.md`
//! § The Prepared Call, "The hub keeps every call's record ... so it survives
//! a restart"; milestone VCP-M1e).
//!
//! - A record written while it rings, then rewritten whole on its end and on a
//!   verdict's change, reads back as last written, and survives the database
//!   being closed and opened again (SQLite file).
//! - A write older than the stored one is ignored.
//! - The history lists an organization's records since a time, newest first,
//!   and never another organization's.
//!
//! # Mocks
//!
//! One: on PostgreSQL the database carries a tenant-transaction context that
//! signs nothing (`UnsignedTenantContext`), because the store runs each
//! statement in a signed tenant transaction and the database refuses one
//! without a provider. Forced row-level security is `ah-migrate`'s and is
//! tested with the hosted roles there; here the table and the store's SQL are
//! under test. Everything else is real: the migrated schema, on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each run uses fresh
//! organization ids, so tests sharing the cluster's database never see each
//! other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    CallRecordStore, Database, PoolConfig, PostgresConfig, SslMode, StoredCallRecord,
};
use test_log::TestLog;

fn fresh(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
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
            max_connections: 4,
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
        .with_tenant_transaction_context(std::sync::Arc::new(UnsignedTenantContext))
}

/// A tenant-transaction context that signs nothing (see the module's
/// "Mocks").
#[derive(Debug)]
struct UnsignedTenantContext;

#[async_trait::async_trait]
impl ah_local_db::connection::TenantTransactionContext for UnsignedTenantContext {
    async fn establish(
        &self,
        _tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        _org_id: &str,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }
}

fn ringing(org: &str, record: &str, rang_at_ms: i64) -> StoredCallRecord {
    StoredCallRecord {
        org_id: org.into(),
        record_id: record.into(),
        kind: "urgent_call".into(),
        call_id: None,
        title: "A force-push to dev".into(),
        outcome: None,
        answered_on: None,
        end_reason: None,
        origin_json: Some(r#"{"conversation":"conv_1"}"#.into()),
        decisions_json: "[]".into(),
        verdicts_json: "[]".into(),
        details_json:
            r#"{"situation":"A session is about to force-push dev.","reason":"irreversible_soon"}"#
                .into(),
        urgent_mark: None,
        transcript_json: "[]".into(),
        rang_at_ms,
        answered_at_ms: None,
        ended_at_ms: None,
        updated_at_ms: rang_at_ms,
    }
}

async fn exercise(log: &mut TestLog, db: &Database) {
    let store = CallRecordStore::for_database(db);
    let org = fresh("org");
    let other = fresh("org");

    let mut record = ringing(&org, "ring-1", 1_000);
    store.upsert(&record).await.expect("ringing written");
    assert_eq!(
        store.get(&org, "ring-1").await.expect("get"),
        Some(record.clone())
    );

    // Answered, ended, its verdict confirmed: rewritten whole.
    record.call_id = Some("call-1".into());
    record.outcome = Some("answered".into());
    record.answered_on = Some("Firefox on Linux".into());
    record.answered_at_ms = Some(1_500);
    record.ended_at_ms = Some(91_500);
    record.end_reason = Some("user_requested".into());
    record.decisions_json = r#"[{"option":"stop"}]"#.into();
    record.verdicts_json = r#"[{"n":1,"state":"confirmed","text":"Hold the branch."}]"#.into();
    record.transcript_json =
        r#"[{"role":"assistant","turn":0,"text":"This is Harbor."},{"role":"user","turn":1,"text":"Stop it."}]"#
            .into();
    record.updated_at_ms = 95_000;
    store.upsert(&record).await.expect("rewritten");
    assert_eq!(
        store.get(&org, "ring-1").await.expect("get"),
        Some(record.clone())
    );
    log.record("a record rewritten whole reads back as last written");

    // An older write does not undo the newer one.
    let mut stale = ringing(&org, "ring-1", 1_000);
    stale.updated_at_ms = 2_000;
    store.upsert(&stale).await.expect("a stale write is taken and ignored");
    assert_eq!(
        store.get(&org, "ring-1").await.expect("get"),
        Some(record.clone()),
        "the newer record stays"
    );

    // The history: since a time, newest first, this organization only.
    store.upsert(&ringing(&org, "ring-2", 5_000)).await.expect("second");
    store.upsert(&ringing(&org, "ring-0", 500)).await.expect("older");
    store.upsert(&ringing(&other, "ring-x", 6_000)).await.expect("other org");
    let listed: Vec<String> = store
        .list_since(&org, 1_000, 100)
        .await
        .expect("list")
        .into_iter()
        .map(|record| record.record_id)
        .collect();
    assert_eq!(
        listed,
        ["ring-2", "ring-1"],
        "since 1000, newest first, no other org's"
    );
    assert_eq!(
        store.list_since(&org, 0, 1).await.expect("list").len(),
        1,
        "the limit holds"
    );
    assert_eq!(store.get(&other, "ring-1").await.expect("get"), None);
    log.record("the history lists one organization's records since a time, newest first");

    // An urgent call's mark: set by itself, kept through whole-record writes,
    // and only on an urgent call of this organization.
    assert!(store.set_urgent_mark(&org, "ring-1", "no").await.expect("mark"));
    let mut newer = store.get(&org, "ring-1").await.expect("get").expect("ring-1");
    assert_eq!(newer.urgent_mark.as_deref(), Some("no"));
    newer.urgent_mark = None;
    newer.updated_at_ms = 99_000;
    store.upsert(&newer).await.expect("a whole write after the mark");
    assert_eq!(
        store.get(&org, "ring-1").await.expect("get").and_then(|r| r.urgent_mark),
        Some("no".to_string()),
        "a whole-record write never erases the mark"
    );
    let mut request = ringing(&org, "request-1", 7_000);
    request.kind = "call_request".into();
    store.upsert(&request).await.expect("a call request");
    assert!(
        !store.set_urgent_mark(&org, "request-1", "yes").await.expect("mark"),
        "not urgent"
    );
    assert!(
        !store.set_urgent_mark(&other, "ring-1", "yes").await.expect("mark"),
        "another org's"
    );
    assert!(
        !store.set_urgent_mark(&org, "ring-404", "yes").await.expect("mark"),
        "no such record"
    );
    assert_eq!(
        store.get(&org, "ring-1").await.expect("get").map(|r| r.details_json),
        Some(newer.details_json.clone()),
        "the ring's details read back"
    );
    log.record("an urgent call's mark is kept apart from the record's whole writes");
}

#[tokio::test]
async fn vcp_1e_call_records_sqlite() {
    let mut log = TestLog::new("vcp_1e_call_records_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hub.db");
    let org = {
        let db = Database::open_sqlite_path(&path, &PoolConfig::default()).await.expect("open");
        exercise(&mut log, &db).await;
        let org = fresh("org");
        CallRecordStore::for_database(&db)
            .upsert(&ringing(&org, "kept", 7_000))
            .await
            .expect("written before the restart");
        db.pool().close().await;
        org
    };
    // A restarted hub reads what it wrote.
    let db = Database::open_sqlite_path(&path, &PoolConfig::default()).await.expect("reopen");
    assert_eq!(
        CallRecordStore::for_database(&db).get(&org, "kept").await.expect("get"),
        Some(ringing(&org, "kept", 7_000)),
        "the record survives a restart"
    );
}

#[tokio::test]
async fn vcp_1e_call_records_postgres() {
    let mut log = TestLog::new("vcp_1e_call_records_postgres");
    let db = open_postgres().await;
    exercise(&mut log, &db).await;
}
