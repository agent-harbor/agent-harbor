// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database configuration-source store (Configuration-System Reform CFG3;
//! Configuration.md §"Database Configuration Source").
//!
//! A database configuration **layer** (org/team, workspace, or repo) does not
//! store one monolithic document. It stores **named fragments**, and each
//! subsystem owns its fragment — the org-chart editor owns the `org` fragment at
//! the org/team layer, a future billing editor owns `billing`, and so on. A
//! projection reads and writes only its own fragment ([`get_fragment`],
//! [`upsert_fragment`], [`delete_fragment`]) instead of round-tripping the whole
//! configuration.
//!
//! Within a layer the fragments are **namespace-disjoint by convention** (each
//! owns a distinct top-level config subtree) and are combined into that layer's
//! effective document before the layer participates in the cross-layer merge.
//! [`ConfigFragmentsStore::assemble_layer_document`] performs that combination:
//! the disjoint union of the scope's fragment documents plus the union of their
//! `enforced` pins.
//!
//! The generic configuration engine ([`config_core`]) stays **source-agnostic**:
//! it merges pre-built JSON layers and knows nothing about databases. This store
//! is the IO half — the caller (the `ah` client, or the REST server when it
//! resolves a session's configuration) fetches the layers here and injects them
//! via `config_core::load_all_with_injected`.
//!
//! [`get_fragment`]: ConfigFragmentsStore::get_fragment
//! [`upsert_fragment`]: ConfigFragmentsStore::upsert_fragment
//! [`delete_fragment`]: ConfigFragmentsStore::delete_fragment

use serde_json::Value as J;
use sqlx::{Any, AnyPool, Row};

use crate::Result;
use crate::db_time::db_now_conn;
use crate::dialect::{portable, portable_conn};

/// A database configuration **layer** — the position a fragment occupies in the
/// cross-layer precedence order (Configuration.md §"Database layers"). Org and
/// team fragments occupy **distinct** precedence tiers (`DbOrg` and `DbTeam` in
/// `config_core`, OT6); this enum distinguishes them for storage/selection, and
/// the caller maps a [`FragmentScope`] to the `config_core::Scope` it injects
/// at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FragmentScope {
    /// Org-wide values. The broadest database tier (`DbOrg`), just above System.
    Org,
    /// Team values, selected by the caller's active team; injected at the
    /// higher `DbTeam` tier so they merge over the org fragment, while an org
    /// pin still binds the team tier.
    Team,
    /// Values for one workspace. Below the repository tier.
    Workspace,
    /// Values for one repository, held in the database rather than in-tree.
    /// Higher priority than the in-tree repo scope.
    Repo,
}

impl FragmentScope {
    /// The stable string tag stored in the `scope` column.
    pub fn as_str(self) -> &'static str {
        match self {
            FragmentScope::Org => "org",
            FragmentScope::Team => "team",
            FragmentScope::Workspace => "workspace",
            FragmentScope::Repo => "repo",
        }
    }

    /// Parse a `scope` column value back into the typed variant.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "org" => Some(FragmentScope::Org),
            "team" => Some(FragmentScope::Team),
            "workspace" => Some(FragmentScope::Workspace),
            "repo" => Some(FragmentScope::Repo),
            _ => None,
        }
    }
}

/// One named configuration fragment, identified by
/// `(org_id, scope, scope_key, fragment_name)`.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigFragment {
    /// Owning tenant/organization.
    pub org_id: String,
    /// The database layer this fragment belongs to.
    pub scope: FragmentScope,
    /// The entity within the scope (team/workspace/repository key). Empty for
    /// the `org` scope, which has no sub-entity.
    pub scope_key: String,
    /// The owning subsystem's fragment name (e.g. `org`, `billing`).
    pub fragment_name: String,
    /// The fragment's configuration document.
    pub document: J,
    /// The fragment's non-overridable pins (dotted key paths).
    pub enforced: Vec<String>,
    /// Optimistic-concurrency version, bumped on every upsert.
    pub version: i64,
    /// The principal (user id) that last wrote this fragment.
    pub updated_by: Option<String>,
    /// RFC-3339 UTC timestamp of the last write.
    pub updated_at: String,
}

/// Input to [`ConfigFragmentsStore::upsert_fragment`] — the caller-supplied
/// fields of a fragment; `version`/`updated_at` are managed by the store.
#[derive(Debug, Clone)]
pub struct NewConfigFragment {
    /// The database layer this fragment belongs to.
    pub scope: FragmentScope,
    /// The entity within the scope; empty for the `org` scope.
    pub scope_key: String,
    /// The owning subsystem's fragment name.
    pub fragment_name: String,
    /// The fragment's configuration document.
    pub document: J,
    /// The fragment's non-overridable pins (dotted key paths).
    pub enforced: Vec<String>,
    /// The principal (user id) performing the write, for audit.
    pub updated_by: Option<String>,
}

/// Store for the database configuration source over a borrowed pool.
///
/// Every method takes the owning `org_id` explicitly and binds it in the query
/// (defense in depth alongside the hosted-plane Postgres RLS policy), matching
/// the other durable ah-local-db stores that carry an `org_id`.
#[derive(Clone)]
pub struct ConfigFragmentsStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
}

impl<'a> ConfigFragmentsStore<'a> {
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

    /// The value placeholder for a JSON column, cast to `jsonb` on Postgres so a
    /// bound text parameter lands in the JSONB column, left as a bare `?` on
    /// SQLite (whose `document`/`enforced` columns are TEXT). The whole SQL is
    /// then routed through [`portable`] which renumbers every `?` (including the
    /// one inside `?::jsonb`) to `$n` on Postgres.
    fn json_placeholder(conn: &mut sqlx::AnyConnection) -> &'static str {
        if crate::db_time::conn_is_postgres(conn) {
            "?::jsonb"
        } else {
            "?"
        }
    }

    /// Fetch a single named fragment by its full identity, if present.
    pub async fn get_fragment(
        &self,
        org_id: &str,
        scope: FragmentScope,
        scope_key: &str,
        fragment_name: &str,
    ) -> Result<Option<ConfigFragment>> {
        let mut tx = self.begin_operation(org_id).await?;
        // Read the JSON columns back as text on both backends: `CAST(x AS TEXT)`
        // is a no-op on SQLite and the canonical jsonb→text render on Postgres.
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT org_id, scope, scope_key, fragment_name, \
                    CAST(document AS TEXT) AS document, \
                    CAST(enforced AS TEXT) AS enforced, \
                    version, updated_by, updated_at \
             FROM config_fragments \
             WHERE org_id = ? AND scope = ? AND scope_key = ? AND fragment_name = ? \
             LIMIT 1",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(scope.as_str())
            .bind(scope_key)
            .bind(fragment_name)
            .fetch_optional(tx.as_mut())
            .await?;
        let fragment = row.as_ref().map(row_to_fragment).transpose()?;
        tx.commit().await?;
        Ok(fragment)
    }

    /// List every fragment for one layer `(org_id, scope, scope_key)`, ordered
    /// by `fragment_name` for a deterministic assembly order. (Fragments are
    /// namespace-disjoint, so the order does not change the union, but a stable
    /// order keeps provenance and tests deterministic.)
    pub async fn list_fragments(
        &self,
        org_id: &str,
        scope: FragmentScope,
        scope_key: &str,
    ) -> Result<Vec<ConfigFragment>> {
        let mut tx = self.begin_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT org_id, scope, scope_key, fragment_name, \
                    CAST(document AS TEXT) AS document, \
                    CAST(enforced AS TEXT) AS enforced, \
                    version, updated_by, updated_at \
             FROM config_fragments \
             WHERE org_id = ? AND scope = ? AND scope_key = ? \
             ORDER BY fragment_name",
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(scope.as_str())
            .bind(scope_key)
            .fetch_all(tx.as_mut())
            .await?;
        let fragments = rows.iter().map(row_to_fragment).collect::<Result<Vec<_>>>()?;
        tx.commit().await?;
        Ok(fragments)
    }

    /// List every distinct `org_id` that has a fragment named `fragment_name` at
    /// the given `scope` (any `scope_key`), ordered for deterministic output.
    ///
    /// Used by the plugin-enablement projection (EX11) so the host enablement
    /// file can be regenerated from configuration for exactly the orgs that carry
    /// an `extensions` fragment — a restart-proof, config-derived org set that needs
    /// no ephemeral in-memory tracking.
    pub async fn list_org_ids_with_fragment(
        &self,
        scope: FragmentScope,
        fragment_name: &str,
    ) -> Result<Vec<String>> {
        let sql = portable(
            self.pool,
            "SELECT DISTINCT org_id FROM config_fragments \
             WHERE scope = ? AND fragment_name = ? \
             ORDER BY org_id",
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(scope.as_str())
            .bind(fragment_name)
            .fetch_all(self.pool)
            .await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("org_id").map_err(Into::into))
            .collect()
    }

    /// Insert or update a named fragment. On update the `version` is bumped and
    /// `updated_at` refreshed; the identity `(org_id, scope, scope_key,
    /// fragment_name)` is preserved.
    pub async fn upsert_fragment(&self, org_id: &str, frag: &NewConfigFragment) -> Result<()> {
        let mut tx = self.begin_operation(org_id).await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let ph = Self::json_placeholder(tx.as_mut());
        let document = serde_json::to_string(&frag.document)
            .map_err(|e| crate::Error::generic(format!("serialize fragment document: {e}")))?;
        let enforced = serde_json::to_string(&frag.enforced)
            .map_err(|e| crate::Error::generic(format!("serialize fragment pins: {e}")))?;

        // EXCLUDED references the values proposed for insert, so each JSON value
        // is bound exactly once. version starts at 1 and increments on conflict.
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO config_fragments \
                    (org_id, scope, scope_key, fragment_name, document, enforced, \
                     version, updated_by, updated_at) \
                 VALUES (?, ?, ?, ?, {ph}, {ph}, 1, ?, ?) \
                 ON CONFLICT (org_id, scope, scope_key, fragment_name) DO UPDATE SET \
                    document = EXCLUDED.document, \
                    enforced = EXCLUDED.enforced, \
                    version = config_fragments.version + 1, \
                    updated_by = EXCLUDED.updated_by, \
                    updated_at = EXCLUDED.updated_at"
            ),
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(frag.scope.as_str())
            .bind(&frag.scope_key)
            .bind(&frag.fragment_name)
            .bind(&document)
            .bind(&enforced)
            .bind(&frag.updated_by)
            .bind(&now)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Delete a single named fragment by identity. Returns whether a row was
    /// removed.
    pub async fn delete_fragment(
        &self,
        org_id: &str,
        scope: FragmentScope,
        scope_key: &str,
        fragment_name: &str,
    ) -> Result<bool> {
        let mut tx = self.begin_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "DELETE FROM config_fragments \
             WHERE org_id = ? AND scope = ? AND scope_key = ? AND fragment_name = ?",
        );
        let result = sqlx::query(&sql)
            .bind(org_id)
            .bind(scope.as_str())
            .bind(scope_key)
            .bind(fragment_name)
            .execute(tx.as_mut())
            .await?;
        let deleted = result.rows_affected() > 0;
        tx.commit().await?;
        Ok(deleted)
    }

    /// Assemble a database layer's **effective document**: the
    /// namespace-disjoint union of the `(org_id, scope, scope_key)` fragments'
    /// documents, plus the union of their `enforced` pins.
    ///
    /// Returns `(document, enforced)`. Because the fragments are
    /// namespace-disjoint by convention, the union is a deep object merge; if
    /// two fragments (mis)configure the same key, the later fragment in
    /// `fragment_name` order wins the raw JSON merge — but that is a
    /// convention-violation the projections prevent, not a supported mode.
    ///
    /// This is the whole-layer view. For per-fragment provenance (so
    /// `ah config --explain` can name the owning subsystem for each key), a
    /// caller injects one `config_core::InjectedLayer` per fragment via
    /// [`list_fragments`] instead.
    ///
    /// [`list_fragments`]: ConfigFragmentsStore::list_fragments
    pub async fn assemble_layer_document(
        &self,
        org_id: &str,
        scope: FragmentScope,
        scope_key: &str,
    ) -> Result<(J, Vec<String>)> {
        let fragments = self.list_fragments(org_id, scope, scope_key).await?;
        Ok(assemble_documents(&fragments))
    }
}

/// Combine a set of fragments into `(document, enforced)`: a deep-merged union
/// of their documents and the de-duplicated union of their pins. Pure helper so
/// the union semantics are unit-testable without a database.
pub fn assemble_documents(fragments: &[ConfigFragment]) -> (J, Vec<String>) {
    let mut document = J::Object(Default::default());
    let mut pins: Vec<String> = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = Default::default();
    for frag in fragments {
        merge_json(&mut document, frag.document.clone());
        for key in &frag.enforced {
            if seen.insert(key.clone()) {
                pins.push(key.clone());
            }
        }
    }
    (document, pins)
}

/// Deep-merge `layer` into `base`: objects merge recursively, arrays/scalars
/// replace. Mirrors `config_core::merge::merge_two_json` so the assembled layer
/// document matches what the merge engine would produce; kept local so
/// ah-local-db does not depend on config-core.
fn merge_json(base: &mut J, layer: J) {
    match (base, layer) {
        (J::Object(a), J::Object(b)) => {
            for (k, v) in b {
                merge_json(a.entry(k).or_insert(J::Null), v);
            }
        }
        (a @ J::Array(_), J::Array(b)) => *a = J::Array(b),
        (_, J::Null) => {}
        (a, b) => *a = b,
    }
}

/// Decode a `config_fragments` row into a [`ConfigFragment`].
fn row_to_fragment(row: &sqlx::any::AnyRow) -> Result<ConfigFragment> {
    let scope_str: String = row.try_get("scope")?;
    let scope = FragmentScope::parse(&scope_str)
        .ok_or_else(|| crate::Error::generic(format!("unknown fragment scope: {scope_str}")))?;
    let document_text: String = row.try_get("document")?;
    let enforced_text: String = row.try_get("enforced")?;
    let document: J = serde_json::from_str(&document_text)
        .map_err(|e| crate::Error::generic(format!("parse fragment document: {e}")))?;
    let enforced: Vec<String> = serde_json::from_str(&enforced_text)
        .map_err(|e| crate::Error::generic(format!("parse fragment pins: {e}")))?;
    // `version` may come back as i32/i64 depending on backend; read as i64.
    let version: i64 = row.try_get("version")?;
    Ok(ConfigFragment {
        org_id: row.try_get("org_id")?,
        scope,
        scope_key: row.try_get("scope_key")?,
        fragment_name: row.try_get("fragment_name")?,
        document,
        enforced,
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
        let store = ConfigFragmentsStore::new(db.pool());

        assert!(
            store.get_fragment(ORG, FragmentScope::Org, "", "org").await.unwrap().is_none(),
            "absent fragment reads as None"
        );

        store
            .upsert_fragment(
                ORG,
                &NewConfigFragment {
                    scope: FragmentScope::Org,
                    scope_key: String::new(),
                    fragment_name: "org".to_string(),
                    document: serde_json::json!({ "org": { "name": "Acme" } }),
                    enforced: vec!["org.name".to_string()],
                    updated_by: Some("admin".to_string()),
                },
            )
            .await
            .unwrap();

        let got = store
            .get_fragment(ORG, FragmentScope::Org, "", "org")
            .await
            .unwrap()
            .expect("fragment present after upsert");
        assert_eq!(
            got.document,
            serde_json::json!({ "org": { "name": "Acme" } })
        );
        assert_eq!(got.enforced, vec!["org.name".to_string()]);
        assert_eq!(got.version, 1);
        assert_eq!(got.updated_by.as_deref(), Some("admin"));

        // Re-upsert bumps version and updates the document.
        store
            .upsert_fragment(
                ORG,
                &NewConfigFragment {
                    scope: FragmentScope::Org,
                    scope_key: String::new(),
                    fragment_name: "org".to_string(),
                    document: serde_json::json!({ "org": { "name": "Acme Inc" } }),
                    enforced: vec![],
                    updated_by: Some("admin2".to_string()),
                },
            )
            .await
            .unwrap();
        let got = store.get_fragment(ORG, FragmentScope::Org, "", "org").await.unwrap().unwrap();
        assert_eq!(got.version, 2);
        assert_eq!(got.document["org"]["name"], "Acme Inc");
        assert!(got.enforced.is_empty());

        // Delete removes the row.
        assert!(store.delete_fragment(ORG, FragmentScope::Org, "", "org").await.unwrap());
        assert!(store.get_fragment(ORG, FragmentScope::Org, "", "org").await.unwrap().is_none());
    }

    #[test]
    fn assemble_documents_is_disjoint_union() {
        let fragments = vec![
            ConfigFragment {
                org_id: ORG.to_string(),
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "org".to_string(),
                document: serde_json::json!({ "org": { "name": "Acme" } }),
                enforced: vec!["org.name".to_string()],
                version: 1,
                updated_by: None,
                updated_at: "now".to_string(),
            },
            ConfigFragment {
                org_id: ORG.to_string(),
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "billing".to_string(),
                document: serde_json::json!({ "billing": { "plan": "pro" } }),
                enforced: vec!["billing.plan".to_string()],
                version: 1,
                updated_by: None,
                updated_at: "now".to_string(),
            },
        ];
        let (doc, pins) = assemble_documents(&fragments);
        assert_eq!(doc["org"]["name"], "Acme");
        assert_eq!(doc["billing"]["plan"], "pro");
        assert_eq!(
            pins,
            vec!["org.name".to_string(), "billing.plan".to_string()]
        );
    }
}
