// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **session connector record**: the trust class, the third-party grant
//! marker and the frozen connector binding list a session's launcher
//! registers with the REST server that runs the session's approved calls
//! (platform `specs/Third-Party-Web-Integration.md` § "Department SaaS
//! connector hosts through the out-of-uid broker", rules 5 and 9, decisions 21
//! and 22; `specs/Department-SaaS-Connectors.md` § "The out-of-uid broker for
//! connector hosts (M8)", items 3 and 6; migration
//! `20261205001000_session_connector_records`).
//!
//! This store owns the one guarantee the database can give: **the record is
//! immutable**. [`SessionConnectorRecordStore::insert`] writes a session's
//! record once; a second insert for the same session, whatever it carries,
//! changes nothing and answers [`RecordInsert::AlreadyRegistered`]. The store
//! has no update and no delete. The primary key decides a race between two
//! concurrent inserts, so exactly one of them is written.
//!
//! The store keeps the binding list as the JSON the REST server gives it and
//! does not interpret it: what a binding spec is belongs to
//! `ah_credentials::connector_binding`, which this crate does not depend on.
//!
//! Every read is scoped to one organization's rows (`org_id = ?`). Approved
//! calls are a single-operator feature, so no hosted serving path reads or
//! writes the table (`Hosted-Tenant-Isolation.md`, class U): the store runs on
//! the pool, outside any tenant transaction, like the connector proposal
//! store.

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// One session's record as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConnectorRecordRow {
    /// The session it belongs to.
    pub session_id: String,
    /// The organization the session runs in.
    pub org_id: String,
    /// The session's trust class id (`trusted-local` or
    /// `third-party-no-store`, `ah_config_types::session_trust`); the
    /// database refuses any other value.
    pub trust_class: String,
    /// Whether the launch carried the third-party grant marker.
    pub third_party_grant: bool,
    /// The frozen binding list, as JSON.
    pub bindings: String,
}

/// What [`SessionConnectorRecordStore::insert`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordInsert {
    /// The record was written.
    Inserted,
    /// The session already has a record; nothing was changed.
    AlreadyRegistered,
}

/// Writes each session's record once and reads it back.
#[derive(Clone)]
pub struct SessionConnectorRecordStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> SessionConnectorRecordStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// A store over `database`'s pool.
    pub fn for_database(database: &'a crate::Database) -> Self {
        Self::new(database.pool())
    }

    /// Record `row` for its session, unless the session already has a record.
    ///
    /// The insert is `ON CONFLICT (session_id) DO NOTHING`, so a second
    /// registration (from any organization, with any content) never replaces
    /// the first and is reported as [`RecordInsert::AlreadyRegistered`].
    pub async fn insert(&self, row: &SessionConnectorRecordRow) -> Result<RecordInsert> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "INSERT INTO session_connector_records \
                (session_id, org_id, trust_class, third_party_grant, bindings, registered_at) \
             VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (session_id) DO NOTHING",
        );
        let affected = sqlx::query(&sql)
            .bind(&row.session_id)
            .bind(&row.org_id)
            .bind(&row.trust_class)
            .bind(i64::from(row.third_party_grant))
            .bind(&row.bindings)
            .bind(&now)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(if affected == 1 {
            RecordInsert::Inserted
        } else {
            RecordInsert::AlreadyRegistered
        })
    }

    /// The record of `session_id` in `org_id`, or `None` when the session has
    /// none there.
    pub async fn load(
        &self,
        org_id: &str,
        session_id: &str,
    ) -> Result<Option<SessionConnectorRecordRow>> {
        let mut tx = self.pool.begin().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT session_id, org_id, trust_class, third_party_grant, bindings \
             FROM session_connector_records WHERE org_id = ? AND session_id = ?",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(tx.as_mut())
            .await?;
        let record = match row {
            None => None,
            Some(row) => {
                let grant: i64 = row.try_get("third_party_grant")?;
                Some(SessionConnectorRecordRow {
                    session_id: row.try_get("session_id")?,
                    org_id: row.try_get("org_id")?,
                    trust_class: row.try_get("trust_class")?,
                    third_party_grant: grant != 0,
                    bindings: row.try_get("bindings")?,
                })
            }
        };
        tx.commit().await?;
        Ok(record)
    }
}
