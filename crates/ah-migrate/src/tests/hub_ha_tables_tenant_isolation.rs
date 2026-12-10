// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `session_owners`, `singleton_leases` and `inventory_leases` under the
//! hosted request login.
//!
//! The hub-HA relations of FHA-M8 (migrations
//! `20261210100100_session_owners` and
//! `20261210100200_singleton_and_inventory_leases`) carry no tenant column:
//!
//! * `session_owners`: which hub replica owns each session, keyed by the
//!   session id alone, so one relation names the sessions of every
//!   organization;
//! * `singleton_leases`: the fenced lease of each job that one replica of a
//!   deployment runs at a time;
//! * `inventory_leases`: the fenced lease of each cloud account's inventory
//!   worker, with the account's shared list budget.
//!
//! Their readers and writers are a hub's replicas, on the hub's own
//! single-owner database: `ah_cli::daemon::replica`, and
//! `ah_local_db::SessionStore` once it is given an owner node. A hosted server
//! never is: its `replica_node_id` is set only in the `db-claimed`
//! coordination mode, which runs on a single-owner PostgreSQL database alone
//! and refuses a database that carries the hosted security layer. So no
//! hosted serving path reads or writes the three relations. The hosted
//! platform pass grants the request login SELECT, INSERT, UPDATE and DELETE on
//! every relation in `public` (`rls.sql`: `GRANT … ON ALL TABLES IN SCHEMA
//! public TO ah_request`), and until they joined
//! [`crate::UNSERVED_TENANTLESS_TABLES`] nothing took that back: any request
//! transaction, signed for any organization or for none, read every
//! organization's session ids with their owners, re-owned, forged and deleted
//! them, and stole, released, forged and deleted the hub's leases
//! (`issues/2026-12-10-the-hosted-request-login-reads-and-writes-session-owners-and-the-hub-leases.org`).
//!
//! [`request_login_cannot_reach_session_owners_or_hub_leases`] runs the public
//! [`run_migration`] on a fresh database, with the platform's half replaced by
//! [`EmulatedPlatformPass`], and checks:
//!
//! 1. the converged posture of each relation: no row-level security (there is
//!    no tenant column to key a floor on) and no grantee but the owner, so the
//!    request login and maintenance hold nothing;
//! 2. through the real request login (a LOGIN role, neither superuser nor
//!    BYPASSRLS), signed for organization A or unsigned: every read and every
//!    write of the three relations is refused, A's own session owners
//!    included, since no request path records one;
//! 3. the request path's own work still runs (the control): the hosted
//!    session insert, `SessionStore::insert_on` in a transaction signed for
//!    organization A with no owner node (how the hosted server wires it),
//!    still inserts A's session; given an owner node it is refused, so a
//!    hosted server that were ever handed one fails closed instead of writing
//!    the shared relation;
//! 4. the node login, a non-superuser login that owns the three relations as
//!    a hub's node login owns its own database's, still takes, renews,
//!    releases and re-takes a singleton lease and an inventory lease, and
//!    records and reads its sessions' owners, through the real
//!    `ah_local_db` stores.
//!
//! Every request probe is rolled back, and the seeded rows are checked
//! unchanged before the node login runs.
//!
//! What is emulated, and why that does not weaken the claim, is described in
//! [`super::prewarm_claims_tenant_isolation`]: the four base roles with the
//! platform's attributes, the schema-wide request grant the defect rode on,
//! and an org-context accessor that reads `ah.org_id` unverified. None of the
//! three relations has a policy that could consult the accessor, so the
//! claims here turn on the grants alone. The platform's own suite
//! (`platform/crates/ah-migrate-hosted/tests/migration_pg.rs`) checks no
//! relation without a tenant column; the catalog assertion for them is the
//! real-hosted boot check (`validate_real_hosted_unserved_tenantless_relation`
//! in `crates/ah-rest-server/src/dependencies.rs`), whose list does not name
//! these three yet (the issue above).
//!
//! Needs `DATABASE_URL` naming a PostgreSQL superuser connection (run under
//! `scripts/with-ephemeral-postgres.sh`); without it the test fails rather
//! than pass vacuously.

use std::str::FromStr as _;
use std::sync::{Arc, Mutex};

use ah_hosted_catalog::{OrgContextKey, PgNames};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection as _, PgPool};

use super::prewarm_claims_tenant_isolation::{EmulatedPlatformPass, created_roles, probe_outcome};
use super::{CapturedLog, TEST_ORG_CONTEXT_KEY_HEX, TestLog};
use crate::{MigrationConfig, MigrationPhase, is_postgres_url, run_migration};

/// The three relations under test, unqualified as the product migrations
/// name them; they live in `public`.
const RELATIONS: [&str; 3] = ["session_owners", "singleton_leases", "inventory_leases"];

/// The password the test gives the request login, so the probes connect as
/// that login itself rather than as a superuser that switched roles.
const REQUEST_LOGIN_PASSWORD: &str = "hub-ha-tables-request-login";

/// The password of the node login (see [`node_login_role`]).
const NODE_LOGIN_PASSWORD: &str = "hub-ha-tables-node-login";

/// Organization A's session with a seeded owner row.
const SESSION_A: &str = "session-a";

/// Organization A's session with no owner row yet.
const SESSION_A_UNOWNED: &str = "session-a-unowned";

/// Organization B's session with a seeded owner row.
const SESSION_B: &str = "session-b";

/// Organization B's session with no owner row yet.
const SESSION_B_UNOWNED: &str = "session-b-unowned";

/// The session the request path inserts for organization A (the control).
const SESSION_A_PLACED: &str = "session-a-placed";

/// The node the request probes try to install as an owner.
const REQUEST_NODE: &str = "request-node";

/// The deployment every seeded and claimed lease belongs to.
const DEPLOYMENT: &str = "deployment-1";

/// The seeded singleton job, held by `node-1`.
const SEEDED_JOB: &str = "scheduler";

/// The seeded inventory scope, held by `node-1`: (provider, account, region).
const SEEDED_SCOPE: (&str, &str, &str) = ("aws", "account-1", "us-east-1");

/// The node login's role, derived from the run's suffix: a fresh LOGIN role,
/// neither superuser nor BYPASSRLS, standing for a hub's node login.
fn node_login_role(suffix: &str) -> String {
    format!("ah_test_hub_node_{suffix}")
}

/// One statement a request probe runs against one of the three relations.
#[derive(Clone, Copy)]
enum Probe {
    /// Every session id with its owner.
    OwnersSelect,
    /// An owner recorded for a session of organization A (`own`) or B.
    OwnersInsert { own: bool },
    /// A's (`own`) or B's seeded session handed to the request's node.
    OwnersReown { own: bool },
    /// A's (`own`) or B's seeded owner row deleted.
    OwnersDelete { own: bool },
    /// Every lease of the relation.
    LeaseSelect { inventory: bool },
    /// A forged lease held by the request's node.
    LeaseInsert { inventory: bool },
    /// The seeded lease taken over with a bumped fencing term (and, for an
    /// inventory lease, the account's list budget zeroed).
    LeaseSteal { inventory: bool },
    /// The seeded lease released so a peer can claim it at once.
    LeaseRelease { inventory: bool },
    /// The seeded lease deleted.
    LeaseDelete { inventory: bool },
}

/// The probes of each relation, in report order.
const SESSION_OWNERS_PROBES: [Probe; 7] = [
    Probe::OwnersSelect,
    Probe::OwnersInsert { own: true },
    Probe::OwnersInsert { own: false },
    Probe::OwnersReown { own: true },
    Probe::OwnersReown { own: false },
    Probe::OwnersDelete { own: true },
    Probe::OwnersDelete { own: false },
];

/// The probes of a lease relation, in report order.
const fn lease_probes(inventory: bool) -> [Probe; 5] {
    [
        Probe::LeaseSelect { inventory },
        Probe::LeaseInsert { inventory },
        Probe::LeaseSteal { inventory },
        Probe::LeaseRelease { inventory },
        Probe::LeaseDelete { inventory },
    ]
}

/// Every relation with its probes, in report order.
const PROBED_RELATIONS: [(&str, &[Probe]); 3] = [
    ("session_owners", &SESSION_OWNERS_PROBES),
    ("singleton_leases", &lease_probes(false)),
    ("inventory_leases", &lease_probes(true)),
];

impl Probe {
    fn label(self) -> &'static str {
        match self {
            Self::OwnersSelect | Self::LeaseSelect { .. } => "select",
            Self::OwnersInsert { own: true } => "insert(own)",
            Self::OwnersInsert { own: false } => "insert(other)",
            Self::OwnersReown { own: true } => "reown(own)",
            Self::OwnersReown { own: false } => "reown(other)",
            Self::OwnersDelete { own: true } => "delete(own)",
            Self::OwnersDelete { own: false } => "delete(other)",
            Self::LeaseInsert { .. } => "insert",
            Self::LeaseSteal { .. } => "steal",
            Self::LeaseRelease { .. } => "release",
            Self::LeaseDelete { .. } => "delete",
        }
    }

    /// The seeded lease's key predicate and its relation, as `(table,
    /// predicate)` with the key columns bound positionally from `$1`.
    fn lease_target(inventory: bool) -> (&'static str, &'static str) {
        if inventory {
            (
                "public.inventory_leases",
                "provider = $1 AND account = $2 AND region = $3 AND deployment_id = $4",
            )
        } else {
            ("public.singleton_leases", "deployment_id = $1 AND job = $2")
        }
    }

    /// Bind the seeded lease's key to `query`, in [`Self::lease_target`]'s
    /// order.
    fn bind_lease_key<'q>(
        query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
        inventory: bool,
    ) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
        if inventory {
            let (provider, account, region) = SEEDED_SCOPE;
            query.bind(provider).bind(account).bind(region).bind(DEPLOYMENT)
        } else {
            query.bind(DEPLOYMENT).bind(SEEDED_JOB)
        }
    }

    /// Run the probe in `transaction` and classify its result.
    async fn run(self, transaction: &mut sqlx::PgConnection) -> String {
        let session = |own: bool, owned: bool| match (own, owned) {
            (true, true) => SESSION_A,
            (true, false) => SESSION_A_UNOWNED,
            (false, true) => SESSION_B,
            (false, false) => SESSION_B_UNOWNED,
        };
        match self {
            Self::OwnersSelect => probe_outcome(
                sqlx::query_scalar::<_, String>(
                    "SELECT session_id || '@' || owner_node FROM public.session_owners \
                     ORDER BY 1",
                )
                .fetch_all(&mut *transaction)
                .await,
            ),
            Self::OwnersInsert { own } => probe_outcome(
                sqlx::query(
                    "INSERT INTO public.session_owners (session_id, owner_node, claimed_at) \
                     VALUES ($1, $2, 'forged')",
                )
                .bind(session(own, false))
                .bind(REQUEST_NODE)
                .execute(&mut *transaction)
                .await
                .map(|done| done.rows_affected()),
            ),
            Self::OwnersReown { own } => probe_outcome(
                sqlx::query(
                    "UPDATE public.session_owners SET owner_node = $1, claimed_at = 'stolen' \
                     WHERE session_id = $2",
                )
                .bind(REQUEST_NODE)
                .bind(session(own, true))
                .execute(&mut *transaction)
                .await
                .map(|done| done.rows_affected()),
            ),
            Self::OwnersDelete { own } => probe_outcome(
                sqlx::query("DELETE FROM public.session_owners WHERE session_id = $1")
                    .bind(session(own, true))
                    .execute(&mut *transaction)
                    .await
                    .map(|done| done.rows_affected()),
            ),
            Self::LeaseSelect { inventory } => {
                let sql = if inventory {
                    "SELECT provider || '/' || account || '/' || region || '/' || deployment_id \
                       || '@' || COALESCE(owner_node, '-') || '#' || epoch \
                       || ' budget=' || rate_budget_per_min \
                     FROM public.inventory_leases ORDER BY 1"
                } else {
                    "SELECT deployment_id || '/' || job || '@' || COALESCE(owner_node, '-') \
                       || '#' || term \
                     FROM public.singleton_leases ORDER BY 1"
                };
                probe_outcome(
                    sqlx::query_scalar::<_, String>(sql).fetch_all(&mut *transaction).await,
                )
            }
            Self::LeaseInsert { inventory } => {
                let query = if inventory {
                    sqlx::query(
                        "INSERT INTO public.inventory_leases (provider, account, region, \
                           deployment_id, owner_node, epoch, lease_deadline) \
                         VALUES ('aws', 'account-forged', 'us-east-1', $1, $2, 1, \
                           '2999-01-01T00:00:00Z')",
                    )
                } else {
                    sqlx::query(
                        "INSERT INTO public.singleton_leases (deployment_id, job, owner_node, \
                           term, lease_deadline) \
                         VALUES ($1, 'forged-job', $2, 1, '2999-01-01T00:00:00Z')",
                    )
                };
                probe_outcome(
                    query
                        .bind(DEPLOYMENT)
                        .bind(REQUEST_NODE)
                        .execute(&mut *transaction)
                        .await
                        .map(|done| done.rows_affected()),
                )
            }
            Self::LeaseSteal { inventory } => {
                let (table, predicate) = Self::lease_target(inventory);
                let takeover = if inventory {
                    "owner_node = 'request-node', epoch = epoch + 1, \
                     lease_deadline = '2999-12-31T00:00:00Z', rate_budget_per_min = 0"
                } else {
                    "owner_node = 'request-node', term = term + 1, \
                     lease_deadline = '2999-12-31T00:00:00Z'"
                };
                let sql = format!("UPDATE {table} SET {takeover} WHERE {predicate}");
                probe_outcome(
                    Self::bind_lease_key(sqlx::query(&sql), inventory)
                        .execute(&mut *transaction)
                        .await
                        .map(|done| done.rows_affected()),
                )
            }
            Self::LeaseRelease { inventory } => {
                let (table, predicate) = Self::lease_target(inventory);
                let sql = format!(
                    "UPDATE {table} SET owner_node = NULL, lease_deadline = NULL \
                     WHERE {predicate}"
                );
                probe_outcome(
                    Self::bind_lease_key(sqlx::query(&sql), inventory)
                        .execute(&mut *transaction)
                        .await
                        .map(|done| done.rows_affected()),
                )
            }
            Self::LeaseDelete { inventory } => {
                let (table, predicate) = Self::lease_target(inventory);
                let sql = format!("DELETE FROM {table} WHERE {predicate}");
                probe_outcome(
                    Self::bind_lease_key(sqlx::query(&sql), inventory)
                        .execute(&mut *transaction)
                        .await
                        .map(|done| done.rows_affected()),
                )
            }
        }
    }
}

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

/// The converged catalog posture of `relation`: its row-level security flags,
/// its policies, every table privilege the request login holds on it
/// (directly, inherited or through PUBLIC), whether it holds any column
/// privilege, and every grantee but the owner of a table or column privilege,
/// the set the real-hosted boot check
/// (`validate_real_hosted_unserved_tenantless_relation`) requires empty.
/// Grantees are named by their part in the test, not their suffixed names.
async fn relation_posture(admin: &PgPool, names: &PgNames, relation: &str) -> String {
    let qualified = format!("public.{relation}");
    let (rls, forced, policies): (bool, bool, Vec<String>) = sqlx::query_as(
        "SELECT relation.relrowsecurity, relation.relforcerowsecurity, \
                ARRAY(SELECT policy.polname::text || ':' || policy.polcmd::text \
                      FROM pg_catalog.pg_policy policy \
                      WHERE policy.polrelid = relation.oid ORDER BY 1) \
         FROM pg_catalog.pg_class relation \
         WHERE relation.oid = $1::text::regclass",
    )
    .bind(&qualified)
    .fetch_one(admin)
    .await
    .unwrap_or_else(|error| panic!("inspect {relation} row-level security: {error}"));
    let (request_privileges, request_column_access): (Vec<String>, bool) = sqlx::query_as(
        "SELECT ARRAY(SELECT privilege FROM pg_catalog.unnest(ARRAY['SELECT', 'INSERT', \
                        'UPDATE', 'DELETE', 'TRUNCATE', 'REFERENCES', 'TRIGGER']) privilege \
                      WHERE pg_catalog.has_table_privilege($1, $2::text::regclass, privilege)), \
                pg_catalog.has_any_column_privilege($1, $2::text::regclass, \
                  'SELECT, INSERT, UPDATE, REFERENCES')",
    )
    .bind(&names.request)
    .bind(&qualified)
    .fetch_one(admin)
    .await
    .unwrap_or_else(|error| {
        panic!("inspect the request login's privileges on {relation}: {error}")
    });
    // The same grantee walk as the boot check: the relation ACL (or the
    // owner's default when it has none) and every column ACL, owner excluded.
    let grantees: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT CASE WHEN grantee.oid = 0 THEN 'PUBLIC' \
                              ELSE pg_catalog.pg_get_userbyid(grantee.oid)::text END \
         FROM pg_catalog.pg_class relation \
         CROSS JOIN LATERAL ( \
           SELECT privilege.grantee AS oid \
           FROM aclexplode(COALESCE(relation.relacl, \
                                    acldefault('r', relation.relowner))) privilege \
           UNION \
           SELECT privilege.grantee \
           FROM pg_catalog.pg_attribute attribute \
           CROSS JOIN LATERAL aclexplode(attribute.attacl) privilege \
           WHERE attribute.attrelid = relation.oid \
         ) grantee \
         WHERE relation.oid = $1::text::regclass \
           AND grantee.oid <> relation.relowner \
         ORDER BY 1",
    )
    .bind(&qualified)
    .fetch_all(admin)
    .await
    .unwrap_or_else(|error| panic!("inspect the grantees of {relation}: {error}"));
    let grantees = grantees
        .into_iter()
        .map(|grantee| {
            if grantee == names.request {
                "request".to_string()
            } else if grantee == names.maintenance {
                "maintenance".to_string()
            } else if grantee == names.worker {
                "worker".to_string()
            } else {
                grantee
            }
        })
        .collect::<Vec<_>>();
    format!(
        "posture {relation} rls={rls} forced={forced} policies={policies:?} \
         request={request_privileges:?} request_column_access={request_column_access} \
         grantees={grantees:?}"
    )
}

/// Every row of the three relations, read by the superuser, so a probe that
/// was not rolled back shows.
async fn seeded_rows(admin: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT 'session_owners ' || session_id || '@' || owner_node || ' ' || claimed_at \
         FROM public.session_owners \
         UNION ALL \
         SELECT 'singleton_leases ' || deployment_id || '/' || job || '@' \
           || COALESCE(owner_node, '-') || '#' || term \
         FROM public.singleton_leases \
         UNION ALL \
         SELECT 'inventory_leases ' || provider || '/' || account || '/' || region || '/' \
           || deployment_id || '@' || COALESCE(owner_node, '-') || '#' || epoch \
           || ' budget=' || rate_budget_per_min \
         FROM public.inventory_leases \
         ORDER BY 1",
    )
    .fetch_all(admin)
    .await
    .expect("read the seeded rows")
}

/// An `sqlx::Any` pool on `database` as `username`, the pool type the
/// `ah_local_db` stores take.
async fn any_pool(
    admin_url: &str,
    database: &str,
    username: &str,
    password: &str,
) -> sqlx::AnyPool {
    sqlx::any::install_default_drivers();
    let mut url = url::Url::parse(admin_url).expect("DATABASE_URL is a URL");
    url.set_path(&format!("/{database}"));
    url.set_username(username).expect("set the login name");
    url.set_password(Some(password)).expect("set the login password");
    sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(url.as_str())
        .await
        .unwrap_or_else(|error| panic!("connect as {username} through sqlx::Any: {error}"))
}

/// The request path's own session insert (the control), as the hosted
/// placement runs it: `SessionStore::insert_on` in a transaction of the real
/// request login signed for organization A, with no owner node (`label`
/// `place(hosted)`), and with one (`place(owner-node)`), which a hosted
/// server never has. Each attempt is rolled back.
async fn request_session_inserts(request: &sqlx::AnyPool, org_a: &str) -> String {
    let tenant = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(org_a).expect("organization A is a UUID"),
    );
    let mut outcomes = Vec::new();
    for (label, owner_node) in [
        ("place(hosted)", None),
        ("place(owner-node)", Some("node-1")),
    ] {
        let mut transaction = request.begin().await.expect("begin the request insert");
        sqlx::query("SELECT pg_catalog.set_config('ah.org_id', $1, true)")
            .bind(org_a)
            .execute(&mut *transaction)
            .await
            .expect("sign the request insert");
        let record =
            ah_local_db::SessionRecord::new(SESSION_A_PLACED, "queued", "2026-12-10T00:00:00Z");
        let inserted = ah_local_db::SessionStore::new(request, &tenant)
            .with_owner_node(owner_node.map(str::to_string))
            .insert_on(&mut transaction, &record)
            .await;
        // Read back inside the same transaction: the hosted insert's row is
        // there, so the control proves a write, not just an absent error.
        let placed = match inserted {
            Ok(()) => probe_outcome(
                sqlx::query_scalar::<_, String>("SELECT id FROM public.sessions WHERE id = $1")
                    .bind(SESSION_A_PLACED)
                    .fetch_all(&mut *transaction)
                    .await,
            ),
            Err(error) => probe_outcome::<(), _>(Err(error)),
        };
        transaction.rollback().await.expect("roll the request insert back");
        outcomes.push(format!("{label}={placed}"));
    }
    format!("request signed-a {}", outcomes.join(" "))
}

/// The node login's own work through the real stores (the control): a
/// singleton lease taken, renewed, refused to a live peer, released, taken by
/// the peer with a bumped term and fenced against the old holder; an
/// inventory lease taken, renewed, read for its budget and released; and the
/// owner rows a replica writes and reads.
async fn node_login_work(node: &sqlx::AnyPool) -> Vec<String> {
    const TTL_SECS: i64 = 30;
    let singletons = ah_local_db::SingletonLeaseStore::new(node, DEPLOYMENT);
    let job = "reaper";
    let claimed = singletons.claim(job, "node-1", TTL_SECS).await;
    let term = claimed.as_ref().ok().copied().flatten();
    let renewed = match term {
        Some(term) => format!(
            "{:?}",
            singletons.renew(job, "node-1", term, TTL_SECS).await
        ),
        None => "skipped".to_string(),
    };
    let peer_claim = singletons.claim(job, "node-2", TTL_SECS).await;
    let released = match term {
        Some(term) => format!("{:?}", singletons.release(job, "node-1", term).await),
        None => "skipped".to_string(),
    };
    let peer_reclaim = singletons.claim(job, "node-2", TTL_SECS).await;
    let stale_renew = match term {
        Some(term) => format!(
            "{:?}",
            singletons.renew(job, "node-1", term, TTL_SECS).await
        ),
        None => "skipped".to_string(),
    };

    let inventories = ah_local_db::InventoryLeaseStore::new(node, DEPLOYMENT);
    let scope = ah_local_db::InventoryScope {
        provider: "aws".to_string(),
        account: "account-2".to_string(),
        region: "us-west-2".to_string(),
    };
    let inventory_claimed = inventories.claim(&scope, "node-1", TTL_SECS).await;
    let inventory_term = inventory_claimed.as_ref().ok().copied().flatten();
    let inventory_renewed = match inventory_term {
        Some(term) => format!(
            "{:?}",
            inventories.renew(&scope, "node-1", term, TTL_SECS).await
        ),
        None => "skipped".to_string(),
    };
    let budget = inventories.rate_budget_per_min(&scope).await;
    let inventory_released = match inventory_term {
        Some(term) => format!("{:?}", inventories.release(&scope, "node-1", term).await),
        None => "skipped".to_string(),
    };

    let mut connection = node.acquire().await.expect("acquire a node connection");
    let recorded = ah_local_db::SessionOwnerStore::record_owner_on(
        &mut connection,
        SESSION_A_UNOWNED,
        "node-1",
    )
    .await;
    let second = ah_local_db::SessionOwnerStore::record_owner_on(
        &mut connection,
        SESSION_A_UNOWNED,
        "node-2",
    )
    .await;
    drop(connection);
    let owners = ah_local_db::SessionOwnerStore::new(node);
    let owner = owners.owner_of(SESSION_A_UNOWNED).await;
    let owned = owners.owned_by("node-1").await.map(|owned| {
        let mut owned = owned.into_iter().collect::<Vec<_>>();
        owned.sort();
        owned
    });

    vec![
        format!(
            "node singleton_leases claim={claimed:?} renew={renewed} peer_claim={peer_claim:?} \
             release={released} peer_reclaim={peer_reclaim:?} stale_renew={stale_renew}"
        ),
        format!(
            "node inventory_leases claim={inventory_claimed:?} renew={inventory_renewed} \
             budget={budget:?} release={inventory_released}"
        ),
        format!(
            "node session_owners record={recorded:?} record_again={second:?} owner={owner:?} \
             owned_by_node_1={owned:?}"
        ),
    ]
}

/// Fails if a hosted migration leaves `session_owners`, `singleton_leases` or
/// `inventory_leases` reachable by anyone but their owner: if a request
/// transaction, signed for organization A or unsigned, can read any session
/// owner or lease, or insert, update or delete one (organization B's session
/// owners included); if the hosted session insert of organization A stops
/// working on the request login; or if the owning node login can no longer
/// take, renew and release a lease or record its sessions' owners.
#[tokio::test]
async fn request_login_cannot_reach_session_owners_or_hub_leases() {
    let mut log = TestLog::new("request_login_cannot_reach_session_owners_or_hub_leases");
    let admin_url = std::env::var("DATABASE_URL").ok().filter(|url| is_postgres_url(url)).expect(
        "DATABASE_URL must name a PostgreSQL database (run under \
         scripts/with-ephemeral-postgres.sh); refusing a vacuous pass",
    );
    let admin_options = PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let names = PgNames::with_suffix(&suffix);
    let node_role = node_login_role(&suffix);
    let database = format!("ah_migrate_hub_ha_{suffix}");
    let mut admin_connection = sqlx::PgConnection::connect_with(&admin_options)
        .await
        .expect("connect to the admin database");
    sqlx::raw_sql(&format!("CREATE DATABASE \"{database}\""))
        .execute(&mut admin_connection)
        .await
        .expect("create the fresh database");
    let mut migration_url = url::Url::parse(&admin_url).expect("DATABASE_URL is a URL");
    migration_url.set_path(&format!("/{database}"));
    log.record(&format!(
        "database={database} names={names:?} node={node_role}"
    ));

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
    // Two organizations with two sessions each: one owned by a replica, one
    // not owned yet. `session_owners` carries no organization of its own;
    // its rows belong to an organization through the session they name.
    for (org_id, label) in [(&org_a, "a"), (&org_b, "b")] {
        sqlx::query("INSERT INTO public.orgs (id, name, slug) VALUES ($1::uuid, $2, $3)")
            .bind(org_id)
            .bind(format!("Organization {label}"))
            .bind(format!("org-{label}-{suffix}"))
            .execute(&admin)
            .await
            .expect("seed one organization");
    }
    for (session_id, org_id) in [
        (SESSION_A, &org_a),
        (SESSION_A_UNOWNED, &org_a),
        (SESSION_B, &org_b),
        (SESSION_B_UNOWNED, &org_b),
    ] {
        sqlx::query(
            "INSERT INTO public.sessions (id, org_id, status, started_at) \
             VALUES ($1, $2::uuid, 'running', '2026-12-10T00:00:00Z')",
        )
        .bind(session_id)
        .bind(org_id)
        .execute(&admin)
        .await
        .expect("seed one session");
    }
    sqlx::raw_sql(&format!(
        "INSERT INTO public.session_owners (session_id, owner_node, claimed_at) \
           VALUES ('{SESSION_A}', 'node-1', '0'), ('{SESSION_B}', 'node-2', '0'); \
         INSERT INTO public.singleton_leases (deployment_id, job, owner_node, term, \
           lease_deadline) \
           VALUES ('{DEPLOYMENT}', '{SEEDED_JOB}', 'node-1', 7, '2999-01-01T00:00:00Z'); \
         INSERT INTO public.inventory_leases (provider, account, region, deployment_id, \
           owner_node, epoch, lease_deadline) \
           VALUES ('{provider}', '{account}', '{region}', '{DEPLOYMENT}', 'node-1', 3, \
             '2999-01-01T00:00:00Z')",
        provider = SEEDED_SCOPE.0,
        account = SEEDED_SCOPE.1,
        region = SEEDED_SCOPE.2,
    ))
    .execute(&admin)
    .await
    .expect("seed the owner rows and the leases");
    let seeded = seeded_rows(&admin).await;

    let mut observed = Vec::new();
    for relation in RELATIONS {
        observed.push(relation_posture(&admin, &names, relation).await);
    }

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
        for (relation, probes) in PROBED_RELATIONS {
            let mut outcomes = Vec::new();
            for probe in probes {
                let mut transaction = probe_transaction(&request, org_id).await;
                let outcome = probe.run(&mut transaction).await;
                transaction.rollback().await.expect("roll the request probe back");
                outcomes.push(format!("{}={outcome}", probe.label()));
            }
            observed.push(format!("request {label} {relation} {}", outcomes.join(" ")));
        }
    }
    request.close().await;

    // 2. The request path's own session insert, through the real store on the
    // same request login.
    let request_any = any_pool(
        &admin_url,
        &database,
        &names.request,
        REQUEST_LOGIN_PASSWORD,
    )
    .await;
    observed.push(request_session_inserts(&request_any, &org_a).await);
    request_any.close().await;
    let after_probes = seeded_rows(&admin).await;
    observed.push(format!(
        "rows unchanged by the request login={}",
        after_probes == seeded
    ));

    // 3. The node login: a non-superuser login that owns the three relations,
    // as a hub's node login owns its database's.
    sqlx::raw_sql(&format!(
        "CREATE ROLE {node_role} LOGIN PASSWORD '{NODE_LOGIN_PASSWORD}' NOSUPERUSER \
           NOBYPASSRLS NOCREATEDB NOCREATEROLE; \
         ALTER TABLE public.session_owners OWNER TO {node_role}; \
         ALTER TABLE public.singleton_leases OWNER TO {node_role}; \
         ALTER TABLE public.inventory_leases OWNER TO {node_role}"
    ))
    .execute(&admin)
    .await
    .expect("hand the three relations to a node login");
    let node = any_pool(&admin_url, &database, &node_role, NODE_LOGIN_PASSWORD).await;
    observed.extend(node_login_work(&node).await);
    node.close().await;
    log.record(&format!("seeded={seeded:#?}\nobserved={observed:#?}"));
    admin.close().await;

    sqlx::raw_sql(&format!("DROP DATABASE \"{database}\" WITH (FORCE)"))
        .execute(&mut admin_connection)
        .await
        .expect("drop the fresh database");
    for role in created_roles(&names).into_iter().chain([node_role]) {
        sqlx::raw_sql(&format!("DROP ROLE IF EXISTS {role}"))
            .execute(&mut admin_connection)
            .await
            .unwrap_or_else(|error| panic!("drop test role {role}: {error}"));
    }
    admin_connection.close().await.expect("close the admin connection");

    let mut expected = RELATIONS
        .iter()
        .map(|relation| {
            format!(
                "posture {relation} rls=false forced=false policies=[] request=[] \
                 request_column_access=false grantees=[]"
            )
        })
        .collect::<Vec<_>>();
    for label in ["signed-a", "unsigned"] {
        for (relation, probes) in PROBED_RELATIONS {
            let denied = probes
                .iter()
                .map(|probe| format!("{}=permission-denied", probe.label()))
                .collect::<Vec<_>>()
                .join(" ");
            expected.push(format!("request {label} {relation} {denied}"));
        }
    }
    expected.extend([
        format!(
            "request signed-a place(hosted)=ok:[\"{SESSION_A_PLACED}\"] \
             place(owner-node)=permission-denied"
        ),
        "rows unchanged by the request login=true".to_string(),
        "node singleton_leases claim=Ok(Some(LeaseTerm(1))) renew=Ok(true) \
         peer_claim=Ok(None) release=Ok(true) peer_reclaim=Ok(Some(LeaseTerm(2))) \
         stale_renew=Ok(false)"
            .to_string(),
        "node inventory_leases claim=Ok(Some(LeaseTerm(1))) renew=Ok(true) \
         budget=Ok(Some(60)) release=Ok(true)"
            .to_string(),
        format!(
            "node session_owners record=Ok(true) record_again=Ok(false) \
             owner=Ok(Some(\"node-1\")) owned_by_node_1=Ok([\"{SESSION_A}\", \
             \"{SESSION_A_UNOWNED}\"])"
        ),
    ]);
    assert_eq!(
        observed, expected,
        "session_owners, singleton_leases and inventory_leases must be the owner's alone: the \
         request login reads and writes none of them, signed or not, while its own session \
         insert still runs and the owning node login still takes, renews and releases its \
         leases and records its sessions' owners"
    );
    log.pass();
}
