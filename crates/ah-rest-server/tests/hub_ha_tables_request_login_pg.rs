// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SEC-890: the hub HA tables `daemon_channels`, `executor_session_routes`
//! and `prewarm_claims` (`specs/Durable-Execution-State-and-HA.md` § 4;
//! `specs/Hosted-Tenant-Isolation.md`, "What counts as a tenant table") on a
//! hosted database, through the real request login.
//!
//! - [`the_request_login_has_no_access_to_the_hub_ha_tables`] checks the
//!   request login has no access to them (SEC-890): SELECT, INSERT, UPDATE
//!   and DELETE are each refused with "permission denied".
//! - [`a_hosted_session_reaches_a_terminal_status_through_the_request_login`]
//!   checks a hosted session's terminal status write succeeds through the
//!   request login (the session store's status writes also clean up the hub
//!   HA route rows on a hub that keeps them).
//!
//! Each test prepares its own database with the production one-shot migrator
//! (`ah_migrate::run_migration`, `full-current`) in the production layout: the
//! platform catalog and the product tables share `public`, as on a hosted
//! deployment, so the request login's privileges are those of a hosted
//! deployment. Statements under test run through the real
//! request login, in transactions signed by the production adapter
//! (`ah_rest_server::dependencies::platform_tenant_transaction_context`), or
//! unsigned.
//!
//! There are no mocks: real PostgreSQL (mandatory; each test panics without
//! `DATABASE_URL` rather than pass vacuously), the production migrator, the
//! production signer adapter and the platform's real signed-context
//! functions. The organization ids and row values are invented.

#[path = "common/failure_log.rs"]
mod failure_log;

use ah_local_db::{Database, PoolConfig, SessionRecord, SessionStore, TenantContext, TenantId};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::test_support::{self, HostedFixture};
use failure_log::FailureLog;
use sqlx::any::AnyPoolOptions;

/// The hub HA tables under test.
const TABLES: [&str; 3] = [
    "daemon_channels",
    "executor_session_routes",
    "prewarm_claims",
];

/// A migrated hosted database in the production layout, with two invented
/// organizations, the migration identity's pool and the request login.
struct Hosted {
    fixture: HostedFixture,
    names: PgNames,
    owner: sqlx::AnyPool,
    request: Database,
    org_a: String,
    org_b: String,
}

impl Hosted {
    async fn prepare(label: &str) -> Self {
        sqlx::any::install_default_drivers();
        let admin_url = std::env::var("DATABASE_URL")
            .ok()
            .filter(|url| url.starts_with("postgres://") || url.starts_with("postgresql://"))
            .unwrap_or_else(|| {
                panic!(
                    "DATABASE_URL must name the real ephemeral PostgreSQL \
                     (scripts/with-ephemeral-postgres.sh); refusing a vacuous pass"
                )
            });
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let database = format!("ahhubha_{label}_{suffix}");
        // Per-run roles and security schema, and the production data schema:
        // the platform catalog and the product tables share `public`, as on
        // a hosted deployment. The fixture guard owns the per-run names.
        let isolated_names = PgNames::with_suffix(&suffix);
        let mut names = isolated_names.clone();
        names.schema = "public".to_string();
        let mut database_url = url::Url::parse(&admin_url).expect("valid PostgreSQL admin URL");
        database_url.set_path(&format!("/{database}"));
        database_url.set_query(None);
        let database_url = database_url.to_string();

        let cluster_admin = AnyPoolOptions::new()
            .max_connections(1)
            .connect(&admin_url)
            .await
            .expect("connect the PostgreSQL cluster admin");
        sqlx::raw_sql(&format!("CREATE DATABASE {database}"))
            .execute(&cluster_admin)
            .await
            .expect("create the isolated database");
        cluster_admin.close().await;
        // RAII from here on, as in the other hosted fixtures (`HostedFixture`).
        let fixture = HostedFixture::with_database(
            std::path::Path::new("target/test-logs/ah-rest-server/hub-ha-tables-request-login-pg"),
            &admin_url,
            &database,
            &isolated_names,
        );

        run_migration(MigrationConfig {
            migration_database_url: database_url.clone(),
            org_context_key: test_support::org_context_key_for_tests(),
            hosted_migrator: test_support::hosted_migrator_for_tests(),
            phase: MigrationPhase::FullCurrent,
            platform_names: Some(names.clone()),
        })
        .await
        .expect("the one-shot product and platform migration");

        let owner = AnyPoolOptions::new()
            .max_connections(2)
            .connect(&database_url)
            .await
            .expect("connect the migration identity");

        // The production layout: the platform catalog is in `public`.
        let platform_catalog_in_public: bool =
            sqlx::query_scalar("SELECT to_regclass('public.org_members') IS NOT NULL")
                .fetch_one(&owner)
                .await
                .expect("look for the platform catalog");
        assert!(
            platform_catalog_in_public,
            "the platform catalog shares `public` with the product tables"
        );

        let org_a = uuid::Uuid::new_v4().to_string();
        let org_b = uuid::Uuid::new_v4().to_string();
        for org in [&org_a, &org_b] {
            sqlx::query(
                "INSERT INTO public.orgs (id, name, slug, status, plan) \
                 VALUES ($1::uuid, $2, $3, 'active', 'team')",
            )
            .bind(org)
            .bind(format!("hub-ha-org-{org}"))
            .bind(format!("hub-ha-{org}"))
            .execute(&owner)
            .await
            .expect("create an invented organization");
        }

        let request_url = test_support::prepare_request_login(&owner, &database_url, &names).await;
        let signer = test_support::org_context_signer_for_names(&names);
        let request = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
            .await
            .expect("connect as the request login")
            .with_tenant_transaction_context(
                ah_rest_server::dependencies::platform_tenant_transaction_context(signer),
            );

        // The statements run as the request login, an ordinary role: no
        // superuser, no exemption from row-level security.
        let (identity, superuser, bypass): (String, bool, bool) = sqlx::query_as(
            "SELECT session_user::text, rolsuper, rolbypassrls FROM pg_catalog.pg_roles \
             WHERE rolname = session_user",
        )
        .fetch_one(request.pool())
        .await
        .expect("read the serving identity");
        assert_eq!(
            identity, names.request,
            "the statements run as the request login"
        );
        assert!(
            !superuser && !bypass,
            "the request login is neither a superuser nor exempt from row-level security"
        );

        Self {
            fixture,
            names,
            owner,
            request,
            org_a,
            org_b,
        }
    }

    async fn release(mut self) {
        self.request.pool().close().await;
        self.owner.close().await;
        self.fixture.release().await;
    }
}

/// The row of `table` that the migration identity writes for organization
/// `org`. Constants and invented ids only; nothing here is user input.
fn seed_row(table: &str, org: &str) -> String {
    match table {
        "daemon_channels" => format!(
            "INSERT INTO public.daemon_channels \
             (org_id, device_id, owner_node, generation, lease_deadline) \
             VALUES ('{org}', 'device-a', 'node-a', 1, '2099-01-01T00:00:00.000000Z')"
        ),
        "executor_session_routes" => format!(
            "INSERT INTO public.executor_session_routes \
             (session_id, org_id, executor_id, executor_session_id, routed_at) \
             VALUES ('session-a', '{org}', 'executor-a', 'executor-session-a', \
             '2026-12-18T00:00:00.000000Z')"
        ),
        "prewarm_claims" => format!(
            "INSERT INTO public.prewarm_claims (warm_key, org_id, claimed_at) \
             VALUES ('warm-key-a', '{org}', '2026-12-18T00:00:00.000000Z')"
        ),
        other => panic!("no seed row for {other}"),
    }
}

/// A new row of `table` naming organization `org`, with a key no seeded row
/// has, so only access decides whether it is written.
fn probe_insert(table: &str, org: &str) -> String {
    match table {
        "daemon_channels" => format!(
            "INSERT INTO public.daemon_channels \
             (org_id, device_id, owner_node, generation, lease_deadline) \
             VALUES ('{org}', 'device-probe', 'node-probe', 1, '2099-01-01T00:00:00.000000Z')"
        ),
        "executor_session_routes" => format!(
            "INSERT INTO public.executor_session_routes \
             (session_id, org_id, executor_id, executor_session_id, routed_at) \
             VALUES ('session-probe', '{org}', 'executor-probe', 'executor-session-probe', \
             '2026-12-18T00:00:00.000000Z')"
        ),
        "prewarm_claims" => format!(
            "INSERT INTO public.prewarm_claims (warm_key, org_id, claimed_at) \
             VALUES ('warm-key-probe', '{org}', '2026-12-18T00:00:00.000000Z')"
        ),
        other => panic!("no probe row for {other}"),
    }
}

/// An UPDATE of organization `org`'s rows of `table`.
fn probe_update(table: &str, org: &str) -> String {
    let assignment = match table {
        "daemon_channels" => "owner_node = 'node-probe'",
        "executor_session_routes" => "executor_id = 'executor-probe'",
        "prewarm_claims" => "claimed_at = '2000-01-01T00:00:00.000000Z'",
        other => panic!("no update for {other}"),
    };
    format!("UPDATE public.{table} SET {assignment} WHERE org_id = '{org}'")
}

/// How a statement that changes rows ended: `ok:<rows>`, or the refusal.
fn write_outcome(result: Result<sqlx::any::AnyQueryResult, sqlx::Error>) -> String {
    match result {
        Ok(done) => format!("ok:{}", done.rows_affected()),
        Err(error) => refusal(&error),
    }
}

/// How a count ended.
fn read_outcome(result: Result<i64, sqlx::Error>) -> String {
    match result {
        Ok(rows) => format!("rows:{rows}"),
        Err(error) => refusal(&error),
    }
}

fn refusal(error: &sqlx::Error) -> String {
    let message = error.to_string();
    if message.contains("row-level security") {
        "rls-refused".to_string()
    } else if message.contains("permission denied") {
        "permission-denied".to_string()
    } else {
        format!("error:{message}")
    }
}

/// Every row of `table`, as the migration identity reads it.
async fn snapshot(owner: &sqlx::AnyPool, table: &str) -> Vec<String> {
    sqlx::query_scalar::<_, String>(&format!(
        "SELECT row_to_json(t)::text FROM public.{table} t ORDER BY 1"
    ))
    .fetch_all(owner)
    .await
    .unwrap_or_else(|error| panic!("read {table} as the migration identity: {error}"))
}

#[tokio::test]
async fn the_request_login_has_no_access_to_the_hub_ha_tables() {
    let mut log = FailureLog::new(
        "hub-ha-tables-request-login-pg",
        "hub-ha-tables-request-login",
    );
    let hosted = Hosted::prepare("neg").await;
    let (owner, db, names) = (&hosted.owner, &hosted.request, &hosted.names);
    let (org_a, org_b) = (&hosted.org_a, &hosted.org_b);

    // Organization A's rows, written by the migration identity.
    let mut before = Vec::new();
    for table in TABLES {
        sqlx::query(&seed_row(table, org_a))
            .execute(owner)
            .await
            .unwrap_or_else(|error| panic!("seed A's {table} row: {error}"));
        let rows = snapshot(owner, table).await;
        assert_eq!(rows.len(), 1, "{table}: A's row exists: {rows:?}");
        assert!(
            rows[0].contains(org_a.as_str()),
            "{table}: the seeded row is A's: {rows:?}"
        );
        before.push(rows);
    }
    log.record(format_args!("seeded one row of org A in each table"));

    // The request login owns none of the tables (directly or through a role
    // it can use).
    for table in TABLES {
        let owns: bool = sqlx::query_scalar(
            "SELECT pg_catalog.pg_has_role($1::name, relowner, 'USAGE') FROM pg_catalog.pg_class \
             WHERE oid = to_regclass('public.' || $2)",
        )
        .bind(&names.request)
        .bind(table)
        .fetch_one(owner)
        .await
        .unwrap_or_else(|error| panic!("read the owner of {table}: {error}"));
        assert!(!owns, "{table}: the request login does not own it");
    }

    // The signed transaction carries organization B.
    {
        let mut tx = db.begin_tenant_tx(org_b).await.expect("sign for org B");
        let signed: Option<String> = sqlx::query_scalar(&format!(
            "SELECT {}.current_org_id()::text",
            names.sec_schema
        ))
        .fetch_one(&mut *tx)
        .await
        .expect("read the signed organization");
        let _ = tx.rollback().await;
        assert_eq!(
            signed.as_deref(),
            Some(org_b.as_str()),
            "the transaction is signed for org B"
        );
    }

    // Each probe in a fresh transaction, rolled back: a refused statement
    // aborts its transaction, and an accepted one must not change what the
    // later probes and the final check see.
    let mut observed: Vec<(String, String, String)> = Vec::new();
    for table in TABLES {
        let count = format!("SELECT COUNT(*) FROM public.{table} WHERE org_id = '{org_a}'");

        let mut tx = db.begin_tenant_tx(org_b).await.expect("sign for org B");
        let read = read_outcome(sqlx::query_scalar(&count).fetch_one(&mut *tx).await);
        let _ = tx.rollback().await;
        observed.push((table.into(), "select".into(), read));

        let mut tx = db.pool().begin().await.expect("an unsigned transaction");
        let read = read_outcome(sqlx::query_scalar(&count).fetch_one(&mut *tx).await);
        let _ = tx.rollback().await;
        observed.push((table.into(), "unsigned select".into(), read));

        for (case, statement) in [
            ("insert", probe_insert(table, org_a)),
            ("update", probe_update(table, org_a)),
            (
                "delete",
                format!("DELETE FROM public.{table} WHERE org_id = '{org_a}'"),
            ),
        ] {
            let mut tx = db.begin_tenant_tx(org_b).await.expect("sign for org B");
            let result = write_outcome(sqlx::query(&statement).execute(&mut *tx).await);
            let _ = tx.rollback().await;
            observed.push((table.into(), case.into(), result));
        }
    }
    for (table, case, result) in &observed {
        log.record(format_args!("{table}: {case}: {result}"));
    }

    // A's rows are unchanged.
    for (table, rows) in TABLES.iter().zip(&before) {
        assert_eq!(
            &snapshot(owner, table).await,
            rows,
            "{table}: A's rows are unchanged"
        );
    }

    let reached: Vec<String> = observed
        .iter()
        .filter(|(_, _, result)| result != "permission-denied")
        .map(|(table, case, result)| format!("{table}: {case}: {result}"))
        .collect();
    assert!(
        reached.is_empty(),
        "every statement of the request login on the hub HA tables must be refused with \
         permission denied; these were not:\n  {}",
        reached.join("\n  ")
    );
    log.record(format_args!(
        "every statement of the request login was refused"
    ));

    hosted.release().await;
}

/// The status a session reads back with, through the request login's store.
async fn status_of(store: &SessionStore, session_id: &str) -> Result<Option<String>, String> {
    store
        .get(session_id)
        .await
        .map(|record| record.map(|record| record.status))
        .map_err(|error| format!("{error} ({error:?})"))
}

#[tokio::test]
async fn a_hosted_session_reaches_a_terminal_status_through_the_request_login() {
    let mut log = FailureLog::new(
        "hub-ha-tables-request-login-pg",
        "hosted-session-terminal-status",
    );
    let hosted = Hosted::prepare("end").await;
    let tenant = TenantContext::new(TenantId::new(hosted.org_b.clone()).expect("org id"));
    // The production store of a hosted server: built on the request login's
    // database, so every operation runs in a transaction signed for org B.
    let store = SessionStore::for_database(&hosted.request, &tenant);

    // Every step is recorded, and every failure kept with its full error, so
    // the panic names exactly what failed.
    let mut failures: Vec<String> = Vec::new();
    let mut step = |log: &mut FailureLog, what: &str, result: Result<String, String>| match &result
    {
        Ok(detail) => log.record(format_args!("ok: {what}: {detail}")),
        Err(error) => {
            log.record(format_args!("FAILED: {what}: {error}"));
            failures.push(format!("{what}: {error}"));
        }
    };

    // One session through `update_status`, one through
    // `compare_and_set_status`: the two status writes that clean up a
    // session's executor route row when it ends.
    let by_update = format!("sec890-end-update-{}", uuid::Uuid::new_v4().simple());
    let by_swap = format!("sec890-end-swap-{}", uuid::Uuid::new_v4().simple());
    for id in [&by_update, &by_swap] {
        let inserted = store
            .insert(&SessionRecord::new(
                id.as_str(),
                "running",
                "2026-12-18T00:00:00Z",
            ))
            .await
            .map(|()| "inserted as running".to_string())
            .map_err(|error| format!("{error} ({error:?})"));
        step(&mut log, &format!("insert {id}"), inserted);
    }

    let updated = store
        .update_status(&by_update, "completed", Some("2026-12-18T00:05:00Z"))
        .await
        .map(|()| "completed".to_string())
        .map_err(|error| format!("{error} ({error:?})"));
    step(&mut log, "update_status to completed", updated);

    let swapped = store
        .compare_and_set_status(&by_swap, &["running"], "cancelled")
        .await
        .map_err(|error| format!("{error} ({error:?})"))
        .and_then(|moved| {
            if moved {
                Ok("running -> cancelled".to_string())
            } else {
                Err("the session was not in `running`, so nothing moved".to_string())
            }
        });
    step(
        &mut log,
        "compare_and_set_status running -> cancelled",
        swapped,
    );

    for (id, expected) in [(&by_update, "completed"), (&by_swap, "cancelled")] {
        let read = status_of(&store, id).await.and_then(|status| match status {
            Some(status) if status == expected => Ok(status),
            other => Err(format!("expected `{expected}`, read {other:?}")),
        });
        step(&mut log, &format!("read back {id}"), read);
    }

    assert!(
        failures.is_empty(),
        "a hosted session's terminal status write through the request login failed; on a \
         hosted deployment, sessions could not end:\n  {}",
        failures.join("\n  ")
    );

    hosted.release().await;
}
