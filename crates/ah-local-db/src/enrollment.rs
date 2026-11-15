// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud-VM enrollment persistence (Milestone M13).
//!
//! Backs two tables introduced by
//! `20260611000001_add_enrollment_tokens.up.sql`. The queries are portable
//! across the local SQLite store and the hosted PostgreSQL authority:
//!
//! 1. `enrollment_jtis` — single-use replay-prevention store for the
//!    per-VM bootstrap-token JWTs minted by the server. Insertion is
//!    the consume step: a duplicate `jti` fails with a UNIQUE
//!    violation, which the REST handler maps to
//!    `409 token_already_used`. A best-effort prune is invoked lazily
//!    by the handler to delete rows whose `exp` is more than 24 h in
//!    the past, keeping the table bounded without a separate
//!    background task.
//!
//! 2. `bootstrap_pickups` — per-`vm_id` staging row for the
//!    second-stage fetch flow (Cloud-VM-Bootstrap-Wire.md §5). The
//!    full bootstrap payload is stashed here when the rendered first
//!    stage exceeds the platform's user-data ceiling; the in-guest
//!    enroller POSTs the pickup token to fetch it.
//!
//! Both stores are stateless wrappers over the shared `sqlx::AnyPool`;
//! callers construct them per logical operation. All methods are
//! `async fn (&self)`.

use sqlx::{AnyPool, Row};

use crate::db_time::{backend_is_postgres, conn_is_postgres};
use crate::dialect::{portable, portable_conn};
use crate::{Error, Result};

// =============================================================================
// issued_svids: M14 persistence for the mTLS rotation path + presence reaper
// =============================================================================

/// One row in the `issued_svids` table (M14).
///
/// Mirrors the in-memory `IssuedSvidRecord` previously held in
/// `EnrollmentService::issued_svid_serials`. The M14 carry-over from M13
/// moves the table to durable database storage so a server restart doesn't drop the
/// rotation-eligibility set on the floor and the reaper can persist
/// revocation across restarts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedSvidRow {
    pub serial_hex: String,
    pub tenant: String,
    /// Org/Team separation OT5: the team this executor is enrolled for. `None`
    /// (SQL NULL) ⇒ ORG-ENROLLED — available to every team in the org. A
    /// non-NULL value ⇒ enrolled for that one team. Additional teams are granted
    /// via `executor_team_authorizations`. Never an isolation key; org (`tenant`)
    /// stays the boundary.
    pub team_id: Option<String>,
    /// Fleet Connect M1 (§2.4.5): the enrolling user for a **self-enrolled**
    /// executor. `None` ⇒ the executor is not owner-scoped — every operator and
    /// cloud-VM enrollment, and every row that predates this column.
    /// `Some(user)` ⇒ placement considers the executor only for sessions whose
    /// requesting principal is `user`, until `ah login share --team <id>`
    /// widens it. The value is carried on the server-minted bootstrap token and
    /// written at redemption, so an executor cannot nominate its own owner.
    pub owner_user_id: Option<String>,
    pub project: Option<String>,
    pub vm_id: String,
    pub spiffe_id: String,
    pub issued_at: i64,
    pub expires_at: i64,
    pub revoked_at: Option<i64>,
    /// Executor-Enrollment §3.1.1: the session a **session-scoped** identity
    /// is bound to, a per-session VM's own. `None` (`scope = 'executor'`) ⇒ an
    /// executor of its organization's fleet: every operator, cloud-VM, BYO and
    /// self-enrolled executor, and every row that predates the column.
    /// `Some(session)` (`scope = 'session'`) ⇒ never a placement candidate,
    /// delivered nothing but that session's work, renewed only while the
    /// session is live. Carried on the server-minted bootstrap token, like
    /// the owner, so an executor cannot choose its own scope.
    pub session: Option<SvidSessionScope>,
    /// Executor-Enrollment §3.1.1, K2, decision D4: the managed class the
    /// platform minted into a managed host's enrollment token. `None`
    /// (`executor_class = 'standard'`) for every other executor: an operator,
    /// cloud-VM, BYO, self-enrolled or per-session identity, and every row
    /// that predates the column. Carried on the server-minted token like the
    /// owner and the scope, and copied unchanged by renewal, so no executor
    /// can make itself managed, and no renewal can make a standard identity
    /// one.
    pub managed: Option<ManagedExecutorClass>,
}

/// The managed class of a platform-provisioned host's identity
/// ([`IssuedSvidRow::managed`]; Executor-Enrollment §3.1.1, K2, D4 and D6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManagedExecutorClass {
    /// The operating system the platform provisioned the host with
    /// (`issued_svids.managed_os`). The platform's word, never the host's
    /// `Hello`: the Windows rule (D6) keys on it.
    pub os: ManagedHostOs,
    /// Whether the platform bound the host to a single principal, its
    /// `owner_user_id` (`issued_svids.single_principal`). A bound host takes
    /// that principal's work only; an unbound one is multi-principal.
    pub single_principal: bool,
}

/// The operating system of a managed host ([`ManagedExecutorClass::os`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagedHostOs {
    Linux,
    Windows,
    Macos,
}

impl ManagedHostOs {
    /// The stored and claimed spelling (`linux`, `windows`, `macos`).
    pub fn as_str(self) -> &'static str {
        match self {
            ManagedHostOs::Linux => "linux",
            ManagedHostOs::Windows => "windows",
            ManagedHostOs::Macos => "macos",
        }
    }

    /// Parse a stored or claimed spelling; anything else is `None`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "linux" => Some(ManagedHostOs::Linux),
            "windows" => Some(ManagedHostOs::Windows),
            "macos" => Some(ManagedHostOs::Macos),
            _ => None,
        }
    }
}

/// `issued_svids.executor_class` of every identity the platform did not mint
/// a managed-class claim for.
pub const EXECUTOR_CLASS_STANDARD: &str = "standard";
/// `issued_svids.executor_class` of a platform-provisioned managed host.
pub const EXECUTOR_CLASS_MANAGED: &str = "managed";

/// The session a session-scoped SVID is bound to
/// ([`IssuedSvidRow::session`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvidSessionScope {
    /// The session the identity serves (`issued_svids.session_id`).
    pub session_id: String,
    /// The session's instance lease, when one records the VM
    /// (`issued_svids.lease_id`; `instance_leases.lease_id`).
    pub lease_id: Option<String>,
    /// The session's hard deadline, Unix seconds
    /// (`issued_svids.session_deadline`; Executor-Enrollment §3.1.1, K2,
    /// decision D5): the SVID's `not_after` is never later, and no renewal is
    /// issued at or past it. `None` only for a token minted before the
    /// deadline existed.
    pub deadline: Option<i64>,
}

/// `issued_svids.scope` of an executor of its organization's fleet.
pub const SVID_SCOPE_EXECUTOR: &str = "executor";
/// `issued_svids.scope` of a per-session VM's identity.
pub const SVID_SCOPE_SESSION: &str = "session";

/// Advisory-lock namespace of [`IssuedSvidStore::lock_identity_on`].
const IDENTITY_LOCK_NAMESPACE: &str = "ah:issued-svids:identity:";
/// Advisory-lock namespace of [`IssuedSvidStore::lock_session_on`].
const SESSION_LOCK_NAMESPACE: &str = "ah:issued-svids:session:";

/// The lock behind [`IssuedSvidStore::lock_identity_on`] and
/// [`IssuedSvidStore::lock_session_on`], on `key`.
async fn lock_issuance_on(conn: &mut sqlx::AnyConnection, key: String) -> Result<()> {
    if conn_is_postgres(conn) {
        sqlx::query("SELECT pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtextextended($1, 0))")
            .bind(key)
            .execute(&mut *conn)
            .await?;
    } else {
        sqlx::query(SQLITE_ISSUANCE_WRITER_LOCK).execute(&mut *conn).await?;
    }
    Ok(())
}

/// A write that changes nothing: on SQLite, the statement that takes the
/// database's writer for an issuance transaction.
const SQLITE_ISSUANCE_WRITER_LOCK: &str =
    "UPDATE issued_svids SET revoked_at = revoked_at WHERE 1 = 0";

/// Every `issued_svids` column, in the order [`issued_svid_from_row`] reads
/// them.
const ISSUED_SVID_COLUMNS: &str = "serial_hex, tenant, team_id, owner_user_id, project, vm_id, \
     spiffe_id, issued_at, expires_at, revoked_at, scope, session_id, lease_id, executor_class, \
     managed_os, single_principal, session_deadline";

/// CRUD for `issued_svids`.
pub struct IssuedSvidStore<'a> {
    pool: &'a AnyPool,
}

/// Decode one `issued_svids` row selected with [`ISSUED_SVID_COLUMNS`].
///
/// An unknown scope, or a session scope without a session, is an error: a row
/// this binary cannot place in a scope must not be read as a pool executor.
fn issued_svid_from_row(r: &sqlx::any::AnyRow) -> Result<IssuedSvidRow> {
    let scope: String = r.try_get("scope").map_err(Error::Database)?;
    let session_id: Option<String> = r.try_get("session_id").map_err(Error::Database)?;
    let lease_id: Option<String> = r.try_get("lease_id").map_err(Error::Database)?;
    let deadline: Option<i64> = r.try_get("session_deadline").map_err(Error::Database)?;
    let session = match (scope.as_str(), session_id) {
        (SVID_SCOPE_EXECUTOR, _) => None,
        (SVID_SCOPE_SESSION, Some(session_id)) if !session_id.is_empty() => {
            Some(SvidSessionScope {
                session_id,
                lease_id,
                deadline,
            })
        }
        (other, _) => {
            return Err(Error::generic(format!(
                "issued_svids row has scope {other:?} without a usable session"
            )));
        }
    };
    Ok(IssuedSvidRow {
        serial_hex: r.try_get("serial_hex").map_err(Error::Database)?,
        tenant: r.try_get("tenant").map_err(Error::Database)?,
        team_id: r.try_get("team_id").map_err(Error::Database)?,
        owner_user_id: r.try_get("owner_user_id").map_err(Error::Database)?,
        project: r.try_get("project").map_err(Error::Database)?,
        vm_id: r.try_get("vm_id").map_err(Error::Database)?,
        spiffe_id: r.try_get("spiffe_id").map_err(Error::Database)?,
        issued_at: r.try_get("issued_at").map_err(Error::Database)?,
        expires_at: r.try_get("expires_at").map_err(Error::Database)?,
        revoked_at: r.try_get("revoked_at").map_err(Error::Database)?,
        session,
        managed: managed_class_from_row(r)?,
    })
}

/// Decode the managed class of an `issued_svids` row. An unknown class, or a
/// managed row without a known operating system, is an error: a row this
/// binary cannot classify must not be read as a standard executor, which the
/// managed placement rules would then not reach.
fn managed_class_from_row(r: &sqlx::any::AnyRow) -> Result<Option<ManagedExecutorClass>> {
    let class: String = r.try_get("executor_class").map_err(Error::Database)?;
    let os: Option<String> = r.try_get("managed_os").map_err(Error::Database)?;
    let single_principal: i64 = r.try_get("single_principal").map_err(Error::Database)?;
    match class.as_str() {
        EXECUTOR_CLASS_STANDARD => Ok(None),
        EXECUTOR_CLASS_MANAGED => {
            let os = os.as_deref().and_then(ManagedHostOs::parse).ok_or_else(|| {
                Error::generic(format!(
                    "issued_svids row is managed with an unknown operating system {os:?}"
                ))
            })?;
            Ok(Some(ManagedExecutorClass {
                os,
                single_principal: single_principal != 0,
            }))
        }
        other => Err(Error::generic(format!(
            "issued_svids row has an unknown executor class {other:?}"
        ))),
    }
}

impl<'a> IssuedSvidStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Insert an issued-SVID row. Serial numbers are random and unique across
    /// replicas sharing a CA. A collision is therefore a hard error rather
    /// than permission to overwrite another executor's tenant/revocation row.
    /// The portable query is valid on both SQLite and PostgreSQL.
    ///
    /// Runs on a pooled connection with no org context: the local
    /// (SQLite) enrollment service and privileged fixtures. On the hosted
    /// backend `issued_svids` is under forced tenant row-level security keyed
    /// on `tenant`, so the enrollment service writes through
    /// [`Self::record_issued_on`] in the owning organization's signed
    /// transaction.
    pub async fn record_issued(&self, row: &IssuedSvidRow) -> Result<()> {
        let mut conn = self.pool.acquire().await?;
        Self::record_issued_on(&mut conn, row).await
    }

    /// [`Self::record_issued`] on a caller-owned connection, normally a
    /// transaction signed for `row.tenant`
    /// ([`crate::Database::begin_tenant_tx`]). On the hosted backend the tenant
    /// policy's WITH CHECK refuses a row for any other organization.
    pub async fn record_issued_on(
        conn: &mut sqlx::AnyConnection,
        row: &IssuedSvidRow,
    ) -> Result<()> {
        let sql = portable_conn(
            conn,
            r#"
            INSERT INTO issued_svids (
                serial_hex, tenant, team_id, owner_user_id, project, vm_id,
                spiffe_id, issued_at, expires_at, revoked_at, scope, session_id,
                lease_id, executor_class, managed_os, single_principal,
                session_deadline
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        );
        let (scope, session_id, lease_id, deadline) = match row.session.as_ref() {
            None => (SVID_SCOPE_EXECUTOR, None, None, None),
            Some(session) => (
                SVID_SCOPE_SESSION,
                Some(session.session_id.as_str()),
                session.lease_id.as_deref(),
                session.deadline,
            ),
        };
        let (class, managed_os, single_principal) = match row.managed {
            None => (EXECUTOR_CLASS_STANDARD, None, 0_i64),
            Some(managed) => (
                EXECUTOR_CLASS_MANAGED,
                Some(managed.os.as_str()),
                i64::from(managed.single_principal),
            ),
        };
        sqlx::query(&sql)
            .bind(&row.serial_hex)
            .bind(&row.tenant)
            .bind(row.team_id.as_deref())
            .bind(row.owner_user_id.as_deref())
            .bind(row.project.as_deref())
            .bind(&row.vm_id)
            .bind(&row.spiffe_id)
            .bind(row.issued_at)
            .bind(row.expires_at)
            .bind(row.revoked_at)
            .bind(scope)
            .bind(session_id)
            .bind(lease_id)
            .bind(class)
            .bind(managed_os)
            .bind(single_principal)
            .bind(deadline)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Look up by serial (lowercase hex) regardless of revocation. Callers
    /// inspect `revoked_at` themselves to decide whether the SVID is
    /// rotation-eligible.
    pub async fn get_by_serial(&self, serial_hex: &str) -> Result<Option<IssuedSvidRow>> {
        let sql = portable(
            self.pool,
            &format!(
                r#"
            SELECT {ISSUED_SVID_COLUMNS}
            FROM issued_svids
            WHERE serial_hex = ?
            "#
            ),
        )
        .await?;
        let row_opt = sqlx::query(&sql).bind(serial_hex).fetch_optional(self.pool).await?;

        row_opt.as_ref().map(issued_svid_from_row).transpose()
    }

    /// [`Self::get_by_serial`] qualified by `tenant`, on a caller-owned
    /// connection, normally a transaction signed for `tenant`
    /// ([`crate::Database::begin_tenant_tx`]). Another tenant's serial reads
    /// as absent. The tenant predicate is explicit, so the answer does not
    /// depend on row security, and a hosted request reads `issued_svids` only
    /// inside its own signed transaction.
    pub async fn get_by_serial_for_tenant_on(
        conn: &mut sqlx::AnyConnection,
        tenant: &str,
        serial_hex: &str,
    ) -> Result<Option<IssuedSvidRow>> {
        let sql = portable_conn(
            conn,
            &format!(
                r#"
            SELECT {ISSUED_SVID_COLUMNS}
            FROM issued_svids
            WHERE tenant = ? AND serial_hex = ?
            "#
            ),
        );
        let row_opt = sqlx::query(&sql)
            .bind(tenant)
            .bind(serial_hex)
            .fetch_optional(&mut *conn)
            .await?;

        row_opt.as_ref().map(issued_svid_from_row).transpose()
    }

    /// Serialize, on the caller's transaction, every statement that issues or
    /// revokes an SVID of `tenant`'s executor `vm_id` (Executor-Enrollment
    /// §3.7, "Renewal"). Held until the transaction ends.
    ///
    /// Revocation marks the executor's *existing* rows; a renewal that read
    /// the old row as live before a revocation committed would otherwise
    /// insert its new serial after the revoking statement took its snapshot,
    /// and that serial would escape the revocation (PostgreSQL READ COMMITTED
    /// takes a snapshot per statement:
    /// <https://www.postgresql.org/docs/current/transaction-iso.html#XACT-READ-COMMITTED>).
    /// Every renewal, issuance and revocation of the identity takes this lock
    /// first, and a renewal re-reads the row it renews once it holds it.
    ///
    /// * PostgreSQL: a transaction-scoped advisory lock on a key naming the
    ///   organization and the executor, length-prefixed so no two identities
    ///   share one (a collision of the hashed key would only serialize two
    ///   identities that need not wait for each other).
    /// * SQLite: a write that matches no row, which takes the database writer
    ///   lock before anything is read, so a deferred transaction is never left
    ///   to fail its later write with `SQLITE_BUSY_SNAPSHOT`.
    pub async fn lock_identity_on(
        conn: &mut sqlx::AnyConnection,
        tenant: &str,
        vm_id: &str,
    ) -> Result<()> {
        lock_issuance_on(
            conn,
            format!("{IDENTITY_LOCK_NAMESPACE}{}:{tenant}:{vm_id}", tenant.len()),
        )
        .await
    }

    /// Take SQLite's writer for an issuance transaction that reads before it
    /// can name the identity to lock ([`Self::lock_identity_on`] needs the
    /// executor id the issuance row holds). It must be the transaction's
    /// first statement: a deferred SQLite transaction that read first cannot
    /// be promoted to a writer while another connection writes, and fails at
    /// once with `SQLITE_BUSY` (or `SQLITE_BUSY_SNAPSHOT` after that write
    /// commits), which `busy_timeout` does not wait out (State-Persistence.md
    /// "Concurrency and Locking"). Taken first, it waits for the writer on
    /// `busy_timeout`.
    ///
    /// On PostgreSQL it does nothing: the identity's advisory lock taken after
    /// the first read, and the read again under it, serialize the issuance
    /// under READ COMMITTED.
    pub async fn lock_writer_on(conn: &mut sqlx::AnyConnection) -> Result<()> {
        if !conn_is_postgres(conn) {
            sqlx::query(SQLITE_ISSUANCE_WRITER_LOCK).execute(&mut *conn).await?;
        }
        Ok(())
    }

    /// [`Self::lock_identity_on`] for every SVID bound to `tenant`'s session
    /// `session_id`: a session-scoped renewal and the teardown that revokes the
    /// session's identities take it, so a renewal never lands after the
    /// teardown's revocation (Executor-Enrollment §3.1.1).
    pub async fn lock_session_on(
        conn: &mut sqlx::AnyConnection,
        tenant: &str,
        session_id: &str,
    ) -> Result<()> {
        lock_issuance_on(
            conn,
            format!(
                "{SESSION_LOCK_NAMESPACE}{}:{tenant}:{session_id}",
                tenant.len()
            ),
        )
        .await
    }

    /// Mark every non-revoked row belonging to `vm_id` as revoked at
    /// `revoked_at_unix`. Used by the presence reaper when an executor's
    /// `reattach_window` expires.
    pub async fn revoke_by_vm(&self, vm_id: &str, revoked_at_unix: i64) -> Result<u64> {
        let sql = portable(
            self.pool,
            r#"
            UPDATE issued_svids
            SET revoked_at = ?
            WHERE vm_id = ? AND revoked_at IS NULL
            "#,
        )
        .await?;
        let res = sqlx::query(&sql).bind(revoked_at_unix).bind(vm_id).execute(self.pool).await?;
        Ok(res.rows_affected())
    }

    /// Mark every non-revoked row belonging to both `tenant` and `vm_id` as
    /// revoked. Hosted operator APIs use this tenant-qualified form so a
    /// guessed executor id can never revoke another tenant's identity.
    ///
    /// Runs on a pooled connection with no org context; a hosted request
    /// revokes through [`Self::revoke_by_tenant_and_vm_on`] in the signed
    /// transaction.
    pub async fn revoke_by_tenant_and_vm(
        &self,
        tenant: &str,
        vm_id: &str,
        revoked_at_unix: i64,
    ) -> Result<u64> {
        // A transaction of its own, so the issuance lock the revocation takes
        // ([`Self::lock_identity_on`]) is held until its UPDATE commits.
        let mut tx = self.pool.begin().await?;
        let revoked =
            Self::revoke_by_tenant_and_vm_on(&mut tx, tenant, vm_id, revoked_at_unix).await?;
        tx.commit().await?;
        Ok(revoked)
    }

    /// [`Self::revoke_by_tenant_and_vm`] on a caller-owned connection,
    /// normally a transaction signed for `tenant`
    /// ([`crate::Database::begin_tenant_tx`]). The statement writes only
    /// `revoked_at`, the one column the hosted request role may update.
    pub async fn revoke_by_tenant_and_vm_on(
        conn: &mut sqlx::AnyConnection,
        tenant: &str,
        vm_id: &str,
        revoked_at_unix: i64,
    ) -> Result<u64> {
        // A renewal of this identity in flight finishes first, so its new
        // serial is among the rows revoked here ([`Self::lock_identity_on`]).
        Self::lock_identity_on(conn, tenant, vm_id).await?;
        let sql = portable_conn(
            conn,
            r#"
            UPDATE issued_svids
            SET revoked_at = ?
            WHERE tenant = ? AND vm_id = ? AND revoked_at IS NULL
            "#,
        );
        let res = sqlx::query(&sql)
            .bind(revoked_at_unix)
            .bind(tenant)
            .bind(vm_id)
            .execute(&mut *conn)
            .await?;
        Ok(res.rows_affected())
    }

    /// Revoke a single row by serial. Returns the number of rows affected
    /// (0 if not found or already revoked).
    pub async fn revoke_by_serial(&self, serial_hex: &str, revoked_at_unix: i64) -> Result<u64> {
        let sql = portable(
            self.pool,
            r#"
            UPDATE issued_svids
            SET revoked_at = ?
            WHERE serial_hex = ? AND revoked_at IS NULL
            "#,
        )
        .await?;
        let res = sqlx::query(&sql)
            .bind(revoked_at_unix)
            .bind(serial_hex)
            .execute(self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    /// Find the most-recently-issued row for `(tenant, vm_id)` that is neither
    /// revoked nor expired at `now_unix`.
    ///
    /// This is the "is a valid SVID already outstanding?" question the
    /// self-enroll mint asks before minting a second capability (§2.4 /
    /// `409 enrollment_already_active`). It is tenant-qualified in the same
    /// predicate as the id — like [`Self::revoke_by_tenant_and_vm`] — so a
    /// guessed executor id can neither reveal nor rebind another tenant's
    /// identity, and it filters on expiry because an SVID whose validity has
    /// run out is not an outstanding one.
    pub async fn latest_valid_for_tenant_and_vm(
        &self,
        tenant: &str,
        vm_id: &str,
        now_unix: i64,
    ) -> Result<Option<IssuedSvidRow>> {
        let mut conn = self.pool.acquire().await?;
        Self::latest_valid_for_tenant_and_vm_on(&mut conn, tenant, vm_id, now_unix).await
    }

    /// [`Self::latest_valid_for_tenant_and_vm`] on a caller-owned connection,
    /// normally a transaction signed for `tenant`
    /// ([`crate::Database::begin_tenant_tx`]), so a handler's ownership check
    /// and the write it guards read and change the database in one
    /// transaction. The tenant predicate is explicit, so the answer does not
    /// depend on row security.
    pub async fn latest_valid_for_tenant_and_vm_on(
        conn: &mut sqlx::AnyConnection,
        tenant: &str,
        vm_id: &str,
        now_unix: i64,
    ) -> Result<Option<IssuedSvidRow>> {
        let sql = portable_conn(
            conn,
            &format!(
                r#"
            SELECT {ISSUED_SVID_COLUMNS}
            FROM issued_svids
            WHERE tenant = ? AND vm_id = ? AND revoked_at IS NULL AND expires_at > ?
            ORDER BY issued_at DESC
            LIMIT 1
            "#
            ),
        );
        let row_opt = sqlx::query(&sql)
            .bind(tenant)
            .bind(vm_id)
            .bind(now_unix)
            .fetch_optional(&mut *conn)
            .await?;

        row_opt.as_ref().map(issued_svid_from_row).transpose()
    }

    /// Whether `tenant`'s executor `vm_id` holds an unrevoked issuance issued
    /// after `issued_at` (Unix seconds), expired or not: the issuance at
    /// `issued_at` is then superseded, and an expired superseded SVID is not
    /// renewed (`specs/Identity-Lifetimes.md` §2). Issuances are recorded to
    /// the second, so two issued in the same second do not supersede each
    /// other; a daemon renews two thirds into its SVID's lifetime, never in
    /// the second it was issued. On a caller-owned connection, normally the
    /// renewal's transaction signed for `tenant`; the tenant predicate is
    /// explicit, so the answer does not depend on row security.
    pub async fn has_newer_unrevoked_issuance_on(
        conn: &mut sqlx::AnyConnection,
        tenant: &str,
        vm_id: &str,
        issued_at: i64,
    ) -> Result<bool> {
        let sql = portable_conn(
            conn,
            r#"
            SELECT serial_hex
            FROM issued_svids
            WHERE tenant = ? AND vm_id = ? AND revoked_at IS NULL AND issued_at > ?
            LIMIT 1
            "#,
        );
        let row = sqlx::query(&sql)
            .bind(tenant)
            .bind(vm_id)
            .bind(issued_at)
            .fetch_optional(&mut *conn)
            .await?;
        Ok(row.is_some())
    }

    /// Find the most-recently-issued non-revoked row for `vm_id`. The
    /// reconnect-with-same-SVID path uses this when the presence layer
    /// wants to confirm a returning executor.
    pub async fn latest_active_for_vm(&self, vm_id: &str) -> Result<Option<IssuedSvidRow>> {
        let sql = portable(
            self.pool,
            &format!(
                r#"
            SELECT {ISSUED_SVID_COLUMNS}
            FROM issued_svids
            WHERE vm_id = ? AND revoked_at IS NULL
            ORDER BY issued_at DESC
            LIMIT 1
            "#
            ),
        )
        .await?;
        let row_opt = sqlx::query(&sql).bind(vm_id).fetch_optional(self.pool).await?;

        row_opt.as_ref().map(issued_svid_from_row).transpose()
    }

    /// When `tenant` first issued an SVID to its executor `vm_id` (Unix
    /// seconds), revoked, expired or not: the instant the machine enrolled in
    /// that organization. Rows are never deleted, and a rotation or a renewal
    /// adds a later row, so a machine that reconnects or renews keeps its
    /// first instant. `None`: the organization never issued that executor an
    /// SVID. A prepared compute order is verified only by a machine that
    /// enrolled after a person approved it (FBAL-AREQ9,
    /// `ah_rest_server::compute_orders`).
    pub async fn first_issued_at_for_tenant_and_vm(
        &self,
        tenant: &str,
        vm_id: &str,
    ) -> Result<Option<i64>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT issued_at
            FROM issued_svids
            WHERE tenant = ? AND vm_id = ?
            ORDER BY issued_at ASC
            LIMIT 1
            "#,
        )
        .await?;
        let row = sqlx::query(&sql).bind(tenant).bind(vm_id).fetch_optional(self.pool).await?;
        row.map(|row| row.try_get::<i64, _>("issued_at").map_err(Error::Database))
            .transpose()
    }

    /// Revoke every unrevoked SVID of `tenant` bound to the session
    /// `session_id` (Executor-Enrollment §3.1.1: a per-session VM's identity
    /// lives no longer than its session). On a caller-owned connection,
    /// normally a transaction signed for `tenant`; it writes only
    /// `revoked_at`, the one column the hosted request role may update.
    pub async fn revoke_by_session_on(
        conn: &mut sqlx::AnyConnection,
        tenant: &str,
        session_id: &str,
        revoked_at_unix: i64,
    ) -> Result<u64> {
        // As for an executor's revocation: a renewal of one of the session's
        // identities in flight finishes first ([`Self::lock_session_on`]).
        Self::lock_session_on(conn, tenant, session_id).await?;
        let sql = portable_conn(
            conn,
            &format!(
                r#"
            UPDATE issued_svids
            SET revoked_at = ?
            WHERE tenant = ? AND scope = '{SVID_SCOPE_SESSION}' AND session_id = ?
              AND revoked_at IS NULL
            "#
            ),
        );
        let res = sqlx::query(&sql)
            .bind(revoked_at_unix)
            .bind(tenant)
            .bind(session_id)
            .execute(&mut *conn)
            .await?;
        Ok(res.rows_affected())
    }

    /// Whether `vm_id` of `tenant` holds a live (unrevoked, unexpired at
    /// `now_unix`) issuance of the **other** scope than `session_scoped`
    /// names. An executor id is one kind of identity: a per-session VM may
    /// not take the id of one of its organization's pool executors, nor the
    /// other way round (Executor-Enrollment §3.1.1), so the enrollment
    /// service refuses a redemption this answers `true` for. On a
    /// caller-owned connection, normally the signed transaction that records
    /// the new issuance.
    pub async fn has_live_issuance_of_other_scope_on(
        conn: &mut sqlx::AnyConnection,
        tenant: &str,
        vm_id: &str,
        session_scoped: bool,
        now_unix: i64,
    ) -> Result<bool> {
        let other = if session_scoped {
            SVID_SCOPE_EXECUTOR
        } else {
            SVID_SCOPE_SESSION
        };
        let sql = portable_conn(
            conn,
            r#"
            SELECT COUNT(*) AS live
            FROM issued_svids
            WHERE tenant = ? AND vm_id = ? AND scope = ?
              AND revoked_at IS NULL AND expires_at > ?
            "#,
        );
        let live: i64 = sqlx::query(&sql)
            .bind(tenant)
            .bind(vm_id)
            .bind(other)
            .bind(now_unix)
            .fetch_one(&mut *conn)
            .await?
            .try_get("live")?;
        Ok(live > 0)
    }

    /// Whether `vm_id` of `tenant` holds a live (unrevoked, unexpired at
    /// `now_unix`) issuance of another **kind** than the one about to be
    /// recorded: another scope ([`Self::has_live_issuance_of_other_scope_on`])
    /// or another class. One executor id is one kind of identity, so a
    /// managed host's id never also serves a standard (BYO, operator,
    /// self-enrolled) identity, nor the other way round: the managed placement
    /// rules (Executor-Enrollment §3.1.1, K2, D4 and D6) could otherwise be
    /// sidestepped through a second issuance of the other class under the
    /// same id. On a caller-owned connection, normally the signed transaction
    /// that records the new issuance.
    pub async fn has_live_issuance_of_other_kind_on(
        conn: &mut sqlx::AnyConnection,
        tenant: &str,
        vm_id: &str,
        session_scoped: bool,
        managed: bool,
        now_unix: i64,
    ) -> Result<bool> {
        let scope = if session_scoped {
            SVID_SCOPE_SESSION
        } else {
            SVID_SCOPE_EXECUTOR
        };
        let class = if managed {
            EXECUTOR_CLASS_MANAGED
        } else {
            EXECUTOR_CLASS_STANDARD
        };
        let sql = portable_conn(
            conn,
            r#"
            SELECT COUNT(*) AS live
            FROM issued_svids
            WHERE tenant = ? AND vm_id = ?
              AND (scope <> ? OR executor_class <> ?)
              AND revoked_at IS NULL AND expires_at > ?
            "#,
        );
        let live: i64 = sqlx::query(&sql)
            .bind(tenant)
            .bind(vm_id)
            .bind(scope)
            .bind(class)
            .bind(now_unix)
            .fetch_one(&mut *conn)
            .await?
            .try_get("live")?;
        Ok(live > 0)
    }

    /// The managed class of `tenant`'s executor `vm_id`, with the owner a
    /// single-principal host is bound to, when one of its unrevoked
    /// executor-scoped issuances is managed-class (Executor-Enrollment
    /// §3.1.1, K2, D4). `None` for every other executor. An expired but
    /// unrevoked managed issuance still answers: the restrictive reading is
    /// kept until the identity is revoked. On a caller-owned connection,
    /// normally the organization's signed transaction.
    pub async fn live_managed_class_on(
        conn: &mut sqlx::AnyConnection,
        tenant: &str,
        vm_id: &str,
    ) -> Result<Option<(ManagedExecutorClass, Option<String>)>> {
        let sql = portable_conn(
            conn,
            &format!(
                r#"
            SELECT {ISSUED_SVID_COLUMNS}
            FROM issued_svids
            WHERE tenant = ? AND vm_id = ? AND revoked_at IS NULL
              AND scope = '{SVID_SCOPE_EXECUTOR}' AND executor_class = '{EXECUTOR_CLASS_MANAGED}'
            ORDER BY issued_at DESC
            LIMIT 1
            "#
            ),
        );
        let row = sqlx::query(&sql).bind(tenant).bind(vm_id).fetch_optional(&mut *conn).await?;
        let Some(row) = row.as_ref().map(issued_svid_from_row).transpose()? else {
            return Ok(None);
        };
        Ok(row.managed.map(|class| (class, row.owner_user_id)))
    }

    /// Revoke every unrevoked SVID issued for the instance lease `lease_id`
    /// (`issued_svids.lease_id`): the session-scoped identities of the
    /// per-session VM the lease records, when the lease reaches its hard
    /// deadline (Executor-Enrollment §3.1.1, K2, decision D5). On a
    /// caller-owned connection; it writes only `revoked_at`.
    ///
    /// `tenant` qualifies the statement when the caller acts for one
    /// organization. The local reaper passes `None`: it owns the daemon's own
    /// database, and a lease id names one lease (`instance_leases.lease_id` is
    /// the primary key), so its SVIDs are exactly the rows that name it.
    ///
    /// It takes no identity lock. The reaper runs it on the daemon's SQLite
    /// database, where writers serialize: a renewal holds the write lock
    /// ([`Self::lock_identity_on`]) from before it re-reads the row until it
    /// commits, so it either commits first, and this statement then revokes
    /// the renewed serial too, or it runs after and finds the row revoked. A
    /// row that records its deadline is capped at it in any case. A caller on
    /// PostgreSQL that must also exclude a renewal of a row recorded without
    /// a deadline takes [`Self::lock_identity_on`] for each identity first.
    pub async fn revoke_by_lease_on(
        conn: &mut sqlx::AnyConnection,
        tenant: Option<&str>,
        lease_id: &str,
        revoked_at_unix: i64,
    ) -> Result<u64> {
        let sql = portable_conn(
            conn,
            r#"
            UPDATE issued_svids
            SET revoked_at = ?
            WHERE lease_id = ? AND (? IS NULL OR tenant = ?) AND revoked_at IS NULL
            "#,
        );
        let res = sqlx::query(&sql)
            .bind(revoked_at_unix)
            .bind(lease_id)
            .bind(tenant)
            .bind(tenant)
            .execute(&mut *conn)
            .await?;
        Ok(res.rows_affected())
    }
}

/// Whether the session `session_id` exists and is not terminal (the stored
/// spellings of `SessionStatus::is_terminal`). A session-scoped SVID is renewed
/// only while this holds (Executor-Enrollment §3.1.1). On a caller-owned
/// connection, normally a transaction signed for the session's organization,
/// in which another organization's session reads as absent.
pub async fn session_is_live_on(conn: &mut sqlx::AnyConnection, session_id: &str) -> Result<bool> {
    let sql = portable_conn(
        conn,
        &format!(
            "SELECT COUNT(*) AS live FROM sessions WHERE id = ? AND status NOT IN ({})",
            crate::task_operations::TERMINAL_SESSION_STATUSES
        ),
    );
    let live: i64 = sqlx::query(&sql)
        .bind(session_id)
        .fetch_one(&mut *conn)
        .await?
        .try_get("live")?;
    Ok(live > 0)
}

// =============================================================================
// enrollment_jtis: bootstrap-token replay store
// =============================================================================

/// Bootstrap-token `jti` consume + cleanup operations.
pub struct EnrollmentJtiStore<'a> {
    pool: &'a AnyPool,
}

/// Result of attempting to consume a jti.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsumeJtiOutcome {
    /// First consumption — the row was inserted.
    Consumed,
    /// The jti was already present — the caller MUST reject the
    /// redemption with `409 token_already_used`.
    AlreadyConsumed,
}

impl<'a> EnrollmentJtiStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Atomically record that `jti` has been redeemed for `vm_id`.
    ///
    /// Returns [`ConsumeJtiOutcome::Consumed`] on first redemption and
    /// [`ConsumeJtiOutcome::AlreadyConsumed`] on any subsequent attempt.
    /// `exp_unix` and `consumed_at_unix` are stored verbatim; the
    /// handler is responsible for providing wall-clock time.
    pub async fn consume(
        &self,
        jti: &str,
        exp_unix: i64,
        consumed_at_unix: i64,
        vm_id: &str,
    ) -> Result<ConsumeJtiOutcome> {
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO enrollment_jtis (jti, exp, consumed_at, vm_id)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(jti) DO NOTHING
            "#,
        )
        .await?;
        let res = sqlx::query(&sql)
            .bind(jti)
            .bind(exp_unix)
            .bind(consumed_at_unix)
            .bind(vm_id)
            .execute(self.pool)
            .await?;

        if res.rows_affected() == 0 {
            Ok(ConsumeJtiOutcome::AlreadyConsumed)
        } else {
            Ok(ConsumeJtiOutcome::Consumed)
        }
    }

    /// Test-only helper: read back a consumed jti row.
    pub async fn exists(&self, jti: &str) -> Result<bool> {
        let sql = portable(self.pool, "SELECT 1 FROM enrollment_jtis WHERE jti = ?").await?;
        let row = sqlx::query(&sql).bind(jti).fetch_optional(self.pool).await?;
        Ok(row.is_some())
    }

    /// Delete rows whose `exp` is older than `cutoff_unix`.
    ///
    /// The handler invokes this opportunistically on ~1% of
    /// `consume` calls so the table stays bounded without a
    /// dedicated background task. Returns the number of rows deleted.
    pub async fn prune_expired(&self, cutoff_unix: i64) -> Result<u64> {
        let sql = portable(self.pool, "DELETE FROM enrollment_jtis WHERE exp < ?").await?;
        let res = sqlx::query(&sql).bind(cutoff_unix).execute(self.pool).await?;
        Ok(res.rows_affected())
    }
}

// =============================================================================
// bootstrap_pickups: second-stage payload staging
// =============================================================================

/// One row in the `bootstrap_pickups` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapPickupRow {
    pub vm_id: String,
    pub pickup_token: String,
    pub pickup_token_jti: String,
    pub pickup_token_exp: i64,
    pub full_payload: Vec<u8>,
    pub consumed_at: Option<i64>,
    pub created_at: i64,
}

/// Outcome of a pickup-redeem attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickupRedeemOutcome {
    /// First redemption — returns the staged payload.
    Delivered(Vec<u8>),
    /// The pickup row exists but its token has already been consumed.
    AlreadyConsumed,
    /// The token expired before redemption.
    Expired,
    /// The token did not match the row's expected pickup_token.
    TokenMismatch,
    /// No row exists for the given vm_id.
    VmUnknown,
}

/// CRUD for `bootstrap_pickups`.
pub struct BootstrapPickupStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> BootstrapPickupStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Insert or replace a pickup row for `vm_id`.
    ///
    /// Operators can re-stage a payload (e.g. when the VM provisioner
    /// retries); the portable upsert makes the latest call win.
    pub async fn stage(
        &self,
        vm_id: &str,
        pickup_token: &str,
        pickup_token_jti: &str,
        pickup_token_exp_unix: i64,
        full_payload: &[u8],
        created_at_unix: i64,
    ) -> Result<()> {
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO bootstrap_pickups (
                vm_id, pickup_token, pickup_token_jti, pickup_token_exp,
                full_payload, consumed_at, created_at
            ) VALUES (?, ?, ?, ?, ?, NULL, ?)
            ON CONFLICT(vm_id) DO UPDATE SET
                pickup_token = excluded.pickup_token,
                pickup_token_jti = excluded.pickup_token_jti,
                pickup_token_exp = excluded.pickup_token_exp,
                full_payload = excluded.full_payload,
                consumed_at = NULL,
                created_at = excluded.created_at
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(vm_id)
            .bind(pickup_token)
            .bind(pickup_token_jti)
            .bind(pickup_token_exp_unix)
            .bind(full_payload)
            .bind(created_at_unix)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Atomic redeem: check row, validate token + expiry, mark consumed,
    /// return payload.
    ///
    /// Runs inside a transaction so two concurrent redemptions cannot
    /// both succeed. The `now_unix` parameter is the wall-clock the
    /// handler used for expiry comparison; we pass it explicitly so
    /// tests can drive deterministic outcomes.
    pub async fn redeem(
        &self,
        vm_id: &str,
        presented_token: &str,
        now_unix: i64,
    ) -> Result<PickupRedeemOutcome> {
        let select_template = if backend_is_postgres(self.pool).await? {
            r#"
            SELECT pickup_token, pickup_token_exp, full_payload, consumed_at
            FROM bootstrap_pickups
            WHERE vm_id = ?
            FOR UPDATE
            "#
        } else {
            r#"
            SELECT pickup_token, pickup_token_exp, full_payload, consumed_at
            FROM bootstrap_pickups
            WHERE vm_id = ?
            "#
        };
        let select_sql = portable(self.pool, select_template).await?;
        let update_sql = portable(
            self.pool,
            "UPDATE bootstrap_pickups SET consumed_at = ? WHERE vm_id = ?",
        )
        .await?;
        let mut tx = self.pool.begin().await?;

        let row_opt = sqlx::query(&select_sql).bind(vm_id).fetch_optional(&mut *tx).await?;

        let Some(row) = row_opt else {
            tx.commit().await?;
            return Ok(PickupRedeemOutcome::VmUnknown);
        };

        let stored_token: String = row.try_get("pickup_token").map_err(Error::Database)?;
        let exp: i64 = row.try_get("pickup_token_exp").map_err(Error::Database)?;
        let payload: Vec<u8> = row.try_get("full_payload").map_err(Error::Database)?;
        let consumed_at: Option<i64> = row.try_get("consumed_at").map_err(Error::Database)?;

        if consumed_at.is_some() {
            tx.commit().await?;
            return Ok(PickupRedeemOutcome::AlreadyConsumed);
        }
        if !constant_time_eq(stored_token.as_bytes(), presented_token.as_bytes()) {
            // We deliberately do NOT touch `consumed_at` on a token
            // mismatch — a wrong token from a probe shouldn't lock the
            // legitimate enroller out of its own pickup. The handler
            // surfaces this as 401 token_expired to avoid leaking the
            // existence of a row to an attacker (the rate-limit
            // middleware does the heavy lifting against probing).
            tx.commit().await?;
            return Ok(PickupRedeemOutcome::TokenMismatch);
        }
        if exp < now_unix {
            tx.commit().await?;
            return Ok(PickupRedeemOutcome::Expired);
        }

        // Mark consumed and commit.
        sqlx::query(&update_sql).bind(now_unix).bind(vm_id).execute(&mut *tx).await?;

        tx.commit().await?;
        Ok(PickupRedeemOutcome::Delivered(payload))
    }

    /// Test-only helper: fetch the raw row.
    pub async fn get_row(&self, vm_id: &str) -> Result<Option<BootstrapPickupRow>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT vm_id, pickup_token, pickup_token_jti, pickup_token_exp,
                   full_payload, consumed_at, created_at
            FROM bootstrap_pickups
            WHERE vm_id = ?
            "#,
        )
        .await?;
        let row_opt = sqlx::query(&sql).bind(vm_id).fetch_optional(self.pool).await?;

        match row_opt {
            None => Ok(None),
            Some(r) => Ok(Some(BootstrapPickupRow {
                vm_id: r.try_get("vm_id").map_err(Error::Database)?,
                pickup_token: r.try_get("pickup_token").map_err(Error::Database)?,
                pickup_token_jti: r.try_get("pickup_token_jti").map_err(Error::Database)?,
                pickup_token_exp: r.try_get("pickup_token_exp").map_err(Error::Database)?,
                full_payload: r.try_get("full_payload").map_err(Error::Database)?,
                consumed_at: r.try_get("consumed_at").map_err(Error::Database)?,
                created_at: r.try_get("created_at").map_err(Error::Database)?,
            })),
        }
    }
}

/// Length-checked constant-time byte comparison.
///
/// Used for the pickup-token bearer-secret check so a network attacker
/// cannot recover the stored token byte-by-byte via a timing oracle. The
/// length comparison short-circuits, which only leaks the secret's length
/// (already bounded/public), not its contents.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut acc = 0u8;
    for i in 0..a.len() {
        acc |= a[i] ^ b[i];
    }
    acc == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    #[test]
    fn constant_time_eq_matches_and_rejects() {
        assert!(constant_time_eq(b"token", b"token"));
        assert!(!constant_time_eq(b"token", b"toked"));
        assert!(!constant_time_eq(b"token", b"tokens"));
        assert!(!constant_time_eq(b"token", b""));
        assert!(constant_time_eq(b"", b""));
    }

    async fn open_db() -> Database {
        Database::open_in_memory().await.expect("open in-memory db")
    }

    #[tokio::test]
    async fn jti_first_consume_succeeds_second_returns_already_consumed() {
        let db = open_db().await;
        let store = EnrollmentJtiStore::new(db.pool());

        let outcome = store.consume("jti-1", 1_000_000, 999_000, "vm-1").await.expect("consume");
        assert_eq!(outcome, ConsumeJtiOutcome::Consumed);

        let outcome = store.consume("jti-1", 1_000_000, 999_001, "vm-1").await.expect("consume");
        assert_eq!(outcome, ConsumeJtiOutcome::AlreadyConsumed);

        assert!(store.exists("jti-1").await.expect("exists"));
    }

    #[tokio::test]
    async fn jti_prune_deletes_expired_rows_only() {
        let db = open_db().await;
        let store = EnrollmentJtiStore::new(db.pool());

        store.consume("old", 100, 99, "vm-a").await.expect("consume old");
        store.consume("fresh", 1_000_000_000, 999, "vm-b").await.expect("consume fresh");

        let deleted = store.prune_expired(200).await.expect("prune");
        assert_eq!(deleted, 1);
        assert!(!store.exists("old").await.expect("exists"));
        assert!(store.exists("fresh").await.expect("exists"));
    }

    #[tokio::test]
    async fn pickup_redeem_flow_single_use() {
        let db = open_db().await;
        let store = BootstrapPickupStore::new(db.pool());

        let payload = br#"{"vm_id":"vm-1"}"#.to_vec();
        store
            .stage("vm-1", "tok", "tok-jti", 1_000_000, &payload, 0)
            .await
            .expect("stage");

        let first = store.redeem("vm-1", "tok", 500_000).await.expect("redeem");
        assert_eq!(first, PickupRedeemOutcome::Delivered(payload));

        let second = store.redeem("vm-1", "tok", 500_001).await.expect("redeem");
        assert_eq!(second, PickupRedeemOutcome::AlreadyConsumed);
    }

    /// The first issuance of an executor in an organization is its enrollment
    /// instant: a later rotation, a revocation of the first row and another
    /// organization's issuance under the same id do not move it.
    #[tokio::test]
    async fn first_issuance_is_the_earliest_row_of_that_tenant_and_vm() {
        let db = open_db().await;
        let store = IssuedSvidStore::new(db.pool());
        let row = |serial: &str, tenant: &str, issued_at: i64| IssuedSvidRow {
            serial_hex: serial.to_string(),
            tenant: tenant.to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: "vm-1".to_string(),
            spiffe_id: "spiffe://example.test/ah/executor/vm-1".to_string(),
            issued_at,
            expires_at: issued_at + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        };
        assert_eq!(
            store.first_issued_at_for_tenant_and_vm("org-a", "vm-1").await.unwrap(),
            None,
            "never issued"
        );
        store.record_issued(&row("aa01", "org-a", 2_000)).await.unwrap();
        store.record_issued(&row("aa02", "org-a", 5_000)).await.unwrap();
        store.record_issued(&row("bb01", "org-b", 1_000)).await.unwrap();
        store.revoke_by_serial("aa01", 3_000).await.unwrap();
        assert_eq!(
            store.first_issued_at_for_tenant_and_vm("org-a", "vm-1").await.unwrap(),
            Some(2_000)
        );
        assert_eq!(
            store.first_issued_at_for_tenant_and_vm("org-b", "vm-1").await.unwrap(),
            Some(1_000)
        );
        assert_eq!(
            store.first_issued_at_for_tenant_and_vm("org-a", "vm-2").await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn pickup_redeem_unknown_vm() {
        let db = open_db().await;
        let store = BootstrapPickupStore::new(db.pool());

        let out = store.redeem("nope", "x", 0).await.expect("redeem");
        assert_eq!(out, PickupRedeemOutcome::VmUnknown);
    }

    #[tokio::test]
    async fn pickup_redeem_token_mismatch_does_not_consume() {
        let db = open_db().await;
        let store = BootstrapPickupStore::new(db.pool());

        store.stage("vm-1", "tok", "tok-jti", 1_000_000, b"x", 0).await.expect("stage");

        let bad = store.redeem("vm-1", "wrong", 100).await.expect("redeem");
        assert_eq!(bad, PickupRedeemOutcome::TokenMismatch);

        // Legit token still works after a bad probe.
        let good = store.redeem("vm-1", "tok", 100).await.expect("redeem");
        assert_eq!(good, PickupRedeemOutcome::Delivered(b"x".to_vec()));
    }

    #[tokio::test]
    async fn pickup_redeem_expired() {
        let db = open_db().await;
        let store = BootstrapPickupStore::new(db.pool());

        store.stage("vm-1", "tok", "tok-jti", 100, b"x", 0).await.expect("stage");

        let out = store.redeem("vm-1", "tok", 200).await.expect("redeem");
        assert_eq!(out, PickupRedeemOutcome::Expired);
    }
}
