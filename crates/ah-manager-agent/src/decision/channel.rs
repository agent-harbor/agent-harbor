// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager-Decision-Making **M5** — channel-message prompt wiring and the
//! Personal-Assistant DM role.
//!
//! This is the *decide* half for inbound channel messages: given the
//! dispatcher's **existing classification** of an inbound message
//! ([`ChannelClassification`]), pick the right situation/template
//! ([`ManagerSituation::ChannelMessage`] vs
//! [`ManagerSituation::PersonalAssistantMessage`]), assemble the prompt
//! injecting the parametric variables, ask the [`ManagerLlm`] boundary, and
//! parse the response into a typed [`ManagerAction`].
//!
//! Per `specs/Manager-Agent-Invocations.md` §"Channel prompts — why one
//! parametric core, not one per platform" and
//! `specs/External-Conversation-Routing.md`, everything **below** the
//! Manager — platform, mention/attention model, outbound rendering — is already
//! resolved by the dispatcher/adapter before the Manager is invoked. What
//! survives to the prompt is a small set of injectable variables:
//!
//! - the conversation unit ([`ConversationUnit`] — `SlidingWindow` |
//!   `BoundedThread`) and the shaped conversation context,
//! - the platform / channel type (tone & affordance hint only),
//! - the sender identity + resolved RBAC authorization scope,
//! - the pinned workspace (for the workspace-pinned path), or the set of
//!   reachable workspaces + the DM's session pin (for the personal-assistant
//!   path),
//! - the related task(s)/session(s) and the outbound affordance.
//!
//! The routing choice is a single predicate: a message pinned to one workspace
//! (a group/room chat, an issue-tracker/PR/MR thread, or an email thread) goes
//! to the parametric `Channel-Message` template; a private 1:1 DM that is *not*
//! pinned to a single workspace goes to the `Personal-Assistant-Message`
//! template — a distinct handler because the Manager may have to **disambiguate
//! which workspace** and then dispatch into it (this "can't be the same
//! handler" per `External-Conversation-Routing.md`).
//!
//! # Determinism
//!
//! As with the rest of the initiative the only non-deterministic seam is the
//! LLM ([`ManagerLlm`]); tests drive it with
//! [`ScriptedManagerLlm`](crate::decision::ScriptedManagerLlm).

use crate::decision::action::{ManagerAction, ParseActionError};
use crate::decision::llm::{ManagerLlm, ManagerLlmError};
use crate::decision::prompt::{AssembledPrompt, PromptAssembler, PromptError};
use crate::decision::situation::ManagerSituation;

/// The conversation unit the dispatcher classified the inbound message under.
///
/// Mirrors `External-Conversation-Routing.md` §"ConversationUnit": chat-style
/// rooms deliver a sliding window of recent messages; thread-style
/// issues/PRs/pages/emails deliver the full bounded thread. The Manager prompt
/// interprets `{{CONVERSATION_UNIT}}` to know whether `{{CONVERSATION_CONTEXT}}`
/// is a recent window or a whole thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationUnit {
    /// Chat-style: the room is the conversation; the context is the recent
    /// window of un-addressed messages plus the addressed one.
    SlidingWindow,
    /// Thread-style: the issue / PR / page / email thread IS the conversation;
    /// the context is the full thread body + comments.
    BoundedThread,
}

impl ConversationUnit {
    /// The stable wire tag injected into `{{CONVERSATION_UNIT}}`.
    pub fn tag(self) -> &'static str {
        match self {
            ConversationUnit::SlidingWindow => "SlidingWindow",
            ConversationUnit::BoundedThread => "BoundedThread",
        }
    }
}

/// The resolved RBAC authorization scope for the inbound sender.
///
/// The dispatcher resolves this from `chat_rbac_mappings`
/// (`External-Conversation-Routing.md` §"RBAC role-mapping framework") before
/// the Manager is invoked. `Deny` short-circuits: the Manager is told not to
/// act on instructions from a sender it may not obey.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationScope {
    /// May administer the workspace (full instruction authority).
    Admin,
    /// May instruct the agent (the default when the mapping table is empty).
    Operator,
    /// Read-only — may query status but not steer.
    Viewer,
    /// Not permitted to instruct the agent here; the prompt is told to refuse.
    Deny,
}

impl AuthorizationScope {
    /// The stable wire tag injected into `{{AUTHORIZATION_SCOPE}}`.
    pub fn tag(self) -> &'static str {
        match self {
            AuthorizationScope::Admin => "admin",
            AuthorizationScope::Operator => "operator",
            AuthorizationScope::Viewer => "viewer",
            AuthorizationScope::Deny => "deny",
        }
    }

    /// `true` when the sender is not permitted to instruct the agent here.
    pub fn is_denied(self) -> bool {
        matches!(self, AuthorizationScope::Deny)
    }
}

/// The outbound affordance the adapter offers for replying on this channel.
///
/// The dispatcher/adapter resolves this before invoking the Manager; the prompt
/// interprets `{{OUTBOUND_AFFORDANCE}}` to know whether it replies in the room,
/// posts a comment on the thread, or replies to the email.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundAffordance {
    /// Reply in the same room (group/room chat).
    ReplyInRoom,
    /// Post a new comment on the same thread (issue/PR/MR/page).
    PostCommentOnThread,
    /// Reply to the email thread.
    EmailReply,
    /// Reply in the private DM (personal-assistant path).
    DmReply,
}

impl OutboundAffordance {
    /// The stable wire tag injected into `{{OUTBOUND_AFFORDANCE}}`.
    pub fn tag(self) -> &'static str {
        match self {
            OutboundAffordance::ReplyInRoom => "reply-in-room",
            OutboundAffordance::PostCommentOnThread => "post-comment-on-thread",
            OutboundAffordance::EmailReply => "email-reply",
            OutboundAffordance::DmReply => "dm-reply",
        }
    }
}

/// One workspace the personal-assistant path can reach for the DM user.
///
/// Populated by the dispatcher from the user→workspace reachability set
/// (tenant/RBAC); rendered into `{{USER_TENANTS_WORKSPACES}}` so the Manager
/// can disambiguate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachableWorkspace {
    /// Owning tenant id.
    pub org_id: String,
    /// Workspace id.
    pub workspace_id: String,
    /// Human-readable label (e.g. `"acme/web"`).
    pub display_name: String,
    /// A short note about recent activity, shown to help disambiguation.
    pub recent_activity: Option<String>,
}

/// One related task/session and its state, injected into
/// `{{RELATED_TASKS_SESSIONS}}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedSession {
    /// The session id.
    pub session_id: String,
    /// A short human-readable state (e.g. `"awaiting input"`, `"running"`).
    pub state: String,
}

/// Whether the inbound message is pinned to a single workspace (a channel /
/// thread / email) or arrived on a private 1:1 DM that is not pinned to one
/// workspace.
///
/// This is the classification the dispatcher already computes; the situation
/// (and hence the template) is selected purely from it (deliverable 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelRouting {
    /// Workspace-pinned channel message → `Channel-Message.md`.
    WorkspacePinned {
        /// The pinned tenant.
        org_id: String,
        /// The pinned workspace.
        workspace_id: String,
        /// A short summary of the workspace/project.
        workspace_project_summary: Option<String>,
    },
    /// Private 1:1 DM not pinned to a single workspace →
    /// `Personal-Assistant-Message.md`.
    PersonalAssistantDm {
        /// The workspaces the user can reach (rendered for disambiguation).
        reachable_workspaces: Vec<ReachableWorkspace>,
        /// The workspace this DM session is already pinned to, if any.
        pinned_workspace: Option<WorkspacePin>,
    },
}

/// A `(tenant, workspace)` pin persisted for a DM session so repeated messages
/// don't re-ask which workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePin {
    /// Owning tenant id.
    pub org_id: String,
    /// Workspace id.
    pub workspace_id: String,
}

/// The dispatcher's classification of an inbound channel message, carrying the
/// parametric variables the Manager prompt needs (deliverable 2).
///
/// Every field is resolved by the dispatcher/adapter *before* the Manager is
/// invoked — there are **no new per-platform prompt forks**; the one parametric
/// `Channel-Message` template (plus the one `Personal-Assistant-Message`
/// carve-out) covers group chat, issue-tracker/PR threads, and email.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelClassification {
    /// The triggering inbound message body.
    pub inbound_message: String,
    /// The conversation unit (`SlidingWindow` | `BoundedThread`).
    pub conversation_unit: ConversationUnit,
    /// The shaped conversation context — recent window, or full thread.
    pub conversation_context: String,
    /// The platform / channel type (tone & affordance hint only).
    pub channel_type: String,
    /// The display-friendly sender identity.
    pub sender_identity: String,
    /// The resolved RBAC authorization scope for the sender.
    pub authorization_scope: AuthorizationScope,
    /// The outbound affordance the adapter offers.
    pub outbound_affordance: OutboundAffordance,
    /// Related task(s)/session(s) and their state.
    pub related_sessions: Vec<RelatedSession>,
    /// Whether the message is workspace-pinned or a personal-assistant DM.
    pub routing: ChannelRouting,
}

impl ChannelClassification {
    /// The situation (and hence the template) this classification maps to
    /// (deliverable 1): workspace-pinned → the parametric
    /// [`ChannelMessage`](ManagerSituation::ChannelMessage); a private DM not
    /// pinned to one workspace → the
    /// [`PersonalAssistantMessage`](ManagerSituation::PersonalAssistantMessage)
    /// carve-out.
    pub fn situation(&self) -> ManagerSituation {
        match self.routing {
            ChannelRouting::WorkspacePinned { .. } => ManagerSituation::ChannelMessage,
            ChannelRouting::PersonalAssistantDm { .. } => {
                ManagerSituation::PersonalAssistantMessage
            }
        }
    }

    /// `true` when this classification takes the personal-assistant handler
    /// (a private DM not pinned to a single workspace).
    pub fn is_personal_assistant(&self) -> bool {
        matches!(self.routing, ChannelRouting::PersonalAssistantDm { .. })
    }
}

/// The result of a channel decision: which situation was surfaced, the
/// assembled prompt, and the parsed action the Manager chose.
#[derive(Debug, Clone)]
pub struct ChannelDecisionOutcome {
    /// The situation the classification mapped to.
    pub situation: ManagerSituation,
    /// The assembled prompt (cache prefix + full).
    pub prompt: AssembledPrompt,
    /// The action the Manager chose (parsed from its response).
    pub chosen: ManagerAction,
}

/// Errors from running the channel decision pipeline.
#[derive(Debug, thiserror::Error)]
pub enum ChannelDecisionError {
    /// Prompt assembly failed (missing template, unfilled placeholder).
    #[error(transparent)]
    Prompt(#[from] PromptError),
    /// The Manager LLM boundary failed.
    #[error(transparent)]
    Llm(#[from] ManagerLlmError),
    /// The Manager's response could not be parsed into an action.
    #[error(transparent)]
    Parse(#[from] ParseActionError),
}

/// The channel decision framework (deliverables 1 + 2).
///
/// Selects the situation from the dispatcher's classification, assembles the
/// parametric prompt injecting the classification variables, asks the LLM, and
/// parses the response.
pub struct ChannelDecisionFramework<L: ManagerLlm> {
    assembler: PromptAssembler,
    llm: L,
}

impl<L: ManagerLlm> ChannelDecisionFramework<L> {
    /// Build the framework over a prompt assembler and an LLM boundary.
    pub fn new(assembler: PromptAssembler, llm: L) -> Self {
        Self { assembler, llm }
    }

    /// Assemble the channel/personal-assistant prompt for `classification`,
    /// injecting the parametric variables. `spec_root`, `user_preferences`,
    /// `instructions_inbox`, and `available_cli_tools` are the system-supplied
    /// context shared with the rest of the Manager framework.
    pub fn assemble(
        &self,
        classification: &ChannelClassification,
        shared: &ChannelSharedContext,
    ) -> Result<AssembledPrompt, PromptError> {
        self.assembler.assemble_channel(classification, shared)
    }

    /// Run the full decide pipeline for an inbound channel message.
    pub async fn decide(
        &self,
        classification: &ChannelClassification,
        shared: &ChannelSharedContext,
    ) -> Result<ChannelDecisionOutcome, ChannelDecisionError> {
        let situation = classification.situation();
        let prompt = self.assembler.assemble_channel(classification, shared)?;
        let response = self.llm.respond(situation, &prompt.full).await?;
        let chosen = ManagerAction::parse(&response)?;
        Ok(ChannelDecisionOutcome {
            situation,
            prompt,
            chosen,
        })
    }
}

/// The system-supplied context shared across channel invocations — the pieces
/// that are not part of the per-message classification (spec root, user
/// preferences, instructions inbox, available CLI tools).
#[derive(Debug, Clone, Default)]
pub struct ChannelSharedContext {
    /// The project spec-root location (`{{SPEC_ROOT}}`).
    pub spec_root: Option<String>,
    /// User preferences (`{{USER_PREFERENCES}}`).
    pub user_preferences: Option<String>,
    /// The instructions inbox contents (`{{INSTRUCTIONS_INBOX}}`).
    pub instructions_inbox: Option<String>,
    /// The available CLI tools (`{{AVAILABLE_CLI_TOOLS}}`), one per entry. For
    /// the personal-assistant path these include the list-workspaces and
    /// dispatch-sub-prompt tools.
    pub available_cli_tools: Vec<String>,
}

impl ChannelSharedContext {
    /// A context anchored to `spec_root`, otherwise empty.
    pub fn with_spec_root(spec_root: impl Into<String>) -> Self {
        Self {
            spec_root: Some(spec_root.into()),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::llm::ScriptedManagerLlm;
    use ah_lib_loader::AhLib;

    fn assembler() -> PromptAssembler {
        PromptAssembler::new(AhLib::embedded())
    }

    fn workspace_pinned_classification() -> ChannelClassification {
        ChannelClassification {
            inbound_message: "@bot what's the status of the parser work?".into(),
            conversation_unit: ConversationUnit::SlidingWindow,
            conversation_context: "alice: kicked off the parser\nbob: any updates?".into(),
            channel_type: "telegram".into(),
            sender_identity: "alice (tg:12345)".into(),
            authorization_scope: AuthorizationScope::Operator,
            outbound_affordance: OutboundAffordance::ReplyInRoom,
            related_sessions: vec![RelatedSession {
                session_id: "s-1".into(),
                state: "running".into(),
            }],
            routing: ChannelRouting::WorkspacePinned {
                org_id: "t-1".into(),
                workspace_id: "acme/web".into(),
                workspace_project_summary: Some("The web frontend".into()),
            },
        }
    }

    fn dm_classification(pin: Option<WorkspacePin>) -> ChannelClassification {
        ChannelClassification {
            inbound_message: "please run the test suite".into(),
            conversation_unit: ConversationUnit::SlidingWindow,
            conversation_context: "(dm history)".into(),
            channel_type: "telegram".into(),
            sender_identity: "alice (tg:12345)".into(),
            authorization_scope: AuthorizationScope::Operator,
            outbound_affordance: OutboundAffordance::DmReply,
            related_sessions: vec![],
            routing: ChannelRouting::PersonalAssistantDm {
                reachable_workspaces: vec![
                    ReachableWorkspace {
                        org_id: "t-1".into(),
                        workspace_id: "acme/web".into(),
                        display_name: "acme/web".into(),
                        recent_activity: Some("active 5m ago".into()),
                    },
                    ReachableWorkspace {
                        org_id: "t-1".into(),
                        workspace_id: "acme/infra".into(),
                        display_name: "acme/infra".into(),
                        recent_activity: None,
                    },
                ],
                pinned_workspace: pin,
            },
        }
    }

    #[test]
    fn workspace_pinned_selects_channel_message() {
        let c = workspace_pinned_classification();
        assert_eq!(c.situation(), ManagerSituation::ChannelMessage);
        assert!(!c.is_personal_assistant());
    }

    #[test]
    fn private_dm_selects_personal_assistant() {
        let c = dm_classification(None);
        assert_eq!(c.situation(), ManagerSituation::PersonalAssistantMessage);
        assert!(c.is_personal_assistant());
    }

    #[tokio::test]
    async fn channel_message_prompt_injects_parametric_variables() {
        let c = workspace_pinned_classification();
        let shared = ChannelSharedContext::with_spec_root("/repo/specs/Public");
        let prompt = assembler().assemble_channel(&c, &shared).expect("assemble");

        // The static instruction body is in the cache prefix (still holding
        // placeholders), the injected classification is in the full prompt.
        assert!(prompt.cache_prefix.contains("Channel Message"));
        assert!(prompt.cache_prefix.contains("{{CONVERSATION_UNIT}}"));

        assert!(prompt.full.contains("SlidingWindow"));
        assert!(prompt.full.contains("what's the status of the parser work?"));
        assert!(prompt.full.contains("acme/web"));
        assert!(prompt.full.contains("reply-in-room"));
        assert!(prompt.full.contains("operator"));
        assert!(prompt.full.contains("s-1"));
        assert!(prompt.full.contains("/repo/specs/Public"));
        // No dangling channel placeholders survive.
        assert!(!prompt.full.contains("{{INBOUND_MESSAGE}}"));
        assert!(!prompt.full.contains("{{OUTBOUND_AFFORDANCE}}"));
        assert!(!prompt.full.contains("{{TENANT_ID}}"));
    }

    #[tokio::test]
    async fn personal_assistant_prompt_injects_reachable_workspaces() {
        let c = dm_classification(None);
        let mut shared = ChannelSharedContext::with_spec_root("/repo/specs/Public");
        shared.available_cli_tools = vec!["list-workspaces".into(), "dispatch-sub-prompt".into()];
        let prompt = assembler().assemble_channel(&c, &shared).expect("assemble");

        assert!(prompt.full.contains("acme/web"));
        assert!(prompt.full.contains("acme/infra"));
        assert!(prompt.full.contains("list-workspaces"));
        assert!(prompt.full.contains("dispatch-sub-prompt"));
        // An empty pin renders as an explicit marker rather than a dangling var.
        assert!(!prompt.full.contains("{{PINNED_WORKSPACE}}"));
        assert!(!prompt.full.contains("{{USER_TENANTS_WORKSPACES}}"));
    }

    #[tokio::test]
    async fn personal_assistant_prompt_shows_existing_pin() {
        let c = dm_classification(Some(WorkspacePin {
            org_id: "t-1".into(),
            workspace_id: "acme/web".into(),
        }));
        let shared = ChannelSharedContext::with_spec_root("/repo/specs/Public");
        let prompt = assembler().assemble_channel(&c, &shared).expect("assemble");
        assert!(prompt.full.contains("acme/web"));
    }

    #[tokio::test]
    async fn decide_selects_situation_and_parses_action() {
        let c = workspace_pinned_classification();
        let shared = ChannelSharedContext::with_spec_root("/repo/specs/Public");
        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::ChannelMessage,
            r#"On it. {"action":"continue","message":"parser work is 60% done; continuing"}"#,
        );
        let fw = ChannelDecisionFramework::new(assembler(), llm);
        let out = fw.decide(&c, &shared).await.expect("decide");
        assert_eq!(out.situation, ManagerSituation::ChannelMessage);
        assert_eq!(
            out.chosen.kind(),
            crate::decision::ManagerActionKind::Continue
        );
    }

    /// The sender's resolved scope reaches the prompt beside their identity,
    /// as its stable wire tag, for every scope the dispatcher resolves.
    #[test]
    fn the_senders_authorization_scope_reaches_the_prompt() {
        let shared = ChannelSharedContext::with_spec_root("/repo/specs/Public");
        for (scope, tag) in [
            (AuthorizationScope::Admin, "admin"),
            (AuthorizationScope::Operator, "operator"),
            (AuthorizationScope::Viewer, "viewer"),
            (AuthorizationScope::Deny, "deny"),
        ] {
            assert_eq!(scope.tag(), tag);
            let mut c = workspace_pinned_classification();
            c.authorization_scope = scope;
            let prompt = assembler().assemble_channel(&c, &shared).expect("assemble");
            assert!(
                prompt.full.contains(&format!("alice (tg:12345) / {tag}\n")),
                "{scope:?} is not shown beside the sender"
            );
        }
    }
}
