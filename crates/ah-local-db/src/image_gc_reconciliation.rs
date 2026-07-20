// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable startup image-GC reconciliation status.
//!
//! Daemon startup runs provider-native image artifact reconciliation before
//! publishing REST. This store persists the latest append-only run outcomes so
//! REST can report what happened after process restarts without invoking any
//! destructive cleanup path itself.

use chrono::{DateTime, Utc};
use sqlx::{AnyPool, Row};

use crate::dialect::portable;
use crate::{Error, Result, TenantContext};

/// Stable source tag for an image-GC reconciliation run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageGcReconciliationSource {
    /// The daemon startup pass that runs before publishing REST.
    DaemonStartup,
}

impl ImageGcReconciliationSource {
    /// Return the database tag for this source.
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::DaemonStartup => "daemon-startup",
        }
    }

    fn from_db_str(value: &str) -> Result<Self> {
        match value {
            "daemon-startup" => Ok(Self::DaemonStartup),
            other => Err(Error::generic(format!(
                "unknown image GC reconciliation source '{other}'"
            ))),
        }
    }
}

/// Stable status tag for an image-GC reconciliation run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageGcReconciliationStatus {
    /// Reconciliation completed successfully.
    Succeeded,
    /// Reconciliation was invoked but returned an error.
    Failed,
    /// Reconciliation could not be attempted, for example because backend
    /// construction failed.
    Unavailable,
}

impl ImageGcReconciliationStatus {
    /// Return the database tag for this status.
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Unavailable => "unavailable",
        }
    }

    fn from_db_str(value: &str) -> Result<Self> {
        match value {
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "unavailable" => Ok(Self::Unavailable),
            other => Err(Error::generic(format!(
                "unknown image GC reconciliation status '{other}'"
            ))),
        }
    }
}

/// Provider-neutral reconciliation counters persisted for REST status.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageGcReconciliationCounters {
    pub adopted_in_flight_builds: u64,
    pub deleted_orphaned_cloud_images: u64,
    pub stale_locks_removed: u64,
    pub partial_finalizations_removed: u64,
    pub stale_create_intents_removed: u64,
    pub reclaimed_cloud_storage_cost_micros: Option<u64>,
}

/// One append-only image-GC reconciliation run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageGcReconciliationRun {
    pub tenant_id: String,
    pub run_id: String,
    pub source: ImageGcReconciliationSource,
    pub status: ImageGcReconciliationStatus,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub dry_run: bool,
    pub counters: ImageGcReconciliationCounters,
    pub error_message: Option<String>,
}

struct RecordImageGcReconciliationRun {
    source: ImageGcReconciliationSource,
    status: ImageGcReconciliationStatus,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
    dry_run: bool,
    counters: ImageGcReconciliationCounters,
    error_message: Option<String>,
}

/// Store for tenant-scoped image-GC reconciliation outcomes.
#[derive(Clone)]
pub struct ImageGcReconciliationStore {
    pool: AnyPool,
    tenant: TenantContext,
}

impl ImageGcReconciliationStore {
    pub fn new(pool: &AnyPool, tenant: &TenantContext) -> Self {
        Self {
            pool: pool.clone(),
            tenant: tenant.clone(),
        }
    }

    /// Persist a successful run and return its generated run id.
    pub async fn record_success(
        &self,
        source: ImageGcReconciliationSource,
        started_at: DateTime<Utc>,
        finished_at: DateTime<Utc>,
        dry_run: bool,
        counters: ImageGcReconciliationCounters,
    ) -> Result<String> {
        self.record(RecordImageGcReconciliationRun {
            source,
            status: ImageGcReconciliationStatus::Succeeded,
            started_at,
            finished_at,
            dry_run,
            counters,
            error_message: None,
        })
        .await
    }

    /// Persist an attempted run that failed.
    pub async fn record_failure(
        &self,
        source: ImageGcReconciliationSource,
        started_at: DateTime<Utc>,
        finished_at: DateTime<Utc>,
        dry_run: bool,
        counters: ImageGcReconciliationCounters,
        error_message: impl Into<String>,
    ) -> Result<String> {
        self.record(RecordImageGcReconciliationRun {
            source,
            status: ImageGcReconciliationStatus::Failed,
            started_at,
            finished_at,
            dry_run,
            counters,
            error_message: Some(error_message.into()),
        })
        .await
    }

    /// Persist a run that could not be attempted.
    pub async fn record_unavailable(
        &self,
        source: ImageGcReconciliationSource,
        started_at: DateTime<Utc>,
        finished_at: DateTime<Utc>,
        dry_run: bool,
        error_message: impl Into<String>,
    ) -> Result<String> {
        self.record(RecordImageGcReconciliationRun {
            source,
            status: ImageGcReconciliationStatus::Unavailable,
            started_at,
            finished_at,
            dry_run,
            counters: ImageGcReconciliationCounters::default(),
            error_message: Some(error_message.into()),
        })
        .await
    }

    /// Return the latest run for this tenant by `finished_at`, if any.
    pub async fn latest(&self) -> Result<Option<ImageGcReconciliationRun>> {
        let sql = portable(
            &self.pool,
            r#"
            SELECT tenant_id, run_id, source, status, started_at, finished_at,
                   dry_run, adopted_in_flight_builds, deleted_orphaned_cloud_images,
                   stale_locks_removed, partial_finalizations_removed,
                   stale_create_intents_removed, reclaimed_cloud_storage_cost_micros,
                   error_message
            FROM image_gc_reconciliation_runs
            WHERE tenant_id = ?
            ORDER BY finished_at DESC, run_id DESC
            LIMIT 1
            "#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(self.tenant.tenant_id().as_str())
            .fetch_optional(&self.pool)
            .await?;

        row.as_ref().map(map_run_row).transpose()
    }

    async fn record(&self, run: RecordImageGcReconciliationRun) -> Result<String> {
        let run_id = uuid::Uuid::new_v4().to_string();
        let sql = portable(
            &self.pool,
            r#"
            INSERT INTO image_gc_reconciliation_runs (
                tenant_id, run_id, source, status, started_at, finished_at, dry_run,
                adopted_in_flight_builds, deleted_orphaned_cloud_images,
                stale_locks_removed, partial_finalizations_removed,
                stale_create_intents_removed, reclaimed_cloud_storage_cost_micros,
                error_message
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(self.tenant.tenant_id().as_str())
            .bind(&run_id)
            .bind(run.source.as_db_str())
            .bind(run.status.as_db_str())
            .bind(run.started_at.to_rfc3339())
            .bind(run.finished_at.to_rfc3339())
            .bind(if run.dry_run { 1_i64 } else { 0_i64 })
            .bind(u64_to_i64(
                run.counters.adopted_in_flight_builds,
                "adopted_in_flight_builds",
            )?)
            .bind(u64_to_i64(
                run.counters.deleted_orphaned_cloud_images,
                "deleted_orphaned_cloud_images",
            )?)
            .bind(u64_to_i64(
                run.counters.stale_locks_removed,
                "stale_locks_removed",
            )?)
            .bind(u64_to_i64(
                run.counters.partial_finalizations_removed,
                "partial_finalizations_removed",
            )?)
            .bind(u64_to_i64(
                run.counters.stale_create_intents_removed,
                "stale_create_intents_removed",
            )?)
            .bind(
                run.counters
                    .reclaimed_cloud_storage_cost_micros
                    .map(|value| u64_to_i64(value, "reclaimed_cloud_storage_cost_micros"))
                    .transpose()?,
            )
            .bind(run.error_message.as_deref())
            .execute(&self.pool)
            .await?;
        Ok(run_id)
    }
}

fn map_run_row(row: &sqlx::any::AnyRow) -> Result<ImageGcReconciliationRun> {
    let source: String = row.try_get("source")?;
    let status: String = row.try_get("status")?;
    let started_at: String = row.try_get("started_at")?;
    let finished_at: String = row.try_get("finished_at")?;
    let dry_run: i64 = row.try_get("dry_run")?;

    Ok(ImageGcReconciliationRun {
        tenant_id: row.try_get("tenant_id")?,
        run_id: row.try_get("run_id")?,
        source: ImageGcReconciliationSource::from_db_str(&source)?,
        status: ImageGcReconciliationStatus::from_db_str(&status)?,
        started_at: parse_rfc3339(&started_at)?,
        finished_at: parse_rfc3339(&finished_at)?,
        dry_run: dry_run != 0,
        counters: ImageGcReconciliationCounters {
            adopted_in_flight_builds: read_u64(row, "adopted_in_flight_builds")?,
            deleted_orphaned_cloud_images: read_u64(row, "deleted_orphaned_cloud_images")?,
            stale_locks_removed: read_u64(row, "stale_locks_removed")?,
            partial_finalizations_removed: read_u64(row, "partial_finalizations_removed")?,
            stale_create_intents_removed: read_u64(row, "stale_create_intents_removed")?,
            reclaimed_cloud_storage_cost_micros: read_optional_u64(
                row,
                "reclaimed_cloud_storage_cost_micros",
            )?,
        },
        error_message: row.try_get("error_message")?,
    })
}

fn parse_rfc3339(value: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|err| Error::generic(format!("invalid image GC timestamp '{value}': {err}")))
}

fn u64_to_i64(value: u64, field: &str) -> Result<i64> {
    i64::try_from(value).map_err(|_| Error::generic(format!("{field} exceeds i64 range")))
}

fn read_u64(row: &sqlx::any::AnyRow, field: &str) -> Result<u64> {
    let value: i64 = row.try_get(field)?;
    u64::try_from(value).map_err(|_| Error::generic(format!("{field} is negative")))
}

fn read_optional_u64(row: &sqlx::any::AnyRow, field: &str) -> Result<Option<u64>> {
    let value: Option<i64> = row.try_get(field)?;
    value
        .map(|value| {
            u64::try_from(value).map_err(|_| Error::generic(format!("{field} is negative")))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, TenantId};

    #[tokio::test]
    async fn image_gc_reconciliation_store_records_latest_per_tenant() {
        let db = Database::open_in_memory().await.expect("open test db");
        let tenant = TenantContext::default();
        let other_tenant = TenantContext::new(
            TenantId::new("11111111-1111-4111-8111-111111111111").expect("tenant id"),
        );
        sqlx::query(
            "INSERT INTO tenants (id, name, slug, status, created_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(other_tenant.tenant_id().as_str())
        .bind("other")
        .bind("other")
        .bind("active")
        .bind("2026-07-05T00:00:00Z")
        .execute(db.pool())
        .await
        .expect("insert other tenant");

        let store = ImageGcReconciliationStore::new(db.pool(), &tenant);
        let other_store = ImageGcReconciliationStore::new(db.pool(), &other_tenant);
        let first_started = parse_rfc3339("2026-07-05T10:00:00Z").expect("parse start");
        let first_finished = parse_rfc3339("2026-07-05T10:00:02Z").expect("parse finish");
        store
            .record_success(
                ImageGcReconciliationSource::DaemonStartup,
                first_started,
                first_finished,
                false,
                ImageGcReconciliationCounters {
                    adopted_in_flight_builds: 1,
                    deleted_orphaned_cloud_images: 2,
                    stale_locks_removed: 3,
                    partial_finalizations_removed: 4,
                    stale_create_intents_removed: 5,
                    reclaimed_cloud_storage_cost_micros: Some(6),
                },
            )
            .await
            .expect("record success");

        other_store
            .record_failure(
                ImageGcReconciliationSource::DaemonStartup,
                parse_rfc3339("2026-07-05T10:01:00Z").expect("parse other start"),
                parse_rfc3339("2026-07-05T10:01:02Z").expect("parse other finish"),
                false,
                ImageGcReconciliationCounters::default(),
                "other failed",
            )
            .await
            .expect("record other failure");

        store
            .record_unavailable(
                ImageGcReconciliationSource::DaemonStartup,
                parse_rfc3339("2026-07-05T10:02:00Z").expect("parse unavailable start"),
                parse_rfc3339("2026-07-05T10:02:02Z").expect("parse unavailable finish"),
                false,
                "backend unavailable",
            )
            .await
            .expect("record unavailable");

        let latest = store.latest().await.expect("latest").expect("tenant latest");
        assert_eq!(latest.tenant_id, tenant.tenant_id().as_str());
        assert_eq!(latest.status, ImageGcReconciliationStatus::Unavailable);
        assert_eq!(latest.error_message.as_deref(), Some("backend unavailable"));
        assert_eq!(
            latest.started_at,
            parse_rfc3339("2026-07-05T10:02:00Z").expect("parse expected")
        );

        let other_latest =
            other_store.latest().await.expect("other latest").expect("other tenant latest");
        assert_eq!(other_latest.status, ImageGcReconciliationStatus::Failed);
        assert_eq!(other_latest.error_message.as_deref(), Some("other failed"));
    }

    #[tokio::test]
    async fn image_gc_reconciliation_store_rejects_unknown_persisted_source() {
        let db = Database::open_in_memory().await.expect("open test db");
        let tenant = TenantContext::default();
        sqlx::query(
            r#"
            INSERT INTO image_gc_reconciliation_runs (
                tenant_id, run_id, source, status, started_at, finished_at, dry_run,
                adopted_in_flight_builds, deleted_orphaned_cloud_images,
                stale_locks_removed, partial_finalizations_removed,
                stale_create_intents_removed, reclaimed_cloud_storage_cost_micros,
                error_message
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(tenant.tenant_id().as_str())
        .bind("unknown-source-run")
        .bind("manual-cli")
        .bind("succeeded")
        .bind("2026-07-05T10:00:00Z")
        .bind("2026-07-05T10:00:02Z")
        .bind(0_i64)
        .bind(0_i64)
        .bind(0_i64)
        .bind(0_i64)
        .bind(0_i64)
        .bind(0_i64)
        .bind(Option::<i64>::None)
        .bind(Option::<String>::None)
        .execute(db.pool())
        .await
        .expect("insert malformed persisted source");

        let err = ImageGcReconciliationStore::new(db.pool(), &tenant)
            .latest()
            .await
            .expect_err("unknown source should not be silently remapped");
        assert!(
            err.to_string().contains("unknown image GC reconciliation source 'manual-cli'"),
            "unexpected error: {err}"
        );
    }
}
