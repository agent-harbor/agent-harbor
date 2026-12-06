// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FM2 Spec Changes record 20 (`specs/Credentials-Management.md`, "History
//! exposure, in general"): a session's exposure record grows during the
//! session and never shrinks, and it decides which accounts may take the
//! session over when its account pin breaks.
//!
//! The session row holds that record: the repositories whose code entered
//! the transcript (`history_exposed_repositories`), the data sources whose
//! content did (`governing_data_sources`), and the account and provider
//! allow-lists they leave (`effective_allowed_accounts`,
//! `effective_allowed_providers`). Two store writes carry a whole affinity:
//! `SessionStore::record_account_affinity` (a launch, a seeded or branched
//! child inheriting its parent's) and the session upsert
//! (`SessionStore::insert` of a row that carries a binding). Neither may drop
//! an exposed repository or data source the row already holds, nor widen an
//! allow-list; a narrower allow-list is written. The account binding itself is
//! not exposure and is replaced as before.
//!
//! # Mocks
//!
//! None. The scenario runs against the real migrations and the real
//! `SessionStore`, on a SQLite file and on PostgreSQL. PostgreSQL is
//! mandatory (`DATABASE_URL`, provided by the ephemeral cluster of the test
//! recipes): its absence fails the test rather than passing half of it.
//! Accounts, repositories, sources and session ids are invented; each run
//! uses a fresh organization so tests sharing the cluster never see each
//! other's rows.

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

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

/// An affinity bound to `account` with the given exposure.
fn affinity(
    account: &str,
    repositories: &[&str],
    accounts: Option<&[&str]>,
    providers: Option<&[&str]>,
    at_ms: u64,
) -> SessionAccountAffinity {
    let mut affinity = SessionAccountAffinity {
        effective_allowed_accounts: accounts.map(strings),
        effective_allowed_providers: providers.map(strings),
        history_exposed_repositories: strings(repositories),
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

/// A data source that admits both accounts.
fn finance() -> DataSourceGovernance {
    DataSourceGovernance {
        source: "directory:finance".to_string(),
        allowed_providers: None,
        allowed_accounts: Some(strings(&[ACCOUNT_A, ACCOUNT_B])),
    }
}

async fn row(store: &SessionStore, id: &str) -> SessionRecord {
    store.get(id).await.expect("read the row").expect("row exists")
}

/// The scenario, on whichever backend `store` writes to.
async fn exercise(log: &mut TestLog, store: &SessionStore, backend: &str) {
    // --- record_account_affinity ---------------------------------------
    // The row holds two exposed repositories, a data source, and allow-lists
    // narrowed to A on `anthropic`.
    let written = fresh("r23a-affinity");
    let mut record = SessionRecord::new(&written, "running", "2026-12-06T08:00:00Z");
    record.set_account_affinity(affinity(
        ACCOUNT_A,
        &["repo-api", "repo-billing"],
        Some(&[ACCOUNT_A]),
        Some(&[PROVIDER]),
        1,
    ));
    store.insert(&record).await.expect("insert");
    assert!(
        store.record_data_source_read(&written, &finance()).await.expect("read"),
        "{backend}: the source joins the governing set"
    );

    // A whole affinity that knows less (a snapshot taken earlier, or a
    // child's inherited one): one other repository, no data source, and
    // allow-lists wider than the row's (B added; providers unrestricted).
    let smaller = affinity(
        ACCOUNT_A,
        &["repo-docs"],
        Some(&[ACCOUNT_A, ACCOUNT_B]),
        None,
        2,
    );
    assert!(
        store.record_account_affinity(&written, &smaller).await.expect("write"),
        "{backend}: the write lands"
    );
    let after = row(store, &written).await;
    log.record(format!(
        "{backend}: after record_account_affinity: {after:?}"
    ));
    for repository in ["repo-api", "repo-billing", "repo-docs"] {
        assert!(
            after.history_exposed_repositories.iter().any(|r| r == repository),
            "{backend}: {repository} stays exposed: {:?}",
            after.history_exposed_repositories
        );
    }
    assert_eq!(
        after.governing_data_sources,
        vec![finance()],
        "{backend}: the data source stays in the governing set"
    );
    assert_eq!(
        after.effective_allowed_accounts,
        Some(strings(&[ACCOUNT_A])),
        "{backend}: the account allow-list is not widened"
    );
    assert_eq!(
        after.effective_allowed_providers,
        Some(strings(&[PROVIDER])),
        "{backend}: the provider allow-list is not widened to unrestricted"
    );

    // --- the session upsert ----------------------------------------------
    // A row with exposure and allow-lists A, B on `anthropic`, and no data
    // source (an upsert never changes a row with a governing set).
    let upserted = fresh("r23a-upsert");
    let mut record = SessionRecord::new(&upserted, "running", "2026-12-06T08:00:00Z");
    record.set_account_affinity(affinity(
        ACCOUNT_A,
        &["repo-api", "repo-billing"],
        Some(&[ACCOUNT_A, ACCOUNT_B]),
        Some(&[PROVIDER]),
        1,
    ));
    store.insert(&record).await.expect("insert");

    // An upsert carrying a binding and a smaller exposure with wider
    // allow-lists: the repositories stay, the allow-lists do not widen.
    let mut wider = SessionRecord::new(&upserted, "running", "2026-12-06T08:00:00Z");
    wider.set_account_affinity(affinity(
        ACCOUNT_A,
        &["repo-docs"],
        Some(&[ACCOUNT_A, ACCOUNT_B, "fixture-acct-c"]),
        None,
        3,
    ));
    store.insert(&wider).await.expect("upsert");
    let after = row(store, &upserted).await;
    log.record(format!("{backend}: after the wider upsert: {after:?}"));
    for repository in ["repo-api", "repo-billing", "repo-docs"] {
        assert!(
            after.history_exposed_repositories.iter().any(|r| r == repository),
            "{backend}: {repository} stays exposed after the upsert: {:?}",
            after.history_exposed_repositories
        );
    }
    assert_eq!(
        after.effective_allowed_accounts,
        Some(strings(&[ACCOUNT_A, ACCOUNT_B])),
        "{backend}: the upsert does not widen the account allow-list"
    );
    assert_eq!(
        after.effective_allowed_providers,
        Some(strings(&[PROVIDER])),
        "{backend}: the upsert does not widen the provider allow-list"
    );

    // An upsert with a narrower account allow-list narrows it, and the
    // binding it carries replaces the row's (the binding is not exposure).
    let mut narrower = SessionRecord::new(&upserted, "running", "2026-12-06T08:00:00Z");
    narrower.set_account_affinity(affinity(ACCOUNT_B, &[], Some(&[ACCOUNT_B]), None, 4));
    store.insert(&narrower).await.expect("upsert");
    let after = row(store, &upserted).await;
    log.record(format!("{backend}: after the narrower upsert: {after:?}"));
    assert_eq!(
        after.effective_allowed_accounts,
        Some(strings(&[ACCOUNT_B])),
        "{backend}: a narrower allow-list is written"
    );
    assert_eq!(
        after.associated_account.as_deref(),
        Some(ACCOUNT_B),
        "{backend}: the binding is replaced"
    );
    assert_eq!(
        after.history_exposed_repositories.len(),
        3,
        "{backend}: an empty exposure drops nothing: {:?}",
        after.history_exposed_repositories
    );

    // A fresh row is written as given.
    let new_row = fresh("r23a-new");
    let mut record = SessionRecord::new(&new_row, "running", "2026-12-06T08:00:00Z");
    record.set_account_affinity(affinity(ACCOUNT_A, &["repo-docs"], None, None, 1));
    store.insert(&record).await.expect("insert");
    let after = row(store, &new_row).await;
    assert_eq!(
        after.history_exposed_repositories,
        strings(&["repo-docs"]),
        "{backend}"
    );
    assert_eq!(after.effective_allowed_accounts, None, "{backend}");
}

#[tokio::test]
async fn test_the_exposure_record_never_shrinks_through_a_whole_affinity_write() {
    let mut log = TestLog::new("r23a-exposure-never-shrinks");
    sqlx::any::install_default_drivers();

    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = Database::open_sqlite_path(&dir.path().join("r23a.db"), &PoolConfig::default())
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
    .bind(fresh("r23a"))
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
