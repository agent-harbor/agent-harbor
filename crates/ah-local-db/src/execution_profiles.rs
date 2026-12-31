// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Published execution profile revisions and the bindings that pin them
//! (`specs/Execution-Profiles.md` § "Configuration and revisions"; campaign
//! milestone WA4; migration `20261013000001_execution_profiles`).
//!
//! A profile is configuration. Publishing it stores its normalized definition
//! as an **immutable**, content-addressed revision ([`ExecutionProfileRevisions::publish`]);
//! a durable binding pins one ([`ExecutionProfileRevisions::create_binding`]).
//! Editing the profile's configuration changes nothing here: the edit is a
//! draft until it is published and a binding is moved to it
//! ([`ExecutionProfileRevisions::activate`]), which appends a binding revision.
//! The published revision and every earlier binding revision stay as they
//! were; the database refuses to update or delete either (triggers), and the
//! hosted request role holds only SELECT and INSERT on them.
//!
//! Revisions and bindings belong to one organization and, within it, to one
//! team (`team_key`, `''` for the organization level). A binding revision can
//! only reference a revision of its binding's own organization and team (a
//! composite foreign key), so a team cannot pin another team's revision.
//!
//! Every function runs on a caller-owned connection, normally the caller's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]): on hosted
//! PostgreSQL these tables are under forced row-level security keyed by
//! `org_id`. Writes are issued before the reads that classify their outcome,
//! so a deferred SQLite transaction is a writer from its first statement (see
//! `TaskStore::update`).

use sqlx::Row;

use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// The team key of organization-level rows.
pub const ORG_LEVEL_TEAM_KEY: &str = "";

/// The kinds of consumer a binding belongs to.
pub const CONSUMER_KINDS: &[&str] = &[
    "trigger",
    "schedule",
    "delegated-agent",
    "persistent-agent",
    "conversation",
    "workflow",
];

/// A published revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedRevision {
    /// The owning team, or [`ORG_LEVEL_TEAM_KEY`].
    pub team_key: String,
    /// `sha256:` of the canonical JSON of `document`.
    pub revision: String,
    /// The profile name it was published from.
    pub profile_name: String,
    /// The profile schema version.
    pub schema_version: i64,
    /// The RFC 8785 canonical JSON of the normalized definition.
    pub document: String,
    /// Who published it first.
    pub published_by: String,
    /// When it was first published.
    pub published_at: String,
}

/// A revision to publish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRevision<'a> {
    /// The owning team, or [`ORG_LEVEL_TEAM_KEY`].
    pub team_key: &'a str,
    /// The content address of `document`.
    pub revision: &'a str,
    /// The profile name.
    pub profile_name: &'a str,
    /// The profile schema version.
    pub schema_version: i64,
    /// The canonical JSON.
    pub document: &'a str,
    /// The publishing principal.
    pub published_by: &'a str,
}

/// A binding and its current pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileBinding {
    /// The binding.
    pub binding_id: String,
    /// The owning team, or [`ORG_LEVEL_TEAM_KEY`].
    pub team_key: String,
    /// One of [`CONSUMER_KINDS`].
    pub consumer_kind: String,
    /// The consumer within its kind.
    pub consumer_id: String,
    /// The profile it binds, by name.
    pub profile_name: String,
    /// The current binding revision (the highest).
    pub binding_revision: i64,
    /// The published revision the current binding revision pins.
    pub profile_revision: String,
}

/// One binding revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingRevision {
    /// The binding revision number, from 1.
    pub binding_revision: i64,
    /// The published revision it pins.
    pub profile_revision: String,
    /// Who recorded it.
    pub recorded_by: String,
    /// When.
    pub recorded_at: String,
}

/// A binding to create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBinding<'a> {
    /// The binding.
    pub binding_id: &'a str,
    /// The owning team, or [`ORG_LEVEL_TEAM_KEY`].
    pub team_key: &'a str,
    /// One of [`CONSUMER_KINDS`].
    pub consumer_kind: &'a str,
    /// The consumer within its kind.
    pub consumer_id: &'a str,
    /// The profile it binds, by name.
    pub profile_name: &'a str,
    /// The published revision binding revision 1 pins.
    pub profile_revision: &'a str,
    /// The creating principal.
    pub created_by: &'a str,
}

/// Why an activation was not recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivationConflict {
    /// No such binding.
    UnknownBinding,
    /// Another writer moved the binding first; its current revision is given.
    Stale {
        /// The binding's current revision.
        current: i64,
    },
    /// The revision is not published for the binding's team.
    UnknownRevision,
}

/// The published revisions and bindings of one organization.
pub struct ExecutionProfileRevisions;

const REVISION_COLUMNS: &str =
    "team_key, revision, profile_name, schema_version, document, published_by, published_at";

impl ExecutionProfileRevisions {
    /// The newest revision of each profile, and every revision a binding pins
    /// now, of every organization and team: what a server names at its start.
    pub async fn newest_and_bound(pool: &sqlx::AnyPool) -> crate::Result<Vec<PublishedRevision>> {
        let sql = format!(
            "SELECT DISTINCT {REVISION_COLUMNS} FROM execution_profile_revisions p \
             WHERE NOT EXISTS (SELECT 1 FROM execution_profile_revisions n \
                 WHERE n.org_id = p.org_id AND n.team_key = p.team_key \
                   AND n.profile_name = p.profile_name AND n.published_at > p.published_at) \
             OR EXISTS (SELECT 1 FROM execution_profile_bindings b \
                 JOIN execution_profile_binding_revisions r \
                   ON r.org_id = b.org_id AND r.binding_id = b.binding_id \
                 WHERE b.org_id = p.org_id AND b.team_key = p.team_key \
                   AND r.profile_revision = p.revision \
                   AND r.binding_revision = (SELECT MAX(m.binding_revision) \
                       FROM execution_profile_binding_revisions m \
                       WHERE m.org_id = b.org_id AND m.binding_id = b.binding_id)) \
             ORDER BY profile_name, revision"
        );
        let rows = sqlx::query(&sql).fetch_all(pool).await?;
        rows.iter().map(Self::map_revision).collect()
    }

    fn map_revision(row: &sqlx::any::AnyRow) -> crate::Result<PublishedRevision> {
        Ok(PublishedRevision {
            team_key: row.try_get("team_key")?,
            revision: row.try_get("revision")?,
            profile_name: row.try_get("profile_name")?,
            schema_version: row.try_get("schema_version")?,
            document: row.try_get("document")?,
            published_by: row.try_get("published_by")?,
            published_at: row.try_get("published_at")?,
        })
    }

    /// Publish a revision: insert it unless that team already published the
    /// same content address. Returns the stored row (the earlier one, unchanged,
    /// when it existed) and whether this call stored it.
    pub async fn publish(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        new: &NewRevision<'_>,
    ) -> crate::Result<(PublishedRevision, bool)> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "INSERT INTO execution_profile_revisions \
               (org_id, team_key, revision, profile_name, schema_version, document, \
                published_by, published_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, team_key, revision) DO NOTHING",
        );
        let inserted = sqlx::query(&sql)
            .bind(org_id)
            .bind(new.team_key)
            .bind(new.revision)
            .bind(new.profile_name)
            .bind(new.schema_version)
            .bind(new.document)
            .bind(new.published_by)
            .bind(&now)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            == 1;
        let stored =
            Self::get(conn, org_id, new.team_key, new.revision).await?.ok_or_else(|| {
                crate::Error::generic(format!(
                    "published revision {} is not readable after its insert",
                    new.revision
                ))
            })?;
        if !inserted && stored.document != new.document {
            // Same address, different content: the address was not computed
            // from the content. Refused rather than returned as if published.
            return Err(crate::Error::generic(format!(
                "revision {} is already published with different content",
                new.revision
            )));
        }
        Ok((stored, inserted))
    }

    /// The revision `revision` of team `team_key`, if published.
    pub async fn get(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        team_key: &str,
        revision: &str,
    ) -> crate::Result<Option<PublishedRevision>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {REVISION_COLUMNS} FROM execution_profile_revisions \
                 WHERE org_id = ? AND team_key = ? AND revision = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(team_key)
            .bind(revision)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map_revision).transpose()
    }

    /// The revisions team `team_key` published from profile `name`, oldest
    /// first.
    pub async fn list_for_profile(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        team_key: &str,
        name: &str,
    ) -> crate::Result<Vec<PublishedRevision>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {REVISION_COLUMNS} FROM execution_profile_revisions \
                 WHERE org_id = ? AND team_key = ? AND profile_name = ? \
                 ORDER BY published_at, revision"
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(team_key)
            .bind(name)
            .fetch_all(&mut *conn)
            .await?;
        rows.iter().map(Self::map_revision).collect()
    }

    /// Create a binding pinned to a published revision (binding revision 1).
    /// The revision must be published for the binding's team.
    pub async fn create_binding(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        new: &NewBinding<'_>,
    ) -> crate::Result<ProfileBinding> {
        if !CONSUMER_KINDS.contains(&new.consumer_kind) {
            return Err(crate::Error::generic(format!(
                "{} is not a binding consumer kind",
                new.consumer_kind
            )));
        }
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "INSERT INTO execution_profile_bindings \
               (org_id, binding_id, team_key, consumer_kind, consumer_id, profile_name, \
                created_by, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(new.binding_id)
            .bind(new.team_key)
            .bind(new.consumer_kind)
            .bind(new.consumer_id)
            .bind(new.profile_name)
            .bind(new.created_by)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Self::insert_binding_revision(
            conn,
            org_id,
            new.binding_id,
            new.team_key,
            1,
            new.profile_revision,
            new.created_by,
            &now,
        )
        .await?;
        Self::binding(conn, org_id, new.binding_id)
            .await?
            .ok_or_else(|| crate::Error::generic("a created binding is not readable"))
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_binding_revision(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        binding_id: &str,
        team_key: &str,
        binding_revision: i64,
        profile_revision: &str,
        recorded_by: &str,
        now: &str,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "INSERT INTO execution_profile_binding_revisions \
               (org_id, binding_id, binding_revision, team_key, profile_revision, \
                recorded_by, recorded_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, binding_id, binding_revision) DO NOTHING",
        );
        let inserted = sqlx::query(&sql)
            .bind(org_id)
            .bind(binding_id)
            .bind(binding_revision)
            .bind(team_key)
            .bind(profile_revision)
            .bind(recorded_by)
            .bind(now)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        Ok(inserted == 1)
    }

    /// Move binding `binding_id` to `profile_revision`, as the writer that read
    /// binding revision `expected`: appends binding revision `expected + 1`.
    /// Earlier binding revisions are history and stay as they were.
    ///
    /// The insert is the statement that decides, and it is issued first: it
    /// appends only while `expected` is still the binding's latest revision
    /// and the revision is published for the binding's team, and the primary
    /// key refuses a second `expected + 1`, so of two writers that both read
    /// `expected` exactly one moves the binding. The outcome is classified by
    /// reads after it.
    pub async fn activate(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        binding_id: &str,
        expected: i64,
        profile_revision: &str,
        recorded_by: &str,
    ) -> crate::Result<Result<ProfileBinding, ActivationConflict>> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "INSERT INTO execution_profile_binding_revisions \
               (org_id, binding_id, binding_revision, team_key, profile_revision, \
                recorded_by, recorded_at) \
             SELECT b.org_id, b.binding_id, ?, b.team_key, ?, ?, ? \
             FROM execution_profile_bindings b \
             WHERE b.org_id = ? AND b.binding_id = ? \
               AND (SELECT MAX(r.binding_revision) FROM execution_profile_binding_revisions r \
                    WHERE r.org_id = b.org_id AND r.binding_id = b.binding_id) = ? \
               AND EXISTS (SELECT 1 FROM execution_profile_revisions p \
                    WHERE p.org_id = b.org_id AND p.team_key = b.team_key AND p.revision = ?) \
             ON CONFLICT (org_id, binding_id, binding_revision) DO NOTHING",
        );
        let inserted = sqlx::query(&sql)
            .bind(expected + 1)
            .bind(profile_revision)
            .bind(recorded_by)
            .bind(&now)
            .bind(org_id)
            .bind(binding_id)
            .bind(expected)
            .bind(profile_revision)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            == 1;
        let Some(binding) = Self::binding(conn, org_id, binding_id).await? else {
            return Ok(Err(ActivationConflict::UnknownBinding));
        };
        if inserted {
            return Ok(Ok(binding));
        }
        if Self::get(conn, org_id, &binding.team_key, profile_revision).await?.is_none() {
            return Ok(Err(ActivationConflict::UnknownRevision));
        }
        Ok(Err(ActivationConflict::Stale {
            current: binding.binding_revision,
        }))
    }

    /// Binding `binding_id` and its current pin.
    pub async fn binding(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        binding_id: &str,
    ) -> crate::Result<Option<ProfileBinding>> {
        let sql = portable_conn(
            conn,
            "SELECT b.binding_id, b.team_key, b.consumer_kind, b.consumer_id, b.profile_name, \
                    r.binding_revision, r.profile_revision \
             FROM execution_profile_bindings b \
             JOIN execution_profile_binding_revisions r \
               ON r.org_id = b.org_id AND r.binding_id = b.binding_id \
             WHERE b.org_id = ? AND b.binding_id = ? \
             ORDER BY r.binding_revision DESC \
             LIMIT 1",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(binding_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.map(|row| {
            Ok(ProfileBinding {
                binding_id: row.try_get("binding_id")?,
                team_key: row.try_get("team_key")?,
                consumer_kind: row.try_get("consumer_kind")?,
                consumer_id: row.try_get("consumer_id")?,
                profile_name: row.try_get("profile_name")?,
                binding_revision: row.try_get("binding_revision")?,
                profile_revision: row.try_get("profile_revision")?,
            })
        })
        .transpose()
    }

    /// Binding `binding_id`'s revisions, oldest first.
    pub async fn binding_history(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        binding_id: &str,
    ) -> crate::Result<Vec<BindingRevision>> {
        let sql = portable_conn(
            conn,
            "SELECT binding_revision, profile_revision, recorded_by, recorded_at \
             FROM execution_profile_binding_revisions \
             WHERE org_id = ? AND binding_id = ? \
             ORDER BY binding_revision",
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(binding_id).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| {
                Ok(BindingRevision {
                    binding_revision: row.try_get("binding_revision")?,
                    profile_revision: row.try_get("profile_revision")?,
                    recorded_by: row.try_get("recorded_by")?,
                    recorded_at: row.try_get("recorded_at")?,
                })
            })
            .collect()
    }
}
