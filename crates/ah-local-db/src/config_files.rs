// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database **virtual-files** store (Configuration-System Reform CFG7;
//! Configuration.md §"File references and virtual files").
//!
//! A configuration value that names a file — an `[[org.people]].about-file`, an
//! `[org].constraints-spec`, a review-agent prompt — may be a plain per-host path
//! or a file-reference URI. When it is an `ah-db://$org/<name>` or
//! `ah-db://$team/<name>` URI, the *content* it points at lives here, in the
//! `config_files` table, keyed by `(org_id, scope, scope_key, name)` — the same
//! identity shape as [`crate::config_fragments`], so the same tenant-RLS
//! discipline and org/team/workspace/repo scope model apply.
//!
//! This is the IO half. The scheme parsing and per-host fallback live in the
//! shared file-reference resolver (`ah-file-ref`); this store only reads and
//! writes the named content for an already-resolved scope.
//!
//! ## Credentials boundary (do NOT store secrets here)
//!
//! Virtual files carry **configuration context** — prompts, specs, profile prose
//! — never secret material. `[[llm-provider]].api-key-file`, executor/proxy
//! certificate + key paths, `token-encryption-key-path`, and
//! `[secret-shielding.secrets].from-files` bodies stay on the encrypted team
//! credential-sync (vault) path and MUST NOT be written here as plaintext. The
//! resolver's key classification (`ah_file_ref::classify_file_ref_key`) enforces
//! that boundary at routing time; this store deliberately has no concept of a
//! secret so nothing tempts a caller to park one here.

use sqlx::{Any, AnyPool, Row};

use crate::Result;
use crate::config_fragments::FragmentScope;
use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// The scope a virtual file lives at. Reuses [`FragmentScope`] so the virtual
/// files and the config fragments share one scope vocabulary (org/team/
/// workspace/repo) and one `scope`-column encoding.
pub type FileScope = FragmentScope;

/// One named virtual file, identified by `(org_id, scope, scope_key, name)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFile {
    /// Owning tenant/organization.
    pub org_id: String,
    /// The scope this file lives at.
    pub scope: FileScope,
    /// The entity within the scope (team/workspace/repository key). Empty for
    /// the `org` scope.
    pub scope_key: String,
    /// The logical file name (may contain `/` as a logical separator). The
    /// resolver validates it against path traversal before it reaches the store.
    pub name: String,
    /// The file body (human-authored text — markdown prompt/spec/prose).
    pub content: String,
    /// Advisory content type (default `text/markdown`).
    pub content_type: String,
    /// Optimistic-concurrency version, bumped on every upsert.
    pub version: i64,
    /// The principal (user id) that last wrote this file.
    pub updated_by: Option<String>,
    /// RFC-3339 UTC timestamp of the last write.
    pub updated_at: String,
}

/// Input to [`ConfigFilesStore::upsert_file`] — the caller-supplied fields;
/// `version`/`updated_at` are managed by the store.
#[derive(Debug, Clone)]
pub struct NewConfigFile {
    /// The scope this file lives at.
    pub scope: FileScope,
    /// The entity within the scope; empty for the `org` scope.
    pub scope_key: String,
    /// The logical file name.
    pub name: String,
    /// The file body.
    pub content: String,
    /// Advisory content type; `None` defaults to `text/markdown`.
    pub content_type: Option<String>,
    /// The principal (user id) performing the write, for audit.
    pub updated_by: Option<String>,
}

/// Store for the database virtual-files source over a borrowed pool.
///
/// Every method takes the owning `org_id` explicitly and binds it in the query
/// (defense in depth alongside the hosted-plane Postgres RLS policy), matching
/// [`crate::config_fragments::ConfigFragmentsStore`] and the other durable
/// ah-local-db stores that carry an `org_id`.
#[derive(Clone)]
pub struct ConfigFilesStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
}

impl<'a> ConfigFilesStore<'a> {
    /// Create a new store over the given pool.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            database: None,
        }
    }

    pub fn for_database(database: &'a crate::Database) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
        }
    }

    async fn begin_operation(&self, org_id: &str) -> Result<sqlx::Transaction<'a, Any>> {
        if let Some(database) = self.database {
            database.begin_tenant_tx(org_id).await
        } else {
            Ok(self.pool.begin().await?)
        }
    }

    /// Fetch a single named virtual file by its full identity, if present.
    pub async fn get_file(
        &self,
        org_id: &str,
        scope: FileScope,
        scope_key: &str,
        name: &str,
    ) -> Result<Option<ConfigFile>> {
        let mut tx = self.begin_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT org_id, scope, scope_key, name, content, content_type, \
                    version, updated_by, updated_at \
             FROM config_files \
             WHERE org_id = ? AND scope = ? AND scope_key = ? AND name = ? \
             LIMIT 1",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(scope.as_str())
            .bind(scope_key)
            .bind(name)
            .fetch_optional(tx.as_mut())
            .await?;
        let file = row.as_ref().map(row_to_file).transpose()?;
        tx.commit().await?;
        Ok(file)
    }

    /// Read just the content of a named virtual file for a resolved scope — the
    /// hot path the file-reference resolver calls. Returns `None` when the file
    /// is absent so the resolver preserves each consumer's fail-open behavior.
    pub async fn read_content(
        &self,
        org_id: &str,
        scope: FileScope,
        scope_key: &str,
        name: &str,
    ) -> Result<Option<String>> {
        Ok(self.get_file(org_id, scope, scope_key, name).await?.map(|f| f.content))
    }

    /// List every virtual file for one scope `(org_id, scope, scope_key)`,
    /// ordered by `name` for deterministic output.
    pub async fn list_files(
        &self,
        org_id: &str,
        scope: FileScope,
        scope_key: &str,
    ) -> Result<Vec<ConfigFile>> {
        let mut tx = self.begin_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT org_id, scope, scope_key, name, content, content_type, \
                    version, updated_by, updated_at \
             FROM config_files \
             WHERE org_id = ? AND scope = ? AND scope_key = ? \
             ORDER BY name",
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(scope.as_str())
            .bind(scope_key)
            .fetch_all(tx.as_mut())
            .await?;
        let files = rows.iter().map(row_to_file).collect::<Result<Vec<_>>>()?;
        tx.commit().await?;
        Ok(files)
    }

    /// Insert or update a named virtual file. On update the `version` is bumped
    /// and `updated_at` refreshed; the identity `(org_id, scope, scope_key,
    /// name)` is preserved.
    ///
    /// CFG5 SEAM: creating/editing org- and team-scoped virtual files is meant to
    /// be exposed through a projection that reuses CFG5's platform capability
    /// gating (the org-access capability that gates the org/people/grants editor).
    /// CFG5 is not implemented yet; when it lands, its projection endpoints call
    /// this store's [`upsert_file`]/[`delete_file`] behind that capability check
    /// (mirroring how the `config_fragments` projection is planned to gate its
    /// `org` fragment writes). Until then this store is the durable substrate
    /// with no UI projection wired.
    ///
    /// [`upsert_file`]: ConfigFilesStore::upsert_file
    /// [`delete_file`]: ConfigFilesStore::delete_file
    pub async fn upsert_file(&self, org_id: &str, file: &NewConfigFile) -> Result<()> {
        let mut tx = self.begin_operation(org_id).await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let content_type = file.content_type.clone().unwrap_or_else(|| "text/markdown".to_string());
        let sql = portable_conn(
            tx.as_mut(),
            "INSERT INTO config_files \
                (org_id, scope, scope_key, name, content, content_type, \
                 version, updated_by, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?) \
             ON CONFLICT (org_id, scope, scope_key, name) DO UPDATE SET \
                content = EXCLUDED.content, \
                content_type = EXCLUDED.content_type, \
                version = config_files.version + 1, \
                updated_by = EXCLUDED.updated_by, \
                updated_at = EXCLUDED.updated_at",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(file.scope.as_str())
            .bind(&file.scope_key)
            .bind(&file.name)
            .bind(&file.content)
            .bind(&content_type)
            .bind(&file.updated_by)
            .bind(&now)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Delete a single named virtual file by identity. Returns whether a row was
    /// removed.
    pub async fn delete_file(
        &self,
        org_id: &str,
        scope: FileScope,
        scope_key: &str,
        name: &str,
    ) -> Result<bool> {
        let mut tx = self.begin_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "DELETE FROM config_files \
             WHERE org_id = ? AND scope = ? AND scope_key = ? AND name = ?",
        );
        let result = sqlx::query(&sql)
            .bind(org_id)
            .bind(scope.as_str())
            .bind(scope_key)
            .bind(name)
            .execute(tx.as_mut())
            .await?;
        let deleted = result.rows_affected() > 0;
        tx.commit().await?;
        Ok(deleted)
    }
}

/// Decode a `config_files` row into a [`ConfigFile`].
fn row_to_file(row: &sqlx::any::AnyRow) -> Result<ConfigFile> {
    let scope_str: String = row.try_get("scope")?;
    let scope = FileScope::parse(&scope_str)
        .ok_or_else(|| crate::Error::generic(format!("unknown file scope: {scope_str}")))?;
    // `version` may come back as i32/i64 depending on backend; read as i64.
    let version: i64 = row.try_get("version")?;
    Ok(ConfigFile {
        org_id: row.try_get("org_id")?,
        scope,
        scope_key: row.try_get("scope_key")?,
        name: row.try_get("name")?,
        content: row.try_get("content")?,
        content_type: row.try_get("content_type")?,
        version,
        updated_by: row.try_get("updated_by")?,
        updated_at: row.try_get("updated_at")?,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]
    use super::*;
    use crate::connection::Database;

    const ORG: &str = "00000000-0000-0000-0000-000000000000";

    #[tokio::test]
    async fn roundtrip_and_version_bump() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let store = ConfigFilesStore::new(db.pool());

        assert!(
            store
                .get_file(ORG, FileScope::Org, "", "people/zahary.md")
                .await
                .unwrap()
                .is_none(),
            "absent file reads as None"
        );

        store
            .upsert_file(
                ORG,
                &NewConfigFile {
                    scope: FileScope::Org,
                    scope_key: String::new(),
                    name: "people/zahary.md".to_string(),
                    content: "Founder. Reviews architecture.".to_string(),
                    content_type: None,
                    updated_by: Some("admin".to_string()),
                },
            )
            .await
            .unwrap();

        let got = store
            .get_file(ORG, FileScope::Org, "", "people/zahary.md")
            .await
            .unwrap()
            .expect("file present after upsert");
        assert_eq!(got.content, "Founder. Reviews architecture.");
        assert_eq!(got.content_type, "text/markdown");
        assert_eq!(got.version, 1);
        assert_eq!(got.updated_by.as_deref(), Some("admin"));

        // read_content is the resolver hot path.
        assert_eq!(
            store.read_content(ORG, FileScope::Org, "", "people/zahary.md").await.unwrap(),
            Some("Founder. Reviews architecture.".to_string())
        );

        // Re-upsert bumps version and updates the content.
        store
            .upsert_file(
                ORG,
                &NewConfigFile {
                    scope: FileScope::Org,
                    scope_key: String::new(),
                    name: "people/zahary.md".to_string(),
                    content: "Founder.".to_string(),
                    content_type: Some("text/plain".to_string()),
                    updated_by: Some("admin2".to_string()),
                },
            )
            .await
            .unwrap();
        let got = store
            .get_file(ORG, FileScope::Org, "", "people/zahary.md")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.version, 2);
        assert_eq!(got.content, "Founder.");
        assert_eq!(got.content_type, "text/plain");

        // Team scope is a distinct identity from org scope with the same name.
        store
            .upsert_file(
                ORG,
                &NewConfigFile {
                    scope: FileScope::Team,
                    scope_key: "team-42".to_string(),
                    name: "people/zahary.md".to_string(),
                    content: "team-scoped".to_string(),
                    content_type: None,
                    updated_by: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .read_content(ORG, FileScope::Team, "team-42", "people/zahary.md")
                .await
                .unwrap(),
            Some("team-scoped".to_string())
        );
        // The org-scoped file is unchanged.
        assert_eq!(
            store.read_content(ORG, FileScope::Org, "", "people/zahary.md").await.unwrap(),
            Some("Founder.".to_string())
        );

        // list_files returns the scope's files.
        let org_files = store.list_files(ORG, FileScope::Org, "").await.unwrap();
        assert_eq!(org_files.len(), 1);

        // Delete removes the row.
        assert!(store.delete_file(ORG, FileScope::Org, "", "people/zahary.md").await.unwrap());
        assert!(
            store
                .get_file(ORG, FileScope::Org, "", "people/zahary.md")
                .await
                .unwrap()
                .is_none()
        );
    }
}
