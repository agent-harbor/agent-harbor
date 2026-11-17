// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database-backed preview inputs and publication, shared by the REST server
//! and the CLI's local database.
//!
//! - [`CatalogWorkspaces`] finds workspaces of one team in the workspace
//!   catalog (WA1), by `ws_` identity or by name within the team.
//! - [`StoredRevisions`] reads published revisions of one team, verifying each
//!   against its content address.
//! - [`publish`] stores a normalized revision.
//!
//! Every statement runs in the organization's tenant transaction
//! ([`ah_local_db::Database::begin_tenant_tx`]), so on hosted PostgreSQL the
//! forced row-level security of each table binds it to the organization.

use ah_local_db::{
    Database, ExecutionProfileRevisions, NewRevision, ORG_LEVEL_TEAM_KEY, PublishedRevision,
    WorkspaceCatalog,
};
use async_trait::async_trait;

use crate::preview::{RevisionSource, WorkspaceDirectory, WorkspaceRef, WorkspaceSourceRevision};
use crate::revision::{NormalizedRevision, RevisionDocument, verify_stored};

/// The team key of a team (`None`: the organization level).
pub fn team_key(team_id: Option<&str>) -> &str {
    team_id.unwrap_or(ORG_LEVEL_TEAM_KEY)
}

/// The workspaces of one team (or the organization level).
pub struct CatalogWorkspaces<'a> {
    database: &'a Database,
    org_id: String,
    team_id: Option<String>,
}

impl<'a> CatalogWorkspaces<'a> {
    /// The workspaces team `team_id` of `org_id` owns.
    pub fn new(database: &'a Database, org_id: &str, team_id: Option<&str>) -> Self {
        Self {
            database,
            org_id: org_id.to_string(),
            team_id: team_id.map(str::to_string),
        }
    }
}

#[async_trait]
impl WorkspaceDirectory for CatalogWorkspaces<'_> {
    async fn find(&self, name_or_id: &str) -> Result<WorkspaceRef, String> {
        let mut tx = self
            .database
            .begin_tenant_tx(&self.org_id)
            .await
            .map_err(|error| format!("cannot read the workspace catalog: {error}"))?;
        let workspaces = WorkspaceCatalog::list(tx.as_mut(), &self.org_id, self.team_id.as_deref())
            .await
            .map_err(|error| format!("cannot read the workspace catalog: {error}"))?;
        tx.commit()
            .await
            .map_err(|error| format!("cannot read the workspace catalog: {error}"))?;
        // An identity wins over a name: `ws_` identities and names are
        // distinct spaces, but a name could be spelled like an identity.
        let found = workspaces
            .iter()
            .find(|w| w.uid == name_or_id)
            .or_else(|| workspaces.iter().find(|w| w.name == name_or_id))
            .ok_or_else(|| {
                format!("no workspace {name_or_id} in this team (by identity or name)")
            })?;
        // The catalog records the accepted source as paths inside the
        // workspace and a full commit; the server knows the workspace by that
        // commit, and plans from the snapshot whose source resolved to it.
        let source =
            found.enrollment.source.as_ref().and_then(|source| source.revision.clone()).map(
                |revision| WorkspaceSourceRevision {
                    repository: None,
                    // The revision is the commit itself.
                    commit: Some(revision.clone()),
                    revision,
                },
            );
        Ok(WorkspaceRef {
            id: found.uid.clone(),
            name: found.name.clone(),
            source,
            materializer: found
                .enrollment
                .source
                .as_ref()
                .and_then(|source| source.materializer.clone()),
        })
    }
}

/// The published revisions of one team (or the organization level).
pub struct StoredRevisions<'a> {
    database: &'a Database,
    org_id: String,
    team_key: String,
}

impl<'a> StoredRevisions<'a> {
    /// The revisions team `team_id` of `org_id` published.
    pub fn new(database: &'a Database, org_id: &str, team_id: Option<&str>) -> Self {
        Self {
            database,
            org_id: org_id.to_string(),
            team_key: team_key(team_id).to_string(),
        }
    }

    /// The stored row of `revision`, if published.
    pub async fn get(&self, revision: &str) -> Result<Option<PublishedRevision>, String> {
        let mut tx = self
            .database
            .begin_tenant_tx(&self.org_id)
            .await
            .map_err(|error| format!("cannot read published revisions: {error}"))?;
        let row =
            ExecutionProfileRevisions::get(tx.as_mut(), &self.org_id, &self.team_key, revision)
                .await
                .map_err(|error| format!("cannot read published revisions: {error}"))?;
        tx.commit()
            .await
            .map_err(|error| format!("cannot read published revisions: {error}"))?;
        Ok(row)
    }
}

#[async_trait]
impl RevisionSource for StoredRevisions<'_> {
    async fn revision(&self, revision: &str) -> Result<Option<(String, RevisionDocument)>, String> {
        match self.get(revision).await? {
            None => Ok(None),
            Some(row) => {
                let document = verify_stored(&row.revision, &row.document)?;
                Ok(Some((row.profile_name, document)))
            }
        }
    }
}

/// Publish `normalized` as profile `name` of team `team_id`. Returns the stored
/// row (an identical earlier publication, unchanged, when there was one) and
/// whether this call stored it.
pub async fn publish(
    database: &Database,
    org_id: &str,
    team_id: Option<&str>,
    name: &str,
    normalized: &NormalizedRevision,
    principal: &str,
) -> Result<(PublishedRevision, bool), String> {
    let mut tx = database
        .begin_tenant_tx(org_id)
        .await
        .map_err(|error| format!("cannot publish: {error}"))?;
    let stored = ExecutionProfileRevisions::publish(
        tx.as_mut(),
        org_id,
        &NewRevision {
            team_key: team_key(team_id),
            revision: &normalized.revision,
            profile_name: name,
            schema_version: i64::from(normalized.document.schema_version),
            document: &normalized.canonical_json,
            published_by: principal,
        },
    )
    .await
    .map_err(|error| format!("cannot publish: {error}"))?;
    tx.commit().await.map_err(|error| format!("cannot publish: {error}"))?;
    Ok(stored)
}
