// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! View model for the egress-broker domain-approval dialog (EG1).
//!
//! The egress analog of [`sudo_approval_model`](super::sudo_approval_model): when
//! the per-session egress broker (EG0) receives an `ah agent request-domain` call
//! for a not-yet-allowlisted host it raises a [`DomainApprovalRequest`] on the
//! reused approval bus and BLOCKS the request until a decision arrives. This view
//! model is the TUI's decider *surface*: it renders the request — framed as
//!
//! > The agent requested network access to `<host>` in order to: '<reason>'
//!
//! — with three actions (Approve / Approve for session / Deny). Unlike the sudo
//! dialog it has NO password field: a domain grant needs no OS credential (the
//! broker widens the resolver allowlist over a capability channel; the guest is
//! never trusted to arm anything).
//!
//! Mirroring the per-session `OutputModal` / sudo-dialog pattern, the dialog is
//! held as an optional field on the [`AgentSessionViewModel`](super::AgentSessionViewModel)
//! and rendered as a centered overlay. Key handling produces an
//! [`ApprovalOutcome`] which the agent-session loop posts back to the broker's
//! `PendingRegistry::resolve` (the in-process bridge), unblocking the agent.
//!
//! Esc is fail-safe: an unattended or cancelled dialog DENIES — egress never
//! opens without an explicit human approval.

use ah_egress_broker::{ApprovalOutcome, Decision, DomainApprovalRequest, PolicyScope};
use ratatui::crossterm::event::{KeyCode, KeyEvent};

/// The three selectable actions in the dialog, in tab order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainApprovalAction {
    /// Allow egress to this host for this one request (no persistence).
    Approve,
    /// Allow and persist for the remainder of the session.
    ApproveSession,
    /// Refuse egress to this host.
    Deny,
}

impl DomainApprovalAction {
    /// The tab order of the three actions, left to right.
    pub const ORDER: [DomainApprovalAction; 3] = [
        DomainApprovalAction::Approve,
        DomainApprovalAction::ApproveSession,
        DomainApprovalAction::Deny,
    ];

    /// Human-facing button label.
    pub fn label(self) -> &'static str {
        match self {
            DomainApprovalAction::Approve => "Approve",
            DomainApprovalAction::ApproveSession => "Approve for session",
            DomainApprovalAction::Deny => "Deny",
        }
    }

    fn index(self) -> usize {
        match self {
            DomainApprovalAction::Approve => 0,
            DomainApprovalAction::ApproveSession => 1,
            DomainApprovalAction::Deny => 2,
        }
    }
}

/// View model backing the domain approval dialog.
///
/// Self-contained and headless-testable: feed it [`KeyEvent`]s via
/// [`handle_key`](Self::handle_key); when the user confirms or cancels it
/// returns the [`ApprovalOutcome`] to post back to the broker.
#[derive(Debug, Clone)]
pub struct DomainApprovalViewModel {
    request: DomainApprovalRequest,
    focus: DomainApprovalAction,
}

impl DomainApprovalViewModel {
    /// Build a dialog for `request`. Focus starts on the default Approve action.
    pub fn new(request: DomainApprovalRequest) -> Self {
        Self {
            request,
            focus: DomainApprovalAction::Approve,
        }
    }

    /// The request being approved.
    pub fn request(&self) -> &DomainApprovalRequest {
        &self.request
    }

    /// The currently focused action button.
    pub fn focus(&self) -> DomainApprovalAction {
        self.focus
    }

    /// The single human-readable line summarizing the request, as specified.
    pub fn summary_line(&self) -> String {
        let reason = self.request.reason.as_deref().unwrap_or("(no reason given)");
        format!(
            "The agent requested network access to `{}` in order to: '{}'",
            self.request.host, reason
        )
    }

    fn focus_next(&mut self) {
        let idx = (self.focus.index() + 1) % DomainApprovalAction::ORDER.len();
        self.focus = DomainApprovalAction::ORDER[idx];
    }

    fn focus_prev(&mut self) {
        let len = DomainApprovalAction::ORDER.len();
        let idx = (self.focus.index() + len - 1) % len;
        self.focus = DomainApprovalAction::ORDER[idx];
    }

    /// Build the outcome for `action`. A domain grant carries no credential.
    fn outcome_for(&self, action: DomainApprovalAction) -> ApprovalOutcome {
        let decision = match action {
            DomainApprovalAction::Approve => Decision::Allow,
            DomainApprovalAction::ApproveSession => Decision::AllowPersist {
                scope: PolicyScope::Session,
            },
            DomainApprovalAction::Deny => Decision::Deny,
        };
        ApprovalOutcome {
            decision,
            credential: None,
        }
    }

    /// Handle one key event.
    ///
    /// Returns `Some(outcome)` when the user has made a final decision (the
    /// dialog should then be dismissed and the outcome posted to the broker), or
    /// `None` while the dialog remains open.
    ///
    /// Keybindings (consistent with the sudo dialog / TUI modal idioms):
    /// - Tab / Shift-Tab and Down / Up and Left / Right cycle focus.
    /// - Enter activates the focused button.
    /// - Esc denies (fail-safe — never silently allows).
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<ApprovalOutcome> {
        use ratatui::crossterm::event::KeyModifiers;

        match key.code {
            KeyCode::Esc => {
                // Esc is fail-safe: an unattended/cancelled dialog denies.
                return Some(ApprovalOutcome::deny());
            }
            KeyCode::Enter => {
                return Some(self.outcome_for(self.focus));
            }
            KeyCode::Tab => {
                if key.modifiers.contains(KeyModifiers::SHIFT) {
                    self.focus_prev();
                } else {
                    self.focus_next();
                }
            }
            KeyCode::BackTab => self.focus_prev(),
            KeyCode::Down | KeyCode::Right => self.focus_next(),
            KeyCode::Up | KeyCode::Left => self.focus_prev(),
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_egress_broker::PeerIdentity;
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};

    fn request() -> DomainApprovalRequest {
        DomainApprovalRequest {
            id: 1,
            session_id: "sess".to_string(),
            requester: PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            host: "api.example.com".to_string(),
            reason: Some("fetch the SDK".to_string()),
            cwd: "/work".to_string(),
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::empty())
    }

    #[test]
    fn approve_directly_carries_no_credential() {
        let mut vm = DomainApprovalViewModel::new(request());
        assert_eq!(vm.focus(), DomainApprovalAction::Approve);
        let outcome = vm.handle_key(key(KeyCode::Enter)).expect("approve");
        assert_eq!(outcome.decision, Decision::Allow);
        assert_eq!(outcome.credential, None);
    }

    #[test]
    fn approve_for_session_persists_session_scope() {
        let mut vm = DomainApprovalViewModel::new(request());
        vm.handle_key(key(KeyCode::Right));
        assert_eq!(vm.focus(), DomainApprovalAction::ApproveSession);
        let outcome = vm.handle_key(key(KeyCode::Enter)).expect("approve session");
        assert_eq!(
            outcome.decision,
            Decision::AllowPersist {
                scope: PolicyScope::Session
            }
        );
        assert_eq!(outcome.credential, None);
    }

    #[test]
    fn deny_action_denies() {
        let mut vm = DomainApprovalViewModel::new(request());
        vm.handle_key(key(KeyCode::Tab));
        vm.handle_key(key(KeyCode::Tab));
        assert_eq!(vm.focus(), DomainApprovalAction::Deny);
        let outcome = vm.handle_key(key(KeyCode::Enter)).expect("deny");
        assert_eq!(outcome.decision, Decision::Deny);
    }

    #[test]
    fn esc_is_fail_safe_deny() {
        let mut vm = DomainApprovalViewModel::new(request());
        let outcome = vm.handle_key(key(KeyCode::Esc)).expect("esc denies");
        assert_eq!(outcome.decision, Decision::Deny);
    }

    #[test]
    fn summary_line_contains_host_and_reason() {
        let vm = DomainApprovalViewModel::new(request());
        let line = vm.summary_line();
        assert!(line.contains("api.example.com"));
        assert!(line.contains("fetch the SDK"));
        assert!(line.contains("network access"));
    }
}
