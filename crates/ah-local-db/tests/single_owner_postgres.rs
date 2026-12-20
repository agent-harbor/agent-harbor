// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The single-owner PostgreSQL deployment mode of `ah-local-db`
//! (`specs/One-Click-Cloud-Launchers.md` § Database Profile Selection →
//! Single-owner PostgreSQL mode), against a real PostgreSQL.
//!
//! No mocks: every test creates its own database (and, where the point is the
//! connection's privileges, its own ordinary non-superuser role) in the cluster
//! `DATABASE_URL` names, which is the throwaway cluster
//! `scripts/with-ephemeral-postgres.sh` starts. That is also why the tests
//! refuse to pass when `DATABASE_URL` is unset instead of skipping.
//!
//! * `single_owner_mode_migrates_and_serves_tenant_transactions_as_an_ordinary_owner`:
//!   the mode opens an empty database as a plain owner role (not a superuser,
//!   no `BYPASSRLS`), migrates it, and tenant transactions run without any org
//!   context.
//! * `a_postgres_url_alone_keeps_the_multi_tenant_fail_closed_behaviour`: the
//!   existing path is unchanged; `Database::open` on the same URL gives no
//!   org-context provider, and `begin_tenant_tx` still refuses.
//! * `single_owner_mode_refuses_a_hosted_database_without_touching_it`: a
//!   database with the hosted security layer is refused before any migration.
//! * `single_owner_mode_reopens_a_current_database_and_keeps_its_rows` and
//!   `single_owner_mode_refuses_a_non_postgres_or_unreachable_database`: the
//!   restart and failure behaviours.

use ah_local_db::{Database, PoolConfig};
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection, Row};
use std::str::FromStr;

fn admin_url() -> String {
    std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    )
}

async fn admin() -> sqlx::PgConnection {
    PgConnectOptions::from_str(&admin_url())
        .expect("parse DATABASE_URL")
        .connect()
        .await
        .expect("connect as the cluster superuser")
}

/// A database named `name` owned by a fresh ordinary role of the same name, and
/// the URL that connects as that role.
struct OwnedDatabase {
    name: String,
    url: String,
}

impl OwnedDatabase {
    async fn create(prefix: &str) -> Self {
        let name = format!("{prefix}_{}", uuid::Uuid::new_v4().simple());
        let mut connection = admin().await;
        sqlx::query(&format!("CREATE ROLE {name} LOGIN NOSUPERUSER NOBYPASSRLS"))
            .execute(&mut connection)
            .await
            .expect("create the owner role");
        sqlx::query(&format!("CREATE DATABASE {name} OWNER {name}"))
            .execute(&mut connection)
            .await
            .expect("create the database");
        connection.close().await.expect("close");
        let base = PgConnectOptions::from_str(&admin_url()).expect("parse DATABASE_URL");
        let url = format!(
            "postgres://{name}@{}:{}/{name}",
            base.get_host(),
            base.get_port()
        );
        Self { name, url }
    }

    /// The same database as the cluster superuser, for inspection and for
    /// preparing the states a test refuses.
    async fn as_superuser(&self) -> sqlx::PgConnection {
        PgConnectOptions::from_str(&admin_url())
            .expect("parse DATABASE_URL")
            .database(&self.name)
            .connect()
            .await
            .expect("connect to the test database")
    }

    async fn drop(self) {
        let mut connection = admin().await;
        let _ = sqlx::query(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        ))
        .execute(&mut connection)
        .await;
        let _ = sqlx::query(&format!("DROP ROLE IF EXISTS {}", self.name))
            .execute(&mut connection)
            .await;
    }
}

fn pool() -> PoolConfig {
    PoolConfig {
        max_connections: 2,
        ..Default::default()
    }
}

#[tokio::test]
async fn single_owner_mode_migrates_and_serves_tenant_transactions_as_an_ordinary_owner() {
    let database = OwnedDatabase::create("so_open").await;

    let db = Database::open_single_owner_postgres(&database.url, &pool())
        .await
        .expect("open in single-owner mode");
    assert!(db.is_single_owner_postgres());

    // The role the hub connects as is an ordinary owner: the mode does not rely
    // on a superuser or BYPASSRLS to see its own rows.
    let role = sqlx::query(
        "SELECT rolsuper, rolbypassrls, current_user::text AS name \
         FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(db.pool())
    .await
    .expect("read the connection role");
    assert!(!role.get::<bool, _>("rolsuper"));
    assert!(!role.get::<bool, _>("rolbypassrls"));
    assert_eq!(role.get::<String, _>("name"), database.name);

    // The schema is the current one, created in this database by that role.
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_tables WHERE schemaname = current_schema() \
         AND tablename IN ('sessions', 'executor_gateways', 'issued_svids')",
    )
    .fetch_one(db.pool())
    .await
    .expect("count the hub tables");
    assert_eq!(
        tables, 3,
        "the migrated hub schema is in the hub's database"
    );

    // A tenant-store transaction runs with no org context established.
    let mut tx = db
        .begin_tenant_tx("00000000-0000-0000-0000-000000000000")
        .await
        .expect("a single-owner tenant transaction");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
        .fetch_one(&mut *tx)
        .await
        .expect("read sessions as the owner");
    assert_eq!(rows, 0);
    tx.commit().await.expect("commit");

    // There is no row-level security anywhere in the schema it created.
    let policies: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_policies WHERE schemaname = current_schema()")
            .fetch_one(db.pool())
            .await
            .expect("count policies");
    assert_eq!(policies, 0, "single-owner mode has no row-level security");

    db.close().await;
    database.drop().await;
}

#[tokio::test]
async fn a_postgres_url_alone_keeps_the_multi_tenant_fail_closed_behaviour() {
    let database = OwnedDatabase::create("so_plain").await;

    // `Database::open` on a PostgreSQL URL is the existing, unselected path.
    let db = Database::open(&database.url, &pool())
        .await
        .expect("open on a plain PostgreSQL URL");
    assert!(
        !db.is_single_owner_postgres(),
        "a PostgreSQL URL alone must never select single-owner mode"
    );
    assert!(
        !db.has_tenant_transaction_context(),
        "no org-context provider is attached by a URL"
    );
    let refusal = db
        .begin_tenant_tx("00000000-0000-0000-0000-000000000000")
        .await
        .expect_err("a PostgreSQL tenant transaction without a provider is refused");
    assert!(
        refusal.to_string().contains("no explicit org-context provider"),
        "unexpected refusal: {refusal}"
    );

    db.close().await;
    database.drop().await;
}

#[tokio::test]
async fn single_owner_mode_refuses_a_hosted_database_without_touching_it() {
    // The two marks of the hosted layer, each in its own database.
    for (label, setup) in [
        ("so_sec", "CREATE SCHEMA ah_security"),
        (
            "so_pol",
            "CREATE TABLE tenant_rows (org_id text); \
             ALTER TABLE tenant_rows ENABLE ROW LEVEL SECURITY; \
             CREATE POLICY by_org ON tenant_rows USING (org_id = 'a')",
        ),
    ] {
        let database = OwnedDatabase::create(label).await;
        let mut connection = database.as_superuser().await;
        for statement in setup.split(';') {
            sqlx::query(statement)
                .execute(&mut connection)
                .await
                .expect("prepare the hosted-looking database");
        }
        // The owner must own what it would be asked to serve.
        sqlx::query(&format!("ALTER SCHEMA public OWNER TO {}", database.name))
            .execute(&mut connection)
            .await
            .expect("hand the public schema to the owner");

        let refusal = Database::open_single_owner_postgres(&database.url, &pool())
            .await
            .expect_err("a hosted database must be refused in single-owner mode");
        assert!(
            refusal.to_string().contains("hosted multi-tenant"),
            "the refusal must name the cause, got: {refusal}"
        );

        // Refused before anything was migrated.
        let migrated: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_tables WHERE tablename = 'sessions' \
             AND schemaname = 'public'",
        )
        .fetch_one(&mut connection)
        .await
        .expect("look for migrated tables");
        assert_eq!(migrated, 0, "a refused database is left untouched");
        connection.close().await.expect("close");
        database.drop().await;
    }
}

#[tokio::test]
async fn single_owner_mode_reopens_a_current_database_and_keeps_its_rows() {
    let database = OwnedDatabase::create("so_reopen").await;
    {
        let db = Database::open_single_owner_postgres(&database.url, &pool())
            .await
            .expect("first open");
        sqlx::query("CREATE TABLE hub_probe (note text)")
            .execute(db.pool())
            .await
            .expect("create a probe table");
        sqlx::query("INSERT INTO hub_probe VALUES ('survives a restart')")
            .execute(db.pool())
            .await
            .expect("insert");
        db.close().await;
    }
    // A restart: the same open against the current database migrates nothing,
    // refuses nothing and loses nothing.
    let db = Database::open_single_owner_postgres(&database.url, &pool())
        .await
        .expect("second open");
    let note: String = sqlx::query_scalar("SELECT note FROM hub_probe")
        .fetch_one(db.pool())
        .await
        .expect("the row is still there");
    assert_eq!(note, "survives a restart");
    db.close().await;
    database.drop().await;
}

#[tokio::test]
async fn single_owner_mode_refuses_a_non_postgres_or_unreachable_database() {
    let sqlite = Database::open_single_owner_postgres("sqlite::memory:", &pool())
        .await
        .expect_err("SQLite is not a PostgreSQL URL");
    assert!(
        sqlite.to_string().contains("requires a PostgreSQL URL"),
        "{sqlite}"
    );

    // Nothing listens on port 1: the hub must not start from this.
    let unreachable = Database::open_single_owner_postgres(
        "postgres://hub@127.0.0.1:1/hub?connect_timeout=2",
        &PoolConfig {
            connect_timeout: 2,
            ..pool()
        },
    )
    .await
    .expect_err("an unreachable database is an error, never an empty hub");
    assert!(
        unreachable.to_string().contains("could not connect"),
        "unexpected: {unreachable}"
    );
}

/// FSA12, manager decision 2026-11-17: a single-user server on PostgreSQL
/// (the single-owner hub) stores its history's rows under its owner
/// principal (`SINGLE_OWNER_PRINCIPAL`, the scope `HistoryScope::stored_for`
/// gives on PostgreSQL), and the owner rule stays strict: on a migrated
/// single-owner database the sync-state relations refuse `''` and admit the
/// owner principal. No `''` row can exist to migrate, since the rule came with
/// the relations. (The chat-history store itself does not open on PostgreSQL
/// before SDS3's content store; the rule is checked on a relation directly.)
#[tokio::test]
async fn a_single_owner_database_admits_the_owner_principal_and_refuses_the_empty_owner() {
    use ah_local_db::{HistoryScope, SINGLE_OWNER_PRINCIPAL};

    let database = OwnedDatabase::create("so_history").await;
    let db = Database::open_single_owner_postgres(&database.url, &pool())
        .await
        .expect("open the single-owner database");
    let scope = HistoryScope::single_user().stored_for(true);
    assert_eq!(scope.owner_user_id(), SINGLE_OWNER_PRINCIPAL);

    let insert = |owner: &'static str| {
        sqlx::query(
            "INSERT INTO chat_backfill_cursors (org_id, owner_user_id, provider, profile_name) \
             VALUES ($1, $2, 'chatgpt', 'profile-invented')",
        )
        .bind(scope.org_id().to_string())
        .bind(owner)
    };
    let refused = insert("").execute(db.pool()).await.expect_err("the owner rule refuses ''");
    assert!(refused.to_string().contains("check"), "{refused}");
    insert(SINGLE_OWNER_PRINCIPAL)
        .execute(db.pool())
        .await
        .expect("the owner rule admits the owner principal");
    let empty: i64 =
        sqlx::query_scalar("SELECT count(*) FROM chat_backfill_cursors WHERE owner_user_id = ''")
            .fetch_one(db.pool())
            .await
            .expect("count empty owners");
    assert_eq!(empty, 0);

    db.pool().close().await;
    database.drop().await;
}

/// FHA-M9 G2 on a single-owner PostgreSQL hub: a session that ends loses its
/// executor route row, through either status write, whether the session
/// store is built on the hub's pool (as its replicas build it) or on its
/// `Database`; a session that stays live keeps it. This is the hub mode where
/// multi-replica HA runs, so the route rows must not outlive their sessions
/// here (SEC-890 confines the delete to the hubs that keep route rows; this
/// fails if that confinement also stops it on a single-owner hub).
#[tokio::test]
async fn a_single_owner_hub_deletes_an_ended_sessions_executor_route() {
    use ah_local_db::{
        ExecutorSessionRoute, ExecutorSessionRouteStore, SessionRecord, SessionStore, TenantContext,
    };

    let database = OwnedDatabase::create("so_routes").await;
    let db = Database::open_single_owner_postgres(&database.url, &pool())
        .await
        .expect("open the single-owner database");
    assert!(db.is_single_owner_postgres());
    let tenant = TenantContext::default();
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status) \
         VALUES (CAST($1 AS UUID), 'single owner', 'sec890-single-owner', 'active') \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(tenant.org_id().as_str())
    .execute(db.pool())
    .await
    .expect("the default organization");

    let routes = ExecutorSessionRouteStore::new(db.pool());
    for (label, store) in [
        ("pool", SessionStore::new(db.pool(), &tenant)),
        ("database", SessionStore::for_database(&db, &tenant)),
    ] {
        assert!(
            store.keeps_hub_routes(),
            "{label}: a single-owner hub keeps its route rows"
        );
        let ended_by_update = format!("{label}-ended-by-update");
        let ended_by_swap = format!("{label}-ended-by-swap");
        let still_running = format!("{label}-still-running");
        for id in [&ended_by_update, &ended_by_swap, &still_running] {
            store
                .insert(&SessionRecord::new(
                    id.as_str(),
                    "running",
                    "2026-12-18T00:00:00Z",
                ))
                .await
                .unwrap_or_else(|error| panic!("{label}: insert {id}: {error}"));
            routes
                .upsert(&ExecutorSessionRoute {
                    session_id: id.clone(),
                    org_id: None,
                    executor_id: "exec".to_string(),
                    executor_session_id: id.clone(),
                })
                .await
                .unwrap_or_else(|error| panic!("{label}: route {id}: {error}"));
        }
        store
            .update_status(&ended_by_update, "completed", Some("2026-12-18T01:00:00Z"))
            .await
            .unwrap_or_else(|error| panic!("{label}: update_status: {error}"));
        assert!(
            store
                .compare_and_set_status(&ended_by_swap, &["running"], "failed")
                .await
                .unwrap_or_else(|error| panic!("{label}: compare_and_set_status: {error}")),
            "{label}: the session moved to failed"
        );
        store
            .update_status(&still_running, "running", None)
            .await
            .unwrap_or_else(|error| panic!("{label}: keep running: {error}"));

        assert_eq!(
            routes.get(&ended_by_update).await.expect("read route"),
            None,
            "{label}: update_status to a terminal status deletes the route"
        );
        assert_eq!(
            routes.get(&ended_by_swap).await.expect("read route"),
            None,
            "{label}: compare_and_set_status to a terminal status deletes the route"
        );
        assert!(
            routes.get(&still_running).await.expect("read route").is_some(),
            "{label}: a live session keeps its route"
        );
    }

    db.close().await;
    database.drop().await;
}
