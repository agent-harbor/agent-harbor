// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mandatory production-constructor and real-router proof for hosted Admin API
//! and WebUI portal authority.
//!
//! The test logs in as the platform's restricted request role, passes the exact
//! in-memory signer to [`AdminApiState::for_database`], and drives the same Axum
//! handlers the hosted binary mounts. It proves tenant, quota, usage, API-key,
//! support, and audit SQL stays inside signed organization transactions. Raw,
//! unsigned, forged, and cross-org access all fail closed. Cross-org admin
//! operations remain explicitly unavailable until a separately typed global
//! maintenance/write authority is provisioned.

use crate::{
    AdminApiError, AdminApiState, AdminAuthConfig, HostedApiKeyCredentialResolver,
    PortalAuthConfig,
    audit::insert_audit_event_on,
    create_admin_router_with_auth, create_portal_router_with_auth,
    portal::{
        auth::{resolve_api_key_credential, validate_and_stamp_api_key},
        models::{CreateSupportTicketRequest, SupportTicketCategory, SupportTicketPriority},
        support::persist_support_ticket_on_with_candidates,
    },
};
use ah_local_db::{AuditEventType, CreateAuditEventParams, Database, FsOperation, PoolConfig};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::security::OrgContextSigner;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::any::AnyPoolOptions;
use sqlx::postgres::PgPoolOptions;
use sqlx::{AnyPool, Row};
use std::{
    fs::{File, metadata},
    io::Write,
    path::PathBuf,
    sync::Arc,
};
use tower::ServiceExt as _;

const ADMIN_TOKEN: &str = "request-role-admin-token";
const SESSION_A: &str = "request-role-session-a";
const SESSION_B: &str = "request-role-session-b";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-admin-api-{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: &str) {
        writeln!(self.file, "{message}").expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Ok(meta) = metadata(&self.path) {
                tracing::info!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    meta.len()
                );
            } else {
                tracing::info!("test log available at {}", self.path.display());
            }
        }
    }
}

fn required_postgres_url() -> String {
    std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| url.starts_with("postgres://") || url.starts_with("postgresql://"))
        .unwrap_or_else(|| {
            panic!(
                "DATABASE_URL must name the real ephemeral PostgreSQL used by the canonical \
                 hosted-admin target; refusing a skipped request-role proof"
            )
        })
}

fn database_url(admin_url: &str, database: &str) -> String {
    let mut url = url::Url::parse(admin_url).expect("valid PostgreSQL admin URL");
    url.set_path(&format!("/{database}"));
    url.set_query(None);
    url.to_string()
}

fn role_url(database_url: &str, role: &str, password: &str) -> String {
    let mut url = url::Url::parse(database_url).expect("valid PostgreSQL database URL");
    url.set_username(role).expect("set PostgreSQL test role");
    url.set_password(Some(password)).expect("set PostgreSQL test password");
    url.to_string()
}

/// The fixture's names: the isolated [`PgNames::with_suffix`] derivation (so
/// the platform's release guard recognises and may drop every role) over the
/// private database's `public` schema.
fn shared_public_names(suffix: &str) -> PgNames {
    let mut names = PgNames::with_suffix(suffix);
    names.schema = "public".to_string();
    names
}

/// Where this suite's fixture guards write their release logs.
fn fixture_log_dir() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/admin")
}

/// Drops one extra database this test creates beside its fixture's own,
/// when the test returns or panics.
///
/// The second database is migrated with the fixture's roles, so while it exists
/// those roles own objects in it and the fixture's role release cannot drop
/// them. Declared after the [`HostedFixture`], it is dropped before the
/// fixture releases the roles.
struct ExtraDatabaseGuard {
    admin_url: String,
    name: String,
    dropped: bool,
}

impl ExtraDatabaseGuard {
    fn new(admin_url: &str, name: &str) -> Self {
        Self {
            admin_url: admin_url.to_string(),
            name: name.to_string(),
            dropped: false,
        }
    }

    /// Drop the database now, on the caller's runtime.
    async fn drop_now(&mut self) {
        self.dropped = true;
        drop_extra_database(&self.admin_url, &self.name)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
    }
}

async fn drop_extra_database(admin_url: &str, name: &str) -> Result<(), String> {
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(admin_url)
        .await
        .map_err(|error| format!("connect to drop database {name}: {error}"))?;
    // `WITH (FORCE)` terminates lingering backends first; see
    // https://www.postgresql.org/docs/current/sql-dropdatabase.html
    let outcome = sqlx::raw_sql(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .map(|_| ())
        .map_err(|error| format!("drop database {name}: {error}"));
    admin.close().await;
    outcome
}

impl Drop for ExtraDatabaseGuard {
    fn drop(&mut self) {
        if self.dropped {
            return;
        }
        self.dropped = true;
        let (admin_url, name) = (self.admin_url.clone(), self.name.clone());
        // `Drop` may run on a Tokio worker mid-unwind, where blocking on the
        // test's runtime is forbidden; use a private runtime on its own thread,
        // as `HostedFixture` does.
        let outcome = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| format!("build database-drop runtime: {error}"))?
                .block_on(drop_extra_database(&admin_url, &name))
        })
        .join()
        .unwrap_or_else(|_| Err("database-drop thread panicked".to_string()));
        if let Err(error) = outcome {
            // Only escalate on the clean path: panicking while unwinding aborts
            // and loses the original failure. The fixture's own release then
            // reports the roles it could not drop.
            assert!(std::thread::panicking(), "{error}");
        }
    }
}

async fn seed_org(pool: &AnyPool, org_id: &str, slug: &str) {
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status, plan) \
         VALUES ($1::uuid, $2, $3, 'active', 'team')",
    )
    .bind(org_id)
    .bind(format!("Request role {slug}"))
    .bind(slug)
    .execute(pool)
    .await
    .expect("seed organization through migration identity");
}

async fn seed_exact_api_key(
    pool: &AnyPool,
    key_id: &str,
    org_id: &str,
    secret: &str,
    expires_at: Option<&str>,
) {
    let key_hash = crate::api_keys::hash_api_key(secret).expect("hash exact test API key");
    let key_prefix = crate::api_keys::extract_key_prefix(secret);
    sqlx::query(
        "INSERT INTO api_keys \
         (id, org_id, description, key_prefix, key_hash, created_at, expires_at) \
         VALUES ($1, $2::uuid, 'resolver security fixture', $3, $4, \
                 '2026-09-11T00:00:00.000Z', $5)",
    )
    .bind(key_id)
    .bind(org_id)
    .bind(key_prefix)
    .bind(key_hash)
    .bind(expires_at)
    .execute(pool)
    .await
    .expect("seed exact API key through migration identity");
}

async fn assert_login_backends_closed(owner: &AnyPool, login: &str, context: &str) {
    // SQLx has already completed `Pool::close` before callers reach this
    // helper. PostgreSQL can nevertheless need a few scheduler turns to retire
    // the corresponding server process, especially after a failed
    // `after_connect` hook or while the single shared test server is busy.
    // Keep this as an exact catalog-observed zero requirement, with a bounded
    // deadline generous enough to measure server-side retirement rather than
    // host load.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let retained: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND usename = $1",
        )
        .bind(login)
        .fetch_one(owner)
        .await
        .expect("count resolver PostgreSQL backends");
        if retained == 0 {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            let backends: Vec<(i32, String, String, String, String)> = sqlx::query_as(
                "SELECT pid, state, coalesce(wait_event_type, ''), \
                        coalesce(wait_event, ''), query \
                 FROM pg_stat_activity \
                 WHERE datname = current_database() AND usename = $1 \
                 ORDER BY pid",
            )
            .bind(login)
            .fetch_all(owner)
            .await
            .expect("describe retained resolver PostgreSQL backends");
            panic!(
                "{context}: closed resolver pool retained {retained} PostgreSQL backend(s): \
                 {backends:?}"
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// The resolver's diagnosis of a `SET ROLE` the database refused.
const ROLE_SWITCH_REFUSED: &str = "the role switch was refused";

/// Connect a resolver the caller expects to be rejected.
///
/// A permanent rejection must fail once, not be retried by the pool until its
/// acquire timeout. This used to be checked with a 5-second wall-clock
/// deadline, which a correct rejection could outlast on a loaded host and was
/// then reported as a retry loop. It is checked by cause instead: a retried
/// rejection ends in the pool's timeout, which the resolver reports as such,
/// so no rejection here may carry that diagnosis. Callers whose principal is
/// refused at the role switch also assert [`ROLE_SWITCH_REFUSED`].
async fn connect_rejected_resolver(
    database_url: &str,
    names: PgNames,
    context: &str,
) -> Result<HostedApiKeyCredentialResolver, AdminApiError> {
    let outcome = HostedApiKeyCredentialResolver::connect(database_url, names).await;
    if let Err(error) = &outcome {
        assert!(
            !error.to_string().contains("timed out waiting for a connection"),
            "{context}: a permanent resolver rejection was retried until the pool timed out: {error}"
        );
    }
    outcome
}

fn admin_request() -> axum::http::request::Builder {
    Request::builder().header("authorization", format!("Bearer {ADMIN_TOKEN}"))
}

fn portal_request(token: &str) -> axum::http::request::Builder {
    Request::builder().header("authorization", format!("Bearer {token}"))
}

async fn response(app: &Router, request: Request<Body>) -> (StatusCode, String) {
    let response = app.clone().oneshot(request).await.expect("router response");
    let status = response.status();
    let body = response.into_body().collect().await.expect("response body").to_bytes();
    (status, String::from_utf8_lossy(&body).to_string())
}

async fn json_success(app: &Router, request: Request<Body>) -> Value {
    let (status, body) = response(app, request).await;
    assert!(
        status.is_success(),
        "expected success, got {status}: {body}"
    );
    serde_json::from_str(&body).expect("JSON response")
}

async fn json_error(app: &Router, request: Request<Body>, expected: StatusCode) -> Value {
    let (status, body) = response(app, request).await;
    assert_eq!(status, expected, "unexpected error response: {body}");
    serde_json::from_str(&body).expect("JSON error response")
}

async fn mint_admin_key(app: &Router, org_id: &str, description: &str) -> (String, String) {
    let created = json_success(
        app,
        admin_request()
            .method("POST")
            .uri(format!("/admin/tenants/{org_id}/api-keys"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "description": description }).to_string(),
            ))
            .expect("create API key request"),
    )
    .await;
    (
        created["id"].as_str().expect("key id").to_string(),
        created["key"].as_str().expect("one-time key").to_string(),
    )
}

#[tokio::test]
async fn registered_admin_tables_use_signed_request_role_transactions() {
    sqlx::any::install_default_drivers();
    let mut log = TestLog::new("registered_admin_tables_use_signed_request_role_transactions");
    let admin_url = required_postgres_url();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let database_name = format!("ahadmin_request_{suffix}");
    let url = database_url(&admin_url, &database_name);
    let names = shared_public_names(&suffix);
    // Releases the database and every cluster-global role, including the
    // owner's `ah_crypto_executor` membership, when the test returns or
    // panics. (A killed process runs no destructor; nothing in-process can
    // cover that.)
    let mut fixture = ah_platform_api::test_support::HostedFixture::with_database(
        &fixture_log_dir(),
        &admin_url,
        &database_name,
        &names,
    );

    let cluster_admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&admin_url)
        .await
        .expect("connect PostgreSQL cluster admin");
    sqlx::raw_sql(&format!("CREATE DATABASE {database_name}"))
        .execute(&cluster_admin)
        .await
        .expect("create isolated request-role database");

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: ah_platform_api::test_support::org_context_key_for_tests(),
        hosted_migrator: ah_platform_api::test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare product catalog and exact platform security layer");

    let owner = AnyPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect migration identity for test seeding");
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    let org_c = uuid::Uuid::new_v4().to_string();
    seed_org(&owner, &org_a, &format!("request-a-{suffix}")).await;
    seed_org(&owner, &org_b, &format!("request-b-{suffix}")).await;
    seed_org(&owner, &org_c, &format!("request-c-{suffix}")).await;

    let request_url =
        ah_platform_api::test_support::prepare_request_login(&owner, &url, &names).await;
    let maintenance_url =
        ah_platform_api::test_support::prepare_maintenance_login(&owner, &url, &names).await;
    let signer = ah_platform_api::test_support::org_context_signer_for_names(&names);
    let request_db = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
        .await
        .expect("connect as prepared request login");

    let identity = sqlx::query("SELECT session_user::text, current_user::text")
        .fetch_one(request_db.pool())
        .await
        .expect("read serving identity");
    let session_user: String = identity.get(0);
    let current_user: String = identity.get(1);
    assert_eq!(session_user, names.request);
    assert_eq!(current_user, names.request);
    assert_ne!(session_user, names.owner);
    let role = sqlx::query(
        "SELECT rolsuper, rolbypassrls, rolcreaterole FROM pg_roles WHERE rolname = $1",
    )
    .bind(&names.request)
    .fetch_one(&cluster_admin)
    .await
    .expect("inspect serving-role flags");
    assert!(!role.get::<bool, _>("rolsuper"));
    assert!(!role.get::<bool, _>("rolbypassrls"));
    assert!(!role.get::<bool, _>("rolcreaterole"));
    log.record(
        "session_user and current_user are the non-owner, non-superuser, non-bypass, non-createrole request role",
    );

    // The narrow resolver must reject every tempting privilege/cross-plane
    // substitute before its pool can be retained. Error text is checked against
    // sentinel passwords so constructor diagnostics cannot disclose DSNs.
    for (label, candidate_url) in [
        ("migration", url.clone()),
        ("request/reused", request_url.clone()),
    ] {
        let error = connect_rejected_resolver(&candidate_url, names.clone(), label)
            .await
            .expect_err(&format!(
                "{label} principal must not become resolver authority"
            ));
        assert!(
            matches!(error, AdminApiError::Configuration(_)),
            "{label} resolver rejection was not a configuration error"
        );
        if label == "request/reused" {
            assert!(
                error.to_string().contains(ROLE_SWITCH_REFUSED),
                "{label} must be refused at the role switch: {error}"
            );
        }
    }

    let directly_loginable_maintenance_password = "resolver-maintenance-password-SENTINEL";
    sqlx::raw_sql(&format!(
        "ALTER ROLE {} LOGIN PASSWORD '{directly_loginable_maintenance_password}'",
        names.maintenance
    ))
    .execute(&owner)
    .await
    .expect("make maintenance role directly loginable for negative proof");
    for (label, candidate_url) in [
        (
            "JIT login with a drifted LOGIN maintenance target",
            maintenance_url.clone(),
        ),
        (
            "direct maintenance login",
            role_url(
                &url,
                &names.maintenance,
                directly_loginable_maintenance_password,
            ),
        ),
    ] {
        let error = connect_rejected_resolver(&candidate_url, names.clone(), label)
            .await
            .expect_err(&format!("{label} must not become resolver authority"));
        assert!(
            matches!(&error, AdminApiError::Configuration(message)
                if message.contains("distinct safe JIT LOGIN")
                    && message.contains("NOLOGIN maintenance role")),
            "wrong {label} resolver rejection: {error}"
        );
        assert!(
            !error.to_string().contains(directly_loginable_maintenance_password),
            "{label} resolver rejection leaked its credential sentinel"
        );
    }
    sqlx::raw_sql(&format!("ALTER ROLE {} NOLOGIN", names.maintenance))
        .execute(&owner)
        .await
        .expect("restore exact maintenance NOLOGIN posture after negative proof");
    assert_login_backends_closed(
        &owner,
        &ah_platform_api::test_support::maintenance_login_name(&names),
        "drifted maintenance-role rejection through JIT login",
    )
    .await;
    assert_login_backends_closed(
        &owner,
        &names.maintenance,
        "direct maintenance-login rejection",
    )
    .await;

    let owner_password = "resolver-owner-password-SENTINEL";
    sqlx::raw_sql(&format!(
        "ALTER ROLE {} LOGIN PASSWORD '{owner_password}'",
        names.owner
    ))
    .execute(&owner)
    .await
    .expect("make isolated owner directly connectable for negative proof");
    let owner_error = connect_rejected_resolver(
        &role_url(&url, &names.owner, owner_password),
        names.clone(),
        "owner resolver rejection",
    )
    .await
    .expect_err("table owner must not become resolver authority");
    assert!(!owner_error.to_string().contains(owner_password));
    sqlx::raw_sql(&format!("ALTER ROLE {} NOLOGIN", names.owner))
        .execute(&owner)
        .await
        .expect("restore prepared owner NOLOGIN posture after negative proof");

    let worker_password = "resolver-worker-password-SENTINEL";
    sqlx::raw_sql(&format!(
        "ALTER ROLE {} LOGIN PASSWORD '{worker_password}'",
        names.worker
    ))
    .execute(&owner)
    .await
    .expect("make isolated worker directly connectable for negative proof");
    let worker_error = connect_rejected_resolver(
        &role_url(&url, &names.worker, worker_password),
        names.clone(),
        "worker resolver rejection",
    )
    .await
    .expect_err("worker must not become resolver authority");
    assert!(!worker_error.to_string().contains(worker_password));
    assert!(
        worker_error.to_string().contains(ROLE_SWITCH_REFUSED),
        "the worker must be refused at the role switch: {worker_error}"
    );

    let unsafe_login = format!("{}_unsafe", names.maintenance);
    let unsafe_password = "resolver-unsafe-password-SENTINEL";
    sqlx::raw_sql(&format!(
        "CREATE ROLE {unsafe_login} LOGIN CREATEROLE NOSUPERUSER NOBYPASSRLS \
         PASSWORD '{unsafe_password}'; GRANT {} TO {unsafe_login}",
        names.maintenance
    ))
    .execute(&owner)
    .await
    .expect("create unsafe maintenance-capable login");
    let unsafe_error = connect_rejected_resolver(
        &role_url(&url, &unsafe_login, unsafe_password),
        names.clone(),
        "privileged resolver rejection",
    )
    .await
    .expect_err("CREATEROLE login must not become resolver authority");
    assert!(unsafe_error.to_string().contains("CREATEROLE"));
    assert!(!unsafe_error.to_string().contains(unsafe_password));

    let cross_plane_login = format!("{}_cross_plane", names.maintenance);
    let cross_plane_password = "resolver-cross-plane-password-SENTINEL";
    sqlx::raw_sql(&format!(
        "CREATE ROLE {cross_plane_login} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE \
         PASSWORD '{cross_plane_password}'; \
         GRANT {} TO {cross_plane_login}; \
         GRANT {} TO {cross_plane_login}",
        names.maintenance, names.worker
    ))
    .execute(&owner)
    .await
    .expect("create cross-plane maintenance-capable login");
    let cross_plane_error = connect_rejected_resolver(
        &role_url(&url, &cross_plane_login, cross_plane_password),
        names.clone(),
        "cross-plane resolver rejection",
    )
    .await
    .expect_err("worker-reachable login must not become resolver authority");
    assert!(cross_plane_error.to_string().contains(&names.worker));
    assert!(!cross_plane_error.to_string().contains(cross_plane_password));
    // A failed `after_connect` role switch can report its client-side error just
    // before PostgreSQL retires that rejected backend. Synchronize against the
    // exact server catalog for every rejected login instead of accepting a
    // fixed delay or making this cleanup assertion timing-dependent.
    for (login, context) in [
        (&names.owner, "owner resolver rejection"),
        (&names.worker, "worker resolver rejection"),
        (&unsafe_login, "privileged resolver rejection"),
        (&cross_plane_login, "cross-plane resolver rejection"),
    ] {
        assert_login_backends_closed(&owner, login, context).await;
    }
    log.record(
        "resolver construction required a distinct safe JIT LOGIN over the exact NOLOGIN maintenance role and rejected migrator, owner, request/reused, direct-maintenance, worker, privileged, and cross-plane-reachable identities without leaking credential sentinels",
    );

    let local = Database::open_in_memory().await.expect("open local compatibility database");
    let local_probe = local.clone();
    assert!(matches!(
        AdminApiState::for_database(local, signer.clone(), names.clone()).await,
        Err(AdminApiError::Configuration(_))
    ));
    assert!(local_probe.pool().is_closed());
    log.record("the production constructor refuses SQLite; local mode remains explicit");

    let privileged_db = Database::connect_existing_postgres(&url, &PoolConfig::default())
        .await
        .expect("connect a migration-capable identity for constructor rejection");
    let privileged_probe = privileged_db.clone();
    let privileged_error =
        match AdminApiState::for_database(privileged_db, signer.clone(), names.clone()).await {
            Ok(_) => panic!("production state accepted a migration-capable PostgreSQL identity"),
            Err(error) => error,
        };
    assert!(
        matches!(&privileged_error, AdminApiError::Configuration(message)
            if message.contains("expected") && message.contains(&names.request)),
        "wrong constructor rejection: {privileged_error}"
    );
    assert!(privileged_probe.pool().is_closed());

    sqlx::query("ALTER TABLE audit_events DISABLE ROW LEVEL SECURITY")
        .execute(&owner)
        .await
        .expect("disable one hosted policy for negative startup proof");
    let catalog_reject_db =
        Database::connect_existing_postgres(&request_url, &PoolConfig::default())
            .await
            .expect("connect isolated request pool for catalog rejection");
    let catalog_reject_probe = catalog_reject_db.clone();
    let catalog_error =
        match AdminApiState::for_database(catalog_reject_db, signer.clone(), names.clone()).await {
            Ok(_) => panic!("production state accepted a catalog with audit RLS disabled"),
            Err(error) => error,
        };
    assert!(
        matches!(&catalog_error, AdminApiError::Configuration(message)
            if message.contains("audit_events")
                && message.contains("ROW LEVEL SECURITY")),
        "wrong catalog rejection: {catalog_error}"
    );
    assert!(catalog_reject_probe.pool().is_closed());

    let resolver_catalog_error =
        connect_rejected_resolver(&maintenance_url, names.clone(), "unsafe catalog rejection")
            .await
            .expect_err("resolver accepted a catalog with audit RLS disabled");
    assert!(
        matches!(&resolver_catalog_error, AdminApiError::Configuration(message)
            if message.contains("audit_events")
                && message.contains("ROW LEVEL SECURITY")),
        "wrong resolver catalog rejection: {resolver_catalog_error}"
    );
    assert_login_backends_closed(
        &owner,
        &ah_platform_api::test_support::maintenance_login_name(&names),
        "rejected resolver constructor",
    )
    .await;
    sqlx::query("ALTER TABLE audit_events ENABLE ROW LEVEL SECURITY")
        .execute(&owner)
        .await
        .expect("restore hosted audit RLS after negative startup proof");

    let wrong_signer = OrgContextSigner::new(&[0x5a; 32])
        .expect("construct wrong signer")
        .with_security_schema(&names.sec_schema)
        .expect("configure correct security schema for wrong signer");
    let wrong_signer_db = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
        .await
        .expect("connect isolated request pool for signer rejection");
    let wrong_signer_probe = wrong_signer_db.clone();
    let wrong_signer_error =
        match AdminApiState::for_database(wrong_signer_db, wrong_signer, names.clone()).await {
            Ok(_) => panic!("production state accepted the wrong organization-context signer"),
            Err(error) => error,
        };
    assert!(
        matches!(&wrong_signer_error, AdminApiError::Configuration(message)
            if message.contains("does not match the prepared database verifier")),
        "wrong signer rejection: {wrong_signer_error}"
    );
    assert!(wrong_signer_probe.pool().is_closed());

    // PgNames equality is necessary but not sufficient: independently prepared
    // databases can carry the same schema/role names. Prove the attachment
    // boundary rejects a resolver whose database-local catalog identity differs.
    let other_database_name = format!("ahadmin_resolver_other_{suffix}");
    let other_url = database_url(&admin_url, &other_database_name);
    let mut other_database = ExtraDatabaseGuard::new(&admin_url, &other_database_name);
    sqlx::raw_sql(&format!("CREATE DATABASE {other_database_name}"))
        .execute(&cluster_admin)
        .await
        .expect("create independently prepared resolver database");
    run_migration(MigrationConfig {
        migration_database_url: other_url.clone(),
        org_context_key: ah_platform_api::test_support::org_context_key_for_tests(),
        hosted_migrator: ah_platform_api::test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare a second catalog with the same role and schema names");
    let other_owner = AnyPoolOptions::new()
        .max_connections(2)
        .connect(&other_url)
        .await
        .expect("connect second catalog migration identity");
    // PostgreSQL roles are cluster-global. Reuse the already prepared safe JIT
    // login while selecting this independently migrated database; preparing it
    // again would only attempt to recreate the same LOGIN, not strengthen the
    // cross-database proof.
    let other_maintenance_url = database_url(&maintenance_url, &other_database_name);
    let doomed_request_db =
        Database::connect_existing_postgres(&request_url, &PoolConfig::default())
            .await
            .expect("connect request pool for failed resolver attachment");
    let doomed_state =
        AdminApiState::for_database(doomed_request_db.clone(), signer.clone(), names.clone())
            .await
            .expect("construct request state for failed resolver attachment");
    let doomed_resolver =
        HostedApiKeyCredentialResolver::connect(&other_maintenance_url, names.clone())
            .await
            .expect("construct resolver from independently prepared database");
    let doomed_resolver_probe = doomed_resolver.clone();
    let attach_error =
        match doomed_state.with_api_key_credential_resolver(doomed_resolver, &names).await {
            Ok(_) => panic!("resolver from another database identity was attached"),
            Err(error) => error,
        };
    assert!(attach_error.to_string().contains("database identity"));
    assert!(
        doomed_request_db.pool().is_closed(),
        "failed attachment did not close its consumed request pool"
    );
    assert!(
        doomed_resolver_probe.is_closed(),
        "failed attachment did not close its consumed resolver pool"
    );
    assert_login_backends_closed(
        &other_owner,
        &ah_platform_api::test_support::maintenance_login_name(&names),
        "failed resolver attachment",
    )
    .await;
    other_owner.close().await;
    other_database.drop_now().await;

    let state = Arc::new(
        AdminApiState::for_database(request_db.clone(), signer.clone(), names.clone())
            .await
            .expect("production state validates the direct request role, catalog, and signer"),
    );
    log.record(
        "production construction rejected SQLite, migration authority, catalog drift, and a wrong signer before router creation",
    );

    let mut unsigned = request_db.pool().begin().await.expect("begin unsigned request tx");
    let error = sqlx::query(
        "INSERT INTO audit_events \
         (org_id, timestamp, event_type, path, operation, pid, allowed) \
         VALUES ($1::uuid, 1, 'unsigned', '/', 'read', 1, true)",
    )
    .bind(&org_a)
    .execute(unsigned.as_mut())
    .await
    .expect_err("unsigned request role must not append an audit event");
    assert_eq!(
        error.as_database_error().and_then(|error| error.code()).as_deref(),
        Some("42501")
    );
    unsigned.rollback().await.expect("roll back unsigned request tx");

    let mut forged = request_db.pool().begin().await.expect("begin forged request tx");
    sqlx::query("SELECT set_config('ah.org_id', $1, true)")
        .bind(&org_a)
        .execute(forged.as_mut())
        .await
        .expect("set raw org GUC");
    sqlx::query("SELECT set_config('ah.org_context_mac', $1, true)")
        .bind("00".repeat(32))
        .execute(forged.as_mut())
        .await
        .expect("set forged MAC GUC");
    let error = sqlx::query(
        "INSERT INTO audit_events \
         (org_id, timestamp, event_type, path, operation, pid, allowed) \
         VALUES ($1::uuid, 2, 'forged', '/', 'read', 2, true)",
    );
    let error = error
        .bind(&org_a)
        .execute(forged.as_mut())
        .await
        .expect_err("raw GUC and forged MAC must not append an audit event");
    assert_eq!(
        error.as_database_error().and_then(|error| error.code()).as_deref(),
        Some("42501")
    );
    forged.rollback().await.expect("roll back forged request tx");
    log.record("unsigned and raw-GUC request-role audit writes were rejected by RLS");

    let admin_router = create_admin_router_with_auth(
        state.clone(),
        AdminAuthConfig::new([ADMIN_TOKEN]).expect("admin auth config"),
    );
    let portal_auth = PortalAuthConfig::new([
        (SESSION_A.to_string(), org_a.clone()),
        (SESSION_B.to_string(), org_b.clone()),
    ])
    .expect("portal session config")
    .with_api_keys();
    let app = admin_router.merge(create_portal_router_with_auth(state.clone(), portal_auth));

    // Force the audit half of a real handler to fail after its root-org update.
    // The response and owner-side postcondition prove the mutation and audit
    // share one transaction; a commit-before-audit implementation would leave
    // the new name behind.
    sqlx::raw_sql(&format!(
        "REVOKE INSERT ON audit_events FROM {}",
        names.request
    ))
    .execute(&owner)
    .await
    .expect("revoke audit INSERT for atomic rollback proof");
    let rollback_error = json_error(
        &app,
        admin_request()
            .method("PUT")
            .uri(format!("/admin/tenants/{org_a}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "name": "Must roll back with audit failure" }).to_string(),
            ))
            .expect("atomic rollback tenant update request"),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
    .await;
    assert_eq!(rollback_error["error"], "database_error");
    let unchanged_name: String = sqlx::query_scalar("SELECT name FROM orgs WHERE id = $1::uuid")
        .bind(&org_a)
        .fetch_one(&owner)
        .await
        .expect("read root-org state after forced audit failure");
    assert_eq!(unchanged_name, format!("Request role request-a-{suffix}"));
    sqlx::raw_sql(&format!(
        "GRANT INSERT ON audit_events TO {}",
        names.request
    ))
    .execute(&owner)
    .await
    .expect("restore audit INSERT after atomic rollback proof");
    log.record("a real tenant update rolled back when its same-transaction audit append failed");

    let detail = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!("/admin/tenants/{org_a}"))
            .body(Body::empty())
            .expect("admin tenant detail request"),
    )
    .await;
    assert_eq!(detail["id"], org_a);
    let updated = json_success(
        &app,
        admin_request()
            .method("PUT")
            .uri(format!("/admin/tenants/{org_a}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "name": "Signed org A" }).to_string()))
            .expect("admin tenant update request"),
    )
    .await;
    assert_eq!(updated["name"], "Signed org A");

    let (delete_status, delete_body) = response(
        &app,
        admin_request()
            .method("DELETE")
            .uri(format!("/admin/tenants/{org_c}"))
            .body(Body::empty())
            .expect("admin tenant delete request"),
    )
    .await;
    assert_eq!(delete_status, StatusCode::NO_CONTENT, "{delete_body}");
    assert!(
        delete_body.is_empty(),
        "204 response carried a body: {delete_body}"
    );
    let deleted_status: String = sqlx::query_scalar("SELECT status FROM orgs WHERE id = $1::uuid")
        .bind(&org_c)
        .fetch_one(&owner)
        .await
        .expect("read deleted root-org status");
    assert_eq!(deleted_status, "deleted");
    let delete_audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events \
         WHERE org_id = $1::uuid AND operation = 'delete_tenant'",
    )
    .bind(&org_c)
    .fetch_one(&owner)
    .await
    .expect("read delete audit postcondition");
    assert_eq!(delete_audits, 1);

    let quotas = json_success(
        &app,
        admin_request()
            .method("PUT")
            .uri(format!("/admin/tenants/{org_a}/quotas"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "max_requests_per_day": 123,
                    "max_storage_bytes": 456789,
                    "max_concurrent_sessions": 7,
                    "max_executors": 8
                })
                .to_string(),
            ))
            .expect("admin quota update request"),
    )
    .await;
    assert_eq!(quotas["max_requests_per_day"], 123);
    let read_quotas = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!("/admin/tenants/{org_a}/quotas"))
            .body(Body::empty())
            .expect("admin quota read request"),
    )
    .await;
    assert_eq!(read_quotas["max_executors"], 8);
    let usage = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!("/admin/tenants/{org_a}/usage"))
            .body(Body::empty())
            .expect("admin usage request"),
    )
    .await;
    assert_eq!(usage["org_id"], org_a);

    let (key_a_id, key_a) = mint_admin_key(&app, &org_a, "org A request-role key").await;
    let (key_b_id, _) = mint_admin_key(&app, &org_b, "org B request-role key").await;
    let admin_keys = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!("/admin/tenants/{org_a}/api-keys"))
            .body(Body::empty())
            .expect("admin API-key list request"),
    )
    .await;
    let admin_key_ids = admin_keys["keys"]
        .as_array()
        .expect("admin API-key list")
        .iter()
        .filter_map(|key| key["id"].as_str())
        .collect::<Vec<_>>();
    assert!(admin_key_ids.contains(&key_a_id.as_str()));
    assert!(!admin_key_ids.contains(&key_b_id.as_str()));

    let own_tenant = json_success(
        &app,
        portal_request(SESSION_A)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .expect("portal tenant request"),
    )
    .await;
    assert_eq!(own_tenant["id"], org_a);
    let portal_quotas = json_success(
        &app,
        portal_request(SESSION_A)
            .method("GET")
            .uri("/portal/quotas")
            .body(Body::empty())
            .expect("portal quota request"),
    )
    .await;
    assert_eq!(portal_quotas["max_executors"], 8);

    let portal_key = json_success(
        &app,
        portal_request(SESSION_A)
            .method("POST")
            .uri("/portal/api-keys")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "description": "portal key" }).to_string(),
            ))
            .expect("portal key create request"),
    )
    .await;
    assert!(portal_key["key"].as_str().is_some_and(|key| key.starts_with("ah_")));
    let portal_key_id = portal_key["id"].as_str().expect("portal key id").to_string();
    let portal_key_secret = portal_key["key"].as_str().expect("portal key secret").to_string();
    let own_keys = json_success(
        &app,
        portal_request(SESSION_A)
            .method("GET")
            .uri("/portal/api-keys")
            .body(Body::empty())
            .expect("portal key list request"),
    )
    .await;
    let own_key_ids = own_keys["keys"]
        .as_array()
        .expect("portal key list")
        .iter()
        .filter_map(|key| key["id"].as_str())
        .collect::<Vec<_>>();
    assert!(own_key_ids.contains(&key_a_id.as_str()));
    assert!(!own_key_ids.contains(&key_b_id.as_str()));

    let cross_revoke_error = json_error(
        &app,
        portal_request(SESSION_A)
            .method("DELETE")
            .uri(format!("/portal/api-keys/{key_b_id}"))
            .body(Body::empty())
            .expect("cross-org key revoke request"),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(cross_revoke_error["error"], "not_found");
    assert_eq!(cross_revoke_error["message"], "API key not found");
    assert!(!cross_revoke_error.to_string().contains(&key_b_id));
    assert!(!cross_revoke_error.to_string().contains(&org_b));
    let b_still_active: bool = sqlx::query_scalar(
        "SELECT revoked_at IS NULL FROM api_keys WHERE id = $1 AND org_id = $2::uuid",
    )
    .bind(&key_b_id)
    .bind(&org_b)
    .fetch_one(&owner)
    .await
    .expect("verify org B key remains active");
    assert!(b_still_active);

    let (revoke_status, revoke_body) = response(
        &app,
        portal_request(SESSION_A)
            .method("DELETE")
            .uri(format!("/portal/api-keys/{portal_key_id}"))
            .body(Body::empty())
            .expect("same-org portal key revoke request"),
    )
    .await;
    assert_eq!(revoke_status, StatusCode::NO_CONTENT, "{revoke_body}");
    assert!(
        revoke_body.is_empty(),
        "204 response carried a body: {revoke_body}"
    );
    let portal_key_revoked: bool = sqlx::query_scalar(
        "SELECT revoked_at IS NOT NULL FROM api_keys WHERE id = $1 AND org_id = $2::uuid",
    )
    .bind(&portal_key_id)
    .bind(&org_a)
    .fetch_one(&owner)
    .await
    .expect("verify same-org portal key revocation");
    assert!(portal_key_revoked);

    let ticket = json_success(
        &app,
        portal_request(SESSION_A)
            .method("POST")
            .uri("/portal/support/tickets")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "subject": "Signed request transaction",
                    "description": "Real portal handler proof",
                    "priority": "medium",
                    "category": "technical"
                })
                .to_string(),
            ))
            .expect("portal support request"),
    )
    .await;
    let ticket_id = ticket["id"].as_str().expect("support ticket id");
    let ticket_org: String =
        sqlx::query_scalar("SELECT org_id::text FROM support_tickets WHERE id = $1")
            .bind(ticket_id)
            .fetch_one(&owner)
            .await
            .expect("inspect support ticket ownership");
    assert_eq!(ticket_org, org_a);

    let mut org_b_ticket_tx = state
        .begin_tenant_operation(&org_b)
        .await
        .expect("open signed org B ticket-isolation transaction");
    let cross_ticket = sqlx::query("SELECT id FROM support_tickets WHERE id = $1")
        .bind(ticket_id)
        .fetch_optional(org_b_ticket_tx.as_mut())
        .await
        .expect("cross-org support lookup fails closed without an SQL error");
    assert!(
        cross_ticket.is_none(),
        "org B context observed org A support ticket"
    );
    org_b_ticket_tx
        .commit()
        .await
        .expect("commit org B ticket-isolation transaction");

    let colliding_number = format!("AH-20260911-COLLIDE-{suffix}");
    let retry_number = format!("AH-20260911-RETRY-{suffix}");
    sqlx::query(
        "INSERT INTO support_tickets
             (id, org_id, ticket_number, subject, description, priority, category,
              status, created_at, updated_at)
         VALUES ($1, $2::uuid, $3, 'Foreign collision', 'Must stay invisible',
                 'low', 'technical', 'open', '2026-09-11T00:00:00.000Z',
                 '2026-09-11T00:00:00.000Z')",
    )
    .bind(format!("foreign-collision-{suffix}"))
    .bind(&org_b)
    .bind(&colliding_number)
    .execute(&owner)
    .await
    .expect("seed another org's globally unique ticket handle");

    let mut collision_tx = state
        .begin_tenant_operation(&org_a)
        .await
        .expect("open signed collision-retry transaction");
    let hidden_collision: i64 =
        sqlx::query_scalar("SELECT count(*) FROM support_tickets WHERE ticket_number = $1")
            .bind(&colliding_number)
            .fetch_one(collision_tx.as_mut())
            .await
            .expect("prove foreign colliding handle is hidden by request RLS");
    assert_eq!(hidden_collision, 0);
    let retried_ticket = persist_support_ticket_on_with_candidates(
        &state,
        collision_tx.as_mut(),
        &org_a,
        &CreateSupportTicketRequest {
            subject: "Atomic collision retry".to_string(),
            description: "The first globally unique handle belongs to another org".to_string(),
            priority: SupportTicketPriority::Low,
            category: SupportTicketCategory::Technical,
            contact_email: None,
        },
        [colliding_number.clone(), retry_number.clone()],
    )
    .await
    .expect("atomically retry a cross-org-invisible ticket-number collision");
    assert_eq!(retried_ticket.ticket_number, retry_number);
    insert_audit_event_on(
        &state,
        collision_tx.as_mut(),
        &org_a,
        &CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::ApiAccess,
            path: format!("portal:support_ticket:{}", retried_ticket.id),
            operation: FsOperation::Other("create_support_ticket".to_string()),
            pid: 0,
            allowed: true,
            reason: None,
            details: Some(json!({ "support_ticket_id": retried_ticket.id })),
        },
    )
    .await
    .expect("append retry ticket audit on the caller-owned transaction");
    collision_tx.commit().await.expect("commit retried ticket and audit atomically");
    let retry_ticket_org: String =
        sqlx::query_scalar("SELECT org_id::text FROM support_tickets WHERE id = $1")
            .bind(&retried_ticket.id)
            .fetch_one(&owner)
            .await
            .expect("inspect retried ticket ownership");
    assert_eq!(retry_ticket_org, org_a);
    let retry_audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE org_id = $1::uuid AND path = $2",
    )
    .bind(&org_a)
    .bind(format!("portal:support_ticket:{}", retried_ticket.id))
    .fetch_one(&owner)
    .await
    .expect("inspect retried ticket audit postcondition");
    assert_eq!(retry_audits, 1);
    log.record(
        "atomic support insertion retried an RLS-invisible cross-org unique collision and committed ticket plus audit",
    );

    let portal_usage = json_success(
        &app,
        portal_request(SESSION_A)
            .method("GET")
            .uri("/portal/usage")
            .body(Body::empty())
            .expect("portal usage request"),
    )
    .await;
    assert!(portal_usage["requests_today"].as_u64().is_some_and(|count| count >= 2));
    assert!(portal_usage["storage_bytes_used"].as_u64().is_some_and(|bytes| bytes > 0));
    log.record("tenant, quota, usage, API-key, and support handlers passed on signed request SQL");

    let audit_a = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!(
                "/admin/audit-logs?org_id={org_a}&limit=100&offset=0"
            ))
            .body(Body::empty())
            .expect("org A audit request"),
    )
    .await;
    let a_entries = audit_a["entries"].as_array().expect("org A audit entries");
    assert!(
        !a_entries.is_empty(),
        "org A audit evidence must be non-vacuous"
    );
    assert!(a_entries.iter().all(|entry| entry["org_id"] == org_a));
    let audit_b = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!(
                "/admin/audit-logs?org_id={org_b}&limit=100&offset=0"
            ))
            .body(Body::empty())
            .expect("org B audit request"),
    )
    .await;
    let b_entries = audit_b["entries"].as_array().expect("org B audit entries");
    assert!(
        !b_entries.is_empty(),
        "org B audit evidence must be non-vacuous"
    );
    assert!(b_entries.iter().all(|entry| entry["org_id"] == org_b));

    let mut org_a_tx = state
        .begin_tenant_operation(&org_a)
        .await
        .expect("open signed org A verification transaction");
    let own_audit: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events")
        .fetch_one(org_a_tx.as_mut())
        .await
        .expect("count org A audit under org A context");
    let cross_audit: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE org_id = $1::uuid")
            .bind(&org_b)
            .fetch_one(org_a_tx.as_mut())
            .await
            .expect("count org B audit under org A context");
    assert!(own_audit > 0);
    assert_eq!(cross_audit, 0);
    org_a_tx.commit().await.expect("commit audit isolation verification");
    log.record("audit handlers returned nonempty isolated A and B histories under signed RLS");

    for (request, operation) in [
        (
            admin_request()
                .method("GET")
                .uri("/admin/tenants?limit=20")
                .body(Body::empty())
                .expect("global tenant-list request"),
            "tenant listing",
        ),
        (
            admin_request()
                .method("POST")
                .uri("/admin/tenants")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "name": "Forbidden global org", "slug": "forbidden-global" })
                        .to_string(),
                ))
                .expect("global tenant-create request"),
            "tenant creation",
        ),
        (
            admin_request()
                .method("GET")
                .uri("/admin/audit-logs?limit=100&offset=0")
                .body(Body::empty())
                .expect("global audit request"),
            "audit history query",
        ),
    ] {
        let body = json_error(&app, request, StatusCode::SERVICE_UNAVAILABLE).await;
        assert_eq!(body["error"], "operation_unavailable");
        assert!(
            body["message"].as_str().is_some_and(|message| message.contains(operation)),
            "503 did not identify its unavailable typed authority: {body}"
        );
    }
    let forbidden_orgs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM orgs WHERE slug = 'forbidden-global'")
            .fetch_one(&owner)
            .await
            .expect("verify global create made no row");
    assert_eq!(forbidden_orgs, 0);

    let api_key_auth_error = json_error(
        &app,
        portal_request(&key_a)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .expect("hosted pre-org API-key auth request"),
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    assert_eq!(api_key_auth_error["error"], "operation_unavailable");
    assert!(
        api_key_auth_error["message"]
            .as_str()
            .is_some_and(|message| message.contains("pre-org credential resolver"))
    );
    for malformed in ["ah_not-hex".to_string(), format!("ah_{}", "a".repeat(63))] {
        let (status, _) = response(
            &app,
            portal_request(&malformed)
                .method("GET")
                .uri("/portal/tenant")
                .body(Body::empty())
                .expect("malformed hosted API-key request"),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "malformed API-key shape reached the unavailable resolver"
        );
    }
    log.record("missing hosted pre-org API-key authority fails closed with HTTP 503");

    let prefix_collision_a = format!("ah_{}{}", "a".repeat(8), "1".repeat(56));
    let prefix_collision_b = format!("ah_{}{}", "a".repeat(8), "2".repeat(56));
    let wrong_same_prefix = format!("ah_{}{}", "a".repeat(8), "3".repeat(56));
    let cross_a_id = uuid::Uuid::new_v4().to_string();
    let cross_b_id = uuid::Uuid::new_v4().to_string();
    let expired_id = uuid::Uuid::new_v4().to_string();
    let expired_secret = format!("ah_{}", "e".repeat(64));
    let future_id = uuid::Uuid::new_v4().to_string();
    let future_secret = format!("ah_{}", "f".repeat(64));
    let rotate_id = uuid::Uuid::new_v4().to_string();
    let rotate_secret = format!("ah_{}", "4".repeat(64));
    let rotated_secret = format!("ah_{}", "5".repeat(64));
    let revoke_race_id = uuid::Uuid::new_v4().to_string();
    let revoke_race_secret = format!("ah_{}", "6".repeat(64));
    let ambiguous_secret = format!("ah_{}", "7".repeat(64));
    let ambiguous_a_id = uuid::Uuid::new_v4().to_string();
    let ambiguous_b_id = uuid::Uuid::new_v4().to_string();
    let revoked_ambiguous_secret = format!("ah_{}", "8".repeat(64));
    let revoked_ambiguous_active_id = uuid::Uuid::new_v4().to_string();
    let revoked_ambiguous_old_id = uuid::Uuid::new_v4().to_string();
    seed_exact_api_key(&owner, &cross_a_id, &org_a, &prefix_collision_a, None).await;
    seed_exact_api_key(&owner, &cross_b_id, &org_b, &prefix_collision_b, None).await;
    seed_exact_api_key(
        &owner,
        &expired_id,
        &org_a,
        &expired_secret,
        Some("2000-01-01T00:00:00.000Z"),
    )
    .await;
    seed_exact_api_key(
        &owner,
        &future_id,
        &org_a,
        &future_secret,
        Some("2099-01-01T00:00:00.000Z"),
    )
    .await;
    seed_exact_api_key(&owner, &rotate_id, &org_a, &rotate_secret, None).await;
    seed_exact_api_key(&owner, &revoke_race_id, &org_a, &revoke_race_secret, None).await;
    seed_exact_api_key(&owner, &ambiguous_a_id, &org_a, &ambiguous_secret, None).await;
    seed_exact_api_key(&owner, &ambiguous_b_id, &org_b, &ambiguous_secret, None).await;
    seed_exact_api_key(
        &owner,
        &revoked_ambiguous_active_id,
        &org_a,
        &revoked_ambiguous_secret,
        None,
    )
    .await;
    seed_exact_api_key(
        &owner,
        &revoked_ambiguous_old_id,
        &org_b,
        &revoked_ambiguous_secret,
        None,
    )
    .await;
    sqlx::query("UPDATE api_keys SET revoked_at = CURRENT_TIMESTAMP WHERE id = $1")
        .bind(&revoked_ambiguous_old_id)
        .execute(&owner)
        .await
        .expect("revoke one of two exact same-prefix matches");

    let resolver = HostedApiKeyCredentialResolver::connect(&maintenance_url, names.clone())
        .await
        .expect("validate exact maintenance resolver principal and prepared catalog");
    assert_eq!(
        resolver.session_user(),
        ah_platform_api::test_support::maintenance_login_name(&names)
    );
    assert_eq!(resolver.current_role(), names.maintenance);
    let resolver_pool_probe = resolver.clone();
    let resolver_debug = format!("{resolver:?}");
    assert!(resolver_debug.contains("pre-org-api-key-select-only"));
    assert!(!resolver_debug.contains("postgres://"));
    assert!(!resolver_debug.contains("password"));
    let resolver_state = Arc::new(
        AdminApiState::for_database(request_db.clone(), signer.clone(), names.clone())
            .await
            .expect("revalidate restricted request state for resolver")
            .with_api_key_credential_resolver(resolver, &names)
            .await
            .expect("bind distinct typed resolver to request state"),
    );

    // Record the PostgreSQL identities and verified organization context of the
    // actual last_used_at write. The trigger is SECURITY DEFINER only so it can
    // append to the owner-only probe table; session_user remains the direct
    // request login, while current_org_id authenticates the signed GUC pair.
    sqlx::raw_sql(&format!(
        "CREATE TABLE api_key_stamp_probe ( \
             key_id text NOT NULL, session_name text NOT NULL, resolved_org text \
         ); \
         CREATE FUNCTION record_api_key_stamp() RETURNS trigger \
         LANGUAGE plpgsql SECURITY DEFINER \
         SET search_path = pg_catalog, public, {security_schema} \
         AS $probe$ \
         BEGIN \
             IF NEW.last_used_at IS DISTINCT FROM OLD.last_used_at THEN \
                 INSERT INTO public.api_key_stamp_probe \
                     (key_id, session_name, resolved_org) \
                 VALUES (NEW.id, session_user::text, {security_schema}.current_org_id()); \
             END IF; \
             RETURN NEW; \
         END \
         $probe$; \
         CREATE TRIGGER api_key_stamp_probe_trigger \
         AFTER UPDATE ON api_keys FOR EACH ROW EXECUTE FUNCTION record_api_key_stamp()",
        security_schema = names.sec_schema,
    ))
    .execute(&owner)
    .await
    .expect("install request-role stamp identity probe");

    let resolver_auth = PortalAuthConfig::api_keys_only();
    let resolver_app = create_admin_router_with_auth(
        resolver_state.clone(),
        AdminAuthConfig::new([ADMIN_TOKEN]).expect("resolver admin auth config"),
    )
    .merge(create_portal_router_with_auth(
        resolver_state.clone(),
        resolver_auth,
    ));

    let key_a_tenant = json_success(
        &resolver_app,
        portal_request(&key_a)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .expect("valid hosted API-key request"),
    )
    .await;
    assert_eq!(key_a_tenant["id"], org_a);
    let stamp =
        sqlx::query("SELECT session_name, resolved_org FROM api_key_stamp_probe WHERE key_id = $1")
            .bind(&key_a_id)
            .fetch_one(&owner)
            .await
            .expect("read signed request-role stamp probe");
    assert_eq!(stamp.get::<String, _>("session_name"), names.request);
    assert_eq!(stamp.get::<String, _>("resolved_org"), org_a);

    let cross_b_tenant = json_success(
        &resolver_app,
        portal_request(&prefix_collision_b)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .expect("same-prefix org B API-key request"),
    )
    .await;
    assert_eq!(cross_b_tenant["id"], org_b);
    let cross_a_stamped: bool =
        sqlx::query_scalar("SELECT last_used_at IS NOT NULL FROM api_keys WHERE id = $1")
            .bind(&cross_a_id)
            .fetch_one(&owner)
            .await
            .expect("inspect same-prefix org A decoy");
    assert!(
        !cross_a_stamped,
        "prefix-only trust stamped the other org's key"
    );

    let future_tenant = json_success(
        &resolver_app,
        portal_request(&future_secret)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .expect("future-expiring hosted API-key request"),
    )
    .await;
    assert_eq!(future_tenant["id"], org_a);

    for rejected in [
        &wrong_same_prefix,
        &portal_key_secret,
        &expired_secret,
        &ambiguous_secret,
        &revoked_ambiguous_secret,
    ] {
        let (status, _) = response(
            &resolver_app,
            portal_request(rejected)
                .method("GET")
                .uri("/portal/tenant")
                .body(Body::empty())
                .expect("invalid hosted API-key request"),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    sqlx::query("UPDATE orgs SET status = 'suspended' WHERE id = $1::uuid")
        .bind(&org_b)
        .execute(&owner)
        .await
        .expect("suspend credential-derived org");
    let (suspended_status, _) = response(
        &resolver_app,
        portal_request(&prefix_collision_b)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .expect("suspended-org API-key request"),
    )
    .await;
    assert_eq!(suspended_status, StatusCode::UNAUTHORIZED);
    sqlx::query("UPDATE orgs SET status = 'active' WHERE id = $1::uuid")
        .bind(&org_b)
        .execute(&owner)
        .await
        .expect("restore org after auth rejection proof");

    // Deterministically cross the maintenance-read/Argon boundary, then mutate
    // lifecycle state before the signed transaction. Both rotations and
    // revocations must be observed by the exact re-read, with no stamp.
    let rotated_candidate = resolve_api_key_credential(&resolver_state, &rotate_secret)
        .await
        .expect("resolve rotate-race credential")
        .expect("Argon authenticates rotate-race credential");
    let rotated_hash = crate::api_keys::hash_api_key(&rotated_secret).expect("hash rotation");
    sqlx::query("UPDATE api_keys SET key_hash = $1 WHERE id = $2")
        .bind(rotated_hash)
        .bind(&rotate_id)
        .execute(&owner)
        .await
        .expect("rotate key after maintenance lookup");
    assert!(
        !validate_and_stamp_api_key(&resolver_state, &rotated_candidate)
            .await
            .expect("signed rotate-race revalidation"),
        "stale verified hash survived a deterministic rotation race"
    );

    let revoked_candidate = resolve_api_key_credential(&resolver_state, &revoke_race_secret)
        .await
        .expect("resolve revoke-race credential")
        .expect("Argon authenticates revoke-race credential");
    sqlx::query("UPDATE api_keys SET revoked_at = '2026-09-11T00:00:00.000Z' WHERE id = $1")
        .bind(&revoke_race_id)
        .execute(&owner)
        .await
        .expect("revoke key after maintenance lookup");
    assert!(
        !validate_and_stamp_api_key(&resolver_state, &revoked_candidate)
            .await
            .expect("signed revoke-race revalidation"),
        "stale verified key survived a deterministic revocation race"
    );
    let raced_stamps: i64 =
        sqlx::query_scalar("SELECT count(*) FROM api_key_stamp_probe WHERE key_id IN ($1, $2)")
            .bind(&rotate_id)
            .bind(&revoke_race_id)
            .fetch_one(&owner)
            .await
            .expect("count rejected race stamps");
    assert_eq!(raced_stamps, 0);

    // Possessing the resolver must not make any broad admin route available.
    for request in [
        admin_request()
            .method("GET")
            .uri("/admin/tenants?limit=20")
            .body(Body::empty())
            .expect("resolver global tenant-list request"),
        admin_request()
            .method("POST")
            .uri("/admin/tenants")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "name": "Resolver forbidden org", "slug": "resolver-forbidden" })
                    .to_string(),
            ))
            .expect("resolver global tenant-create request"),
        admin_request()
            .method("GET")
            .uri("/admin/audit-logs?limit=100&offset=0")
            .body(Body::empty())
            .expect("resolver global audit request"),
    ] {
        let body = json_error(&resolver_app, request, StatusCode::SERVICE_UNAVAILABLE).await;
        assert_eq!(body["error"], "operation_unavailable");
    }
    let resolver_forbidden_orgs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM orgs WHERE slug = 'resolver-forbidden'")
            .fetch_one(&owner)
            .await
            .expect("verify resolver did not enable global writes");
    assert_eq!(resolver_forbidden_orgs, 0);
    log.record(
        "validated resolver authenticated only full Argon matches, derived the correct org across a prefix collision, rejected wrong/revoked/expired/suspended/raced credentials, stamped under signed request identity, and did not enable global handlers",
    );

    drop(resolver_app);
    resolver_state.close().await;
    assert!(
        request_db.pool().is_closed(),
        "explicit state close did not close its request pool"
    );
    assert!(
        resolver_pool_probe.is_closed(),
        "explicit state close did not close its resolver pool"
    );
    assert_login_backends_closed(
        &owner,
        &ah_platform_api::test_support::maintenance_login_name(&names),
        "explicit resolver state close",
    )
    .await;
    drop(resolver_state);
    drop(app);
    drop(state);
    request_db.pool().close().await;
    owner.close().await;
    // The two extra logins are this test's own; the fixture releases the
    // database and the seven roles every hosted fixture creates.
    sqlx::raw_sql(&format!(
        "DROP ROLE IF EXISTS {unsafe_login}, {cross_plane_login}"
    ))
    .execute(&cluster_admin)
    .await
    .expect("drop the test's extra logins");
    cluster_admin.close().await;
    fixture.release().await;
    log.record("isolated database and platform roles removed");
}
