// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `prewarm_claims` under the hosted request login.
//!
//! `prewarm_claims` (migration `20261210100200_singleton_and_inventory_leases`,
//! FHA-M8) holds one row per warm key, with the organization of the scheduled
//! task the warm is for. Its only reader and writer is the hub's pre-warmer
//! (`ah_local_db::PrewarmClaimStore`, driven by `ah_cli::agent::prewarm` on a
//! single-owner hub's own database). No hosted serving path touches it. The
//! hosted platform pass grants the request login SELECT, INSERT, UPDATE and
//! DELETE on every relation in `public` (`rls.sql`: `GRANT … ON ALL TABLES IN
//! SCHEMA public TO ah_request`), and only this crate's post-platform
//! convergence can take that back. Until `prewarm_claims` joined
//! [`crate::UNSERVED_TENANT_TABLES`], nothing did, and nothing put the relation
//! under the forced tenant floor, so any request transaction, signed for any
//! organization or for none, read and rewrote every organization's claims
//! (`issues/2026-12-10-the-hosted-request-login-reads-and-writes-every-organizations-prewarm-claims.org`).
//!
//! [`request_login_cannot_reach_another_orgs_prewarm_claims`] runs the public
//! [`run_migration`] on a fresh database, with the platform's half replaced by
//! [`EmulatedPlatformPass`], and probes the converged relation:
//!
//! 1. through the real request login (a LOGIN role, neither superuser nor
//!    BYPASSRLS), signed for organization A or unsigned: every read and every
//!    write of organization B's rows is refused, and so is any other access,
//!    because an unserved tenant relation grants the request login nothing;
//! 2. with a transient, rolled-back grant of request CRUD, the forced tenant
//!    floor alone: signed for A, the request role still reads, inserts,
//!    updates and deletes A's own rows (the control), sees none of B's rows,
//!    cannot insert a row for B or move its row to B, and updates or deletes
//!    none of B's rows; unsigned, it sees nothing and inserts nothing;
//! 3. maintenance reads both organizations only inside its gated context and
//!    writes nothing.
//!
//! Every probe is rolled back, and the seeded rows are checked unchanged.
//!
//! What is emulated, and why that does not weaken the claim: the platform's
//! half lives in the commercial workspace, which this crate may not depend
//! on. [`EmulatedPlatformPass`] reproduces exactly the parts the claim turns
//! on: the four base roles with the platform's attributes, the schema-wide
//! request grant the defect rode on, and an org-context accessor with the
//! platform's name and signature. The accessor reads the `ah.org_id` setting
//! without verifying the platform's MAC, so the test signs a transaction by
//! setting it. The MAC is the platform's own boundary and is tested there;
//! here only whether the relation is floored and granted matters. The real
//! hosted migration runs this relation through the same convergence in
//! `platform/crates/ah-migrate-hosted/tests/migration_pg.rs`
//! (`every_tenant_column_table_is_forced_rls_or_a_reviewed_known_gap`, and
//! `migrator_forces_tenant_isolation_on_unserved_tenant_tables` once its
//! table list names `prewarm_claims`).
//!
//! Needs `DATABASE_URL` naming a PostgreSQL superuser connection (run under
//! `scripts/with-ephemeral-postgres.sh`); without it the test fails rather
//! than pass vacuously.

use std::future::Future;
use std::pin::Pin;
use std::str::FromStr as _;
use std::sync::{Arc, Mutex};

use ah_hosted_catalog::{
    HostedMigrationRejection, HostedMigrationRequest, HostedPlatformMigrator, OrgContextKey,
    PgNames,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection as _, PgPool};

use super::{CapturedLog, TEST_ORG_CONTEXT_KEY_HEX, TestLog};
use crate::{MigrationConfig, MigrationPhase, is_postgres_url, run_migration};

/// The relation under test, schema-qualified as the product migrations create
/// it.
const PREWARM_CLAIMS: &str = "public.prewarm_claims";

/// The password the test gives the request login, so the probes connect as
/// that login itself rather than as a superuser that switched roles.
const REQUEST_LOGIN_PASSWORD: &str = "prewarm-claims-request-login";

/// Organization A's seeded claim.
const WARM_A: &str = "warm-a";

/// Organization B's seeded claim.
const WARM_B: &str = "warm-b";

/// The platform's half of a hosted migration, reduced to what this test's
/// claim depends on (see the module documentation). Every statement mirrors
/// `platform/crates/ah-platform-api/src/schema/rls.sql`: the four base roles
/// with the attributes it creates them with, the schema-wide request grant
/// (`GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA … TO
/// @REQUEST@`, and USAGE, SELECT on every sequence), maintenance's
/// schema-wide SELECT, the owner's USAGE and CREATE on the data schema, and
/// an owner-owned security schema whose `current_org_id()` and
/// `current_user_id()` the request, worker and maintenance roles may execute.
///
/// Shared with [`super::hub_ha_tables_tenant_isolation`], whose relations the
/// same schema-wide request grant reached.
pub(super) struct EmulatedPlatformPass;

impl EmulatedPlatformPass {
    fn sql(names: &PgNames) -> String {
        let PgNames {
            sec_schema: security,
            owner,
            request,
            worker,
            maintenance,
            ..
        } = names;
        format!(
            "CREATE ROLE {owner} NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE; \
             CREATE ROLE {request} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE; \
             CREATE ROLE {worker} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE; \
             CREATE ROLE {maintenance} NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB \
               NOCREATEROLE; \
             GRANT USAGE, CREATE ON SCHEMA public TO {owner}; \
             GRANT USAGE ON SCHEMA public TO {request}, {worker}, {maintenance}; \
             GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO {request}; \
             GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO {request}; \
             GRANT SELECT ON ALL TABLES IN SCHEMA public TO {maintenance}; \
             CREATE SCHEMA {security} AUTHORIZATION {owner}; \
             CREATE FUNCTION {security}.current_org_id() RETURNS text \
               LANGUAGE sql STABLE SET search_path = pg_catalog \
               AS $ah_accessor$ SELECT pg_catalog.current_setting('ah.org_id', true) \
               $ah_accessor$; \
             CREATE FUNCTION {security}.current_user_id() RETURNS text \
               LANGUAGE sql STABLE SET search_path = pg_catalog \
               AS $ah_accessor$ SELECT pg_catalog.current_setting('ah.user_id', true) \
               $ah_accessor$; \
             ALTER FUNCTION {security}.current_org_id() OWNER TO {owner}; \
             ALTER FUNCTION {security}.current_user_id() OWNER TO {owner}; \
             REVOKE ALL ON FUNCTION {security}.current_org_id() FROM PUBLIC; \
             REVOKE ALL ON FUNCTION {security}.current_user_id() FROM PUBLIC; \
             GRANT USAGE ON SCHEMA {security} TO {request}, {worker}, {maintenance}; \
             GRANT EXECUTE ON FUNCTION {security}.current_org_id() \
               TO {request}, {worker}, {maintenance}; \
             GRANT EXECUTE ON FUNCTION {security}.current_user_id() \
               TO {request}, {worker}, {maintenance}"
        )
    }
}

impl HostedPlatformMigrator for EmulatedPlatformPass {
    fn migrate_hosted_database<'a>(
        &'a self,
        request: HostedMigrationRequest,
    ) -> Pin<Box<dyn Future<Output = Result<(), HostedMigrationRejection>> + Send + 'a>> {
        Box::pin(async move {
            let names = request.names.ok_or_else(|| {
                HostedMigrationRejection::new("the emulated platform pass needs isolated names")
            })?;
            // A pool rather than a bare connection: `&PgPool` is an executor
            // for every lifetime, which the `Send` future this seam returns
            // needs.
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .connect(&request.migration_url)
                .await
                .map_err(|error| HostedMigrationRejection::new(error.to_string()))?;
            let applied = sqlx::raw_sql(&Self::sql(&names))
                .execute(&pool)
                .await
                .map(|_| ())
                .map_err(|error| HostedMigrationRejection::new(error.to_string()));
            pool.close().await;
            applied
        })
    }
}

/// Classify one probe result so the expectations name the enforcing layer: a
/// missing grant (`permission-denied`), a tenant policy's WITH CHECK
/// (`rls-denied`), or success with its value. Any error type classifies by
/// its message, so a store's error (which wraps the database's) reads the
/// same as a bare statement's.
pub(super) fn probe_outcome<T: std::fmt::Debug, E: std::fmt::Display>(
    result: Result<T, E>,
) -> String {
    match result {
        Ok(value) => format!("ok:{value:?}"),
        Err(error) => {
            let message = error.to_string();
            if message.contains("permission denied") {
                "permission-denied".to_string()
            } else if message.contains("row-level security") {
                "rls-denied".to_string()
            } else {
                format!("error:{message}")
            }
        }
    }
}

/// One statement a probe runs, and how its result is read.
#[derive(Clone, Copy)]
enum Probe {
    /// The warm keys the transaction sees.
    Select,
    /// A new claim for organization A (`own`) or B (`other`).
    Insert { own: bool },
    /// Every claim of organization A (`own`) or B (`other`) renewed.
    Update { own: bool },
    /// Organization A's seeded claim moved to organization B.
    MoveToOther,
    /// Every claim of organization A (`own`) or B (`other`) deleted.
    Delete { own: bool },
}

impl Probe {
    fn label(self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Insert { own: true } => "insert(own)",
            Self::Insert { own: false } => "insert(other)",
            Self::Update { own: true } => "update(own)",
            Self::Update { own: false } => "update(other)",
            Self::MoveToOther => "move(own->other)",
            Self::Delete { own: true } => "delete(own)",
            Self::Delete { own: false } => "delete(other)",
        }
    }

    /// Run the probe in `transaction` and classify its result.
    async fn run(self, transaction: &mut sqlx::PgConnection, org_a: &str, org_b: &str) -> String {
        let org = |own: bool| if own { org_a } else { org_b };
        match self {
            Self::Select => probe_outcome(
                sqlx::query_scalar::<_, String>(&format!(
                    "SELECT warm_key FROM {PREWARM_CLAIMS} ORDER BY 1"
                ))
                .fetch_all(&mut *transaction)
                .await,
            ),
            Self::Insert { own } => probe_outcome(
                sqlx::query(&format!(
                    "INSERT INTO {PREWARM_CLAIMS} (warm_key, org_id, claimed_at) \
                     VALUES ($1, $2, '1')"
                ))
                .bind(if own { "warm-a-new" } else { "warm-b-forged" })
                .bind(org(own))
                .execute(&mut *transaction)
                .await
                .map(|done| done.rows_affected()),
            ),
            Self::Update { own } => probe_outcome(
                sqlx::query(&format!(
                    "UPDATE {PREWARM_CLAIMS} SET claimed_at = 'renewed' WHERE org_id = $1"
                ))
                .bind(org(own))
                .execute(&mut *transaction)
                .await
                .map(|done| done.rows_affected()),
            ),
            Self::MoveToOther => probe_outcome(
                sqlx::query(&format!(
                    "UPDATE {PREWARM_CLAIMS} SET org_id = $1 WHERE warm_key = $2"
                ))
                .bind(org_b)
                .bind(WARM_A)
                .execute(&mut *transaction)
                .await
                .map(|done| done.rows_affected()),
            ),
            Self::Delete { own } => probe_outcome(
                sqlx::query(&format!("DELETE FROM {PREWARM_CLAIMS} WHERE org_id = $1"))
                    .bind(org(own))
                    .execute(&mut *transaction)
                    .await
                    .map(|done| done.rows_affected()),
            ),
        }
    }
}

/// Every probe, in report order.
const PROBES: [Probe; 8] = [
    Probe::Select,
    Probe::Insert { own: true },
    Probe::Insert { own: false },
    Probe::Update { own: true },
    Probe::Update { own: false },
    Probe::MoveToOther,
    Probe::Delete { own: true },
    Probe::Delete { own: false },
];

/// Begin a transaction on `pool`, signed for `org_id` when given. The
/// emulated `current_org_id()` reads the transaction-local `ah.org_id`
/// setting the platform's verifier would authenticate.
async fn probe_transaction(
    pool: &PgPool,
    org_id: Option<&str>,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut transaction = pool.begin().await.expect("begin probe transaction");
    if let Some(org_id) = org_id {
        sqlx::query("SELECT pg_catalog.set_config('ah.org_id', $1, true)")
            .bind(org_id)
            .execute(&mut *transaction)
            .await
            .expect("sign the probe transaction");
    }
    transaction
}

/// The converged catalog posture of `prewarm_claims`: row-level security
/// flags, its policies as `name:command`, and every table privilege the
/// request login holds on it, directly, inherited or through PUBLIC, plus
/// whether it holds any column privilege.
async fn prewarm_claims_posture(admin: &PgPool, names: &PgNames) -> String {
    let (rls, forced, policies): (bool, bool, Vec<String>) = sqlx::query_as(
        "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
                ARRAY(SELECT policy.polname::text || ':' || policy.polcmd::text \
                      FROM pg_catalog.pg_policy policy \
                      WHERE policy.polrelid = relation.oid ORDER BY 1) \
         FROM pg_catalog.pg_class relation \
         WHERE relation.oid = $1::text::regclass",
    )
    .bind(PREWARM_CLAIMS)
    .fetch_one(admin)
    .await
    .expect("inspect prewarm_claims row-level security");
    let (request_privileges, request_column_access): (Vec<String>, bool) = sqlx::query_as(
        "SELECT ARRAY(SELECT privilege FROM pg_catalog.unnest(ARRAY['SELECT', 'INSERT', \
                        'UPDATE', 'DELETE', 'TRUNCATE', 'REFERENCES', 'TRIGGER']) privilege \
                      WHERE pg_catalog.has_table_privilege($1, $2::text::regclass, privilege)), \
                pg_catalog.has_any_column_privilege($1, $2::text::regclass, \
                  'SELECT, INSERT, UPDATE, REFERENCES')",
    )
    .bind(&names.request)
    .bind(PREWARM_CLAIMS)
    .fetch_one(admin)
    .await
    .expect("inspect the request login's privileges on prewarm_claims");
    format!(
        "posture rls={rls} forced={forced} policies={policies:?} \
         request={request_privileges:?} request_column_access={request_column_access}"
    )
}

/// Every claim, as `(warm_key, org label, claimed_at)`, read past row-level
/// security by the superuser.
async fn seeded_claims(admin: &PgPool, org_a: &str) -> Vec<(String, String, String)> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(&format!(
        "SELECT warm_key, org_id, claimed_at FROM {PREWARM_CLAIMS} ORDER BY 1"
    ))
    .fetch_all(admin)
    .await
    .expect("read the seeded claims");
    rows.into_iter()
        .map(|(key, org, claimed_at)| {
            let org = if org == org_a { "a" } else { "b" };
            (key, org.to_string(), claimed_at)
        })
        .collect()
}

/// Every role the test's migration creates: the four base roles of the
/// emulated platform pass and the three product roles convergence derives
/// from them. Dropped after the database, derived roles first.
pub(super) fn created_roles(names: &PgNames) -> Vec<String> {
    vec![
        ah_local_db::hosted_session_delivery_worker_role(&names.worker)
            .expect("derive the delivery worker role"),
        ah_local_db::hosted_executor_gateway_role(&names.worker)
            .expect("derive the executor gateway role"),
        ah_local_db::hosted_badge_service_role(&names.request)
            .expect("derive the badge service role"),
        names.request.clone(),
        names.worker.clone(),
        names.maintenance.clone(),
        names.owner.clone(),
    ]
}

/// Fails if a hosted migration leaves `prewarm_claims` reachable by the
/// request login: if a request transaction, signed for organization A or
/// unsigned, can read organization B's claims, insert a claim for B, or
/// update or delete B's claims; if the relation lacks the forced tenant floor
/// on `org_id` that keeps a request role A's rows only once it is granted
/// any privilege (signed for A it must still read and write A's own rows,
/// the control); or if maintenance reads outside its gated context.
#[tokio::test]
async fn request_login_cannot_reach_another_orgs_prewarm_claims() {
    let mut log = TestLog::new("request_login_cannot_reach_another_orgs_prewarm_claims");
    let admin_url = std::env::var("DATABASE_URL").ok().filter(|url| is_postgres_url(url)).expect(
        "DATABASE_URL must name a PostgreSQL database (run under \
         scripts/with-ephemeral-postgres.sh); refusing a vacuous pass",
    );
    let admin_options = PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let names = PgNames::with_suffix(&suffix);
    let database = format!("ah_migrate_prewarm_{suffix}");
    let mut admin_connection = sqlx::PgConnection::connect_with(&admin_options)
        .await
        .expect("connect to the admin database");
    sqlx::raw_sql(&format!("CREATE DATABASE \"{database}\""))
        .execute(&mut admin_connection)
        .await
        .expect("create the fresh database");
    let mut migration_url = url::Url::parse(&admin_url).expect("DATABASE_URL is a URL");
    migration_url.set_path(&format!("/{database}"));
    log.record(&format!("database={database} names={names:?}"));

    // The migrator's causes reach only its log (`MigrationError` is
    // deliberately cause-free), so capture it for the failure message.
    let captured = CapturedLog(Arc::new(Mutex::new(Vec::new())));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_ansi(false)
        .finish();
    let migrated = {
        let _subscriber = tracing::subscriber::set_default(subscriber);
        run_migration(MigrationConfig {
            migration_database_url: migration_url.to_string(),
            org_context_key: OrgContextKey::new(
                &(0..32)
                    .map(|index| {
                        u8::from_str_radix(&TEST_ORG_CONTEXT_KEY_HEX[index * 2..index * 2 + 2], 16)
                            .expect("hex test key")
                    })
                    .collect::<Vec<u8>>(),
            )
            .expect("32-byte test key"),
            phase: MigrationPhase::FullCurrent,
            platform_names: Some(names.clone()),
            hosted_migrator: Arc::new(EmulatedPlatformPass),
        })
        .await
    };
    let migrator_log =
        String::from_utf8_lossy(&captured.0.lock().expect("captured log")).to_string();
    log.record(&format!(
        "migration={migrated:?}\nmigrator log:\n{migrator_log}"
    ));
    migrated.unwrap_or_else(|error| {
        panic!("full-current migration with the emulated platform pass: {error}\n{migrator_log}")
    });

    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(admin_options.clone().database(&database))
        .await
        .expect("connect to the migrated database");
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    for (warm_key, org_id) in [(WARM_A, &org_a), (WARM_B, &org_b)] {
        sqlx::query(&format!(
            "INSERT INTO {PREWARM_CLAIMS} (warm_key, org_id, claimed_at) VALUES ($1, $2, '0')"
        ))
        .bind(warm_key)
        .bind(org_id)
        .execute(&admin)
        .await
        .expect("seed one claim per organization");
    }

    let mut observed = vec![prewarm_claims_posture(&admin, &names).await];

    // 1. The real request login, as converged.
    sqlx::raw_sql(&format!(
        "ALTER ROLE {} LOGIN PASSWORD '{REQUEST_LOGIN_PASSWORD}'",
        names.request
    ))
    .execute(&admin)
    .await
    .expect("give the request role a test login");
    let request = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            admin_options
                .clone()
                .database(&database)
                .username(&names.request)
                .password(REQUEST_LOGIN_PASSWORD),
        )
        .await
        .expect("connect as the request login");
    let (session_user, current_user, privileged): (String, String, bool) = sqlx::query_as(
        "SELECT session_user::text, current_user::text, role.rolsuper OR role.rolbypassrls \
         FROM pg_catalog.pg_roles role WHERE role.rolname = session_user",
    )
    .fetch_one(&request)
    .await
    .expect("inspect the request login's identity");
    assert_eq!(
        (session_user.as_str(), current_user.as_str(), privileged),
        (names.request.as_str(), names.request.as_str(), false),
        "the probes must run as the restricted request login itself"
    );
    for (label, org_id) in [("signed-a", Some(org_a.as_str())), ("unsigned", None)] {
        let mut outcomes = Vec::new();
        for probe in PROBES {
            let mut transaction = probe_transaction(&request, org_id).await;
            let outcome = probe.run(&mut transaction, &org_a, &org_b).await;
            transaction.rollback().await.expect("roll the request probe back");
            outcomes.push(format!("{}={outcome}", probe.label()));
        }
        observed.push(format!("request {label} {}", outcomes.join(" ")));
    }
    request.close().await;

    // 2. The forced tenant floor alone: request CRUD granted inside a
    // rolled-back transaction, which then acts as the request role.
    for (label, org_id) in [("signed-a", Some(org_a.as_str())), ("unsigned", None)] {
        let mut outcomes = Vec::new();
        for probe in PROBES {
            let mut transaction = admin.begin().await.expect("begin floor probe");
            sqlx::raw_sql(&format!(
                "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE {PREWARM_CLAIMS} TO {request}; \
                 SET LOCAL ROLE {request}",
                request = names.request
            ))
            .execute(&mut *transaction)
            .await
            .expect("grant transient request CRUD and assume the request role");
            if let Some(org_id) = org_id {
                sqlx::query("SELECT pg_catalog.set_config('ah.org_id', $1, true)")
                    .bind(org_id)
                    .execute(&mut *transaction)
                    .await
                    .expect("sign the floor probe");
            }
            let outcome = probe.run(&mut transaction, &org_a, &org_b).await;
            transaction.rollback().await.expect("roll the floor probe back");
            outcomes.push(format!("{}={outcome}", probe.label()));
        }
        observed.push(format!("floor {label} {}", outcomes.join(" ")));
    }

    // 3. Maintenance reads only inside its gated context and never writes.
    let mut maintenance = admin.begin().await.expect("begin maintenance probe");
    sqlx::query(&format!("SET LOCAL ROLE {}", names.maintenance))
        .execute(&mut *maintenance)
        .await
        .expect("assume the maintenance role");
    let closed = Probe::Select.run(&mut maintenance, &org_a, &org_b).await;
    sqlx::query("SELECT pg_catalog.set_config('ah.maintenance', 'on', true)")
        .execute(&mut *maintenance)
        .await
        .expect("enter the audited maintenance context");
    let gated = Probe::Select.run(&mut maintenance, &org_a, &org_b).await;
    let write = Probe::Delete { own: false }.run(&mut maintenance, &org_a, &org_b).await;
    maintenance.rollback().await.expect("roll the maintenance probe back");
    observed.push(format!(
        "maintenance closed={closed} gated={gated} delete(other)={write}"
    ));
    observed.push(format!(
        "claims after probes={:?}",
        seeded_claims(&admin, &org_a).await
    ));
    log.record(&format!("observed={observed:#?}"));
    admin.close().await;

    sqlx::raw_sql(&format!("DROP DATABASE \"{database}\" WITH (FORCE)"))
        .execute(&mut admin_connection)
        .await
        .expect("drop the fresh database");
    for role in created_roles(&names) {
        sqlx::raw_sql(&format!("DROP ROLE IF EXISTS {role}"))
            .execute(&mut admin_connection)
            .await
            .unwrap_or_else(|error| panic!("drop test role {role}: {error}"));
    }
    admin_connection.close().await.expect("close the admin connection");

    let denied = PROBES
        .iter()
        .map(|probe| format!("{}=permission-denied", probe.label()))
        .collect::<Vec<_>>()
        .join(" ");
    let expected = vec![
        "posture rls=true forced=true \
         policies=[\"ah_maintenance_read:r\", \"ah_tenant_isolation:*\"] \
         request=[] request_column_access=false"
            .to_string(),
        format!("request signed-a {denied}"),
        format!("request unsigned {denied}"),
        "floor signed-a select=ok:[\"warm-a\"] insert(own)=ok:1 insert(other)=rls-denied \
         update(own)=ok:1 update(other)=ok:0 move(own->other)=rls-denied delete(own)=ok:1 \
         delete(other)=ok:0"
            .to_string(),
        "floor unsigned select=ok:[] insert(own)=rls-denied insert(other)=rls-denied \
         update(own)=ok:0 update(other)=ok:0 move(own->other)=ok:0 delete(own)=ok:0 \
         delete(other)=ok:0"
            .to_string(),
        "maintenance closed=ok:[] gated=ok:[\"warm-a\", \"warm-b\"] \
         delete(other)=permission-denied"
            .to_string(),
        "claims after probes=[(\"warm-a\", \"a\", \"0\"), (\"warm-b\", \"b\", \"0\")]".to_string(),
    ];
    assert_eq!(
        observed, expected,
        "prewarm_claims must carry the forced tenant floor on org_id with no request \
         authority: the request login reaches no organization's claims, the floor keeps a \
         granted request role to its own organization, and maintenance reads only when gated"
    );
    log.pass();
}
