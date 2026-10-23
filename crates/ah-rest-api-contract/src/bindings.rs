// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Binding budgets and conversation dispatches (campaign milestone WA5).
//!
//! - A **binding** is what starts launches on its own: a schedule
//!   (`schedule:<id>`) or a conversation channel (`conversation:<channel-id>`).
//!   Its budget is a lifetime spend
//!   ceiling over every task it admitted, their child sessions included
//!   (`specs/Execution-Profiles.md` § "Binding budgets").
//! - A **conversation dispatch** is one inbound chat or email message that
//!   became a task through admission, with its reply and the receipt of its
//!   delivery (`specs/External-Conversation-Routing.md` § "Conversation
//!   dispatch").

use serde::{Deserialize, Serialize};

use crate::types::{BudgetUnit, SessionStatus};

/// `PUT /api/v1/binding-budgets/{binding}`: set (or top up) a binding's
/// lifetime spend ceiling.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutBindingBudgetRequest {
    /// What the ceiling counts (`tokens` by default).
    #[serde(default)]
    pub unit: BudgetUnit,
    /// The ceiling, positive. Raising it is the top-up.
    pub total: f64,
}

/// One session of a binding's task, as the ledger counts it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BindingLedgerSession {
    /// The session.
    pub session_id: String,
    /// Its status.
    pub status: SessionStatus,
    /// Whether it is a child session (an SDK sub-session or an operation's
    /// session) rather than the task's own.
    pub child: bool,
    /// What it spent, in the ledger's unit.
    pub spent: f64,
    /// Whether it has finished, as far as spend is concerned.
    pub terminal: bool,
}

/// One task a binding admitted, with its sessions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BindingLedgerTask {
    /// The task.
    pub task_id: String,
    /// The contract it was admitted under.
    pub contract_id: String,
    /// What its sessions spent, children included.
    pub spent: f64,
    /// What its children spent (included in `spent`).
    pub child_spent: f64,
    /// Its sessions.
    pub sessions: Vec<BindingLedgerSession>,
}

/// Work a binding admitted that has not finished: it keeps running when the
/// budget is exhausted (the failure mode is "the next launch is refused",
/// never "the running work is killed"), and it stays listed here so an
/// operator can see what is still owed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UnfinishedObligation {
    /// The task.
    pub task_id: String,
    /// The unfinished session.
    pub session_id: String,
    /// Its status.
    pub status: SessionStatus,
    /// Whether it is a child session.
    pub child: bool,
}

/// `GET /api/v1/binding-budgets/{binding}`: the ceiling, what the binding's
/// tasks spent (children included), and what is still unfinished.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BindingLedger {
    /// The binding.
    pub binding: String,
    /// The unit of every amount.
    pub unit: BudgetUnit,
    /// The ceiling; absent when the binding has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    /// What every session of every task spent.
    pub spent: f64,
    /// What child sessions spent (included in `spent`).
    pub child_spent: f64,
    /// `total - spent`; absent without a ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    /// Whether further launches are refused (`remaining <= 0`).
    pub exhausted: bool,
    /// Sessions whose usage could not be priced in the unit.
    pub unpriced_sessions: usize,
    /// The binding's tasks, oldest first.
    pub tasks: Vec<BindingLedgerTask>,
    /// Sessions of the binding's tasks that have not finished.
    pub unfinished_obligations: Vec<UnfinishedObligation>,
}

/// Where a conversation dispatch is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum ConversationDispatchState {
    /// Recorded; its task is being admitted.
    Launching,
    /// Its task runs.
    Running,
    /// Admission refused the task; the refusal is the reply.
    Refused,
    /// The task finished; the reply waits for its turn.
    Ready,
    /// The task finished and the reply waits for approval.
    Draft,
    /// The draft was approved; it waits for its turn.
    Approved,
    /// The draft was rejected; nothing is sent.
    Rejected,
    /// The reply was sent (`outboundMessageId` is its receipt).
    Delivered,
}

impl ConversationDispatchState {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Launching => "launching",
            Self::Running => "running",
            Self::Refused => "refused",
            Self::Ready => "ready",
            Self::Draft => "draft",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Delivered => "delivered",
        }
    }

    /// Parse the stored spelling.
    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::Launching,
            Self::Running,
            Self::Refused,
            Self::Ready,
            Self::Draft,
            Self::Approved,
            Self::Rejected,
            Self::Delivered,
        ]
        .into_iter()
        .find(|state| state.as_str() == value)
    }

    /// Whether the dispatch no longer holds its conversation's later replies
    /// back.
    pub fn is_settled(self) -> bool {
        matches!(self, Self::Delivered | Self::Rejected)
    }
}

/// One inbound conversation message dispatched onto task creation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConversationDispatch {
    /// `cdp_…`.
    pub id: String,
    /// The channel that received the message and posts its reply: its
    /// `channels` row (`/api/v1/manager/channels/{id}`), or the channel type
    /// of a registration that has none. Its binding is
    /// `conversation:<channelId>`.
    pub channel_id: String,
    /// The network (`telegram`, `email`, …).
    pub channel_type: String,
    /// The conversation on that network, as this channel sees it.
    pub conversation_id: String,
    /// Its position in the conversation: replies are delivered in this order.
    pub seq: i64,
    /// `autonomous`, or `draft` (a reply waits for approval).
    pub approval: String,
    /// Where it is.
    pub state: ConversationDispatchState,
    /// The task the message created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// The reply (the task's answer, or the refusal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    /// Why admission refused the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    /// Who approved or rejected the draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    /// The receipt of the delivered reply: its `channel_messages` row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound_message_id: Option<i64>,
    /// When the reply was delivered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<String>,
    /// When the message was dispatched.
    pub created_at: String,
}

/// `GET /api/v1/conversation-dispatches`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConversationDispatchList {
    /// The dispatches, oldest first.
    pub items: Vec<ConversationDispatch>,
}
