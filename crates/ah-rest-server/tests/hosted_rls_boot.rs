// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The DDL helpers use direct SQL, which the workspace lint config flags as a
// disallowed method outside production code. It is appropriate in this test.
#![allow(clippy::disallowed_methods)]

//! M0d/OT8 — prepared REAL hosted-server startup consumes the RLS foundation.
//!
//! These tests drive the PRODUCTION `ah-rest-server` hosted boot path
//! after a distinct one-shot migration, against real PostgreSQL. They prove the
//! serving process receives only prepared request and maintenance identities:
//!
//!   * [`hosted_server_boots_against_forced_rls_postgres`] — a hosted
//!     (multi-tenant) deployment is prepared through `ah_migrate::run_migration`;
//!     the real server start path performs read-only product connectivity and
//!     platform catalog/principal assertions before it SERVES traffic.
//!
//!   * [`hosted_server_refuses_unsafe_postgres`] — a hosted PostgreSQL whose
//!     tenant isolation is damaged after migration makes the read-only prepared
//!     boot assertion fail. Serving does not attempt to heal the catalog and
//!     REFUSES to construct.
//!
//! Both tests go through the same non-test `Server::new(config)` caller chain as
//! the deployed serving unit. Migration is a separate library call made before
//! restricted login preparation; no owner URL appears in `ServerConfig`.
//!
//! Isolation: each test provisions its own PostgreSQL *database* off the admin
//! `DATABASE_URL`, named with the M0b `PgNames::with_suffix`-style per-run-unique
//! token, so the production `public` schema each test migrates is fully isolated.
//! The four fixture roles are unique too, but the narrow
//! `ah_crypto_executor` role is deliberately cluster-global and its exact
//! posture permits only the current fixture owner as a member. Nextest therefore
//! serializes this binary, and teardown revokes that membership and drops the
//! seven cluster-global roles after dropping the test database.
//!
//! Teardown is RAII, not a trailing call: see [`guard_hosted_fixture`] for why
//! (an aborted fixture would otherwise poison every later hosted test in the
//! cluster) and
//! [`aborted_hosted_rls_fixture_does_not_poison_the_shared_crypto_executor`]
//! for the regression that proves the abort path is covered.
//!
//! PostgreSQL is mandatory. Absence of `DATABASE_URL` panics; the canonical
//! `just test-hosted-serving-split-pg` target always provisions an ephemeral
//! PostgreSQL 16 server, so a green result cannot be a passing skip.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::test_support::HostedFixture;
use ah_platform_api::{hosted_boot::quote_ident, schema::PgNames, test_support};
use ah_rest_server::{DeploymentMode, Server, ServerConfig, config::PlatformConfig};
use sqlx::any::{AnyPoolOptions, install_default_drivers};
use sqlx::{AnyPool, Row};
use std::sync::Once;

struct FailureLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

/// This suite's log directory. Shared by [`FailureLog`] and by the
/// hosted-fixture release guard ([`HostedFixture`]) so one suite keeps one log
/// location.
fn test_log_dir() -> std::path::PathBuf {
    std::path::PathBuf::from("target/test-logs/ah-rest-server/hosted-rls")
}

impl FailureLog {
    fn new(name: &str) -> Self {
        use std::io::Write as _;

        let directory = test_log_dir();
        std::fs::create_dir_all(&directory).expect("create hosted RLS test log directory");
        let path = directory.join(format!("{name}-{}-{}.log", std::process::id(), uniq()));
        let mut file = std::fs::File::create(&path).expect("create unique hosted RLS test log");
        writeln!(file, "test={name}").expect("initialize hosted RLS test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl std::fmt::Display) {
        use std::io::Write as _;

        writeln!(self.file, "{message}").expect("append hosted RLS test log");
    }
}

impl Drop for FailureLog {
    fn drop(&mut self) {
        use std::io::Write as _;

        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

const TEST_JWT_SECRET: &str = "hosted-rls-boot-test-secret-long-enough-for-hmac";
const TEST_WORKER_PASSWORD: &str = "hosted_rls_worker_test_pw";
const WORKER_RLS_TABLES: &[&str] = &[
    "channels",
    "channel_secrets",
    "tenant_data_keys",
    "channel_messages",
    "chat_user_bindings",
    "chat_room_bindings",
    "chat_rbac_mappings",
    "scheduled_tasks",
    "scheduled_task_runs",
    "scheduled_task_run_extras",
    "scheduled_tasks_wakeup_signals",
    "sessions",
    "tasks",
    "task_launch_params",
    "starting_points",
    "config_fragments",
    "config_files",
    "hosted_executor_assignments",
    "commands",
];
const WORKER_NON_RLS_TABLES: &[&str] = &["session_events", "recordings_index", "start_token_uses"];

static INSTALL: Once = Once::new();

#[path = "support/session_effect_namespaces.rs"]
mod session_effect_namespaces;
#[path = "support/task_operations_signed_request.rs"]
mod task_operations_signed_request;
#[path = "support/task_wait_events_signed_request.rs"]
mod task_wait_events_signed_request;
#[path = "support/workflow_runs_signed_request.rs"]
mod workflow_runs_signed_request;

fn ensure_drivers() {
    INSTALL.call_once(install_default_drivers);
}

/// Process-and-test-unique suffix, mirroring the `m0b_schema_security.rs` /
/// `m0d_hosted_cell.rs` `uniq()` convention used for per-run isolation.
fn uniq() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}_{}", N.fetch_add(1, Ordering::Relaxed))
}

/// The admin PostgreSQL URL, or `None` if not configured / not PostgreSQL.
fn admin_postgres_url() -> Option<String> {
    let url = std::env::var("DATABASE_URL").ok()?;
    if url.starts_with("postgres:") || url.starts_with("postgresql:") {
        Some(url)
    } else {
        None
    }
}

/// Open an admin (superuser) `AnyPool` from the configured `DATABASE_URL`.
async fn admin_pool(url: &str) -> AnyPool {
    ensure_drivers();
    AnyPoolOptions::new()
        .max_connections(2)
        .connect(url)
        .await
        .unwrap_or_else(|e| panic!("DATABASE_URL is set ({url}) but connecting failed: {e}"))
}

/// Rewrite the database name (the URL path segment) so the returned URL points
/// at `dbname` on the same host/credentials as `admin_url`.
fn url_with_database(admin_url: &str, dbname: &str) -> String {
    let (scheme, rest) = admin_url.split_once("://").expect("url has scheme");
    // rest = [userinfo@]host[:port]/dbname[?params]
    let (authority_and_path, query) = match rest.split_once('?') {
        Some((head, q)) => (head, Some(q)),
        None => (rest, None),
    };
    let authority = authority_and_path
        .rsplit_once('/')
        .map(|(a, _)| a)
        .unwrap_or(authority_and_path);
    match query {
        Some(q) => format!("{scheme}://{authority}/{dbname}?{q}"),
        None => format!("{scheme}://{authority}/{dbname}"),
    }
}

fn url_with_login(url: &str, role: &str, password: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("url has scheme");
    let host_and_db = rest.split_once('@').map_or(rest, |(_, tail)| tail);
    format!("{scheme}://{role}:{password}@{host_and_db}")
}

/// Create a fresh, empty database for one test and return its connection URL.
async fn create_test_database(admin_url: &str, dbname: &str) -> String {
    let admin = admin_pool(admin_url).await;
    // `CREATE DATABASE` cannot run inside a transaction block; `execute` on a
    // pooled connection runs it in autocommit, which is what we want. The name
    // is a `rlsboot_<nanos>_<counter>` token built from a timestamp + atomic
    // counter, so there is no injection surface.
    sqlx::raw_sql(format!("CREATE DATABASE {dbname}").as_str())
        .execute(&admin)
        .await
        .unwrap_or_else(|e| panic!("CREATE DATABASE {dbname} failed: {e}"));
    admin.close().await;
    url_with_database(admin_url, dbname)
}

/// Guard one of this suite's fixtures: a private test database plus the seven
/// cluster-global roles [`prepare_hosted_database`] leaves in the cluster.
///
/// Teardown used to be a TRAILING CALL (`drop_test_database(..).await` at the
/// end of each test). That path is skipped by every abort — a panic, a failed
/// assertion, or a nextest `slow-timeout` kill — and an aborted fixture leaves
/// its owner enrolled in the cluster-global `ah_crypto_executor`, whose posture
/// audit admits exactly one member. Every later hosted test in the same cluster
/// then fails with the same misleading `OrgContextPosture` / `PlatformMigration`
/// error: one bug presenting as many. `Drop` is the only teardown that still
/// runs on those paths, so the guard — not a trailing call — owns the footprint.
/// See [`HostedFixture`] for the full rationale, and
/// [`aborted_hosted_rls_fixture_does_not_poison_the_shared_crypto_executor`] for
/// the regression that proves it.
///
/// The old trailing call additionally issued a bare
/// `DROP ROLE IF EXISTS <delivery worker>`; that role is already part of the
/// platform's own destroy list (`test_support::hosted_fixture_role_names`), and
/// the guard's release ASSERTS every one of those seven roles is gone, so the
/// extra statement is redundant rather than load-bearing.
fn guard_hosted_fixture(admin_url: &str, dbname: &str, names: &PgNames) -> HostedFixture {
    HostedFixture::with_database(&test_log_dir(), admin_url, dbname, names)
}

/// Prepare the product + platform catalogs in the one-shot migrator, then
/// provision distinct restricted request, worker, and maintenance logins.
async fn prepare_hosted_database(db_url: &str, names: &PgNames) -> (String, String, String) {
    run_migration(MigrationConfig {
        migration_database_url: db_url.to_string(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("one-shot product + platform migration");
    let admin = admin_pool(db_url).await;
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    let serving = test_support::prepare_request_login(&admin, db_url, names).await;
    // Product tables live in public while the unique platform catalog lives in
    // the test schema. Production uses public for both; this two-entry test
    // search path models that combined visibility without sharing cluster roles.
    sqlx::raw_sql(&format!(
        "ALTER ROLE {} SET search_path = {}, public",
        names.request, names.schema
    ))
    .execute(&admin)
    .await
    .expect("make product public catalog visible to request login");
    sqlx::raw_sql(&format!(
        "ALTER ROLE {worker} LOGIN PASSWORD '{password}'; \
         ALTER ROLE {worker} SET search_path = {schema}, public;",
        worker = delivery_worker,
        password = TEST_WORKER_PASSWORD,
        schema = names.schema,
    ))
    .execute(&admin)
    .await
    .expect("make exact worker role a direct restricted login");
    for table in WORKER_RLS_TABLES {
        sqlx::raw_sql(&format!(
            "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE public.{table} TO {worker}; \
             DROP POLICY IF EXISTS ah_product_worker_global ON public.{table}; \
             CREATE POLICY ah_product_worker_global ON public.{table} \
               AS PERMISSIVE FOR ALL TO {worker} USING (true) WITH CHECK (true);",
            // The dedicated delivery login inherits these established global
            // worker privileges. Keeping the policies on the platform worker
            // is important: startup audits both the inherited background
            // contract and the delivery role's narrower direct grants.
            worker = names.worker,
        ))
        .execute(&admin)
        .await
        .unwrap_or_else(|error| panic!("install worker fixture for {table}: {error}"));
    }
    for table in WORKER_NON_RLS_TABLES {
        sqlx::raw_sql(&format!(
            "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE public.{table} TO {worker};",
            worker = names.worker,
        ))
        .execute(&admin)
        .await
        .unwrap_or_else(|error| panic!("install direct worker grant for {table}: {error}"));
    }
    // Mirror the platform registry's exact sequence authority. Granting every
    // public sequence would include audit_events_id_seq; the delivery login
    // inherits this role, so that would silently widen its direct write-only
    // audit grant into readable sequence authority.
    for table in WORKER_RLS_TABLES {
        let sequences: Vec<String> = sqlx::query_scalar(
            "SELECT CAST(sequence_class.relname AS TEXT) \
             FROM pg_class table_class \
             JOIN pg_namespace table_namespace \
               ON table_namespace.oid = table_class.relnamespace \
             JOIN pg_attrdef column_default ON column_default.adrelid = table_class.oid \
             JOIN pg_depend dependency ON dependency.classid = 'pg_attrdef'::regclass \
               AND dependency.objid = column_default.oid \
               AND dependency.refclassid = 'pg_class'::regclass \
             JOIN pg_class sequence_class ON sequence_class.oid = dependency.refobjid \
               AND sequence_class.relkind = 'S' \
             WHERE table_namespace.nspname = 'public' AND table_class.relname = $1",
        )
        .bind(*table)
        .fetch_all(&admin)
        .await
        .unwrap_or_else(|error| panic!("inspect worker sequences for {table}: {error}"));
        for sequence in sequences {
            let sequence = quote_ident(&sequence)
                .unwrap_or_else(|error| panic!("quote worker sequence for {table}: {error}"));
            sqlx::raw_sql(&format!(
                "GRANT USAGE, SELECT ON SEQUENCE public.{sequence} TO {}",
                names.worker
            ))
            .execute(&admin)
            .await
            .unwrap_or_else(|error| {
                panic!("grant worker access to sequence public.{sequence}: {error}")
            });
        }
    }
    let worker = url_with_login(db_url, &delivery_worker, TEST_WORKER_PASSWORD);
    let maintenance = test_support::prepare_maintenance_login(&admin, db_url, names).await;
    admin.close().await;
    (serving, worker, maintenance)
}

/// Build the hosted config using only restricted serving identities.
fn hosted_config(
    serving_url: &str,
    worker_url: &str,
    maintenance_url: &str,
    names: &PgNames,
) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("dynamic loopback bind addr"),
        // The real hosted server connects to PostgreSQL via `database_path`
        // (the `DefaultServerDependencies` path opens it as the live pool).
        database_path: serving_url.to_string(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec!["agent-harbor-local-session".to_string()]),
        jwt_audiences: Some(vec!["agent-harbor-hosted-api".to_string()]),
        platform: PlatformConfig {
            enabled: true,
            local_identity_fixtures_enabled: false,
            billing_service_url: None,
            serving_database_url: Some(serving_url.to_string()),
            worker_database_url: Some(worker_url.to_string()),
            maintenance_database_url: Some(maintenance_url.to_string()),
            org_context_signer: Some(test_support::org_context_signer_for_tests()),
            // M15-G2 fail-closed: the real-hosted plane now requires a 32-byte KEK.
            // A fixed test KEK (NEVER production) satisfies the invariant.
            sso_secrets_kek: Some((vec![0x42u8; 32], "hosted-rls-boot-test-kek-v1".to_string())),
            canonical_origin: None,
            front_door_origin_hosts: Vec::new(),
            marketing_root: None,
            executor_svid_ca_cert_path: None,
            executor_svid_ca_key_path: None,
            executor_trust_domain: None,
            executor_gateway_url: None,
            byo_executor_enabled: false,
            managed_executor_enabled: false,
            self_enroll_mints_per_minute: None,
            sdk_token_key: ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&[0x5du8; 32]),
            executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(&[0x6eu8; 32]),
            max_session_lifetime_secs: None,
            executor_svid_lifetime_secs: None,
        },
        hosted_pg_names: Some(names.clone()),
        ..Default::default()
    }
}

// ============================================================================
// (a) Safe forced-RLS PostgreSQL → the real hosted server boots + serves.
// ============================================================================

#[tokio::test]
async fn hosted_server_boots_against_forced_rls_postgres() {
    let mut log = FailureLog::new("hosted-clean-boot-exact-delivery-authority");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );

    let dbname = format!("rlsboot_safe_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    // Drive the REAL production hosted boot path. `Server::new` connects product
    // state through the request identity, then prepared platform boot validates
    // the catalog and both restricted principals without DDL.
    let server = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let server = match server {
        Ok(s) => s,
        Err(e) => {
            log.record(format!("server_boot_error={e:?}"));
            // No explicit release: the panic below unwinds through
            // `fixture`, whose `Drop` performs the same teardown. That is
            // exactly the path a trailing call used to miss.
            panic!("hosted server must boot against a clean forced-RLS PostgreSQL, got: {e}");
        }
    };

    // The server actually serves: bind + serve + hit the liveness probe.
    let bound = server.bind().await.expect("bind hosted server");
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        // The serve future runs until the process / task is dropped.
        let _ = bound.serve().await;
    });

    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut served = false;
    loop {
        if let Ok(resp) = client.get(&healthz).send().await {
            if resp.status().is_success() {
                served = true;
                break;
            }
        }
        if tokio::time::Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    handle.abort();
    log.record(format!("served_healthz={served}"));
    fixture.release().await;

    assert!(
        served,
        "the hosted server booted against forced-RLS PostgreSQL must serve /api/v1/healthz",
    );
}

// ============================================================================
// (a2) Co-application: the ah-local-db task `sessions` table and the platform
//      cookie `auth_sessions` table must COEXIST on one hosted database.
//
// Regression for the hosted-correctness bug where the platform browser-cookie
// session table was also named `sessions`: the one-shot applies product
// migrations (creating the TASK `sessions` table with `task_id`) and then the
// platform schema. When the platform table shared the name, its
// `CREATE TABLE IF NOT EXISTS sessions`
// NO-OPed against the task table and the follow-on
// `CREATE INDEX ... ON sessions(user_id)` ERRORED (no `user_id` column) —
// breaking M1 cookie-session auth on hosted. Renaming the platform table to
// `auth_sessions` removes the collision; this test proves BOTH tables exist on
// the SAME booted database with their DISTINCT identifying columns.
// ============================================================================

#[tokio::test]
async fn task_sessions_and_auth_sessions_coexist_on_hosted_boot() {
    let mut log = FailureLog::new("hosted-coexist-exact-delivery-authority");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );

    let dbname = format!("rlsboot_coexist_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    // Drive the REAL production hosted boot path after the one-shot prepared the
    // product `sessions` and platform `auth_sessions` tables in the same
    // database. Serving must connect without rewriting either.
    let server = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let server = match server {
        Ok(s) => s,
        Err(e) => {
            log.record(format!("server_boot_error={e:?}"));
            // No explicit release: the panic below unwinds through
            // `fixture`, whose `Drop` performs the same teardown. That is
            // exactly the path a trailing call used to miss.
            panic!(
                "hosted server must boot with both ah-local-db task sessions and platform \
                 auth_sessions co-applied to one database, got: {e}"
            );
        }
    };

    // The boot succeeded, which already proves the collision is gone (before the
    // rename, the platform `CREATE INDEX ... ON sessions(user_id)` errored on the
    // task `sessions` table and `Server::new` returned `Err`). Now inspect the
    // live catalog on the SAME prepared database to prove the two
    // tables are distinct, non-colliding entities with their identifying columns.
    let probe = admin_pool(&db_url).await;
    let column_count = |pool: AnyPool, table: &'static str, column: &'static str| async move {
        let sql = format!(
            "SELECT count(*) AS c FROM information_schema.columns \
             WHERE table_schema = 'public' AND table_name = '{table}' AND column_name = '{column}'"
        );
        sqlx::query(&sql)
            .fetch_one(&pool)
            .await
            .unwrap_or_else(|e| panic!("catalog probe for {table}.{column} failed: {e}"))
            .get::<i64, _>("c")
    };

    let task_sessions_task_id = column_count(probe.clone(), "sessions", "task_id").await;
    let task_sessions_user_id = column_count(probe.clone(), "sessions", "user_id").await;
    let platform_column_count = |pool: AnyPool,
                                 schema: String,
                                 table: &'static str,
                                 column: &'static str| async move {
        let sql = format!(
            "SELECT count(*) AS c FROM information_schema.columns \
                 WHERE table_schema = '{schema}' AND table_name = '{table}' \
                   AND column_name = '{column}'"
        );
        sqlx::query(&sql)
            .fetch_one(&pool)
            .await
            .unwrap_or_else(|e| panic!("catalog probe for {schema}.{table}.{column} failed: {e}"))
            .get::<i64, _>("c")
    };
    let auth_sessions_user_id = platform_column_count(
        probe.clone(),
        names.schema.clone(),
        "auth_sessions",
        "user_id",
    )
    .await;
    let auth_sessions_task_id = platform_column_count(
        probe.clone(),
        names.schema.clone(),
        "auth_sessions",
        "task_id",
    )
    .await;
    log.record(format!(
        "task_sessions_task_id={task_sessions_task_id} \
         task_sessions_user_id={task_sessions_user_id} \
         auth_sessions_task_id={auth_sessions_task_id} \
         auth_sessions_user_id={auth_sessions_user_id}"
    ));
    probe.close().await;
    drop(server);

    fixture.release().await;

    assert_eq!(
        task_sessions_task_id, 1,
        "the ah-local-db task `sessions` table must exist with its `task_id` column",
    );
    assert_eq!(
        task_sessions_user_id, 0,
        "the task `sessions` table must NOT carry the cookie-session `user_id` column \
         (that would mean the platform table collided onto it)",
    );
    assert_eq!(
        auth_sessions_user_id, 1,
        "the platform `auth_sessions` table must exist with its `user_id` column",
    );
    assert_eq!(
        auth_sessions_task_id, 0,
        "the platform `auth_sessions` table must NOT carry the task `task_id` column",
    );
}

// ============================================================================
// (a3) Feedback delivery recovery runs real-hosted, as the restricted worker.
//
// A feedback request is committed before it is delivered on its origin
// channel; the recovery sweep (`feedback_channels::recover_undelivered`)
// finishes what a stopped server left behind
// (`specs/Communication-Channels.md` § "Delivery survives a restart"). On a
// real-hosted deployment it runs on the background-worker pool, which logs in
// as the session delivery worker: NOSUPERUSER, NOBYPASSRLS, under FORCE ROW
// LEVEL SECURITY, with no signed organization context. Its only authority on
// `feedback_requests` is the `ah_session_delivery_worker` policy the one-shot
// migrator converges. This test boots the real hosted server over a database
// holding what a crash leaves, in two organizations, and requires the sweep
// to finish each row there.
// ============================================================================

/// Insert one organization and one of its tasks, as the fixture superuser.
async fn seed_feedback_org(admin: &AnyPool, label: &str) -> (String, String) {
    let org = uuid::Uuid::new_v4().to_string();
    let task = format!("feedback-recovery-{label}-{}", uniq());
    sqlx::query(
        "INSERT INTO public.orgs (id, name, slug, status) \
         VALUES (CAST($1 AS UUID), $2, $3, 'active')",
    )
    .bind(&org)
    .bind(format!("Feedback recovery {label}"))
    .bind(format!("feedback-recovery-{label}-{}", uniq()))
    .execute(admin)
    .await
    .unwrap_or_else(|error| panic!("seed org {label}: {error}"));
    sqlx::query(
        "INSERT INTO public.tasks (id, org_id, prompt, status) \
         VALUES ($1, CAST($2 AS UUID), 'recover undelivered feedback', 'running')",
    )
    .bind(&task)
    .bind(&org)
    .execute(admin)
    .await
    .unwrap_or_else(|error| panic!("seed task {label}: {error}"));
    (org, task)
}

/// Insert a pending feedback request in the given delivery state, created
/// long before the sweep's grace period, as the fixture superuser. `lease` is
/// the claim's lease for an `in_flight` row (or a `pending` row's retry time).
async fn seed_feedback_request(
    admin: &AnyPool,
    org: &str,
    task: &str,
    origin: serde_json::Value,
    delivery_state: &str,
    lease: Option<&str>,
) -> i64 {
    seed_feedback_request_with(
        admin,
        org,
        task,
        origin,
        "pending",
        delivery_state,
        lease,
        None,
    )
    .await
}

/// [`seed_feedback_request`] with the request's `status` and recorded
/// `channel_delivery` chosen too.
#[allow(clippy::too_many_arguments)]
async fn seed_feedback_request_with(
    admin: &AnyPool,
    org: &str,
    task: &str,
    origin: serde_json::Value,
    status: &str,
    delivery_state: &str,
    lease: Option<&str>,
    channel_delivery: Option<serde_json::Value>,
) -> i64 {
    let channel = origin["channel"].as_str().expect("origin channel").to_string();
    sqlx::query_scalar(
        "INSERT INTO public.feedback_requests \
           (task_id, org_id, feedback_type, question, status, origin, origin_channel, \
            delivery_state, delivery_lease_until, channel_delivery, created_at, updated_at) \
         VALUES ($1, CAST($2 AS UUID), 'question', 'Keep the guest checkout?', $3, \
                 CAST($4 AS JSONB), $5, $6, $7, CAST($8 AS JSONB), \
                 NOW() - INTERVAL '10 minutes', NOW() - INTERVAL '10 minutes') \
         RETURNING CAST(id AS BIGINT)",
    )
    .bind(task)
    .bind(org)
    .bind(status)
    .bind(origin.to_string())
    .bind(channel)
    .bind(delivery_state)
    .bind(lease)
    .bind(channel_delivery.map(|delivery| delivery.to_string()))
    .fetch_one(admin)
    .await
    .unwrap_or_else(|error| panic!("seed feedback request ({delivery_state}): {error}"))
}

/// The recorded delivery state and `FeedbackChannelDelivery` of one request.
async fn feedback_delivery(admin: &AnyPool, id: i64) -> (String, Option<serde_json::Value>) {
    let row = sqlx::query(
        "SELECT delivery_state, CAST(channel_delivery AS TEXT) AS delivery \
         FROM public.feedback_requests WHERE id = $1",
    )
    .bind(id)
    .fetch_one(admin)
    .await
    .unwrap_or_else(|error| panic!("read feedback request {id}: {error}"));
    let delivery: Option<String> = row.get("delivery");
    (
        row.get("delivery_state"),
        delivery.map(|text| serde_json::from_str(&text).expect("delivery is JSON")),
    )
}

#[tokio::test]
async fn feedback_delivery_recovery_runs_real_hosted_as_the_restricted_worker() {
    let mut log = FailureLog::new("hosted-feedback-delivery-recovery");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );

    let dbname = format!("rlsboot_feedback_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;
    let admin = admin_pool(&db_url).await;

    // The posture this test is about: forced RLS on the relation, and a worker
    // login that can neither bypass it nor sign an organization context.
    let (rls, forced): (bool, bool) = sqlx::query_as(
        "SELECT relrowsecurity, relforcerowsecurity FROM pg_catalog.pg_class \
         WHERE oid = CAST('public.feedback_requests' AS regclass)",
    )
    .fetch_one(&admin)
    .await
    .expect("inspect feedback_requests row security");
    let worker = admin_pool(&worker_url).await;
    let (worker_role, worker_bypasses): (String, bool) = sqlx::query_as(
        "SELECT CAST(current_user AS TEXT), rolsuper OR rolbypassrls \
         FROM pg_catalog.pg_roles WHERE rolname = current_user",
    )
    .fetch_one(&worker)
    .await
    .expect("inspect the worker login");
    worker.close().await;
    log.record(format!(
        "rls={rls} forced={forced} worker_role={worker_role} worker_bypasses={worker_bypasses}"
    ));
    assert!(
        rls && forced,
        "feedback_requests must be under FORCE ROW LEVEL SECURITY"
    );
    assert_eq!(
        worker_role,
        ah_local_db::hosted_session_delivery_worker_role(&names.worker)
            .expect("derive delivery worker role"),
        "the background pool must log in as the session delivery worker"
    );
    assert!(
        !worker_bypasses,
        "the worker login must not bypass row security"
    );

    // What a crash leaves, in two organizations: requests committed and never
    // delivered on an Agent Harbor surface, a third-party send interrupted
    // after its claim (its lease long expired), and -- the control -- a request
    // whose delivery is already settled, which the sweep must leave alone.
    let (org_a, task_a) = seed_feedback_org(&admin, "a").await;
    let (org_b, task_b) = seed_feedback_org(&admin, "b").await;
    let tray = seed_feedback_request(
        &admin,
        &org_a,
        &task_a,
        serde_json::json!({ "channel": "tray" }),
        "pending",
        None,
    )
    .await;
    let settled = seed_feedback_request(
        &admin,
        &org_a,
        &task_a,
        serde_json::json!({ "channel": "tray" }),
        "done",
        None,
    )
    .await;
    let webui = seed_feedback_request(
        &admin,
        &org_b,
        &task_b,
        serde_json::json!({ "channel": "webui" }),
        "pending",
        None,
    )
    .await;
    let interrupted = seed_feedback_request(
        &admin,
        &org_b,
        &task_b,
        serde_json::json!({ "channel": "telegram", "conversationId": "4242" }),
        "in_flight",
        Some("1970-01-01T00:00:00.000Z"),
    )
    .await;
    // Retractions a withdrawal left owed (`in_flight` on a withdrawn request,
    // lease expired): a recorded Telegram message, and a send whose outcome
    // was never recorded. Telegram is not connected in this organization, so
    // neither can be retracted: each must be closed as a final failure with
    // the reason, never re-armed or re-sent. And two rows that must wait: a
    // delivery deferred by a channel store blip (`pending`, retry time
    // ahead) and a retraction scheduled again after a transient failure
    // (`in_flight`, retry time ahead).
    let telegram_origin = serde_json::json!({ "channel": "telegram", "conversationId": "4242" });
    let owed_deletion = seed_feedback_request_with(
        &admin,
        &org_b,
        &task_b,
        telegram_origin.clone(),
        "withdrawn",
        "in_flight",
        Some("1970-01-01T00:00:00.000Z"),
        Some(serde_json::json!({
            "channel": "telegram", "mode": "request", "needs": [], "unmet": [],
            "link": "http://ah.test/link", "state": "delivered",
            "platformMessageId": "9001", "deliveredAt": "2026-10-11T00:00:00.000Z"
        })),
    )
    .await;
    let owed_notice = seed_feedback_request_with(
        &admin,
        &org_a,
        &task_a,
        telegram_origin.clone(),
        "withdrawn",
        "in_flight",
        Some("1970-01-01T00:00:00.000Z"),
        None,
    )
    .await;
    let deferred = seed_feedback_request(
        &admin,
        &org_a,
        &task_a,
        telegram_origin.clone(),
        "pending",
        Some("2999-01-01T00:00:00.000Z"),
    )
    .await;
    let retrying = seed_feedback_request_with(
        &admin,
        &org_b,
        &task_b,
        telegram_origin,
        "withdrawn",
        "in_flight",
        Some("2999-01-01T00:00:00.000Z"),
        None,
    )
    .await;
    log.record(format!(
        "org_a={org_a} org_b={org_b} tray={tray} settled={settled} webui={webui} \
         interrupted={interrupted} owed_deletion={owed_deletion} owed_notice={owed_notice} \
         deferred={deferred} retrying={retrying}"
    ));

    // The REAL hosted boot path. The sweep starts when the server binds.
    let server = match Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await
    {
        Ok(server) => server,
        Err(error) => {
            log.record(format!("server_boot_error={error:?}"));
            panic!("hosted server must boot against a clean forced-RLS PostgreSQL, got: {error}");
        }
    };
    let bound = server.bind().await.expect("bind hosted server");
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // The first pass runs right after bind; allow for a slow host.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let recovered = loop {
        let states = [
            feedback_delivery(&admin, tray).await,
            feedback_delivery(&admin, webui).await,
            feedback_delivery(&admin, interrupted).await,
            feedback_delivery(&admin, owed_deletion).await,
            feedback_delivery(&admin, owed_notice).await,
        ];
        if states.iter().all(|(state, _)| state == "done") {
            break Some(states);
        }
        if tokio::time::Instant::now() > deadline {
            log.record(format!("unfinished={states:?}"));
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let settled_after = feedback_delivery(&admin, settled).await;
    // The first pass ran (the rows above are settled); give a second pass no
    // chance to be the one that would wrongly touch the waiting rows by
    // reading them only now.
    let deferred_after = feedback_delivery(&admin, deferred).await;
    let retrying_after = feedback_delivery(&admin, retrying).await;
    serving.abort();
    let _ = serving.await;
    log.record(format!(
        "recovered={recovered:?} settled_after={settled_after:?} \
         deferred_after={deferred_after:?} retrying_after={retrying_after:?}"
    ));
    admin.close().await;
    fixture.release().await;

    let [
        (_, tray_delivery),
        (_, webui_delivery),
        (_, interrupted_delivery),
        (_, owed_deletion_delivery),
        (_, owed_notice_delivery),
    ] = recovered.expect("the recovery sweep must finish every unfinished delivery real-hosted");
    let tray_delivery = tray_delivery.expect("the tray delivery is recorded");
    assert_eq!(tray_delivery["channel"], "tray");
    assert_eq!(tray_delivery["state"], "delivered");
    let link = tray_delivery["link"].as_str().expect("the delivery carries the request link");
    assert!(
        link.contains(&format!("/tasks/{task_a}?feedback={tray}")),
        "the link points at the request in its own organization's task: {link}"
    );
    let webui_delivery = webui_delivery.expect("the WebUI delivery is recorded");
    assert_eq!(webui_delivery["channel"], "webui");
    assert_eq!(webui_delivery["state"], "delivered");
    // An interrupted send on a channel that cannot recognise a repeat is
    // settled at most once: recorded failed with the reason, never re-sent.
    let interrupted_delivery = interrupted_delivery.expect("the interrupted delivery is settled");
    assert_eq!(interrupted_delivery["channel"], "telegram");
    assert_eq!(interrupted_delivery["state"], "failed");
    assert!(
        interrupted_delivery["error"]
            .as_str()
            .is_some_and(|error| error.contains("was interrupted")),
        "the settled delivery says it was interrupted: {interrupted_delivery}"
    );
    assert_eq!(
        interrupted_delivery["outcomeUnknown"], true,
        "an interrupted send's outcome is recorded as unknown: {interrupted_delivery}"
    );
    assert_eq!(
        settled_after,
        ("done".to_string(), None),
        "a settled delivery is never touched again"
    );
    // Owed retractions are settled as the worker, under forced RLS: the
    // deletion fails (Telegram is not connected here) and says so, the
    // notice cannot be posted and says so; neither is retried.
    let owed_deletion_delivery =
        owed_deletion_delivery.expect("the owed deletion's outcome is recorded");
    assert_eq!(owed_deletion_delivery["state"], "delivered");
    assert_eq!(owed_deletion_delivery["platformMessageId"], "9001");
    assert!(
        owed_deletion_delivery["error"]
            .as_str()
            .is_some_and(|error| error.starts_with("retraction failed:")),
        "{owed_deletion_delivery}"
    );
    assert!(owed_deletion_delivery.get("retractionAttempts").is_none());
    let owed_notice_delivery = owed_notice_delivery.expect("the owed notice's outcome is recorded");
    assert_eq!(owed_notice_delivery["state"], "failed");
    assert_eq!(owed_notice_delivery["outcomeUnknown"], true);
    assert!(
        owed_notice_delivery["error"]
            .as_str()
            .is_some_and(|error| error.contains("withdrawn meanwhile")),
        "{owed_notice_delivery}"
    );
    // Rows waiting for their retry time are left alone.
    assert_eq!(
        deferred_after,
        ("pending".to_string(), None),
        "a deferred delivery waits for its retry time"
    );
    assert_eq!(
        retrying_after,
        ("in_flight".to_string(), None),
        "a retraction scheduled again waits for its retry time"
    );
}

// ============================================================================
// (b) UNSAFE PostgreSQL → the real hosted server refuses to boot / serve.
// ============================================================================

#[tokio::test]
async fn hosted_server_refuses_unsafe_postgres() {
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );

    let dbname = format!("rlsboot_unsafe_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;

    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    // Seed an UNSAFE state after migration: a tenant table (`org_members`) owned
    // by the non-privileged request role. Prepared serving must report
    // `RoleOwnsTenantTable` rather than attempting a repair.
    {
        let admin = admin_pool(&db_url).await;
        // Corrupt the already-prepared catalog after migration. Prepared serving
        // must reject it read-only; it is not allowed to repair/re-own the table.
        sqlx::raw_sql(&format!(
            "ALTER TABLE {}.org_members OWNER TO {}",
            names.schema, names.request
        ))
        .execute(&admin)
        .await
        .expect("make request role own the platform tenant table");
        admin.close().await;
    }

    // Drive the REAL production hosted boot path. Its read-only boot assertion
    // must report the violation, return an error, and refuse to construct.
    let result = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;

    let refused = result.is_err();
    let err_text = match &result {
        Ok(_) => "<server booted>".to_string(),
        Err(e) => e.to_string(),
    };
    // If the server unexpectedly booted, drop it before cleanup so the database
    // can be removed.
    drop(result);

    fixture.release().await;

    assert!(
        refused,
        "the hosted server MUST refuse to boot against an unsafe PostgreSQL (a tenant table \
         owned by the request role); instead it booted",
    );
    assert!(
        err_text.to_lowercase().contains("unsafe")
            || err_text.to_lowercase().contains("isolation")
            || err_text.to_lowercase().contains("refusing"),
        "the refusal must be the hosted-boot safety failure (fail closed); got: {err_text}",
    );
}

#[tokio::test]
async fn hosted_server_refuses_durable_delivery_table_without_tenant_policy() {
    let mut log = FailureLog::new("durable-delivery-policy-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_delivery_unsafe_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let admin = admin_pool(&db_url).await;
    sqlx::raw_sql("DROP POLICY ah_tenant_isolation ON public.session_delivery_operations")
        .execute(&admin)
        .await
        .expect("remove durable-delivery tenant policy");
    admin.close().await;

    let result = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let error = result.as_ref().err().map(ToString::to_string);
    log.record(format!("boot_result={error:?}"));
    drop(result);
    fixture.release().await;

    let error = error.expect("unsafe durable-delivery table must refuse hosted startup");
    assert!(
        error.contains("durable session-delivery posture is unsafe"),
        "refusal must identify the product-owned durable inbox posture: {error}"
    );
}

/// The four session-supervision ledgers are forced-RLS by ah-migrate
/// convergence only; the pinned platform registry does not know them, so the
/// product boot posture check is the only thing that notices drift.
///
/// One fixture proves three independent drifts, one at a time: RLS no longer
/// FORCED, an extra permissive policy that would OR around tenant isolation,
/// and a widened request grant (DELETE). Each must refuse the real hosted boot
/// with a message naming the drifted relation. After each drift is reverted
/// exactly, the same catalog must boot again, so the refusals are attributable
/// to the drift and not to the fixture.
#[tokio::test]
async fn hosted_server_refuses_drifted_session_supervision_ledger() {
    let mut log = FailureLog::new("session-supervision-ledger-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_ledger_drift_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    // (relation, drift, exact revert)
    let drifts = [
        (
            "session_obligations",
            "ALTER TABLE public.session_obligations NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.session_obligations FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "executor_session_assignments",
            "CREATE POLICY stale_permissive_ledger_policy \
               ON public.executor_session_assignments USING (true) WITH CHECK (true)"
                .to_string(),
            "DROP POLICY stale_permissive_ledger_policy ON public.executor_session_assignments"
                .to_string(),
        ),
        (
            "session_recovery_attempts",
            format!(
                "GRANT DELETE ON TABLE public.session_recovery_attempts TO {}",
                names.request
            ),
            format!(
                "REVOKE DELETE ON TABLE public.session_recovery_attempts FROM {}",
                names.request
            ),
        ),
    ];
    let mut refusals = Vec::new();
    for (table, drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed ledger drift on {table}: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift_table={table} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert ledger drift on {table}: {error}"));
        admin.close().await;
        refusals.push((*table, error));
    }

    // The reverted catalog is the migrated one again and must boot.
    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (table, error) in refusals {
        let error = error.unwrap_or_else(|| {
            panic!("a drifted session-supervision ledger `{table}` must refuse hosted startup")
        });
        assert!(
            error.contains(&format!("session-supervision ledger `{table}`"))
                && error.contains("refusing production startup"),
            "refusal must name the drifted session-supervision ledger `{table}`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) ledger catalog must boot"
    );
}

/// `drafts`, `events`, `login_requests`, `org_executor_policies` and
/// `policy_decision_log` are forced-RLS by ah-migrate convergence only, like
/// the ledgers, so the product boot posture check is the only thing that
/// notices drift. Independent drifts, one at a time:
/// `drafts` RLS no longer FORCED, a widened request grant on the read-only
/// `events` table, and request authority on the `events` id sequence nobody
/// may use; `login_requests` RLS no longer FORCED, a request DELETE, the
/// request role's USAGE on `login_requests_id_seq` taken away (its inserts
/// would fail), a widened request UPDATE on that sequence, PUBLIC USAGE on it,
/// and the request's USAGE/SELECT on it held WITH GRANT OPTION; and that same
/// USAGE/SELECT on the `events` id sequence, which the `login_requests`
/// allowance must not extend to; `org_executor_policies` RLS no longer
/// FORCED and a request UPDATE or INSERT on it (a tenant request could lift
/// its own org's self-enroll revocation or reset its `access_epoch`);
/// `policy_decision_log` RLS no longer FORCED, a request UPDATE or DELETE on
/// the append-only decision chain, and the request's INSERT taken away (every
/// decision append would fail); the WA4 execution profile relations
/// (`execution_profile_revisions` RLS no longer FORCED or a request UPDATE on
/// it, a request DELETE on `execution_profile_bindings`, the request's INSERT
/// on `execution_profile_binding_revisions` taken away); the WA5
/// `execution_contracts` (RLS no longer FORCED, a request UPDATE). Each
/// must refuse the real hosted boot naming
/// the relation; the reverted
/// catalog must boot again, so the refusals are attributable to the drift.
#[tokio::test]
async fn hosted_server_refuses_drifted_signed_request_tenant_relation() {
    let mut log = FailureLog::new("signed-request-tenant-relation-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_tenant_drift_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    // (relation, drift, exact revert)
    let drifts = [
        (
            "drafts",
            "ALTER TABLE public.drafts NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.drafts FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "events",
            format!("GRANT INSERT ON TABLE public.events TO {}", names.request),
            format!(
                "REVOKE INSERT ON TABLE public.events FROM {}",
                names.request
            ),
        ),
        (
            "events",
            format!(
                "GRANT USAGE ON SEQUENCE public.events_id_seq TO {}",
                names.request
            ),
            format!(
                "REVOKE USAGE ON SEQUENCE public.events_id_seq FROM {}",
                names.request
            ),
        ),
        (
            "login_requests",
            "ALTER TABLE public.login_requests NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.login_requests FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "login_requests",
            format!(
                "GRANT DELETE ON TABLE public.login_requests TO {}",
                names.request
            ),
            format!(
                "REVOKE DELETE ON TABLE public.login_requests FROM {}",
                names.request
            ),
        ),
        (
            "login_requests",
            format!(
                "REVOKE USAGE ON SEQUENCE public.login_requests_id_seq FROM {}",
                names.request
            ),
            format!(
                "GRANT USAGE ON SEQUENCE public.login_requests_id_seq TO {}",
                names.request
            ),
        ),
        (
            "login_requests",
            format!(
                "GRANT UPDATE ON SEQUENCE public.login_requests_id_seq TO {}",
                names.request
            ),
            format!(
                "REVOKE UPDATE ON SEQUENCE public.login_requests_id_seq FROM {}",
                names.request
            ),
        ),
        (
            "login_requests",
            "GRANT USAGE ON SEQUENCE public.login_requests_id_seq TO PUBLIC".to_string(),
            "REVOKE USAGE ON SEQUENCE public.login_requests_id_seq FROM PUBLIC".to_string(),
        ),
        (
            "login_requests",
            format!(
                "GRANT USAGE, SELECT ON SEQUENCE public.login_requests_id_seq TO {} \
                 WITH GRANT OPTION",
                names.request
            ),
            format!(
                "REVOKE GRANT OPTION FOR USAGE, SELECT ON SEQUENCE \
                 public.login_requests_id_seq FROM {}",
                names.request
            ),
        ),
        (
            "org_executor_policies",
            "ALTER TABLE public.org_executor_policies NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.org_executor_policies FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "org_executor_policies",
            format!(
                "GRANT UPDATE ON TABLE public.org_executor_policies TO {}",
                names.request
            ),
            format!(
                "REVOKE UPDATE ON TABLE public.org_executor_policies FROM {}",
                names.request
            ),
        ),
        (
            "org_executor_policies",
            format!(
                "GRANT INSERT ON TABLE public.org_executor_policies TO {}",
                names.request
            ),
            format!(
                "REVOKE INSERT ON TABLE public.org_executor_policies FROM {}",
                names.request
            ),
        ),
        (
            "policy_decision_log",
            "ALTER TABLE public.policy_decision_log NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.policy_decision_log FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "policy_decision_log",
            format!(
                "GRANT UPDATE ON TABLE public.policy_decision_log TO {}",
                names.request
            ),
            format!(
                "REVOKE UPDATE ON TABLE public.policy_decision_log FROM {}",
                names.request
            ),
        ),
        (
            "policy_decision_log",
            format!(
                "GRANT DELETE ON TABLE public.policy_decision_log TO {}",
                names.request
            ),
            format!(
                "REVOKE DELETE ON TABLE public.policy_decision_log FROM {}",
                names.request
            ),
        ),
        (
            "policy_decision_log",
            format!(
                "REVOKE INSERT ON TABLE public.policy_decision_log FROM {}",
                names.request
            ),
            format!(
                "GRANT INSERT ON TABLE public.policy_decision_log TO {}",
                names.request
            ),
        ),
        // WA4: published execution profile revisions and binding pins are
        // immutable history: forced RLS, and request SELECT/INSERT only.
        (
            "execution_profile_revisions",
            "ALTER TABLE public.execution_profile_revisions NO FORCE ROW LEVEL SECURITY"
                .to_string(),
            "ALTER TABLE public.execution_profile_revisions FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "execution_profile_revisions",
            format!(
                "GRANT UPDATE ON TABLE public.execution_profile_revisions TO {}",
                names.request
            ),
            format!(
                "REVOKE UPDATE ON TABLE public.execution_profile_revisions FROM {}",
                names.request
            ),
        ),
        (
            "execution_profile_bindings",
            format!(
                "GRANT DELETE ON TABLE public.execution_profile_bindings TO {}",
                names.request
            ),
            format!(
                "REVOKE DELETE ON TABLE public.execution_profile_bindings FROM {}",
                names.request
            ),
        ),
        (
            "execution_profile_binding_revisions",
            format!(
                "REVOKE INSERT ON TABLE public.execution_profile_binding_revisions FROM {}",
                names.request
            ),
            format!(
                "GRANT INSERT ON TABLE public.execution_profile_binding_revisions TO {}",
                names.request
            ),
        ),
        // WA5: admitted execution contracts are immutable: forced RLS, and
        // request SELECT/INSERT only.
        (
            "execution_contracts",
            "ALTER TABLE public.execution_contracts NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.execution_contracts FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "execution_contracts",
            format!(
                "GRANT UPDATE ON TABLE public.execution_contracts TO {}",
                names.request
            ),
            format!(
                "REVOKE UPDATE ON TABLE public.execution_contracts FROM {}",
                names.request
            ),
        ),
        // Public-Telemetry-Badges M3: the chat-platform installs are class R
        // (forced RLS; request SELECT/INSERT/UPDATE, never DELETE; USAGE
        // alone on the id sequence their inserts draw from).
        (
            "chat_org_installs",
            "ALTER TABLE public.chat_org_installs NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.chat_org_installs FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "chat_org_installs",
            format!(
                "GRANT DELETE ON TABLE public.chat_org_installs TO {}",
                names.request
            ),
            format!(
                "REVOKE DELETE ON TABLE public.chat_org_installs FROM {}",
                names.request
            ),
        ),
        (
            "chat_org_installs",
            format!(
                "REVOKE USAGE ON SEQUENCE public.chat_org_installs_id_seq FROM {}",
                names.request
            ),
            format!(
                "GRANT USAGE ON SEQUENCE public.chat_org_installs_id_seq TO {}",
                names.request
            ),
        ),
        (
            "chat_org_installs",
            format!(
                "GRANT SELECT ON SEQUENCE public.chat_org_installs_id_seq TO {}",
                names.request
            ),
            format!(
                "REVOKE SELECT ON SEQUENCE public.chat_org_installs_id_seq FROM {}",
                names.request
            ),
        ),
        // FSA12: the chat history's sync state is class R with the
        // RESTRICTIVE owner policy (`ah_history_owner`) for the request role.
        // Unforced, without the owner policy, with it PERMISSIVE (OR-ed into
        // the floor, so every member of the organization reads every row),
        // scoped to PUBLIC, with a widened predicate, or with a TRUNCATE
        // grant, the relation refuses the boot.
        (
            "chat_sync_conversations",
            "ALTER TABLE public.chat_sync_conversations NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.chat_sync_conversations FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "chat_accounts",
            "DROP POLICY ah_history_owner ON public.chat_accounts".to_string(),
            format!(
                "CREATE POLICY ah_history_owner ON public.chat_accounts AS RESTRICTIVE FOR ALL \
                 TO {request} USING (owner_user_id = {sec}.current_user_id()) \
                 WITH CHECK (owner_user_id = {sec}.current_user_id())",
                request = names.request,
                sec = names.sec_schema
            ),
        ),
        (
            "chat_sync_listings",
            format!(
                "DROP POLICY ah_history_owner ON public.chat_sync_listings; \
                 CREATE POLICY ah_history_owner ON public.chat_sync_listings AS PERMISSIVE \
                 FOR ALL TO {request} USING (owner_user_id = {sec}.current_user_id()) \
                 WITH CHECK (owner_user_id = {sec}.current_user_id())",
                request = names.request,
                sec = names.sec_schema
            ),
            format!(
                "DROP POLICY ah_history_owner ON public.chat_sync_listings; \
                 CREATE POLICY ah_history_owner ON public.chat_sync_listings AS RESTRICTIVE \
                 FOR ALL TO {request} USING (owner_user_id = {sec}.current_user_id()) \
                 WITH CHECK (owner_user_id = {sec}.current_user_id())",
                request = names.request,
                sec = names.sec_schema
            ),
        ),
        (
            "chat_backfill_cursors",
            format!(
                "DROP POLICY ah_history_owner ON public.chat_backfill_cursors; \
                 CREATE POLICY ah_history_owner ON public.chat_backfill_cursors AS RESTRICTIVE \
                 FOR ALL TO PUBLIC USING (owner_user_id = {sec}.current_user_id()) \
                 WITH CHECK (owner_user_id = {sec}.current_user_id())",
                sec = names.sec_schema
            ),
            format!(
                "DROP POLICY ah_history_owner ON public.chat_backfill_cursors; \
                 CREATE POLICY ah_history_owner ON public.chat_backfill_cursors AS RESTRICTIVE \
                 FOR ALL TO {request} USING (owner_user_id = {sec}.current_user_id()) \
                 WITH CHECK (owner_user_id = {sec}.current_user_id())",
                request = names.request,
                sec = names.sec_schema
            ),
        ),
        (
            "chat_sync_account_throttle",
            format!(
                "ALTER POLICY ah_history_owner ON public.chat_sync_account_throttle \
                 USING (owner_user_id = '' OR owner_user_id = {sec}.current_user_id())",
                sec = names.sec_schema
            ),
            format!(
                "ALTER POLICY ah_history_owner ON public.chat_sync_account_throttle \
                 USING (owner_user_id = {sec}.current_user_id())",
                sec = names.sec_schema
            ),
        ),
        (
            "chat_session_aliases",
            format!(
                "GRANT TRUNCATE ON TABLE public.chat_session_aliases TO {}",
                names.request
            ),
            format!(
                "REVOKE TRUNCATE ON TABLE public.chat_session_aliases FROM {}",
                names.request
            ),
        ),
        // FSA12 after SDS3: the content store. `conversations` keeps the
        // owner policy that also admits the tenant's coding sessions (`''`);
        // unforced, widened to every row, or narrowed to the strict
        // predicate (which would hide every coding session), it refuses the
        // boot. `history_sync_cursors` keeps the strict predicate: given the
        // `''` arm, it refuses the boot.
        (
            "conversations",
            "ALTER TABLE public.conversations NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.conversations FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "conversations",
            "ALTER POLICY ah_history_owner ON public.conversations USING (true)".to_string(),
            format!(
                "ALTER POLICY ah_history_owner ON public.conversations \
                 USING (owner_user_id = '' OR owner_user_id = {sec}.current_user_id())",
                sec = names.sec_schema
            ),
        ),
        (
            "conversations",
            format!(
                "ALTER POLICY ah_history_owner ON public.conversations \
                 USING (owner_user_id = {sec}.current_user_id()) \
                 WITH CHECK (owner_user_id = {sec}.current_user_id())",
                sec = names.sec_schema
            ),
            format!(
                "ALTER POLICY ah_history_owner ON public.conversations \
                 USING (owner_user_id = '' OR owner_user_id = {sec}.current_user_id()) \
                 WITH CHECK (owner_user_id = '' OR owner_user_id = {sec}.current_user_id())",
                sec = names.sec_schema
            ),
        ),
        (
            "history_sync_cursors",
            format!(
                "ALTER POLICY ah_history_owner ON public.history_sync_cursors \
                 USING (owner_user_id = '' OR owner_user_id = {sec}.current_user_id())",
                sec = names.sec_schema
            ),
            format!(
                "ALTER POLICY ah_history_owner ON public.history_sync_cursors \
                 USING (owner_user_id = {sec}.current_user_id())",
                sec = names.sec_schema
            ),
        ),
        // The exact sequence set `login_requests` may hold must still refuse
        // on `events`, whose id sequence nobody may use.
        (
            "events",
            format!(
                "GRANT USAGE, SELECT ON SEQUENCE public.events_id_seq TO {}",
                names.request
            ),
            format!(
                "REVOKE USAGE, SELECT ON SEQUENCE public.events_id_seq FROM {}",
                names.request
            ),
        ),
    ];
    let mut refusals = Vec::new();
    for (table, drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift on {table}: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift on {table}: {error}"));
        admin.close().await;
        refusals.push((*table, drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (table, drift, error) in refusals {
        let error = error
            .unwrap_or_else(|| panic!("drift `{drift}` on `{table}` must refuse hosted startup"));
        assert!(
            error.contains(&format!("signed-request tenant relation `{table}`"))
                && error.contains("refusing production startup"),
            "refusal for `{drift}` must name the drifted relation `{table}`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) drafts/events/login_requests/org_executor_policies/\
         policy_decision_log catalog must boot"
    );
}

/// Seed each drift on a freshly prepared real-hosted catalog, one at a time,
/// boot the real hosted server against it, and revert the drift exactly;
/// then boot once more on the reverted catalog. Every drift must refuse the
/// boot naming `table`, and the reverted catalog must boot, so each refusal
/// is attributable to its drift.
///
/// `config` builds the real hosted boot configuration for the prepared
/// catalog ([`hosted_config`] over its request, worker and maintenance
/// logins), afresh for each boot.
async fn assert_hosted_boot_refuses_drifts(
    log: &mut FailureLog,
    db_url: &str,
    config: impl Fn() -> ServerConfig,
    table: &str,
    drifts: &[(String, String)],
) {
    let mut refusals = Vec::new();
    for (drift, revert) in drifts {
        let admin = admin_pool(db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed {table} drift `{drift}`: {error}"));
        let result = Server::new(config()).await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert {table} drift `{drift}`: {error}"));
        admin.close().await;
        refusals.push((drift.clone(), error));
    }
    let restored = Server::new(config()).await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    for (drift, error) in refusals {
        let error = error.unwrap_or_else(|| panic!("drift `{drift}` must refuse hosted startup"));
        assert!(
            error.contains(&format!("real-hosted `{table}` posture is unsafe"))
                && error.contains("refusing production startup"),
            "refusal for `{drift}` must name `{table}`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) {table} catalog must boot"
    );
}

/// `task_operations` (Graph-Workflows GW1, GW2) is converged by ah-migrate
/// alone: request SELECT/INSERT/UPDATE in signed org transactions (the
/// progress driver's writes included); for the product background login, the
/// orphan sweep's SELECT of operations past `pending` and the progress
/// driver's scan's SELECT of unsettled operations, each through a named
/// SELECT-only policy and a column-level SELECT of only the scan columns
/// (`HOSTED_BACKGROUND_OPERATION_COLUMNS`, never the document), and no write
/// authority at all. The boot posture check
/// is the only thing that notices drift. Independent drifts, one at a time,
/// each reverted exactly: RLS no longer FORCED; a request DELETE (nothing
/// hosted removes an operation); the request's UPDATE taken away (no operation
/// could be dispatched or settled); the sweep policy widened to every row; the
/// sweep policy turned into an ALL-command policy; the sweep policy dropped
/// (the sweep would see nothing and stop nothing); a table-level
/// background-login UPDATE; the progress policy widened to every row; the
/// progress policy dropped (the driver would list nothing); a cross-org UPDATE
/// policy for the background login reintroduced beside it (with no grant, it
/// is still a write path one GRANT away); a background-login column UPDATE of
/// the document; a table-wide background-login SELECT (the cross-org read
/// would reach every operation's document); a background-login SELECT of the
/// document column; a scan column the background login can no longer read
/// (the sweep would fail); and a platform-worker SELECT (the platform worker
/// has no consumer). Each must refuse the real hosted boot naming `task_operations`;
/// the reverted catalog must boot again.
#[tokio::test]
async fn hosted_server_refuses_drifted_task_operations() {
    let mut log = FailureLog::new("task-operations-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_task_ops_drift_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on; see `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    let sweep_policy = ah_local_db::HOSTED_SWEEP_POLICY;
    let sweep_predicate = ah_local_db::HOSTED_SWEEP_POLICY_PREDICATE;
    let restore_sweep_policy = format!(
        "CREATE POLICY {sweep_policy} ON public.task_operations \
           FOR SELECT TO {delivery_worker} USING ({sweep_predicate})"
    );
    let progress_policy = ah_local_db::HOSTED_PROGRESS_POLICY;
    let progress_predicate = ah_local_db::HOSTED_PROGRESS_POLICY_PREDICATE;
    let background_columns = ah_local_db::HOSTED_BACKGROUND_OPERATION_COLUMNS.join(", ");

    // (drift, exact revert)
    let drifts = [
        (
            "ALTER TABLE public.task_operations NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.task_operations FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            format!(
                "GRANT DELETE ON TABLE public.task_operations TO {}",
                names.request
            ),
            format!(
                "REVOKE DELETE ON TABLE public.task_operations FROM {}",
                names.request
            ),
        ),
        (
            format!(
                "REVOKE UPDATE ON TABLE public.task_operations FROM {}",
                names.request
            ),
            format!(
                "GRANT UPDATE ON TABLE public.task_operations TO {}",
                names.request
            ),
        ),
        (
            format!("ALTER POLICY {sweep_policy} ON public.task_operations USING (true)"),
            format!(
                "ALTER POLICY {sweep_policy} ON public.task_operations USING ({sweep_predicate})"
            ),
        ),
        (
            format!(
                "DROP POLICY {sweep_policy} ON public.task_operations; \
                 CREATE POLICY {sweep_policy} ON public.task_operations \
                   TO {delivery_worker} USING ({sweep_predicate})"
            ),
            format!("DROP POLICY {sweep_policy} ON public.task_operations; {restore_sweep_policy}"),
        ),
        (
            format!("DROP POLICY {sweep_policy} ON public.task_operations"),
            restore_sweep_policy.clone(),
        ),
        (
            format!("GRANT UPDATE ON TABLE public.task_operations TO {delivery_worker}"),
            format!("REVOKE UPDATE ON TABLE public.task_operations FROM {delivery_worker}"),
        ),
        (
            format!("ALTER POLICY {progress_policy} ON public.task_operations USING (true)"),
            format!(
                "ALTER POLICY {progress_policy} ON public.task_operations \
                   USING ({progress_predicate})"
            ),
        ),
        (
            format!("DROP POLICY {progress_policy} ON public.task_operations"),
            format!(
                "CREATE POLICY {progress_policy} ON public.task_operations \
                   FOR SELECT TO {delivery_worker} USING ({progress_predicate})"
            ),
        ),
        (
            format!(
                "CREATE POLICY ah_operation_progress_advance ON public.task_operations \
                   FOR UPDATE TO {delivery_worker} USING ({progress_predicate}) \
                   WITH CHECK (true)"
            ),
            "DROP POLICY ah_operation_progress_advance ON public.task_operations".to_string(),
        ),
        (
            format!("GRANT UPDATE (document) ON TABLE public.task_operations TO {delivery_worker}"),
            format!(
                "REVOKE UPDATE (document) ON TABLE public.task_operations FROM {delivery_worker}"
            ),
        ),
        (
            // Table-wide: REVOKE of the table privilege also drops the column
            // grants, so the revert restores them.
            format!("GRANT SELECT ON TABLE public.task_operations TO {delivery_worker}"),
            format!(
                "REVOKE SELECT ON TABLE public.task_operations FROM {delivery_worker}; \
                 GRANT SELECT ({background_columns}) ON TABLE public.task_operations \
                   TO {delivery_worker}"
            ),
        ),
        (
            format!("GRANT SELECT (document) ON TABLE public.task_operations TO {delivery_worker}"),
            format!(
                "REVOKE SELECT (document) ON TABLE public.task_operations FROM {delivery_worker}"
            ),
        ),
        (
            format!(
                "REVOKE SELECT (bound_session_id) ON TABLE public.task_operations \
                   FROM {delivery_worker}"
            ),
            format!(
                "GRANT SELECT (bound_session_id) ON TABLE public.task_operations \
                   TO {delivery_worker}"
            ),
        ),
        (
            format!(
                "GRANT SELECT ON TABLE public.task_operations TO {}",
                names.worker
            ),
            format!(
                "REVOKE SELECT ON TABLE public.task_operations FROM {}",
                names.worker
            ),
        ),
    ];
    assert_hosted_boot_refuses_drifts(
        &mut log,
        &db_url,
        || hosted_config(&serving_url, &worker_url, &maintenance_url, &names),
        "task_operations",
        &drifts,
    )
    .await;
    fixture.release().await;
}

/// `task_wait_events` (Graph-Workflows GW2) is converged by ah-migrate alone:
/// request SELECT/INSERT/UPDATE/DELETE in signed org transactions (the
/// retention purge needs DELETE; the progress driver consumes with request
/// authority signed for the wait's organization), and nothing for either
/// worker. Independent drifts, one at a time, each reverted exactly: RLS no
/// longer FORCED; the request's DELETE taken away; a request TRUNCATE; a
/// cross-org read for the background login reintroduced (a SELECT policy over
/// every event and its grant: every organization's payloads); a cross-org
/// consume policy reintroduced alone (a write path one GRANT away); a
/// background-login column UPDATE of the consumer (it could point an event at
/// another organization's operation); a background-login DELETE; and a
/// platform-worker SELECT. Each must refuse the real hosted boot naming
/// `task_wait_events`; the reverted catalog must boot again.
#[tokio::test]
async fn hosted_server_refuses_drifted_task_wait_events() {
    let mut log = FailureLog::new("task-wait-events-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_wait_events_drift_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on; see `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    let request = &names.request;
    let drifts = [
        (
            "ALTER TABLE public.task_wait_events NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.task_wait_events FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            format!("REVOKE DELETE ON TABLE public.task_wait_events FROM {request}"),
            format!("GRANT DELETE ON TABLE public.task_wait_events TO {request}"),
        ),
        (
            format!("GRANT TRUNCATE ON TABLE public.task_wait_events TO {request}"),
            format!("REVOKE TRUNCATE ON TABLE public.task_wait_events FROM {request}"),
        ),
        (
            format!(
                "CREATE POLICY ah_operation_progress_worker ON public.task_wait_events \
                   FOR SELECT TO {delivery_worker} USING (true); \
                 GRANT SELECT ON TABLE public.task_wait_events TO {delivery_worker}"
            ),
            format!(
                "DROP POLICY ah_operation_progress_worker ON public.task_wait_events; \
                 REVOKE SELECT ON TABLE public.task_wait_events FROM {delivery_worker}"
            ),
        ),
        (
            format!(
                "CREATE POLICY ah_operation_progress_consume ON public.task_wait_events \
                   FOR UPDATE TO {delivery_worker} USING (consumed_by_operation IS NULL) \
                   WITH CHECK (true)"
            ),
            "DROP POLICY ah_operation_progress_consume ON public.task_wait_events".to_string(),
        ),
        (
            format!(
                "GRANT UPDATE (consumed_by_operation) ON TABLE public.task_wait_events \
                   TO {delivery_worker}"
            ),
            format!(
                "REVOKE UPDATE (consumed_by_operation) ON TABLE public.task_wait_events \
                   FROM {delivery_worker}"
            ),
        ),
        (
            format!("GRANT DELETE ON TABLE public.task_wait_events TO {delivery_worker}"),
            format!("REVOKE DELETE ON TABLE public.task_wait_events FROM {delivery_worker}"),
        ),
        (
            format!(
                "GRANT SELECT ON TABLE public.task_wait_events TO {}",
                names.worker
            ),
            format!(
                "REVOKE SELECT ON TABLE public.task_wait_events FROM {}",
                names.worker
            ),
        ),
    ];
    assert_hosted_boot_refuses_drifts(
        &mut log,
        &db_url,
        || hosted_config(&serving_url, &worker_url, &maintenance_url, &names),
        "task_wait_events",
        &drifts,
    )
    .await;
    fixture.release().await;
}

/// `workflow_runs` (Graph-Workflows GW4) is converged by ah-migrate alone:
/// request SELECT/INSERT/UPDATE in signed org transactions (a run is inserted
/// exclusively and each controller step commits by compare-and-swap), and on
/// the product background login only the progress driver's run scan — one
/// SELECT-only policy over runs that are running or blocked and a
/// column-level SELECT of the scan columns. Independent drifts, one at a
/// time, each reverted exactly: RLS no longer FORCED; a request DELETE; the
/// scan widened to every run; the scan policy dropped; a background-login
/// write policy; a background-login column UPDATE; a table-wide background
/// SELECT (the definition, assets and document of every organization's
/// runs); a background column SELECT of the document; a scan column taken
/// away; and a platform-worker SELECT. Each must refuse the real hosted boot
/// naming `workflow_runs`; the reverted catalog must boot again.
#[tokio::test]
async fn hosted_server_refuses_drifted_workflow_runs() {
    let mut log = FailureLog::new("workflow-runs-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_workflow_runs_drift_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on; see `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    let request = &names.request;
    let policy = ah_local_db::HOSTED_RUN_PROGRESS_POLICY;
    let predicate = ah_local_db::HOSTED_RUN_PROGRESS_POLICY_PREDICATE;
    let columns = ah_local_db::HOSTED_BACKGROUND_RUN_COLUMNS.join(", ");
    let drifts = [
        (
            "ALTER TABLE public.workflow_runs NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.workflow_runs FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            format!("GRANT DELETE ON TABLE public.workflow_runs TO {request}"),
            format!("REVOKE DELETE ON TABLE public.workflow_runs FROM {request}"),
        ),
        (
            format!("ALTER POLICY {policy} ON public.workflow_runs USING (true)"),
            format!("ALTER POLICY {policy} ON public.workflow_runs USING ({predicate})"),
        ),
        (
            format!("DROP POLICY {policy} ON public.workflow_runs"),
            format!(
                "CREATE POLICY {policy} ON public.workflow_runs \
                   FOR SELECT TO {delivery_worker} USING ({predicate})"
            ),
        ),
        (
            format!(
                "CREATE POLICY ah_workflow_run_progress_advance ON public.workflow_runs \
                   FOR UPDATE TO {delivery_worker} USING ({predicate}) WITH CHECK (true)"
            ),
            "DROP POLICY ah_workflow_run_progress_advance ON public.workflow_runs".to_string(),
        ),
        (
            format!("GRANT UPDATE (status) ON TABLE public.workflow_runs TO {delivery_worker}"),
            format!("REVOKE UPDATE (status) ON TABLE public.workflow_runs FROM {delivery_worker}"),
        ),
        (
            // Table-wide: REVOKE of the table privilege also drops the column
            // grants, so the revert restores them.
            format!("GRANT SELECT ON TABLE public.workflow_runs TO {delivery_worker}"),
            format!(
                "REVOKE SELECT ON TABLE public.workflow_runs FROM {delivery_worker}; \
                 GRANT SELECT ({columns}) ON TABLE public.workflow_runs TO {delivery_worker}"
            ),
        ),
        (
            format!("GRANT SELECT (document) ON TABLE public.workflow_runs TO {delivery_worker}"),
            format!(
                "REVOKE SELECT (document) ON TABLE public.workflow_runs FROM {delivery_worker}"
            ),
        ),
        (
            format!("REVOKE SELECT (status) ON TABLE public.workflow_runs FROM {delivery_worker}"),
            format!("GRANT SELECT (status) ON TABLE public.workflow_runs TO {delivery_worker}"),
        ),
        (
            format!(
                "GRANT SELECT ON TABLE public.workflow_runs TO {}",
                names.worker
            ),
            format!(
                "REVOKE SELECT ON TABLE public.workflow_runs FROM {}",
                names.worker
            ),
        ),
    ];
    assert_hosted_boot_refuses_drifts(
        &mut log,
        &db_url,
        || hosted_config(&serving_url, &worker_url, &maintenance_url, &names),
        "workflow_runs",
        &drifts,
    )
    .await;
    fixture.release().await;
}

/// `workflow_node_instances` (GW4) is converged by ah-migrate alone: request
/// SELECT/INSERT/UPDATE in signed org transactions (instances are written
/// only with their run's committed step), and nothing for either worker.
/// Independent drifts, one at a time, each reverted exactly: RLS no longer
/// FORCED; a request DELETE; the request's UPDATE taken away (a step could
/// not advance an instance); a cross-org read for the background login (a
/// SELECT policy and its grant: every organization's inputs and results); a
/// background-login write policy alone; a background-login column UPDATE;
/// and a platform-worker SELECT. Each must refuse the real hosted boot naming
/// `workflow_node_instances`; the reverted catalog must boot again.
#[tokio::test]
async fn hosted_server_refuses_drifted_workflow_node_instances() {
    let mut log = FailureLog::new("workflow-node-instances-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_node_instances_drift_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    let request = &names.request;
    let table = "public.workflow_node_instances";
    let drifts = [
        (
            format!("ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY"),
            format!("ALTER TABLE {table} FORCE ROW LEVEL SECURITY"),
        ),
        (
            format!("GRANT DELETE ON TABLE {table} TO {request}"),
            format!("REVOKE DELETE ON TABLE {table} FROM {request}"),
        ),
        (
            format!("REVOKE UPDATE ON TABLE {table} FROM {request}"),
            format!("GRANT UPDATE ON TABLE {table} TO {request}"),
        ),
        (
            format!(
                "CREATE POLICY ah_workflow_run_progress_worker ON {table} \
                   FOR SELECT TO {delivery_worker} USING (true); \
                 GRANT SELECT ON TABLE {table} TO {delivery_worker}"
            ),
            format!(
                "DROP POLICY ah_workflow_run_progress_worker ON {table}; \
                 REVOKE SELECT ON TABLE {table} FROM {delivery_worker}"
            ),
        ),
        (
            format!(
                "CREATE POLICY ah_workflow_run_progress_advance ON {table} \
                   FOR UPDATE TO {delivery_worker} USING (true) WITH CHECK (true)"
            ),
            format!("DROP POLICY ah_workflow_run_progress_advance ON {table}"),
        ),
        (
            format!("GRANT UPDATE (status) ON TABLE {table} TO {delivery_worker}"),
            format!("REVOKE UPDATE (status) ON TABLE {table} FROM {delivery_worker}"),
        ),
        (
            format!("GRANT SELECT ON TABLE {table} TO {}", names.worker),
            format!("REVOKE SELECT ON TABLE {table} FROM {}", names.worker),
        ),
    ];
    assert_hosted_boot_refuses_drifts(
        &mut log,
        &db_url,
        || hosted_config(&serving_url, &worker_url, &maintenance_url, &names),
        "workflow_node_instances",
        &drifts,
    )
    .await;
    fixture.release().await;
}

/// `workspace_feed_events` (the workspace event log, EP17) is converged by
/// ah-migrate alone: request SELECT/INSERT in signed org transactions, and the
/// product background login's SELECT/INSERT through the named
/// `ah_session_delivery_worker` policy, because the session producer appends
/// from both logins and nothing rewrites the log. The boot posture check is
/// the only thing that notices drift. Independent drifts, one at a time, each
/// reverted exactly: RLS no longer FORCED; a request UPDATE (the log is
/// append-only); the request's INSERT taken away (a signed delivery could not
/// mirror its lifecycle event); the background login's policy narrowed to
/// reads; that policy dropped; a background-login DELETE; and a
/// platform-worker SELECT (the platform worker has no consumer). Each must
/// refuse the real hosted boot naming `workspace_feed_events`; the reverted
/// catalog must boot again, so the refusals are attributable to the drift.
#[tokio::test]
async fn hosted_server_refuses_drifted_workspace_feed_events() {
    let mut log = FailureLog::new("workspace-feed-events-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_feed_drift_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on; see `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    let restore_worker_policy = format!(
        "CREATE POLICY ah_session_delivery_worker ON public.workspace_feed_events \
           TO {delivery_worker} USING (true) WITH CHECK (true)"
    );

    // (drift, exact revert)
    let drifts = [
        (
            "ALTER TABLE public.workspace_feed_events NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.workspace_feed_events FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            format!(
                "GRANT UPDATE ON TABLE public.workspace_feed_events TO {}",
                names.request
            ),
            format!(
                "REVOKE UPDATE ON TABLE public.workspace_feed_events FROM {}",
                names.request
            ),
        ),
        (
            format!(
                "REVOKE INSERT ON TABLE public.workspace_feed_events FROM {}",
                names.request
            ),
            format!(
                "GRANT INSERT ON TABLE public.workspace_feed_events TO {}",
                names.request
            ),
        ),
        (
            format!(
                "DROP POLICY ah_session_delivery_worker ON public.workspace_feed_events; \
                 CREATE POLICY ah_session_delivery_worker ON public.workspace_feed_events \
                   FOR SELECT TO {delivery_worker} USING (true)"
            ),
            format!(
                "DROP POLICY ah_session_delivery_worker ON public.workspace_feed_events; \
                 {restore_worker_policy}"
            ),
        ),
        (
            "DROP POLICY ah_session_delivery_worker ON public.workspace_feed_events".to_string(),
            restore_worker_policy.clone(),
        ),
        (
            format!("GRANT DELETE ON TABLE public.workspace_feed_events TO {delivery_worker}"),
            format!("REVOKE DELETE ON TABLE public.workspace_feed_events FROM {delivery_worker}"),
        ),
        (
            format!(
                "GRANT SELECT ON TABLE public.workspace_feed_events TO {}",
                names.worker
            ),
            format!(
                "REVOKE SELECT ON TABLE public.workspace_feed_events FROM {}",
                names.worker
            ),
        ),
    ];
    let mut refusals = Vec::new();
    for (drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed workspace_feed_events drift `{drift}`: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert).execute(&admin).await.unwrap_or_else(|error| {
            panic!("revert workspace_feed_events drift `{drift}`: {error}")
        });
        admin.close().await;
        refusals.push((drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (drift, error) in refusals {
        let error = error.unwrap_or_else(|| panic!("drift `{drift}` must refuse hosted startup"));
        assert!(
            error.contains("real-hosted `workspace_feed_events` posture is unsafe")
                && error.contains("refusing production startup"),
            "refusal for `{drift}` must name `workspace_feed_events`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) workspace_feed_events catalog must boot"
    );
}

/// `fs_snapshots` (the REST timeline's snapshot metadata) and the image-GC
/// status tables `cloud_image_intents` and `image_gc_reconciliation_runs` are
/// forced-RLS by ah-migrate convergence only, so the product boot posture
/// check is the only thing that notices drift. Independent drifts, one at a
/// time, each reverted exactly: `fs_snapshots` RLS no longer FORCED, a request
/// UPDATE or DELETE on it (nothing hosted rewrites or removes a timeline
/// row), its request INSERT taken away (every timeline snapshot write would
/// fail), the request's USAGE on `fs_snapshots_id_seq` taken away, the
/// SELECT the platform's schema-wide pass would give back on that sequence,
/// and that USAGE held WITH GRANT OPTION; `cloud_image_intents` RLS no longer
/// FORCED and a request INSERT on it (only the local daemon writes intents);
/// `image_gc_reconciliation_runs` RLS disabled, a request INSERT on it, and a
/// platform-worker SELECT. Each must refuse the real hosted boot naming the
/// relation; the reverted catalog must boot again, so the refusals are
/// attributable to the drift.
#[tokio::test]
async fn hosted_server_refuses_drifted_snapshot_and_image_gc_relation() {
    let mut log = FailureLog::new("snapshot-and-image-gc-relation-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_snapshot_gc_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let request = &names.request;
    // (relation, drift, exact revert)
    let drifts = [
        (
            "fs_snapshots",
            "ALTER TABLE public.fs_snapshots NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.fs_snapshots FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "fs_snapshots",
            format!("GRANT UPDATE ON TABLE public.fs_snapshots TO {request}"),
            format!("REVOKE UPDATE ON TABLE public.fs_snapshots FROM {request}"),
        ),
        (
            "fs_snapshots",
            format!("REVOKE DELETE ON TABLE public.fs_snapshots FROM {request}"),
            format!("GRANT DELETE ON TABLE public.fs_snapshots TO {request}"),
        ),
        (
            "fs_snapshots",
            format!("REVOKE INSERT ON TABLE public.fs_snapshots FROM {request}"),
            format!("GRANT INSERT ON TABLE public.fs_snapshots TO {request}"),
        ),
        (
            "fs_snapshots",
            format!("REVOKE USAGE ON SEQUENCE public.fs_snapshots_id_seq FROM {request}"),
            format!("GRANT USAGE ON SEQUENCE public.fs_snapshots_id_seq TO {request}"),
        ),
        (
            "fs_snapshots",
            format!("GRANT SELECT ON SEQUENCE public.fs_snapshots_id_seq TO {request}"),
            format!("REVOKE SELECT ON SEQUENCE public.fs_snapshots_id_seq FROM {request}"),
        ),
        (
            "fs_snapshots",
            format!(
                "GRANT USAGE ON SEQUENCE public.fs_snapshots_id_seq TO {request} \
                 WITH GRANT OPTION"
            ),
            format!(
                "REVOKE GRANT OPTION FOR USAGE ON SEQUENCE public.fs_snapshots_id_seq \
                 FROM {request}"
            ),
        ),
        (
            "cloud_image_intents",
            "ALTER TABLE public.cloud_image_intents NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.cloud_image_intents FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "cloud_image_intents",
            format!("GRANT INSERT ON TABLE public.cloud_image_intents TO {request}"),
            format!("REVOKE INSERT ON TABLE public.cloud_image_intents FROM {request}"),
        ),
        (
            "image_gc_reconciliation_runs",
            "ALTER TABLE public.image_gc_reconciliation_runs DISABLE ROW LEVEL SECURITY"
                .to_string(),
            "ALTER TABLE public.image_gc_reconciliation_runs ENABLE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "image_gc_reconciliation_runs",
            format!("GRANT INSERT ON TABLE public.image_gc_reconciliation_runs TO {request}"),
            format!("REVOKE INSERT ON TABLE public.image_gc_reconciliation_runs FROM {request}"),
        ),
        (
            "image_gc_reconciliation_runs",
            format!(
                "GRANT SELECT ON TABLE public.image_gc_reconciliation_runs TO {}",
                names.worker
            ),
            format!(
                "REVOKE SELECT ON TABLE public.image_gc_reconciliation_runs FROM {}",
                names.worker
            ),
        ),
    ];
    let mut refusals = Vec::new();
    for (table, drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift on {table}: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift on {table}: {error}"));
        admin.close().await;
        refusals.push((*table, drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (table, drift, error) in refusals {
        let error = error
            .unwrap_or_else(|| panic!("drift `{drift}` on `{table}` must refuse hosted startup"));
        assert!(
            error.contains(&format!("signed-request tenant relation `{table}`"))
                && error.contains("refusing production startup"),
            "refusal for `{drift}` must name the drifted relation `{table}`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) fs_snapshots/cloud_image_intents/\
         image_gc_reconciliation_runs catalog must boot"
    );
}

/// `resource_intents` (the Task-Resource-Management ledger) is forced-RLS by
/// ah-migrate convergence only, keyed by its nullable `owner_org_id`, so the
/// product boot posture check is the only thing that notices drift.
/// Independent drifts, one at a time, each reverted exactly: RLS no longer
/// FORCED, RLS disabled, a request DELETE (nothing hosted deletes an intent),
/// the request UPDATE taken away (hosted termination would fail), a platform
/// worker SELECT, the tenant policy widened to NULL-owner rows, and an extra
/// worker policy over the NULL-owner rows (a reaper policy nothing hosted
/// uses). Each must refuse the real hosted boot naming the relation; the
/// reverted catalog must boot again, so the refusals are attributable to the
/// drift.
#[tokio::test]
async fn hosted_server_refuses_drifted_resource_intents_relation() {
    let mut log = FailureLog::new("resource-intents-relation-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_resource_intents_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let request = &names.request;
    let worker = &names.worker;
    let owner = &names.owner;
    let owner_ledger_policy =
        ah_local_db::hosted_org_resource_ledger_clear_policy_using(&names.sec_schema);
    let owner_predicate = format!("owner_org_id::text = {}.current_org_id()", names.sec_schema);
    let exact_policy = format!(
        "DROP POLICY ah_tenant_isolation ON public.resource_intents; \
         CREATE POLICY ah_tenant_isolation ON public.resource_intents \
           USING ({owner_predicate}) WITH CHECK ({owner_predicate})"
    );
    // (drift, exact revert)
    let drifts = [
        (
            "ALTER TABLE public.resource_intents NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.resource_intents FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "ALTER TABLE public.resource_intents DISABLE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.resource_intents ENABLE ROW LEVEL SECURITY".to_string(),
        ),
        (
            format!("GRANT DELETE ON TABLE public.resource_intents TO {request}"),
            format!("REVOKE DELETE ON TABLE public.resource_intents FROM {request}"),
        ),
        (
            format!("REVOKE UPDATE ON TABLE public.resource_intents FROM {request}"),
            format!("GRANT UPDATE ON TABLE public.resource_intents TO {request}"),
        ),
        (
            format!("GRANT SELECT ON TABLE public.resource_intents TO {worker}"),
            format!("REVOKE SELECT ON TABLE public.resource_intents FROM {worker}"),
        ),
        (
            format!(
                "DROP POLICY ah_tenant_isolation ON public.resource_intents; \
                 CREATE POLICY ah_tenant_isolation ON public.resource_intents \
                   USING (owner_org_id IS NULL OR {owner_predicate}) \
                   WITH CHECK ({owner_predicate})"
            ),
            exact_policy.clone(),
        ),
        (
            format!(
                "CREATE POLICY ah_null_owner_reaper ON public.resource_intents TO {worker} \
                   USING (owner_org_id IS NULL) WITH CHECK (owner_org_id IS NULL)"
            ),
            "DROP POLICY ah_null_owner_reaper ON public.resource_intents".to_string(),
        ),
        // The resource-ledger clearing function's owner policy: widened to
        // every intent, dropped, and the owner given a write grant.
        (
            "ALTER POLICY ah_owner_org_resource_ledger_clear ON public.resource_intents \
               USING (true)"
                .to_string(),
            format!(
                "ALTER POLICY ah_owner_org_resource_ledger_clear ON public.resource_intents \
                   USING ({owner_ledger_policy})"
            ),
        ),
        (
            "DROP POLICY ah_owner_org_resource_ledger_clear ON public.resource_intents".to_string(),
            format!(
                "CREATE POLICY ah_owner_org_resource_ledger_clear ON public.resource_intents \
                   FOR SELECT TO {owner} USING ({owner_ledger_policy})"
            ),
        ),
        (
            format!("GRANT UPDATE ON TABLE public.resource_intents TO {owner}"),
            format!("REVOKE UPDATE ON TABLE public.resource_intents FROM {owner}"),
        ),
    ];
    let mut refusals = Vec::new();
    for (drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift `{drift}`: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift `{drift}`: {error}"));
        admin.close().await;
        refusals.push((drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (drift, error) in refusals {
        let error = error.unwrap_or_else(|| {
            panic!("drift `{drift}` on resource_intents must refuse hosted startup")
        });
        assert!(
            error.contains("signed-request tenant relation `resource_intents`")
                && error.contains("refusing production startup"),
            "refusal for `{drift}` must name `resource_intents`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) resource_intents catalog must boot"
    );
}

/// `resource_branches` (the ledger's ownership roots) is forced-RLS by
/// ah-migrate convergence only, keyed by its nullable `owner_org_id`, with
/// request SELECT and INSERT and UPDATE of `last_seen` alone, so the product
/// boot posture check is the only thing that notices drift. Independent
/// drifts, one at a time, each reverted exactly: RLS no longer FORCED, RLS
/// disabled, a request DELETE (which would let a request cascade into
/// another org's intents), table-wide request UPDATE, the `last_seen` UPDATE
/// taken away, an extra request column UPDATE (rename), the `last_seen`
/// UPDATE made grantable, a platform worker SELECT, a worker column UPDATE,
/// the tenant policy widened to NULL-owner rows, and an extra worker policy.
/// Each must refuse the real hosted boot naming the relation; the reverted
/// catalog must boot again, so the refusals are attributable to the drift.
#[tokio::test]
async fn hosted_server_refuses_drifted_resource_branches_relation() {
    let mut log = FailureLog::new("resource-branches-relation-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_resource_branches_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let request = &names.request;
    let worker = &names.worker;
    let owner = &names.owner;
    let table = "public.resource_branches";
    let owner_predicate = format!("owner_org_id::text = {}.current_org_id()", names.sec_schema);
    let exact_policy = format!(
        "DROP POLICY ah_tenant_isolation ON {table}; \
         CREATE POLICY ah_tenant_isolation ON {table} \
           USING ({owner_predicate}) WITH CHECK ({owner_predicate})"
    );
    // (drift, exact revert)
    let drifts = [
        (
            format!("ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY"),
            format!("ALTER TABLE {table} FORCE ROW LEVEL SECURITY"),
        ),
        (
            format!("ALTER TABLE {table} DISABLE ROW LEVEL SECURITY"),
            format!("ALTER TABLE {table} ENABLE ROW LEVEL SECURITY"),
        ),
        (
            format!("GRANT DELETE ON TABLE {table} TO {request}"),
            format!("REVOKE DELETE ON TABLE {table} FROM {request}"),
        ),
        (
            format!("GRANT UPDATE ON TABLE {table} TO {request}"),
            // A table-level REVOKE also revokes the column privilege, so the
            // exact revert re-grants it.
            format!(
                "REVOKE UPDATE ON TABLE {table} FROM {request}; \
                 GRANT UPDATE (last_seen) ON TABLE {table} TO {request}"
            ),
        ),
        (
            format!("REVOKE UPDATE (last_seen) ON TABLE {table} FROM {request}"),
            format!("GRANT UPDATE (last_seen) ON TABLE {table} TO {request}"),
        ),
        (
            format!("GRANT UPDATE (id) ON TABLE {table} TO {request}"),
            format!("REVOKE UPDATE (id) ON TABLE {table} FROM {request}"),
        ),
        (
            format!("GRANT UPDATE (last_seen) ON TABLE {table} TO {request} WITH GRANT OPTION"),
            format!("REVOKE GRANT OPTION FOR UPDATE (last_seen) ON TABLE {table} FROM {request}"),
        ),
        (
            format!("GRANT SELECT ON TABLE {table} TO {worker}"),
            format!("REVOKE SELECT ON TABLE {table} FROM {worker}"),
        ),
        (
            format!("GRANT UPDATE (last_seen) ON TABLE {table} TO {worker}"),
            format!("REVOKE UPDATE (last_seen) ON TABLE {table} FROM {worker}"),
        ),
        (
            format!(
                "DROP POLICY ah_tenant_isolation ON {table}; \
                 CREATE POLICY ah_tenant_isolation ON {table} \
                   USING (owner_org_id IS NULL OR {owner_predicate}) \
                   WITH CHECK ({owner_predicate})"
            ),
            exact_policy.clone(),
        ),
        (
            format!(
                "CREATE POLICY ah_null_owner_reaper ON {table} TO {worker} \
                   USING (owner_org_id IS NULL) WITH CHECK (owner_org_id IS NULL)"
            ),
            format!("DROP POLICY ah_null_owner_reaper ON {table}"),
        ),
        // The resource-ledger clearing function's owner: its DELETE taken
        // away, a table-wide UPDATE, and an INSERT.
        (
            format!("REVOKE DELETE ON TABLE {table} FROM {owner}"),
            format!("GRANT DELETE ON TABLE {table} TO {owner}"),
        ),
        (
            format!("GRANT UPDATE ON TABLE {table} TO {owner}"),
            format!(
                "REVOKE UPDATE ON TABLE {table} FROM {owner}; \
                 GRANT UPDATE (last_seen) ON TABLE {table} TO {owner}"
            ),
        ),
        (
            format!("GRANT INSERT ON TABLE {table} TO {owner}"),
            format!("REVOKE INSERT ON TABLE {table} FROM {owner}"),
        ),
    ];
    let mut refusals = Vec::new();
    for (drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift `{drift}`: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift `{drift}`: {error}"));
        admin.close().await;
        refusals.push((drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (drift, error) in refusals {
        let error = error.unwrap_or_else(|| {
            panic!("drift `{drift}` on resource_branches must refuse hosted startup")
        });
        assert!(
            error.contains("signed-request tenant relation `resource_branches`")
                && error.contains("refusing production startup"),
            "refusal for `{drift}` must name `resource_branches`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) resource_branches catalog must boot"
    );
}

/// The resource-ledger clearing function `org_resource_ledger_clear` is the
/// one path that deletes a `resource_branches` row (organization deletion),
/// so its SECURITY DEFINER hardening is checked at boot like the resolvers'.
/// Independent drifts, one at a time, each reverted exactly: a body that no
/// longer counts NULL-owner intents on the org's branches as blocking (so the
/// cascade would remove them), SECURITY INVOKER, STABLE instead of VOLATILE,
/// the pinned `search_path` removed, EXECUTE for PUBLIC, EXECUTE for the
/// platform worker. Each must refuse the real hosted
/// boot naming the function; the reverted catalog must boot again.
#[tokio::test]
async fn hosted_server_refuses_drifted_org_resource_ledger_clear_function() {
    let mut log = FailureLog::new("org-resource-ledger-clear-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_ledger_clear_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let function = "public.org_resource_ledger_clear(boolean)";
    let worker = &names.worker;
    let definition = |body: &str| {
        format!(
            "CREATE OR REPLACE FUNCTION public.org_resource_ledger_clear(p_clear boolean) \
             RETURNS TABLE(blocking bigint, cleared bigint) LANGUAGE plpgsql VOLATILE \
             SECURITY DEFINER SET search_path = pg_catalog, public \
             AS $ledger${body}$ledger$"
        )
    };
    // ah-migrate writes the body with the quoted security schema; the boot
    // check compares the body exactly, so the revert must too.
    let quoted_security_schema = ah_platform_api::hosted_boot::quote_ident(&names.sec_schema)
        .expect("the fixture security schema is a safe identifier");
    let body = ah_local_db::hosted_org_resource_ledger_clear_body(&quoted_security_schema);
    let clears_foreign_intents = body.replace("OR intent.owner_org_id IS NULL", "OR false");
    assert_ne!(
        clears_foreign_intents, body,
        "the body drift must actually drop the NULL-owner predicate"
    );
    // (drift, exact revert)
    let drifts = [
        (definition(&clears_foreign_intents), definition(&body)),
        (
            format!("ALTER FUNCTION {function} SECURITY INVOKER"),
            format!("ALTER FUNCTION {function} SECURITY DEFINER"),
        ),
        (
            format!("ALTER FUNCTION {function} STABLE"),
            format!("ALTER FUNCTION {function} VOLATILE"),
        ),
        (
            format!("ALTER FUNCTION {function} RESET search_path"),
            format!("ALTER FUNCTION {function} SET search_path = pg_catalog, public"),
        ),
        (
            format!("GRANT EXECUTE ON FUNCTION {function} TO PUBLIC"),
            format!("REVOKE EXECUTE ON FUNCTION {function} FROM PUBLIC"),
        ),
        (
            format!("GRANT EXECUTE ON FUNCTION {function} TO {worker}"),
            format!("REVOKE EXECUTE ON FUNCTION {function} FROM {worker}"),
        ),
    ];
    let mut refusals = Vec::new();
    for (drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift `{drift}`: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift `{drift}`: {error}"));
        admin.close().await;
        refusals.push((drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (drift, error) in refusals {
        let error = error.unwrap_or_else(|| {
            panic!("drift `{drift}` on the resource-ledger clearing function must refuse startup")
        });
        assert!(
            error.contains("resource-ledger clearing function `org_resource_ledger_clear`")
                && error.contains("refusing production startup"),
            "refusal for `{drift}` must name the clearing function: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) catalog must boot"
    );
}

/// `workspaces` (the workspace catalog) is forced-RLS by ah-migrate
/// convergence only, keyed by `org_id`, with request SELECT, INSERT and DELETE
/// (catalog deletion), UPDATE of `team_id` and the enrollment columns alone,
/// and exactly USAGE on its id sequence, so the product boot posture check is
/// the only thing that notices drift. Independent drifts, one at a time, each
/// reverted exactly: RLS no longer FORCED, RLS disabled, the request INSERT
/// taken away, the request DELETE taken away, request TRUNCATE, table-wide
/// request UPDATE, the `team_id` UPDATE taken away, an
/// enrollment-column UPDATE taken away, an extra request column UPDATE (a
/// rename, an identity change), the `team_id` UPDATE made grantable, a
/// platform worker SELECT, the request's sequence USAGE taken away, request
/// SELECT on the id sequence, the tenant policy widened to org-level rows of
/// every org, an extra worker policy, and the workspace feed sweep's read
/// (EP17) widened to every row, dropped, given an INSERT or taken away. Each
/// must refuse the real hosted boot naming the relation; the reverted catalog
/// must boot again, so the refusals are attributable to the drift.
/// The request role's converged column UPDATE grant on `workspaces`
/// (`WORKSPACES_REQUEST_COLUMN_PRIVILEGES` in `crates/ah-migrate/src/lib.rs`).
const WORKSPACE_COLUMN_UPDATES: &str = "UPDATE (team_id, enrollment_state, source_kind, \
     source_repository, source_path, source_revision, source_materializer, enrolled_by, \
     enrolled_at, unenrolled_by, unenrolled_at)";

#[tokio::test]
async fn hosted_server_refuses_drifted_workspaces_relation() {
    let mut log = FailureLog::new("workspaces-relation-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_workspaces_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let request = &names.request;
    let worker = &names.worker;
    let table = "public.workspaces";
    let org_predicate = format!("org_id::text = {}.current_org_id()", names.sec_schema);
    let exact_policy = format!(
        "DROP POLICY ah_tenant_isolation ON {table}; \
         CREATE POLICY ah_tenant_isolation ON {table} \
           USING ({org_predicate}) WITH CHECK ({org_predicate})"
    );
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    let sweep_policy = ah_local_db::HOSTED_WORKSPACE_FEED_SWEEP_POLICY;
    let restore_sweep_policy = format!(
        "CREATE POLICY {sweep_policy} ON {table} FOR SELECT TO {delivery_worker} \
           USING ({})",
        ah_local_db::HOSTED_WORKSPACE_FEED_SWEEP_POLICY_USING
    );
    let exact_sweep_policy =
        format!("DROP POLICY {sweep_policy} ON {table}; {restore_sweep_policy}");
    // (drift, exact revert)
    let drifts = [
        (
            format!("ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY"),
            format!("ALTER TABLE {table} FORCE ROW LEVEL SECURITY"),
        ),
        (
            format!("ALTER TABLE {table} DISABLE ROW LEVEL SECURITY"),
            format!("ALTER TABLE {table} ENABLE ROW LEVEL SECURITY"),
        ),
        (
            format!("REVOKE INSERT ON TABLE {table} FROM {request}"),
            format!("GRANT INSERT ON TABLE {table} TO {request}"),
        ),
        (
            format!("REVOKE DELETE ON TABLE {table} FROM {request}"),
            format!("GRANT DELETE ON TABLE {table} TO {request}"),
        ),
        (
            format!("GRANT TRUNCATE ON TABLE {table} TO {request}"),
            format!("REVOKE TRUNCATE ON TABLE {table} FROM {request}"),
        ),
        (
            format!("GRANT UPDATE ON TABLE {table} TO {request}"),
            // A table-level REVOKE also revokes the column privilege, so the
            // exact revert re-grants it.
            format!(
                "REVOKE UPDATE ON TABLE {table} FROM {request}; \
                 GRANT {WORKSPACE_COLUMN_UPDATES} ON TABLE {table} TO {request}"
            ),
        ),
        (
            format!("REVOKE UPDATE (team_id) ON TABLE {table} FROM {request}"),
            format!("GRANT UPDATE (team_id) ON TABLE {table} TO {request}"),
        ),
        (
            format!("REVOKE UPDATE (source_revision) ON TABLE {table} FROM {request}"),
            format!("GRANT UPDATE (source_revision) ON TABLE {table} TO {request}"),
        ),
        (
            format!("GRANT UPDATE (name) ON TABLE {table} TO {request}"),
            format!("REVOKE UPDATE (name) ON TABLE {table} FROM {request}"),
        ),
        (
            format!("GRANT UPDATE (uid) ON TABLE {table} TO {request}"),
            format!("REVOKE UPDATE (uid) ON TABLE {table} FROM {request}"),
        ),
        (
            format!("GRANT UPDATE (team_id) ON TABLE {table} TO {request} WITH GRANT OPTION"),
            format!("REVOKE GRANT OPTION FOR UPDATE (team_id) ON TABLE {table} FROM {request}"),
        ),
        (
            format!("GRANT SELECT ON TABLE {table} TO {worker}"),
            format!("REVOKE SELECT ON TABLE {table} FROM {worker}"),
        ),
        (
            format!("REVOKE USAGE ON SEQUENCE public.workspaces_id_seq FROM {request}"),
            format!("GRANT USAGE ON SEQUENCE public.workspaces_id_seq TO {request}"),
        ),
        (
            format!("GRANT SELECT ON SEQUENCE public.workspaces_id_seq TO {request}"),
            format!("REVOKE SELECT ON SEQUENCE public.workspaces_id_seq FROM {request}"),
        ),
        (
            format!(
                "DROP POLICY ah_tenant_isolation ON {table}; \
                 CREATE POLICY ah_tenant_isolation ON {table} \
                   USING (team_id IS NULL OR {org_predicate}) \
                   WITH CHECK ({org_predicate})"
            ),
            exact_policy.clone(),
        ),
        (
            format!(
                "CREATE POLICY ah_workspace_sweeper ON {table} TO {worker} \
                   USING (true) WITH CHECK (true)"
            ),
            format!("DROP POLICY ah_workspace_sweeper ON {table}"),
        ),
        // The workspace feed sweep's read (EP17): widened to every row,
        // dropped, given a write, and taken away.
        (
            format!(
                "DROP POLICY {sweep_policy} ON {table}; \
                 CREATE POLICY {sweep_policy} ON {table} \
                   FOR SELECT TO {delivery_worker} USING (true)"
            ),
            exact_sweep_policy.clone(),
        ),
        (
            format!("DROP POLICY {sweep_policy} ON {table}"),
            restore_sweep_policy.clone(),
        ),
        (
            format!("GRANT INSERT ON TABLE {table} TO {delivery_worker}"),
            format!("REVOKE INSERT ON TABLE {table} FROM {delivery_worker}"),
        ),
        (
            format!("REVOKE SELECT ON TABLE {table} FROM {delivery_worker}"),
            format!("GRANT SELECT ON TABLE {table} TO {delivery_worker}"),
        ),
    ];
    let mut refusals = Vec::new();
    for (drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift `{drift}`: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift `{drift}`: {error}"));
        admin.close().await;
        refusals.push((drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (drift, error) in refusals {
        let error = error
            .unwrap_or_else(|| panic!("drift `{drift}` on workspaces must refuse hosted startup"));
        assert!(
            error.contains("signed-request tenant relation `workspaces`")
                && error.contains("refusing production startup"),
            "refusal for `{drift}` must name `workspaces`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) workspaces catalog must boot"
    );
}

/// The vault-sync relations (Batch 9) are forced-RLS by ah-migrate
/// convergence only, split by owner kind: the personal `user_vault_*`
/// relations under the forced user floor (`ah_user_isolation`), the
/// organization `vault_*` relations under the forced tenant floor plus the
/// request role's RESTRICTIVE owner policies, each with request SELECT and
/// INSERT plus its listed column UPDATE and nothing else. The product boot
/// posture check is the only thing that notices drift. Independent drifts,
/// one at a time, each reverted exactly: RLS no longer FORCED, RLS disabled,
/// a request DELETE, a request TRUNCATE, a request UPDATE of the owner
/// column, a column UPDATE made grantable, a PUBLIC SELECT, a platform worker
/// SELECT, the user policy widened to every row, the tenant policy widened,
/// an owner policy dropped, an owner policy made permissive, and an extra
/// worker policy. Each must refuse the real hosted boot naming the relation;
/// the reverted catalog must boot again, so the refusals are attributable to
/// the drift.
#[tokio::test]
async fn hosted_server_refuses_drifted_vault_relations() {
    let mut log = FailureLog::new("vault-relations-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_vault_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let request = &names.request;
    let worker = &names.worker;
    let sec = &names.sec_schema;
    let owner = format!("user_id = {sec}.current_user_id()");
    let tenant = format!("org_id::text = {sec}.current_org_id()");
    // (relation, drift, exact revert)
    let drifts = [
        (
            "user_vault_objects",
            "ALTER TABLE public.user_vault_objects NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.user_vault_objects FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "vault_devices",
            "ALTER TABLE public.vault_devices DISABLE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.vault_devices ENABLE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "user_vault_devices",
            format!("GRANT DELETE ON TABLE public.user_vault_devices TO {request}"),
            format!("REVOKE DELETE ON TABLE public.user_vault_devices FROM {request}"),
        ),
        (
            "vault_objects",
            format!("GRANT TRUNCATE ON TABLE public.vault_objects TO {request}"),
            format!("REVOKE TRUNCATE ON TABLE public.vault_objects FROM {request}"),
        ),
        (
            "user_vault_team_members",
            format!("GRANT UPDATE (user_id) ON TABLE public.user_vault_team_members TO {request}"),
            format!(
                "REVOKE UPDATE (user_id) ON TABLE public.user_vault_team_members FROM {request}"
            ),
        ),
        (
            "vault_team_members",
            format!(
                "GRANT UPDATE (is_refresher) ON TABLE public.vault_team_members TO {request} \
                 WITH GRANT OPTION"
            ),
            format!(
                "REVOKE GRANT OPTION FOR UPDATE (is_refresher) ON TABLE \
                 public.vault_team_members FROM {request}"
            ),
        ),
        (
            "user_vault_objects",
            "GRANT SELECT ON TABLE public.user_vault_objects TO PUBLIC".to_string(),
            "REVOKE SELECT ON TABLE public.user_vault_objects FROM PUBLIC".to_string(),
        ),
        (
            "vault_devices",
            format!("GRANT SELECT ON TABLE public.vault_devices TO {worker}"),
            format!("REVOKE SELECT ON TABLE public.vault_devices FROM {worker}"),
        ),
        (
            "user_vault_devices",
            format!(
                "DROP POLICY ah_user_isolation ON public.user_vault_devices; \
                 CREATE POLICY ah_user_isolation ON public.user_vault_devices \
                   USING ({owner} OR true) WITH CHECK ({owner})"
            ),
            format!(
                "DROP POLICY ah_user_isolation ON public.user_vault_devices; \
                 CREATE POLICY ah_user_isolation ON public.user_vault_devices \
                   USING ({owner}) WITH CHECK ({owner})"
            ),
        ),
        (
            "vault_objects",
            format!(
                "DROP POLICY ah_tenant_isolation ON public.vault_objects; \
                 CREATE POLICY ah_tenant_isolation ON public.vault_objects \
                   USING ({tenant} OR org_id IS NOT NULL) WITH CHECK ({tenant})"
            ),
            format!(
                "DROP POLICY ah_tenant_isolation ON public.vault_objects; \
                 CREATE POLICY ah_tenant_isolation ON public.vault_objects \
                   USING ({tenant}) WITH CHECK ({tenant})"
            ),
        ),
        (
            "vault_objects",
            "DROP POLICY ah_vault_owner ON public.vault_objects".to_string(),
            format!(
                "CREATE POLICY ah_vault_owner ON public.vault_objects AS RESTRICTIVE FOR ALL \
                   TO {request} USING ({owner}) WITH CHECK ({owner})"
            ),
        ),
        (
            "vault_team_members",
            format!(
                "DROP POLICY ah_vault_owner_update ON public.vault_team_members; \
                 CREATE POLICY ah_vault_owner_update ON public.vault_team_members \
                   AS PERMISSIVE FOR UPDATE TO {request} USING ({owner}) WITH CHECK ({owner})"
            ),
            format!(
                "DROP POLICY ah_vault_owner_update ON public.vault_team_members; \
                 CREATE POLICY ah_vault_owner_update ON public.vault_team_members \
                   AS RESTRICTIVE FOR UPDATE TO {request} USING ({owner}) WITH CHECK ({owner})"
            ),
        ),
        (
            "user_vault_team_members",
            format!(
                "CREATE POLICY ah_vault_sweeper ON public.user_vault_team_members TO {worker} \
                   USING (true) WITH CHECK (true)"
            ),
            "DROP POLICY ah_vault_sweeper ON public.user_vault_team_members".to_string(),
        ),
    ];
    let mut refusals = Vec::new();
    for (table, drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift `{drift}`: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift `{drift}`: {error}"));
        admin.close().await;
        refusals.push((*table, drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (table, drift, error) in refusals {
        let error = error
            .unwrap_or_else(|| panic!("drift `{drift}` on {table} must refuse hosted startup"));
        assert!(
            error.contains(&format!("vault relation `{table}`"))
                && error.contains("refusing production startup"),
            "refusal for `{drift}` must name `{table}`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) vault catalog must boot"
    );
}

/// Public-Telemetry-Badges M6 on the real-hosted plane: the write
/// `POST /api/v1/user/badge-observations` makes
/// (`BadgeLedgerStore::record_session_less_merges` on the badge service
/// pool, `AppState::badge_store_pool`) applies a session-less merge
/// observation to the caller's own row only, under forced row-level
/// security: alice's observation of a request alice and bob both have rows
/// of marks only alice's row merged and drops only alice's rollup; a request
/// alice has no row of inserts nothing; a repeat changes nothing. The
/// route's caller rule, limits and answers are those of
/// `tests/badge_observations_route.rs`, which runs the same handler over the
/// single-database plane.
#[tokio::test(flavor = "multi_thread")]
async fn hosted_badge_observations_change_only_the_callers_rows() {
    use ah_domain_types::telemetry_badge::{
        BadgePullRequestAction, BadgePullRequestObservation, BadgePullRequestStatus,
        BadgeSessionLessMerge,
    };
    use ah_local_db::{
        BadgeLedgerStore, BadgeObserver, BadgeUserRollupStore, MaterializedBadgeRollup,
    };

    let mut log = FailureLog::new("badge-observations-hosted");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_badgeobs_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, _worker_url, _maintenance_url) =
        prepare_hosted_database(&db_url, &names).await;
    let badge_role =
        ah_local_db::hosted_badge_service_role(&names.request).expect("derive badge role");
    let badge_pool = ah_local_db::connect_badge_service_pool(&serving_url, &badge_role, 2)
        .await
        .expect("badge service pool");
    let ledger = BadgeLedgerStore::new(&badge_pool);
    let rollups = BadgeUserRollupStore::new(&badge_pool);
    let org = uuid::Uuid::new_v4().to_string();
    let head = "1".repeat(40);
    for (user, number) in [("alice", 7), ("bob", 7), ("bob", 8)] {
        ledger
            .record_pull_request(
                &BadgeObserver {
                    user_id: user,
                    org_id: &org,
                },
                &BadgePullRequestObservation {
                    session_id: format!("s-{user}-{number}"),
                    repo_fingerprint: "a".repeat(64),
                    forge_kind: "github".to_string(),
                    pr_number: number,
                    head_sha: Some(head.clone()),
                    action: BadgePullRequestAction::Opened,
                    observed_at: 100,
                },
            )
            .await
            .expect("opened");
    }
    for user in ["alice", "bob"] {
        rollups
            .put(
                user,
                &MaterializedBadgeRollup {
                    bucket_start: 300,
                    config_revision: 0,
                    rollup: "{}".into(),
                },
            )
            .await
            .expect("materialize");
    }
    let merge = |number: u64| BadgeSessionLessMerge {
        repo_fingerprint: "a".repeat(64),
        forge_kind: "github".to_string(),
        pr_number: number,
        head_sha: head.clone(),
        observed_at: 500,
    };
    let changed = ledger.record_session_less_merges("alice", &[merge(7)]).await.expect("apply");
    let repeat = ledger.record_session_less_merges("alice", &[merge(7)]).await.expect("repeat");
    let not_hers = ledger.record_session_less_merges("alice", &[merge(8)]).await.expect("other");
    let alice = ledger.pull_requests("alice").await.expect("alice's rows");
    let bob = ledger.pull_requests("bob").await.expect("bob's rows");
    let alice_rollup = rollups.get("alice").await.expect("alice's rollup");
    let bob_rollup = rollups.get("bob").await.expect("bob's rollup");
    log.record(format!(
        "changed={changed} repeat={repeat} not_hers={not_hers} alice={alice:?} bob={bob:?}"
    ));
    badge_pool.close().await;
    fixture.release().await;

    assert_eq!((changed, repeat, not_hers), (1, 0, 0));
    assert_eq!(alice.len(), 1, "nothing inserted for alice");
    assert_eq!(alice[0].status, BadgePullRequestStatus::Merged);
    assert_eq!(alice[0].merged_at, Some(500));
    assert!(!alice[0].forge_verified);
    assert!(
        bob.iter().all(|row| row.status == BadgePullRequestStatus::Opened),
        "bob's rows are untouched: {bob:?}"
    );
    assert!(alice_rollup.is_none(), "a change drops the caller's rollup");
    assert!(bob_rollup.is_some(), "and no one else's");
}

/// The public telemetry badge relations (`specs/Hosted-Tenant-Isolation.md`
/// class B, `specs/Public-Telemetry-Badges.md` § "Badge Scope Across
/// Organizations") on the real `full-current` catalog:
///
/// * the request login, which every other request path runs on, holds
///   nothing on any of the five relations: each read is refused with
///   "permission denied", whatever it would have matched;
/// * the badge service path (`ah_local_db::connect_badge_service_pool`, the
///   request login assuming the badge role) records and reads one user's
///   ledger across two organizations, another user's apart, the settings,
///   the organization opt-out (which drops every materialized rollup) and
///   the materialized rollup;
/// * the real hosted boot accepts that posture, and refuses, naming the
///   relation or the role, each drift that would open the relations to
///   ordinary request statements or widen the service: a request SELECT, a
///   PUBLIC SELECT, the badge membership made inheritable, the service
///   policy widened to every role, RLS no longer forced, a worker grant;
///   and each privilege of the badge role outside the badge relations, which
///   every badge statement would carry across organizations: a SELECT on
///   `sessions`, a column SELECT on `tasks`, an INSERT on a table of another
///   schema, and a default privilege on tables created later.
///   The reverted catalog boots again.
#[tokio::test]
async fn hosted_badge_relations_are_reachable_only_through_the_badge_service_role() {
    use ah_domain_types::telemetry_badge::{BadgeCommitObservation, TelemetryBadgeConfig};
    use ah_local_db::{
        BadgeLedgerStore, BadgeObserver, BadgeOrgSettingsStore, BadgeUserRollupStore,
        CommitLedgerOutcome, MaterializedBadgeRollup, TelemetryBadgeConfigStore,
    };

    let mut log = FailureLog::new("badge-service-isolation");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_badge_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;
    let badge_role =
        ah_local_db::hosted_badge_service_role(&names.request).expect("derive badge role");

    // ── an ordinary request statement reaches nothing ──
    ensure_drivers();
    let request_pool = AnyPoolOptions::new()
        .max_connections(1)
        .connect(&serving_url)
        .await
        .expect("request login");
    let mut request_refusals = Vec::new();
    for relation in ah_local_db::HOSTED_BADGE_RELATIONS {
        let refused = sqlx::query(&format!("SELECT * FROM public.{} LIMIT 1", relation.table))
            .fetch_optional(&request_pool)
            .await
            .err()
            .map(|error| error.to_string());
        log.record(format!("request read of {}: {refused:?}", relation.table));
        request_refusals.push((relation.table, refused));
    }
    request_pool.close().await;

    // ── the badge service path: one user's ledger across organizations ──
    let badge_pool = ah_local_db::connect_badge_service_pool(&serving_url, &badge_role, 2)
        .await
        .expect("badge service pool");
    let current_role: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&badge_pool)
        .await
        .expect("current role");
    let ledger = BadgeLedgerStore::new(&badge_pool);
    let (org_a, org_b) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let commit = |id: char, at: u64| BadgeCommitObservation {
        session_id: format!("s-{id}"),
        repo_fingerprint: "a".repeat(64),
        project_fingerprint: "f".repeat(64),
        commit_sha: std::iter::repeat_n(id, 40).collect(),
        patch_id_sha256: Some(std::iter::repeat_n(id, 64).collect()),
        message_digest_sha256: Some(std::iter::repeat_n(id, 64).collect()),
        lines_added: 3,
        lines_removed: 1,
        doc_lines_delta: 0,
        observed_at: at,
    };
    let mut outcomes = Vec::new();
    for (user, org, id) in [
        ("alice", &org_a, '1'),
        ("alice", &org_b, '2'),
        ("bob", &org_a, '3'),
    ] {
        let observer = BadgeObserver {
            user_id: user,
            org_id: org,
        };
        outcomes.push(ledger.record_commit(&observer, &commit(id, 100)).await.expect("record"));
    }
    let alices = ledger.commits("alice").await.expect("alice's ledger");
    let bobs = ledger.commits("bob").await.expect("bob's ledger");
    log.record(format!("alice={alices:?} bob={bobs:?}"));
    let configs = TelemetryBadgeConfigStore::new(&badge_pool);
    let revision = configs
        .save(
            "alice",
            &TelemetryBadgeConfig {
                enabled: true,
                handle: Some("alice-badge".into()),
                hidden_org_ids: vec![org_b.clone()],
                ..TelemetryBadgeConfig::default()
            },
        )
        .await
        .expect("save settings");
    let handle_owner = configs.user_for_handle("alice-badge").await.expect("handle");
    let rollups = BadgeUserRollupStore::new(&badge_pool);
    rollups
        .put(
            "alice",
            &MaterializedBadgeRollup {
                bucket_start: 300,
                config_revision: revision,
                rollup: "{}".into(),
            },
        )
        .await
        .expect("materialize");
    let orgs = BadgeOrgSettingsStore::new(&badge_pool);
    orgs.save(&org_a, true).await.expect("opt out");
    let opted_out = orgs.opted_out_org_ids().await.expect("opted out");
    let after_opt_out = rollups.get("alice").await.expect("rollup");
    badge_pool.close().await;

    // ── the real hosted boot: accepts the posture, refuses each drift ──
    let request = &names.request;
    let worker = &names.worker;
    let config = || hosted_config(&serving_url, &worker_url, &maintenance_url, &names);
    let clean = Server::new(config()).await;
    let clean_error = clean.as_ref().err().map(ToString::to_string);
    drop(clean);
    log.record(format!("clean boot: {clean_error:?}"));
    // (what the refusal names, drift, exact revert)
    let drifts = [
        (
            "badge relation `badge_attributed_commits`".to_string(),
            format!("GRANT SELECT ON TABLE public.badge_attributed_commits TO {request}"),
            format!("REVOKE SELECT ON TABLE public.badge_attributed_commits FROM {request}"),
        ),
        (
            "badge relation `user_telemetry_badge_configs`".to_string(),
            "GRANT SELECT ON TABLE public.user_telemetry_badge_configs TO PUBLIC".to_string(),
            "REVOKE SELECT ON TABLE public.user_telemetry_badge_configs FROM PUBLIC".to_string(),
        ),
        (
            format!("badge service role `{badge_role}`"),
            format!("GRANT {badge_role} TO {request} WITH INHERIT TRUE"),
            format!("GRANT {badge_role} TO {request} WITH INHERIT FALSE"),
        ),
        (
            "badge relation `badge_user_rollups`".to_string(),
            "DROP POLICY ah_badge_service ON public.badge_user_rollups; \
             CREATE POLICY ah_badge_service ON public.badge_user_rollups \
               USING (true) WITH CHECK (true)"
                .to_string(),
            format!(
                "DROP POLICY ah_badge_service ON public.badge_user_rollups; \
                 CREATE POLICY ah_badge_service ON public.badge_user_rollups TO {badge_role} \
                   USING (true) WITH CHECK (true)"
            ),
        ),
        (
            "badge relation `org_telemetry_badge_settings`".to_string(),
            "ALTER TABLE public.org_telemetry_badge_settings NO FORCE ROW LEVEL SECURITY"
                .to_string(),
            "ALTER TABLE public.org_telemetry_badge_settings FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "badge relation `badge_attributed_prs`".to_string(),
            format!("GRANT SELECT ON TABLE public.badge_attributed_prs TO {worker}"),
            format!("REVOKE SELECT ON TABLE public.badge_attributed_prs FROM {worker}"),
        ),
        // The badge role holds nothing outside the badge relations.
        (
            format!("badge service role `{badge_role}`"),
            format!("GRANT SELECT ON TABLE public.sessions TO {badge_role}"),
            format!("REVOKE SELECT ON TABLE public.sessions FROM {badge_role}"),
        ),
        (
            format!("badge service role `{badge_role}`"),
            format!("GRANT SELECT (id) ON TABLE public.tasks TO {badge_role}"),
            format!("REVOKE SELECT (id) ON TABLE public.tasks FROM {badge_role}"),
        ),
        (
            format!("badge service role `{badge_role}`"),
            format!(
                "CREATE SCHEMA badge_elsewhere; \
                 CREATE TABLE badge_elsewhere.badge_attributed_commits (id bigint); \
                 GRANT USAGE ON SCHEMA badge_elsewhere TO {badge_role}; \
                 GRANT INSERT ON TABLE badge_elsewhere.badge_attributed_commits TO {badge_role}"
            ),
            "DROP SCHEMA badge_elsewhere CASCADE".to_string(),
        ),
        (
            format!("badge service role `{badge_role}`"),
            format!(
                "ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO {badge_role}"
            ),
            format!(
                "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE SELECT ON TABLES FROM {badge_role}"
            ),
        ),
    ];
    let mut refusals = Vec::new();
    for (named, drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift `{drift}`: {error}"));
        let result = Server::new(config()).await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift `{drift}`: {error}"));
        admin.close().await;
        refusals.push((named.clone(), drift.clone(), error));
    }
    let restored = Server::new(config()).await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored boot: {restored_error:?}"));
    // The release drops the badge role with the fixture's other
    // cluster-global roles (`test_support::hosted_fixture_role_names`).
    fixture.release().await;

    for (table, refused) in &request_refusals {
        let refused = refused
            .as_deref()
            .unwrap_or_else(|| panic!("the request login must not read {table}"));
        assert!(refused.contains("permission denied"), "{table}: {refused}");
    }
    assert_eq!(
        current_role, badge_role,
        "the service pool runs as the badge role"
    );
    assert_eq!(
        outcomes,
        vec![CommitLedgerOutcome::Counted; 3],
        "the badge path writes the ledger"
    );
    let org_of = |rows: &[ah_domain_types::telemetry_badge::BadgeLedgerCommit]| {
        rows.iter().map(|row| row.org_id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(alices.len(), 2, "alice's ledger spans both organizations");
    let mut alice_orgs = org_of(&alices);
    alice_orgs.sort();
    let mut expected = vec![Some(org_a.clone()), Some(org_b.clone())];
    expected.sort();
    assert_eq!(alice_orgs, expected);
    assert_eq!(org_of(&bobs), vec![Some(org_a.clone())], "bob's is apart");
    assert_eq!(handle_owner.as_deref(), Some("alice"));
    assert!(opted_out.contains(&org_a));
    assert_eq!(
        after_opt_out, None,
        "the opt-out dropped the materialized rollup"
    );
    assert_eq!(clean_error, None, "the converged badge posture must boot");
    for (named, drift, error) in refusals {
        let error = error.unwrap_or_else(|| panic!("drift `{drift}` must refuse hosted startup"));
        assert!(
            error.contains(&named) && error.contains("refusing production startup"),
            "refusal for `{drift}` must name {named}: {error}"
        );
    }
    assert_eq!(restored_error, None, "the reverted catalog must boot");
}

/// Public-Telemetry-Badges M3 on the real hosted catalog: the forge merge
/// confirmation (`BadgeLedgerStore::confirm_forge_merge`, what the verified
/// GitHub and GitLab webhooks run) works only through the badge service role.
///
/// * the request login is refused ("permission denied");
/// * the badge service pool confirms the matching request rows of two users
///   whose rows are counted under two organizations (the forge statement is
///   about the request, across tenants: class B), drops their materialized
///   rollups, ignores a request of another number or head without inserting
///   anything, and changes nothing on a repeat;
/// * the real hosted boot opens that pool for the server's badge stores
///   (`Server::badge_store_pool` runs as the badge role), and the
///   confirmation runs on it.
#[tokio::test]
async fn hosted_forge_merge_confirmation_runs_through_the_badge_service_role() {
    use ah_domain_types::telemetry_badge::{
        BadgeForgeMerge, BadgePullRequestAction, BadgePullRequestObservation,
    };
    use ah_local_db::{
        BadgeLedgerStore, BadgeObserver, BadgeUserRollupStore, MaterializedBadgeRollup,
    };

    let mut log = FailureLog::new("badge-forge-merge-confirmation");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_badge_forge_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;
    let badge_role =
        ah_local_db::hosted_badge_service_role(&names.request).expect("derive badge role");
    let repo = "a".repeat(64);
    let head = "1".repeat(40);
    let merge = |number: u64, head: &str| BadgeForgeMerge {
        repo_fingerprint: repo.clone(),
        forge_kind: "github".into(),
        pr_number: number,
        head_sha: head.to_string(),
        merged_at: 2_000,
    };

    // ── the request login: refused ──
    ensure_drivers();
    let request_pool = AnyPoolOptions::new()
        .max_connections(1)
        .connect(&serving_url)
        .await
        .expect("request login");
    let request_refusal = BadgeLedgerStore::new(&request_pool)
        .confirm_forge_merge(&merge(7, &head))
        .await
        .err()
        .map(|error| error.to_string());
    log.record(format!("request confirmation: {request_refusal:?}"));
    request_pool.close().await;

    // ── the badge service pool: two users, two organizations ──
    let badge_pool = ah_local_db::connect_badge_service_pool(&serving_url, &badge_role, 2)
        .await
        .expect("badge service pool");
    let ledger = BadgeLedgerStore::new(&badge_pool);
    let (org_a, org_b) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    for (user, org) in [("alice", &org_a), ("bob", &org_b)] {
        ledger
            .record_pull_request(
                &BadgeObserver {
                    user_id: user,
                    org_id: org,
                },
                &BadgePullRequestObservation {
                    session_id: format!("s-{user}"),
                    repo_fingerprint: repo.clone(),
                    forge_kind: "github".into(),
                    pr_number: 7,
                    head_sha: Some(head.clone()),
                    action: BadgePullRequestAction::Opened,
                    observed_at: 1_000,
                },
            )
            .await
            .expect("record request");
    }
    let rollups = BadgeUserRollupStore::new(&badge_pool);
    rollups
        .put(
            "alice",
            &MaterializedBadgeRollup {
                bucket_start: 900,
                config_revision: 0,
                rollup: "{}".into(),
            },
        )
        .await
        .expect("materialize");
    let unmatched = [
        ledger.confirm_forge_merge(&merge(8, &head)).await.expect("other number"),
        ledger
            .confirm_forge_merge(&merge(7, &"2".repeat(40)))
            .await
            .expect("other head"),
    ];
    let rollup_kept = rollups.get("alice").await.expect("rollup").is_some();
    let confirmed = ledger.confirm_forge_merge(&merge(7, &head)).await.expect("confirm");
    let repeat = ledger.confirm_forge_merge(&merge(7, &head)).await.expect("repeat");
    let rollup_after = rollups.get("alice").await.expect("rollup");
    let alices = ledger.pull_requests("alice").await.expect("alice's requests");
    let bobs = ledger.pull_requests("bob").await.expect("bob's requests");
    let row_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.badge_attributed_prs")
        .fetch_one(&badge_pool)
        .await
        .expect("count requests");
    log.record(format!(
        "unmatched={unmatched:?} confirmed={confirmed:?} repeat={repeat:?} alice={alices:?} \
         bob={bobs:?} rows={row_count}"
    ));
    badge_pool.close().await;

    // ── the real hosted boot opens the badge service pool ──
    let config = hosted_config(&serving_url, &worker_url, &maintenance_url, &names);
    let server = Server::new(config).await.expect("hosted boot");
    let server_pool = server.badge_store_pool();
    let server_role: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&server_pool)
        .await
        .expect("server badge pool role");
    let server_repeat = BadgeLedgerStore::new(&server_pool)
        .confirm_forge_merge(&merge(7, &head))
        .await
        .expect("confirm on the server's pool");
    log.record(format!(
        "server pool role={server_role} repeat={server_repeat:?}"
    ));
    drop(server_pool);
    drop(server);
    fixture.release().await;

    let refused = request_refusal.expect("the request login must not confirm a merge");
    assert!(refused.contains("permission denied"), "{refused}");
    assert_eq!(
        unmatched,
        [Vec::<String>::new(), Vec::new()],
        "no match, no write"
    );
    assert!(rollup_kept, "an unmatched merge invalidates nothing");
    assert_eq!(confirmed, vec!["alice".to_string(), "bob".to_string()]);
    assert!(repeat.is_empty(), "a repeat changes nothing");
    assert_eq!(rollup_after, None, "the confirmation drops alice's rollup");
    for rows in [&alices, &bobs] {
        assert_eq!(rows.len(), 1);
        assert!(rows[0].forge_verified);
        assert_eq!(
            rows[0].status,
            ah_domain_types::telemetry_badge::BadgePullRequestStatus::Merged
        );
        assert_eq!(rows[0].merged_at, Some(2_000));
    }
    assert_eq!(row_count, 2, "nothing inserted");
    assert_eq!(
        server_role, badge_role,
        "the server's badge stores run as the badge role"
    );
    assert!(server_repeat.is_empty());
}

/// The ledger write at recording ingest on the real-hosted plane
/// (`specs/Public-Telemetry-Badges.md` §2 "Ledger timing"): the session's
/// owner is read in its organization's signed request transaction, the
/// ledger is written on the badge service pool, and the merge that follows
/// the frames is confirmed with no rollup computed. Re-ingesting writes no
/// second row; a session of a task without a creator (a multi-tenant
/// deployment has no local owner) and a session read from another
/// organization's context (RLS hides it) record nothing.
#[tokio::test]
async fn hosted_recording_ingest_writes_the_badge_ledger_on_the_badge_service_pool() {
    use ah_badge_attribution::{
        CommitStats, PullRequestAttribution, RepoFingerprints, commit_events, pull_request_event,
    };
    use ah_domain_types::telemetry_badge::BadgeForgeMerge;
    use ah_local_db::{BadgeLedgerStore, BadgeUserRollupStore, MaterializedBadgeRollup};
    use ah_rest_api_contract::{BadgeForgeKind, BadgePullRequestState};
    use ah_rest_server::telemetry_badges::BadgeIngestOutcome;

    let mut log = FailureLog::new("badge-ingest-ledger");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_badge_ingest_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    // Two organizations: alice's task and session in A, a task without a
    // creator and its session in B.
    let admin = admin_pool(&db_url).await;
    let (org_a, org_b) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let (session_a, session_b) = (format!("badge-a-{}", uniq()), format!("badge-b-{}", uniq()));
    for (org, session, creator) in [
        (&org_a, &session_a, Some("alice")),
        (&org_b, &session_b, None),
    ] {
        let task = format!("task-{session}");
        sqlx::query(
            "INSERT INTO public.orgs (id, name, slug, status) \
             VALUES (CAST($1 AS UUID), $2, $2, 'active')",
        )
        .bind(org)
        .bind(format!("badge-ingest-{session}"))
        .execute(&admin)
        .await
        .expect("seed org");
        sqlx::query(
            "INSERT INTO public.tasks (id, org_id, prompt, status, created_by_user_id) \
             VALUES ($1, CAST($2 AS UUID), 'badge ingest', 'running', $3)",
        )
        .bind(&task)
        .bind(org)
        .bind(creator)
        .execute(&admin)
        .await
        .expect("seed task");
        sqlx::query(
            "INSERT INTO public.sessions (id, org_id, task_id, status, started_at) \
             VALUES ($1, CAST($2 AS UUID), $3, 'completed', NOW())",
        )
        .bind(session)
        .bind(org)
        .bind(&task)
        .execute(&admin)
        .await
        .expect("seed session");
    }
    // Production keeps the product and platform catalogs in one schema
    // (`public`), where the platform migration grants the request login the
    // product relations and puts `sessions` and `tasks` under the tenant
    // floor (`ah-platform-api` `schema/rls.sql`: the schema-wide grant and
    // `ah_tenant_isolation`). This fixture keeps the platform catalog in its
    // own schema (`prepare_hosted_database`), so that posture is not applied
    // to `public.sessions` / `public.tasks`; reproduce exactly the part the
    // ingest's owner lookup relies on, with the platform's own policy text.
    for table in ["sessions", "tasks"] {
        sqlx::raw_sql(&format!(
            "GRANT SELECT ON TABLE public.{table} TO {request}; \
             ALTER TABLE public.{table} ENABLE ROW LEVEL SECURITY; \
             ALTER TABLE public.{table} FORCE ROW LEVEL SECURITY; \
             DROP POLICY IF EXISTS ah_tenant_isolation ON public.{table}; \
             CREATE POLICY ah_tenant_isolation ON public.{table} \
               USING (org_id::text = {sec}.current_org_id()) \
               WITH CHECK (org_id::text = {sec}.current_org_id());",
            request = names.request,
            sec = names.sec_schema,
        ))
        .execute(&admin)
        .await
        .unwrap_or_else(|error| panic!("production request posture on {table}: {error}"));
    }
    admin.close().await;

    let fingerprints = RepoFingerprints {
        repo: "a".repeat(64),
        project: "b".repeat(64),
    };
    let head = "1".repeat(40);
    let events_of = |session: &str| {
        let mut events = commit_events(
            session,
            &fingerprints,
            &CommitStats {
                sha: head.clone(),
                parents: vec!["0".repeat(40)],
                authored_at: "2026-11-01T08:00:00Z".to_string(),
                committed_at: 0,
                lines_added: 3,
                lines_removed: 1,
                doc_lines_delta: 0,
                patch_id_sha256: Some("d".repeat(64)),
                message_digest_sha256: None,
            },
            1_000,
        );
        events.push(pull_request_event(
            session,
            &PullRequestAttribution {
                repo_fingerprint: fingerprints.repo.clone(),
                forge_kind: BadgeForgeKind::Github,
                number: 7,
                head_sha: head.clone(),
                state: BadgePullRequestState::Opened,
            },
            1_000,
        ));
        events
    };

    let server = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await
    .expect("hosted boot");
    let badge_pool = server.badge_store_pool();
    let rollups = BadgeUserRollupStore::new(&badge_pool);
    rollups
        .put(
            "alice",
            &MaterializedBadgeRollup {
                bucket_start: 900,
                config_revision: 0,
                rollup: "{}".into(),
            },
        )
        .await
        .expect("materialize");

    let first = server
        .record_session_badge_attribution(&org_a, &session_a, &events_of(&session_a))
        .await;
    log.record(format!("first ingest: {first:?}"));
    let first = first.expect("ingest on the hosted plane");
    let rollup_after = rollups.get("alice").await.expect("rollup");
    let ledger = BadgeLedgerStore::new(&badge_pool);
    let commits = ledger.commits("alice").await.expect("commits");
    let requests = ledger.pull_requests("alice").await.expect("requests");
    let again = server
        .record_session_badge_attribution(&org_a, &session_a, &events_of(&session_a))
        .await
        .expect("re-ingest");
    let commits_again = ledger.commits("alice").await.expect("commits");
    let requests_again = ledger.pull_requests("alice").await.expect("requests");
    // Session A's frames presented in organization B's context: RLS hides
    // the session, so it has no owner there.
    let cross_tenant = server
        .record_session_badge_attribution(&org_b, &session_a, &events_of(&session_a))
        .await
        .expect("cross-tenant ingest");
    let unattributed = server
        .record_session_badge_attribution(&org_b, &session_b, &events_of(&session_b))
        .await
        .expect("unattributed ingest");
    let nothing = server
        .record_session_badge_attribution(&org_a, &session_a, &[])
        .await
        .expect("no events");
    let confirmed = ledger
        .confirm_forge_merge(&BadgeForgeMerge {
            repo_fingerprint: fingerprints.repo.clone(),
            forge_kind: "github".into(),
            pr_number: 7,
            head_sha: head.clone(),
            merged_at: 2_000,
        })
        .await
        .expect("confirm");
    let rows: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM public.badge_attributed_commits), \
                (SELECT COUNT(*) FROM public.badge_attributed_prs)",
    )
    .fetch_one(&badge_pool)
    .await
    .expect("count rows");
    log.record(format!(
        "again={again:?} cross={cross_tenant:?} unattributed={unattributed:?} \
         nothing={nothing:?} confirmed={confirmed:?} rows={rows:?} commits={commits:?} \
         requests={requests:?}"
    ));
    drop(badge_pool);
    drop(server);
    fixture.release().await;

    let recorded = BadgeIngestOutcome::Recorded {
        commits: 1,
        pull_requests: 1,
    };
    assert_eq!(first, recorded);
    assert_eq!(rollup_after, None, "the ingest drops alice's rollup");
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].org_id.as_deref(), Some(org_a.as_str()));
    assert_eq!(requests.len(), 1);
    assert_eq!(again, recorded);
    assert_eq!(
        (commits_again, requests_again),
        (commits, requests),
        "a re-ingest changes no row"
    );
    assert_eq!(cross_tenant, BadgeIngestOutcome::NoOwner);
    assert_eq!(unattributed, BadgeIngestOutcome::NoOwner);
    assert_eq!(nothing, BadgeIngestOutcome::NothingToRecord);
    assert_eq!(
        confirmed,
        vec!["alice".to_string()],
        "the merge after the frames confirms the ingested row"
    );
    assert_eq!(rows, (1, 1), "one row each, alice's");
}

/// `executor_features` (the executor capability inventory) is forced-RLS by
/// ah-migrate convergence only, keyed by `org_id` (the org of each executor's
/// issued SVID), with request SELECT alone, and a cross-org write policy plus
/// SELECT/INSERT/DELETE for the delivery worker role, the interim holder of
/// the executor gateway's inventory writes. The product boot posture check is the only thing that notices
/// drift. Independent drifts, one at a time, each reverted exactly: RLS no
/// longer FORCED, RLS disabled, a request INSERT, a request DELETE, a request
/// SELECT made grantable, a request column UPDATE, PUBLIC SELECT, a platform
/// worker SELECT, a gateway UPDATE, the gateway's DELETE taken away, the
/// gateway policy dropped, the gateway policy widened to every role, the
/// tenant policy widened to every row, and an extra worker policy. Each must
/// refuse the real hosted boot naming the relation; the reverted catalog must
/// boot again, so the refusals are attributable to the drift.
#[tokio::test]
async fn hosted_server_refuses_drifted_executor_features_relation() {
    let mut log = FailureLog::new("executor-features-relation-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_executor_features_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let request = &names.request;
    let worker = &names.worker;
    let gateway = quote_ident(
        &ah_local_db::hosted_executor_gateway_role(&names.worker)
            .expect("derive the hosted executor gateway role"),
    )
    .expect("quote the hosted executor gateway role");
    let delivery = quote_ident(
        &ah_local_db::hosted_session_delivery_worker_role(&names.worker)
            .expect("derive the hosted delivery worker role"),
    )
    .expect("quote the hosted delivery worker role");
    let gateway_policy = ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_POLICY;
    let health_columns = ah_local_db::HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS.join(", ");
    let table = "public.executor_features";
    let org_predicate = format!("org_id::text = {}.current_org_id()", names.sec_schema);
    let exact_tenant_policy = format!(
        "DROP POLICY ah_tenant_isolation ON {table}; \
         CREATE POLICY ah_tenant_isolation ON {table} \
           USING ({org_predicate}) WITH CHECK ({org_predicate})"
    );
    let exact_gateway_policy = format!(
        "DROP POLICY IF EXISTS {gateway_policy} ON {table}; \
         CREATE POLICY {gateway_policy} ON {table} TO {gateway} \
           USING (true) WITH CHECK (true)"
    );
    // (drift, exact revert)
    let drifts = [
        (
            format!("ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY"),
            format!("ALTER TABLE {table} FORCE ROW LEVEL SECURITY"),
        ),
        (
            format!("ALTER TABLE {table} DISABLE ROW LEVEL SECURITY"),
            format!("ALTER TABLE {table} ENABLE ROW LEVEL SECURITY"),
        ),
        (
            format!("GRANT INSERT ON TABLE {table} TO {request}"),
            format!("REVOKE INSERT ON TABLE {table} FROM {request}"),
        ),
        (
            format!("GRANT DELETE ON TABLE {table} TO {request}"),
            format!("REVOKE DELETE ON TABLE {table} FROM {request}"),
        ),
        (
            format!("GRANT SELECT ON TABLE {table} TO {request} WITH GRANT OPTION"),
            format!("REVOKE GRANT OPTION FOR SELECT ON TABLE {table} FROM {request}"),
        ),
        (
            format!("GRANT UPDATE (health) ON TABLE {table} TO {request}"),
            format!("REVOKE UPDATE (health) ON TABLE {table} FROM {request}"),
        ),
        (
            format!("GRANT SELECT ON TABLE {table} TO PUBLIC"),
            format!("REVOKE SELECT ON TABLE {table} FROM PUBLIC"),
        ),
        (
            format!("GRANT SELECT ON TABLE {table} TO {worker}"),
            format!("REVOKE SELECT ON TABLE {table} FROM {worker}"),
        ),
        (
            format!("GRANT UPDATE ON TABLE {table} TO {gateway}"),
            // A table-level REVOKE also revokes the gateway's converged
            // column-level UPDATE of the health columns; restore it.
            format!(
                "REVOKE UPDATE ON TABLE {table} FROM {gateway}; \
                 GRANT UPDATE ({health_columns}) ON TABLE {table} TO {gateway}"
            ),
        ),
        (
            format!("REVOKE DELETE ON TABLE {table} FROM {gateway}"),
            format!("GRANT DELETE ON TABLE {table} TO {gateway}"),
        ),
        // Executor-Enrollment M8.e: the gateway updates the health columns
        // only, and needs all three.
        (
            format!("REVOKE UPDATE (health) ON TABLE {table} FROM {gateway}"),
            format!("GRANT UPDATE (health) ON TABLE {table} TO {gateway}"),
        ),
        (
            format!("GRANT UPDATE (attributes) ON TABLE {table} TO {gateway}"),
            format!("REVOKE UPDATE (attributes) ON TABLE {table} FROM {gateway}"),
        ),
        (
            format!("GRANT SELECT, INSERT, DELETE ON TABLE {table} TO {delivery}"),
            format!("REVOKE SELECT, INSERT, DELETE ON TABLE {table} FROM {delivery}"),
        ),
        (
            format!(
                "DROP POLICY {gateway_policy} ON {table}; \
                 CREATE POLICY {gateway_policy} ON {table} TO {delivery} \
                   USING (true) WITH CHECK (true)"
            ),
            exact_gateway_policy.clone(),
        ),
        (
            format!("DROP POLICY {gateway_policy} ON {table}"),
            exact_gateway_policy.clone(),
        ),
        (
            format!(
                "DROP POLICY {gateway_policy} ON {table}; \
                 CREATE POLICY {gateway_policy} ON {table} USING (true) WITH CHECK (true)"
            ),
            exact_gateway_policy.clone(),
        ),
        (
            format!(
                "DROP POLICY ah_tenant_isolation ON {table}; \
                 CREATE POLICY ah_tenant_isolation ON {table} \
                   USING (true) WITH CHECK ({org_predicate})"
            ),
            exact_tenant_policy.clone(),
        ),
        (
            format!(
                "CREATE POLICY ah_inventory_sweeper ON {table} TO {worker} \
                   USING (true) WITH CHECK (true)"
            ),
            format!("DROP POLICY ah_inventory_sweeper ON {table}"),
        ),
    ];
    let mut refusals = Vec::new();
    for (drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift `{drift}`: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift `{drift}`: {error}"));
        admin.close().await;
        refusals.push((drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (drift, error) in refusals {
        let error = error.unwrap_or_else(|| {
            panic!("drift `{drift}` on executor_features must refuse hosted startup")
        });
        assert!(
            error.contains("executor inventory relation `executor_features`")
                && error.contains("refusing production startup"),
            "refusal for `{drift}` must name `executor_features`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) executor_features catalog must boot"
    );
}

/// The hosted executor-gateway control plane (the gateway login,
/// `server_nodes`, `executor_gateways`, `issued_svids`, the gateway's slice of
/// `commands`, the presence resolver and the gateway's session-placement
/// predicate) is converged by ah-migrate only, so
/// the product boot posture check is the only thing that notices drift.
/// Independent drifts, one at a time, each reverted exactly; each must refuse
/// the real hosted boot naming what drifted, and the reverted catalog must
/// boot again, so every refusal is attributable to its drift.
#[tokio::test]
async fn hosted_server_refuses_drifted_executor_gateway_control_plane() {
    let mut log = FailureLog::new("executor-gateway-control-plane-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_gateway_plane_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let request = &names.request;
    let worker = &names.worker;
    let maintenance = &names.maintenance;
    let gateway = quote_ident(
        &ah_local_db::hosted_executor_gateway_role(&names.worker)
            .expect("derive the hosted executor gateway role"),
    )
    .expect("quote the hosted executor gateway role");
    let delivery = quote_ident(
        &ah_local_db::hosted_session_delivery_worker_role(&names.worker)
            .expect("derive the hosted delivery worker role"),
    )
    .expect("quote the hosted delivery worker role");
    let gateway_policy = ah_local_db::HOSTED_EXECUTOR_GATEWAY_POLICY;
    let svid_policy = ah_local_db::HOSTED_ISSUED_SVIDS_GATEWAY_POLICY;
    let commands_policy = ah_local_db::HOSTED_COMMANDS_GATEWAY_POLICY;
    let grants_gateway_policy = ah_local_db::HOSTED_CREDENTIAL_GRANTS_GATEWAY_POLICY;
    let presence = format!(
        "public.{}()",
        ah_local_db::HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION
    );
    let placement = format!(
        "public.{}({})",
        ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_FUNCTION,
        ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_ARGUMENT_TYPES
    );
    let order_listing = format!(
        "public.{}({})",
        ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_FUNCTION,
        ah_local_db::HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_ARGUMENT_TYPES
    );
    let order_recorder = format!(
        "public.{}({})",
        ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_FUNCTION,
        ah_local_db::HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_ARGUMENT_TYPES
    );
    let schema_owner = quote_ident(&names.owner).expect("quote the schema owner role");
    let order_update_policy = ah_local_db::HOSTED_COMPUTE_ORDER_OWNER_UPDATE_POLICY;
    let tenant_predicate = format!("tenant = {}.current_org_id()", names.sec_schema);
    let lease_predicate = format!("org_id::text = {}.current_org_id()", names.sec_schema);
    // (label that must appear in the refusal, drift, exact revert)
    let drifts = [
        (
            "executor-gateway role",
            format!("ALTER ROLE {gateway} BYPASSRLS"),
            format!("ALTER ROLE {gateway} NOBYPASSRLS"),
        ),
        (
            "executor-gateway role",
            format!("GRANT {worker} TO {gateway}"),
            format!("REVOKE {worker} FROM {gateway}"),
        ),
        (
            "executor-gateway role",
            format!("GRANT {gateway} TO {request}"),
            format!("REVOKE {gateway} FROM {request}"),
        ),
        (
            "relation `server_nodes`",
            format!("GRANT SELECT ON TABLE public.server_nodes TO {request}"),
            format!("REVOKE SELECT ON TABLE public.server_nodes FROM {request}"),
        ),
        (
            "relation `server_nodes`",
            format!("REVOKE UPDATE ON TABLE public.server_nodes FROM {gateway}"),
            format!("GRANT UPDATE ON TABLE public.server_nodes TO {gateway}"),
        ),
        (
            "relation `executor_gateways`",
            format!("GRANT SELECT ON TABLE public.executor_gateways TO {request}"),
            format!("REVOKE SELECT ON TABLE public.executor_gateways FROM {request}"),
        ),
        (
            "relation `executor_gateways`",
            "ALTER TABLE public.executor_gateways NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.executor_gateways FORCE ROW LEVEL SECURITY".to_string(),
        ),
        // Batch 11d: the ownership lease carries the forced tenant floor on
        // its organization and maintenance's gated read.
        (
            "relation `executor_gateways`",
            "DROP POLICY ah_tenant_isolation ON public.executor_gateways".to_string(),
            format!(
                "CREATE POLICY ah_tenant_isolation ON public.executor_gateways \
                   USING ({lease_predicate}) WITH CHECK ({lease_predicate})"
            ),
        ),
        (
            "relation `executor_gateways`",
            format!("REVOKE SELECT ON TABLE public.executor_gateways FROM {maintenance}"),
            format!("GRANT SELECT ON TABLE public.executor_gateways TO {maintenance}"),
        ),
        (
            "relation `executor_gateways`",
            format!(
                "CREATE POLICY ah_request_presence ON public.executor_gateways \
                   FOR SELECT TO {request} USING (true)"
            ),
            "DROP POLICY ah_request_presence ON public.executor_gateways".to_string(),
        ),
        (
            "relation `executor_gateways`",
            format!(
                "DROP POLICY {gateway_policy} ON public.executor_gateways; \
                 CREATE POLICY {gateway_policy} ON public.executor_gateways TO {gateway} \
                   USING (owner_node IS NOT NULL) WITH CHECK (true)"
            ),
            format!(
                "DROP POLICY {gateway_policy} ON public.executor_gateways; \
                 CREATE POLICY {gateway_policy} ON public.executor_gateways TO {gateway} \
                   USING (true) WITH CHECK (true)"
            ),
        ),
        (
            "relation `issued_svids`",
            "ALTER TABLE public.issued_svids NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.issued_svids FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "relation `issued_svids`",
            format!(
                "DROP POLICY ah_tenant_isolation ON public.issued_svids; \
                 CREATE POLICY ah_tenant_isolation ON public.issued_svids \
                   USING (true) WITH CHECK ({tenant_predicate})"
            ),
            format!(
                "DROP POLICY ah_tenant_isolation ON public.issued_svids; \
                 CREATE POLICY ah_tenant_isolation ON public.issued_svids \
                   USING ({tenant_predicate}) WITH CHECK ({tenant_predicate})"
            ),
        ),
        (
            "relation `issued_svids`",
            format!("GRANT DELETE ON TABLE public.issued_svids TO {request}"),
            format!("REVOKE DELETE ON TABLE public.issued_svids FROM {request}"),
        ),
        (
            "relation `issued_svids`",
            format!("GRANT UPDATE (tenant) ON TABLE public.issued_svids TO {request}"),
            format!("REVOKE UPDATE (tenant) ON TABLE public.issued_svids FROM {request}"),
        ),
        (
            "relation `issued_svids`",
            format!("GRANT SELECT ON TABLE public.issued_svids TO {delivery}"),
            format!("REVOKE SELECT ON TABLE public.issued_svids FROM {delivery}"),
        ),
        (
            "relation `issued_svids`",
            format!(
                "DROP POLICY {svid_policy} ON public.issued_svids; \
                 CREATE POLICY {svid_policy} ON public.issued_svids TO {gateway} \
                   USING (true) WITH CHECK (true)"
            ),
            format!(
                "DROP POLICY {svid_policy} ON public.issued_svids; \
                 CREATE POLICY {svid_policy} ON public.issued_svids FOR SELECT TO {gateway} \
                   USING (true)"
            ),
        ),
        (
            "relation `issued_svids`",
            format!("REVOKE SELECT ON TABLE public.issued_svids FROM {maintenance}"),
            format!("GRANT SELECT ON TABLE public.issued_svids TO {maintenance}"),
        ),
        (
            "command slice on `commands`",
            format!("DROP POLICY {commands_policy} ON public.commands"),
            format!(
                "CREATE POLICY {commands_policy} ON public.commands TO {gateway} \
                   USING (true) WITH CHECK (true)"
            ),
        ),
        (
            "command slice on `commands`",
            format!("GRANT INSERT ON TABLE public.commands TO {gateway}"),
            format!("REVOKE INSERT ON TABLE public.commands FROM {gateway}"),
        ),
        (
            "command slice on `commands`",
            format!("GRANT UPDATE (payload) ON TABLE public.commands TO {gateway}"),
            format!("REVOKE UPDATE (payload) ON TABLE public.commands FROM {gateway}"),
        ),
        (
            "command slice on `commands`",
            format!(
                "CREATE POLICY ah_gateway_extra ON public.commands FOR SELECT TO {gateway} \
                   USING (state = 'queued')"
            ),
            "DROP POLICY ah_gateway_extra ON public.commands".to_string(),
        ),
        // Batch S2: the executor credential grants. The request role, the
        // platform worker and the gateway beyond its read-and-burn hold
        // nothing; the forced floor and the two constant policies stay exact.
        (
            "relation `executor_credential_grants`",
            format!("GRANT SELECT ON TABLE public.executor_credential_grants TO {request}"),
            format!("REVOKE SELECT ON TABLE public.executor_credential_grants FROM {request}"),
        ),
        (
            "relation `executor_credential_grants`",
            format!("GRANT SELECT ON TABLE public.executor_credential_grants TO {worker}"),
            format!("REVOKE SELECT ON TABLE public.executor_credential_grants FROM {worker}"),
        ),
        (
            "relation `executor_credential_grants`",
            "ALTER TABLE public.executor_credential_grants NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.executor_credential_grants FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "relation `executor_credential_grants`",
            format!("DROP POLICY {grants_gateway_policy} ON public.executor_credential_grants"),
            format!(
                "CREATE POLICY {grants_gateway_policy} ON public.executor_credential_grants TO {gateway} USING (true) WITH CHECK (true)"
            ),
        ),
        (
            "relation `executor_credential_grants`",
            format!(
                "GRANT UPDATE (secret_sha256) ON TABLE public.executor_credential_grants TO {gateway}"
            ),
            format!(
                "REVOKE UPDATE (secret_sha256) ON TABLE public.executor_credential_grants FROM {gateway}"
            ),
        ),
        (
            "relation `executor_credential_grants`",
            format!("GRANT DELETE ON TABLE public.executor_credential_grants TO {gateway}"),
            format!("REVOKE DELETE ON TABLE public.executor_credential_grants FROM {gateway}"),
        ),
        (
            "relation `executor_credential_grants`",
            format!("REVOKE DELETE ON TABLE public.executor_credential_grants FROM {delivery}"),
            format!("GRANT DELETE ON TABLE public.executor_credential_grants TO {delivery}"),
        ),
        (
            "executor_gateway_presence",
            format!("GRANT EXECUTE ON FUNCTION {presence} TO PUBLIC"),
            format!("REVOKE EXECUTE ON FUNCTION {presence} FROM PUBLIC"),
        ),
        (
            "executor_gateway_presence",
            format!("GRANT EXECUTE ON FUNCTION {presence} TO {gateway}"),
            format!("REVOKE EXECUTE ON FUNCTION {presence} FROM {gateway}"),
        ),
        (
            "executor_session_placement_is_live",
            format!("GRANT EXECUTE ON FUNCTION {placement} TO PUBLIC"),
            format!("REVOKE EXECUTE ON FUNCTION {placement} FROM PUBLIC"),
        ),
        (
            "executor_session_placement_is_live",
            format!("GRANT EXECUTE ON FUNCTION {placement} TO {request}"),
            format!("REVOKE EXECUTE ON FUNCTION {placement} FROM {request}"),
        ),
        (
            "executor_session_placement_is_live",
            format!("REVOKE EXECUTE ON FUNCTION {placement} FROM {gateway}"),
            format!("GRANT EXECUTE ON FUNCTION {placement} TO {gateway}"),
        ),
        // AQ8: the compute-order definers, executable by the gateway alone,
        // and the schema owner's write to `login_requests`, UPDATE of
        // `approval` alone through its own update policy.
        (
            "compute_orders_for_enrollment",
            format!("GRANT EXECUTE ON FUNCTION {order_listing} TO PUBLIC"),
            format!("REVOKE EXECUTE ON FUNCTION {order_listing} FROM PUBLIC"),
        ),
        (
            "compute_orders_for_enrollment",
            format!("REVOKE EXECUTE ON FUNCTION {order_listing} FROM {gateway}"),
            format!("GRANT EXECUTE ON FUNCTION {order_listing} TO {gateway}"),
        ),
        (
            "compute_order_record_enrollment",
            format!("GRANT EXECUTE ON FUNCTION {order_recorder} TO {request}"),
            format!("REVOKE EXECUTE ON FUNCTION {order_recorder} FROM {request}"),
        ),
        (
            "compute_order_record_enrollment",
            format!("REVOKE EXECUTE ON FUNCTION {order_recorder} FROM {gateway}"),
            format!("GRANT EXECUTE ON FUNCTION {order_recorder} TO {gateway}"),
        ),
        (
            "login_requests",
            format!("GRANT UPDATE (status) ON TABLE public.login_requests TO {schema_owner}"),
            format!("REVOKE UPDATE (status) ON TABLE public.login_requests FROM {schema_owner}"),
        ),
        (
            "login_requests",
            format!("DROP POLICY {order_update_policy} ON public.login_requests"),
            format!(
                "CREATE POLICY {order_update_policy} ON public.login_requests \
                 FOR UPDATE TO {schema_owner} USING (true) WITH CHECK (true)"
            ),
        ),
    ];
    let mut refusals = Vec::new();
    for (label, drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift `{drift}`: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift `{drift}`: {error}"));
        admin.close().await;
        refusals.push((*label, drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (label, drift, error) in refusals {
        let error = error.unwrap_or_else(|| {
            panic!("drift `{drift}` on the executor-gateway control plane must refuse startup")
        });
        assert!(
            error.contains(label) && error.contains("refusing production startup"),
            "refusal for `{drift}` must name {label}: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) executor-gateway control plane must boot"
    );
}

/// The unserved tenant relations (base-local `agents` and `runtimes`, and the
/// durable-HA control plane `operations`, `shards`, `org_cell_routes`,
/// `org_cell_route_cache` and `org_cell_route_history`) are forced-RLS with no
/// serving authority by ah-migrate convergence only, so the product boot
/// posture check is the only thing that notices drift. Independent drifts,
/// one at a time, each reverted exactly. Base-local class: `agents` RLS no
/// longer FORCED, a request SELECT on `agents`, request USAGE on the
/// `runtimes` id sequence, and a column-only request SELECT on `runtimes`
/// (outside the table ACL). Durable-HA class: a request SELECT on `shards`, a
/// platform-worker SELECT on `operations`, a stale permissive policy on
/// `org_cell_routes`, PUBLIC SELECT on `org_cell_route_cache`, and RLS
/// disabled on `org_cell_route_history`. Workspace feed class (EP17): request
/// read and write on `workspace_feed_checkpoints` (the commit sweep's tables
/// have their own test, `hosted_server_refuses_drifted_workspace_feed_sweep`).
/// Each must refuse the real hosted boot naming the relation; the reverted
/// catalog must boot again, so the refusals are attributable to the drift.
#[tokio::test]
async fn hosted_server_refuses_drifted_unserved_tenant_relation() {
    let mut log = FailureLog::new("unserved-tenant-relation-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_unserved_drift_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    // (relation, drift, exact revert)
    let drifts = [
        (
            "agents",
            "ALTER TABLE public.agents NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.agents FORCE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "agents",
            format!("GRANT SELECT ON TABLE public.agents TO {}", names.request),
            format!(
                "REVOKE SELECT ON TABLE public.agents FROM {}",
                names.request
            ),
        ),
        (
            "runtimes",
            format!(
                "GRANT USAGE ON SEQUENCE public.runtimes_id_seq TO {}",
                names.request
            ),
            format!(
                "REVOKE USAGE ON SEQUENCE public.runtimes_id_seq FROM {}",
                names.request
            ),
        ),
        (
            "runtimes",
            format!(
                "GRANT SELECT (org_id) ON TABLE public.runtimes TO {}",
                names.request
            ),
            format!(
                "REVOKE SELECT (org_id) ON TABLE public.runtimes FROM {}",
                names.request
            ),
        ),
        (
            "shards",
            format!("GRANT SELECT ON TABLE public.shards TO {}", names.request),
            format!(
                "REVOKE SELECT ON TABLE public.shards FROM {}",
                names.request
            ),
        ),
        (
            "operations",
            format!(
                "GRANT SELECT ON TABLE public.operations TO {}",
                names.worker
            ),
            format!(
                "REVOKE SELECT ON TABLE public.operations FROM {}",
                names.worker
            ),
        ),
        (
            "org_cell_routes",
            "CREATE POLICY stale_permissive_route_policy ON public.org_cell_routes \
               USING (true) WITH CHECK (true)"
                .to_string(),
            "DROP POLICY stale_permissive_route_policy ON public.org_cell_routes".to_string(),
        ),
        (
            "org_cell_route_cache",
            "GRANT SELECT ON TABLE public.org_cell_route_cache TO PUBLIC".to_string(),
            "REVOKE SELECT ON TABLE public.org_cell_route_cache FROM PUBLIC".to_string(),
        ),
        (
            "org_cell_route_history",
            "ALTER TABLE public.org_cell_route_history DISABLE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.org_cell_route_history ENABLE ROW LEVEL SECURITY".to_string(),
        ),
        (
            "workspace_feed_checkpoints",
            format!(
                "GRANT SELECT, INSERT, UPDATE ON TABLE public.workspace_feed_checkpoints TO {}",
                names.request
            ),
            format!(
                "REVOKE SELECT, INSERT, UPDATE ON TABLE public.workspace_feed_checkpoints FROM {}",
                names.request
            ),
        ),
    ];
    let mut refusals = Vec::new();
    for (table, drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift on {table}: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift on {table}: {error}"));
        admin.close().await;
        refusals.push((*table, drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (table, drift, error) in refusals {
        let error = error
            .unwrap_or_else(|| panic!("drift `{drift}` on `{table}` must refuse hosted startup"));
        assert!(
            error.contains(&format!("no-request-access tenant relation `{table}`"))
                && error.contains("refusing production startup"),
            "refusal for `{drift}` must name the drifted relation `{table}`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) agents/runtimes/operations/shards/org_cell_*/\
         workspace_feed_checkpoints catalog must boot"
    );
}

/// The workspace feed's commit-sweep tables (EP17), `workspace_feed_repositories`
/// and `workspace_feed_refs`, are converged by ah-migrate only: forced RLS,
/// the background login's SELECT/INSERT (and on the branch tips UPDATE and
/// DELETE) through its constant-`true` policy, and nothing for the request
/// login or the platform worker. Independent drifts, one at a time, each
/// reverted exactly: RLS no longer FORCED, a request SELECT, a background
/// DELETE of a baseline, the background policy dropped, the background
/// policy narrowed to reads, a platform-worker SELECT of the tips, a
/// background TRUNCATE of the tips, a column-only request SELECT. Each must
/// refuse the real hosted boot naming the relation; the reverted catalog must
/// boot again, so the refusals are attributable to the drift.
#[tokio::test]
async fn hosted_server_refuses_drifted_workspace_feed_sweep() {
    let mut log = FailureLog::new("workspace-feed-sweep-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_feed_sweep_drift_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on; see `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive product delivery worker role");
    let request = &names.request;
    let worker = &names.worker;
    let repositories = "public.workspace_feed_repositories";
    let refs = "public.workspace_feed_refs";
    let restore_policy = |table: &str| {
        format!(
            "CREATE POLICY ah_session_delivery_worker ON {table} \
               TO {delivery_worker} USING (true) WITH CHECK (true)"
        )
    };

    // (relation, drift, exact revert)
    let drifts = [
        (
            "workspace_feed_repositories",
            format!("ALTER TABLE {repositories} NO FORCE ROW LEVEL SECURITY"),
            format!("ALTER TABLE {repositories} FORCE ROW LEVEL SECURITY"),
        ),
        (
            "workspace_feed_repositories",
            format!("GRANT SELECT ON TABLE {repositories} TO {request}"),
            format!("REVOKE SELECT ON TABLE {repositories} FROM {request}"),
        ),
        (
            "workspace_feed_repositories",
            format!("GRANT DELETE ON TABLE {repositories} TO {delivery_worker}"),
            format!("REVOKE DELETE ON TABLE {repositories} FROM {delivery_worker}"),
        ),
        (
            "workspace_feed_repositories",
            format!("DROP POLICY ah_session_delivery_worker ON {repositories}"),
            restore_policy(repositories),
        ),
        (
            "workspace_feed_refs",
            format!(
                "DROP POLICY ah_session_delivery_worker ON {refs}; \
                 CREATE POLICY ah_session_delivery_worker ON {refs} \
                   FOR SELECT TO {delivery_worker} USING (true)"
            ),
            format!(
                "DROP POLICY ah_session_delivery_worker ON {refs}; {}",
                restore_policy(refs)
            ),
        ),
        (
            "workspace_feed_refs",
            format!("GRANT SELECT ON TABLE {refs} TO {worker}"),
            format!("REVOKE SELECT ON TABLE {refs} FROM {worker}"),
        ),
        (
            "workspace_feed_refs",
            format!("GRANT TRUNCATE ON TABLE {refs} TO {delivery_worker}"),
            format!("REVOKE TRUNCATE ON TABLE {refs} FROM {delivery_worker}"),
        ),
        (
            "workspace_feed_refs",
            format!("GRANT SELECT (commit_sha) ON TABLE {refs} TO {request}"),
            format!("REVOKE SELECT (commit_sha) ON TABLE {refs} FROM {request}"),
        ),
    ];
    let mut refusals = Vec::new();
    for (table, drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift on {table}: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift on {table}: {error}"));
        admin.close().await;
        refusals.push((*table, drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (table, drift, error) in refusals {
        let error = error
            .unwrap_or_else(|| panic!("drift `{drift}` on `{table}` must refuse hosted startup"));
        assert!(
            error.contains(&format!("real-hosted `{table}` posture is unsafe"))
                && error.contains("refusing production startup"),
            "refusal for `{drift}` must name the drifted relation `{table}`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) workspace feed sweep catalog must boot"
    );
}

/// `share_grants` and its SECURITY DEFINER permalink resolver are converged
/// by ah-migrate only, so the product boot posture check is the only thing
/// that notices drift. Independent drifts, one at a time, each reverted
/// exactly: the resolver made SECURITY INVOKER, EXECUTE granted to PUBLIC, its
/// search path unpinned, its owner changed to the request role, a token-only
/// overload added, its body changed to ignore revocation; and on the table the
/// owner-only resolver policy dropped, and a request DELETE granted. Each must
/// refuse the real hosted boot naming the resolver or the relation; the
/// reverted catalog must boot again, so the refusals are attributable.
#[tokio::test]
async fn hosted_server_refuses_drifted_share_grant_resolver() {
    let mut log = FailureLog::new("share-grant-resolver-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_share_grant_drift_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let resolver = format!(
        "public.{}(text, text)",
        ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION
    );
    let definition = |body: &str| {
        format!(
            "CREATE OR REPLACE FUNCTION public.{}(p_session_id text, p_token text) \
             RETURNS {} LANGUAGE sql STABLE SECURITY DEFINER SET search_path = {} \
             AS $resolver${body}$resolver$",
            ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION,
            ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_RESULT,
            ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_SEARCH_PATH,
        )
    };
    let body = ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_BODY;
    let ignores_revocation = body.replace("AND grant_row.revoked_at IS NULL", "");
    assert_ne!(
        ignores_revocation, body,
        "the body drift must actually drop the revocation predicate"
    );
    let resolver_refusal = format!(
        "share-grant resolver `{}`",
        ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION
    );
    let table_refusal = "signed-request tenant relation `share_grants`".to_string();
    // (expected refusal, drift, exact revert)
    let drifts = [
        (
            &resolver_refusal,
            format!("ALTER FUNCTION {resolver} SECURITY INVOKER"),
            format!("ALTER FUNCTION {resolver} SECURITY DEFINER"),
        ),
        (
            &resolver_refusal,
            format!("GRANT EXECUTE ON FUNCTION {resolver} TO PUBLIC"),
            format!("REVOKE EXECUTE ON FUNCTION {resolver} FROM PUBLIC"),
        ),
        (
            &resolver_refusal,
            format!("ALTER FUNCTION {resolver} RESET search_path"),
            format!(
                "ALTER FUNCTION {resolver} SET search_path = {}",
                ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_SEARCH_PATH
            ),
        ),
        (
            &resolver_refusal,
            format!("ALTER FUNCTION {resolver} OWNER TO {}", names.request),
            format!(
                "ALTER FUNCTION {resolver} OWNER TO {}; \
                 GRANT EXECUTE ON FUNCTION {resolver} TO {}",
                names.owner, names.request
            ),
        ),
        (
            &resolver_refusal,
            format!(
                "CREATE FUNCTION public.{}(p_token text) RETURNS bigint \
                 LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public \
                 AS $$ SELECT 1::bigint $$",
                ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION
            ),
            format!(
                "DROP FUNCTION public.{}(text)",
                ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_FUNCTION
            ),
        ),
        (
            &resolver_refusal,
            definition(&ignores_revocation),
            definition(body),
        ),
        (
            &table_refusal,
            format!(
                "DROP POLICY {} ON public.share_grants",
                ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_POLICY
            ),
            format!(
                "CREATE POLICY {} ON public.share_grants FOR SELECT TO {} USING (true)",
                ah_local_db::HOSTED_SHARE_GRANT_RESOLVER_POLICY,
                names.owner
            ),
        ),
        (
            &table_refusal,
            format!(
                "GRANT DELETE ON TABLE public.share_grants TO {}",
                names.request
            ),
            format!(
                "REVOKE DELETE ON TABLE public.share_grants FROM {}",
                names.request
            ),
        ),
    ];
    let mut refusals = Vec::new();
    for (expected, drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift `{drift}`: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift `{drift}`: {error}"));
        admin.close().await;
        refusals.push(((*expected).clone(), drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (expected, drift, error) in refusals {
        let error = error.unwrap_or_else(|| panic!("drift `{drift}` must refuse hosted startup"));
        assert!(
            error.contains(&expected) && error.contains("refusing production startup"),
            "refusal for `{drift}` must name `{expected}`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) share_grants/resolver catalog must boot"
    );
}

/// The webhook install resolvers (operator decisions of 2026-11-17 and
/// 2026-11-18; `specs/Hosted-Tenant-Isolation.md`, "SECURITY DEFINER
/// resolvers") and their owner-only policy on `chat_org_installs` are
/// converged by ah-migrate only, so the boot posture check is the only thing
/// that notices drift. Independent drifts, one at a time, each reverted
/// exactly: the GitHub resolver made SECURITY INVOKER, its body changed to
/// return revoked installs too, an
/// installation-id-only overload of the GitLab resolver added (no secret),
/// EXECUTE on the GitLab resolver granted to PUBLIC, its body changed to
/// ignore the routing secret; and on the table the owner-only resolver policy
/// dropped. Each must refuse the real hosted boot naming the resolver or the
/// relation; the reverted catalog must boot again.
#[tokio::test]
async fn hosted_server_refuses_drifted_chat_install_resolvers() {
    let mut log = FailureLog::new("chat-install-resolver-drift-refusal");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_chat_install_drift_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner
    // in the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let github = format!(
        "public.{}({})",
        ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_FUNCTION,
        ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_ARGUMENT_TYPES
    );
    let gitlab = format!(
        "public.{}({})",
        ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION,
        ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_ARGUMENT_TYPES
    );
    let definition = |function: &str, arguments: &str, body: &str| {
        format!(
            "CREATE OR REPLACE FUNCTION public.{function}({arguments}) \
             RETURNS {} LANGUAGE sql STABLE SECURITY DEFINER SET search_path = {} \
             AS $resolver${body}$resolver$",
            ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_RESULT,
            ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_SEARCH_PATH,
        )
    };
    let github_definition = |body: &str| {
        definition(
            ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_FUNCTION,
            ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_ARGUMENTS,
            body,
        )
    };
    let gitlab_definition = |body: &str| {
        definition(
            ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION,
            ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_ARGUMENTS,
            body,
        )
    };
    let github_body = ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_BODY;
    let gitlab_body = ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_BODY;
    let ignores_revocation = github_body.replace("AND install_row.revoked_at IS NULL", "");
    assert_ne!(
        ignores_revocation, github_body,
        "the GitHub body drift must actually drop the revocation predicate"
    );
    let ignores_secret = gitlab_body.replace(
        "AND (install_row.install_metadata::jsonb ->> 'webhook_secret') = p_secret",
        "",
    );
    assert_ne!(
        ignores_secret, gitlab_body,
        "the GitLab body drift must actually drop the secret predicate"
    );
    let github_refusal = format!(
        "GitHub webhook install resolver `{}`",
        ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_FUNCTION
    );
    let gitlab_refusal = format!(
        "GitLab webhook install resolver `{}`",
        ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION
    );
    let table_refusal = "signed-request tenant relation `chat_org_installs`".to_string();
    // (expected refusal, drift, exact revert)
    let drifts = [
        (
            &github_refusal,
            format!("ALTER FUNCTION {github} SECURITY INVOKER"),
            format!("ALTER FUNCTION {github} SECURITY DEFINER"),
        ),
        (
            &github_refusal,
            github_definition(&ignores_revocation),
            github_definition(github_body),
        ),
        (
            &gitlab_refusal,
            format!(
                "CREATE FUNCTION public.{}(p_install_id bigint) RETURNS {} \
                 LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, public \
                 AS $$ SELECT id, org_id FROM public.chat_org_installs WHERE id = p_install_id $$",
                ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION,
                ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_RESULT,
            ),
            format!(
                "DROP FUNCTION public.{}(bigint)",
                ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION
            ),
        ),
        (
            &gitlab_refusal,
            format!("GRANT EXECUTE ON FUNCTION {gitlab} TO PUBLIC"),
            format!("REVOKE EXECUTE ON FUNCTION {gitlab} FROM PUBLIC"),
        ),
        (
            &gitlab_refusal,
            gitlab_definition(&ignores_secret),
            gitlab_definition(gitlab_body),
        ),
        (
            &table_refusal,
            format!(
                "DROP POLICY {} ON public.chat_org_installs",
                ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_POLICY
            ),
            format!(
                "CREATE POLICY {} ON public.chat_org_installs FOR SELECT TO {} USING (true)",
                ah_local_db::HOSTED_CHAT_INSTALL_RESOLVER_POLICY,
                names.owner
            ),
        ),
    ];
    let mut refusals = Vec::new();
    for (expected, drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift `{drift}`: {error}"));
        let result = Server::new(hosted_config(
            &serving_url,
            &worker_url,
            &maintenance_url,
            &names,
        ))
        .await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift `{drift}`: {error}"));
        admin.close().await;
        refusals.push(((*expected).clone(), drift.clone(), error));
    }

    let restored = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    for (expected, drift, error) in refusals {
        let error = error.unwrap_or_else(|| panic!("drift `{drift}` must refuse hosted startup"));
        assert!(
            error.contains(&expected) && error.contains("refusing production startup"),
            "refusal for `{drift}` must name `{expected}`: {error}"
        );
    }
    assert_eq!(
        restored_error, None,
        "the undrifted (reverted) chat_org_installs/resolver catalog must boot"
    );
}

/// Department SaaS connector proposals (operator decision A of 2026-11-08;
/// `specs/Hosted-Tenant-Isolation.md`, class U): `connector_proposals` and its
/// effect log `connector_proposal_effects` are single-operator tables that no
/// hosted path serves, converged by ah-migrate to the forced tenant floor on
/// `org_id` with no serving authority.
///
/// Proved here, with two organizations' proposals and claims seeded:
///
/// * the request login, signed for organization B or not signed at all,
///   reaches neither table ("permission denied");
/// * the tenant policy is a real floor, not only the missing grant: with a
///   transient request grant inside a rolled-back transaction, a request
///   signed for B sees and changes only B's proposal and claim, cannot write a
///   row for A, and an unsigned request sees nothing;
/// * the real hosted boot accepts the converged posture and refuses, naming
///   the relation, a request SELECT on either table and RLS no longer forced
///   on the effect log; the reverted catalog boots again.
#[tokio::test]
async fn hosted_connector_proposals_are_unserved_and_tenant_floored() {
    use ah_local_db::{ConnectorProposalRow, ConnectorProposalStore, NewEffectClaim};

    let mut log = FailureLog::new("connector-proposals-tenant-floor");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_proposals_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    // One proposal per organization, each claimed (so each has an effect-log
    // row), written as the database owner would.
    let admin = admin_pool(&db_url).await;
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    let id_of = |org: &str| format!("prop-{org}");
    for org in [&org_a, &org_b] {
        let row = ConnectorProposalRow {
            id: id_of(org),
            org_id: org.clone(),
            session_id: None,
            extension: "stripe-finance".to_string(),
            department: "finance".to_string(),
            tool: "stripe.refunds.create".to_string(),
            status: "pending".to_string(),
            execution_state: "not_started".to_string(),
            claim_token: None,
            revision: 1,
            document: "{}".to_string(),
            created_at: "2026-11-12T10:00:00Z".to_string(),
            updated_at: "2026-11-12T10:00:00Z".to_string(),
        };
        let store = ConnectorProposalStore::new(&admin, org);
        assert!(store.insert(&row).await.expect("seed proposal"));
        let claimed = ConnectorProposalRow {
            status: "approved".to_string(),
            execution_state: "executing".to_string(),
            claim_token: Some(format!("claim-{org}")),
            revision: 2,
            ..row
        };
        let claim = NewEffectClaim {
            claim_token: format!("claim-{org}"),
            claimed_at: "2026-11-12T10:01:00Z".to_string(),
            lease_seconds: 120,
        };
        assert!(store.compare_and_swap(&claimed, 1, Some(&claim)).await.expect("seed claim"));
    }
    let org_of = |labels: Vec<String>| -> Vec<&'static str> {
        labels
            .iter()
            .map(|label| {
                if label.ends_with(&org_a) {
                    "org-a"
                } else if label.ends_with(&org_b) {
                    "org-b"
                } else {
                    "other"
                }
            })
            .collect()
    };
    // (table, label column, insert of a row for organization A)
    let tables = [
        (
            "connector_proposals",
            "id",
            format!(
                "INSERT INTO public.connector_proposals (id, org_id, extension, department, \
                   tool, status, execution_state, revision, document, created_at, updated_at) \
                 VALUES ('prop-forged-{org_a}', '{org_a}', 'x', 'finance', 'x', 'pending', \
                   'not_started', 1, '{{}}', '0', '0')"
            ),
        ),
        (
            "connector_proposal_effects",
            "proposal_id",
            format!(
                "INSERT INTO public.connector_proposal_effects (proposal_id, claim_token, \
                   org_id, claimed_at, lease_seconds) \
                 VALUES ('{}', 'forged', '{org_a}', '0', 120)",
                id_of(&org_a)
            ),
        ),
    ];
    let signer = test_support::org_context_signer_for_names(&names);
    let probe = |error: &sqlx::Error| -> String {
        let message = error.to_string();
        if message.contains("permission denied") {
            "permission-denied".to_string()
        } else if message.contains("row-level security") {
            "rls-denied".to_string()
        } else {
            format!("error:{message}")
        }
    };

    // The request login itself: no authority, signed or not.
    ensure_drivers();
    let request = AnyPoolOptions::new()
        .max_connections(1)
        .connect(&serving_url)
        .await
        .expect("request login");
    let mut observed = Vec::new();
    for (table, label, _) in &tables {
        for signed in [true, false] {
            let mut transaction = request.begin().await.expect("begin request probe");
            if signed {
                ah_platform_api::security::set_org_context(&mut transaction, &signer, &org_b)
                    .await
                    .expect("sign the request transaction for organization B");
            }
            let read = sqlx::query_scalar::<_, String>(&format!(
                "SELECT {label} FROM public.{table} ORDER BY 1"
            ))
            .fetch_all(&mut *transaction)
            .await;
            transaction.rollback().await.expect("rollback");
            observed.push(format!(
                "{table} request {} select={}",
                if signed { "signed-b" } else { "unsigned" },
                match read {
                    Ok(labels) => format!("ok:{:?}", org_of(labels)),
                    Err(error) => probe(&error),
                }
            ));
        }
    }
    request.close().await;

    // The floor beneath the missing grant.
    for (table, label, insert_for_a) in &tables {
        let select = format!("SELECT {label} FROM public.{table} ORDER BY 1");
        let update = format!("UPDATE public.{table} SET org_id = org_id");
        let delete = format!("DELETE FROM public.{table}");
        let mut outcomes = Vec::new();
        for (name, signed, statement) in [
            ("signed-b select", true, &select),
            ("signed-b insert for org-a", true, insert_for_a),
            ("signed-b update", true, &update),
            ("signed-b delete", true, &delete),
            ("unsigned select", false, &select),
            ("unsigned insert for org-a", false, insert_for_a),
        ] {
            let mut transaction = admin.begin().await.expect("begin floor probe");
            sqlx::raw_sql(&format!(
                "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE public.{table} TO {request}; \
                 SET LOCAL ROLE {request}",
                request = names.request
            ))
            .execute(&mut *transaction)
            .await
            .expect("transient request grant");
            if signed {
                ah_platform_api::security::set_org_context(&mut transaction, &signer, &org_b)
                    .await
                    .expect("sign the probe for organization B");
            }
            let outcome = if name.ends_with("select") {
                match sqlx::query_scalar::<_, String>(statement).fetch_all(&mut *transaction).await
                {
                    Ok(labels) => format!("ok:{:?}", org_of(labels)),
                    Err(error) => probe(&error),
                }
            } else {
                match sqlx::query(statement).execute(&mut *transaction).await {
                    Ok(done) => format!("ok:{}", done.rows_affected()),
                    Err(error) => probe(&error),
                }
            };
            transaction.rollback().await.expect("rollback floor probe");
            outcomes.push(format!("{name}={outcome}"));
        }
        observed.push(format!("{table} floor {}", outcomes.join(" ")));
    }
    let mut seeded = Vec::new();
    for (table, _, _) in &tables {
        let rows: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM public.{table}"))
            .fetch_one(&admin)
            .await
            .expect("count");
        seeded.push(format!("{table}={rows}"));
    }
    admin.close().await;
    log.record(format!("observed={observed:#?} seeded_after={seeded:?}"));

    // The real hosted boot: accepts the posture, refuses each drift.
    let config = || hosted_config(&serving_url, &worker_url, &maintenance_url, &names);
    let clean = Server::new(config()).await;
    let clean_error = clean.as_ref().err().map(ToString::to_string);
    drop(clean);
    let drifts = [
        (
            "connector_proposals",
            format!(
                "GRANT SELECT ON TABLE public.connector_proposals TO {}",
                names.request
            ),
            format!(
                "REVOKE SELECT ON TABLE public.connector_proposals FROM {}",
                names.request
            ),
        ),
        (
            "connector_proposal_effects",
            format!(
                "GRANT SELECT ON TABLE public.connector_proposal_effects TO {}",
                names.request
            ),
            format!(
                "REVOKE SELECT ON TABLE public.connector_proposal_effects FROM {}",
                names.request
            ),
        ),
        (
            "connector_proposal_effects",
            "ALTER TABLE public.connector_proposal_effects NO FORCE ROW LEVEL SECURITY".to_string(),
            "ALTER TABLE public.connector_proposal_effects FORCE ROW LEVEL SECURITY".to_string(),
        ),
    ];
    let mut refusals = Vec::new();
    for (table, drift, revert) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift on {table}: {error}"));
        let result = Server::new(config()).await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift on {table}: {error}"));
        admin.close().await;
        refusals.push((*table, drift.clone(), error));
    }
    let restored = Server::new(config()).await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!(
        "clean_boot={clean_error:?} restored_boot={restored_error:?}"
    ));
    fixture.release().await;

    let denied = "select=permission-denied";
    assert_eq!(
        observed,
        vec![
            format!("connector_proposals request signed-b {denied}"),
            format!("connector_proposals request unsigned {denied}"),
            format!("connector_proposal_effects request signed-b {denied}"),
            format!("connector_proposal_effects request unsigned {denied}"),
            "connector_proposals floor signed-b select=ok:[\"org-b\"] \
             signed-b insert for org-a=rls-denied signed-b update=ok:1 signed-b delete=ok:1 \
             unsigned select=ok:[] unsigned insert for org-a=rls-denied"
                .to_string(),
            "connector_proposal_effects floor signed-b select=ok:[\"org-b\"] \
             signed-b insert for org-a=rls-denied signed-b update=ok:1 signed-b delete=ok:1 \
             unsigned select=ok:[] unsigned insert for org-a=rls-denied"
                .to_string(),
        ],
        "neither organization's proposals reach the request login, and the tenant floor \
         keeps them apart beneath the missing grant"
    );
    assert_eq!(
        seeded,
        ["connector_proposals=2", "connector_proposal_effects=2"],
        "every probe was rolled back"
    );
    assert_eq!(clean_error, None, "the converged posture must boot");
    for (table, drift, error) in refusals {
        let error = error
            .unwrap_or_else(|| panic!("drift `{drift}` on `{table}` must refuse hosted startup"));
        assert!(
            error.contains(&format!("`{table}`")) && error.contains("refusing production startup"),
            "refusal for `{drift}` must name the drifted relation `{table}`: {error}"
        );
    }
    assert_eq!(restored_error, None, "the reverted catalog must boot");
}

/// FSA12 (`specs/Hosted-Tenant-Isolation.md`, "Planned: tenant-scoped history
/// (FSA12)"): the cross-tenant and cross-member negative tests of the chat
/// history's seven sync-state relations, through the real request login.
///
/// One row of every relation is seeded for each of three members, with the
/// same natural key: `a1` and `a2` of organization A, `b1` of organization B.
/// Then, signed with the platform's real context functions:
///
/// * a request signed for an organization and a member reads that member's
///   rows only: not the other member's of its organization, not the other
///   organization's (also not when it claims a member id of the other
///   organization), and nothing at all signed for the organization alone or
///   not signed;
/// * it cannot write a row for another organization, or for another member
///   of its own, and an unfiltered UPDATE or DELETE reaches its own row only;
/// * the real hosted boot accepts the converged posture (the drift refusals
///   are in `hosted_server_refuses_drifted_signed_request_tenant_relation`).
#[tokio::test]
async fn hosted_chat_history_sync_state_is_isolated_per_tenant_and_member() {
    let mut log = FailureLog::new("chat-history-sync-state-tenant-and-member");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_sync_state_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    let members = [
        ("a1", org_a.clone(), "user-fsa12-a1".to_string()),
        ("a2", org_a.clone(), "user-fsa12-a2".to_string()),
        ("b1", org_b.clone(), "user-fsa12-b1".to_string()),
    ];
    let key = "id:user-Ex4mpleAcc0untIdFsa12000b";
    let insert = |relation: &str, org: &str, owner: &str| -> String {
        match relation {
            "chat_backfill_cursors" => format!(
                "INSERT INTO public.chat_backfill_cursors (provider, profile_name, org_id, \
                 owner_user_id) VALUES ('chatgpt', 'profile-1', '{org}', '{owner}')"
            ),
            "chat_sync_conversations" => format!(
                "INSERT INTO public.chat_sync_conversations (provider, account_key, \
                 provider_conversation_id, body_state, org_id, owner_user_id) \
                 VALUES ('chatgpt', '{key}', 'conv-1', 'discovered', '{org}', '{owner}')"
            ),
            "chat_sync_listings" => format!(
                "INSERT INTO public.chat_sync_listings (provider, account_key, \
                 provider_conversation_id, profile_name, account_context, context_rank, \
                 last_listed_at, org_id, owner_user_id) VALUES ('chatgpt', '{key}', 'conv-1', \
                 'profile-1', 'personal', 0, '0', '{org}', '{owner}')"
            ),
            "chat_sync_accounts" => format!(
                "INSERT INTO public.chat_sync_accounts (provider, account_key, account_context, \
                 org_id, owner_user_id) VALUES ('chatgpt', '{key}', 'personal', '{org}', \
                 '{owner}')"
            ),
            "chat_sync_account_throttle" => format!(
                "INSERT INTO public.chat_sync_account_throttle (provider, account_key, updated_at, \
                 org_id, owner_user_id) VALUES ('chatgpt', '{key}', '0', '{org}', '{owner}')"
            ),
            "chat_accounts" => format!(
                "INSERT INTO public.chat_accounts (provider, account_key, provider_account_id, \
                 first_seen_at, org_id, owner_user_id) VALUES ('chatgpt', '{key}', \
                 'user-Ex4mpleAcc0untIdFsa12000b', '0', '{org}', '{owner}')"
            ),
            "chat_session_aliases" => format!(
                "INSERT INTO public.chat_session_aliases (old_session_id, session_id, merged_at, \
                 org_id, owner_user_id) VALUES ('old-1', 'new-1', '0', '{org}', '{owner}')"
            ),
            other => panic!("no fixture row for {other}"),
        }
    };
    // The fixture superuser seeds one row per member (it bypasses row
    // security), in the listing's foreign-key order.
    let admin = admin_pool(&db_url).await;
    for relation in ah_local_db::SYNC_STATE_TABLES {
        for (_, org, owner) in &members {
            sqlx::raw_sql(&insert(relation, org, owner))
                .execute(&admin)
                .await
                .unwrap_or_else(|error| panic!("seed {relation}: {error}"));
        }
    }
    let label_of = |org: &str, owner: &str| -> String {
        members.iter().find(|(_, o, u)| o == org && u == owner).map_or_else(
            || format!("other:{owner}"),
            |(label, _, _)| (*label).to_string(),
        )
    };

    let signer = test_support::org_context_signer_for_names(&names);
    ensure_drivers();
    let request = AnyPoolOptions::new()
        .max_connections(1)
        .connect(&serving_url)
        .await
        .expect("request login");
    // (case, organization, member)
    let signings: [(&str, Option<&str>, Option<&str>); 6] = [
        ("a1", Some(org_a.as_str()), Some("user-fsa12-a1")),
        ("a2", Some(org_a.as_str()), Some("user-fsa12-a2")),
        ("b1", Some(org_b.as_str()), Some("user-fsa12-b1")),
        (
            "org-b-claiming-a1",
            Some(org_b.as_str()),
            Some("user-fsa12-a1"),
        ),
        ("org-a-only", Some(org_a.as_str()), None),
        ("unsigned", None, None),
    ];
    let outcome = |result: Result<sqlx::any::AnyQueryResult, sqlx::Error>| -> String {
        match result {
            Ok(done) => format!("ok:{}", done.rows_affected()),
            Err(error) if error.to_string().contains("row-level security") => {
                "rls-denied".to_string()
            }
            Err(error) => format!("error:{error}"),
        }
    };
    let mut observed = Vec::new();
    for relation in ah_local_db::SYNC_STATE_TABLES {
        let mut reads = Vec::new();
        for (case, org, user) in signings {
            let mut transaction = request.begin().await.expect("begin request probe");
            if let Some(org) = org {
                ah_platform_api::security::set_org_context(&mut transaction, &signer, org)
                    .await
                    .expect("sign the organization");
            }
            if let Some(user) = user {
                ah_platform_api::security::set_user_context(&mut transaction, &signer, user)
                    .await
                    .expect("sign the member");
            }
            let rows: Vec<(String, String)> = sqlx::query_as(&format!(
                "SELECT org_id, owner_user_id FROM public.{relation} ORDER BY 1, 2"
            ))
            .fetch_all(&mut *transaction)
            .await
            .unwrap_or_else(|error| panic!("read {relation} as {case}: {error}"));
            transaction.rollback().await.expect("rollback");
            let labels: Vec<String> = rows.iter().map(|(o, u)| label_of(o, u)).collect();
            reads.push(format!("{case}={labels:?}"));
        }
        observed.push(format!("{relation} reads {}", reads.join(" ")));

        // Writes signed for a1.
        let mut writes = Vec::new();
        for (name, statement) in [
            ("insert for b1", insert(relation, &org_b, "user-fsa12-b1")),
            ("insert for a2", insert(relation, &org_a, "user-fsa12-a2")),
            (
                "insert for org-b as a1",
                insert(relation, &org_b, "user-fsa12-a1"),
            ),
            (
                "give own row to a2",
                format!("UPDATE public.{relation} SET owner_user_id = 'user-fsa12-a2'"),
            ),
            (
                "update",
                format!("UPDATE public.{relation} SET org_id = org_id"),
            ),
            ("delete", format!("DELETE FROM public.{relation}")),
        ] {
            let mut transaction = request.begin().await.expect("begin write probe");
            ah_platform_api::security::set_org_context(&mut transaction, &signer, &org_a)
                .await
                .expect("sign organization A");
            ah_platform_api::security::set_user_context(&mut transaction, &signer, "user-fsa12-a1")
                .await
                .expect("sign a1");
            let result = sqlx::query(&statement).execute(&mut *transaction).await;
            let _ = transaction.rollback().await;
            writes.push(format!("{name}={}", outcome(result)));
        }
        observed.push(format!("{relation} writes as a1 {}", writes.join(" ")));
    }
    request.close().await;
    let mut seeded = Vec::new();
    for relation in ah_local_db::SYNC_STATE_TABLES {
        let rows: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM public.{relation}"))
            .fetch_one(&admin)
            .await
            .expect("count");
        seeded.push(format!("{relation}={rows}"));
    }
    admin.close().await;
    log.record(format!("observed={observed:#?} seeded_after={seeded:?}"));

    let clean = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await;
    let clean_error = clean.as_ref().err().map(ToString::to_string);
    drop(clean);
    log.record(format!("clean_boot={clean_error:?}"));
    fixture.release().await;

    let mut expected = Vec::new();
    for relation in ah_local_db::SYNC_STATE_TABLES {
        expected.push(format!(
            "{relation} reads a1=[\"a1\"] a2=[\"a2\"] b1=[\"b1\"] org-b-claiming-a1=[] \
             org-a-only=[] unsigned=[]"
        ));
        expected.push(format!(
            "{relation} writes as a1 insert for b1=rls-denied insert for a2=rls-denied \
             insert for org-b as a1=rls-denied give own row to a2=rls-denied update=ok:1 \
             delete=ok:1"
        ));
    }
    assert_eq!(
        observed, expected,
        "each member reaches its own sync state only, in its own organization"
    );
    assert!(
        seeded.iter().all(|count| count.ends_with("=3")),
        "every probe was rolled back: {seeded:?}"
    );
    assert_eq!(clean_error, None, "the converged posture must boot");
}

// ============================================================================
// Regression: an ABORTED fixture in THIS binary must not poison the cluster.
// ============================================================================

/// Prepare one complete fixture of this suite's shape — a private database,
/// the real one-shot migration, and the restricted logins — and return the
/// database URL.
///
/// This is the minimum that reproduces the cascade: the migration is what
/// issues `GRANT @CRYPTO_EXECUTOR@ TO @OWNER@`
/// (`platform/crates/ah-platform-api/src/schema/rls.sql:160`), and the login
/// preparation plus product policy convergence are what create the other five
/// cluster-global roles.
async fn prepare_private_database_fixture(admin_url: &str, dbname: &str, names: &PgNames) {
    let db_url = create_test_database(admin_url, dbname).await;
    let _ = prepare_hosted_database(&db_url, names).await;
}

/// `ah_crypto_executor` is deliberately cluster-global, and its posture audit
/// admits exactly ONE member: the owner currently under audit
/// (`platform/crates/ah-platform-api/src/security.rs:1724-1794`, violation
/// `OrgContextPosture("shared crypto executor role privileges or membership
/// drifted")`). That makes teardown part of the security contract, not
/// housekeeping: a fixture that aborts before tearing down leaves its own owner
/// enrolled, and then EVERY later hosted test in the same cluster fails with
/// the same misleading error — one real bug presenting as many.
///
/// This binary used to tear down with a TRAILING CALL, so it had exactly that
/// exposure. This drives the cascade end to end for THIS binary's fixture
/// shape (isolation by private DATABASE, not by schema, so the database itself
/// is part of the leaked footprint). Fixture A runs the genuine one-shot
/// migration, proves the poison is really present, then PANICS instead of
/// tearing down — so only [`HostedFixture`]'s `Drop` can clean up. Fixture B
/// must then migrate cleanly and see itself as the sole member.
///
/// Ablation: with the guard reduced to a trailing call (or its `Drop` body
/// emptied), fixture A's seven roles survive, its owner stays in the shared
/// executor, its database survives, and fixture B's migration fails inside the
/// posture audit — i.e. every assertion below fails, in that order.
#[tokio::test(flavor = "multi_thread")]
async fn aborted_hosted_rls_fixture_does_not_poison_the_shared_crypto_executor() {
    use std::sync::{Arc, Mutex};

    let mut log = FailureLog::new("aborted-fixture-does-not-poison");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let admin = admin_pool(&admin_url).await;

    let aborted = PgNames::with_suffix(&uniq());
    let aborted_db = format!("rlsboot_aborted_{}", uniq());
    let aborted_roles =
        test_support::hosted_fixture_role_names(&aborted).expect("derive fixture role names");

    // Evidence the doomed fixture really established the shared-role state
    // before aborting. Without it, the post-abort absence assertions below
    // could pass vacuously against a fixture that never got set up.
    let evidence: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let abort_names = aborted.clone();
    let abort_url = admin_url.clone();
    let abort_db = aborted_db.clone();
    let abort_evidence = Arc::clone(&evidence);
    // Run the doomed fixture on its own OS thread with its own runtime. That
    // models a genuinely aborting test most faithfully — the panic unwinds the
    // whole fixture body, dropping the guard on the way out — and it keeps the
    // panic catchable here instead of failing THIS test.
    let aborting = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build the doomed fixture's runtime")
            .block_on(async move {
                let _fixture = guard_hosted_fixture(&abort_url, &abort_db, &abort_names);
                prepare_private_database_fixture(&abort_url, &abort_db, &abort_names).await;
                let observer = admin_pool(&abort_url).await;
                let members = test_support::shared_crypto_executor_members(&observer, &abort_names)
                    .await
                    .expect("read shared crypto executor membership");
                let roles = test_support::surviving_fixture_roles(
                    &observer,
                    &test_support::hosted_fixture_role_names(&abort_names)
                        .expect("derive fixture role names"),
                )
                .await
                .expect("probe fixture role survival");
                let database = test_support::fixture_database_exists(&observer, &abort_db)
                    .await
                    .expect("probe fixture database survival");
                observer.close().await;
                {
                    let mut evidence = abort_evidence.lock().expect("record abort evidence");
                    evidence.push(format!("pre_abort_crypto_members={members:?}"));
                    evidence.push(format!("pre_abort_roles={roles:?}"));
                    evidence.push(format!("pre_abort_database={database}"));
                }
                panic!("deliberate hosted RLS fixture abort");
            })
    });
    let payload = aborting.join().expect_err("the deliberate fixture abort must unwind");
    let abort_message = payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default();
    assert!(
        abort_message.contains("deliberate hosted RLS fixture abort"),
        "the fixture must abort on its deliberate panic, not on something else: \
         {abort_message:?}; log={}",
        log.path.display()
    );

    let recorded = evidence.lock().expect("read abort evidence").clone();
    for line in &recorded {
        log.record(line);
    }
    assert!(
        recorded
            .iter()
            .any(|line| line.starts_with("pre_abort_crypto_members=")
                && line.contains(&aborted.owner)),
        "the doomed fixture must really have enrolled its owner in the shared \
         crypto executor, otherwise this test proves nothing; evidence={recorded:?}; log={}",
        log.path.display()
    );
    assert!(
        recorded.iter().any(|line| line.starts_with("pre_abort_roles=")
            && aborted_roles.iter().all(|role| line.contains(role))),
        "the doomed fixture must really have created every cluster-global role; \
         evidence={recorded:?}; log={}",
        log.path.display()
    );
    assert!(
        recorded.contains(&"pre_abort_database=true".to_string()),
        "the doomed fixture must really have created its private database; \
         evidence={recorded:?}; log={}",
        log.path.display()
    );

    // The guard's `Drop` is the only teardown that ran. It must have left the
    // cluster exactly as it found it.
    let leaked_roles = test_support::surviving_fixture_roles(&admin, &aborted_roles)
        .await
        .expect("probe fixture role survival");
    log.record(format!("post_abort_leaked_roles={leaked_roles:?}"));
    assert!(
        leaked_roles.is_empty(),
        "an aborted fixture must not leak cluster-global roles: {leaked_roles:?}; log={}",
        log.path.display()
    );
    let members_after_abort = test_support::shared_crypto_executor_members(&admin, &aborted)
        .await
        .expect("read shared crypto executor membership");
    log.record(format!("post_abort_crypto_members={members_after_abort:?}"));
    assert!(
        !members_after_abort.contains(&aborted.owner),
        "an aborted fixture must not leave its owner in the cluster-global {executor}: \
         {members_after_abort:?}; log={}",
        log.path.display(),
        executor = aborted.crypto_executor,
    );
    let leaked_database = test_support::fixture_database_exists(&admin, &aborted_db)
        .await
        .expect("probe fixture database survival");
    log.record(format!("post_abort_database={leaked_database}"));
    assert!(
        !leaked_database,
        "an aborted fixture must not leak its private database `{aborted_db}`; log={}",
        log.path.display()
    );

    // The real consequence: the NEXT fixture of this shape boots. Before the
    // guard this failed inside the platform migration's posture audit with the
    // opaque `MigrationError::PlatformMigration`.
    let next = PgNames::with_suffix(&uniq());
    let next_db = format!("rlsboot_after_abort_{}", uniq());
    let mut next_fixture = guard_hosted_fixture(&admin_url, &next_db, &next);
    prepare_private_database_fixture(&admin_url, &next_db, &next).await;
    let members_after_next = test_support::shared_crypto_executor_members(&admin, &next)
        .await
        .expect("read shared crypto executor membership");
    log.record(format!(
        "next_fixture_crypto_members={members_after_next:?}"
    ));
    assert_eq!(
        members_after_next,
        vec![next.owner.clone()],
        "the shared crypto executor must admit exactly the current fixture owner; log={}",
        log.path.display()
    );

    next_fixture.release().await;
    let released = test_support::surviving_fixture_roles(
        &admin,
        &test_support::hosted_fixture_role_names(&next).expect("derive fixture role names"),
    )
    .await
    .expect("probe fixture role survival");
    assert!(
        released.is_empty(),
        "the explicit release path must drop every fixture role: {released:?}; log={}",
        log.path.display()
    );
    admin.close().await;
}

/// The public badge on the real-hosted plane (`specs/Public-Telemetry-Badges.md`
/// badge milestone M4, hosted serving; `specs/Hosted-Tenant-Isolation.md`
/// class B): `GET /api/v1/users/{handle}/telemetry-badge.json`, and
/// `GET /badges/users/{handle}/telemetry.svg` fetched as an image (the GitHub
/// image proxy's request), through the real hosted boot, its front door and
/// routes, with no credential. The
/// handle, settings, ledger and materialized rollup are read and written on
/// the badge service pool; alice's sessions are listed per organization —
/// those `user_memberships` (the platform's resolver) names and those her
/// ledger counts under — in that organization's signed request transaction,
/// where their durable events are read too. Alice's session in organization
/// A counts (tokens and its commit, which the materialization writes into
/// her ledger under A); her session in organization B, which she hides,
/// does not; bob's session in A is not hers. Neither public body names an
/// organization, fingerprint or commit, and an unknown handle is `404` on
/// both routes.
#[tokio::test]
async fn hosted_public_badge_reads_sessions_per_org_through_the_badge_service_pool() {
    use ah_badge_attribution::{CommitStats, RepoFingerprints, commit_events};
    use ah_domain_types::telemetry_badge::{TelemetryBadgeConfig, TelemetryBadgeVisibility};
    use ah_local_db::{BadgeLedgerStore, TelemetryBadgeConfigStore};
    use ah_rest_api_contract::telemetry_badge::TelemetryBadgeJson;

    let mut log = FailureLog::new("badge-hosted-public");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_badge_public_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs();
    let at = now - 600;
    let llm = |input: u64| badge_llm_event(input, at);
    let fingerprints = RepoFingerprints {
        repo: "a".repeat(64),
        project: "b".repeat(64),
    };
    let commit_sha = "1".repeat(40);
    let (org_a, org_b) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let admin = admin_pool(&db_url).await;
    for org in [&org_a, &org_b] {
        seed_badge_org(&admin, &names, org).await;
    }
    // Alice is an active member of both organizations (the platform catalog
    // `user_memberships` reads).
    sqlx::query(&format!(
        "INSERT INTO {}.users (id, email, name) VALUES ('alice', 'alice@example.test', 'Alice')",
        names.schema
    ))
    .execute(&admin)
    .await
    .expect("seed user");
    for org in [&org_a, &org_b] {
        sqlx::query(&format!(
            "INSERT INTO {}.org_members (id, org_id, user_id, role) \
             VALUES ($1, CAST($2 AS UUID), 'alice', 'operator')",
            names.schema
        ))
        .bind(format!("member-{org}"))
        .bind(org)
        .execute(&admin)
        .await
        .expect("seed membership");
    }
    // Sessions: alice's in A (tokens and a commit) and in B (tokens), bob's
    // in A (tokens). Each event goes into the durable log.
    let seeded = [
        (&org_a, "alice", 1_000_u64, true),
        (&org_b, "alice", 50, false),
        (&org_a, "bob", 70_000, false),
    ];
    for (index, (org, creator, tokens, with_commit)) in seeded.into_iter().enumerate() {
        let session = format!("badge-public-{index}-{}", uniq());
        let mut events = vec![llm(tokens)];
        if with_commit {
            events.extend(commit_events(
                &session,
                &fingerprints,
                &CommitStats {
                    sha: commit_sha.clone(),
                    parents: vec!["0".repeat(40)],
                    authored_at: "2026-11-01T08:00:00Z".to_string(),
                    committed_at: 0,
                    lines_added: 12,
                    lines_removed: 2,
                    doc_lines_delta: 0,
                    patch_id_sha256: Some("d".repeat(64)),
                    message_digest_sha256: None,
                },
                at,
            ));
        }
        seed_badge_session(&admin, org, creator, &session, &events).await;
    }
    production_session_read_posture(&admin, &names).await;
    admin.close().await;

    let server = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await
    .expect("hosted boot");
    let badge_pool = server.badge_store_pool();
    TelemetryBadgeConfigStore::new(&badge_pool)
        .save(
            "alice",
            &TelemetryBadgeConfig {
                enabled: true,
                handle: Some("alice".to_string()),
                visibility: TelemetryBadgeVisibility {
                    expose_token_counts: true,
                    expose_git_throughput: true,
                    expose_project_and_repo_counts: true,
                    ..TelemetryBadgeVisibility::default()
                },
                hidden_org_ids: vec![org_b.clone()],
                ..TelemetryBadgeConfig::default()
            },
        )
        .await
        .expect("save alice's settings on the badge pool");
    let bound = server.bind().await.expect("bind hosted server");
    let base_url = format!("http://{}", bound.local_addr());
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let response = reqwest::Client::new()
        .get(format!(
            "{base_url}/api/v1/users/alice/telemetry-badge.json"
        ))
        .send()
        .await
        .expect("public badge");
    let status = response.status().as_u16();
    let body = response.text().await.expect("body");
    let unknown = reqwest::Client::new()
        .get(format!(
            "{base_url}/api/v1/users/nobody/telemetry-badge.json"
        ))
        .send()
        .await
        .expect("unknown badge")
        .status()
        .as_u16();
    // The SVG badge, fetched the way the GitHub image proxy or a browser
    // `<img>` fetches it: no credential and an image `Accept`, so the front
    // door sees no session and no navigation.
    let svg_get = |handle: &'static str| {
        reqwest::Client::new()
            .get(format!("{base_url}/badges/users/{handle}/telemetry.svg"))
            .header(
                reqwest::header::ACCEPT,
                "image/avif,image/webp,image/svg+xml,image/*;q=0.8",
            )
            .send()
    };
    let svg_response = svg_get("alice").await.expect("public svg badge");
    let svg_status = svg_response.status().as_u16();
    let svg_type = svg_response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let svg = svg_response.text().await.expect("svg body");
    let svg_unknown = svg_get("nobody").await.expect("unknown svg badge").status().as_u16();
    let commits = BadgeLedgerStore::new(&badge_pool).commits("alice").await.expect("ledger");
    log.record(format!(
        "status={status} body={body} unknown={unknown} svg_status={svg_status} \
         svg_type={svg_type} svg_unknown={svg_unknown} commits={commits:?}"
    ));
    log.record(format!("svg={svg}"));
    // The serving task owns the server; wait for its abort so its pools are
    // closed before the fixture is released.
    serve.abort();
    let _ = serve.await;
    drop(badge_pool);
    fixture.release().await;

    assert_eq!(status, 200, "{body}");
    let badge: TelemetryBadgeJson = serde_json::from_str(&body).expect("badge json");
    let week = &badge.windows.days_7;
    assert_eq!(week.tokens_total, Some(1_000), "only alice's session in A");
    assert_eq!((week.commits, week.lines_added), (Some(1), Some(12)));
    assert_eq!(badge.active_repos, Some(1));
    assert_eq!(week.autonomous_sessions, None, "private");
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].org_id.as_deref(), Some(org_a.as_str()));
    for private in [
        &org_a,
        &org_b,
        &fingerprints.repo,
        &fingerprints.project,
        &commit_sha,
    ] {
        assert!(
            !body.contains(private.as_str()),
            "{private} in the public badge"
        );
        assert!(
            !svg.contains(private.as_str()),
            "{private} in the public SVG badge"
        );
    }
    assert_eq!(unknown, 404);
    assert_eq!(svg_status, 200, "{svg}");
    assert!(svg_type.starts_with("image/svg+xml"), "{svg_type}");
    assert!(svg.starts_with("<svg"), "{svg}");
    assert_eq!(svg_unknown, 404);
}

/// A provider-reported LLM request of `input_tokens` at `at` (Unix seconds):
/// the event a hosted badge test stores in a session's durable log so the
/// session counts tokens on its owner's badge.
fn badge_llm_event(input_tokens: u64, at: u64) -> ah_rest_api_contract::SessionEvent {
    use ah_rest_api_contract::{
        SessionEvent, SessionLlmRequestEvent, TokenUsage, TokenUsageSource,
    };
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"claude-opus".to_vec(),
        message_count: 1,
        response_summary: Vec::new(),
        has_tool_calls: false,
        usage: Some(
            TokenUsage {
                source: TokenUsageSource::ProviderReported,
                input_tokens: Some(input_tokens),
                output_tokens: Some(0),
                input_cached_tokens: Some(0),
                ..TokenUsage::default()
            }
            .into(),
        ),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: at,
        capture: None,
    })
}

/// Seed organization `org` (active) in both the product (`public`) and the
/// platform catalog of `names`, as the hosted badge tests need it.
async fn seed_badge_org(admin: &AnyPool, names: &PgNames, org: &str) {
    let slug = format!("badge-{org}");
    for schema in ["public", names.schema.as_str()] {
        sqlx::query(&format!(
            "INSERT INTO {schema}.orgs (id, name, slug, status) \
             VALUES (CAST($1 AS UUID), $2, $2, 'active')"
        ))
        .bind(org)
        .bind(&slug)
        .execute(admin)
        .await
        .unwrap_or_else(|error| panic!("seed {schema}.orgs: {error}"));
    }
}

/// Seed a completed session `session` of a task `creator` created in `org`,
/// with `events` in its durable log, as the recording routes store them.
async fn seed_badge_session(
    admin: &AnyPool,
    org: &str,
    creator: &str,
    session: &str,
    events: &[ah_rest_api_contract::SessionEvent],
) {
    let task = format!("task-{session}");
    sqlx::query(
        "INSERT INTO public.tasks (id, org_id, prompt, status, created_by_user_id) \
         VALUES ($1, CAST($2 AS UUID), 'badge', 'running', $3)",
    )
    .bind(&task)
    .bind(org)
    .bind(creator)
    .execute(admin)
    .await
    .expect("seed task");
    sqlx::query(
        "INSERT INTO public.sessions (id, org_id, task_id, status, started_at) \
         VALUES ($1, CAST($2 AS UUID), $3, 'completed', NOW())",
    )
    .bind(session)
    .bind(org)
    .bind(&task)
    .execute(admin)
    .await
    .expect("seed session");
    for (seq, event) in events.iter().enumerate() {
        sqlx::query(
            "INSERT INTO public.session_events (session_id, seq, kind, payload, created_at) \
             VALUES ($1, $2, 'event', $3, '2026-11-15T00:00:00Z')",
        )
        .bind(session)
        .bind(i32::try_from(seq + 1).expect("seq"))
        .bind(serde_json::to_string(event).expect("event json"))
        .execute(admin)
        .await
        .expect("seed event");
    }
}

/// Production keeps the product and platform catalogs in one schema, where
/// the platform migration grants the request login the product relations and
/// puts `sessions` and `tasks` under the tenant floor (`ah-platform-api`
/// `schema/rls.sql`); `session_events` carries no organization and is reached
/// through an authorized session. These fixtures keep the platform catalog in
/// its own schema, so reproduce that posture on the three relations the badge
/// read touches, with the platform's own policy text.
async fn production_session_read_posture(admin: &AnyPool, names: &PgNames) {
    for table in ["sessions", "tasks"] {
        sqlx::raw_sql(&format!(
            "GRANT SELECT ON TABLE public.{table} TO {request}; \
             ALTER TABLE public.{table} ENABLE ROW LEVEL SECURITY; \
             ALTER TABLE public.{table} FORCE ROW LEVEL SECURITY; \
             DROP POLICY IF EXISTS ah_tenant_isolation ON public.{table}; \
             CREATE POLICY ah_tenant_isolation ON public.{table} \
               USING (org_id::text = {sec}.current_org_id()) \
               WITH CHECK (org_id::text = {sec}.current_org_id());",
            request = names.request,
            sec = names.sec_schema,
        ))
        .execute(admin)
        .await
        .unwrap_or_else(|error| panic!("production request posture on {table}: {error}"));
    }
    sqlx::raw_sql(&format!(
        "GRANT SELECT ON TABLE public.session_events TO {};",
        names.request
    ))
    .execute(admin)
    .await
    .expect("production request grant on session_events");
}

/// A former member's sessions keep feeding their badge
/// (`specs/Public-Telemetry-Badges.md` § "Badge Scope Across Organizations",
/// badge milestone M9), on the real-hosted plane: the real hosted boot, its
/// public badge route, the badge service pool and the per-organization
/// signed request transactions, against PostgreSQL. Nothing is mocked.
///
/// Alice has sessions with tokens, and no ledger rows, in organization A.
/// While she is a member of A they count (the control). She then leaves A
/// (her `org_members` row is deleted, so `user_memberships` no longer names
/// it), and the next materialization still counts them. A then opts out of
/// badges and they stop counting; A opts back in and alice hides A instead,
/// and they stop counting again. The included-organizations list of her
/// badge settings shows A throughout, marked as a former membership once she
/// left.
///
/// Leaving an organization does not drop a materialized rollup (only a
/// policy change does), so the test drops alice's rollup before reading
/// again: it stands in for the next 5-minute bucket.
#[tokio::test]
async fn test_badge_keeps_a_former_members_sessions() {
    use ah_domain_types::telemetry_badge::{TelemetryBadgeConfig, TelemetryBadgeVisibility};
    use ah_local_db::{BadgeOrgSettingsStore, BadgeUserRollupStore, TelemetryBadgeConfigStore};
    use ah_rest_api_contract::telemetry_badge::TelemetryBadgeJson;

    let mut log = FailureLog::new("badge-former-member");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_badge_former_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs();
    let at = now - 600;
    let org_a = uuid::Uuid::new_v4().to_string();
    let admin = admin_pool(&db_url).await;
    seed_badge_org(&admin, &names, &org_a).await;
    sqlx::query(&format!(
        "INSERT INTO {}.users (id, email, name) VALUES ('alice', 'alice@example.test', 'Alice')",
        names.schema
    ))
    .execute(&admin)
    .await
    .expect("seed user");
    sqlx::query(&format!(
        "INSERT INTO {}.org_members (id, org_id, user_id, role) \
         VALUES ('member-alice-a', CAST($1 AS UUID), 'alice', 'operator')",
        names.schema
    ))
    .bind(&org_a)
    .execute(&admin)
    .await
    .expect("seed alice's membership of A");
    // Two sessions of alice in A, tokens only: no commit or request, so
    // nothing in her ledger names A.
    for (index, tokens) in [600_u64, 400].into_iter().enumerate() {
        let session = format!("badge-former-{index}-{}", uniq());
        seed_badge_session(
            &admin,
            &org_a,
            "alice",
            &session,
            &[badge_llm_event(tokens, at)],
        )
        .await;
    }
    production_session_read_posture(&admin, &names).await;

    let server = Server::new(hosted_config(
        &serving_url,
        &worker_url,
        &maintenance_url,
        &names,
    ))
    .await
    .expect("hosted boot");
    let badge_pool = server.badge_store_pool();
    let inclusions = server.badge_org_inclusions_reader();
    let settings = |hidden_org_ids: Vec<String>| TelemetryBadgeConfig {
        enabled: true,
        handle: Some("alice".to_string()),
        visibility: TelemetryBadgeVisibility {
            expose_token_counts: true,
            ..TelemetryBadgeVisibility::default()
        },
        hidden_org_ids,
        ..TelemetryBadgeConfig::default()
    };
    let configs = TelemetryBadgeConfigStore::new(&badge_pool);
    configs
        .save("alice", &settings(Vec::new()))
        .await
        .expect("save alice's settings");
    let bound = server.bind().await.expect("bind hosted server");
    let base_url = format!("http://{}", bound.local_addr());
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    // Alice's public badge as the unauthenticated JSON route serves it: the
    // status and the 7-day token total.
    let tokens = |step: &'static str| {
        let url = format!("{base_url}/api/v1/users/alice/telemetry-badge.json");
        async move {
            let response = reqwest::Client::new().get(url).send().await.expect(step);
            let status = response.status().as_u16();
            let body = response.text().await.expect("body");
            let badge = serde_json::from_str::<TelemetryBadgeJson>(&body).ok();
            (
                step,
                status,
                badge.and_then(|badge| badge.windows.days_7.tokens_total),
                body,
            )
        }
    };
    let rollups = BadgeUserRollupStore::new(&badge_pool);
    let opt_outs = BadgeOrgSettingsStore::new(&badge_pool);
    let mut observed = Vec::new();

    // A's row of the included-organizations list:
    // `(opted_out, hidden, former_member)`.
    let listed_a = || {
        let (inclusions, org_a) = (&inclusions, &org_a);
        async move {
            let listed = inclusions.read("alice").await.expect("alice's organizations");
            let row = listed
                .iter()
                .find(|entry| entry.org_id == *org_a)
                .map(|entry| (entry.opted_out, entry.hidden, entry.former_member));
            (listed.len(), row)
        }
    };
    let mut listed = Vec::new();

    // Control: a member of A.
    observed.push(tokens("member").await);
    listed.push(("member", listed_a().await));
    // Alice leaves A.
    sqlx::query(&format!(
        "DELETE FROM {}.org_members WHERE user_id = 'alice' AND org_id = CAST($1 AS UUID)",
        names.schema
    ))
    .bind(&org_a)
    .execute(&admin)
    .await
    .expect("alice leaves A");
    let memberships: i64 = sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM {}.org_members WHERE user_id = 'alice'",
        names.schema
    ))
    .fetch_one(&admin)
    .await
    .expect("alice's memberships");
    rollups.invalidate("alice").await.expect("next bucket");
    observed.push(tokens("former member").await);
    listed.push(("former member", listed_a().await));
    // A opts out: none of its sessions feeds any badge.
    opt_outs.save(&org_a, true).await.expect("A opts out");
    observed.push(tokens("A opted out").await);
    // A opts back in, and alice hides A instead.
    opt_outs.save(&org_a, false).await.expect("A opts back in");
    observed.push(tokens("A opted back in").await);
    configs
        .save("alice", &settings(vec![org_a.clone()]))
        .await
        .expect("alice hides A");
    observed.push(tokens("A hidden by alice").await);
    listed.push(("A hidden by alice", listed_a().await));

    log.record(format!("memberships after leaving={memberships}"));
    for (step, status, tokens, body) in &observed {
        log.record(format!(
            "{step}: status={status} tokens={tokens:?} body={body}"
        ));
    }
    log.record(format!("included organizations: {listed:?}"));
    serve.abort();
    let _ = serve.await;
    admin.close().await;
    drop(inclusions);
    drop(badge_pool);
    fixture.release().await;

    assert_eq!(memberships, 0, "alice is no longer a member of A");
    let summary: Vec<(&str, u16, Option<u64>)> = observed
        .iter()
        .map(|(step, status, tokens, _)| (*step, *status, *tokens))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("member", 200, Some(1_000)),
            ("former member", 200, Some(1_000)),
            ("A opted out", 200, Some(0)),
            ("A opted back in", 200, Some(1_000)),
            ("A hidden by alice", 200, Some(0)),
        ],
        "log={}",
        log.path.display()
    );
    assert_eq!(
        listed,
        vec![
            ("member", (1, Some((false, false, false)))),
            ("former member", (1, Some((false, false, true)))),
            ("A hidden by alice", (1, Some((false, true, true)))),
        ],
        "log={}",
        log.path.display()
    );
}

/// The GitHub-Channel tables a single-owner hub keeps on PostgreSQL (FHA-M4,
/// migration `20261204000100_github_channel_postgres_stores`) are served by no
/// hosted path, and ah-migrate converges them so none can reach them:
/// `chat_project_bindings` takes the forced tenant floor on `org_id` with no
/// serving authority (`UNSERVED_TENANT_TABLES`), and `chat_webhook_deliveries`,
/// which has no tenant column, keeps no grantee but its owner
/// (`UNSERVED_TENANTLESS_TABLES`).
///
/// Proved here:
///
/// * the request login, signed for an organization or not, is refused a
///   SELECT, INSERT, UPDATE and DELETE on both ("permission denied"), even
///   after it held DML on them: production keeps the product and platform
///   catalogs in one schema, where the platform migration grants the request
///   role DML on every table, while this fixture keeps them apart. So the
///   test grants that DML itself and migrates again, and the convergence pass
///   must take it back;
/// * the real hosted boot accepts the converged posture, and refuses, naming
///   the relation, a request grant on either table, a PUBLIC grant and a
///   column-only grant on the tenant-less one; the reverted catalog boots
///   again.
#[tokio::test]
async fn hosted_github_channel_tables_are_unserved() {
    let mut log = FailureLog::new("github-channel-tables-unserved");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_github_channel_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;

    // What the platform migration's schema-wide grant does in production,
    // where product and platform share one schema; the next migration's
    // convergence must revoke it.
    let admin = admin_pool(&db_url).await;
    sqlx::raw_sql(&format!(
        "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE public.chat_project_bindings, \
           public.chat_webhook_deliveries TO {request}",
        request = names.request
    ))
    .execute(&admin)
    .await
    .expect("grant the request role DML, as the shared-schema platform pass does");
    admin.close().await;
    run_migration(MigrationConfig {
        migration_database_url: db_url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("migrate again: convergence takes the grant back");

    let org = uuid::Uuid::new_v4().to_string();
    // (table, statements the request login must be refused)
    let tables = [
        (
            "chat_project_bindings",
            [
                "SELECT count(*) FROM public.chat_project_bindings".to_string(),
                format!(
                    "INSERT INTO public.chat_project_bindings (channel_type, \
                       platform_project_id, org_id, workspace_id, bound_by_ah_user_id, bound_at) \
                     VALUES ('github', 'forged', '{org}', 'w', 'u', '0')"
                ),
                "UPDATE public.chat_project_bindings SET revoked_at = '0'".to_string(),
                "DELETE FROM public.chat_project_bindings".to_string(),
            ],
        ),
        (
            "chat_webhook_deliveries",
            [
                "SELECT count(*) FROM public.chat_webhook_deliveries".to_string(),
                "INSERT INTO public.chat_webhook_deliveries (delivery_id, channel_type, \
                   received_at) VALUES ('forged', 'github', '0')"
                    .to_string(),
                "UPDATE public.chat_webhook_deliveries SET event_type = 'x'".to_string(),
                "DELETE FROM public.chat_webhook_deliveries".to_string(),
            ],
        ),
    ];
    let signer = test_support::org_context_signer_for_names(&names);
    ensure_drivers();
    let request = AnyPoolOptions::new()
        .max_connections(1)
        .connect(&serving_url)
        .await
        .expect("request login");
    let mut reached = Vec::new();
    for (table, statements) in &tables {
        for statement in statements {
            for signed in [true, false] {
                let mut transaction = request.begin().await.expect("begin request probe");
                if signed {
                    ah_platform_api::security::set_org_context(&mut transaction, &signer, &org)
                        .await
                        .expect("sign the request transaction");
                }
                let outcome = sqlx::query(statement).execute(&mut *transaction).await;
                transaction.rollback().await.expect("rollback");
                let verdict = match &outcome {
                    Err(error) if error.to_string().contains("permission denied") => None,
                    Err(error) => Some(format!("error: {error}")),
                    Ok(done) => Some(format!("ok: {} rows", done.rows_affected())),
                };
                log.record(format!(
                    "{table} signed={signed} `{statement}` -> {verdict:?}"
                ));
                if let Some(verdict) = verdict {
                    reached.push(format!(
                        "{table} (signed={signed}) `{statement}`: {verdict}"
                    ));
                }
            }
        }
    }
    request.close().await;

    let config = || hosted_config(&serving_url, &worker_url, &maintenance_url, &names);
    let clean = Server::new(config()).await;
    let clean_error = clean.as_ref().err().map(ToString::to_string);
    drop(clean);
    log.record(format!("clean_boot_result={clean_error:?}"));

    // (relation, drift, exact revert, what the refusal names)
    let request_role = &names.request;
    let drifts = [
        (
            "chat_project_bindings",
            format!("GRANT SELECT ON TABLE public.chat_project_bindings TO {request_role}"),
            format!("REVOKE SELECT ON TABLE public.chat_project_bindings FROM {request_role}"),
            "no-request-access tenant relation `chat_project_bindings`",
        ),
        (
            "chat_webhook_deliveries",
            format!("GRANT INSERT ON TABLE public.chat_webhook_deliveries TO {request_role}"),
            format!("REVOKE INSERT ON TABLE public.chat_webhook_deliveries FROM {request_role}"),
            "real-hosted `chat_webhook_deliveries` posture is unsafe",
        ),
        (
            "chat_webhook_deliveries",
            "GRANT SELECT ON TABLE public.chat_webhook_deliveries TO PUBLIC".to_string(),
            "REVOKE SELECT ON TABLE public.chat_webhook_deliveries FROM PUBLIC".to_string(),
            "real-hosted `chat_webhook_deliveries` posture is unsafe",
        ),
        (
            "chat_webhook_deliveries",
            format!(
                "GRANT SELECT (delivery_id) ON TABLE public.chat_webhook_deliveries \
                 TO {request_role}"
            ),
            format!(
                "REVOKE SELECT (delivery_id) ON TABLE public.chat_webhook_deliveries \
                 FROM {request_role}"
            ),
            "real-hosted `chat_webhook_deliveries` posture is unsafe",
        ),
    ];
    let mut refusals = Vec::new();
    for (table, drift, revert, named) in &drifts {
        let admin = admin_pool(&db_url).await;
        sqlx::raw_sql(drift)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("seed drift on {table}: {error}"));
        let result = Server::new(config()).await;
        let error = result.as_ref().err().map(ToString::to_string);
        drop(result);
        log.record(format!("drift={drift} boot_result={error:?}"));
        sqlx::raw_sql(revert)
            .execute(&admin)
            .await
            .unwrap_or_else(|error| panic!("revert drift on {table}: {error}"));
        admin.close().await;
        refusals.push((drift.clone(), *named, error));
    }
    let restored = Server::new(config()).await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!("restored_boot_result={restored_error:?}"));
    fixture.release().await;

    assert!(
        reached.is_empty(),
        "the request login reached a GitHub-Channel table: {reached:#?}"
    );
    assert_eq!(clean_error, None, "the converged posture must boot");
    for (drift, named, error) in refusals {
        let error = error.unwrap_or_else(|| panic!("drift `{drift}` must refuse hosted startup"));
        assert!(
            error.contains(named) && error.contains("refusing production startup"),
            "the refusal for `{drift}` must name `{named}`: {error}"
        );
    }
    assert_eq!(restored_error, None, "the reverted catalog must boot");
}

/// The Delegated Agent Layer's relations a single-owner hub keeps on
/// PostgreSQL (FHA-M4, migration `20261204100100_delegated_agent_postgres_stores`)
/// are served by no hosted path. ah-migrate puts all seven under the forced
/// tenant floor on `org_id` with no serving authority
/// (`UNSERVED_TENANT_TABLES`); the sessions, the audit log and the pending
/// drafts carry their agent's organization for that floor.
///
/// Proved here, on the three child relations, with two organizations' audit
/// rows seeded:
///
/// * the request login, signed or not, is refused a SELECT, INSERT, UPDATE
///   and DELETE on each ("permission denied"), even after the shared-schema
///   platform grant that production has (granted here, then migrated away);
/// * the floor is real, not only the missing grant: with a transient request
///   grant inside a rolled-back transaction, a request signed for B sees only
///   B's audit row, cannot write one for A, and an unsigned one sees nothing;
/// * the real hosted boot refuses, naming the relation, a request grant on a
///   child relation; the reverted catalog boots again.
#[tokio::test]
async fn hosted_delegated_agent_tables_are_unserved_and_tenant_floored() {
    let mut log = FailureLog::new("delegated-agent-tables-unserved");
    let admin_url = admin_postgres_url().expect(
        "DATABASE_URL must name the real ephemeral PostgreSQL from `just \
         test-hosted-serving-split-pg`; refusing a vacuous pass",
    );
    let dbname = format!("rlsboot_delegated_agents_{}", uniq());
    let db_url = create_test_database(&admin_url, &dbname).await;
    let names = PgNames::with_suffix(&uniq());
    let mut fixture = guard_hosted_fixture(&admin_url, &dbname, &names);
    let (serving_url, worker_url, maintenance_url) = prepare_hosted_database(&db_url, &names).await;
    let children = [
        "delegated_agent_sessions",
        "delegated_agent_audit_log",
        "delegated_agent_pending_drafts",
    ];

    // Production's shared-schema platform grant; the next migration's
    // convergence must take it back.
    let admin = admin_pool(&db_url).await;
    sqlx::raw_sql(&format!(
        "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE {} TO {request}",
        children.map(|table| format!("public.{table}")).join(", "),
        request = names.request
    ))
    .execute(&admin)
    .await
    .expect("grant the request role DML, as the shared-schema platform pass does");
    run_migration(MigrationConfig {
        migration_database_url: db_url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("migrate again: convergence takes the grant back");

    // One audit row per organization, written as the database owner would.
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    for org in [&org_a, &org_b] {
        sqlx::query(
            "INSERT INTO public.delegated_agent_audit_log \
               (delegated_agent_id, ts, kind, payload, org_id) \
             VALUES ($1, '2026-12-03T00:00:00Z', 'inbound', $2, $3)",
        )
        .bind(format!("agent-{org}"))
        .bind(b"{}".to_vec())
        .bind(org)
        .execute(&admin)
        .await
        .expect("seed an audit row");
    }

    let signer = test_support::org_context_signer_for_names(&names);
    ensure_drivers();
    let request = AnyPoolOptions::new()
        .max_connections(1)
        .connect(&serving_url)
        .await
        .expect("request login");
    let mut reached = Vec::new();
    for table in children {
        for statement in [
            format!("SELECT count(*) FROM public.{table}"),
            format!("UPDATE public.{table} SET org_id = org_id"),
            format!("DELETE FROM public.{table}"),
        ] {
            for signed in [true, false] {
                let mut transaction = request.begin().await.expect("begin request probe");
                if signed {
                    ah_platform_api::security::set_org_context(&mut transaction, &signer, &org_b)
                        .await
                        .expect("sign for organization B");
                }
                let outcome = sqlx::query(&statement).execute(&mut *transaction).await;
                transaction.rollback().await.expect("rollback");
                log.record(format!(
                    "{table} signed={signed} `{statement}` -> {outcome:?}"
                ));
                match outcome {
                    Err(error) if error.to_string().contains("permission denied") => {}
                    other => {
                        reached.push(format!("{table} signed={signed} `{statement}`: {other:?}"))
                    }
                }
            }
        }
    }
    request.close().await;

    // The floor beneath the missing grant, on the audit log.
    let mut floor = Vec::new();
    for (name, signed, statement) in [
        (
            "signed-b select",
            true,
            "SELECT delegated_agent_id FROM public.delegated_agent_audit_log",
        ),
        (
            "unsigned select",
            false,
            "SELECT delegated_agent_id FROM public.delegated_agent_audit_log",
        ),
    ] {
        let mut transaction = admin.begin().await.expect("begin floor probe");
        sqlx::raw_sql(&format!(
            "GRANT SELECT, INSERT ON TABLE public.delegated_agent_audit_log TO {request}; \
             GRANT USAGE ON SEQUENCE public.delegated_agent_audit_log_id_seq TO {request}; \
             SET LOCAL ROLE {request}",
            request = names.request
        ))
        .execute(&mut *transaction)
        .await
        .expect("transient request grant");
        if signed {
            ah_platform_api::security::set_org_context(&mut transaction, &signer, &org_b)
                .await
                .expect("sign the probe for organization B");
        }
        let seen: Vec<String> = sqlx::query_scalar(statement)
            .fetch_all(&mut *transaction)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let forged = if signed {
            let insert = sqlx::query(
                "INSERT INTO public.delegated_agent_audit_log \
                   (delegated_agent_id, ts, kind, payload, org_id) \
                 VALUES ('forged', '0', 'inbound', '\\x7b7d', $1)",
            )
            .bind(&org_a)
            .execute(&mut *transaction)
            .await;
            Some(insert.is_err())
        } else {
            None
        };
        transaction.rollback().await.expect("rollback floor probe");
        floor.push((name, seen, forged));
    }
    admin.close().await;
    log.record(format!("floor={floor:?}"));

    let config = || hosted_config(&serving_url, &worker_url, &maintenance_url, &names);
    let clean = Server::new(config()).await;
    let clean_error = clean.as_ref().err().map(ToString::to_string);
    drop(clean);
    let drift = format!(
        "GRANT SELECT ON TABLE public.delegated_agent_audit_log TO {}",
        names.request
    );
    let revert = format!(
        "REVOKE SELECT ON TABLE public.delegated_agent_audit_log FROM {}",
        names.request
    );
    let admin = admin_pool(&db_url).await;
    sqlx::raw_sql(&drift).execute(&admin).await.expect("seed the drift");
    let drifted = Server::new(config()).await;
    let drift_error = drifted.as_ref().err().map(ToString::to_string);
    drop(drifted);
    sqlx::raw_sql(&revert).execute(&admin).await.expect("revert the drift");
    admin.close().await;
    let restored = Server::new(config()).await;
    let restored_error = restored.as_ref().err().map(ToString::to_string);
    drop(restored);
    log.record(format!(
        "clean={clean_error:?} drift={drift_error:?} restored={restored_error:?}"
    ));
    fixture.release().await;

    assert!(
        reached.is_empty(),
        "the request login reached a child relation: {reached:#?}"
    );
    let b_label = format!("agent-{org_b}");
    assert_eq!(
        floor[0].1,
        vec![b_label],
        "signed for B, the floor shows B's row only"
    );
    assert_eq!(
        floor[0].2,
        Some(true),
        "signed for B, a row for A is refused"
    );
    assert!(floor[1].1.is_empty(), "unsigned, the floor shows nothing");
    assert_eq!(clean_error, None, "the converged posture must boot");
    let drift_error =
        drift_error.expect("a request grant on the audit log must refuse hosted startup");
    assert!(
        drift_error.contains("no-request-access tenant relation `delegated_agent_audit_log`"),
        "the refusal names the relation: {drift_error}"
    );
    assert_eq!(restored_error, None, "the reverted catalog must boot");
}
