// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Fleet Balance remedies of an organization (`specs/Fleet-Balance/Remedies.md`;
//! milestone FBAL-M4; migration `20261210000100_fleet_remedies`): the remedy
//! records, the snoozes dismissals start and the standing "Don't suggest this
//! again" rules (Remedies.md § Delivery).
//!
//! The store keeps a record as an opaque JSON document beside the columns it
//! filters and orders by ([`RemedyRow`]). It does not parse the document:
//! the record's type is the REST contract's
//! (`ah_rest_api_contract::fleet_remedies::Remedy`) and its lifecycle the
//! balance model's (`ah_fleet_balance::remedies::lifecycle`), and this
//! crate's normal dependencies (and the `platform` workspace's lockfile,
//! which resolves this crate by path) do not include either. The caller
//! converts, and changes a record through [`FleetRemedies::modify`], which
//! hands it the stored row and writes back what it returns, optimistically
//! on `updated_at`.
//!
//! Every function runs on a caller-owned connection, normally the caller's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]), so on
//! PostgreSQL the forced tenant floor on `org_id` applies to every statement
//! (`REQUEST_SIGNED_TENANT_TABLES` in `ah-migrate`), and a read-modify-write
//! through [`FleetRemedies::modify`] is one transaction.

use sqlx::Row;

use crate::dialect::portable_conn;

/// One stored remedy: the record's JSON and the columns copied from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemedyRow {
    /// `rem_<ulid>`.
    pub id: String,
    /// The record's `kind` (`compute`).
    pub kind: String,
    /// Its catalogue action (`compute.rent_managed`).
    pub action: String,
    /// The capacity pool it serves.
    pub pool: String,
    /// Its lifecycle status (`offered`).
    pub status: String,
    /// Its position in the last ranking, 0 first; `None` when not ranked.
    pub offer_rank: Option<i64>,
    /// The whole record, as JSON.
    pub document: String,
    /// When it was created (RFC 3339).
    pub created_at: String,
    /// When it last changed (RFC 3339); with the document, the
    /// optimistic-concurrency token of [`FleetRemedies::replace`].
    pub updated_at: String,
}

/// Which remedies [`FleetRemedies::list`] returns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemedyListFilter {
    /// Only this status, when set.
    pub status: Option<String>,
    /// Only this kind, when set.
    pub kind: Option<String>,
}

/// What [`FleetRemedies::insert`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemedyInserted {
    /// The record is stored.
    Stored,
    /// The organization already has a record of this id; nothing changed.
    IdTaken,
}

/// What [`FleetRemedies::replace`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemedyReplaced {
    /// The row is replaced.
    Stored,
    /// The row changed since it was read (`updated_at` differs), or is gone;
    /// nothing changed.
    Stale,
}

/// What [`FleetRemedies::modify`] did.
// The stored row is returned once per lifecycle step and never kept in a
// collection, so boxing it would cost an allocation for nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemedyModified<E> {
    /// The change is stored; the new row.
    Stored(RemedyRow),
    /// The organization has no record of this id.
    NotFound,
    /// The row changed between the read and the write; nothing changed.
    Stale,
    /// The caller's change refused; nothing changed.
    Refused(E),
}

/// The snooze a dismissal started (Remedies.md § Delivery).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemedySnooze {
    /// The pool it covers.
    pub pool: String,
    /// The action it covers.
    pub action: String,
    /// Until when (RFC 3339).
    pub snoozed_until: String,
    /// The remedy whose dismissal started it.
    pub remedy_id: String,
    /// The person or policy that dismissed it.
    pub dismissed_by: String,
}

/// A standing "Don't suggest this again" rule (Remedies.md § Delivery).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemedyRule {
    /// The pool it covers.
    pub pool: String,
    /// The action it covers.
    pub action: String,
    /// Who recorded it.
    pub created_by: String,
    /// When (RFC 3339).
    pub created_at: String,
}

/// The remedies of an organization.
pub struct FleetRemedies;

const COLUMNS: &str =
    "id, kind, action, pool, status, offer_rank, document, created_at, updated_at";

impl FleetRemedies {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<RemedyRow> {
        Ok(RemedyRow {
            id: row.try_get("id")?,
            kind: row.try_get("kind")?,
            action: row.try_get("action")?,
            pool: row.try_get("pool")?,
            status: row.try_get("status")?,
            offer_rank: row.try_get("offer_rank")?,
            document: row.try_get("document")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    /// Refuses a row whose key or filter columns are empty, which the
    /// schema's checks would refuse less legibly.
    fn check(row: &RemedyRow) -> crate::Result<()> {
        let empty = [
            ("id", &row.id),
            ("kind", &row.kind),
            ("action", &row.action),
            ("pool", &row.pool),
            ("status", &row.status),
            ("document", &row.document),
            ("updated_at", &row.updated_at),
        ]
        .into_iter()
        .find(|(_, value)| value.is_empty());
        match empty {
            Some((column, _)) => Err(crate::Error::generic(format!(
                "a remedy row needs a non-empty {column}"
            ))),
            None => Ok(()),
        }
    }

    /// Stores a new record of `org_id`. An id the organization already has
    /// is left as it is: records are never overwritten by an insert.
    pub async fn insert(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        row: &RemedyRow,
    ) -> crate::Result<RemedyInserted> {
        Self::check(row)?;
        let sql = portable_conn(
            conn,
            &format!(
                "INSERT INTO fleet_remedies (org_id, {COLUMNS}) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, id) DO NOTHING"
            ),
        );
        let done = sqlx::query(&sql)
            .bind(org_id)
            .bind(&row.id)
            .bind(&row.kind)
            .bind(&row.action)
            .bind(&row.pool)
            .bind(&row.status)
            .bind(row.offer_rank)
            .bind(&row.document)
            .bind(&row.created_at)
            .bind(&row.updated_at)
            .execute(&mut *conn)
            .await?;
        Ok(if done.rows_affected() == 1 {
            RemedyInserted::Stored
        } else {
            RemedyInserted::IdTaken
        })
    }

    /// The record `id` of `org_id`.
    pub async fn find(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        id: &str,
    ) -> crate::Result<Option<RemedyRow>> {
        let sql = portable_conn(
            conn,
            &format!("SELECT {COLUMNS} FROM fleet_remedies WHERE org_id = ? AND id = ?"),
        );
        let row = sqlx::query(&sql).bind(org_id).bind(id).fetch_optional(&mut *conn).await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The records of `org_id` that `filter` selects, in rank order: ranked
    /// ones by `offer_rank`, then the unranked, each oldest first, then by
    /// id.
    pub async fn list(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        filter: &RemedyListFilter,
    ) -> crate::Result<Vec<RemedyRow>> {
        let mut sql = format!("SELECT {COLUMNS} FROM fleet_remedies WHERE org_id = ?");
        if filter.status.is_some() {
            sql.push_str(" AND status = ?");
        }
        if filter.kind.is_some() {
            sql.push_str(" AND kind = ?");
        }
        sql.push_str(
            " ORDER BY CASE WHEN offer_rank IS NULL THEN 1 ELSE 0 END, offer_rank, \
             created_at, id",
        );
        let sql = portable_conn(conn, &sql);
        let mut query = sqlx::query(&sql).bind(org_id);
        if let Some(status) = &filter.status {
            query = query.bind(status);
        }
        if let Some(kind) = &filter.kind {
            query = query.bind(kind);
        }
        let rows = query.fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }

    /// Replaces the stored row `row.id` of `org_id` with `row` if it is
    /// still `previous`: a compare-and-swap on `updated_at` and the document,
    /// so of two concurrent steps on one record only the first is stored,
    /// even when both carry the same clock reading. `created_at` never
    /// changes.
    pub async fn replace(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        previous: &RemedyRow,
        row: &RemedyRow,
    ) -> crate::Result<RemedyReplaced> {
        Self::check(row)?;
        if previous.id != row.id {
            return Err(crate::Error::generic(format!(
                "remedy {} cannot replace remedy {}",
                row.id, previous.id
            )));
        }
        let sql = portable_conn(
            conn,
            "UPDATE fleet_remedies SET kind = ?, action = ?, pool = ?, status = ?, \
             offer_rank = ?, document = ?, updated_at = ? \
             WHERE org_id = ? AND id = ? AND updated_at = ? AND document = ?",
        );
        let done = sqlx::query(&sql)
            .bind(&row.kind)
            .bind(&row.action)
            .bind(&row.pool)
            .bind(&row.status)
            .bind(row.offer_rank)
            .bind(&row.document)
            .bind(&row.updated_at)
            .bind(org_id)
            .bind(&row.id)
            .bind(&previous.updated_at)
            .bind(&previous.document)
            .execute(&mut *conn)
            .await?;
        Ok(if done.rows_affected() == 1 {
            RemedyReplaced::Stored
        } else {
            RemedyReplaced::Stale
        })
    }

    /// Reads the record `id` of `org_id`, lets `change` compute its new row,
    /// and stores it if the record did not change in between
    /// ([`Self::replace`]). `change` must keep the id; a change that refuses
    /// stores nothing. Run it in one transaction so the read and the write
    /// see one state.
    pub async fn modify<E, F>(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        id: &str,
        change: F,
    ) -> crate::Result<RemedyModified<E>>
    where
        F: FnOnce(RemedyRow) -> Result<RemedyRow, E>,
    {
        let Some(current) = Self::find(conn, org_id, id).await? else {
            return Ok(RemedyModified::NotFound);
        };
        let previous = current.clone();
        let mut next = match change(current) {
            Ok(next) => next,
            Err(refusal) => return Ok(RemedyModified::Refused(refusal)),
        };
        if next.id != id {
            return Err(crate::Error::generic(format!(
                "a change of remedy {id} must keep its id, not make it {}",
                next.id
            )));
        }
        next.created_at = previous.created_at.clone();
        Ok(match Self::replace(conn, org_id, &previous, &next).await? {
            RemedyReplaced::Stored => RemedyModified::Stored(next),
            RemedyReplaced::Stale => RemedyModified::Stale,
        })
    }

    /// Snoozes `snooze.action` for `snooze.pool` after a dismissal; a later
    /// snooze replaces an earlier one.
    pub async fn snooze(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        snooze: &RemedySnooze,
    ) -> crate::Result<()> {
        if snooze.dismissed_by.is_empty() {
            return Err(crate::Error::generic(
                "a remedy snooze needs the person or policy that dismissed it",
            ));
        }
        let sql = portable_conn(
            conn,
            "INSERT INTO fleet_remedy_snoozes \
             (org_id, pool, action, snoozed_until, remedy_id, dismissed_by) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, pool, action) DO UPDATE \
             SET snoozed_until = excluded.snoozed_until, remedy_id = excluded.remedy_id, \
                 dismissed_by = excluded.dismissed_by",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(&snooze.pool)
            .bind(&snooze.action)
            .bind(&snooze.snoozed_until)
            .bind(&snooze.remedy_id)
            .bind(&snooze.dismissed_by)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// The snooze of `action` for `pool`, whether or not it is over; `None`
    /// when it was never snoozed.
    pub async fn snooze_of(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        pool: &str,
        action: &str,
    ) -> crate::Result<Option<RemedySnooze>> {
        let sql = portable_conn(
            conn,
            "SELECT pool, action, snoozed_until, remedy_id, dismissed_by \
             FROM fleet_remedy_snoozes WHERE org_id = ? AND pool = ? AND action = ?",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(pool)
            .bind(action)
            .fetch_optional(&mut *conn)
            .await?;
        row.map(|row| {
            Ok(RemedySnooze {
                pool: row.try_get("pool")?,
                action: row.try_get("action")?,
                snoozed_until: row.try_get("snoozed_until")?,
                remedy_id: row.try_get("remedy_id")?,
                dismissed_by: row.try_get("dismissed_by")?,
            })
        })
        .transpose()
    }

    /// Until when `action` is snoozed for `pool` (RFC 3339), whether or not
    /// that time has passed; `None` when it was never snoozed.
    pub async fn snoozed_until(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        pool: &str,
        action: &str,
    ) -> crate::Result<Option<String>> {
        let sql = portable_conn(
            conn,
            "SELECT snoozed_until FROM fleet_remedy_snoozes \
             WHERE org_id = ? AND pool = ? AND action = ?",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(pool)
            .bind(action)
            .fetch_optional(&mut *conn)
            .await?;
        row.map(|row| row.try_get("snoozed_until").map_err(Into::into)).transpose()
    }

    /// Records the standing rule for (`pool`, `action`); `false` when the
    /// organization already has it.
    pub async fn add_rule(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        pool: &str,
        action: &str,
        created_by: &str,
        created_at: &str,
    ) -> crate::Result<bool> {
        if created_by.is_empty() {
            return Err(crate::Error::generic(
                "a remedy rule needs the person or policy that recorded it",
            ));
        }
        let sql = portable_conn(
            conn,
            "INSERT INTO fleet_remedy_rules (org_id, pool, action, created_by, created_at) \
             VALUES (?, ?, ?, ?, ?) ON CONFLICT (org_id, pool, action) DO NOTHING",
        );
        let done = sqlx::query(&sql)
            .bind(org_id)
            .bind(pool)
            .bind(action)
            .bind(created_by)
            .bind(created_at)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Whether a standing rule covers (`pool`, `action`).
    pub async fn has_rule(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        pool: &str,
        action: &str,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "SELECT 1 AS present FROM fleet_remedy_rules \
             WHERE org_id = ? AND pool = ? AND action = ?",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(pool)
            .bind(action)
            .fetch_optional(&mut *conn)
            .await?;
        Ok(row.is_some())
    }

    /// The standing rules of `org_id`, by pool and action.
    pub async fn list_rules(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
    ) -> crate::Result<Vec<RemedyRule>> {
        let sql = portable_conn(
            conn,
            "SELECT pool, action, created_by, created_at FROM fleet_remedy_rules \
             WHERE org_id = ? ORDER BY pool, action",
        );
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| {
                Ok(RemedyRule {
                    pool: row.try_get("pool")?,
                    action: row.try_get("action")?,
                    created_by: row.try_get("created_by")?,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect()
    }

    /// Removes the standing rule for (`pool`, `action`); `false` when there
    /// was none.
    pub async fn remove_rule(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        pool: &str,
        action: &str,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "DELETE FROM fleet_remedy_rules WHERE org_id = ? AND pool = ? AND action = ?",
        );
        let done = sqlx::query(&sql)
            .bind(org_id)
            .bind(pool)
            .bind(action)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }
}
