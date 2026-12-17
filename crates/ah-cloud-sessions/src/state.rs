// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fixed states of a cloud task (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § States (CLD-AREQ2)), shared by every service (`specs/Cloud-Environments.md`
//! CENV-AREQ4): each service maps what it reports onto [`CloudState`] with
//! its own pure function, and a state it cannot report is
//! [`CloudState::Unknown`], never guessed.
//!
//! Moved here from `ah-claude-cloud` (CENV-M4); `ah_claude_cloud::state`
//! re-exports these types, so its paths are unchanged.
//! [`CloudState::of_rule`] keeps the numbering of Claude Code's state table.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A cloud session's state. Serialised kebab-case (`waiting-approval`, …).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloudState {
    Running,
    WaitingApproval,
    WaitingLimit,
    WaitingGithub,
    Idle,
    Finished,
    Archived,
    Failed,
    Unknown,
}

impl CloudState {
    /// Every state, in the spec's order.
    pub const ALL: [CloudState; 9] = [
        Self::Running,
        Self::WaitingApproval,
        Self::WaitingLimit,
        Self::WaitingGithub,
        Self::Idle,
        Self::Finished,
        Self::Archived,
        Self::Failed,
        Self::Unknown,
    ];

    /// The kebab-case name, as serialised.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingApproval => "waiting-approval",
            Self::WaitingLimit => "waiting-limit",
            Self::WaitingGithub => "waiting-github",
            Self::Idle => "idle",
            Self::Finished => "finished",
            Self::Archived => "archived",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    /// The state the spec table's row `rule` (1 to 11) gives.
    pub fn of_rule(rule: u8) -> Option<Self> {
        Some(match rule {
            1 => Self::Archived,
            2 => Self::Failed,
            3 => Self::WaitingGithub,
            4 => Self::WaitingApproval,
            5 | 6 => Self::Running,
            7 => Self::WaitingLimit,
            8 => Self::Finished,
            9 => Self::Idle,
            10 => Self::Unknown,
            11 => Self::Running,
            _ => return None,
        })
    }
}

impl std::fmt::Display for CloudState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A pending tool approval.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingAction {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The command, when a `control_request` for a Bash-like tool gives one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Text describing the request (string values of the approval's details
    /// other than the tool input), used only by
    /// `is_repository_attach_approval`; not serialised.
    #[serde(skip)]
    pub request_text: String,
    /// The tool's input as the request gives it (`ah cloud approve` echoes
    /// it as `updatedInput`); not serialised, since it may hold anything.
    #[serde(skip)]
    pub input: Option<Value>,
}

/// Why a session is `unknown`: the field and the value that caused it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnknownCause {
    /// The field path, e.g. `worker_status` or
    /// `external_metadata.rate_limit_info.status`.
    pub field: String,
    /// The value, or `None` when the field was absent.
    pub value: Option<String>,
}

/// The output of a service's state mapping (Claude Code's is
/// `ah_claude_cloud::state::derive_state`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedState {
    pub state: CloudState,
    /// The spec table row (1 to 10) that decided the state.
    pub rule: u8,
    /// The pending approval when the session or a `control_request` names
    /// one, whatever the state (`waiting-github` always has one; a
    /// `requires_action` session without details is `waiting-approval`
    /// without one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_action: Option<PendingAction>,
    /// Set for `unknown` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown_cause: Option<UnknownCause>,
    /// Set for rule 9 when `status_bucket = blocked` only: the session's
    /// `post_turn_summary.status_category`, else `need_input`. It is the
    /// registry's `state_detail` of such an `idle` session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_detail: Option<String>,
}
