// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`AgentSessionSink`] — delivers a notification to a **coding agent's
//! session** by appending one typed event to that session's queue
//! (`specs/Agent-Notification-Channel.md` § "The sink").
//!
//! This is [`ChatSessionSink`]'s shape against a different target: a
//! coding agent's event queue rather than a human's chat session.  Same
//! dispatch trait + test double, same `Unavailable`-so-the-router-falls-
//! through behaviour.  One thing is genuinely different, and it is the
//! reason this sink exists at all:
//!
//! ## Default-deny admission
//!
//! Every other sink delivers whatever it is handed.  This one refuses
//! anything whose kind is not registered in the
//! [`AdmissionAllowlist`](crate::agent_admission::AdmissionAllowlist),
//! because a human can skim and ignore a line while an agent pays for it
//! twice — once reading it and once reasoning about whether it matters.
//! The policy is enforced *here*, at the point of admission, rather than
//! left to each publisher's judgement, since the failure mode for this
//! channel is not one bad event but a slow accumulation of individually
//! defensible ones.
//!
//! A refused kind is [`SinkError::Rejected`], not `Unavailable`: the
//! refusal is a permanent policy decision, not a transient condition, and
//! retrying will never change it.  The notification still reaches humans —
//! their routes are separate rows and are unaffected.
//!
//! [`ChatSessionSink`]: crate::sinks::chat_session::ChatSessionSink

use super::agent_session_dispatch::{AgentSessionDispatch, AttachedMonitor};
use crate::agent_admission::AdmissionAllowlist;
use crate::agent_event::{EventId, EventKind, EventSeverity, NewEvent};
use crate::model::{
    ContentFormat, Delivery, DeliveryReceipt, Notification, NotificationKind,
    NotificationRecipient, SinkCapabilities, SinkKind, Urgency,
};
use crate::sink::{Sink, SinkError};
use crate::sinks::chat_session_dispatch::DispatchError;
use async_trait::async_trait;
use std::sync::Arc;

/// Canonical sink id used across the registry, the routes table, and
/// `notification_deliveries.sink_id`.  Single instance per server.
pub const AGENT_SESSION_SINK_ID: &str = "agent_session";

/// Marker the sink uses to package `(org_id, session_id, event_id)` into
/// the receipt's stringly-typed `external_ref` column.  Format:
/// `"agent_session:{org_id}:{session_id}:{event_id}"`.
///
/// The organization is part of the reference on purpose: retraction gets
/// only a [`Delivery`], which carries no tenant, and dropping the tenant
/// would force the retraction path to look a queue entry up by session id
/// alone — i.e. to give up the isolation the delivery path enforces. The
/// value is written by this sink from the authenticated notification, so it
/// is never caller-supplied.
const EXTERNAL_REF_PREFIX: &str = "agent_session:";

/// Sink that appends notifications to an agent session's event queue.
pub struct AgentSessionSink {
    dispatch: Arc<dyn AgentSessionDispatch>,
    allowlist: AdmissionAllowlist,
}

impl AgentSessionSink {
    /// Build a sink against `dispatch`, admitting only the kinds in
    /// `allowlist`.
    ///
    /// The allowlist is passed in rather than built here because it is a
    /// deployment-wide policy the process declares once; a sink built with
    /// [`AdmissionAllowlist::new`] admits nothing, which is the correct
    /// behaviour for a process that has registered no producers.
    pub fn new(dispatch: Arc<dyn AgentSessionDispatch>, allowlist: AdmissionAllowlist) -> Self {
        Self {
            dispatch,
            allowlist,
        }
    }

    /// The allowlist this sink admits against.
    pub fn allowlist(&self) -> &AdmissionAllowlist {
        &self.allowlist
    }
}

#[async_trait]
impl Sink for AgentSessionSink {
    fn sink_id(&self) -> &str {
        AGENT_SESSION_SINK_ID
    }

    fn sink_kind(&self) -> SinkKind {
        SinkKind::AgentSession
    }

    fn capabilities(&self) -> SinkCapabilities {
        SinkCapabilities {
            // One line per event, so a stream reader can frame it.
            supports_rich_content: false,
            // Events carry references (`follow_up`), not payloads.
            supports_attachments: false,
            // An agent responds by running a command, not by replying
            // in-channel.
            supports_interactive_response: false,
            // A retraction marks the queue entry, and a reader that had not
            // seen it is told.
            supports_retraction: true,
            max_payload_bytes: None,
            // The spec's capability table says "JSON", which describes the
            // *envelope* — one JSON object per line.  `ContentFormat`
            // describes the rendered *body*, and the body this sink
            // produces is the one-line plain-text `summary`.  Advertising
            // `Text` therefore states the truth the router needs (do not
            // hand this sink markdown or HTML and expect it rendered)
            // without widening a shared enum that mirrors the
            // Communication-Channels spec.
            content_formats: vec![ContentFormat::Text],
        }
    }

    async fn deliver(
        &self,
        notif: &Notification,
        _delivery: &Delivery,
        _sink_config: &serde_json::Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        // 1. Resolve the recipient.  Only a `Service` recipient names a
        //    programmatic addressee; `User` and `Role` are humans and have
        //    no agent session, so they fall through to the human sinks the
        //    same way a role recipient falls through the chat-session sink.
        let recipient_id = match &notif.recipient {
            NotificationRecipient::Service { service_id } => service_id.clone(),
            NotificationRecipient::User(_) | NotificationRecipient::Role { .. } => {
                return Err(SinkError::Unavailable(
                    "agent_session sink only applies to service-style recipients; \
                     user / role recipients are humans and route via other sinks"
                        .to_string(),
                ));
            }
            // A session recipient published from outside the substrate is not
            // delivered through the router's sinks at all: the router stores
            // it and stops (`BasicNotificationRouter::publish_inner`).
            // Its delivery travels down the holder's daemon's connection to
            // the hub, and that daemon writes it into the session's queue
            // (Agent-Notification-Channel.md ANC-AREQ3,
            // `crate::agent_session_duties`); it never fails over.
            NotificationRecipient::Session { .. } => {
                return Err(SinkError::Unavailable(
                    "a session recipient is delivered by the holder's daemon, not by this sink"
                        .to_string(),
                ));
            }
        };

        // 2. Resolve the target from the *session record*, never from the
        //    notification.  No monitor attached is `Unavailable`, so the
        //    router falls through to the operator's usual channels rather
        //    than dropping the event.
        let monitor = match self.dispatch.attached_monitor(&notif.org_id, &recipient_id).await {
            Ok(Some(monitor)) => monitor,
            Ok(None) => {
                return Err(SinkError::Unavailable(format!(
                    "no monitor attached to an agent session for tenant={} recipient={}",
                    notif.org_id, recipient_id
                )));
            }
            Err(err) => return Err(map_dispatch_error(err)),
        };

        // 3. Belt-and-braces tenancy check.  The dispatch is *required* to
        //    resolve from the session record; if a resolver ever returns a
        //    session from another tenant, refuse rather than deliver.
        if monitor.org_id != notif.org_id {
            return Err(SinkError::Rejected(format!(
                "agent session {} belongs to organization {}, not {}",
                monitor.session_id, monitor.org_id, notif.org_id
            )));
        }

        // 4. Default-deny admission.
        let kind = event_kind_for(notif.kind);
        self.allowlist
            .admit(&kind)
            .map_err(|err| SinkError::Rejected(err.to_string()))?;

        // 5. Frame the event and append it.
        let event = NewEvent {
            kind,
            severity: severity_for(notif.urgency),
            source: event_source(notif),
            summary: summarize(notif),
            follow_up: follow_up_of(notif),
            // Carried through, never inferred: the publisher knows whether
            // its text quotes something from outside the substrate, and an
            // unlabelled publisher already reads as `External`.
            trust: notif.trust,
            // Reuse the router's existing correlation field so a standing
            // condition costs one queue entry, not one per pass.
            correlation_id: notif.correlation_id.clone(),
        };

        let event_id =
            self.dispatch.publish_event(&monitor, event).await.map_err(map_dispatch_error)?;

        Ok(DeliveryReceipt {
            external_ref: Some(encode_external_ref(&monitor, event_id)),
            ..DeliveryReceipt::default()
        })
    }

    async fn retract(&self, delivery: &Delivery) -> Result<(), SinkError> {
        let Some(ref_str) = delivery.external_ref.as_deref() else {
            return Ok(());
        };
        let Some((monitor, event_id)) = decode_external_ref(ref_str) else {
            tracing::debug!(
                external_ref = ref_str,
                "agent_session retract: external_ref doesn't look like one of ours; \
                 treating retraction as a no-op",
            );
            return Ok(());
        };
        // The monitor handle is reconstructed from the receipt rather than
        // re-resolved: the event to retract is in *that* session's queue,
        // and a session whose monitor has since detached still needs its
        // queue entry marked so a late reader is told the condition
        // resolved.
        match self.dispatch.retract_event(&monitor, event_id).await {
            Ok(()) => Ok(()),
            Err(err) => Err(map_dispatch_error(err)),
        }
    }

    async fn is_available(&self) -> bool {
        self.dispatch.is_available().await
    }
}

/// Map a [`DispatchError`] into a [`SinkError`].
fn map_dispatch_error(err: DispatchError) -> SinkError {
    match err {
        DispatchError::Unavailable(m) => SinkError::Unavailable(m),
        DispatchError::Rejected(m) => SinkError::Rejected(m),
        DispatchError::Internal(m) => SinkError::Internal(m),
    }
}

/// `agent_session:{org_id}:{session_id}:{event_id}`.
fn encode_external_ref(monitor: &AttachedMonitor, event_id: EventId) -> String {
    format!(
        "{EXTERNAL_REF_PREFIX}{}:{}:{event_id}",
        monitor.org_id, monitor.session_id
    )
}

/// Inverse of [`encode_external_ref`]; `None` when `s` isn't ours.
///
/// Both ids are UUID-shaped in every in-tree caller, so `:` is an
/// unambiguous separator — the same assumption the chat-session sink
/// documents for its own reference format.
fn decode_external_ref(s: &str) -> Option<(AttachedMonitor, EventId)> {
    let rest = s.strip_prefix(EXTERNAL_REF_PREFIX)?;
    let (ids, event_id) = rest.rsplit_once(':')?;
    let (org_id, session_id) = ids.split_once(':')?;
    if org_id.is_empty() || session_id.is_empty() {
        return None;
    }
    Some((
        AttachedMonitor {
            session_id: session_id.to_string(),
            org_id: org_id.to_string(),
        },
        event_id.parse().ok()?,
    ))
}

/// The channel's kind for a router notification kind.
///
/// The router's [`NotificationKind`] is a closed wire-contract enum; the
/// channel's kind space is the spec's dotted-string space.  This mapping is
/// total and mechanical, so every notification kind *has* a channel kind —
/// which is what makes the allowlist, not this function, the thing that
/// decides delivery.  M3's producers register the two kinds they detect.
pub fn event_kind_for(kind: NotificationKind) -> EventKind {
    let raw = match kind {
        NotificationKind::TaskCompletion => "task.completion",
        NotificationKind::TaskFailure => "task.failure",
        NotificationKind::FeedbackRequest => "feedback.request",
        NotificationKind::ProgressUpdate => "progress.update",
        NotificationKind::ErrorEscalation => "error.escalation",
        NotificationKind::HeartbeatReport => "heartbeat.report",
        NotificationKind::General => "general",
        NotificationKind::AutomationTwoFactor => "automation.two_factor",
        NotificationKind::AutomationCaptcha => "automation.captcha",
        NotificationKind::AutomationLoginExpired => "automation.login_expired",
        NotificationKind::AutomationAttention => "automation.attention",
        NotificationKind::DraftApproval => "draft.approval",
        NotificationKind::PolicyViolationAlert => "policy.violation_alert",
        NotificationKind::DelegatedAgentStuck => "delegated_agent.stuck",
        NotificationKind::DelegatedAgentCostBudgetExhausted => {
            "delegated_agent.cost_budget_exhausted"
        }
        NotificationKind::AmpaAttention => "ampa.attention",
        NotificationKind::AmpaAccountFlagged => "ampa.account_flagged",
        NotificationKind::AmpaRateLimit => "ampa.rate_limit",
        NotificationKind::BuildComplete => "build.complete",
        NotificationKind::PrReviewRequested => "pr.review_requested",
        NotificationKind::PrMerged => "pr.merged",
        NotificationKind::ExecutorUnhealthy => "executor.unhealthy",
        NotificationKind::QuotaExceeded => "quota.exceeded",
        NotificationKind::ScheduledTaskFailed => "scheduled_task.failed",
        NotificationKind::ResourceCleanupSuggested => "resource.cleanup_suggested",
        NotificationKind::SessionCacheExpiring => "session.cache_expiring",
        NotificationKind::UrgentCall => "call.urgent",
        // Agent-Notification-Channel.md ANC-AREQ3: the channel's spelling of
        // the routing kind `AlertsDigest`.
        NotificationKind::AlertsDigest => "alerts.digest",
    };
    EventKind::new(raw).expect("built-in channel kinds are valid; pinned by a unit test")
}

/// Urgency → severity.  `Low`/`Medium` are informational: an agent looks
/// when it decides to.  `High` asks the agent to look before it keeps
/// depending on the thing; `Critical` says the thing is broken.
fn severity_for(urgency: Urgency) -> EventSeverity {
    match urgency {
        Urgency::Low | Urgency::Medium => EventSeverity::Info,
        Urgency::High => EventSeverity::Warning,
        Urgency::Critical => EventSeverity::Error,
    }
}

/// `source_kind:source_ref`, e.g. `manager_agent:session-1`, matching the
/// spec's `executor:builder-02` shape.
fn event_source(notif: &Notification) -> String {
    match notif.source.ref_str() {
        Some(reference) if !reference.is_empty() => {
            format!("{}:{}", notif.source.kind_str(), reference)
        }
        _ => notif.source.kind_str().to_string(),
    }
}

/// One line: `title — body`, with every run of whitespace collapsed.
///
/// The collapse is not cosmetic. The reader contract is one event per line,
/// and while JSON escaping keeps a newline from breaking the framing, a
/// summary that renders as five lines in an agent's context spends five
/// lines of the parent's attention for one event.
fn summarize(notif: &Notification) -> String {
    let title = collapse_whitespace(&notif.payload.title);
    let body = notif.payload.body.as_deref().map(collapse_whitespace).unwrap_or_default();
    match (title.is_empty(), body.is_empty()) {
        (true, true) => String::new(),
        (false, true) => title,
        (true, false) => body,
        (false, false) => format!("{title} — {body}"),
    }
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The command a reader runs to turn the event into detail.  Publishers put
/// it in `payload.extras.follow_up`; the spec calls this the single most
/// useful field, because it means a reader does not have to know the
/// observation surface.
fn follow_up_of(notif: &Notification) -> Option<String> {
    notif
        .payload
        .extras
        .get("follow_up")
        .and_then(|value| value.as_str())
        .map(collapse_whitespace)
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_admission::AdmissionClass;
    use crate::model::{
        DeliveryState, NotificationPayload, NotificationSource, NotificationState, Trust,
    };
    use crate::sinks::agent_session_test_dispatch::TestAgentSessionDispatch;
    use chrono::Utc;
    use uuid::Uuid;

    fn sample_notification(kind: NotificationKind) -> Notification {
        Notification {
            id: Uuid::now_v7(),
            org_id: "tenant-1".to_string(),
            recipient: NotificationRecipient::Service {
                service_id: "agent-1".to_string(),
            },
            kind,
            urgency: Urgency::Medium,
            source: NotificationSource::Infrastructure {
                component: "executor:builder-02".to_string(),
            },
            trust: Trust::Substrate,
            payload: NotificationPayload {
                title: "reviewer session finished".to_string(),
                body: Some("exited 1 after 12s".to_string()),
                body_format: ContentFormat::Text,
                attachments: vec![],
                extras: serde_json::json!({
                    "follow_up": "ah session logs ses_01JD8Z --tail 50"
                }),
            },
            expect_response: false,
            response_schema: None,
            state: NotificationState::Pending,
            created_at: Utc::now(),
            expires_at: None,
            completed_at: None,
            correlation_id: None,
            idempotency_key: None,
        }
    }

    fn sample_delivery(notif: &Notification) -> Delivery {
        Delivery {
            id: Uuid::now_v7(),
            notification_id: notif.id,
            sink_id: AGENT_SESSION_SINK_ID.to_string(),
            state: DeliveryState::Pending,
            attempts: 0,
            last_attempt_at: None,
            last_error: None,
            external_ref: None,
            delivered_at: None,
            responded_at: None,
            response_payload: None,
        }
    }

    fn attached(dispatch: &TestAgentSessionDispatch) {
        dispatch.set_attached_monitor(
            "tenant-1",
            "agent-1",
            Some(AttachedMonitor {
                session_id: "ses_01JD8Z".to_string(),
                org_id: "tenant-1".to_string(),
            }),
        );
    }

    fn allowlist_with(kind: NotificationKind) -> AdmissionAllowlist {
        let mut allowlist = AdmissionAllowlist::new();
        allowlist.register(event_kind_for(kind), AdmissionClass::SpawnedSessionProgress);
        allowlist
    }

    #[tokio::test]
    async fn deliver_returns_unavailable_when_no_monitor_is_attached() {
        let dispatch = Arc::new(TestAgentSessionDispatch::new());
        let sink = AgentSessionSink::new(
            dispatch.clone(),
            allowlist_with(NotificationKind::TaskCompletion),
        );
        let notif = sample_notification(NotificationKind::TaskCompletion);
        let delivery = sample_delivery(&notif);
        let err = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect_err("no monitor attached");
        assert!(matches!(err, SinkError::Unavailable(_)), "got {err:?}");
        assert!(dispatch.published().is_empty(), "nothing may be published");
    }

    #[tokio::test]
    async fn deliver_refuses_an_unadmitted_kind_and_names_it() {
        let dispatch = Arc::new(TestAgentSessionDispatch::new());
        attached(&dispatch);
        // A monitor IS attached; the only thing stopping delivery is the
        // default-deny allowlist.
        let sink = AgentSessionSink::new(dispatch.clone(), AdmissionAllowlist::new());
        let notif = sample_notification(NotificationKind::ProgressUpdate);
        let delivery = sample_delivery(&notif);
        let err = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect_err("default-deny");
        match &err {
            SinkError::Rejected(message) => assert!(
                message.contains("progress.update"),
                "refusal must name the kind: {message}"
            ),
            other => panic!("expected Rejected, got {other:?}"),
        }
        assert!(
            dispatch.published().is_empty(),
            "a refused kind must not reach the queue",
        );
    }

    #[tokio::test]
    async fn deliver_frames_the_event_from_the_notification() {
        let dispatch = Arc::new(TestAgentSessionDispatch::new());
        attached(&dispatch);
        let sink = AgentSessionSink::new(
            dispatch.clone(),
            allowlist_with(NotificationKind::TaskCompletion),
        );
        let mut notif = sample_notification(NotificationKind::TaskCompletion);
        notif.urgency = Urgency::High;
        notif.correlation_id = Some("ses_01JD8Z/finished".to_string());
        let delivery = sample_delivery(&notif);
        let receipt = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");

        let published = dispatch.published();
        assert_eq!(published.len(), 1);
        let (monitor, event) = &published[0];
        assert_eq!(monitor.session_id, "ses_01JD8Z");
        assert_eq!(event.kind.as_str(), "task.completion");
        assert_eq!(event.severity, EventSeverity::Warning);
        assert_eq!(event.source, "infrastructure:executor:builder-02");
        assert_eq!(
            event.summary,
            "reviewer session finished — exited 1 after 12s"
        );
        assert_eq!(
            event.follow_up.as_deref(),
            Some("ah session logs ses_01JD8Z --tail 50")
        );
        assert_eq!(event.trust, Trust::Substrate);
        assert_eq!(event.correlation_id.as_deref(), Some("ses_01JD8Z/finished"));

        let external_ref = receipt.external_ref.expect("external_ref");
        let (decoded, decoded_id) = decode_external_ref(&external_ref).expect("decode");
        assert_eq!(decoded.session_id, "ses_01JD8Z");
        assert_eq!(decoded.org_id, "tenant-1");
        assert_eq!(decoded_id, 1);
    }

    #[tokio::test]
    async fn deliver_carries_the_external_trust_label_through() {
        // The label must survive the sink unchanged: a class-3 message is
        // External by construction, and an agent's only machine-visible cue
        // that the text is hostile input is this field.
        let dispatch = Arc::new(TestAgentSessionDispatch::new());
        attached(&dispatch);
        let sink = AgentSessionSink::new(
            dispatch.clone(),
            allowlist_with(NotificationKind::FeedbackRequest),
        );
        let mut notif = sample_notification(NotificationKind::FeedbackRequest);
        notif.trust = Trust::External;
        let delivery = sample_delivery(&notif);
        sink.deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        assert_eq!(dispatch.published()[0].1.trust, Trust::External);
    }

    #[tokio::test]
    async fn deliver_collapses_a_multiline_summary_to_one_line() {
        let dispatch = Arc::new(TestAgentSessionDispatch::new());
        attached(&dispatch);
        let sink = AgentSessionSink::new(
            dispatch.clone(),
            allowlist_with(NotificationKind::TaskFailure),
        );
        let mut notif = sample_notification(NotificationKind::TaskFailure);
        notif.payload.title = "build  failed".to_string();
        notif.payload.body = Some("line one\nline two\r\n\tline three".to_string());
        let delivery = sample_delivery(&notif);
        sink.deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect("deliver");
        let summary = dispatch.published()[0].1.summary.clone();
        assert_eq!(summary, "build failed — line one line two line three");
        assert!(
            !summary.contains('\n'),
            "summary must be one line: {summary:?}"
        );
    }

    #[tokio::test]
    async fn user_and_role_recipients_fall_through() {
        let dispatch = Arc::new(TestAgentSessionDispatch::new());
        let sink = AgentSessionSink::new(
            dispatch.clone(),
            allowlist_with(NotificationKind::TaskCompletion),
        );
        for recipient in [
            NotificationRecipient::User("user-1".to_string()),
            NotificationRecipient::Role {
                org_id: "tenant-1".to_string(),
                role: "ops".to_string(),
            },
        ] {
            let mut notif = sample_notification(NotificationKind::TaskCompletion);
            notif.recipient = recipient;
            let delivery = sample_delivery(&notif);
            let err = sink
                .deliver(&notif, &delivery, &serde_json::Value::Null)
                .await
                .expect_err("human recipient");
            assert!(matches!(err, SinkError::Unavailable(_)), "got {err:?}");
        }
        assert!(dispatch.published().is_empty());
    }

    #[tokio::test]
    async fn a_cross_tenant_monitor_is_refused() {
        let dispatch = Arc::new(TestAgentSessionDispatch::new());
        dispatch.set_attached_monitor(
            "tenant-1",
            "agent-1",
            Some(AttachedMonitor {
                session_id: "ses_other".to_string(),
                org_id: "tenant-2".to_string(),
            }),
        );
        let sink = AgentSessionSink::new(
            dispatch.clone(),
            allowlist_with(NotificationKind::TaskCompletion),
        );
        let notif = sample_notification(NotificationKind::TaskCompletion);
        let delivery = sample_delivery(&notif);
        let err = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect_err("cross-tenant monitor");
        match &err {
            SinkError::Rejected(message) => {
                assert!(message.contains("tenant-2"), "{message}");
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
        assert!(
            dispatch.published().is_empty(),
            "a cross-tenant delivery must not reach any queue",
        );
    }

    #[tokio::test]
    async fn retract_addresses_the_event_from_the_receipt() {
        let dispatch = Arc::new(TestAgentSessionDispatch::new());
        let sink = AgentSessionSink::new(
            dispatch.clone(),
            allowlist_with(NotificationKind::TaskCompletion),
        );
        let notif = sample_notification(NotificationKind::TaskCompletion);
        let mut delivery = sample_delivery(&notif);
        delivery.external_ref = Some(encode_external_ref(
            &AttachedMonitor {
                session_id: "ses_01JD8Z".to_string(),
                org_id: "tenant-1".to_string(),
            },
            7,
        ));
        sink.retract(&delivery).await.expect("retract");
        let retracted = dispatch.retracted();
        assert_eq!(retracted.len(), 1);
        assert_eq!(retracted[0].0.session_id, "ses_01JD8Z");
        assert_eq!(retracted[0].0.org_id, "tenant-1");
        assert_eq!(retracted[0].1, 7);
    }

    #[tokio::test]
    async fn retract_is_a_noop_for_an_unrecognized_external_ref() {
        let dispatch = Arc::new(TestAgentSessionDispatch::new());
        let sink = AgentSessionSink::new(
            dispatch.clone(),
            allowlist_with(NotificationKind::TaskCompletion),
        );
        let notif = sample_notification(NotificationKind::TaskCompletion);
        let mut delivery = sample_delivery(&notif);
        delivery.external_ref = Some("chat_session:ses:msg-1".to_string());
        sink.retract(&delivery).await.expect("no-op");
        assert!(dispatch.retracted().is_empty());
    }

    #[test]
    fn external_ref_round_trips() {
        let monitor = AttachedMonitor {
            session_id: "ses_01JD8Z".to_string(),
            org_id: "tenant-1".to_string(),
        };
        assert_eq!(
            decode_external_ref(&encode_external_ref(&monitor, 41)),
            Some((monitor, 41))
        );
        assert_eq!(decode_external_ref("garbage"), None);
        assert_eq!(decode_external_ref("agent_session:"), None);
        assert_eq!(decode_external_ref("agent_session:ses:7"), None);
        assert_eq!(decode_external_ref("agent_session::ses:7"), None);
        assert_eq!(decode_external_ref("agent_session:tenant-1::7"), None);
        assert_eq!(
            decode_external_ref("agent_session:tenant-1:ses:not-a-number"),
            None
        );
    }

    #[test]
    fn every_notification_kind_maps_to_a_distinct_valid_channel_kind() {
        // `event_kind_for` unwraps its construction, so this test is what
        // keeps that unwrap honest; and distinctness matters because the
        // allowlist is keyed by the result — two kinds collapsing onto one
        // string would admit one of them by accident.
        let kinds = [
            NotificationKind::TaskCompletion,
            NotificationKind::TaskFailure,
            NotificationKind::FeedbackRequest,
            NotificationKind::ProgressUpdate,
            NotificationKind::ErrorEscalation,
            NotificationKind::HeartbeatReport,
            NotificationKind::General,
            NotificationKind::AutomationTwoFactor,
            NotificationKind::AutomationCaptcha,
            NotificationKind::AutomationLoginExpired,
            NotificationKind::AutomationAttention,
            NotificationKind::DraftApproval,
            NotificationKind::PolicyViolationAlert,
            NotificationKind::DelegatedAgentStuck,
            NotificationKind::DelegatedAgentCostBudgetExhausted,
            NotificationKind::AmpaAttention,
            NotificationKind::AmpaAccountFlagged,
            NotificationKind::AmpaRateLimit,
            NotificationKind::BuildComplete,
            NotificationKind::PrReviewRequested,
            NotificationKind::PrMerged,
            NotificationKind::ExecutorUnhealthy,
            NotificationKind::QuotaExceeded,
            NotificationKind::ScheduledTaskFailed,
            NotificationKind::ResourceCleanupSuggested,
            NotificationKind::SessionCacheExpiring,
            NotificationKind::UrgentCall,
            NotificationKind::AlertsDigest,
        ];
        let mapped: std::collections::BTreeSet<String> =
            kinds.iter().map(|kind| event_kind_for(*kind).as_str().to_string()).collect();
        assert_eq!(
            mapped.len(),
            kinds.len(),
            "channel kinds collided: {mapped:?}"
        );
    }

    /// ANC-AREQ3: the routing kind `AlertsDigest` is the channel kind
    /// `alerts.digest`, derived, never sent.
    #[test]
    fn alerts_digest_maps_to_the_alerts_digest_channel_kind() {
        assert_eq!(
            event_kind_for(NotificationKind::AlertsDigest).as_str(),
            "alerts.digest"
        );
    }

    #[tokio::test]
    async fn capabilities_match_the_spec_table() {
        let dispatch = Arc::new(TestAgentSessionDispatch::new());
        let caps = AgentSessionSink::new(dispatch, AdmissionAllowlist::new()).capabilities();
        assert!(!caps.supports_rich_content);
        assert!(!caps.supports_attachments);
        assert!(!caps.supports_interactive_response);
        assert!(caps.supports_retraction);
    }
}
