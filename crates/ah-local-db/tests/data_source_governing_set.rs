// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS7: the session row's data-source governing set
//! (`sessions.governing_data_sources`, migration
//! `20261022000200_session_governing_data_sources`) gates every write that
//! can bind the session to an LLM account (`specs/Sensitive-Data-Sources.md`
//! § "Session availability", condition 3, and § "as implemented (SDS7)").
//!
//! Once a source restricted to account A is recorded as read, no store path
//! may bind the session to B: not the atomic switch, not a whole-affinity
//! write from a stale snapshot, and not a lifecycle upsert that carries a
//! binding. An identical session that read nothing is the negative control:
//! every one of those writes moves it to B.
//!
//! # Mocks
//!
//! None. The scenario runs against the real migrations and the real
//! `SessionStore`, on a SQLite file and on PostgreSQL. PostgreSQL is
//! mandatory (`DATABASE_URL`, provided by the ephemeral cluster of the test
//! recipes): its absence fails the test rather than passing half of it.
//! Accounts, sources and session ids are invented; each run uses a fresh
//! organization so tests sharing the cluster never see each other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use ah_domain_types::{AccountLineageReason, DataSourceGovernance, SessionAccountAffinity};
use ah_local_db::{
    Database, PoolConfig, PostgresConfig, SessionRecord, SessionStore, SslMode, TenantContext,
    TenantId,
};
use test_log::TestLog;

const ACCOUNT_A: &str = "fixture-acct-a";
const ACCOUNT_B: &str = "fixture-acct-b";
const PROVIDER: &str = "anthropic";

fn fresh(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

/// A session bound to A whose repository policy allows A and B.
fn bound_record(id: &str) -> SessionRecord {
    let mut record = SessionRecord::new(id, "running", "2026-10-22T08:00:00Z");
    record.set_account_affinity(binding(ACCOUNT_A, 1));
    record
}

/// An affinity bound to `account`, allowed A and B, with no governing set.
fn binding(account: &str, at_ms: u64) -> SessionAccountAffinity {
    let mut affinity = SessionAccountAffinity {
        effective_allowed_accounts: Some(vec![ACCOUNT_A.to_string(), ACCOUNT_B.to_string()]),
        ..Default::default()
    };
    affinity.bind(
        account,
        Some(PROVIDER.to_string()),
        AccountLineageReason::Initial,
        at_ms,
    );
    affinity
}

fn only_a(source: &str) -> DataSourceGovernance {
    DataSourceGovernance {
        source: source.to_string(),
        allowed_providers: None,
        allowed_accounts: Some(vec![ACCOUNT_A.to_string()]),
    }
}

async fn account_of(store: &SessionStore, id: &str) -> Option<String> {
    store
        .get(id)
        .await
        .expect("read the row")
        .expect("row exists")
        .associated_account
}

fn is_policy_refusal(result: &ah_local_db::Result<impl std::fmt::Debug>) -> bool {
    matches!(result, Err(ah_local_db::Error::DataSourcePolicy(_)))
}

/// The scenario, on whichever backend `store` writes to.
async fn exercise(log: &mut TestLog, store: &SessionStore, backend: &str) {
    let governed = fresh("sds7-governed");
    let control = fresh("sds7-control");
    for id in [&governed, &control] {
        store.insert(&bound_record(id)).await.expect("insert");
    }

    // Reading a source restricted to A joins the governing set, once.
    let source = only_a("llm-chat-history");
    assert_eq!(
        store.record_data_source_read(&governed, &source).await.expect("read"),
        true,
        "{backend}: the first read joins the set"
    );
    assert_eq!(
        store.record_data_source_read(&governed, &source).await.expect("read"),
        false,
        "{backend}: a repeated read changes nothing"
    );
    let row = store.get(&governed).await.unwrap().expect("row");
    assert_eq!(
        row.governing_data_sources,
        vec![source.clone()],
        "{backend}"
    );
    log.record(format!(
        "{backend}: governing set {:?}",
        row.governing_data_sources
    ));

    // A source that excludes the bound account is refused and not recorded.
    let excluding = DataSourceGovernance {
        source: "email".to_string(),
        allowed_providers: None,
        allowed_accounts: Some(vec![ACCOUNT_B.to_string()]),
    };
    assert!(
        is_policy_refusal(&store.record_data_source_read(&governed, &excluding).await),
        "{backend}: a source outside the bound account is refused"
    );

    // The atomic switch to B is refused and changes nothing.
    let switch = store
        .record_account_switch(
            &governed,
            ACCOUNT_B,
            Some(PROVIDER),
            AccountLineageReason::RateLimit,
            2,
        )
        .await;
    assert!(is_policy_refusal(&switch), "{backend}: switch {switch:?}");

    // A whole-affinity write from a snapshot taken before the read (empty
    // governing set) cannot bind B, and one that keeps A cannot drop the set.
    let stale_b = store.record_account_affinity(&governed, &binding(ACCOUNT_B, 3)).await;
    assert!(
        is_policy_refusal(&stale_b),
        "{backend}: stale B {stale_b:?}"
    );
    store
        .record_account_affinity(&governed, &binding(ACCOUNT_A, 4))
        .await
        .expect("a stale snapshot that keeps A is written");

    // A lifecycle upsert carrying a binding to B does not rebind.
    let mut upsert_b = SessionRecord::new(&governed, "running", "2026-10-22T08:00:00Z");
    upsert_b.set_account_affinity(binding(ACCOUNT_B, 5));
    store.insert(&upsert_b).await.expect("the upsert itself succeeds");

    let row = store.get(&governed).await.unwrap().expect("row");
    log.record(format!(
        "{backend}: governed row after the attempts: {row:?}"
    ));
    assert_eq!(
        row.associated_account.as_deref(),
        Some(ACCOUNT_A),
        "{backend}"
    );
    assert_eq!(row.governing_data_sources, vec![source], "{backend}");

    // Negative control: the session that read nothing moves to B through
    // each of the same writes.
    let mut control_upsert = SessionRecord::new(&control, "running", "2026-10-22T08:00:00Z");
    control_upsert.set_account_affinity(binding(ACCOUNT_B, 5));
    store.insert(&control_upsert).await.expect("control upsert");
    assert_eq!(
        account_of(store, &control).await.as_deref(),
        Some(ACCOUNT_B),
        "{backend}: an ungoverned upsert rebinds"
    );
    store
        .record_account_affinity(&control, &binding(ACCOUNT_A, 6))
        .await
        .expect("control affinity");
    store
        .record_account_switch(
            &control,
            ACCOUNT_B,
            Some(PROVIDER),
            AccountLineageReason::RateLimit,
            7,
        )
        .await
        .expect("control switch");
    assert_eq!(
        account_of(store, &control).await.as_deref(),
        Some(ACCOUNT_B),
        "{backend}: an ungoverned switch lands"
    );
    assert!(
        store
            .get(&control)
            .await
            .unwrap()
            .expect("row")
            .governing_data_sources
            .is_empty(),
        "{backend}: the control read nothing"
    );
}

#[tokio::test]
async fn test_the_governing_set_gates_every_account_binding_write() {
    let mut log = TestLog::new("sds7-governing-set-gates");
    sqlx::any::install_default_drivers();

    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = Database::open_sqlite_path(&dir.path().join("sds7.db"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    exercise(
        &mut log,
        &SessionStore::new(sqlite.pool(), &TenantContext::default()),
        "sqlite",
    )
    .await;

    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; refusing a \
         vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL"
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
    let postgres = Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates");
    let org = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status) VALUES ($1::uuid, 'o', $2, 'active') \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(&org)
    .bind(fresh("sds7"))
    .execute(postgres.pool())
    .await
    .expect("seed an org");
    let tenant = TenantContext::new(TenantId::new(org).expect("tenant uuid"));
    exercise(
        &mut log,
        &SessionStore::new(postgres.pool(), &tenant),
        "postgres",
    )
    .await;
}
