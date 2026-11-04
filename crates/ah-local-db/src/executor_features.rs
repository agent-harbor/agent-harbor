// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Persistence for executor capability advertisements (Milestone M8.d).
//!
//! Backs the [Executor Enrollment §6.8 "Feature-set storage"] schema. The
//! server-side handler for the QUIC control channel's `Hello` message
//! (`ah-connectivity::Hello`) calls [`ExecutorFeaturesStore::replace_features`]
//! after validating the executor's tenant binding; on disconnect, it calls
//! [`ExecutorFeaturesStore::clear_for_executor`]. The scheduler (M8.f)
//! queries this table via [`ExecutorFeaturesStore::find_executors_by_feature`]
//! when placing sessions against `required_features` constraints.
//!
//! Concurrency / atomicity: the write path runs inside a SQL transaction so
//! a concurrent reader either sees the executor's old set or the new one,
//! never a mid-replace mix.
//!
//! ## Hosted (PostgreSQL) isolation
//!
//! Every row carries `org_id`, the organization authorized by the executor's
//! own issued SVID ([`ExecutorFeaturesStore::replace_features_for_org`]; the
//! gateway stamps it from the `issued_svids` row it validated at the mTLS
//! handshake, never from the cleartext `Hello`). On the hosted backend the
//! column is NOT NULL and `ah-migrate` converges the relation to forced tenant
//! row-level security keyed on it:
//!
//! * the executor gateway writes through a cross-organization policy for
//!   exactly that (it cannot sign an org context, and one connection's
//!   `Hello` names the org it serves), scoped to the dedicated
//!   executor-gateway login ([`crate::hosted_executor_gateway_role`]). Its
//!   replace and clear delete only the rows of the organization it stamps
//!   ([`ExecutorFeaturesStore::replace_features_for_org`],
//!   [`ExecutorFeaturesStore::clear_for_executor_of_org`]): an executor id
//!   is not globally unique (an attested cloud instance id is chosen by the
//!   provider, not namespaced by the organization), so an executor of one
//!   organization can never erase or overwrite another organization's
//!   inventory under the same id. The table's key includes `org_id`
//!   (`20260929000001_executor_features_org_key`), so each organization's
//!   inventory of one executor id exists on its own: an instance id
//!   re-enrolled into another organization writes its inventory even while
//!   the old organization's rows are still there (a gateway crash skips the
//!   disconnect clear);
//! * request traffic may only read, and only inside the requesting
//!   organization's signed transaction
//!   ([`crate::Database::begin_tenant_tx`]), so its readers take a caller-owned
//!   connection ([`ExecutorFeaturesStore::list_for_executor_on`],
//!   [`ExecutorFeaturesStore::list_known_executors_on`],
//!   [`ExecutorFeaturesStore::find_executors_by_feature_on`]) and row security
//!   answers for that organization only. A read on a bare request-pool
//!   connection sees no row at all.
//!
//! Every statement that names one executor outside a signed transaction also
//! names its organization ([`ExecutorFeaturesStore::list_for_executor_of_org`],
//! [`ExecutorFeaturesStore::get_feature_set_hash_of_org`],
//! [`ExecutorFeaturesStore::apply_health_diff_of_org`], and the gateway's
//! replace and clear). Such a caller either bypasses row security (the
//! gateway's inventory policy is organization-agnostic) or has none to rely on
//! (SQLite), so a statement keyed by the executor id alone would read, hash or
//! update two organizations' inventories of one instance id as one.
//!
//! Locally (SQLite) the column is nullable and no request reader filters on
//! it: the local placement matcher scopes candidates through `issued_svids`,
//! and a single-user deployment has one organization. The local gateway stamps
//! one tenant (its fleet's), so a local executor holds one inventory;
//! unstamped rows stay unique per `(executor_id, feature_name)` and belong to
//! the one local fleet, so every organization-qualified statement includes
//! them.
//!
//! Every statement is written with `?` placeholders and passes through
//! [`portable`] / [`portable_conn`], so the same SQL runs on both backends.
//!
//! Encoding contract (must stay in sync with the `executor_features` table in
//! the genesis migration, `20260926000002_executor_features_org` and
//! `20260929000001_executor_features_org_key`):
//!
//! * `attributes` — `serde_json::to_vec` of the
//!   [`FeatureDescriptor::attributes`] `BTreeMap`. Round-trips through
//!   `serde_json::from_slice` back into a `BTreeMap<String, Value>` on
//!   load. We don't reuse the M8.a `attribute_bag_serde` envelope because
//!   here the bytes are stored directly (no outer Vec wrapper).
//!
//! * `scope` — encoded as `"system_wide"`, `"singleton"`, or
//!   `"per_session_account:<u16>"` via [`encode_scope`] /
//!   [`decode_scope`]. This is the shortest stable on-disk form that
//!   round-trips losslessly and is also human-readable for `sqlite3`
//!   debugging.
//!
//! * `health` — the snake_case enum tag (`"available"`, `"degraded"`,
//!   `"unavailable"`). The variant payload (the `reason` string for the
//!   non-`Available` cases) lives in `health_detail`. `Available` writes
//!   `NULL` for `health_detail`.
//!
//! [Executor Enrollment §6.8 "Feature-set storage"]: ../../../../specs/Executor-Enrollment.md

use std::collections::BTreeMap;

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureHealthDiff, FeatureName, FeatureScope, FeatureSetHash,
    feature_set_hash,
};
use sqlx::{AnyPool, Row};

use crate::db_time::conn_is_postgres;
use crate::dialect::{portable, portable_conn};
use crate::{Error, Result};

/// The hosted cross-organization policy through which the executor gateway
/// writes `executor_features`. `ah-migrate` converges it and the hosted boot
/// posture check asserts it; request traffic never matches it. It is scoped to
/// the dedicated executor-gateway login
/// ([`crate::hosted_executor_gateway_role`]) and nothing else.
pub const HOSTED_EXECUTOR_FEATURES_GATEWAY_POLICY: &str = "ah_gateway_inventory";

/// The `executor_features` columns the hosted executor-gateway login may
/// update in place, sorted: [`ExecutorFeaturesStore::apply_health_diff_of_org`]
/// (a heartbeat's health diff, Executor-Enrollment M8.e) writes only these.
/// The inventory's identity, organization, version, attributes and scope
/// change only through a full replace. `ah-migrate` grants exactly these as a
/// column-level UPDATE and the hosted boot posture check asserts it.
pub const HOSTED_EXECUTOR_FEATURES_GATEWAY_UPDATE_COLUMNS: [&str; 3] =
    ["health", "health_detail", "updated_at"];

/// The predicate selecting one executor's rows stamped with one organization,
/// and its legacy unstamped rows. It binds the executor id, then the
/// organization. The organization comparison is textual: `org_id` is UUID on
/// the hosted backend and TEXT locally. Hosted rows are never unstamped (the
/// column is NOT NULL there); locally the rows written before the column
/// existed are NULL and belong to the one local fleet.
///
/// Every statement that names an executor outside a signed transaction uses
/// it, because an executor id alone does not name one executor (see the module
/// docs).
macro_rules! executor_rows_of_org {
    () => {
        "executor_id = ? AND (org_id IS NULL OR CAST(org_id AS TEXT) = ?)"
    };
}

/// Delete one executor's rows of one organization (`executor_rows_of_org!`).
const DELETE_EXECUTOR_ROWS_OF_ORG: &str = concat!(
    "DELETE FROM executor_features WHERE ",
    executor_rows_of_org!()
);

/// One executor's advertised features of one organization, in `feature_name`
/// order (`executor_rows_of_org!`).
const SELECT_EXECUTOR_ROWS_OF_ORG: &str = concat!(
    "SELECT feature_name, feature_version, attributes, scope, health, health_detail \
     FROM executor_features WHERE ",
    executor_rows_of_org!(),
    " ORDER BY feature_name ASC"
);

/// Set one feature of one executor of one organization to a `Degraded` or
/// `Unavailable` health, unless it is already there with the same reason. Binds
/// the health tag, the detail, `updated_at`, the executor id, the organization,
/// the feature name, then the health tag and the detail again.
const UPDATE_HEALTH_WITH_DETAIL_OF_ORG: &str = concat!(
    "UPDATE executor_features SET health = ?, health_detail = ?, updated_at = ? WHERE ",
    executor_rows_of_org!(),
    " AND feature_name = ? \
     AND NOT (health = ? AND health_detail IS NOT NULL AND health_detail = ?)"
);

/// Set one feature of one executor of one organization `Available`, unless it
/// already is. Binds the health tag, `updated_at`, the executor id, the
/// organization, the feature name, then the health tag again.
const UPDATE_HEALTH_AVAILABLE_OF_ORG: &str = concat!(
    "UPDATE executor_features SET health = ?, health_detail = NULL, updated_at = ? WHERE ",
    executor_rows_of_org!(),
    " AND feature_name = ? AND NOT (health = ? AND health_detail IS NULL)"
);

/// Database operations for the `executor_features` table.
///
/// Stateless: callers create one per logical operation (the underlying
/// `sqlx::AnyPool` is the shared resource). All methods are async and
/// take `&self` so a single instance can be shared across tasks.
pub struct ExecutorFeaturesStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> ExecutorFeaturesStore<'a> {
    /// Construct a store bound to the given connection pool.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Replace the entire advertised feature set for `executor_id`.
    ///
    /// Runs inside a transaction: existing rows are deleted and the new
    /// rows are inserted in a single atomic operation, so a concurrent
    /// reader observes either the prior full set or the new full set —
    /// never a partial overlap. This matches the §6.8 "Hello receipt"
    /// semantics where every Hello / `FeaturesReannounce` reply carries
    /// the executor's complete inventory.
    ///
    /// Empty `features` is allowed and produces an executor row count of
    /// zero (used on disconnect — see [`Self::clear_for_executor`]).
    ///
    /// The rows carry no organization (`org_id` NULL). That is the local
    /// single-user inventory; the hosted table requires one, so a hosted
    /// writer uses [`Self::replace_features_for_org`] and this form fails
    /// there rather than write rows no organization could ever read.
    pub async fn replace_features(
        &self,
        executor_id: &str,
        features: &[FeatureDescriptor],
    ) -> Result<()> {
        self.replace_features_stamped(executor_id, None, features).await
    }

    /// [`Self::replace_features`] stamped with `org_id`, the organization the
    /// executor's issued SVID authorizes. This is what the executor gateway
    /// calls on `Hello`: on the hosted backend the stamp is the row's tenant
    /// key, so only that organization's signed transactions can see the
    /// inventory (see the module docs).
    ///
    /// Only this organization's rows (and legacy unstamped local rows) are
    /// replaced. A row another organization stamped for the same executor id
    /// survives untouched beside this organization's rows: the key includes
    /// the organization, so the two inventories never collide.
    pub async fn replace_features_for_org(
        &self,
        executor_id: &str,
        org_id: &str,
        features: &[FeatureDescriptor],
    ) -> Result<()> {
        self.replace_features_stamped(executor_id, Some(org_id), features).await
    }

    async fn replace_features_stamped(
        &self,
        executor_id: &str,
        org_id: Option<&str>,
        features: &[FeatureDescriptor],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;

        // The DELETE is the transaction's first statement, so a SQLite writer
        // takes the write lock before it reads anything.
        match org_id {
            Some(org_id) => {
                let delete = portable_conn(&mut tx, DELETE_EXECUTOR_ROWS_OF_ORG);
                sqlx::query(&delete).bind(executor_id).bind(org_id).execute(&mut *tx).await?;
            }
            None => {
                let delete = portable_conn(
                    &mut tx,
                    "DELETE FROM executor_features WHERE executor_id = ?",
                );
                sqlx::query(&delete).bind(executor_id).execute(&mut *tx).await?;
            }
        }

        // `org_id` is UUID on the hosted backend and TEXT locally; a text
        // parameter is not assignable to a UUID column.
        let org_bind = if conn_is_postgres(&mut tx) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let insert = portable_conn(
            &mut tx,
            &format!(
                r#"
                INSERT INTO executor_features (
                    executor_id, feature_name, feature_version,
                    attributes, scope, health, health_detail, updated_at, org_id
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, {org_bind})
                "#
            ),
        );
        let updated_at = chrono::Utc::now().to_rfc3339();
        for feature in features {
            let attributes_bytes = serde_json::to_vec(&feature.attributes)?;
            let scope_str = encode_scope(&feature.scope);
            let (health_tag, health_detail) = encode_health(&feature.health);

            sqlx::query(&insert)
                .bind(executor_id)
                .bind(feature.name.as_str())
                .bind(&feature.version)
                .bind(&attributes_bytes)
                .bind(&scope_str)
                .bind(health_tag)
                .bind(health_detail.as_deref())
                .bind(&updated_at)
                .bind(org_id)
                .execute(&mut *tx)
                .await?;
        }

        tx.commit().await?;
        Ok(())
    }

    /// List the features one organization's executor advertises: the rows of
    /// `executor_id` stamped with `org_id`, plus legacy unstamped local rows.
    ///
    /// Returns the rows in `feature_name` ascending order so test
    /// assertions and admin tooling get a deterministic shape. Empty if
    /// the executor has nothing advertised for that organization (including:
    /// disconnected executors that have been cleared via
    /// [`Self::clear_for_executor_of_org`]).
    ///
    /// The organization predicate is explicit, so the answer does not depend on
    /// row security: this is the form for a caller that bypasses it (the
    /// gateway, whose inventory policy is organization-agnostic) or has none
    /// (SQLite). Another organization's inventory of the same executor id is
    /// never part of the answer. A hosted request reads through
    /// [`Self::list_for_executor_on`] in its signed transaction instead.
    pub async fn list_for_executor_of_org(
        &self,
        executor_id: &str,
        org_id: &str,
    ) -> Result<Vec<FeatureDescriptor>> {
        let sql = portable(self.pool, SELECT_EXECUTOR_ROWS_OF_ORG).await?;
        let rows = sqlx::query(&sql).bind(executor_id).bind(org_id).fetch_all(self.pool).await?;
        rows.iter().map(Self::map_row).collect()
    }

    /// [`Self::list_for_executor_of_org`] on a caller-owned connection,
    /// normally `org_id`'s signed transaction. The organization predicate is
    /// explicit, so another organization's inventory of the same executor id
    /// is never part of the answer, on either backend.
    pub async fn list_for_executor_of_org_on(
        conn: &mut sqlx::AnyConnection,
        executor_id: &str,
        org_id: &str,
    ) -> Result<Vec<FeatureDescriptor>> {
        let sql = portable_conn(conn, SELECT_EXECUTOR_ROWS_OF_ORG);
        let rows = sqlx::query(&sql).bind(executor_id).bind(org_id).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map_row).collect()
    }

    /// List `executor_id`'s advertised features on a caller-owned connection,
    /// normally the requesting organization's signed transaction
    /// ([`crate::Database::begin_tenant_tx`]). On the hosted backend forced
    /// row-level security then returns only that organization's rows, and on a
    /// bare request-pool connection none at all. On SQLite (a single-user
    /// deployment with one organization) every row of the executor.
    ///
    /// Returns the rows in `feature_name` ascending order.
    pub async fn list_for_executor_on(
        conn: &mut sqlx::AnyConnection,
        executor_id: &str,
    ) -> Result<Vec<FeatureDescriptor>> {
        let sql = portable_conn(
            conn,
            r#"
            SELECT feature_name, feature_version, attributes,
                   scope, health, health_detail
            FROM executor_features
            WHERE executor_id = ?
            ORDER BY feature_name ASC
            "#,
        );
        let rows = sqlx::query(&sql).bind(executor_id).fetch_all(&mut *conn).await?;

        rows.iter().map(Self::map_row).collect()
    }

    /// List every executor that has at least one advertised feature row.
    ///
    /// Returns the executor IDs in lexicographic order. Runs on a pooled
    /// connection with no org context: every executor locally, none on the
    /// hosted request pool. A hosted reader uses
    /// [`Self::list_known_executors_on`] in its signed transaction.
    pub async fn list_known_executors(&self) -> Result<Vec<String>> {
        let mut conn = self.pool.acquire().await?;
        Self::list_known_executors_on(&mut conn).await
    }

    /// [`Self::list_known_executors`] on a caller-owned connection, normally
    /// the requesting organization's signed transaction
    /// ([`crate::Database::begin_tenant_tx`]). This is the backing query for
    /// the M8.g `GET /api/v1/executors` inventory endpoint when no `features=`
    /// filter is supplied — "show me everyone you know about" — and on the
    /// hosted backend row security answers it for that organization only.
    pub async fn list_known_executors_on(conn: &mut sqlx::AnyConnection) -> Result<Vec<String>> {
        let rows = sqlx::query(
            "SELECT DISTINCT executor_id FROM executor_features ORDER BY executor_id ASC",
        )
        .fetch_all(&mut *conn)
        .await?;
        rows.iter().map(|r| Ok(r.try_get::<String, _>("executor_id")?)).collect()
    }

    /// Find executors advertising a specific feature.
    ///
    /// Runs on a pooled connection with no org context: locally every
    /// advertiser, on the hosted request pool none. A hosted reader uses
    /// [`Self::find_executors_by_feature_on`] in its signed transaction.
    pub async fn find_executors_by_feature(
        &self,
        feature_name: &FeatureName,
        healthy_only: bool,
    ) -> Result<Vec<String>> {
        let mut conn = self.pool.acquire().await?;
        Self::find_executors_by_feature_on(&mut conn, feature_name, healthy_only).await
    }

    /// [`Self::find_executors_by_feature`] on a caller-owned connection,
    /// normally the requesting organization's signed transaction
    /// ([`crate::Database::begin_tenant_tx`]); on the hosted backend row
    /// security answers it for that organization only.
    ///
    /// Returns the `executor_id`s in lexicographic order. When
    /// `healthy_only` is `true`, only rows whose `health` column is
    /// `"available"` are returned — this is the scheduler's hot path
    /// (M8.f). When `false`, degraded and unavailable advertisements are
    /// included; this is what the admin REST surface uses to surface
    /// "this executor advertises X but it's currently down".
    pub async fn find_executors_by_feature_on(
        conn: &mut sqlx::AnyConnection,
        feature_name: &FeatureName,
        healthy_only: bool,
    ) -> Result<Vec<String>> {
        let sql = if healthy_only {
            r#"
            SELECT DISTINCT executor_id
            FROM executor_features
            WHERE feature_name = ? AND health = 'available'
            ORDER BY executor_id ASC
            "#
        } else {
            r#"
            SELECT DISTINCT executor_id
            FROM executor_features
            WHERE feature_name = ?
            ORDER BY executor_id ASC
            "#
        };

        let sql = portable_conn(conn, sql);
        let rows = sqlx::query(&sql).bind(feature_name.as_str()).fetch_all(&mut *conn).await?;

        rows.iter().map(|r| Ok(r.try_get::<String, _>("executor_id")?)).collect()
    }

    /// Clear every advertised feature for an executor.
    ///
    /// Used by the control-plane handler when the QUIC connection closes
    /// (graceful `Goodbye` or unexpected drop). The scheduler's "where
    /// can I run X?" lookups then immediately stop returning this
    /// executor without the operator having to wait for a TTL.
    ///
    /// Idempotent: clearing an executor with no rows is a no-op success.
    ///
    /// Unqualified by organization, for local single-user callers; the
    /// executor gateway clears through [`Self::clear_for_executor_of_org`].
    pub async fn clear_for_executor(&self, executor_id: &str) -> Result<()> {
        let sql = portable(
            self.pool,
            "DELETE FROM executor_features WHERE executor_id = ?",
        )
        .await?;
        sqlx::query(&sql).bind(executor_id).execute(self.pool).await?;
        Ok(())
    }

    /// [`Self::clear_for_executor`] limited to the rows stamped with `org_id`
    /// (and legacy unstamped local rows). This is what the executor gateway
    /// calls when a connection closes: it clears the inventory of the
    /// organization whose SVID that connection presented and nothing another
    /// organization stamped under the same executor id.
    ///
    /// Idempotent: clearing an executor with no rows is a no-op success.
    pub async fn clear_for_executor_of_org(&self, executor_id: &str, org_id: &str) -> Result<()> {
        let sql = portable(self.pool, DELETE_EXECUTOR_ROWS_OF_ORG).await?;
        sqlx::query(&sql).bind(executor_id).bind(org_id).execute(self.pool).await?;
        Ok(())
    }

    /// Read the canonical feature-set hash of one organization's executor
    /// (M8.e): the hash of [`Self::list_for_executor_of_org`].
    ///
    /// Returns `Some(hash)` if that organization's executor has at least one
    /// feature row, or `None` if it has no advertised features at all
    /// (either it was never seen, or its rows were cleared via
    /// [`Self::clear_for_executor_of_org`]). Another organization's inventory
    /// under the same executor id never enters the hash: the heartbeat
    /// drift check compares the hash an executor reports with the inventory
    /// of the organization its SVID authorizes.
    ///
    /// **Storage strategy**: this implementation **recomputes** the
    /// hash from the stored rows on every call and runs
    /// [`feature_set_hash`] over them. Pros: zero extra schema, no
    /// risk of the hash column drifting from the row contents. Cons:
    /// O(rows-per-executor) work per call. This is fine for the
    /// heartbeat-time mismatch check (one query per heartbeat per
    /// executor, and the row count is bounded by the canonical feature
    /// catalog plus a small number of non-canonical entries — well
    /// under 100 rows in practice). If profiling later shows this on
    /// the hot path, the migration step is straightforward: add a
    /// `feature_set_hash` column on a per-executor metadata row and
    /// update it at the end of [`Self::replace_features_for_org`] /
    /// [`Self::apply_health_diff_of_org`].
    pub async fn get_feature_set_hash_of_org(
        &self,
        executor_id: &str,
        org_id: &str,
    ) -> Result<Option<FeatureSetHash>> {
        let features = self.list_for_executor_of_org(executor_id, org_id).await?;
        if features.is_empty() {
            Ok(None)
        } else {
            Ok(Some(feature_set_hash(&features)))
        }
    }

    /// Apply a feature-health diff in place to one organization's executor
    /// (M8.e): the rows of `executor_id` stamped with `org_id`, plus legacy
    /// unstamped local rows. Another organization's inventory under the same
    /// executor id is never touched, whatever the diff names.
    ///
    /// For each `(name, health)` pair in `diff.changes`, updates the
    /// matching row's `health` + `health_detail` columns. Rows whose
    /// `feature_name` is **not** in the diff are left untouched. Pairs
    /// whose `feature_name` does not exist in the executor's stored
    /// set are silently ignored (the per-pair UPDATE matches zero
    /// rows). The whole batch runs inside a single transaction so a
    /// concurrent reader sees either the prior state or the new state
    /// — never a mid-apply mix.
    ///
    /// Returns the **total** number of rows updated across all pairs.
    /// This may be less than `diff.changes.len()` for two reasons:
    /// * Idempotency: a row already at the requested health updates
    ///   nothing (sqlite reports `0` `rows_affected` for a no-op
    ///   UPDATE). Applying the same diff twice produces `> 0` rows on
    ///   the first call and `0` on the second call.
    /// * Unknown feature names: a diff entry whose `name` is not in
    ///   the executor's stored advertisements is a no-op.
    ///
    /// The caller (server-side heartbeat handler) compares the returned
    /// count with `diff.changes.len()` to decide whether to log a warn
    /// about divergence between the executor's advertised set and what
    /// the server thinks it knows.
    pub async fn apply_health_diff_of_org(
        &self,
        executor_id: &str,
        org_id: &str,
        diff: &FeatureHealthDiff,
    ) -> Result<usize> {
        if diff.is_empty() {
            return Ok(0);
        }

        let mut tx = self.pool.begin().await?;
        let mut rows_updated: usize = 0;
        let updated_at = chrono::Utc::now().to_rfc3339();
        for (name, health) in &diff.changes {
            let (health_tag, health_detail) = encode_health(health);
            // The UPDATE keys on (executor_id, organization, feature_name) and
            // only touches the health columns; we deliberately leave the
            // attribute bag and scope untouched (those only mutate on
            // a full replace_features / FeaturesReannounce reply).
            //
            // Idempotency: the WHERE clause also excludes rows whose
            // current health already matches the requested target, so
            // sqlite reports rows_affected = 0 on the second apply.
            // We compare both the tag and the detail; for `Available`
            // the detail is NULL on the row, so we use IS NULL to
            // match (sqlite's three-valued logic rejects `= NULL`).
            let result = if let Some(detail) = health_detail.as_deref() {
                let sql = portable_conn(&mut tx, UPDATE_HEALTH_WITH_DETAIL_OF_ORG);
                sqlx::query(&sql)
                    .bind(health_tag)
                    .bind(detail)
                    .bind(&updated_at)
                    .bind(executor_id)
                    .bind(org_id)
                    .bind(name.as_str())
                    .bind(health_tag)
                    .bind(detail)
                    .execute(&mut *tx)
                    .await?
            } else {
                let sql = portable_conn(&mut tx, UPDATE_HEALTH_AVAILABLE_OF_ORG);
                sqlx::query(&sql)
                    .bind(health_tag)
                    .bind(&updated_at)
                    .bind(executor_id)
                    .bind(org_id)
                    .bind(name.as_str())
                    .bind(health_tag)
                    .execute(&mut *tx)
                    .await?
            };
            rows_updated = rows_updated.saturating_add(result.rows_affected() as usize);
        }
        tx.commit().await?;
        Ok(rows_updated)
    }

    fn map_row(row: &sqlx::any::AnyRow) -> Result<FeatureDescriptor> {
        let name_str: String = row.try_get("feature_name")?;
        let version: String = row.try_get("feature_version")?;
        let attributes_bytes: Vec<u8> = row.try_get("attributes")?;
        let scope_str: String = row.try_get("scope")?;
        let health_tag: String = row.try_get("health")?;
        let health_detail: Option<String> = row.try_get("health_detail")?;

        let name = FeatureName::new(name_str)
            .map_err(|e| Error::generic(format!("invalid feature_name in DB: {e}")))?;
        let attributes: BTreeMap<String, serde_json::Value> =
            serde_json::from_slice(&attributes_bytes)?;
        let scope = decode_scope(&scope_str)
            .ok_or_else(|| Error::generic(format!("invalid scope in DB: {scope_str:?}")))?;
        let health = decode_health(&health_tag, health_detail.as_deref())
            .ok_or_else(|| Error::generic(format!("invalid health in DB: {health_tag:?}")))?;

        Ok(FeatureDescriptor {
            name,
            version,
            attributes,
            scope,
            health,
        })
    }
}

/// Encode a [`FeatureScope`] into its on-disk string form.
///
/// `system_wide` and `singleton` map directly to the bare enum tag.
/// `PerSessionAccount` is encoded as `per_session_account:<u16>` so the
/// capacity round-trips losslessly. Decoded by [`decode_scope`].
fn encode_scope(scope: &FeatureScope) -> String {
    match scope {
        FeatureScope::SystemWide => "system_wide".to_string(),
        FeatureScope::Singleton => "singleton".to_string(),
        FeatureScope::PerSessionAccount { max_concurrent } => {
            format!("per_session_account:{max_concurrent}")
        }
    }
}

/// Inverse of [`encode_scope`].
fn decode_scope(s: &str) -> Option<FeatureScope> {
    if s == "system_wide" {
        Some(FeatureScope::SystemWide)
    } else if s == "singleton" {
        Some(FeatureScope::Singleton)
    } else if let Some(rest) = s.strip_prefix("per_session_account:") {
        rest.parse::<u16>()
            .ok()
            .map(|max_concurrent| FeatureScope::PerSessionAccount { max_concurrent })
    } else {
        None
    }
}

/// Encode a [`FeatureHealth`] into the on-disk `(health, health_detail)`
/// pair. `Available` has no detail; the other two carry their `reason`.
fn encode_health(health: &FeatureHealth) -> (&'static str, Option<String>) {
    match health {
        FeatureHealth::Available => ("available", None),
        FeatureHealth::Degraded { reason } => ("degraded", Some(reason.clone())),
        FeatureHealth::Unavailable { reason } => ("unavailable", Some(reason.clone())),
    }
}

/// Inverse of [`encode_health`].
///
/// `Degraded` and `Unavailable` require a non-empty `reason`. If
/// `health_detail` is `NULL` for those variants we substitute an empty
/// string rather than fail — the column is theoretically required by the
/// Rust type but practically optional in the schema, and the M8.e diff
/// surface may write a row with no reason for transient states.
fn decode_health(tag: &str, detail: Option<&str>) -> Option<FeatureHealth> {
    match tag {
        "available" => Some(FeatureHealth::Available),
        "degraded" => Some(FeatureHealth::Degraded {
            reason: detail.unwrap_or("").to_string(),
        }),
        "unavailable" => Some(FeatureHealth::Unavailable {
            reason: detail.unwrap_or("").to_string(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_round_trip() {
        for scope in [
            FeatureScope::SystemWide,
            FeatureScope::Singleton,
            FeatureScope::PerSessionAccount { max_concurrent: 1 },
            FeatureScope::PerSessionAccount {
                max_concurrent: 256,
            },
            FeatureScope::PerSessionAccount {
                max_concurrent: u16::MAX,
            },
        ] {
            let encoded = encode_scope(&scope);
            let decoded = decode_scope(&encoded).expect("decoded");
            assert_eq!(decoded, scope, "scope must round-trip via on-disk encoding");
        }
    }

    #[test]
    fn scope_decode_rejects_garbage() {
        assert!(decode_scope("").is_none());
        assert!(decode_scope("singleton:1").is_none());
        assert!(decode_scope("per_session_account:notanumber").is_none());
        assert!(decode_scope("per_session_account:").is_none());
        assert!(
            decode_scope("per_session_account:65536").is_none(),
            "u16 overflow"
        );
    }

    #[test]
    fn health_round_trip() {
        for health in [
            FeatureHealth::Available,
            FeatureHealth::Degraded {
                reason: "kernel module missing".to_string(),
            },
            FeatureHealth::Unavailable {
                reason: "service crashed".to_string(),
            },
        ] {
            let (tag, detail) = encode_health(&health);
            let decoded = decode_health(tag, detail.as_deref()).expect("decoded");
            assert_eq!(
                decoded, health,
                "health must round-trip via on-disk encoding"
            );
        }
    }

    // =========================================================================
    // M8.e: get_feature_set_hash_of_org + apply_health_diff_of_org
    // =========================================================================

    use crate::{Database, PoolConfig};

    /// The organization the executors in these tests belong to.
    const ORG: &str = "org-under-test";

    /// Open a brand-new on-disk SQLite database in a tempdir. Mirrors
    /// the per-test-file pattern used in
    /// `tests/executor_features_persistence.rs` (we deliberately do
    /// not use `:memory:` so each test starts with a fresh on-disk
    /// migration state).
    async fn fresh_db() -> (Database, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("create tempdir");
        let path = dir.path().join("executor_features.sqlite");
        let url = format!("sqlite:{}", path.display());
        let db = Database::open(&url, &PoolConfig::default())
            .await
            .expect("open sqlite database");
        (db, dir)
    }

    fn make_descriptor(name: &str, version: &str, health: FeatureHealth) -> FeatureDescriptor {
        FeatureDescriptor {
            name: FeatureName::new(name).expect("valid feature name"),
            version: version.to_string(),
            attributes: BTreeMap::new(),
            scope: FeatureScope::SystemWide,
            health,
        }
    }

    /// `get_feature_set_hash_of_org` returns `Some(hash)` matching
    /// `feature_set_hash(&stored)` after `replace_features` writes a
    /// three-feature set.
    #[tokio::test]
    async fn get_feature_set_hash_after_replace() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());

        let features = vec![
            make_descriptor("browser.automation", "1.0.0", FeatureHealth::Available),
            make_descriptor("vm.kvm", "1.0.0", FeatureHealth::Available),
            make_descriptor("container.docker", "1.0.0", FeatureHealth::Available),
        ];
        store
            .replace_features_for_org("executor-1", ORG, &features)
            .await
            .expect("replace_features");

        let stored = store.list_for_executor_of_org("executor-1", ORG).await.expect("list");
        let expected_hash = feature_set_hash(&stored);

        let got = store
            .get_feature_set_hash_of_org("executor-1", ORG)
            .await
            .expect("get_feature_set_hash");
        assert_eq!(
            got,
            Some(expected_hash),
            "stored hash must equal feature_set_hash(stored)"
        );
    }

    /// `get_feature_set_hash_of_org` returns `None` for an executor that has
    /// no rows (either never seen or cleared).
    #[tokio::test]
    async fn get_feature_set_hash_unknown_executor() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());

        assert_eq!(
            store
                .get_feature_set_hash_of_org("executor-never-seen", ORG)
                .await
                .expect("get_feature_set_hash on unknown executor"),
            None,
            "unknown executor must produce None (not an empty-set zero)"
        );

        // Same property after a clear: write features, clear them,
        // and verify None.
        let features = vec![make_descriptor(
            "browser.automation",
            "1.0.0",
            FeatureHealth::Available,
        )];
        store.replace_features_for_org("executor-2", ORG, &features).await.unwrap();
        assert!(
            store.get_feature_set_hash_of_org("executor-2", ORG).await.unwrap().is_some(),
            "sanity: replacing then reading hash must succeed"
        );
        store.clear_for_executor_of_org("executor-2", ORG).await.unwrap();
        assert_eq!(
            store.get_feature_set_hash_of_org("executor-2", ORG).await.unwrap(),
            None,
            "cleared executor must report None"
        );
    }

    /// `apply_health_diff_of_org` updates only the named features; rows not
    /// in the diff are untouched.
    #[tokio::test]
    async fn apply_health_diff_updates_named_features() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());

        // Three features, all initially Available.
        let features = vec![
            make_descriptor("browser.automation", "1.0.0", FeatureHealth::Available),
            make_descriptor("vm.kvm", "1.0.0", FeatureHealth::Available),
            make_descriptor("container.docker", "1.0.0", FeatureHealth::Available),
        ];
        store.replace_features_for_org("executor-1", ORG, &features).await.unwrap();

        // Diff flips browser.automation to Degraded and vm.kvm to
        // Unavailable; container.docker is left alone.
        let diff = FeatureHealthDiff::new()
            .with_change(
                FeatureName::new("browser.automation").unwrap(),
                FeatureHealth::Degraded {
                    reason: "chromium crashed".to_string(),
                },
            )
            .with_change(
                FeatureName::new("vm.kvm").unwrap(),
                FeatureHealth::Unavailable {
                    reason: "/dev/kvm permission denied".to_string(),
                },
            );

        let rows = store.apply_health_diff_of_org("executor-1", ORG, &diff).await.expect("apply");
        assert_eq!(rows, 2, "exactly two rows must be updated");

        let listed = store.list_for_executor_of_org("executor-1", ORG).await.unwrap();
        let browser = listed
            .iter()
            .find(|f| f.name.as_str() == "browser.automation")
            .expect("browser row present");
        assert!(
            matches!(browser.health, FeatureHealth::Degraded { ref reason } if reason == "chromium crashed"),
            "browser health must be Degraded with the diff's reason"
        );
        let kvm = listed.iter().find(|f| f.name.as_str() == "vm.kvm").expect("kvm row present");
        assert!(
            matches!(kvm.health, FeatureHealth::Unavailable { ref reason } if reason == "/dev/kvm permission denied"),
            "kvm health must be Unavailable with the diff's reason"
        );
        let docker = listed
            .iter()
            .find(|f| f.name.as_str() == "container.docker")
            .expect("docker row present");
        assert_eq!(
            docker.health,
            FeatureHealth::Available,
            "container.docker (not in the diff) must remain Available"
        );
    }

    /// Applying the same diff twice changes 0 rows on the second
    /// apply. The store's UPDATE WHERE clause excludes rows already at
    /// the requested health, so a repeat is a true no-op.
    #[tokio::test]
    async fn apply_health_diff_idempotent() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());

        let features = vec![
            make_descriptor("browser.automation", "1.0.0", FeatureHealth::Available),
            make_descriptor("vm.kvm", "1.0.0", FeatureHealth::Available),
        ];
        store.replace_features_for_org("executor-1", ORG, &features).await.unwrap();

        let diff = FeatureHealthDiff::new().with_change(
            FeatureName::new("browser.automation").unwrap(),
            FeatureHealth::Degraded {
                reason: "x".to_string(),
            },
        );

        let first = store.apply_health_diff_of_org("executor-1", ORG, &diff).await.unwrap();
        assert_eq!(first, 1, "first apply must update one row");

        let second = store.apply_health_diff_of_org("executor-1", ORG, &diff).await.unwrap();
        assert_eq!(
            second, 0,
            "second apply must be a no-op: row already at target health"
        );
    }

    /// A diff that references a feature name not in the executor's
    /// stored set is silently ignored. The method returns Ok with
    /// `rows_updated` reflecting only the pairs that actually matched
    /// a row.
    #[tokio::test]
    async fn apply_health_diff_unknown_feature_logged_but_ok() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());

        let features = vec![make_descriptor(
            "browser.automation",
            "1.0.0",
            FeatureHealth::Available,
        )];
        store.replace_features_for_org("executor-1", ORG, &features).await.unwrap();

        // Diff: one known feature + one feature the executor never
        // advertised. The known one updates; the unknown one is a no-op.
        let diff = FeatureHealthDiff::new()
            .with_change(
                FeatureName::new("browser.automation").unwrap(),
                FeatureHealth::Degraded {
                    reason: "test".to_string(),
                },
            )
            .with_change(
                FeatureName::new("messaging.imessage").unwrap(),
                FeatureHealth::Unavailable {
                    reason: "never registered".to_string(),
                },
            );

        let rows = store.apply_health_diff_of_org("executor-1", ORG, &diff).await.expect("apply");
        assert_eq!(
            rows, 1,
            "only the matching pair counts; the unknown name is silently ignored"
        );

        // browser.automation's health was actually applied.
        let listed = store.list_for_executor_of_org("executor-1", ORG).await.unwrap();
        let browser = listed.iter().find(|f| f.name.as_str() == "browser.automation").unwrap();
        assert!(
            matches!(browser.health, FeatureHealth::Degraded { ref reason } if reason == "test")
        );

        // The unknown feature still isn't in the executor's set.
        assert!(
            !listed.iter().any(|f| f.name.as_str() == "messaging.imessage"),
            "apply_health_diff must NOT insert rows for unknown features"
        );
    }

    /// An empty diff is a no-op (returns 0, no transaction overhead).
    #[tokio::test]
    async fn apply_health_diff_empty() {
        let (db, _dir) = fresh_db().await;
        let store = ExecutorFeaturesStore::new(db.pool());

        let features = vec![make_descriptor(
            "browser.automation",
            "1.0.0",
            FeatureHealth::Available,
        )];
        store.replace_features_for_org("executor-1", ORG, &features).await.unwrap();

        let empty = FeatureHealthDiff::new();
        let rows = store.apply_health_diff_of_org("executor-1", ORG, &empty).await.unwrap();
        assert_eq!(rows, 0, "empty diff updates zero rows");
    }
}
