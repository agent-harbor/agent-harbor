// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Delegated Agent Layer -- pending-draft persistence (Phase F.9).
//!
//! Backs the [Delegated-Agent-Layer §"Database schema"
//! delegated_agent_pending_drafts] table created in F.1.  Provides CRUD
//! for the **DraftForApproval** outbound workflow: an outbound the
//! agent produced is persisted here while a human approver decides
//! whether to send it, reject it, or edit-and-approve.
//!
//! The store extends [`crate::DelegatedAgentsStore`]; see
//! [`crate::delegated_agents`] for the rest of the surface.
//!
//! [Delegated-Agent-Layer §"Database schema" delegated_agent_pending_drafts]:
//! ../../../../specs/Delegated-Agent-Layer.md

use ah_domain_types::delegated_agent::{ContentFormat, OutboundKind};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::delegated_agents::DelegatedAgentsStore;
use crate::{Error, Result};

// ---------------------------------------------------------------------
// Public data types
// ---------------------------------------------------------------------

/// One file or media object attached to a pending draft.
///
/// Mirrors `ah_delegated_agent_session::outbound::Attachment` but is
/// duplicated here so this store has no dependency on the
/// session crate; the REST handler maps between the two with a trivial
/// field-for-field copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftAttachment {
    /// Adapter-relative reference understood by the AMPA install's
    /// upload pipeline.
    pub source: String,
    /// IANA media type.
    pub mime_type: String,
    /// Optional accessibility / alt-text caption.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt_text: Option<String>,
}

/// Approver decision recorded on a draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftDecision {
    /// Approve and send unchanged.
    Approve,
    /// Reject with a reason; the agent receives the reason as a tool
    /// result.
    Reject,
    /// Approve with edits; `edited_body` is sent instead of the
    /// original `body`.
    EditAndApprove,
}

impl DraftDecision {
    /// Stable lower-snake string used in the DB column
    /// `delegated_agent_pending_drafts.decision`.
    pub fn as_db_str(self) -> &'static str {
        match self {
            DraftDecision::Approve => "approve",
            DraftDecision::Reject => "reject",
            DraftDecision::EditAndApprove => "edit_and_approve",
        }
    }

    /// Reverse of [`Self::as_db_str`].  The DB column also carries a
    /// sentinel `"expired"` value for drafts that lapsed without a
    /// decision; that maps to [`DraftStatus::Expired`] (see
    /// [`DraftStatus::from_db_decision`]) and is *not* a valid
    /// `DraftDecision`.
    pub fn from_db_str(s: &str) -> Option<Self> {
        Some(match s {
            "approve" => DraftDecision::Approve,
            "reject" => DraftDecision::Reject,
            "edit_and_approve" => DraftDecision::EditAndApprove,
            _ => return None,
        })
    }
}

/// Status filter for [`ListDraftsFilter`].  Maps to the DB column shape
/// of the `decision` column:
///
/// * `Pending`  -> `decision IS NULL`
/// * `Decided`  -> `decision IN ('approve','reject','edit_and_approve')`
/// * `Expired`  -> `decision = 'expired'`
///
/// The migration permits any string in the `decision` column; this
/// store treats `"expired"` as the sentinel for the expiry case (set
/// by [`DelegatedAgentsStore::expire_drafts_past_deadline`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftStatus {
    /// `decision IS NULL` — awaiting an approver.
    Pending,
    /// `decision IS NOT NULL AND decision != 'expired'` — an approver
    /// has decided.
    Decided,
    /// `decision = 'expired'` — the approval window lapsed.
    Expired,
}

impl DraftStatus {
    /// Compute the status for a draft row.  `None` corresponds to
    /// `Pending`; the sentinel `"expired"` maps to `Expired`; anything
    /// else maps to `Decided`.
    pub fn from_db_decision(decision: Option<&str>) -> Self {
        match decision {
            None => DraftStatus::Pending,
            Some("expired") => DraftStatus::Expired,
            Some(_) => DraftStatus::Decided,
        }
    }
}

/// One row of `delegated_agent_pending_drafts` decoded into its
/// domain shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDraft {
    pub id: String,
    pub delegated_agent_id: String,
    /// Owning session id.  Persisted as nullable in the schema so a
    /// session that terminated before approval can still surface the
    /// row in the operator inbox; F.9 always populates it.
    pub session_id: String,
    pub scope_key: String,
    pub target_install_id: String,
    pub target_reference: serde_json::Value,
    pub kind: OutboundKind,
    pub body: String,
    pub body_format: ContentFormat,
    pub rendering_hints: serde_json::Value,
    pub attachments: Vec<DraftAttachment>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Correlation id used to wake the awaiter in Phase A's notification
    /// router when the approver responds via REST.  Same value is set
    /// as `correlation_id` on the published Notification row.
    pub correlated_notification_id: String,
    /// Approver decision; `None` while pending.  Sentinel `"expired"`
    /// is decoded as `None` plus `status = Expired`; see
    /// [`Self::status`].
    pub decision: Option<DraftDecision>,
    pub decision_by: Option<String>,
    pub decision_at: Option<DateTime<Utc>>,
    pub edited_body: Option<String>,
    pub reject_reason: Option<String>,
    /// Computed view of the row's status.  Carried alongside
    /// [`Self::decision`] because the DB column also encodes the
    /// `"expired"` sentinel which is NOT a valid `DraftDecision`.
    pub status: DraftStatus,
    /// Owning tenant.  Sourced via JOIN through `delegated_agents` at
    /// read time -- the pending-drafts table itself does not carry a
    /// `org_id` column.  Used by the REST layer to guard cross-
    /// tenant queries.
    pub org_id: String,
    /// F.10: timestamp the adapter committed the send; `None` until
    /// `mark_draft_sent` runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<DateTime<Utc>>,
    /// F.10: adapter-assigned platform-side message id (status id,
    /// toot id, slack ts, ...); `None` until `mark_draft_sent` runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_message_id: Option<String>,
    /// F.10: adapter-specific receipt fields preserved for audit + UI;
    /// `None` until `mark_draft_sent` runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_extras: Option<serde_json::Value>,
}

/// Insert parameters for a new pending draft.  Server-managed fields
/// (`id`, `decision*`, `edited_body`, `reject_reason`, `status`,
/// `org_id`) are not in this struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewPendingDraft {
    pub delegated_agent_id: String,
    pub session_id: String,
    pub scope_key: String,
    pub target_install_id: String,
    pub target_reference: serde_json::Value,
    pub kind: OutboundKind,
    pub body: String,
    pub body_format: ContentFormat,
    #[serde(default)]
    pub rendering_hints: serde_json::Value,
    #[serde(default)]
    pub attachments: Vec<DraftAttachment>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub correlated_notification_id: String,
}

/// Filter for [`DelegatedAgentsStore::list_drafts`].  All fields are
/// AND-combined.
#[derive(Debug, Clone)]
pub struct ListDraftsFilter {
    /// Required -- every read is scoped to one agent.
    pub delegated_agent_id: String,
    /// Required tenant scope.  The REST layer carries this in via the
    /// tenant context.
    pub org_id: String,
    /// Optional status filter; absent means "no status filter".
    pub status: Option<DraftStatus>,
    /// Page size.  Clamped to `[1, DRAFTS_MAX_LIMIT]`; defaults to
    /// `DRAFTS_DEFAULT_LIMIT` when zero.
    pub limit: u32,
}

/// Default page size for [`DelegatedAgentsStore::list_drafts`] when the
/// caller does not supply a `limit`.
pub const DRAFTS_DEFAULT_LIMIT: u32 = 50;

/// Maximum page size for [`DelegatedAgentsStore::list_drafts`].
pub const DRAFTS_MAX_LIMIT: u32 = 500;

// ---------------------------------------------------------------------
// DelegatedAgentsStore extension
// ---------------------------------------------------------------------

impl<'a> DelegatedAgentsStore<'a> {
    /// Insert a new pending-draft row.  Returns the persisted shape
    /// (with `decision = None`, `status = Pending`).
    pub async fn create_draft(&self, draft: &NewPendingDraft) -> Result<PendingDraft> {
        let id = uuid::Uuid::now_v7().to_string();

        let target_reference = serde_json::to_vec(&draft.target_reference)?;
        let rendering_hints = serde_json::to_vec(&draft.rendering_hints)?;
        let attachments = serde_json::to_vec(&draft.attachments)?;

        sqlx::query(
            &crate::dialect::portable(
                self.pool(),
                r#"
            INSERT INTO delegated_agent_pending_drafts (
                id, delegated_agent_id, session_id, scope_key,
                target_install_id, target_reference, kind, body, body_format,
                rendering_hints, attachments,
                created_at, expires_at, correlated_notification_id, org_id
            ) VALUES (
                ?, ?, ?, ?,
                ?, ?, ?, ?, ?,
                ?, ?,
                ?, ?, ?,
                COALESCE((SELECT org_id FROM delegated_agents WHERE id = ?), '')
            )
            "#,
            )
            .await?,
        )
        .bind(&id)
        .bind(&draft.delegated_agent_id)
        .bind(&draft.session_id)
        .bind(&draft.scope_key)
        .bind(&draft.target_install_id)
        .bind(&target_reference)
        .bind(outbound_kind_db_str(draft.kind))
        .bind(&draft.body)
        .bind(content_format_db_str(draft.body_format))
        .bind(&rendering_hints)
        .bind(&attachments)
        .bind(draft.created_at.to_rfc3339())
        .bind(draft.expires_at.to_rfc3339())
        .bind(&draft.correlated_notification_id)
        .bind(&draft.delegated_agent_id)
        .execute(self.pool())
        .await?;

        // Read back via the JOIN so we get org_id populated and any
        // server-side defaults applied uniformly with the read path.
        self.get_draft_unchecked(&id)
            .await?
            .ok_or_else(|| Error::generic("pending draft missing right after insert"))
    }

    /// Fetch a pending draft by id.  Returns `None` when the row does
    /// not exist or belongs to a different tenant.
    pub async fn get_draft(&self, id: &str, org_id: &str) -> Result<Option<PendingDraft>> {
        if org_id.is_empty() {
            return Err(Error::generic(
                "org_id must be non-empty; refusing cross-tenant query",
            ));
        }
        match self.get_draft_unchecked(id).await? {
            Some(d) if d.org_id == org_id => Ok(Some(d)),
            _ => Ok(None),
        }
    }

    /// Tenant-unchecked read -- used internally + by the expirer.
    /// Public callers should use [`Self::get_draft`].
    async fn get_draft_unchecked(&self, id: &str) -> Result<Option<PendingDraft>> {
        let row = sqlx::query(&crate::dialect::portable(self.pool(), SELECT_DRAFT_SQL).await?)
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        match row {
            Some(r) => Ok(Some(map_draft_row(&r)?)),
            None => Ok(None),
        }
    }

    /// List drafts for an agent matching the filter.  Results are
    /// ordered by `created_at ASC, id ASC` for stable pagination.
    pub async fn list_drafts(&self, filter: &ListDraftsFilter) -> Result<Vec<PendingDraft>> {
        if filter.org_id.is_empty() {
            return Err(Error::generic(
                "org_id must be non-empty; refusing cross-tenant query",
            ));
        }
        let limit = clamp_limit(filter.limit);

        let mut sql = String::from(
            r#"
            SELECT d.id, d.delegated_agent_id, d.session_id, d.scope_key,
                   d.target_install_id, d.target_reference, d.kind, d.body, d.body_format,
                   d.rendering_hints, d.attachments,
                   d.created_at, d.expires_at, d.correlated_notification_id,
                   d.decision, d.decision_by, d.decision_at, d.edited_body, d.reject_reason,
                   d.sent_at, d.platform_message_id, d.adapter_extras,
                   a.org_id AS org_id
            FROM delegated_agent_pending_drafts d
            JOIN delegated_agents a ON a.id = d.delegated_agent_id
            WHERE d.delegated_agent_id = ?
              AND a.org_id = ?
            "#,
        );
        match filter.status {
            Some(DraftStatus::Pending) => sql.push_str(" AND d.decision IS NULL"),
            Some(DraftStatus::Decided) => sql.push_str(
                " AND d.decision IS NOT NULL \
                  AND d.decision IN ('approve','reject','edit_and_approve')",
            ),
            Some(DraftStatus::Expired) => sql.push_str(" AND d.decision = 'expired'"),
            None => {}
        }
        sql.push_str(" ORDER BY d.created_at ASC, d.id ASC LIMIT ?");

        let rows = sqlx::query(&crate::dialect::portable(self.pool(), &sql).await?)
            .bind(&filter.delegated_agent_id)
            .bind(&filter.org_id)
            .bind(limit as i64)
            .fetch_all(self.pool())
            .await?;
        rows.iter().map(map_draft_row).collect()
    }

    /// Record an approver decision on a draft.  Returns the updated
    /// row.  Errors when the row does not exist, belongs to a
    /// different tenant, or is already in a terminal state.
    pub async fn record_decision(
        &self,
        draft_id: &str,
        org_id: &str,
        decision: DraftDecision,
        decision_by: &str,
        edited_body: Option<&str>,
        reject_reason: Option<&str>,
    ) -> Result<PendingDraft> {
        if org_id.is_empty() {
            return Err(Error::generic(
                "org_id must be non-empty; refusing cross-tenant query",
            ));
        }

        // Tenant + existence guard.  We deliberately do this read-then-
        // write under a single transaction so a concurrent decision on
        // the same draft is rejected via the `decision IS NULL` guard
        // in the UPDATE clause.
        let existing = match self.get_draft(draft_id, org_id).await? {
            Some(d) => d,
            None => {
                return Err(Error::generic(format!(
                    "pending draft {draft_id} not found in tenant"
                )));
            }
        };
        if existing.status != DraftStatus::Pending {
            return Err(Error::generic(format!(
                "pending draft {draft_id} is not pending; current status = {:?}",
                existing.status
            )));
        }

        let now = Utc::now();
        // Edited body is only meaningful for EditAndApprove; reject_reason
        // is only meaningful for Reject.  We persist whatever the caller
        // supplied so the audit trail captures the operator's intent
        // (e.g. an approve with a comment); the REST layer enforces the
        // contract.
        let result = sqlx::query(
            &crate::dialect::portable(
                self.pool(),
                r#"
            UPDATE delegated_agent_pending_drafts
            SET decision = ?,
                decision_by = ?,
                decision_at = ?,
                edited_body = ?,
                reject_reason = ?
            WHERE id = ?
              AND decision IS NULL
            "#,
            )
            .await?,
        )
        .bind(decision.as_db_str())
        .bind(decision_by)
        .bind(now.to_rfc3339())
        .bind(edited_body)
        .bind(reject_reason)
        .bind(draft_id)
        .execute(self.pool())
        .await?;

        if result.rows_affected() == 0 {
            return Err(Error::generic(format!(
                "pending draft {draft_id} concurrent decision lost the race"
            )));
        }

        self.get_draft(draft_id, org_id)
            .await?
            .ok_or_else(|| Error::generic("pending draft disappeared mid-decision"))
    }

    /// Record the adapter receipt on a draft (F.10 send-on-approve).
    ///
    /// The caller invokes this after `record_decision` flipped the draft
    /// to `Decided` and the outbound dispatcher's `send_for_draft`
    /// returned `Ok` from the AMPA install transport.  Persists the
    /// `sent_at`, `platform_message_id`, and `adapter_extras` columns so
    /// log readers can correlate the draft to the platform-side message.
    ///
    /// Errors when the draft does not exist or belongs to a different
    /// tenant.  Idempotent only insofar as a second call overwrites the
    /// previous receipt -- the dispatcher is responsible for never
    /// invoking `send_for_draft` twice; concurrent races are caught at
    /// the dispatcher layer, not at this column.
    pub async fn mark_draft_sent(
        &self,
        draft_id: &str,
        org_id: &str,
        sent_at: DateTime<Utc>,
        platform_message_id: &str,
        adapter_extras: &serde_json::Value,
    ) -> Result<PendingDraft> {
        if org_id.is_empty() {
            return Err(Error::generic(
                "org_id must be non-empty; refusing cross-tenant query",
            ));
        }
        // Tenant + existence guard before the UPDATE.  Cross-tenant
        // attempts surface as `not found` so the existence of the row
        // is not disclosed.
        let _ = match self.get_draft(draft_id, org_id).await? {
            Some(d) => d,
            None => {
                return Err(Error::generic(format!(
                    "pending draft {draft_id} not found in tenant"
                )));
            }
        };
        let adapter_extras_bytes = serde_json::to_vec(adapter_extras)?;
        let result = sqlx::query(
            &crate::dialect::portable(
                self.pool(),
                r#"
            UPDATE delegated_agent_pending_drafts
            SET sent_at = ?,
                platform_message_id = ?,
                adapter_extras = ?
            WHERE id = ?
            "#,
            )
            .await?,
        )
        .bind(sent_at.to_rfc3339())
        .bind(platform_message_id)
        .bind(&adapter_extras_bytes)
        .bind(draft_id)
        .execute(self.pool())
        .await?;

        if result.rows_affected() == 0 {
            return Err(Error::generic(format!(
                "pending draft {draft_id} disappeared during mark-sent"
            )));
        }

        self.get_draft(draft_id, org_id)
            .await?
            .ok_or_else(|| Error::generic("pending draft disappeared mid-mark-sent"))
    }

    /// Transition every pending draft whose `expires_at < now` to the
    /// `Expired` sentinel.  Returns the number of rows transitioned.
    pub async fn expire_drafts_past_deadline(&self, now: DateTime<Utc>) -> Result<u32> {
        let result = sqlx::query(
            &crate::dialect::portable(
                self.pool(),
                r#"
            UPDATE delegated_agent_pending_drafts
            SET decision = 'expired',
                decision_at = ?
            WHERE decision IS NULL
              AND expires_at < ?
            "#,
            )
            .await?,
        )
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(self.pool())
        .await?;
        Ok(u32::try_from(result.rows_affected()).unwrap_or(u32::MAX))
    }
}

// ---------------------------------------------------------------------
// Row decoding
// ---------------------------------------------------------------------

const SELECT_DRAFT_SQL: &str = r#"
    SELECT d.id, d.delegated_agent_id, d.session_id, d.scope_key,
           d.target_install_id, d.target_reference, d.kind, d.body, d.body_format,
           d.rendering_hints, d.attachments,
           d.created_at, d.expires_at, d.correlated_notification_id,
           d.decision, d.decision_by, d.decision_at, d.edited_body, d.reject_reason,
           d.sent_at, d.platform_message_id, d.adapter_extras,
           a.org_id AS org_id
    FROM delegated_agent_pending_drafts d
    JOIN delegated_agents a ON a.id = d.delegated_agent_id
    WHERE d.id = ?
"#;

fn map_draft_row(row: &sqlx::any::AnyRow) -> Result<PendingDraft> {
    let id: String = row.try_get("id")?;
    let delegated_agent_id: String = row.try_get("delegated_agent_id")?;
    let session_id: Option<String> = row.try_get("session_id")?;
    let scope_key: String = row.try_get("scope_key")?;
    let target_install_id: String = row.try_get("target_install_id")?;
    let target_reference_bytes: Vec<u8> = row.try_get("target_reference")?;
    let kind_str: String = row.try_get("kind")?;
    let body: String = row.try_get("body")?;
    let body_format_str: String = row.try_get("body_format")?;
    let rendering_hints_bytes: Option<Vec<u8>> = row.try_get("rendering_hints").ok();
    let attachments_bytes: Option<Vec<u8>> = row.try_get("attachments").ok();
    let created_at: String = row.try_get("created_at")?;
    let expires_at: String = row.try_get("expires_at")?;
    let correlated_notification_id: String = row.try_get("correlated_notification_id")?;
    let decision_str: Option<String> = row.try_get("decision")?;
    let decision_by: Option<String> = row.try_get("decision_by")?;
    let decision_at_str: Option<String> = row.try_get("decision_at")?;
    let edited_body: Option<String> = row.try_get("edited_body")?;
    let reject_reason: Option<String> = row.try_get("reject_reason")?;
    let sent_at_str: Option<String> = row.try_get("sent_at").ok().flatten();
    let platform_message_id: Option<String> = row.try_get("platform_message_id").ok().flatten();
    let adapter_extras_bytes: Option<Vec<u8>> = row.try_get("adapter_extras").ok().flatten();
    let org_id: String = row.try_get("org_id")?;

    let kind = outbound_kind_from_db_str(&kind_str).ok_or_else(|| {
        Error::generic(format!("invalid outbound kind in draft row: {kind_str:?}"))
    })?;
    let body_format = content_format_from_db_str(&body_format_str).ok_or_else(|| {
        Error::generic(format!(
            "invalid body_format in draft row: {body_format_str:?}"
        ))
    })?;

    let target_reference: serde_json::Value = serde_json::from_slice(&target_reference_bytes)
        .map_err(|e| Error::generic(format!("invalid JSON in target_reference: {e}")))?;
    let rendering_hints = match rendering_hints_bytes {
        Some(b) if !b.is_empty() => serde_json::from_slice(&b)
            .map_err(|e| Error::generic(format!("invalid JSON in rendering_hints: {e}")))?,
        _ => serde_json::Value::Null,
    };
    let attachments: Vec<DraftAttachment> = match attachments_bytes {
        Some(b) if !b.is_empty() => serde_json::from_slice(&b)
            .map_err(|e| Error::generic(format!("invalid JSON in attachments: {e}")))?,
        _ => Vec::new(),
    };

    let status = DraftStatus::from_db_decision(decision_str.as_deref());
    let decision = match (status, decision_str.as_deref()) {
        (DraftStatus::Decided, Some(s)) => DraftDecision::from_db_str(s),
        _ => None,
    };
    let decision_at = match decision_at_str {
        Some(s) => Some(parse_rfc3339(&s)?),
        None => None,
    };
    let sent_at = match sent_at_str {
        Some(s) => Some(parse_rfc3339(&s)?),
        None => None,
    };
    let adapter_extras = match adapter_extras_bytes {
        Some(b) if !b.is_empty() => Some(
            serde_json::from_slice::<serde_json::Value>(&b)
                .map_err(|e| Error::generic(format!("invalid JSON in adapter_extras: {e}")))?,
        ),
        _ => None,
    };

    Ok(PendingDraft {
        id,
        delegated_agent_id,
        // F.9 always populates session_id; defensively map a NULL to an
        // empty string so decoding a legacy row never panics.
        session_id: session_id.unwrap_or_default(),
        scope_key,
        target_install_id,
        target_reference,
        kind,
        body,
        body_format,
        rendering_hints,
        attachments,
        created_at: parse_rfc3339(&created_at)?,
        expires_at: parse_rfc3339(&expires_at)?,
        correlated_notification_id,
        decision,
        decision_by,
        decision_at,
        edited_body,
        reject_reason,
        status,
        org_id,
        sent_at,
        platform_message_id,
        adapter_extras,
    })
}

fn outbound_kind_db_str(k: OutboundKind) -> &'static str {
    match k {
        OutboundKind::Post => "post",
        OutboundKind::Reply => "reply",
        OutboundKind::Mention => "mention",
        OutboundKind::Reaction => "reaction",
        OutboundKind::Boost => "boost",
        OutboundKind::Like => "like",
        OutboundKind::Follow => "follow",
        OutboundKind::Vote => "vote",
        OutboundKind::Edit => "edit",
        OutboundKind::Delete => "delete",
    }
}

fn outbound_kind_from_db_str(s: &str) -> Option<OutboundKind> {
    Some(match s {
        "post" => OutboundKind::Post,
        "reply" => OutboundKind::Reply,
        "mention" => OutboundKind::Mention,
        "reaction" => OutboundKind::Reaction,
        "boost" => OutboundKind::Boost,
        "like" => OutboundKind::Like,
        "follow" => OutboundKind::Follow,
        "vote" => OutboundKind::Vote,
        "edit" => OutboundKind::Edit,
        "delete" => OutboundKind::Delete,
        _ => return None,
    })
}

fn content_format_db_str(f: ContentFormat) -> &'static str {
    match f {
        ContentFormat::PlainText => "plain_text",
        ContentFormat::Markdown => "markdown",
        ContentFormat::Yaml => "yaml",
        ContentFormat::Json => "json",
        ContentFormat::Toml => "toml",
    }
}

fn content_format_from_db_str(s: &str) -> Option<ContentFormat> {
    Some(match s {
        "plain_text" => ContentFormat::PlainText,
        "markdown" => ContentFormat::Markdown,
        "yaml" => ContentFormat::Yaml,
        "json" => ContentFormat::Json,
        "toml" => ContentFormat::Toml,
        _ => return None,
    })
}

fn parse_rfc3339(s: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|t| t.with_timezone(&Utc))
        .map_err(|e| Error::generic(format!("invalid RFC3339 timestamp {s:?}: {e}")))
}

fn clamp_limit(requested: u32) -> u32 {
    if requested == 0 {
        DRAFTS_DEFAULT_LIMIT
    } else if requested > DRAFTS_MAX_LIMIT {
        DRAFTS_MAX_LIMIT
    } else {
        requested
    }
}

// ---------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delegated_agents::{NewDelegatedAgent, NewDelegatedAgentSession};
    use crate::{Database, PoolConfig};
    use ah_domain_types::delegated_agent::{
        AuditLogLevel, DelegatedAgentStatus, EngagementFilter, OutboundPolicy, SelfReflectionScope,
        SessionScope, SessionState,
    };
    use std::collections::BTreeMap;

    /// Create a session row anchored to `agent_id` so the FK from
    /// `delegated_agent_pending_drafts.session_id` does not violate.
    async fn make_session(store: &DelegatedAgentsStore<'_>, agent_id: &str) -> String {
        let now = Utc::now();
        let s = store
            .create_session(&NewDelegatedAgentSession {
                delegated_agent_id: agent_id.to_string(),
                scope_key: "thread:1".to_string(),
                sandbox_handle: b"sb".to_vec(),
                workspace_path: "/tmp/ws".to_string(),
                executor_id: "exec-1".to_string(),
                started_at: now,
                last_activity_at: now,
                expires_at: now + chrono::Duration::seconds(3600),
                message_count: 0,
                state: SessionState::Active,
            })
            .await
            .expect("create session");
        s.id
    }

    async fn fresh_db() -> (Database, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("create tempdir");
        let path = dir.path().join("pending_drafts.sqlite");
        let url = format!("sqlite:{}", path.display());
        let db = Database::open(&url, &PoolConfig::default())
            .await
            .expect("open sqlite database");
        (db, dir)
    }

    const TENANT_A: &str = "00000000-0000-0000-0000-00000000000a";
    const TENANT_B: &str = "00000000-0000-0000-0000-00000000000b";

    fn sample_new_agent(org_id: &str) -> NewDelegatedAgent {
        NewDelegatedAgent {
            org_id: org_id.to_string(),
            workspace_id: "ws".into(),
            name: "agent".into(),
            purpose: "test".into(),
            created_by_ah_user_id: "user-1".into(),
            status: DelegatedAgentStatus::Active,
            sandbox_profile_id: "profile-1".into(),
            workspace_template_id: "tpl-1".into(),
            session_scope: SessionScope::Thread,
            session_ttl_secs: 3600,
            session_max_messages: 30,
            session_max_concurrent: 5,
            ampa_adapter_installs: vec!["install-1".into()],
            custom_tools_per_adapter: BTreeMap::new(),
            network_agnostic_tools: vec![],
            external_mcp_tools: vec![],
            self_reflection_tool_enabled: false,
            self_reflection_scope: SelfReflectionScope::OwnActivity,
            self_reflection_max_lookback_days: 30,
            feeds: vec![],
            mention_triggers: vec![],
            follow_list: vec![],
            rate_inbound_per_hour: 100,
            engagement_filter: EngagementFilter::default(),
            outbound_policy: OutboundPolicy::DraftForApproval {
                approver_user_ids: vec!["user-1".into()],
                approval_timeout_secs: 3600,
            },
            output_filters: vec![],
            rate_outbound_per_hour: 10,
            rate_outbound_per_day: 50,
            rate_outbound_per_target_per_day: 3,
            cost_budget_per_month_usd: 50.0,
            display_name: "Test Agent".into(),
            avatar_url: None,
            bio: None,
            cannot_impersonate: vec![],
            audit_log_level: AuditLogLevel::Summary,
            audit_retention_days: 30,
            allow_lower_tier_sandbox: false,
            allow_wildcard_egress: false,
        }
    }

    fn sample_new_draft(
        agent_id: &str,
        session_id: &str,
        kind: OutboundKind,
        body: &str,
        expires_at: DateTime<Utc>,
    ) -> NewPendingDraft {
        NewPendingDraft {
            delegated_agent_id: agent_id.into(),
            session_id: session_id.into(),
            scope_key: "thread:1".into(),
            target_install_id: "install-1".into(),
            target_reference: serde_json::json!({"thread_id": "th-1"}),
            kind,
            body: body.into(),
            body_format: ContentFormat::Markdown,
            rendering_hints: serde_json::json!({"display_name": "Test"}),
            attachments: vec![DraftAttachment {
                source: "blob://x".into(),
                mime_type: "image/png".into(),
                alt_text: Some("a".into()),
            }],
            created_at: Utc::now(),
            expires_at,
            correlated_notification_id: format!("notif-{}", uuid::Uuid::now_v7()),
        }
    }

    #[tokio::test]
    async fn create_and_get_draft_round_trip() {
        let (db, _dir) = fresh_db().await;
        let store = DelegatedAgentsStore::new(db.pool());
        let agent = store.create_agent(&sample_new_agent(TENANT_A)).await.unwrap();
        let session_id = make_session(&store, &agent.id).await;

        let new_draft = sample_new_draft(
            &agent.id,
            &session_id,
            OutboundKind::Post,
            "hello",
            Utc::now() + chrono::Duration::seconds(3600),
        );
        let created = store.create_draft(&new_draft).await.unwrap();
        assert_eq!(created.delegated_agent_id, agent.id);
        assert_eq!(created.body, "hello");
        assert_eq!(created.kind, OutboundKind::Post);
        assert_eq!(created.status, DraftStatus::Pending);
        assert!(created.decision.is_none());
        assert_eq!(created.org_id, TENANT_A);
        assert_eq!(created.attachments.len(), 1);

        let fetched = store.get_draft(&created.id, TENANT_A).await.unwrap().expect("present");
        assert_eq!(fetched, created);
    }

    #[tokio::test]
    async fn draft_get_returns_404_for_unknown_id() {
        let (db, _dir) = fresh_db().await;
        let store = DelegatedAgentsStore::new(db.pool());
        let res = store.get_draft("does-not-exist", TENANT_A).await.unwrap();
        assert!(res.is_none());
    }

    #[tokio::test]
    async fn draft_decision_via_store_tenant_isolated() {
        let (db, _dir) = fresh_db().await;
        let store = DelegatedAgentsStore::new(db.pool());
        let agent_a = store.create_agent(&sample_new_agent(TENANT_A)).await.unwrap();
        let _ = store.create_agent(&sample_new_agent(TENANT_B)).await.unwrap();
        let session_id = make_session(&store, &agent_a.id).await;

        let draft = store
            .create_draft(&sample_new_draft(
                &agent_a.id,
                &session_id,
                OutboundKind::Post,
                "hi",
                Utc::now() + chrono::Duration::seconds(3600),
            ))
            .await
            .unwrap();

        // Tenant B cannot see the draft.
        assert!(store.get_draft(&draft.id, TENANT_B).await.unwrap().is_none());

        // Tenant B cannot decide on the draft.
        let err = store
            .record_decision(
                &draft.id,
                TENANT_B,
                DraftDecision::Approve,
                "user-evil",
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("not found"),
            "cross-tenant decide should report not-found; got {err}"
        );

        // Original tenant CAN decide.
        let updated = store
            .record_decision(
                &draft.id,
                TENANT_A,
                DraftDecision::Approve,
                "user-1",
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(updated.decision, Some(DraftDecision::Approve));
        assert_eq!(updated.status, DraftStatus::Decided);
        assert_eq!(updated.decision_by.as_deref(), Some("user-1"));
        assert!(updated.decision_at.is_some());
    }

    #[tokio::test]
    async fn draft_list_filtered_by_status() {
        let (db, _dir) = fresh_db().await;
        let store = DelegatedAgentsStore::new(db.pool());
        let agent = store.create_agent(&sample_new_agent(TENANT_A)).await.unwrap();
        let session_id = make_session(&store, &agent.id).await;

        // Pending draft.
        let pending = store
            .create_draft(&sample_new_draft(
                &agent.id,
                &session_id,
                OutboundKind::Post,
                "p",
                Utc::now() + chrono::Duration::seconds(3600),
            ))
            .await
            .unwrap();
        // Decided draft (approve).
        let to_decide = store
            .create_draft(&sample_new_draft(
                &agent.id,
                &session_id,
                OutboundKind::Post,
                "d",
                Utc::now() + chrono::Duration::seconds(3600),
            ))
            .await
            .unwrap();
        let decided = store
            .record_decision(
                &to_decide.id,
                TENANT_A,
                DraftDecision::Approve,
                "user-1",
                None,
                None,
            )
            .await
            .unwrap();
        // Expired draft.
        let to_expire = store
            .create_draft(&sample_new_draft(
                &agent.id,
                &session_id,
                OutboundKind::Post,
                "e",
                Utc::now() - chrono::Duration::seconds(1),
            ))
            .await
            .unwrap();
        let n_expired = store.expire_drafts_past_deadline(Utc::now()).await.unwrap();
        assert_eq!(n_expired, 1);

        // Pending filter.
        let pending_list = store
            .list_drafts(&ListDraftsFilter {
                delegated_agent_id: agent.id.clone(),
                org_id: TENANT_A.into(),
                status: Some(DraftStatus::Pending),
                limit: 0,
            })
            .await
            .unwrap();
        assert_eq!(pending_list.len(), 1);
        assert_eq!(pending_list[0].id, pending.id);

        // Decided filter.
        let decided_list = store
            .list_drafts(&ListDraftsFilter {
                delegated_agent_id: agent.id.clone(),
                org_id: TENANT_A.into(),
                status: Some(DraftStatus::Decided),
                limit: 0,
            })
            .await
            .unwrap();
        assert_eq!(decided_list.len(), 1);
        assert_eq!(decided_list[0].id, decided.id);

        // Expired filter.
        let expired_list = store
            .list_drafts(&ListDraftsFilter {
                delegated_agent_id: agent.id.clone(),
                org_id: TENANT_A.into(),
                status: Some(DraftStatus::Expired),
                limit: 0,
            })
            .await
            .unwrap();
        assert_eq!(expired_list.len(), 1);
        assert_eq!(expired_list[0].id, to_expire.id);
        assert_eq!(expired_list[0].status, DraftStatus::Expired);

        // No status filter -> all three.
        let all = store
            .list_drafts(&ListDraftsFilter {
                delegated_agent_id: agent.id,
                org_id: TENANT_A.into(),
                status: None,
                limit: 0,
            })
            .await
            .unwrap();
        assert_eq!(all.len(), 3);
    }

    #[tokio::test]
    async fn draft_expiration_marks_past_deadline() {
        let (db, _dir) = fresh_db().await;
        let store = DelegatedAgentsStore::new(db.pool());
        let agent = store.create_agent(&sample_new_agent(TENANT_A)).await.unwrap();
        let session_id = make_session(&store, &agent.id).await;

        // Two pending drafts: one expired, one fresh.
        let expired = store
            .create_draft(&sample_new_draft(
                &agent.id,
                &session_id,
                OutboundKind::Post,
                "old",
                Utc::now() - chrono::Duration::seconds(10),
            ))
            .await
            .unwrap();
        let fresh = store
            .create_draft(&sample_new_draft(
                &agent.id,
                &session_id,
                OutboundKind::Post,
                "new",
                Utc::now() + chrono::Duration::seconds(3600),
            ))
            .await
            .unwrap();

        let n = store.expire_drafts_past_deadline(Utc::now()).await.unwrap();
        assert_eq!(n, 1);

        let expired_row = store.get_draft(&expired.id, TENANT_A).await.unwrap().expect("present");
        assert_eq!(expired_row.status, DraftStatus::Expired);
        assert!(expired_row.decision_at.is_some());

        let fresh_row = store.get_draft(&fresh.id, TENANT_A).await.unwrap().expect("present");
        assert_eq!(fresh_row.status, DraftStatus::Pending);
    }

    #[tokio::test]
    async fn cannot_decide_already_decided_draft() {
        let (db, _dir) = fresh_db().await;
        let store = DelegatedAgentsStore::new(db.pool());
        let agent = store.create_agent(&sample_new_agent(TENANT_A)).await.unwrap();
        let session_id = make_session(&store, &agent.id).await;

        let draft = store
            .create_draft(&sample_new_draft(
                &agent.id,
                &session_id,
                OutboundKind::Post,
                "x",
                Utc::now() + chrono::Duration::seconds(3600),
            ))
            .await
            .unwrap();

        store
            .record_decision(
                &draft.id,
                TENANT_A,
                DraftDecision::Approve,
                "user-1",
                None,
                None,
            )
            .await
            .unwrap();

        // Second decision must fail.
        let err = store
            .record_decision(
                &draft.id,
                TENANT_A,
                DraftDecision::Reject,
                "user-2",
                None,
                Some("too late"),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not pending"));
    }

    // -----------------------------------------------------------------
    // F.10 — mark_draft_sent
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn mark_draft_sent_persists_receipt_fields() {
        let (db, _dir) = fresh_db().await;
        let store = DelegatedAgentsStore::new(db.pool());
        let agent = store.create_agent(&sample_new_agent(TENANT_A)).await.unwrap();
        let session_id = make_session(&store, &agent.id).await;

        let draft = store
            .create_draft(&sample_new_draft(
                &agent.id,
                &session_id,
                OutboundKind::Post,
                "x",
                Utc::now() + chrono::Duration::seconds(3600),
            ))
            .await
            .unwrap();

        // Approve + send.
        store
            .record_decision(
                &draft.id,
                TENANT_A,
                DraftDecision::Approve,
                "user-1",
                None,
                None,
            )
            .await
            .unwrap();
        let now = Utc::now();
        let extras = serde_json::json!({"network": "telegram", "chat_id": "12345"});
        let updated = store
            .mark_draft_sent(&draft.id, TENANT_A, now, "platform-msg-1", &extras)
            .await
            .unwrap();
        assert_eq!(
            updated.platform_message_id.as_deref(),
            Some("platform-msg-1")
        );
        assert_eq!(updated.adapter_extras.as_ref(), Some(&extras));
        assert!(updated.sent_at.is_some());

        // Round-trips back through get_draft.
        let fetched = store.get_draft(&draft.id, TENANT_A).await.unwrap().unwrap();
        assert_eq!(
            fetched.platform_message_id.as_deref(),
            Some("platform-msg-1")
        );
        assert_eq!(fetched.adapter_extras.as_ref(), Some(&extras));
        assert!(fetched.sent_at.is_some());
    }

    #[tokio::test]
    async fn mark_draft_sent_rejects_cross_tenant() {
        let (db, _dir) = fresh_db().await;
        let store = DelegatedAgentsStore::new(db.pool());
        let agent = store.create_agent(&sample_new_agent(TENANT_A)).await.unwrap();
        let session_id = make_session(&store, &agent.id).await;

        let draft = store
            .create_draft(&sample_new_draft(
                &agent.id,
                &session_id,
                OutboundKind::Post,
                "x",
                Utc::now() + chrono::Duration::seconds(3600),
            ))
            .await
            .unwrap();

        let err = store
            .mark_draft_sent(
                &draft.id,
                "tenant-b",
                Utc::now(),
                "msg-1",
                &serde_json::json!({}),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not found"));
    }
}
