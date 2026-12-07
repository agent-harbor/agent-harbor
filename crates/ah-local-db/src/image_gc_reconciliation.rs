// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable startup image-GC reconciliation status.
//!
//! Daemon startup runs provider-native image artifact reconciliation before
//! publishing REST. This store persists the latest append-only run outcomes so
//! REST can report what happened after process restarts without invoking any
//! destructive cleanup path itself.
//!
//! It also holds the daemon's durable cloud image intents: the daemon's own
//! read-write store ([`CloudImageIntentRecordStore`]) and the read side REST
//! uses ([`CloudImageIntentStatusStore`]). Both tables are written only by the
//! local daemon (on SQLite, or on PostgreSQL in single-owner mode); hosted
//! serving only reads them, each read in the owning org's signed tenant
//! transaction.

use chrono::{DateTime, Utc};
use sqlx::Row;

use crate::dialect::portable_conn;
use crate::{Database, Error, Result, TenantContext};

/// Bind expression for the tenant's `org_id`: the PostgreSQL columns are
/// UUID, and sqlx binds a Rust string as TEXT.
fn org_id_parameter(is_postgres: bool) -> &'static str {
    if is_postgres { "CAST(? AS UUID)" } else { "?" }
}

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
    pub org_id: String,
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
///
/// Every operation runs in its own tenant transaction opened by
/// [`Database::begin_tenant_tx`] for the context's org. On hosted PostgreSQL
/// that transaction carries the signed org context, so the forced
/// `ah_tenant_isolation` policy on `image_gc_reconciliation_runs` binds each
/// statement to that org in the database, not only in the `WHERE` clause.
/// Local SQLite gets an ordinary transaction. Each operation is a single
/// statement, so a write is always the transaction's first statement. The
/// only writer is the local daemon's startup pass; hosted serving only reads
/// the latest run and holds no write privilege on the table.
#[derive(Clone)]
pub struct ImageGcReconciliationStore {
    database: Database,
    tenant: TenantContext,
}

impl ImageGcReconciliationStore {
    pub fn new(database: &Database, tenant: &TenantContext) -> Self {
        Self {
            database: database.clone(),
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
        let mut transaction = self.database.begin_tenant_tx(self.tenant.org_id().as_str()).await?;
        let is_postgres = crate::db_time::conn_is_postgres(transaction.as_mut());
        // sqlx's `Any` driver cannot decode a PostgreSQL UUID; read `org_id`
        // as its text form, which is what SQLite stores.
        let org_id_column = if is_postgres {
            "CAST(org_id AS TEXT) AS org_id"
        } else {
            "org_id"
        };
        let org_id = org_id_parameter(is_postgres);
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                r#"
            SELECT {org_id_column}, run_id, source, status, started_at, finished_at,
                   dry_run, adopted_in_flight_builds, deleted_orphaned_cloud_images,
                   stale_locks_removed, partial_finalizations_removed,
                   stale_create_intents_removed, reclaimed_cloud_storage_cost_micros,
                   error_message
            FROM image_gc_reconciliation_runs
            WHERE org_id = {org_id}
            ORDER BY finished_at DESC, run_id DESC
            LIMIT 1
            "#
            ),
        );
        let row = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(transaction.as_mut())
            .await?;
        transaction.commit().await?;

        row.as_ref().map(map_run_row).transpose()
    }

    async fn record(&self, run: RecordImageGcReconciliationRun) -> Result<String> {
        let run_id = uuid::Uuid::new_v4().to_string();
        let mut transaction = self.database.begin_tenant_tx(self.tenant.org_id().as_str()).await?;
        let org_id = org_id_parameter(crate::db_time::conn_is_postgres(transaction.as_mut()));
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                r#"
            INSERT INTO image_gc_reconciliation_runs (
                org_id, run_id, source, status, started_at, finished_at, dry_run,
                adopted_in_flight_builds, deleted_orphaned_cloud_images,
                stale_locks_removed, partial_finalizations_removed,
                stale_create_intents_removed, reclaimed_cloud_storage_cost_micros,
                error_message
            ) VALUES ({org_id}, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#
            ),
        );
        sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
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
            .execute(transaction.as_mut())
            .await?;
        transaction.commit().await?;
        Ok(run_id)
    }
}

/// Read-only view of the tenant's durable cloud image intents
/// (`cloud_image_intents`), which the local daemon's cloud image adapter
/// records before each remote image mutation. REST reports the unfinished
/// ones in the starting-point image-GC status.
///
/// The read runs in the context org's own tenant transaction opened by
/// [`Database::begin_tenant_tx`]: signed on hosted PostgreSQL, where the
/// forced `ah_tenant_isolation` policy binds it to that org (an unsigned read
/// would silently see no intent), and an ordinary transaction on SQLite.
pub struct CloudImageIntentStatusStore<'a> {
    database: &'a Database,
    tenant: &'a TenantContext,
}

impl<'a> CloudImageIntentStatusStore<'a> {
    pub fn new(database: &'a Database, tenant: &'a TenantContext) -> Self {
        Self { database, tenant }
    }

    /// Every intent of this tenant as its stored JSON, oldest update first.
    /// Decoding is left to the caller, which counts malformed rows.
    pub async fn list_intent_json(&self) -> Result<Vec<String>> {
        list_tenant_intent_json(self.database, self.tenant).await
    }
}

/// The local daemon's read-write access to its durable cloud image intents
/// (`cloud_image_intents`): the intent store behind the cloud image adapter
/// and the startup image-GC pass (`specs/Session-Starting-Points.md` § Image
/// Artifact Cleanup). The daemon runs on SQLite or, as a hub, on PostgreSQL in
/// single-owner mode, so every statement is written once in the portable
/// form: `?` placeholders rewritten for PostgreSQL by [`portable_conn`], and
/// the `org_id` bound through [`org_id_parameter`] because the PostgreSQL
/// column is UUID. Each operation is one tenant transaction opened by
/// [`Database::begin_tenant_tx`], like [`CloudImageIntentStatusStore`]'s read.
///
/// The intents are stored as opaque JSON: their shape belongs to the adapter
/// (`ah_starting_point::CloudImageIntent`), and `updated_at` is its RFC 3339
/// text, which orders correctly as text.
#[derive(Clone)]
pub struct CloudImageIntentRecordStore {
    database: Database,
    tenant: TenantContext,
}

impl CloudImageIntentRecordStore {
    pub fn new(database: &Database, tenant: &TenantContext) -> Self {
        Self {
            database: database.clone(),
            tenant: tenant.clone(),
        }
    }

    /// Record the intent of `logical_artifact_id`, replacing the one already
    /// recorded for it.
    pub async fn put_intent_json(
        &self,
        logical_artifact_id: &str,
        intent_json: &str,
        updated_at: &str,
    ) -> Result<()> {
        let mut transaction = self.database.begin_tenant_tx(self.tenant.org_id().as_str()).await?;
        let org_id = org_id_parameter(crate::db_time::conn_is_postgres(transaction.as_mut()));
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                r#"
            INSERT INTO cloud_image_intents
                (org_id, logical_artifact_id, intent_json, updated_at)
            VALUES ({org_id}, ?, ?, ?)
            ON CONFLICT (org_id, logical_artifact_id)
            DO UPDATE SET
                intent_json = excluded.intent_json,
                updated_at = excluded.updated_at
            "#
            ),
        );
        sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(logical_artifact_id)
            .bind(intent_json)
            .bind(updated_at)
            .execute(transaction.as_mut())
            .await?;
        transaction.commit().await?;
        Ok(())
    }

    /// The stored JSON of `logical_artifact_id`'s intent, if one is recorded.
    pub async fn get_intent_json(&self, logical_artifact_id: &str) -> Result<Option<String>> {
        let mut transaction = self.database.begin_tenant_tx(self.tenant.org_id().as_str()).await?;
        let org_id = org_id_parameter(crate::db_time::conn_is_postgres(transaction.as_mut()));
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                r#"
            SELECT intent_json
            FROM cloud_image_intents
            WHERE org_id = {org_id} AND logical_artifact_id = ?
            "#
            ),
        );
        let row = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(logical_artifact_id)
            .fetch_optional(transaction.as_mut())
            .await?;
        transaction.commit().await?;
        row.map(|row| Ok(row.try_get(0)?)).transpose()
    }

    /// Every intent of this tenant as its stored JSON, oldest update first
    /// (ties by artifact id), finished or not; the caller decodes and filters.
    pub async fn list_intent_json(&self) -> Result<Vec<String>> {
        list_tenant_intent_json(&self.database, &self.tenant).await
    }
}

/// The one read of a tenant's intents, shared by the hosted status view and
/// the daemon's store.
async fn list_tenant_intent_json(
    database: &Database,
    tenant: &TenantContext,
) -> Result<Vec<String>> {
    let mut transaction = database.begin_tenant_tx(tenant.org_id().as_str()).await?;
    let org_id = org_id_parameter(crate::db_time::conn_is_postgres(transaction.as_mut()));
    let sql = portable_conn(
        transaction.as_mut(),
        &format!(
            r#"
        SELECT intent_json
        FROM cloud_image_intents
        WHERE org_id = {org_id}
        ORDER BY updated_at ASC, logical_artifact_id ASC
        "#
        ),
    );
    let rows = sqlx::query(&sql)
        .bind(tenant.org_id().as_str())
        .fetch_all(transaction.as_mut())
        .await?;
    transaction.commit().await?;
    rows.iter().map(|row| Ok(row.try_get(0)?)).collect()
}

fn map_run_row(row: &sqlx::any::AnyRow) -> Result<ImageGcReconciliationRun> {
    let source: String = row.try_get("source")?;
    let status: String = row.try_get("status")?;
    let started_at: String = row.try_get("started_at")?;
    let finished_at: String = row.try_get("finished_at")?;
    let dry_run: i64 = row.try_get("dry_run")?;

    Ok(ImageGcReconciliationRun {
        org_id: row.try_get("org_id")?,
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
        sqlx::query("INSERT INTO orgs (id, name, slug, status, created_at) VALUES (?, ?, ?, ?, ?)")
            .bind(other_tenant.org_id().as_str())
            .bind("other")
            .bind("other")
            .bind("active")
            .bind("2026-07-05T00:00:00Z")
            .execute(db.pool())
            .await
            .expect("insert other tenant");

        let store = ImageGcReconciliationStore::new(&db, &tenant);
        let other_store = ImageGcReconciliationStore::new(&db, &other_tenant);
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
        assert_eq!(latest.org_id, tenant.org_id().as_str());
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
    async fn cloud_image_intent_status_store_lists_the_tenants_intents_in_update_order() {
        let db = Database::open_in_memory().await.expect("open test db");
        let tenant = TenantContext::default();
        let other_tenant = TenantContext::new(
            TenantId::new("11111111-1111-4111-8111-111111111111").expect("tenant id"),
        );
        sqlx::query("INSERT INTO orgs (id, name, slug, status, created_at) VALUES (?, ?, ?, ?, ?)")
            .bind(other_tenant.org_id().as_str())
            .bind("other")
            .bind("other")
            .bind("active")
            .bind("2026-07-05T00:00:00Z")
            .execute(db.pool())
            .await
            .expect("insert other tenant");
        for (org_id, artifact, json, updated_at) in [
            (
                tenant.org_id().as_str(),
                "b",
                r#"{"n":2}"#,
                "2026-07-05T10:00:02Z",
            ),
            (
                tenant.org_id().as_str(),
                "a",
                r#"{"n":1}"#,
                "2026-07-05T10:00:02Z",
            ),
            (
                tenant.org_id().as_str(),
                "c",
                r#"{"n":0}"#,
                "2026-07-05T10:00:01Z",
            ),
            (
                other_tenant.org_id().as_str(),
                "z",
                r#"{"n":9}"#,
                "2026-07-05T10:00:00Z",
            ),
        ] {
            sqlx::query(
                "INSERT INTO cloud_image_intents \
                   (org_id, logical_artifact_id, intent_json, updated_at) VALUES (?, ?, ?, ?)",
            )
            .bind(org_id)
            .bind(artifact)
            .bind(json)
            .bind(updated_at)
            .execute(db.pool())
            .await
            .expect("insert cloud image intent");
        }

        let listed = CloudImageIntentStatusStore::new(&db, &tenant)
            .list_intent_json()
            .await
            .expect("list tenant intents");
        assert_eq!(listed, vec![r#"{"n":0}"#, r#"{"n":1}"#, r#"{"n":2}"#]);
        let other_listed = CloudImageIntentStatusStore::new(&db, &other_tenant)
            .list_intent_json()
            .await
            .expect("list other tenant intents");
        assert_eq!(other_listed, vec![r#"{"n":9}"#]);
    }

    #[tokio::test]
    async fn image_gc_reconciliation_store_rejects_unknown_persisted_source() {
        let db = Database::open_in_memory().await.expect("open test db");
        let tenant = TenantContext::default();
        sqlx::query(
            r#"
            INSERT INTO image_gc_reconciliation_runs (
                org_id, run_id, source, status, started_at, finished_at, dry_run,
                adopted_in_flight_builds, deleted_orphaned_cloud_images,
                stale_locks_removed, partial_finalizations_removed,
                stale_create_intents_removed, reclaimed_cloud_storage_cost_micros,
                error_message
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(tenant.org_id().as_str())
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

        let err = ImageGcReconciliationStore::new(&db, &tenant)
            .latest()
            .await
            .expect_err("unknown source should not be silently remapped");
        assert!(
            err.to_string().contains("unknown image GC reconciliation source 'manual-cli'"),
            "unexpected error: {err}"
        );
    }
}
