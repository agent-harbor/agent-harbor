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
//! Encoding contract (must stay in sync with the
//! `20260608000001_add_executor_features.up.sql` migration):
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
//! [Executor Enrollment §6.8 "Feature-set storage"]: ../../../../specs/Public/Executor-Enrollment.md

use std::collections::BTreeMap;

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use sqlx::{AnyPool, Row};

use crate::{Error, Result};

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
    pub async fn replace_features(
        &self,
        executor_id: &str,
        features: &[FeatureDescriptor],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;

        sqlx::query("DELETE FROM executor_features WHERE executor_id = ?")
            .bind(executor_id)
            .execute(&mut *tx)
            .await?;

        let updated_at = chrono::Utc::now().to_rfc3339();
        for feature in features {
            let attributes_bytes = serde_json::to_vec(&feature.attributes)?;
            let scope_str = encode_scope(&feature.scope);
            let (health_tag, health_detail) = encode_health(&feature.health);

            sqlx::query(
                r#"
                INSERT INTO executor_features (
                    executor_id, feature_name, feature_version,
                    attributes, scope, health, health_detail, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(executor_id)
            .bind(feature.name.as_str())
            .bind(&feature.version)
            .bind(&attributes_bytes)
            .bind(&scope_str)
            .bind(health_tag)
            .bind(health_detail.as_deref())
            .bind(&updated_at)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(())
    }

    /// List all advertised features for one executor.
    ///
    /// Returns the rows in `feature_name` ascending order so test
    /// assertions and admin tooling get a deterministic shape. Empty if
    /// the executor has nothing advertised (including: disconnected
    /// executors that have been cleared via [`Self::clear_for_executor`]).
    pub async fn list_for_executor(&self, executor_id: &str) -> Result<Vec<FeatureDescriptor>> {
        let rows = sqlx::query(
            r#"
            SELECT feature_name, feature_version, attributes,
                   scope, health, health_detail
            FROM executor_features
            WHERE executor_id = ?
            ORDER BY feature_name ASC
            "#,
        )
        .bind(executor_id)
        .fetch_all(self.pool)
        .await?;

        rows.iter().map(Self::map_row).collect()
    }

    /// Find executors advertising a specific feature.
    ///
    /// Returns the `executor_id`s in lexicographic order. When
    /// `healthy_only` is `true`, only rows whose `health` column is
    /// `"available"` are returned — this is the scheduler's hot path
    /// (M8.f). When `false`, degraded and unavailable advertisements are
    /// included; this is what the admin REST surface uses to surface
    /// "this executor advertises X but it's currently down".
    pub async fn find_executors_by_feature(
        &self,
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

        let rows = sqlx::query(sql).bind(feature_name.as_str()).fetch_all(self.pool).await?;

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
    pub async fn clear_for_executor(&self, executor_id: &str) -> Result<()> {
        sqlx::query("DELETE FROM executor_features WHERE executor_id = ?")
            .bind(executor_id)
            .execute(self.pool)
            .await?;
        Ok(())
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
}
