// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbound agent policies as stored (`specs/Inbound-Agent-Policies.md`
//! § "Data Model" and § "The template's fields"; milestone
//! Inbound-Agent-Policies M0; migration `20261217100000_inbound_agent_policies`).
//!
//! The store keeps rows, not meaning: a policy's template is the JSON its
//! caller validated (`ah_core::inbound_policy`), and its match dimensions are
//! the strings the caller checked. Two rules are the store's own, because they
//! must hold whoever writes:
//!
//! - **Versions.** Every edit bumps `version`, and an edit names the version
//!   it read: [`InboundPolicyStore::update`] is a compare-and-swap, so of two
//!   concurrent edits of one version only one lands.
//! - **Built-ins are never deleted.** [`InboundPolicyStore::delete`] removes
//!   only a row whose `built_in` is 0, in the same statement that checks it.
//!
//! Reads and writes are scoped to one organization. Not yet served on a
//! hosted server (Hosted-Tenant-Isolation.md, class U): the store runs on the
//! pool, outside any tenant transaction.

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// A policy's match dimensions; `None` is a wildcard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboundPolicyMatchRow {
    pub channel_type: Option<String>,
    pub install_id: Option<i64>,
    pub conversation_kind: Option<String>,
    pub binding_state: Option<String>,
    pub grant_tier: Option<String>,
    pub message_kind: Option<String>,
    pub input_mode: Option<String>,
    pub speaker_state: Option<String>,
    pub endpoint_id: Option<String>,
}

/// A policy as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundPolicyRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub matching: InboundPolicyMatchRow,
    pub priority: i64,
    /// The session template, as JSON.
    pub template: String,
    pub version: i64,
    pub built_in: bool,
    pub created_by: String,
    pub updated_at: String,
}

/// What [`InboundPolicyStore::delete`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyDeletion {
    Deleted,
    /// The policy is a built-in, which is never deleted.
    BuiltIn,
    NotFound,
}

const COLUMNS: &str = "id, org_id, name, channel_type, install_id, conversation_kind, binding_state, grant_tier, \
     message_kind, input_mode, speaker_state, endpoint_id, priority, template, version, built_in, created_by, \
     updated_at";

fn policy_from(row: &sqlx::any::AnyRow) -> Result<InboundPolicyRow> {
    let built_in: i64 = row.try_get("built_in")?;
    Ok(InboundPolicyRow {
        id: row.try_get("id")?,
        org_id: row.try_get("org_id")?,
        name: row.try_get("name")?,
        matching: InboundPolicyMatchRow {
            channel_type: row.try_get("channel_type")?,
            install_id: row.try_get("install_id")?,
            conversation_kind: row.try_get("conversation_kind")?,
            binding_state: row.try_get("binding_state")?,
            grant_tier: row.try_get("grant_tier")?,
            message_kind: row.try_get("message_kind")?,
            input_mode: row.try_get("input_mode")?,
            speaker_state: row.try_get("speaker_state")?,
            endpoint_id: row.try_get("endpoint_id")?,
        },
        priority: row.try_get("priority")?,
        template: row.try_get("template")?,
        version: row.try_get("version")?,
        built_in: built_in != 0,
        created_by: row.try_get("created_by")?,
        updated_at: row.try_get("updated_at")?,
    })
}

/// The inbound agent policies of one database.
#[derive(Clone)]
pub struct InboundPolicyStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> InboundPolicyStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    pub fn for_database(database: &'a crate::Database) -> Self {
        Self::new(database.pool())
    }

    /// The organization's policies, by name.
    pub async fn list(&self, org_id: &str) -> Result<Vec<InboundPolicyRow>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            conn.as_mut(),
            &format!("SELECT {COLUMNS} FROM inbound_agent_policies WHERE org_id = ? ORDER BY name"),
        );
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(conn.as_mut()).await?;
        rows.iter().map(policy_from).collect()
    }

    /// A policy of the organization, by id.
    pub async fn get(&self, org_id: &str, id: &str) -> Result<Option<InboundPolicyRow>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            conn.as_mut(),
            &format!("SELECT {COLUMNS} FROM inbound_agent_policies WHERE org_id = ? AND id = ?"),
        );
        let row = sqlx::query(&sql).bind(org_id).bind(id).fetch_optional(conn.as_mut()).await?;
        row.as_ref().map(policy_from).transpose()
    }

    /// Store a new policy at version 1; `updated_at` is the database's time.
    /// A name the organization already uses is refused by the table's unique
    /// key, as an error.
    pub async fn insert(&self, policy: &InboundPolicyRow) -> Result<()> {
        self.insert_with(policy, "").await.map(|_| ())
    }

    /// Store each policy unless the organization already has one of that
    /// name, in one transaction; returns how many were written. Seeding the
    /// built-ins twice, or concurrently, writes them once.
    pub async fn insert_missing(&self, policies: &[InboundPolicyRow]) -> Result<u64> {
        let mut written = 0;
        for policy in policies {
            written += self.insert_with(policy, " ON CONFLICT (org_id, name) DO NOTHING").await?;
        }
        Ok(written)
    }

    async fn insert_with(&self, policy: &InboundPolicyRow, conflict: &str) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO inbound_agent_policies ({COLUMNS}) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?, ?){conflict}"
            ),
        );
        let m = &policy.matching;
        let affected = sqlx::query(&sql)
            .bind(&policy.id)
            .bind(&policy.org_id)
            .bind(&policy.name)
            .bind(&m.channel_type)
            .bind(m.install_id)
            .bind(&m.conversation_kind)
            .bind(&m.binding_state)
            .bind(&m.grant_tier)
            .bind(&m.message_kind)
            .bind(&m.input_mode)
            .bind(&m.speaker_state)
            .bind(&m.endpoint_id)
            .bind(policy.priority)
            .bind(&policy.template)
            .bind(i64::from(policy.built_in))
            .bind(&policy.created_by)
            .bind(&now)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(affected)
    }

    /// Replace a policy's match, priority and template, bumping its version,
    /// only while it is still at `expected_version` (a compare-and-swap).
    /// Returns whether it was written; `false` means it changed since it was
    /// read, or does not exist. The name and `built_in` never change.
    pub async fn update(
        &self,
        org_id: &str,
        id: &str,
        expected_version: i64,
        matching: &InboundPolicyMatchRow,
        priority: i64,
        template: &str,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE inbound_agent_policies SET channel_type = ?, install_id = ?, conversation_kind = ?, \
             binding_state = ?, grant_tier = ?, message_kind = ?, input_mode = ?, speaker_state = ?, \
             endpoint_id = ?, priority = ?, template = ?, version = version + 1, updated_at = ? \
             WHERE org_id = ? AND id = ? AND version = ?",
        );
        let affected = sqlx::query(&sql)
            .bind(&matching.channel_type)
            .bind(matching.install_id)
            .bind(&matching.conversation_kind)
            .bind(&matching.binding_state)
            .bind(&matching.grant_tier)
            .bind(&matching.message_kind)
            .bind(&matching.input_mode)
            .bind(&matching.speaker_state)
            .bind(&matching.endpoint_id)
            .bind(priority)
            .bind(template)
            .bind(&now)
            .bind(org_id)
            .bind(id)
            .bind(expected_version)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(affected == 1)
    }

    /// Delete a policy that is not a built-in.
    pub async fn delete(&self, org_id: &str, id: &str) -> Result<PolicyDeletion> {
        let mut tx = self.pool.begin().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "DELETE FROM inbound_agent_policies WHERE org_id = ? AND id = ? AND built_in = 0",
        );
        let affected = sqlx::query(&sql)
            .bind(org_id)
            .bind(id)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        let outcome = if affected == 1 {
            PolicyDeletion::Deleted
        } else {
            let sql = portable_conn(
                tx.as_mut(),
                "SELECT built_in FROM inbound_agent_policies WHERE org_id = ? AND id = ?",
            );
            match sqlx::query(&sql).bind(org_id).bind(id).fetch_optional(tx.as_mut()).await? {
                Some(_) => PolicyDeletion::BuiltIn,
                None => PolicyDeletion::NotFound,
            }
        };
        tx.commit().await?;
        Ok(outcome)
    }
}
