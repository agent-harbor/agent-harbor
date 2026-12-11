// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager-Decision-Making **M5** — the inbound-channel-message
//! [`MessageHandler`] that routes each message through the Manager's channel
//! prompts.
//!
//! The [`ChannelInboundDispatcher`](crate::channel_inbound) resolves everything
//! *below* the Manager (platform, mention/attention model, pinned workspace,
//! sender identity, RBAC scope) before it hands an [`InboundMessage`] to a
//! [`MessageHandler`].  This handler is the seam that turns that classified
//! message into a Manager decision:
//!
//! 1. It reads the dispatcher's classification off the [`HandlerContext`] +
//!    [`InboundMessage`] — the conversation unit (`SlidingWindow` for chat-style
//!    rooms / DMs, `BoundedThread` for issue-tracker/PR/email threads), the
//!    outbound affordance, the sender identity + RBAC scope, and the pinned
//!    workspace (from the channel registration).
//! 2. It **selects the prompt**: a workspace-pinned channel message (group/room
//!    chat, issue-tracker/PR thread, email) drives the parametric
//!    [`ManagerSituation::ChannelMessage`] template; a private 1:1 DM drives the
//!    [`ManagerSituation::PersonalAssistantMessage`] template — the distinct
//!    personal-assistant handler per `External-Conversation-Routing.md`.
//! 3. For a DM it runs the [`PersonalAssistantRole`] to
//!    resolve/disambiguate/pin the workspace, then acts in it via the
//!    dispatch-sub-prompt seam.
//! 4. It drives the [`ChannelDecisionFramework`] (the LLM boundary is the only
//!    mocked seam) and returns the Manager's textual reply so the dispatcher
//!    routes it back on-channel.
//!
//! There are **no new per-platform prompt forks**: the same handler covers
//! every network, because the parametric variables come from the dispatcher's
//! existing classification.

use std::sync::Arc;

use ah_core::communication::{ChatKind, InboundMessage};
use ah_manager_agent::decision::{
    AuthorizationScope, ChannelClassification, ChannelDecisionFramework, ChannelRouting,
    ChannelSharedContext, ConversationUnit, DmResolution, ManagerActionKind, ManagerLlm,
    OutboundAffordance, PersonalAssistantRole, ReachableWorkspace, RelatedSession, WorkspacePin,
};

use crate::channel_inbound::{HandlerContext, HandlerReply, MessageHandler};

/// Resolve the conversation unit + outbound affordance for a channel type.
///
/// This mirrors the per-adapter `ConversationUnit` / outbound-format
/// declarations in `External-Conversation-Routing.md`: chat-style networks
/// (Telegram / Slack / Discord / Zulip / IRC / Matrix / WhatsApp) are
/// `SlidingWindow` and reply-in-room; issue-tracker / code-collab networks
/// (GitHub / GitLab / Linear) are `BoundedThread` and post-comment-on-thread;
/// email is `BoundedThread` and email-reply.  It is a pure classification the
/// dispatcher already knows — the Manager prompt is parametric over the result.
fn classify_channel_shape(
    channel_type: &str,
    is_dm: bool,
) -> (ConversationUnit, OutboundAffordance) {
    if is_dm {
        return (ConversationUnit::SlidingWindow, OutboundAffordance::DmReply);
    }
    match channel_type {
        "github" | "gitlab" | "linear" => (
            ConversationUnit::BoundedThread,
            OutboundAffordance::PostCommentOnThread,
        ),
        "email" => (
            ConversationUnit::BoundedThread,
            OutboundAffordance::EmailReply,
        ),
        // Chat-style rooms (telegram / slack / discord / zulip / irc / matrix /
        // whatsapp / …) — a sliding window of recent messages, reply in room.
        _ => (
            ConversationUnit::SlidingWindow,
            OutboundAffordance::ReplyInRoom,
        ),
    }
}

/// Everything the handler needs to build the [`ChannelClassification`] beyond
/// what the dispatcher hands it per message.
///
/// The dispatcher/adapter resolve the RBAC scope + the reachable-workspaces
/// set; production wires these to `chat_rbac_mappings` / `chat_user_bindings`.
/// Tests inject fixed values.  All of these are the *existing* classification —
/// the handler injects them into the prompt, it does not re-derive them.
pub trait ChannelClassificationSource: Send + Sync {
    /// The resolved RBAC authorization scope for the sender in this room.
    fn authorization_scope(
        &self,
        message: &InboundMessage,
        ctx: &HandlerContext,
    ) -> AuthorizationScope;

    /// The related task(s)/session(s) and state for the pinned workspace / DM.
    fn related_sessions(
        &self,
        message: &InboundMessage,
        ctx: &HandlerContext,
    ) -> Vec<RelatedSession>;

    /// The shaped conversation context (recent window / full thread) — the
    /// dispatcher already buffered / fetched this.
    fn conversation_context(&self, message: &InboundMessage, ctx: &HandlerContext) -> String;
}

/// A default [`ChannelClassificationSource`] used when a deployment has not
/// wired a richer one.  Grants `Operator` (the spec's default when the RBAC
/// mapping table is empty), reports no related sessions, and surfaces the
/// message body as its own single-line context.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultChannelClassificationSource;

impl ChannelClassificationSource for DefaultChannelClassificationSource {
    fn authorization_scope(
        &self,
        _message: &InboundMessage,
        _ctx: &HandlerContext,
    ) -> AuthorizationScope {
        AuthorizationScope::Operator
    }

    fn related_sessions(
        &self,
        _message: &InboundMessage,
        ctx: &HandlerContext,
    ) -> Vec<RelatedSession> {
        vec![RelatedSession {
            session_id: ctx.session_id.clone(),
            state: "current".to_string(),
        }]
    }

    fn conversation_context(&self, message: &InboundMessage, ctx: &HandlerContext) -> String {
        // Multi-Participant M2 (deliverable 4): when the dispatcher assembled the
        // recent buffered group messages into a run of per-sender attributed
        // lines, surface that as the Manager's conversation context (so
        // "what did the team just decide?" reads with attribution) rather than
        // the bare invoking message. Falls back to the message body when there
        // is no buffered ambient context (DM / legacy path).
        match ctx.ambient_buffer.as_deref() {
            Some(buffer) if !buffer.is_empty() => {
                format!("{buffer}\n\n{}", message.content)
            }
            _ => message.content.clone(),
        }
    }
}

/// The Manager channel-message [`MessageHandler`] (MDM M5 deliverables 1-3).
///
/// Generic over the [`ManagerLlm`] boundary so production wires
/// [`HttpManagerLlm`](ah_manager_agent::decision::HttpManagerLlm) (pointed at a
/// live provider or the LLM API Proxy) while tests inject
/// [`ScriptedManagerLlm`](ah_manager_agent::decision::ScriptedManagerLlm).
pub struct ManagerChannelHandler<L: ManagerLlm> {
    framework: ChannelDecisionFramework<L>,
    shared: ChannelSharedContext,
    classification: Arc<dyn ChannelClassificationSource>,
    /// The personal-assistant role driving DM disambiguation; `None` disables
    /// the DM path (every message is then treated as workspace-pinned).
    personal_assistant: Option<Arc<PersonalAssistantRole>>,
    /// The ah_user_id used to key the reachable-workspaces lookup + the DM pin.
    /// Production resolves this from the sender's binding; a per-handler default
    /// keeps the seam explicit for single-user setups / tests.
    resolve_user_id: Arc<dyn Fn(&InboundMessage) -> String + Send + Sync>,
}

impl<L: ManagerLlm> ManagerChannelHandler<L> {
    /// Build the handler over the channel decision framework and shared context.
    pub fn new(framework: ChannelDecisionFramework<L>, shared: ChannelSharedContext) -> Self {
        Self {
            framework,
            shared,
            classification: Arc::new(DefaultChannelClassificationSource),
            personal_assistant: None,
            resolve_user_id: Arc::new(|m: &InboundMessage| {
                m.platform_user_id.clone().unwrap_or_else(|| m.sender.clone())
            }),
        }
    }

    /// Attach a richer classification source (RBAC scope / related sessions /
    /// shaped context).
    pub fn with_classification_source(
        mut self,
        source: Arc<dyn ChannelClassificationSource>,
    ) -> Self {
        self.classification = source;
        self
    }

    /// Attach the personal-assistant role so private DMs disambiguate + pin a
    /// workspace before acting.
    pub fn with_personal_assistant(mut self, role: Arc<PersonalAssistantRole>) -> Self {
        self.personal_assistant = Some(role);
        self
    }

    /// Override how the sender's ah_user_id is resolved (defaults to the
    /// platform user id, falling back to the display sender).
    pub fn with_user_resolver(
        mut self,
        resolver: Arc<dyn Fn(&InboundMessage) -> String + Send + Sync>,
    ) -> Self {
        self.resolve_user_id = resolver;
        self
    }

    /// `true` when this inbound arrived on a private 1:1 DM.
    ///
    /// Only an explicit [`ChatKind::Private`] takes the personal-assistant DM
    /// path.  A message with no chat-kind (thread-style networks such as
    /// GitHub/GitLab/Linear issues/PRs and email, which the dispatcher already
    /// bound to a project/workspace) is workspace-pinned, not a DM — so it must
    /// NOT be classified as personal-assistant.
    fn is_dm(message: &InboundMessage) -> bool {
        message
            .conversation
            .as_ref()
            .and_then(|c| c.chat_kind)
            .map(|k| matches!(k, ChatKind::Private))
            .unwrap_or(false)
    }

    /// Build the pinned-workspace routing from the channel registration.
    fn workspace_pinned_routing(ctx: &HandlerContext) -> ChannelRouting {
        let workspace_id = ctx
            .registration
            .workspace()
            .map(str::to_string)
            .unwrap_or_else(|| "default".to_string());
        ChannelRouting::WorkspacePinned {
            org_id: ctx.tenant.org_id().to_string(),
            workspace_id,
            workspace_project_summary: ctx.registration.model().map(str::to_string),
        }
    }
}

#[async_trait::async_trait]
impl<L: ManagerLlm + 'static> MessageHandler for ManagerChannelHandler<L> {
    async fn handle(
        &self,
        message: &InboundMessage,
        ctx: &HandlerContext,
    ) -> anyhow::Result<Option<HandlerReply>> {
        let is_dm = Self::is_dm(message);
        let (conversation_unit, outbound_affordance) =
            classify_channel_shape(&message.channel_type, is_dm);
        let scope = self.classification.authorization_scope(message, ctx);
        let related_sessions = self.classification.related_sessions(message, ctx);
        let conversation_context = self.classification.conversation_context(message, ctx);

        // Deliverable 1: select the routing (and hence the template).  A private
        // DM with a personal-assistant role goes through the disambiguation
        // path; everything else is workspace-pinned.
        let routing = if is_dm {
            match self.personal_assistant.as_ref() {
                Some(role) => self.resolve_dm_routing(role, message, ctx).await?,
                // No PA role wired up: fall back to treating the DM as pinned to
                // the channel registration's workspace (single-user setups).
                None => Self::workspace_pinned_routing(ctx),
            }
        } else {
            Self::workspace_pinned_routing(ctx)
        };

        let classification = ChannelClassification {
            inbound_message: message.content.clone(),
            conversation_unit,
            conversation_context,
            channel_type: message.channel_type.clone(),
            sender_identity: message.sender.clone(),
            authorization_scope: scope,
            outbound_affordance,
            related_sessions,
            routing,
        };

        // If the DM needs disambiguation, the resolver already returned the
        // picker prompt via `resolve_dm_routing`; here we just run the LLM over
        // the assembled prompt.  The Personal-Assistant template instructs the
        // Manager to ask which workspace when `{{PINNED_WORKSPACE}}` is empty
        // and the reachable set has several entries.
        let outcome = self.framework.decide(&classification, &self.shared).await?;

        // Deliverable 3 (act path): once the DM has a pinned workspace and the
        // Manager chose an actionable direction, dispatch a sub-prompt into it.
        if let (
            Some(role),
            ChannelRouting::PersonalAssistantDm {
                pinned_workspace: Some(pin),
                ..
            },
        ) = (self.personal_assistant.as_ref(), &classification.routing)
        {
            if let Some(prompt) = actionable_sub_prompt(&outcome.chosen) {
                role.dispatch_sub_prompt(pin, &prompt)
                    .await
                    .map_err(|e| anyhow::anyhow!("personal-assistant dispatch failed: {e}"))?;
            }
        }

        let reply = manager_reply_text(&outcome.chosen)
            .unwrap_or_else(|| "I've noted your message.".to_string());
        Ok(Some(HandlerReply::text(reply)))
    }
}

impl<L: ManagerLlm> ManagerChannelHandler<L> {
    /// Resolve the DM routing via the personal-assistant role: an existing pin
    /// wins; a single reachable workspace auto-pins; otherwise the routing
    /// carries the reachable set so the prompt asks the user to disambiguate.
    async fn resolve_dm_routing(
        &self,
        role: &PersonalAssistantRole,
        message: &InboundMessage,
        ctx: &HandlerContext,
    ) -> anyhow::Result<ChannelRouting> {
        let user_id = (self.resolve_user_id)(message);
        let dm_session_id = ctx.session_id.clone();

        let reachable = role
            .list_workspaces(&user_id)
            .await
            .map_err(|e| anyhow::anyhow!("list-workspaces failed: {e}"))?;

        let resolution = role
            .resolve(&dm_session_id, &user_id)
            .await
            .map_err(|e| anyhow::anyhow!("workspace resolution failed: {e}"))?;

        let pinned_workspace = match resolution {
            DmResolution::Resolved { workspace, .. } => Some(workspace),
            DmResolution::NeedsDisambiguation { .. } => None,
        };

        Ok(ChannelRouting::PersonalAssistantDm {
            reachable_workspaces: reachable
                .into_iter()
                .map(|w| ReachableWorkspace {
                    org_id: w.org_id,
                    workspace_id: w.workspace_id,
                    display_name: w.display_name,
                    recent_activity: w.recent_activity,
                })
                .collect(),
            pinned_workspace: pinned_workspace.map(|p| WorkspacePin {
                org_id: p.org_id,
                workspace_id: p.workspace_id,
            }),
        })
    }
}

/// The text the Manager's chosen action delivers back onto the channel.
fn manager_reply_text(action: &ah_manager_agent::decision::ManagerAction) -> Option<String> {
    match action.kind() {
        ManagerActionKind::Continue | ManagerActionKind::ContinueWhileAskingAsync => {
            action.message.clone()
        }
        ManagerActionKind::AnswerBlockingQuestion => action.answer.clone(),
        ManagerActionKind::MakeProductDecision => action.decision.clone(),
        // Neither sends anything: the reply says why.
        ManagerActionKind::Reframe | ManagerActionKind::PassOn => action.reason.clone(),
    }
}

/// The sub-prompt (if any) the personal assistant should dispatch into the
/// pinned workspace for an actionable Manager decision.
fn actionable_sub_prompt(action: &ah_manager_agent::decision::ManagerAction) -> Option<String> {
    match action.kind() {
        ManagerActionKind::Continue | ManagerActionKind::ContinueWhileAskingAsync => {
            action.message.clone()
        }
        ManagerActionKind::MakeProductDecision => action.decision.clone(),
        // Answering a blocking question is delivered to the session directly by
        // the answer path, not a fresh sub-prompt dispatch.
        ManagerActionKind::AnswerBlockingQuestion => None,
        // A reframe or a pass-on leaves the question with the developer: no
        // work is dispatched for it.
        ManagerActionKind::Reframe | ManagerActionKind::PassOn => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::channel_registry::ChannelRegistration;
    use ah_core::communication::ConversationContext;
    use ah_lib_loader::AhLib;
    use ah_local_db::TenantContext;
    use ah_manager_agent::decision::{
        InMemoryDmWorkspacePinStore, InMemoryWorkspaceDirectory, ManagerSituation, PromptAssembler,
        RecordingSubPromptDispatcher, ScriptedManagerLlm,
    };
    use std::collections::HashMap;

    fn registration(workspace: &str) -> ChannelRegistration {
        let mut config = HashMap::new();
        config.insert("workspace".to_string(), workspace.to_string());
        ChannelRegistration {
            channel_type: "telegram".to_string(),
            config,
            registered_at: "2026-07-02T00:00:00Z".to_string(),
        }
    }

    fn ctx(workspace: &str) -> HandlerContext {
        HandlerContext::new(
            "dm-session-1".to_string(),
            registration(workspace),
            TenantContext::default(),
        )
    }

    fn group_message(text: &str) -> InboundMessage {
        InboundMessage {
            content: text.to_string(),
            sender: "alice".to_string(),
            platform_user_id: Some("u-1".to_string()),
            channel_type: "telegram".to_string(),
            conversation: Some(ConversationContext {
                conversation_id: "chat-42".to_string(),
                chat_kind: Some(ChatKind::Group),
                ..Default::default()
            }),
            timestamp: 0,
            mentions: vec![],
            reply_to: None,
        }
    }

    fn dm_message(text: &str) -> InboundMessage {
        InboundMessage {
            content: text.to_string(),
            sender: "alice".to_string(),
            platform_user_id: Some("u-1".to_string()),
            channel_type: "telegram".to_string(),
            conversation: Some(ConversationContext {
                conversation_id: "dm-99".to_string(),
                chat_kind: Some(ChatKind::Private),
                ..Default::default()
            }),
            timestamp: 0,
            mentions: vec![],
            reply_to: None,
        }
    }

    fn framework(llm: ScriptedManagerLlm) -> ChannelDecisionFramework<ScriptedManagerLlm> {
        ChannelDecisionFramework::new(PromptAssembler::new(AhLib::embedded()), llm)
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn group_message_routes_to_channel_message_prompt() {
        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::ChannelMessage,
            r#"{"action":"continue","message":"parser is 60% done"}"#,
        );
        let handler = ManagerChannelHandler::new(
            framework(llm),
            ChannelSharedContext::with_spec_root("/repo/specs"),
        );
        let reply = handler
            .handle(&group_message("@bot status?"), &ctx("acme/web"))
            .await
            .expect("handle")
            .expect("reply");
        assert_eq!(reply.content, "parser is 60% done");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn dm_with_single_workspace_auto_pins_and_dispatches() {
        let dispatcher = Arc::new(RecordingSubPromptDispatcher::new());
        let directory = Arc::new(InMemoryWorkspaceDirectory::new().with_user(
            "u-1",
            vec![ReachableWorkspace {
                org_id: "t-1".to_string(),
                workspace_id: "acme/web".to_string(),
                display_name: "acme/web".to_string(),
                recent_activity: None,
            }],
        ));
        let pins = Arc::new(InMemoryDmWorkspacePinStore::new());
        let role = Arc::new(PersonalAssistantRole::new(
            directory,
            pins,
            dispatcher.clone(),
        ));

        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::PersonalAssistantMessage,
            r#"{"action":"continue","message":"running the test suite in acme/web"}"#,
        );
        let handler = ManagerChannelHandler::new(
            framework(llm),
            ChannelSharedContext::with_spec_root("/repo/specs"),
        )
        .with_personal_assistant(role);

        let reply = handler
            .handle(&dm_message("run the tests"), &ctx("ignored"))
            .await
            .expect("handle")
            .expect("reply");
        assert!(reply.content.contains("acme/web"));
        // Acted in the resolved workspace.
        let calls = dispatcher.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0.workspace_id, "acme/web");
    }
}
