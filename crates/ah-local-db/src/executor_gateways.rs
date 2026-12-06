// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor-gateway ownership coordinator — Durable-Execution-State-and-HA M5
//! (§4, axis 2).
//!
//! An executor serves multiple teams, so its single long-lived QUIC connection
//! cannot belong to any one team owner. Instead, an **executor gateway** owns
//! the connection for each executor it holds, independent of which teams that
//! executor serves (the team may be invisible at the QUIC handshake). The
//! [`ExecutorGatewayStore`] is the leaderless ownership coordinator over the
//! `executor_gateways` table, mirroring the axis-1
//! [`crate::shards::ShardStore`]:
//!
//! - **Leaderless claim.** A peer claims an unowned/expired row with a single
//!   atomic conditional `UPDATE` whose `WHERE` carries the claimability
//!   predicate (the portable form of `SELECT … FOR UPDATE SKIP LOCKED`). On
//!   PostgreSQL concurrent claimers contend on the row write-lock and exactly
//!   one wins; on SQLite the single-writer serialization gives the same
//!   "exactly one winner, epoch bumps once" guarantee. The claim bumps `epoch`,
//!   sets `owner_node`, and renews the DB-time deadline.
//! - **DB-time lease deadlines (§4).** Deadlines are computed and compared in
//!   **database time** ([`crate::db_time`]), never on application-host clocks.
//!   Renewal is fenced on `owner_node` + `epoch`.
//! - **Failover is reconnect + reassignment, never connection adoption.** A
//!   live QUIC connection terminates at one server instance and cannot be handed
//!   to a peer. On owner death the executor reconnects to another gateway, which
//!   claims its lease row (this store) and then reclaims that executor's
//!   in-flight command claims (see [`crate::commands`]).
//!
//! Ownership is committed only after certificate and `Hello` validation, but
//! before `HelloAck` publishes the connection as usable. This prevents two
//! gateways from acknowledging the same executor concurrently.
//!
//! ## The lease key: `(cell_id, executor_id, org_id)`
//!
//! An executor id alone does not name one executor. An attested executor id is
//! the cloud instance id, which is not unique across organizations, and an
//! instance re-enrolled into another organization keeps it. So a lease is one
//! row per cell, executor id **and** organization
//! (`20261001000001_executor_gateways_org_lease`): two organizations' executors
//! under one id each hold their own lease and epoch, on one gateway or on two,
//! and one's claim, renewal, release or expiry never fences or frees the
//! other's. Every statement of this store names the whole key
//! ([`LEASE_KEY`]).
//!
//! `org_id` is the organization the connection's validated SVID authorizes,
//! never a cleartext `Hello` claim: on the hosted backend it is
//! `issued_svids.tenant` of the exact serial the gateway validated at the mTLS
//! handshake, and [`ExecutorGatewayStore::claim_authorized`] refuses to bind a
//! lease to any other organization. On SQLite (the workstation access point)
//! it is the local fleet's tenant.
//!
//! ## Control plane
//!
//! On the hosted backend the relation belongs to the dedicated executor-gateway
//! login ([`hosted_executor_gateway_role`]). It carries the forced tenant floor
//! keyed on `org_id`, but no request traffic is served from it: the request
//! role holds no privilege on it and reads its own organization's rows only
//! through the SECURITY DEFINER presence resolver
//! [`HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION`] (see
//! [`ExecutorGatewayStore::list_active_for_team_on`]). The gateway, which
//! cannot sign an organization context, reaches it through one constant-true
//! policy scoped to its login, so every gateway statement names the
//! organization itself.

use sha2::{Digest, Sha256};
use sqlx::{AnyPool, Row};

use crate::connection::{Database, DatabaseBackend};
use crate::db_time::{backend_is_postgres, conn_is_postgres, db_now, db_now_conn, db_now_plus};
use crate::dialect::{portable, portable_conn, to_pg_placeholders};

/// Derive the dedicated hosted executor-gateway database login.
///
/// Durable-Execution-State-and-HA.md §4 runs the executor gateway as its own
/// deployment pool with its own database connection budget, separate from the
/// HTTP/API replicas and from the operations/command workers. On the hosted
/// backend it therefore connects (`AH_GATEWAY_DATABASE_URL`) as this
/// product-owned LOGIN role, which `ah-migrate` converges with every privileged
/// attribute disabled, no parent role (in particular not the platform worker,
/// whose cross-organization authority spans sessions, tasks, channel secrets
/// and tenant data keys) and exactly the control-plane privileges the gateway
/// uses: `server_nodes`, `executor_gateways`, by-serial `issued_svids`
/// lookups, `commands` claiming and `executor_features` writes.
///
/// Production keeps a readable stable name; isolated fixtures derive a bounded
/// digest from their platform worker role, exactly like
/// [`crate::hosted_session_delivery_worker_role`], so parallel fixtures never
/// share the cluster-global role.
pub fn hosted_executor_gateway_role(platform_worker_role: &str) -> crate::Result<String> {
    if platform_worker_role.is_empty()
        || !platform_worker_role
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(crate::Error::generic(
            "platform worker role must be a non-empty ASCII SQL identifier",
        ));
    }
    if platform_worker_role == "ah_worker" {
        return Ok("ah_executor_gateway".to_string());
    }
    let digest = format!("{:x}", Sha256::digest(platform_worker_role.as_bytes()));
    Ok(format!("ah_executor_gateway_{}", &digest[..16]))
}

/// The hosted gateway's policy on `executor_gateways`: `ALL`, scoped to the
/// gateway login, `USING (true) WITH CHECK (true)`. The gateway serves every
/// organization and cannot sign an organization context, so the organization
/// is part of every one of its statements instead ([`LEASE_KEY`]).
pub const HOSTED_EXECUTOR_GATEWAY_POLICY: &str = "ah_executor_gateway";

/// The SELECT-only policy on `executor_gateways` through which the owner of
/// the presence resolver ([`HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION`], the
/// platform schema-owner role) reads it. It never applies to the request role.
pub const HOSTED_EXECUTOR_GATEWAY_PRESENCE_POLICY: &str = "ah_owner_executor_gateway_presence";

/// The hosted gateway's SELECT-only policy on `issued_svids`. The gateway
/// looks up the SVID a connection presents by serial before it knows the
/// organization, so it reads every organization's rows; it can write none.
pub const HOSTED_ISSUED_SVIDS_GATEWAY_POLICY: &str = "ah_executor_gateway_svid_lookup";

/// The hosted gateway's policy on the platform-registered `commands` queue:
/// `ALL`, scoped to the gateway login, `USING (true) WITH CHECK (true)`. Its
/// privileges bound it further (SELECT, DELETE and UPDATE of
/// [`HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS`] only).
pub const HOSTED_COMMANDS_GATEWAY_POLICY: &str = "ah_executor_gateway_dispatch";

/// The `commands` columns the gateway may update: the claim, dispatch and
/// result bookkeeping of [`crate::CommandStore`] (claim, `mark_sent`,
/// terminal marks, `record_failure`, TTL dead-lettering and expired-claim
/// reclaim). Sorted. The command's identity, organization, executor, fencing
/// tuple, verb and payload are not among them.
pub const HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS: [&str; 8] = [
    "attempt_count",
    "claim_deadline",
    "claim_owner",
    "completed_at",
    "error_class",
    "next_attempt_at",
    "result",
    "state",
];

/// Name of the hosted presence resolver: a SECURITY DEFINER function in
/// `public`, owned by the platform schema-owner role, with a pinned
/// `search_path` and EXECUTE granted only to the request role. It returns the
/// calling transaction's signed organization's own `executor_gateways` leases,
/// each bound to an issued SVID of that organization, and nothing without a
/// signed organization. `ah-migrate` converges it and the real-hosted boot
/// check in ah-rest-server refuses startup when its hardening drifts.
pub const HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION: &str = "executor_gateway_presence";

/// The presence resolver's result type as `pg_get_function_result` prints it:
/// the connection-ownership columns, the lease's organization included.
pub const HOSTED_EXECUTOR_GATEWAY_PRESENCE_RESULT: &str = "TABLE(cell_id text, executor_id text, \
     org_id text, owner_node text, epoch integer, lease_deadline text, svid_serial text)";

/// The presence resolver's pinned `search_path` (`pg_catalog` first, so no
/// object in `public` can shadow a built-in operator or function in its body).
pub const HOSTED_EXECUTOR_GATEWAY_PRESENCE_SEARCH_PATH: &str = "pg_catalog, public";

/// The presence resolver's exact SQL body, for the platform security schema
/// `security_schema` (an already-quoted identifier).
///
/// A lease row is returned only when it is the signed organization's own
/// (`gateway.org_id`) **and** its `svid_serial` names an `issued_svids` row
/// for the row's own `executor_id` and organization. Both organization
/// predicates are the boundary, not a convenience:
///
/// * the resolver runs as the schema-owner role, which the platform makes a
///   member of the maintenance role and which reads the relation through its
///   own constant-true SELECT policy, so row security narrows nothing here;
/// * one executor id holds one lease per organization, so the SVID predicate
///   alone would also return a lease of another organization whose bound
///   serial happened to be the caller's (the gateway login, whose policy is
///   organization-agnostic, is the only writer, and
///   [`ExecutorGatewayStore::claim_authorized`] refuses that binding; the
///   resolver does not rely on it).
///
/// Without a signed organization `current_org_id()` is NULL and nothing
/// matches. Liveness, revocation, expiry and the team predicate are the
/// caller's (see [`ExecutorGatewayStore::list_active_for_team_on`]), in the
/// same signed transaction.
pub fn hosted_executor_gateway_presence_body(security_schema: &str) -> String {
    format!(
        "
    SELECT gateway.cell_id, gateway.executor_id, gateway.org_id, gateway.owner_node,
           gateway.epoch, gateway.lease_deadline, gateway.svid_serial
    FROM public.executor_gateways AS gateway
    JOIN public.issued_svids AS svid
      ON svid.serial_hex = gateway.svid_serial
     AND svid.vm_id = gateway.executor_id
     AND svid.tenant = gateway.org_id
    WHERE gateway.org_id = {security_schema}.current_org_id()
"
    )
}

/// Name of the hosted gateway's session-placement predicate: a SECURITY
/// DEFINER function in `public`, owned by the platform schema-owner role,
/// with a pinned `search_path` and EXECUTE granted only to the gateway login
/// ([`hosted_executor_gateway_role`]). It answers one question and nothing
/// else: is the session `p_session_id` placed on the executor `p_executor_id`
/// of the organization `p_org_id`, and is that placement still live
/// (`assigned` or `running`)?
///
/// The gateway issues an executor its session's recording-upload token only
/// for such a session (Self-Hosted-Fleet.md §3.5, "The executor's recording
/// credential"). The placement row is `hosted_executor_assignments`, a class
/// P relation the gateway login has no grant on and must not get one: it
/// holds every organization's placements and their request payloads. The
/// predicate returns only a boolean for a triple the gateway names, and the
/// gateway names only the SVID-proven executor and organization of the
/// connection asking. `ah-migrate` converges it and the real-hosted boot check
/// in ah-rest-server refuses startup when its hardening drifts.
pub const HOSTED_GATEWAY_SESSION_PLACEMENT_FUNCTION: &str = "executor_session_placement_is_live";

/// The predicate's argument list as `pg_get_function_arguments` prints it.
pub const HOSTED_GATEWAY_SESSION_PLACEMENT_ARGUMENTS: &str =
    "p_org_id text, p_executor_id text, p_session_id text";

/// The predicate's argument types alone, its identity in ACL statements.
pub const HOSTED_GATEWAY_SESSION_PLACEMENT_ARGUMENT_TYPES: &str = "text, text, text";

/// The predicate's result type as `pg_get_function_result` prints it.
pub const HOSTED_GATEWAY_SESSION_PLACEMENT_RESULT: &str = "boolean";

/// The predicate's pinned `search_path` (`pg_catalog` first, so no object in
/// `public` can shadow a built-in operator or function in its body).
pub const HOSTED_GATEWAY_SESSION_PLACEMENT_SEARCH_PATH: &str = "pg_catalog, public";

/// The SELECT-only policy on `hosted_executor_assignments` through which the
/// predicate's owner (the platform schema-owner role) reads the placement
/// rows. It never applies to the request, worker or gateway login.
pub const HOSTED_GATEWAY_SESSION_PLACEMENT_POLICY: &str = "ah_owner_executor_session_placement";

/// The predicate's exact SQL body. A placement is the session's own row
/// (`session_id`) or the row of the session it runs as on the executor
/// (`executor_session_id`), as `recording_upload_auth::placed_on` reads it on
/// SQLite; every predicate is part of the boundary, since the owner reads the
/// relation through its own constant-true policy.
pub const HOSTED_GATEWAY_SESSION_PLACEMENT_BODY: &str = "
    SELECT EXISTS (
        SELECT 1
        FROM public.hosted_executor_assignments AS assignment
        WHERE assignment.org_id = p_org_id
          AND assignment.executor_id = p_executor_id
          AND (assignment.session_id = p_session_id
               OR assignment.executor_session_id = p_session_id)
          AND assignment.status IN ('assigned', 'running')
    )
";

/// Ask the hosted session-placement predicate
/// ([`HOSTED_GATEWAY_SESSION_PLACEMENT_FUNCTION`]) whether `session_id` is
/// live on `org_id`'s executor `executor_id`. PostgreSQL only, on the gateway
/// login; a SQLite gateway reads `hosted_executor_assignments` directly.
pub async fn hosted_gateway_session_placement_is_live(
    pool: &AnyPool,
    org_id: &str,
    executor_id: &str,
    session_id: &str,
) -> GatewayResult<bool> {
    let live: bool = sqlx::query_scalar(&format!(
        "SELECT {HOSTED_GATEWAY_SESSION_PLACEMENT_FUNCTION}($1, $2, $3)"
    ))
    .bind(org_id)
    .bind(executor_id)
    .bind(session_id)
    .fetch_one(pool)
    .await?;
    Ok(live)
}

/// Name of the hosted gateway's compute-order listing: a SECURITY DEFINER
/// function in `public` (owned by the platform schema-owner role, pinned
/// `search_path`, EXECUTE granted only to the gateway login,
/// [`hosted_executor_gateway_role`]) that returns the **approved compute
/// orders** of the organization `p_org_id`, oldest first: for each, the
/// request id, the instant of its approving decision and the order itself
/// (`specs/Fleet-Balance/Compute-Remedies.md` § 7, FBAL-AREQ9; milestone AQ8).
///
/// The gateway verifies an order when a machine its organization enrolled
/// after the approval connects (`ah_rest_server::compute_orders`). The orders
/// are approval requests in `login_requests`, a forced-RLS tenant relation only
/// the signed request role reads, and the gateway cannot sign an organization
/// context. So the gateway holds nothing on the relation, and this listing shows it no
/// login request, pending or undecided approval, step text, evidence or
/// decider: only the completed, approved requests that carry an order, and of
/// those only the order and its approval instant. The gateway names only the
/// organization the connection's verified SVID authorizes.
pub const HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_FUNCTION: &str = "compute_orders_for_enrollment";

/// The listing's argument list as `pg_get_function_arguments` prints it.
pub const HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_ARGUMENTS: &str = "p_org_id text";

/// The listing's argument types alone, its identity in ACL statements.
pub const HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_ARGUMENT_TYPES: &str = "text";

/// The listing's result type as `pg_get_function_result` prints it.
pub const HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_RESULT: &str =
    "TABLE(request_id bigint, approved_at text, compute_order text)";

/// The pinned `search_path` of both compute-order definers (`pg_catalog`
/// first, so no object in `public` can shadow a built-in in their bodies).
pub const HOSTED_COMPUTE_ORDER_DEFINER_SEARCH_PATH: &str = "pg_catalog, public";

/// The listing's exact SQL body. Every predicate is part of the boundary: the
/// owner reads `login_requests` through its own constant-true policy
/// ([`HOSTED_COMPUTE_ORDER_OWNER_READ_POLICY`]). A verified order is listed
/// too, because the executors it took count as taken for every other order.
pub const HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_BODY: &str = "
    SELECT request.id::bigint,
           request.approval::jsonb #>> '{decision,decidedAt}',
           (request.approval::jsonb -> 'order')::text
    FROM public.login_requests AS request
    WHERE request.org_id = p_org_id
      AND request.kind = 'approval'
      AND request.status = 'completed'
      AND request.approval IS NOT NULL
      AND request.approval::jsonb #>> '{decision,outcome}' = 'approved'
      AND jsonb_typeof(request.approval::jsonb -> 'order') = 'object'
    ORDER BY request.id
";

/// Name of the hosted gateway's compute-order match recorder: a SECURITY
/// DEFINER PL/pgSQL function, hardened as
/// [`HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_FUNCTION`] and executable by the
/// gateway login alone, that records the executor `p_executor_id` on line
/// `p_line` of the approved compute order `p_request_id` of the organization
/// `p_org_id`, at `p_at`, and marks the order verified when every machine line
/// then has its quantity. It returns whether it recorded the match and whether
/// the order is now verified.
///
/// Whether the executor *matches* the line (operating system, architecture,
/// cores, memory) and enrolled after the approval is decided by the gateway
/// (`ah_rest_server::compute_orders`), which reads the enrollment instant from
/// the issuance store itself. What the recorder enforces is what keeps a
/// gateway from doing more than add that one machine to that one order: it
/// writes only the order's `verification` (nothing else of the request), only
/// of a completed, approved request of the named organization that carries
/// an order not yet verified, only on a line that names a machine and still
/// wants one, and only for an executor no order of the organization holds
/// yet. The row is locked first, so two machines enrolling together cannot
/// both take a line's last place. Before that it takes a transaction-scoped
/// advisory lock keyed by the organization
/// (<https://www.postgresql.org/docs/current/functions-admin.html#FUNCTIONS-ADVISORY-LOCKS>):
/// the "no order holds the executor yet" check reads every order of the
/// organization, so without it one executor recorded concurrently on two
/// different orders (two connections of the same machine) would lock two
/// different rows and could count on both. Each statement of a VOLATILE
/// PL/pgSQL function takes a fresh snapshot under READ COMMITTED, so the check
/// after the lock sees what the previous holder committed.
pub const HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_FUNCTION: &str = "compute_order_record_enrollment";

/// The recorder's argument list as `pg_get_function_arguments` prints it.
pub const HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_ARGUMENTS: &str =
    "p_org_id text, p_executor_id text, p_request_id bigint, p_line integer, p_at text";

/// The recorder's argument types alone, its identity in ACL statements.
pub const HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_ARGUMENT_TYPES: &str =
    "text, text, bigint, integer, text";

/// The recorder's result type as `pg_get_function_result` prints it.
pub const HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_RESULT: &str =
    "TABLE(recorded boolean, verified boolean)";

/// The recorder's exact PL/pgSQL body. The shape it writes is the one
/// `ah_rest_api_contract::OrderVerification` serializes: `matches`, each
/// `{executorId, line, at}`, and `verifiedAt` once every machine line (a line
/// with an `expect` object) has `quantity` matches.
pub const HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_BODY: &str = "
DECLARE
    v_approval jsonb;
    v_order jsonb;
    v_line jsonb;
    v_matches jsonb;
    v_verified boolean;
BEGIN
    IF p_org_id IS NULL OR p_executor_id IS NULL OR btrim(p_executor_id) = ''
       OR p_request_id IS NULL OR p_line IS NULL OR p_line < 0 OR p_at IS NULL THEN
        RETURN QUERY SELECT false, false;
        RETURN;
    END IF;
    PERFORM pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtextextended(
        'compute_order_record_enrollment:' || p_org_id, 0));
    SELECT request.approval::jsonb INTO v_approval
      FROM public.login_requests AS request
     WHERE request.id = p_request_id
       AND request.org_id = p_org_id
       AND request.kind = 'approval'
       AND request.status = 'completed'
       AND request.approval IS NOT NULL
       FOR UPDATE;
    IF v_approval IS NULL
       OR (v_approval #>> '{decision,outcome}') IS DISTINCT FROM 'approved' THEN
        RETURN QUERY SELECT false, false;
        RETURN;
    END IF;
    v_order := v_approval -> 'order';
    IF jsonb_typeof(v_order) IS DISTINCT FROM 'object'
       OR (v_order #>> '{verification,verifiedAt}') IS NOT NULL
       OR jsonb_typeof(v_order -> 'lines') IS DISTINCT FROM 'array' THEN
        RETURN QUERY SELECT false, false;
        RETURN;
    END IF;
    v_line := v_order -> 'lines' -> p_line;
    IF v_line IS NULL OR jsonb_typeof(v_line -> 'expect') IS DISTINCT FROM 'object' THEN
        RETURN QUERY SELECT false, false;
        RETURN;
    END IF;
    v_matches := COALESCE(v_order #> '{verification,matches}', '[]'::jsonb);
    IF jsonb_typeof(v_matches) IS DISTINCT FROM 'array' THEN
        RETURN QUERY SELECT false, false;
        RETURN;
    END IF;
    IF EXISTS (
        SELECT 1
          FROM public.login_requests AS other,
               jsonb_array_elements(
                   CASE WHEN jsonb_typeof(other.approval::jsonb #> '{order,verification,matches}') = 'array'
                        THEN other.approval::jsonb #> '{order,verification,matches}'
                        ELSE '[]'::jsonb END) AS taken(entry)
         WHERE other.org_id = p_org_id
           AND other.kind = 'approval'
           AND other.status = 'completed'
           AND other.approval IS NOT NULL
           AND taken.entry ->> 'executorId' = p_executor_id) THEN
        RETURN QUERY SELECT false, false;
        RETURN;
    END IF;
    IF (SELECT count(*) FROM jsonb_array_elements(v_matches) AS held(entry)
         WHERE held.entry ->> 'line' = p_line::text)
       >= COALESCE((v_line ->> 'quantity')::integer, 0) THEN
        RETURN QUERY SELECT false, false;
        RETURN;
    END IF;
    v_matches := v_matches || jsonb_build_array(jsonb_build_object(
        'executorId', p_executor_id, 'line', p_line, 'at', p_at));
    v_verified := NOT EXISTS (
        SELECT 1
          FROM jsonb_array_elements(v_order -> 'lines') WITH ORDINALITY AS wanted(item, item_number)
         WHERE jsonb_typeof(wanted.item -> 'expect') = 'object'
           AND (SELECT count(*) FROM jsonb_array_elements(v_matches) AS held(entry)
                 WHERE held.entry ->> 'line' = (wanted.item_number - 1)::text)
               < COALESCE((wanted.item ->> 'quantity')::integer, 0));
    v_order := jsonb_set(v_order, '{verification}',
        jsonb_build_object('matches', v_matches)
        || CASE WHEN v_verified THEN jsonb_build_object('verifiedAt', p_at)
                ELSE '{}'::jsonb END);
    UPDATE public.login_requests AS request
       SET approval = jsonb_set(v_approval, '{order}', v_order)::text
     WHERE request.id = p_request_id
       AND request.org_id = p_org_id;
    RETURN QUERY SELECT true, v_verified;
END
";

/// The SELECT-only policy on `login_requests` through which the compute-order
/// definers' owner (the platform schema-owner role) reads the requests. It
/// never applies to the request, worker or gateway login; the definers'
/// bodies are the boundary.
pub const HOSTED_COMPUTE_ORDER_OWNER_READ_POLICY: &str = "ah_owner_compute_order_enrollment";

/// The UPDATE-only policy on `login_requests` through which the recorder's
/// owner writes the order's verification. The owner's only write privilege on
/// the relation is UPDATE of the `approval` column.
pub const HOSTED_COMPUTE_ORDER_OWNER_UPDATE_POLICY: &str =
    "ah_owner_compute_order_enrollment_update";

/// An approved compute order as [`hosted_compute_orders_for_enrollment`]
/// lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedComputeOrder {
    /// The approval request's id.
    pub request_id: i64,
    /// The approving decision's instant (ISO 8601), as the request recorded it.
    pub approved_at: Option<String>,
    /// The order (`ah_rest_api_contract::PreparedOrder` as JSON).
    pub order: Option<String>,
}

/// List the approved compute orders of `org_id` through
/// [`HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_FUNCTION`], oldest first.
/// PostgreSQL only, on the gateway login; a SQLite gateway reads the requests
/// through `LoginRequestStore`.
pub async fn hosted_compute_orders_for_enrollment(
    pool: &AnyPool,
    org_id: &str,
) -> crate::Result<Vec<HostedComputeOrder>> {
    use sqlx::Row as _;
    let rows = sqlx::query(&format!(
        "SELECT request_id, approved_at, compute_order \
         FROM {HOSTED_COMPUTE_ORDERS_FOR_ENROLLMENT_FUNCTION}($1)"
    ))
    .bind(org_id)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(HostedComputeOrder {
                request_id: row.try_get("request_id")?,
                approved_at: row.try_get("approved_at")?,
                order: row.try_get("compute_order")?,
            })
        })
        .collect::<std::result::Result<Vec<_>, sqlx::Error>>()
        .map_err(Into::into)
}

/// Record `executor_id` on line `line` of `org_id`'s approved compute order
/// `request_id`, at `at`, through
/// [`HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_FUNCTION`]. `None`: nothing was
/// recorded (the order is not an approved, unverified order of that
/// organization, the line names no machine or has its quantity, or an order
/// already holds the executor). `Some(verified)`: recorded, and whether the
/// order is now verified.
pub async fn hosted_record_compute_order_enrollment(
    pool: &AnyPool,
    org_id: &str,
    executor_id: &str,
    request_id: i64,
    line: i32,
    at: &str,
) -> crate::Result<Option<bool>> {
    let (recorded, verified): (bool, bool) = sqlx::query_as(&format!(
        "SELECT recorded, verified \
         FROM {HOSTED_COMPUTE_ORDER_RECORD_ENROLLMENT_FUNCTION}($1, $2, $3, $4, $5)"
    ))
    .bind(org_id)
    .bind(executor_id)
    .bind(request_id)
    .bind(line)
    .bind(at)
    .fetch_one(pool)
    .await?;
    Ok(recorded.then_some(verified))
}

/// Every table privilege the hosted executor gateway exercises, as
/// `(relation, privilege)`: node registration and heartbeat, connection
/// ownership, the presented SVID's by-serial lookup, command claiming,
/// dispatch bookkeeping and retention, the capability inventory it
/// replaces on `Hello` and clears on disconnect, and the credential grants its
/// executors redeem. `commands` UPDATE is column-scoped
/// ([`HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS`]), and so are the inventory's
/// health update ([`crate::HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS`])
/// and the grant burn ([`crate::HOSTED_CREDENTIAL_GRANTS_GATEWAY_UPDATE_COLUMNS`]);
/// each is checked separately.
const EXECUTOR_GATEWAY_TABLE_PRIVILEGES: [(&str, &str); 13] = [
    ("server_nodes", "SELECT"),
    ("server_nodes", "INSERT"),
    ("server_nodes", "UPDATE"),
    ("executor_gateways", "SELECT"),
    ("executor_gateways", "INSERT"),
    ("executor_gateways", "UPDATE"),
    ("issued_svids", "SELECT"),
    ("commands", "SELECT"),
    ("commands", "DELETE"),
    ("executor_features", "SELECT"),
    ("executor_features", "INSERT"),
    ("executor_features", "DELETE"),
    ("executor_credential_grants", "SELECT"),
];

/// Startup probe of the shared fleet database for the production executor
/// gateway (`ah server executor-gateway`, `AH_GATEWAY_DATABASE_URL`).
///
/// It fails fast, before the gateway accepts a connection, when the login
/// cannot run the gateway: every relation the gateway reads must exist in its
/// current shape and be readable, and the login must hold every privilege the
/// gateway later exercises ([`EXECUTOR_GATEWAY_TABLE_PRIVILEGES`], UPDATE of
/// each [`HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS`] column, of each
/// [`crate::HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS`] column and of
/// each [`crate::HOSTED_CREDENTIAL_GRANTS_GATEWAY_UPDATE_COLUMNS`] column). On a
/// converged hosted catalog only the dedicated gateway login
/// ([`hosted_executor_gateway_role`]) passes: the request role holds nothing on
/// `server_nodes` or `executor_gateways`, and the session delivery worker and
/// the platform worker hold nothing on the gateway's relations.
///
/// A SQLite database (the workstation access point) has no roles, so the probe
/// is a no-op there.
pub async fn verify_executor_gateway_database(database: &Database) -> crate::Result<()> {
    if database.backend() != DatabaseBackend::Postgres {
        return Ok(());
    }
    let pool = database.pool();
    for statement in [
        "SELECT node_id FROM server_nodes WHERE 1 = 0",
        "SELECT executor_id, org_id, svid_serial FROM executor_gateways WHERE 1 = 0",
        "SELECT serial_hex, tenant, revoked_at FROM issued_svids WHERE 1 = 0",
        "SELECT command_id, org_id, state FROM commands WHERE 1 = 0",
        "SELECT executor_id, org_id FROM executor_features WHERE 1 = 0",
        "SELECT command_id, org_id, executor_id, secret_sha256, sealed_bundle, redeemed_at FROM executor_credential_grants WHERE 1 = 0",
    ] {
        sqlx::query(statement).execute(pool).await.map_err(|error| {
            crate::Error::generic(format!(
                "shared fleet database schema/permissions are not ready for the executor \
                 gateway (`{statement}`): {error}"
            ))
        })?;
    }
    // `sqlx::Any` binds no arrays, so every privilege is its own probe; this
    // runs once, at gateway startup.
    let mut missing = Vec::new();
    for (relation, privilege) in EXECUTOR_GATEWAY_TABLE_PRIVILEGES {
        let held: bool = sqlx::query_scalar("SELECT has_table_privilege($1, $2)")
            .bind(relation)
            .bind(privilege)
            .fetch_one(pool)
            .await
            .map_err(|error| {
                crate::Error::generic(format!(
                    "inspect the executor gateway's {privilege} privilege on {relation}: {error}"
                ))
            })?;
        if !held {
            missing.push(format!("{privilege} on {relation}"));
        }
    }
    let column_updates = HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS
        .iter()
        .map(|column| ("commands", *column))
        .chain(
            crate::HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS
                .iter()
                .map(|column| ("executor_features", *column)),
        )
        .chain(
            crate::HOSTED_CREDENTIAL_GRANTS_GATEWAY_UPDATE_COLUMNS
                .iter()
                .map(|column| ("executor_credential_grants", *column)),
        );
    for (relation, column) in column_updates {
        let held: bool = sqlx::query_scalar("SELECT has_column_privilege($1, $2, 'UPDATE')")
            .bind(relation)
            .bind(column)
            .fetch_one(pool)
            .await
            .map_err(|error| {
                crate::Error::generic(format!(
                    "inspect the executor gateway's UPDATE privilege on {relation}.{column}: \
                     {error}"
                ))
            })?;
        if !held {
            missing.push(format!("UPDATE on {relation}.{column}"));
        }
    }
    if !missing.is_empty() {
        return Err(crate::Error::generic(format!(
            "the shared fleet database login cannot run the executor gateway; it lacks {}. \
             Connect AH_GATEWAY_DATABASE_URL as the dedicated executor-gateway login \
             (`ah_executor_gateway`)",
            missing.join(", ")
        )));
    }
    Ok(())
}

/// A `executor_gateways` row: one organization's lease on one executor id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorGateway {
    pub cell_id: String,
    pub executor_id: String,
    /// The organization whose executor this lease is for: the tenant of the
    /// issued SVID the connection presented (on SQLite, the local fleet's
    /// tenant). Part of the lease key.
    pub org_id: String,
    pub owner_node: Option<String>,
    pub epoch: i64,
    pub lease_deadline: Option<String>,
    /// Exact issued-SVID serial on the current connection. On the hosted
    /// backend its `issued_svids.tenant` is [`Self::org_id`].
    pub svid_serial: Option<String>,
}

/// Errors specific to the gateway coordinator.
#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("no executor_gateways row for executor {0:?}")]
    NotFound(String),
    /// [`ExecutorGatewayStore::claim_authorized`] was asked to bind a lease to
    /// an organization (or executor) the presented SVID does not authorize.
    #[error(
        "SVID serial {serial:?} is not an issuance of executor {executor_id:?} for the \
         lease's organization"
    )]
    SvidNotForLease { serial: String, executor_id: String },
}

/// Result alias.
pub type GatewayResult<T> = std::result::Result<T, GatewayError>;

/// Outcome of an [`ExecutorGatewayStore::claim`] attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayClaim {
    /// `true` when this node won the claim (the row was unowned/expired and this
    /// call bumped the epoch + took ownership).
    pub claimed: bool,
    /// The epoch AFTER the attempt.
    pub epoch: i64,
    /// The owning node AFTER the attempt.
    pub owner_node: Option<String>,
}

/// The lease key every statement of [`ExecutorGatewayStore`] names: the cell,
/// the executor id and the organization, bound in that order. A predicate on
/// the executor id alone would claim, renew, release or read another
/// organization's lease under the same id.
const LEASE_KEY: &str = "cell_id = ? AND executor_id = ? AND org_id = ?";

/// Leaderless executor-gateway ownership coordinator over the
/// `executor_gateways` table.
pub struct ExecutorGatewayStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> ExecutorGatewayStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Ensure a lease row exists for `(cell_id, executor_id, org_id)`, unowned
    /// and at epoch 0. Idempotent; never resets an existing row.
    pub async fn ensure(
        &self,
        cell_id: &str,
        executor_id: &str,
        org_id: &str,
    ) -> GatewayResult<()> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO executor_gateways
                (cell_id, executor_id, org_id, owner_node, epoch, lease_deadline)
            VALUES (?, ?, ?, NULL, 0, ?)
            ON CONFLICT (cell_id, executor_id, org_id) DO NOTHING
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(cell_id)
            .bind(executor_id)
            .bind(org_id)
            .bind(&now)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// **Leaderless claim (§4).** Claim `org_id`'s lease on `executor_id` for
    /// `node_id` if it is unowned, already owned by this node, or its lease has
    /// expired in **database time**. A win bumps `epoch`, sets
    /// `owner_node = node_id`, and renews `lease_deadline = db_now + ttl`. Ensures
    /// the row first so a never-before-seen executor is claimable on first
    /// connect. Another organization's lease under the same executor id is a
    /// different row: this claim never takes, bumps or fences it.
    ///
    /// The claim is a single atomic conditional `UPDATE`: on PostgreSQL the row
    /// write-lock makes the loser skip; on SQLite the single-writer
    /// serialization gives the same guarantee. Expiry is decided by
    /// `lease_deadline < db_now` evaluated **on the database**, never a host
    /// clock.
    pub async fn claim(
        &self,
        cell_id: &str,
        executor_id: &str,
        org_id: &str,
        node_id: &str,
        ttl_secs: i64,
    ) -> GatewayResult<GatewayClaim> {
        self.ensure(cell_id, executor_id, org_id).await?;
        let now = db_now(self.pool).await?;
        let deadline = db_now_plus(self.pool, ttl_secs).await?;
        let update_sql = format!(
            r#"
            UPDATE executor_gateways
               SET owner_node = ?,
                   epoch = epoch + 1,
                   lease_deadline = ?
             WHERE {LEASE_KEY}
               AND ( owner_node IS NULL
                     OR owner_node = ?
                     OR lease_deadline IS NULL
                     OR lease_deadline < ? )
            "#
        );

        // Fix #7: report the epoch/owner produced by THIS claim, not a separate
        // `get()`. On PostgreSQL use `RETURNING`; on SQLite read inside the same
        // transaction as the conditional update so a racing peer claim cannot
        // interleave between the write and the read. The `claimed` bool (rows
        // affected) was already sound — only the reported epoch/owner were racy.
        if backend_is_postgres(self.pool).await? {
            let sql = to_pg_placeholders(&format!("{update_sql} RETURNING epoch, owner_node"));
            let returned = sqlx::query(&sql)
                .bind(node_id)
                .bind(&deadline)
                .bind(cell_id)
                .bind(executor_id)
                .bind(org_id)
                .bind(node_id)
                .bind(&now)
                .fetch_optional(self.pool)
                .await?;
            return match returned {
                Some(row) => Ok(GatewayClaim {
                    claimed: true,
                    epoch: row.try_get("epoch")?,
                    owner_node: row.try_get("owner_node")?,
                }),
                None => {
                    let g = self
                        .get(cell_id, executor_id, org_id)
                        .await?
                        .ok_or_else(|| GatewayError::NotFound(executor_id.to_string()))?;
                    Ok(GatewayClaim {
                        claimed: false,
                        epoch: g.epoch,
                        owner_node: g.owner_node,
                    })
                }
            };
        }

        // SQLite: serialized writers. Conditional update + read of the resulting
        // epoch/owner in ONE transaction so no sibling claim can interleave.
        let read_sql = format!("SELECT epoch, owner_node FROM executor_gateways WHERE {LEASE_KEY}");
        let mut tx = self.pool.begin().await?;
        let affected = sqlx::query(&update_sql)
            .bind(node_id)
            .bind(&deadline)
            .bind(cell_id)
            .bind(executor_id)
            .bind(org_id)
            .bind(node_id)
            .bind(&now)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let row = sqlx::query(&read_sql)
            .bind(cell_id)
            .bind(executor_id)
            .bind(org_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| GatewayError::NotFound(executor_id.to_string()))?;
        let epoch: i64 = row.try_get("epoch")?;
        let owner_node: Option<String> = row.try_get("owner_node")?;
        tx.commit().await?;
        Ok(GatewayClaim {
            claimed: affected > 0,
            epoch,
            owner_node,
        })
    }

    /// Claim a hosted executor connection's lease and bind the winning lease to
    /// the exact active SVID used at the mTLS handshake. Placement only
    /// considers these bound rows, never an unqualified executor id.
    ///
    /// `org_id` must be the organization `svid_serial` authorizes: the gateway
    /// passes the tenant it resolved from that serial
    /// (`authoritative_executor_tenant` in the access point), never a `Hello`
    /// claim. On PostgreSQL, where the issuance record is the authority, the
    /// claim refuses ([`GatewayError::SvidNotForLease`]) before writing
    /// anything unless `issued_svids` has that serial for this executor id and
    /// this organization. SQLite (the workstation access point) keys the lease
    /// by its single fleet tenant, which is not an issuance tenant, so there
    /// the binding is not cross-checked.
    pub async fn claim_authorized(
        &self,
        cell_id: &str,
        executor_id: &str,
        org_id: &str,
        node_id: &str,
        ttl_secs: i64,
        svid_serial: &str,
    ) -> GatewayResult<GatewayClaim> {
        self.ensure_serial_authorizes_lease(executor_id, org_id, svid_serial).await?;
        let claim = self.claim(cell_id, executor_id, org_id, node_id, ttl_secs).await?;
        if claim.claimed {
            let sql = portable(
                self.pool,
                &format!(
                    "UPDATE executor_gateways SET svid_serial = ? \
                     WHERE {LEASE_KEY} AND owner_node = ? AND epoch = ?"
                ),
            )
            .await?;
            let affected = sqlx::query(&sql)
                .bind(svid_serial)
                .bind(cell_id)
                .bind(executor_id)
                .bind(org_id)
                .bind(node_id)
                .bind(claim.epoch)
                .execute(self.pool)
                .await?
                .rows_affected();
            if affected != 1 {
                return Err(GatewayError::NotFound(executor_id.to_string()));
            }
        }
        Ok(claim)
    }

    /// On PostgreSQL, refuse unless `svid_serial` is an issuance of
    /// `executor_id` for `org_id` (see [`Self::claim_authorized`]).
    async fn ensure_serial_authorizes_lease(
        &self,
        executor_id: &str,
        org_id: &str,
        svid_serial: &str,
    ) -> GatewayResult<()> {
        if !backend_is_postgres(self.pool).await? {
            return Ok(());
        }
        let sql = to_pg_placeholders(
            "SELECT COUNT(*) FROM issued_svids \
             WHERE serial_hex = ? AND vm_id = ? AND tenant = ?",
        );
        let matching: i64 = sqlx::query_scalar(&sql)
            .bind(svid_serial)
            .bind(executor_id)
            .bind(org_id)
            .fetch_one(self.pool)
            .await?;
        if matching == 1 {
            Ok(())
        } else {
            Err(GatewayError::SvidNotForLease {
                serial: svid_serial.to_string(),
                executor_id: executor_id.to_string(),
            })
        }
    }

    /// **DB-time lease renewal (§4).** Conditional update of `org_id`'s lease on
    /// `executor_id`, fenced on `owner_node` + `epoch`; the new deadline is
    /// computed in database time. Returns `true` when this node still owns
    /// that lease at the given epoch.
    pub async fn renew(
        &self,
        cell_id: &str,
        executor_id: &str,
        org_id: &str,
        node_id: &str,
        epoch: i64,
        ttl_secs: i64,
    ) -> GatewayResult<bool> {
        let deadline = db_now_plus(self.pool, ttl_secs).await?;
        let sql = portable(
            self.pool,
            &format!(
                "UPDATE executor_gateways SET lease_deadline = ? \
                 WHERE {LEASE_KEY} AND owner_node = ? AND epoch = ?"
            ),
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&deadline)
            .bind(cell_id)
            .bind(executor_id)
            .bind(org_id)
            .bind(node_id)
            .bind(epoch)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Rebind the live lease this node holds on `org_id`'s `executor_id` to
    /// `svid_serial`, the SVID the executor renewed into while connected
    /// (Executor-Enrollment §3.1.1, "A service daemon renews its SVID").
    /// Fenced on `owner_node` + `epoch`, like a renewal, and, on PostgreSQL,
    /// refused unless the serial is an issuance of this executor for this
    /// organization ([`Self::claim_authorized`]'s check). Returns `true` when
    /// it applied. Placement reads the bound serial's issuance, so a lease
    /// left on the old serial would stop being a candidate when that one
    /// expired, although its connection is live.
    pub async fn rebind_serial(
        &self,
        cell_id: &str,
        executor_id: &str,
        org_id: &str,
        node_id: &str,
        epoch: i64,
        svid_serial: &str,
    ) -> GatewayResult<bool> {
        self.ensure_serial_authorizes_lease(executor_id, org_id, svid_serial).await?;
        let sql = portable(
            self.pool,
            &format!(
                "UPDATE executor_gateways SET svid_serial = ? \
                 WHERE {LEASE_KEY} AND owner_node = ? AND epoch = ?"
            ),
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(svid_serial)
            .bind(cell_id)
            .bind(executor_id)
            .bind(org_id)
            .bind(node_id)
            .bind(epoch)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Release `org_id`'s lease on `executor_id` this node holds (graceful
    /// drain / clean disconnect): clear `owner_node` + the deadline so a peer
    /// can claim immediately. Fenced on `owner_node` + `epoch`. Returns `true`
    /// when it applied.
    pub async fn release(
        &self,
        cell_id: &str,
        executor_id: &str,
        org_id: &str,
        node_id: &str,
        epoch: i64,
    ) -> GatewayResult<bool> {
        let sql = portable(
            self.pool,
            &format!(
                "UPDATE executor_gateways \
                 SET owner_node = NULL, lease_deadline = NULL, svid_serial = NULL \
                 WHERE {LEASE_KEY} AND owner_node = ? AND epoch = ?"
            ),
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(cell_id)
            .bind(executor_id)
            .bind(org_id)
            .bind(node_id)
            .bind(epoch)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Read `org_id`'s lease row on `executor_id`.
    pub async fn get(
        &self,
        cell_id: &str,
        executor_id: &str,
        org_id: &str,
    ) -> GatewayResult<Option<ExecutorGateway>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT cell_id, executor_id, org_id, owner_node, epoch, lease_deadline, \
                        svid_serial \
                   FROM executor_gateways WHERE {LEASE_KEY}"
            ),
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(cell_id)
            .bind(executor_id)
            .bind(org_id)
            .fetch_optional(self.pool)
            .await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some(row_to_gateway(&row)?)),
        }
    }

    /// Whether `org_id`'s lease on `executor_id` (that executor's own row,
    /// never another one of the organization) is held by a gateway and live in
    /// database time. On a hub of several replicas this is how one replica
    /// knows an executor is connected to a peer
    /// (`specs/Durable-Execution-State-and-HA.md` § 4, "Requests for a
    /// connection another hub replica holds"; FHA-M9 G2).
    pub async fn lease_is_live(
        &self,
        cell_id: &str,
        executor_id: &str,
        org_id: &str,
    ) -> GatewayResult<bool> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            &format!(
                "SELECT 1 AS live FROM executor_gateways \
                  WHERE {LEASE_KEY} AND owner_node IS NOT NULL AND lease_deadline >= ?"
            ),
        )
        .await?;
        Ok(sqlx::query(&sql)
            .bind(cell_id)
            .bind(executor_id)
            .bind(org_id)
            .bind(&now)
            .fetch_optional(self.pool)
            .await?
            .is_some())
    }

    /// The replica holding `executor_id`'s connection, when its own gateway
    /// row is live in database time: `org_id`'s row, or, for a route
    /// registered without a tenant (a single-user hub, one organization), the
    /// executor's live row of any organization. `None` when no replica holds
    /// it, so a request for it is answered unreachable at once (FHA-M9 G2).
    pub async fn live_owner(
        &self,
        cell_id: &str,
        executor_id: &str,
        org_id: Option<&str>,
    ) -> GatewayResult<Option<String>> {
        let now = db_now(self.pool).await?;
        let (filter, bind_org) = match org_id {
            Some(org) => ("AND org_id = ?", Some(org)),
            None => ("", None),
        };
        let sql = portable(
            self.pool,
            &format!(
                "SELECT owner_node FROM executor_gateways \
                  WHERE cell_id = ? AND executor_id = ? {filter} \
                    AND owner_node IS NOT NULL AND lease_deadline >= ? \
                  ORDER BY lease_deadline DESC LIMIT 1"
            ),
        )
        .await?;
        let mut query = sqlx::query(&sql).bind(cell_id).bind(executor_id);
        if let Some(org) = bind_org {
            query = query.bind(org);
        }
        let row = query.bind(&now).fetch_optional(self.pool).await?;
        Ok(match row {
            Some(row) => Some(row.try_get("owner_node")?),
            None => None,
        })
    }

    /// The current owner of `org_id`'s lease on `executor_id`, or `None` if the
    /// row is missing / unowned. Used to route a command's dispatch to the
    /// owning gateway.
    pub async fn owner_of(
        &self,
        cell_id: &str,
        executor_id: &str,
        org_id: &str,
    ) -> GatewayResult<Option<String>> {
        Ok(self.get(cell_id, executor_id, org_id).await?.and_then(|g| g.owner_node))
    }

    /// Select one live, non-revoked executor authorized for `org_id`, ignoring
    /// any team refinement (org-level selection). Retained as a thin wrapper over
    /// [`Self::active_for_team`] with `team_id = None` for callers that carry no
    /// active team (and for the pre-OT5 tests).
    pub async fn active_for_tenant(
        &self,
        cell_id: &str,
        org_id: &str,
        now_unix: i64,
        requested_executor_id: Option<&str>,
    ) -> GatewayResult<Option<ExecutorGateway>> {
        self.active_for_team(cell_id, org_id, None, now_unix, requested_executor_id)
            .await
    }

    /// Select one live, non-revoked executor authorized for `org_id` and the
    /// active `team_id` (Org/Team separation OT5).
    ///
    /// Placement is derived entirely from durable authority: a current DB-time
    /// gateway lease plus at least one unexpired, non-revoked issuance row whose
    /// `vm_id` matches the gateway's `executor_id`. The optional requested id is
    /// still tenant-checked by the same query, so a caller cannot select another
    /// tenant's executor by guessing its id.
    ///
    /// Team predicate (applied only when `team_id` is `Some`): the executor is
    /// **org-enrolled** (its issuance `team_id` is NULL, i.e. the org-wide shared
    /// pool), **team-enrolled** for the active team (issuance `team_id` matches),
    /// or **authorized-for-team** via an `executor_team_authorizations` row. With
    /// `team_id == None` no team refinement is applied (org-level selection sees
    /// every executor enrolled for the org).
    ///
    /// Runs on a pooled connection with no org context and reads the
    /// `executor_gateways` relation directly: the local (SQLite) deployment and
    /// privileged harnesses. On a converged hosted database the request role
    /// holds no privilege on that relation, so this fails closed there; a
    /// hosted request uses [`Self::active_for_team_on`] (see
    /// [`Self::list_active_for_team_on`]).
    pub async fn active_for_team(
        &self,
        cell_id: &str,
        org_id: &str,
        team_id: Option<&str>,
        now_unix: i64,
        requested_executor_id: Option<&str>,
    ) -> GatewayResult<Option<ExecutorGateway>> {
        let mut conn = self.pool.acquire().await?;
        Ok(Self::query_active_for_team_on(
            &mut conn,
            GatewayRows::Relation,
            cell_id,
            org_id,
            team_id,
            now_unix,
            requested_executor_id,
            true,
        )
        .await?
        .into_iter()
        .next())
    }

    /// [`Self::active_for_team`] on a caller-owned connection, normally the
    /// requesting organization's signed transaction
    /// ([`crate::Database::begin_tenant_tx`]); see
    /// [`Self::list_active_for_team_on`].
    pub async fn active_for_team_on(
        conn: &mut sqlx::AnyConnection,
        cell_id: &str,
        org_id: &str,
        team_id: Option<&str>,
        now_unix: i64,
        requested_executor_id: Option<&str>,
    ) -> GatewayResult<Option<ExecutorGateway>> {
        let rows = GatewayRows::for_connection(conn).await?;
        Ok(Self::query_active_for_team_on(
            conn,
            rows,
            cell_id,
            org_id,
            team_id,
            now_unix,
            requested_executor_id,
            true,
        )
        .await?
        .into_iter()
        .next())
    }

    /// List every live, non-revoked executor authorized for `org_id`, without a
    /// team refinement. Retained for org-level callers.
    ///
    /// This is the inventory counterpart to [`Self::active_for_tenant`]: it
    /// returns the complete org-scoped set in executor-id order.
    pub async fn list_active_for_tenant(
        &self,
        cell_id: &str,
        org_id: &str,
        now_unix: i64,
    ) -> GatewayResult<Vec<ExecutorGateway>> {
        self.list_active_for_team(cell_id, org_id, None, now_unix).await
    }

    /// List every live, non-revoked executor authorized for `org_id` and the
    /// optional active team, using the exact same durable placement predicates
    /// as [`Self::active_for_team`].
    ///
    /// Runs on a pooled connection with no org context and reads the relation
    /// directly, like [`Self::active_for_team`]; a hosted request uses
    /// [`Self::list_active_for_team_on`].
    pub async fn list_active_for_team(
        &self,
        cell_id: &str,
        org_id: &str,
        team_id: Option<&str>,
        now_unix: i64,
    ) -> GatewayResult<Vec<ExecutorGateway>> {
        let mut conn = self.pool.acquire().await?;
        Self::query_active_for_team_on(
            &mut conn,
            GatewayRows::Relation,
            cell_id,
            org_id,
            team_id,
            now_unix,
            None,
            false,
        )
        .await
    }

    /// [`Self::list_active_for_team`] on a caller-owned connection, normally the
    /// requesting organization's signed transaction
    /// ([`crate::Database::begin_tenant_tx`]).
    ///
    /// On the hosted (PostgreSQL) backend the gateway rows come from the
    /// SECURITY DEFINER presence resolver
    /// [`HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION`]: the request role holds no
    /// privilege on `executor_gateways`, and the resolver returns only the
    /// transaction's signed organization's own leases, each bound to an issued
    /// SVID of that organization, so an unsigned connection sees none and
    /// another organization's lease under the same executor id is never a
    /// candidate. `issued_svids` is under forced tenant row-level security
    /// keyed on `tenant`, and the team predicate reads
    /// `executor_team_authorizations`, forced on `org_id`: in the signed
    /// transaction each holds exactly the org's rows. Every query of the
    /// selection (the database clock included) runs on `conn`, and the org is
    /// also an explicit predicate on the issued SVID (`issued_svids.tenant`)
    /// and on the authorization, so the answer does not depend on row security
    /// alone.
    ///
    /// Only a lease bound to an `executor`-scoped issuance is listed: a
    /// per-session VM's session-scoped identity is never a candidate
    /// (Executor-Enrollment §3.1.1).
    ///
    /// Locally (SQLite) the same predicates read `executor_gateways` directly.
    /// There a lease is keyed by the local fleet's tenant, which need not be
    /// the tenant the local issuance store stamped, so the organization
    /// boundary is the bound SVID's issuance row, as before the lease carried
    /// an organization.
    pub async fn list_active_for_team_on(
        conn: &mut sqlx::AnyConnection,
        cell_id: &str,
        org_id: &str,
        team_id: Option<&str>,
        now_unix: i64,
    ) -> GatewayResult<Vec<ExecutorGateway>> {
        let rows = GatewayRows::for_connection(conn).await?;
        Self::query_active_for_team_on(conn, rows, cell_id, org_id, team_id, now_unix, None, false)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn query_active_for_team_on(
        conn: &mut sqlx::AnyConnection,
        rows: GatewayRows,
        cell_id: &str,
        org_id: &str,
        team_id: Option<&str>,
        now_unix: i64,
        requested_executor_id: Option<&str>,
        limit_one: bool,
    ) -> GatewayResult<Vec<ExecutorGateway>> {
        let now = db_now_conn(conn).await?;
        // "org-enrolled OR team-enrolled-for-team OR authorized-for-team", applied
        // inside the issuance-authority EXISTS so it reads the same durable row.
        let team_clause = if team_id.is_some() {
            r#"
                          AND (
                               s.team_id IS NULL
                            OR s.team_id = ?
                            OR EXISTS (
                                   SELECT 1
                                    FROM executor_team_authorizations a
                                    WHERE a.executor_id = g.executor_id
                                      AND CAST(a.org_id AS TEXT) = ?
                                      AND a.team_id = ?
                               )
                          )"#
        } else {
            ""
        };
        let requested_clause = if requested_executor_id.is_some() {
            " AND g.executor_id = ?"
        } else {
            ""
        };
        let limit_clause = if limit_one { " LIMIT 1" } else { "" };
        let relation = rows.relation();
        // Executor-Enrollment §3.1.1: only an executor of the organization's
        // fleet is live here. A per-session VM's identity is session-scoped;
        // it holds a lease while connected but is never a candidate, nor
        // reported as one of the organization's connected executors.
        let scope = crate::enrollment::SVID_SCOPE_EXECUTOR;
        let sql = portable_conn(
            conn,
            &format!(
                r#"
                SELECT g.cell_id, g.executor_id, g.org_id, g.owner_node, g.epoch,
                       g.lease_deadline, g.svid_serial
                  FROM {relation} g
                 WHERE g.cell_id = ?
                   AND g.owner_node IS NOT NULL
                   AND g.lease_deadline IS NOT NULL
                   AND g.lease_deadline > ?
                   AND g.svid_serial IS NOT NULL
                   AND EXISTS (
                       SELECT 1
                        FROM issued_svids s
                        WHERE s.vm_id = g.executor_id
                          AND s.tenant = ?
                          AND s.serial_hex = g.svid_serial
                          AND s.revoked_at IS NULL
                          AND s.expires_at > ?
                          AND s.scope = '{scope}'
                          {team_clause}
                 )
                   {requested_clause}
                 ORDER BY g.executor_id, g.org_id
                 {limit_clause}
                "#
            ),
        );
        let mut query = sqlx::query(&sql).bind(cell_id).bind(&now).bind(org_id).bind(now_unix);
        if let Some(team_id) = team_id {
            query = query.bind(team_id).bind(org_id).bind(team_id);
        }
        if let Some(executor_id) = requested_executor_id {
            query = query.bind(executor_id);
        }
        let rows = query.fetch_all(&mut *conn).await?;
        rows.iter().map(row_to_gateway).collect()
    }

    /// List the leases owned by `node_id`, every organization's.
    pub async fn list_owned_by(&self, node_id: &str) -> GatewayResult<Vec<ExecutorGateway>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT cell_id, executor_id, org_id, owner_node, epoch, lease_deadline,
                   svid_serial
              FROM executor_gateways
             WHERE owner_node = ?
             ORDER BY executor_id, org_id
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(node_id).fetch_all(self.pool).await?;
        rows.iter().map(row_to_gateway).collect()
    }

    /// Test-support: force `org_id`'s lease `lease_deadline` on `executor_id`
    /// to a DB-time value `offset_secs` from `db_now` (negative = past) so a
    /// test can model a dead/expired gateway without sleeping. The deadline is
    /// still DB-time.
    pub async fn set_deadline_for_test(
        &self,
        cell_id: &str,
        executor_id: &str,
        org_id: &str,
        offset_secs: i64,
    ) -> GatewayResult<()> {
        let deadline = db_now_plus(self.pool, offset_secs).await?;
        let sql = portable(
            self.pool,
            &format!("UPDATE executor_gateways SET lease_deadline = ? WHERE {LEASE_KEY}"),
        )
        .await?;
        sqlx::query(&sql)
            .bind(&deadline)
            .bind(cell_id)
            .bind(executor_id)
            .bind(org_id)
            .execute(self.pool)
            .await?;
        Ok(())
    }
}

/// Where [`ExecutorGatewayStore::query_active_for_team_on`] reads the gateway
/// rows from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GatewayRows {
    /// The `executor_gateways` relation itself (SQLite, and privileged
    /// connections on a genesis-only PostgreSQL database).
    Relation,
    /// The hosted presence resolver
    /// [`HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION`].
    PresenceResolver,
}

impl GatewayRows {
    /// The resolver where the database has one, the relation otherwise.
    ///
    /// The SECURITY DEFINER resolver exists only in a database prepared for the
    /// hosted multi-tenant plane (`ah-migrate` with the platform names). A
    /// PostgreSQL database without it is the single-owner hub's
    /// (`Database::open_single_owner_postgres` refuses a hosted one), where the
    /// connection's role owns `executor_gateways` and reads it directly, as on
    /// SQLite. The probe asks the database rather than the deployment mode so
    /// the answer can never disagree with what is installed.
    async fn for_connection(conn: &mut sqlx::AnyConnection) -> GatewayResult<Self> {
        if !conn_is_postgres(conn) {
            return Ok(Self::Relation);
        }
        let resolver = format!("{HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION}()");
        let installed: bool = sqlx::query_scalar("SELECT to_regprocedure($1) IS NOT NULL")
            .bind(resolver)
            .fetch_one(&mut *conn)
            .await?;
        Ok(if installed {
            Self::PresenceResolver
        } else {
            Self::Relation
        })
    }

    /// The FROM item the selection reads, before its `g` alias.
    fn relation(self) -> String {
        match self {
            Self::Relation => "executor_gateways".to_string(),
            Self::PresenceResolver => format!("{HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION}()"),
        }
    }
}

fn row_to_gateway(row: &sqlx::any::AnyRow) -> GatewayResult<ExecutorGateway> {
    Ok(ExecutorGateway {
        cell_id: row.try_get("cell_id")?,
        executor_id: row.try_get("executor_id")?,
        org_id: row.try_get("org_id")?,
        owner_node: row.try_get("owner_node")?,
        epoch: row.try_get("epoch")?,
        lease_deadline: row.try_get("lease_deadline")?,
        svid_serial: row.try_get("svid_serial")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;
    use crate::shards::ServerNodeStore;
    use crate::{IssuedSvidRow, IssuedSvidStore};

    #[tokio::test]
    async fn gateway_claim_then_renew_release_and_reclaim() {
        let db = Database::open_in_memory().await.unwrap();
        let nodes = ServerNodeStore::new(db.pool());
        nodes.register("g1", "v", "e").await.unwrap();
        nodes.register("g2", "v", "e").await.unwrap();
        let store = ExecutorGatewayStore::new(db.pool());

        let claim = store.claim("c", "exec-1", "org", "g1", 300).await.unwrap();
        assert!(claim.claimed);
        assert_eq!(claim.epoch, 1);
        assert_eq!(claim.owner_node.as_deref(), Some("g1"));

        // A live lease is not stealable by a peer.
        let other = store.claim("c", "exec-1", "org", "g2", 300).await.unwrap();
        assert!(!other.claimed);
        assert_eq!(other.owner_node.as_deref(), Some("g1"));

        // Renew is fenced on owner+epoch.
        assert!(store.renew("c", "exec-1", "org", "g1", 1, 300).await.unwrap());
        assert!(!store.renew("c", "exec-1", "org", "g1", 99, 300).await.unwrap());

        // Expire the lease in DB time → a peer reclaims (bumps epoch).
        store.set_deadline_for_test("c", "exec-1", "org", -10).await.unwrap();
        let reclaim = store.claim("c", "exec-1", "org", "g2", 300).await.unwrap();
        assert!(reclaim.claimed);
        assert_eq!(reclaim.epoch, 2);
        assert_eq!(reclaim.owner_node.as_deref(), Some("g2"));

        // Release makes it claimable again.
        assert!(store.release("c", "exec-1", "org", "g2", 2).await.unwrap());
        assert_eq!(store.owner_of("c", "exec-1", "org").await.unwrap(), None);
    }

    /// The owning node may re-affirm its OWN live lease via `claim` (the
    /// documented "already owned by this node" case): on reconnect — e.g. after
    /// a Postgres failover where the lease row survives with a still-future
    /// deadline — the gateway re-claims the executors it already owns. A
    /// re-claim wins (it does not spuriously report a lost claim) and advances
    /// the epoch; a DIFFERENT node still cannot steal a live lease.
    #[tokio::test]
    async fn gateway_owner_reclaims_its_own_live_lease() {
        let db = Database::open_in_memory().await.unwrap();
        let nodes = ServerNodeStore::new(db.pool());
        nodes.register("g1", "v", "e").await.unwrap();
        nodes.register("g2", "v", "e").await.unwrap();
        let store = ExecutorGatewayStore::new(db.pool());

        let first = store.claim("c", "exec-1", "org", "g1", 300).await.unwrap();
        assert!(first.claimed);
        assert_eq!(first.epoch, 1);

        // Same node re-claims its own still-live lease (the failover-reconnect
        // shape) → wins, epoch advances.
        let reaffirm = store.claim("c", "exec-1", "org", "g1", 300).await.unwrap();
        assert!(
            reaffirm.claimed,
            "owner must be able to re-claim its own live lease"
        );
        assert_eq!(reaffirm.epoch, 2);
        assert_eq!(reaffirm.owner_node.as_deref(), Some("g1"));

        // A peer still cannot steal the live lease.
        let thief = store.claim("c", "exec-1", "org", "g2", 300).await.unwrap();
        assert!(!thief.claimed);
        assert_eq!(thief.owner_node.as_deref(), Some("g1"));
    }

    /// Hosted-Tenant-Isolation Batch 11d: one executor id, two organizations,
    /// one gateway node. Each organization's executor holds its own lease and
    /// epoch: org B's claim (on the node that already holds org A's lease)
    /// neither re-takes nor bumps org A's, both renew at their own epochs, org
    /// B's same-node reconnect fences only org B's earlier connection, org B's
    /// release leaves org A's lease owned, and org A's lease lapsing lets a
    /// peer take over org A's lease alone. Before the key carried the
    /// organization, org B's claim bumped the one row to epoch 2 and org A's
    /// next renewal at epoch 1 failed, which closed org A's connection.
    #[tokio::test]
    async fn two_orgs_hold_independent_leases_on_one_executor_id() {
        let db = Database::open_in_memory().await.unwrap();
        let nodes = ServerNodeStore::new(db.pool());
        nodes.register("g1", "v", "e").await.unwrap();
        nodes.register("g2", "v", "e").await.unwrap();
        let store = ExecutorGatewayStore::new(db.pool());
        let mut observed = Vec::new();
        let mut note = |line: String| observed.push(line);

        let a = store.claim("c", "i-0shared", "org-a", "g1", 300).await.unwrap();
        let b = store.claim("c", "i-0shared", "org-b", "g1", 300).await.unwrap();
        note(format!(
            "claims A={:?} B={:?}",
            (a.claimed, a.epoch),
            (b.claimed, b.epoch)
        ));
        note(format!(
            "renew A@1={} B@1={}",
            store.renew("c", "i-0shared", "org-a", "g1", 1, 300).await.unwrap(),
            store.renew("c", "i-0shared", "org-b", "g1", 1, 300).await.unwrap()
        ));
        // Org B's executor reconnects to the same node: only org B's earlier
        // connection is fenced.
        let b2 = store.claim("c", "i-0shared", "org-b", "g1", 300).await.unwrap();
        note(format!(
            "B reconnects epoch={} renew A@1={} B@1={} B@2={}",
            b2.epoch,
            store.renew("c", "i-0shared", "org-a", "g1", 1, 300).await.unwrap(),
            store.renew("c", "i-0shared", "org-b", "g1", 1, 300).await.unwrap(),
            store.renew("c", "i-0shared", "org-b", "g1", 2, 300).await.unwrap()
        ));
        note(format!(
            "release B@2={} owners A={:?} B={:?}",
            store.release("c", "i-0shared", "org-b", "g1", 2).await.unwrap(),
            store.owner_of("c", "i-0shared", "org-a").await.unwrap(),
            store.owner_of("c", "i-0shared", "org-b").await.unwrap()
        ));
        // Org B reconnects; then org A's gateway dies and its lease lapses: a
        // peer takes over org A's lease, org B's stays where it is.
        let b3 = store.claim("c", "i-0shared", "org-b", "g1", 300).await.unwrap();
        store.set_deadline_for_test("c", "i-0shared", "org-a", -10).await.unwrap();
        let takeover_a = store.claim("c", "i-0shared", "org-a", "g2", 300).await.unwrap();
        let takeover_b = store.claim("c", "i-0shared", "org-b", "g2", 300).await.unwrap();
        note(format!(
            "B back epoch={}; peer takes A={:?} B={:?}",
            b3.epoch,
            (takeover_a.claimed, takeover_a.epoch, takeover_a.owner_node),
            (takeover_b.claimed, takeover_b.epoch, takeover_b.owner_node)
        ));
        note(format!(
            "renew A@1 on g1={} B@3 on g1={}",
            store.renew("c", "i-0shared", "org-a", "g1", 1, 300).await.unwrap(),
            store.renew("c", "i-0shared", "org-b", "g1", 3, 300).await.unwrap()
        ));
        let owned: Vec<(String, String, i64)> = store
            .list_owned_by("g1")
            .await
            .unwrap()
            .into_iter()
            .map(|lease| (lease.executor_id, lease.org_id, lease.epoch))
            .collect();
        note(format!("g1 owns {owned:?}"));

        assert_eq!(
            observed,
            vec![
                "claims A=(true, 1) B=(true, 1)".to_string(),
                "renew A@1=true B@1=true".to_string(),
                "B reconnects epoch=2 renew A@1=true B@1=false B@2=true".to_string(),
                "release B@2=true owners A=Some(\"g1\") B=None".to_string(),
                "B back epoch=3; peer takes A=(true, 2, Some(\"g2\")) \
                 B=(false, 3, Some(\"g1\"))"
                    .to_string(),
                "renew A@1 on g1=false B@3 on g1=true".to_string(),
                "g1 owns [(\"i-0shared\", \"org-b\", 3)]".to_string(),
            ],
            "each organization's lease on one executor id must be claimed, renewed, fenced, \
             released and taken over on its own"
        );
    }

    /// Production keeps the readable gateway login name; fixtures get a
    /// bounded, per-worker-role name distinct from the delivery worker's, and
    /// an unsafe identifier is refused before it reaches SQL.
    #[test]
    fn hosted_executor_gateway_role_is_stable_bounded_and_distinct() {
        assert_eq!(
            hosted_executor_gateway_role("ah_worker").unwrap(),
            "ah_executor_gateway"
        );
        let fixture = hosted_executor_gateway_role("m0b_worker_1234").unwrap();
        assert!(fixture.starts_with("ah_executor_gateway_") && fixture.len() <= 63);
        assert_ne!(
            fixture,
            crate::hosted_session_delivery_worker_role("m0b_worker_1234").unwrap()
        );
        assert_ne!(
            fixture,
            hosted_executor_gateway_role("m0b_worker_5678").unwrap()
        );
        for unsafe_role in ["", "ah-worker", "ah_worker; DROP ROLE x", "\"quoted\""] {
            assert!(
                hosted_executor_gateway_role(unsafe_role).is_err(),
                "{unsafe_role:?}"
            );
        }
    }

    /// The presence resolver's body names the security schema it is given and
    /// returns only the signed organization's own leases, each bound to an
    /// SVID of that organization.
    #[test]
    fn presence_resolver_body_matches_the_lease_org_and_its_bound_svid() {
        let body = hosted_executor_gateway_presence_body("\"ah_security\"");
        assert!(body.contains("ON svid.serial_hex = gateway.svid_serial"));
        assert!(body.contains("AND svid.vm_id = gateway.executor_id"));
        assert!(body.contains("AND svid.tenant = gateway.org_id"));
        assert!(body.contains("WHERE gateway.org_id = \"ah_security\".current_org_id()"));
    }

    #[tokio::test]
    async fn tenant_placement_requires_live_gateway_and_active_svid() {
        let db = Database::open_in_memory().await.unwrap();
        ServerNodeStore::new(db.pool()).register("g1", "v", "e").await.unwrap();
        let gateways = ExecutorGatewayStore::new(db.pool());
        gateways
            .claim_authorized("c", "exec-a", "tenant-a", "g1", 300, "01")
            .await
            .unwrap();
        IssuedSvidStore::new(db.pool())
            .record_issued(&IssuedSvidRow {
                serial_hex: "01".to_string(),
                tenant: "tenant-a".to_string(),
                team_id: None,
                owner_user_id: None,
                project: None,
                vm_id: "exec-a".to_string(),
                spiffe_id: "spiffe://example/ah/executor/exec-a".to_string(),
                issued_at: 100,
                expires_at: 10_000,
                revoked_at: None,
                session: None,
                managed: None,
            })
            .await
            .unwrap();

        let selected = gateways
            .active_for_tenant("c", "tenant-a", 1_000, Some("exec-a"))
            .await
            .unwrap()
            .expect("active tenant executor");
        assert_eq!(selected.executor_id, "exec-a");
        assert_eq!(selected.org_id, "tenant-a");
        assert_eq!(selected.svid_serial.as_deref(), Some("01"));
        assert!(
            gateways
                .active_for_tenant("c", "tenant-b", 1_000, Some("exec-a"))
                .await
                .unwrap()
                .is_none(),
            "requested ids remain tenant scoped"
        );

        IssuedSvidStore::new(db.pool()).revoke_by_serial("01", 1_001).await.unwrap();
        assert!(
            gateways
                .active_for_tenant("c", "tenant-a", 1_002, None)
                .await
                .unwrap()
                .is_none(),
            "revocation removes the executor from placement"
        );
    }

    /// The SQLite migration `20261001000001_executor_gateways_org_lease`
    /// rebuilds the relation keyed by `(cell_id, executor_id, org_id)` and
    /// clears it. A workstation database is migrated when it is opened, before
    /// its access point accepts a connection, so no row it held was a live
    /// lease, and its leases were keyed by the local fleet's tenant, which no
    /// row recorded. The pre-11d shape refused a second organization's row
    /// under one executor id; the new one admits it.
    #[tokio::test]
    async fn sqlite_upgrade_rekeys_executor_gateways_by_org_and_clears_stale_leases() {
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("open sqlite");
        let mut before = Vec::new();
        for migration in crate::migrations::SQLITE_MIGRATOR.iter() {
            if migration.migration_type.is_down_migration() {
                continue;
            }
            // Later migrations are not applied: the test pins the database
            // state just before, and just after, the org-keyed lease.
            if migration.version > 20261001000001 {
                continue;
            }
            if migration.version == 20261001000001 {
                before.push(migration);
                continue;
            }
            sqlx::raw_sql(migration.sql.as_ref())
                .execute(&pool)
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "apply {} {}: {error}",
                        migration.version, migration.description
                    )
                });
        }
        sqlx::raw_sql(
            "INSERT INTO server_nodes (node_id, version, endpoint, started_at, heartbeat_at) \
             VALUES ('g1', 'v', 'e', 't', 't'); \
             INSERT INTO executor_gateways (cell_id, executor_id, owner_node, epoch, \
                 lease_deadline, svid_serial) \
             VALUES ('c', 'i-0shared', 'g1', 4, '2100-01-01T00:00:00.000Z', 'a1'), \
                    ('c', 'exec-released', NULL, 2, NULL, NULL)",
        )
        .execute(&pool)
        .await
        .expect("seed pre-11d leases");
        let second_org_before = sqlx::raw_sql(
            "INSERT INTO executor_gateways (cell_id, executor_id, owner_node, epoch) \
             VALUES ('c', 'i-0shared', NULL, 0)",
        )
        .execute(&pool)
        .await
        .map(|_| "admitted".to_string())
        .unwrap_or_else(|_| "refused".to_string());
        let pending: Vec<i64> = before.iter().map(|migration| migration.version).collect();
        assert_eq!(
            pending,
            vec![20261001000001],
            "this test pins the upgrade into the org-keyed lease"
        );
        for migration in before {
            sqlx::raw_sql(migration.sql.as_ref())
                .execute(&pool)
                .await
                .expect("apply the org-lease migration");
        }
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM executor_gateways")
            .fetch_one(&pool)
            .await
            .expect("count leases");
        let key: String = sqlx::query_scalar(
            "SELECT group_concat(name, ',') FROM \
               (SELECT name FROM pragma_table_info('executor_gateways') WHERE pk > 0 ORDER BY pk)",
        )
        .fetch_one(&pool)
        .await
        .expect("read the primary key");
        let org_not_null: i64 = sqlx::query_scalar(
            "SELECT \"notnull\" FROM pragma_table_info('executor_gateways') WHERE name = 'org_id'",
        )
        .fetch_one(&pool)
        .await
        .expect("read org_id nullability");
        let two_orgs = sqlx::raw_sql(
            "INSERT INTO executor_gateways (cell_id, executor_id, org_id, owner_node, epoch) \
             VALUES ('c', 'i-0shared', 'org-a', 'g1', 1), ('c', 'i-0shared', 'org-b', 'g1', 1)",
        )
        .execute(&pool)
        .await
        .map(|done| format!("admitted {}", done.rows_affected()))
        .unwrap_or_else(|error| format!("refused: {error}"));
        pool.close().await;
        assert_eq!(
            (
                second_org_before.as_str(),
                rows,
                key.as_str(),
                org_not_null,
                two_orgs.as_str()
            ),
            ("refused", 0, "cell_id,executor_id,org_id", 1, "admitted 2"),
            "the SQLite upgrade must key the lease by organization and clear the stale rows"
        );
    }
}
