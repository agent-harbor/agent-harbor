// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production [`DraftEnqueuer`] (F.9).
//!
//! [`StoreBackedDraftEnqueuer`] wires the F.9 draft workflow to
//! [`ah_local_db::DelegatedAgentsStore`] (persistence) +
//! [`ah_notification_routing::NotificationRouter`] (alerting).
//!
//! ## Workflow
//!
//! 1. Persist the draft as a `delegated_agent_pending_drafts` row
//!    (status = Pending, correlation = a freshly minted notification
//!    id).
//! 2. Publish a [`NotificationKind::DraftApproval`] notification
//!    through the router. The notification is fire-and-forget in
//!    F.9 -- the agent's main loop awaits the response separately
//!    via the REST `/respond` endpoint or via
//!    [`NotificationRouter::publish_and_await`] once F.14's runtime
//!    loop is wired.
//! 3. Return the draft id so the dispatcher can echo it back in
//!    [`OutboundDecision::Drafted`].
//!
//! See `specs/Delegated-Agent-Layer.md`
//! §"Outbound policy and draft approval workflow".
//!
//! [`DraftEnqueuer`]: crate::outbound::DraftEnqueuer
//! [`OutboundDecision::Drafted`]: crate::outbound::OutboundDecision::Drafted

use std::sync::Arc;

use ah_domain_types::delegated_agent::{
    ContentFormat as DomainContentFormat, DelegatedAgent, DelegatedAgentSession, OutboundKind,
};
use ah_local_db::{DelegatedAgentsStore, DraftAttachment, NewPendingDraft};
use ah_notification_routing::{
    ContentFormat as NotifContentFormat, NewNotification, NotificationKind, NotificationPayload,
    NotificationRecipient, NotificationRouter, NotificationSource, Trust, Urgency,
};
use chrono::Utc;
use sqlx::AnyPool;

use crate::outbound::{DraftEnqueuer, DraftEnqueuerError, PendingOutbound};

/// Production [`DraftEnqueuer`] backed by the local-db store + a
/// Phase A notification router.  Constructed once per session loop
/// and handed to [`OutboundDispatcher::with_session`] as the
/// `draft_enqueuer` arg.
///
/// [`OutboundDispatcher::with_session`]:
/// crate::outbound::OutboundDispatcher::with_session
pub struct StoreBackedDraftEnqueuer<R: NotificationRouter> {
    pool: Arc<AnyPool>,
    router: Arc<R>,
    /// Owning tenant id.  Carried on the enqueuer so the publish
    /// call inherits the tenant scope of the dispatcher's session.
    org_id: String,
}

impl<R: NotificationRouter> StoreBackedDraftEnqueuer<R> {
    /// Build the enqueuer.
    pub fn new(pool: Arc<AnyPool>, router: Arc<R>, org_id: String) -> Self {
        Self {
            pool,
            router,
            org_id,
        }
    }

    /// Borrow the tenant id (informational; the router pins its own
    /// at construction).
    pub fn org_id(&self) -> &str {
        &self.org_id
    }
}

#[async_trait::async_trait]
impl<R: NotificationRouter> DraftEnqueuer for StoreBackedDraftEnqueuer<R> {
    async fn enqueue(
        &self,
        agent: &DelegatedAgent,
        session: &DelegatedAgentSession,
        outbound: &PendingOutbound,
        approver_user_ids: &[String],
        approval_timeout_secs: u32,
    ) -> Result<String, DraftEnqueuerError> {
        // Synthesize the correlation id up front so both the draft
        // row and the notification carry the same value.  Future
        // milestones may use this to wake an `publish_and_await`
        // awaiter when the approver responds via REST.
        let correlation_id = uuid::Uuid::now_v7().to_string();
        let now = Utc::now();
        let timeout_secs = i64::from(approval_timeout_secs);
        let expires_at =
            now.checked_add_signed(chrono::Duration::seconds(timeout_secs)).ok_or_else(|| {
                DraftEnqueuerError(format!(
                    "approval_timeout_secs={approval_timeout_secs} overflows DateTime<Utc>"
                ))
            })?;

        // Step 1: persist the draft row.
        let attachments: Vec<DraftAttachment> = outbound
            .attachments
            .iter()
            .map(|a| DraftAttachment {
                source: a.source.clone(),
                mime_type: a.mime_type.clone(),
                alt_text: a.alt_text.clone(),
            })
            .collect();
        let new_draft = NewPendingDraft {
            delegated_agent_id: agent.id.clone(),
            session_id: session.id.clone(),
            scope_key: session.scope_key.clone(),
            target_install_id: outbound.target_install_id.clone(),
            target_reference: outbound.target_reference.clone(),
            kind: outbound.kind,
            body: outbound.body.clone(),
            body_format: outbound.body_format,
            rendering_hints: outbound.rendering_hints.clone(),
            attachments,
            created_at: now,
            expires_at,
            correlated_notification_id: correlation_id.clone(),
        };
        let store = DelegatedAgentsStore::new(self.pool.as_ref());
        let persisted = store
            .create_draft(&new_draft)
            .await
            .map_err(|e| DraftEnqueuerError(format!("persist draft: {e}")))?;

        // Step 2: publish the DraftApproval notification.  Each
        // approver gets its own publish call so the router runs the
        // per-recipient routing rules independently.  First-to-
        // respond wins via the F.9 REST decision endpoint.
        for approver_id in approver_user_ids {
            let notif = build_draft_approval_notification(
                agent,
                session,
                outbound,
                &persisted.id,
                &correlation_id,
                approver_id,
                expires_at,
            );
            self.router.publish(notif).await.map_err(|e| {
                DraftEnqueuerError(format!("publish DraftApproval notification: {e}"))
            })?;
        }

        Ok(persisted.id)
    }
}

/// Build the [`NewNotification`] body for a single approver.  Pulled
/// out so unit tests can assert the exact shape without round-tripping
/// through a router.
pub fn build_draft_approval_notification(
    agent: &DelegatedAgent,
    session: &DelegatedAgentSession,
    outbound: &PendingOutbound,
    draft_id: &str,
    correlation_id: &str,
    approver_user_id: &str,
    expires_at: chrono::DateTime<chrono::Utc>,
) -> NewNotification {
    let mut extras = serde_json::Map::new();
    extras.insert(
        "draft_id".into(),
        serde_json::Value::String(draft_id.to_string()),
    );
    extras.insert(
        "delegated_agent_id".into(),
        serde_json::Value::String(agent.id.clone()),
    );
    extras.insert(
        "session_id".into(),
        serde_json::Value::String(session.id.clone()),
    );
    extras.insert(
        "outbound_kind".into(),
        serde_json::Value::String(outbound_kind_extras(outbound.kind).to_string()),
    );
    extras.insert(
        "target_install_id".into(),
        serde_json::Value::String(outbound.target_install_id.clone()),
    );
    extras.insert("target_reference".into(), outbound.target_reference.clone());

    let payload = NotificationPayload {
        title: format!(
            "Draft approval requested: {} via {}",
            agent.display_name, outbound.target_install_id
        ),
        body: Some(outbound.body.clone()),
        body_format: map_content_format(outbound.body_format),
        attachments: Vec::new(),
        extras: serde_json::Value::Object(extras),
    };

    NewNotification {
        recipient: NotificationRecipient::User(approver_user_id.to_string()),
        kind: NotificationKind::DraftApproval,
        urgency: Urgency::Medium,
        source: NotificationSource::DelegatedAgent {
            delegated_agent_id: agent.id.clone(),
            session_id: Some(session.id.clone()),
        },
        // The draft body is composed by the delegated agent out of an
        // external conversation, so the notification quotes content from
        // outside the substrate.  See `Trust` and
        // specs/Agent-Notification-Channel.md § Security.
        trust: Trust::External,
        payload,
        // Fire-and-forget for F.9.  The agent's runtime loop
        // (F.14) wakes via the `/respond` REST endpoint instead.
        expect_response: false,
        response_schema: None,
        expires_at: Some(expires_at),
        correlation_id: Some(correlation_id.to_string()),
        idempotency_key: None,
    }
}

fn outbound_kind_extras(k: OutboundKind) -> &'static str {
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

fn map_content_format(f: DomainContentFormat) -> NotifContentFormat {
    match f {
        DomainContentFormat::PlainText => NotifContentFormat::Text,
        DomainContentFormat::Markdown => NotifContentFormat::Markdown,
        // YAML/JSON/TOML render as plain text in the notification
        // body until a sink-specific renderer ships.  We do not
        // upgrade to HTML automatically.
        DomainContentFormat::Yaml | DomainContentFormat::Json | DomainContentFormat::Toml => {
            NotifContentFormat::Text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::sample_agent_with_scope;
    use ah_domain_types::delegated_agent::{SessionScope, SessionState};

    fn session() -> DelegatedAgentSession {
        let now = Utc::now();
        DelegatedAgentSession {
            id: "session-7".into(),
            delegated_agent_id: "agent-1".into(),
            scope_key: "thread:mastodon:install-1:th-7".into(),
            sandbox_handle: Vec::new(),
            workspace_path: "/srv/sessions/session-7".into(),
            executor_id: "executor-1".into(),
            started_at: now,
            last_activity_at: now,
            expires_at: now + chrono::Duration::seconds(3600),
            message_count: 1,
            state: SessionState::Active,
        }
    }

    fn outbound(kind: OutboundKind, body_format: DomainContentFormat) -> PendingOutbound {
        PendingOutbound {
            session_id: "session-7".into(),
            kind,
            target_install_id: "install-1".into(),
            target_reference: serde_json::json!({"thread_id": "th-7"}),
            body: "a reply worth approving".into(),
            body_format,
            rendering_hints: serde_json::json!({}),
            attachments: vec![],
            correlation_id: None,
        }
    }

    fn notification(kind: OutboundKind, body_format: DomainContentFormat) -> NewNotification {
        let agent = sample_agent_with_scope(SessionScope::Thread);
        let expires_at = chrono::DateTime::from_timestamp(1_800_000_000, 0).expect("timestamp");
        build_draft_approval_notification(
            &agent,
            &session(),
            &outbound(kind, body_format),
            "draft-7",
            "corr-7",
            "approver-1",
            expires_at,
        )
    }

    /// The DraftApproval notification an approver receives names the
    /// draft, the agent, the session and the target, carries the body
    /// as the preview, and is correlated with the draft row and expires
    /// with it (spec § "Outbound policy and draft approval workflow").
    #[test]
    fn draft_approval_notification_describes_the_draft_for_its_approver() {
        let agent = sample_agent_with_scope(SessionScope::Thread);
        let n = notification(OutboundKind::Reply, DomainContentFormat::Markdown);

        assert_eq!(
            n.recipient,
            NotificationRecipient::User("approver-1".into())
        );
        assert_eq!(n.kind, NotificationKind::DraftApproval);
        assert_eq!(
            n.source,
            NotificationSource::DelegatedAgent {
                delegated_agent_id: agent.id.clone(),
                session_id: Some("session-7".into()),
            }
        );
        assert_eq!(n.trust, Trust::External, "the body quotes external content");
        assert_eq!(
            n.expires_at,
            chrono::DateTime::from_timestamp(1_800_000_000, 0)
        );
        assert_eq!(n.correlation_id.as_deref(), Some("corr-7"));
        assert_eq!(n.payload.body.as_deref(), Some("a reply worth approving"));
        assert_eq!(n.payload.body_format, NotifContentFormat::Markdown);
        assert!(
            n.payload.title.contains(&agent.display_name) && n.payload.title.contains("install-1"),
            "title names the agent and the install: {:?}",
            n.payload.title
        );
        assert_eq!(
            n.payload.extras,
            serde_json::json!({
                "draft_id": "draft-7",
                "delegated_agent_id": agent.id,
                "session_id": "session-7",
                "outbound_kind": "reply",
                "target_install_id": "install-1",
                "target_reference": {"thread_id": "th-7"},
            })
        );
    }

    /// `outbound_kind` in the notification extras is the outbound's
    /// kind, for every kind an agent can draft.
    #[test]
    fn draft_approval_notification_tags_every_outbound_kind() {
        let cases = [
            (OutboundKind::Post, "post"),
            (OutboundKind::Reply, "reply"),
            (OutboundKind::Mention, "mention"),
            (OutboundKind::Reaction, "reaction"),
            (OutboundKind::Boost, "boost"),
            (OutboundKind::Like, "like"),
            (OutboundKind::Follow, "follow"),
            (OutboundKind::Vote, "vote"),
            (OutboundKind::Edit, "edit"),
            (OutboundKind::Delete, "delete"),
        ];
        for (kind, tag) in cases {
            let n = notification(kind, DomainContentFormat::PlainText);
            assert_eq!(
                n.payload.extras.get("outbound_kind").and_then(|v| v.as_str()),
                Some(tag),
                "{kind:?}"
            );
        }
    }
}
