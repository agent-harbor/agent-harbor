// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! View model for the sudo-broker approval dialog (M4).
//!
//! When the per-session sudo broker escalates a non-allowlisted command it
//! raises a [`SudoApprovalRequest`] (the M2 approval seam) and BLOCKS the
//! invocation until a decision arrives. This view model is the TUI's decider
//! *surface*: it renders the request — framed as
//!
//! > The agent requested to run `<cmd>` as <run_as> in order to: '<reason>'
//!
//! — with three actions (Approve / Approve for session / Deny) and, when the
//! broker is not yet armed (`request.armed == false`), a password field whose
//! contents arm the fallback backend.
//!
//! Mirroring the per-session `OutputModal` pattern, the dialog is held as an
//! optional field on the [`AgentSessionViewModel`](super::AgentSessionViewModel)
//! and rendered as a centered overlay. Key handling produces an
//! [`ApprovalOutcome`] which the agent-session loop posts back to the broker's
//! `PendingRegistry::resolve` (the in-process bridge), unblocking the agent.
//!
//! The password is held only in memory and is carried *out of band* of the
//! [`Decision`] as the transient credential in [`ApprovalOutcome`]; it is never
//! persisted or logged (see the M2 `approval` module documentation).

use ah_sudo_broker::{ApprovalOutcome, Decision, PolicyScope, SudoApprovalRequest};
use ratatui::crossterm::event::{KeyCode, KeyEvent};

/// The three selectable actions in the dialog, in tab order.
///
/// `ApproveSession` is hidden in tab order behavior-wise only by intent — all
/// three are always offered per the spec — and maps to a session-scoped persist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SudoApprovalAction {
    /// Allow this one invocation (no persistence).
    Approve,
    /// Allow and persist for the remainder of the session.
    ApproveSession,
    /// Refuse this invocation.
    Deny,
}

impl SudoApprovalAction {
    /// The tab order of the three actions, left to right.
    pub const ORDER: [SudoApprovalAction; 3] = [
        SudoApprovalAction::Approve,
        SudoApprovalAction::ApproveSession,
        SudoApprovalAction::Deny,
    ];

    /// Human-facing button label.
    pub fn label(self) -> &'static str {
        match self {
            SudoApprovalAction::Approve => "Approve",
            SudoApprovalAction::ApproveSession => "Approve for session",
            SudoApprovalAction::Deny => "Deny",
        }
    }

    fn index(self) -> usize {
        match self {
            SudoApprovalAction::Approve => 0,
            SudoApprovalAction::ApproveSession => 1,
            SudoApprovalAction::Deny => 2,
        }
    }
}

/// Which control currently has keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SudoApprovalFocus {
    /// The password input field (only present when `request.armed == false`).
    Password,
    /// One of the three action buttons.
    Action(SudoApprovalAction),
}

/// View model backing the sudo approval dialog.
///
/// Self-contained and headless-testable: feed it [`KeyEvent`]s via
/// [`handle_key`](Self::handle_key); when the user confirms or cancels it
/// returns the [`ApprovalOutcome`] to post back to the broker.
#[derive(Debug, Clone)]
pub struct SudoApprovalViewModel {
    request: SudoApprovalRequest,
    focus: SudoApprovalFocus,
    /// Transient password buffer; only relevant when the broker is unarmed.
    /// Never persisted or logged — moved into the [`ApprovalOutcome`] credential.
    password: String,
}

impl SudoApprovalViewModel {
    /// Build a dialog for `request`.
    ///
    /// When the broker is unarmed the password field receives initial focus so
    /// the user can immediately type the credential; otherwise focus starts on
    /// the default Approve action.
    pub fn new(request: SudoApprovalRequest) -> Self {
        let focus = if request.armed {
            SudoApprovalFocus::Action(SudoApprovalAction::Approve)
        } else {
            SudoApprovalFocus::Password
        };
        Self {
            request,
            focus,
            password: String::new(),
        }
    }

    /// The request being approved.
    pub fn request(&self) -> &SudoApprovalRequest {
        &self.request
    }

    /// Whether a password field is shown (broker not yet armed).
    pub fn needs_password(&self) -> bool {
        !self.request.armed
    }

    /// The current focus target.
    pub fn focus(&self) -> SudoApprovalFocus {
        self.focus
    }

    /// The currently entered password (for rendering the masked field length).
    pub fn password(&self) -> &str {
        &self.password
    }

    /// The single human-readable line summarizing the request, as specified.
    pub fn summary_line(&self) -> String {
        let reason = self.request.reason.as_deref().unwrap_or("(no reason given)");
        format!(
            "The agent requested to run `{}` as {} in order to: '{}'",
            self.request.command, self.request.run_as, reason
        )
    }

    /// Tab order of focusable controls: the password field (if shown) followed
    /// by the three action buttons.
    fn focus_order(&self) -> Vec<SudoApprovalFocus> {
        let mut order = Vec::with_capacity(4);
        if self.needs_password() {
            order.push(SudoApprovalFocus::Password);
        }
        for action in SudoApprovalAction::ORDER {
            order.push(SudoApprovalFocus::Action(action));
        }
        order
    }

    fn current_focus_index(&self) -> usize {
        let order = self.focus_order();
        order.iter().position(|f| *f == self.focus).unwrap_or(0)
    }

    fn focus_next(&mut self) {
        let order = self.focus_order();
        let idx = (self.current_focus_index() + 1) % order.len();
        self.focus = order[idx];
    }

    fn focus_prev(&mut self) {
        let order = self.focus_order();
        let len = order.len();
        let idx = (self.current_focus_index() + len - 1) % len;
        self.focus = order[idx];
    }

    /// Move action focus horizontally (left/right). When focus is on the
    /// password field, Right moves into the first action and Left is a no-op.
    fn focus_action_horizontal(&mut self, delta: isize) {
        match self.focus {
            SudoApprovalFocus::Password => {
                if delta > 0 {
                    self.focus = SudoApprovalFocus::Action(SudoApprovalAction::Approve);
                }
            }
            SudoApprovalFocus::Action(action) => {
                let cur = action.index() as isize;
                let next = cur + delta;
                if next < 0 {
                    // Left from the first action returns to the password field
                    // when present; otherwise wraps.
                    if self.needs_password() {
                        self.focus = SudoApprovalFocus::Password;
                    } else {
                        self.focus = SudoApprovalFocus::Action(SudoApprovalAction::ORDER[2]);
                    }
                } else {
                    let idx = (next as usize) % SudoApprovalAction::ORDER.len();
                    self.focus = SudoApprovalFocus::Action(SudoApprovalAction::ORDER[idx]);
                }
            }
        }
    }

    /// Build the outcome for `action`, attaching the entered password as the
    /// transient credential when the broker is unarmed and the action approves.
    fn outcome_for(&self, action: SudoApprovalAction) -> ApprovalOutcome {
        let decision = match action {
            SudoApprovalAction::Approve => Decision::Allow,
            SudoApprovalAction::ApproveSession => Decision::AllowPersist {
                scope: PolicyScope::Session,
            },
            SudoApprovalAction::Deny => Decision::Deny,
        };
        let credential =
            if decision.is_allow() && self.needs_password() && !self.password.is_empty() {
                Some(self.password.clone())
            } else {
                None
            };
        ApprovalOutcome {
            decision,
            credential,
        }
    }

    /// Confirm the currently focused action. When focus is on the password
    /// field, Enter advances to the Approve action rather than submitting, so a
    /// stray Enter while typing the password never auto-approves.
    fn confirm(&mut self) -> Option<ApprovalOutcome> {
        match self.focus {
            SudoApprovalFocus::Password => {
                self.focus = SudoApprovalFocus::Action(SudoApprovalAction::Approve);
                None
            }
            SudoApprovalFocus::Action(action) => Some(self.outcome_for(action)),
        }
    }

    /// Handle one key event.
    ///
    /// Returns `Some(outcome)` when the user has made a final decision (the
    /// dialog should then be dismissed and the outcome posted to the broker),
    /// or `None` while the dialog remains open.
    ///
    /// Keybindings (consistent with the TUI's modal idioms):
    /// - Tab / Shift-Tab and Down / Up cycle focus across controls.
    /// - Left / Right move between action buttons.
    /// - Enter activates the focused button (or, on the password field, moves to
    ///   Approve).
    /// - Esc denies (fail-safe — never silently allows).
    /// - Printable characters / Backspace edit the password field when focused.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<ApprovalOutcome> {
        use ratatui::crossterm::event::KeyModifiers;

        match key.code {
            KeyCode::Esc => {
                // Esc is fail-safe: an unattended/cancelled dialog denies.
                return Some(ApprovalOutcome::deny());
            }
            KeyCode::Enter => {
                return self.confirm();
            }
            KeyCode::Tab => {
                if key.modifiers.contains(KeyModifiers::SHIFT) {
                    self.focus_prev();
                } else {
                    self.focus_next();
                }
            }
            KeyCode::BackTab => self.focus_prev(),
            KeyCode::Down => self.focus_next(),
            KeyCode::Up => self.focus_prev(),
            KeyCode::Right => self.focus_action_horizontal(1),
            KeyCode::Left => self.focus_action_horizontal(-1),
            KeyCode::Backspace => {
                if self.focus == SudoApprovalFocus::Password {
                    self.password.pop();
                }
            }
            KeyCode::Char(ch) => {
                if self.focus == SudoApprovalFocus::Password
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                {
                    self.password.push(ch);
                }
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_sudo_broker::{PeerIdentity, SudoApprovalRequest};
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};

    fn request(armed: bool) -> SudoApprovalRequest {
        SudoApprovalRequest {
            id: 1,
            session_id: "sess".to_string(),
            requester: PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            command: "systemctl restart docker".to_string(),
            reason: Some("docker is wedged".to_string()),
            cwd: "/work".to_string(),
            run_as: "root".to_string(),
            armed,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::empty())
    }

    fn typestr(vm: &mut SudoApprovalViewModel, s: &str) {
        for ch in s.chars() {
            assert!(vm.handle_key(key(KeyCode::Char(ch))).is_none());
        }
    }

    #[test]
    fn armed_request_has_no_password_and_approves_directly() {
        let mut vm = SudoApprovalViewModel::new(request(true));
        assert!(!vm.needs_password());
        assert_eq!(
            vm.focus(),
            SudoApprovalFocus::Action(SudoApprovalAction::Approve)
        );
        let outcome = vm.handle_key(key(KeyCode::Enter)).expect("approve");
        assert_eq!(outcome.decision, Decision::Allow);
        assert_eq!(outcome.credential, None);
    }

    #[test]
    fn approve_for_session_persists_session_scope() {
        let mut vm = SudoApprovalViewModel::new(request(true));
        vm.handle_key(key(KeyCode::Right));
        assert_eq!(
            vm.focus(),
            SudoApprovalFocus::Action(SudoApprovalAction::ApproveSession)
        );
        let outcome = vm.handle_key(key(KeyCode::Enter)).expect("approve session");
        assert_eq!(
            outcome.decision,
            Decision::AllowPersist {
                scope: PolicyScope::Session
            }
        );
    }

    #[test]
    fn deny_action_denies() {
        let mut vm = SudoApprovalViewModel::new(request(true));
        // Tab to Deny (Approve -> ApproveSession -> Deny).
        vm.handle_key(key(KeyCode::Tab));
        vm.handle_key(key(KeyCode::Tab));
        assert_eq!(
            vm.focus(),
            SudoApprovalFocus::Action(SudoApprovalAction::Deny)
        );
        let outcome = vm.handle_key(key(KeyCode::Enter)).expect("deny");
        assert_eq!(outcome.decision, Decision::Deny);
    }

    #[test]
    fn esc_is_fail_safe_deny() {
        let mut vm = SudoApprovalViewModel::new(request(false));
        let outcome = vm.handle_key(key(KeyCode::Esc)).expect("esc denies");
        assert_eq!(outcome.decision, Decision::Deny);
    }

    #[test]
    fn unarmed_password_then_approve_carries_credential() {
        let mut vm = SudoApprovalViewModel::new(request(false));
        assert!(vm.needs_password());
        assert_eq!(vm.focus(), SudoApprovalFocus::Password);
        typestr(&mut vm, "hunter2");
        assert_eq!(vm.password(), "hunter2");
        // Enter on the password field advances to Approve (does not submit).
        assert!(vm.handle_key(key(KeyCode::Enter)).is_none());
        assert_eq!(
            vm.focus(),
            SudoApprovalFocus::Action(SudoApprovalAction::Approve)
        );
        let outcome = vm.handle_key(key(KeyCode::Enter)).expect("approve");
        assert!(outcome.decision.is_allow());
        assert_eq!(outcome.credential.as_deref(), Some("hunter2"));
    }

    #[test]
    fn unarmed_deny_carries_no_credential() {
        let mut vm = SudoApprovalViewModel::new(request(false));
        typestr(&mut vm, "secret");
        // Navigate to Deny and confirm.
        vm.handle_key(key(KeyCode::Tab)); // Password -> Approve
        vm.handle_key(key(KeyCode::Tab)); // Approve -> ApproveSession
        vm.handle_key(key(KeyCode::Tab)); // ApproveSession -> Deny
        assert_eq!(
            vm.focus(),
            SudoApprovalFocus::Action(SudoApprovalAction::Deny)
        );
        let outcome = vm.handle_key(key(KeyCode::Enter)).expect("deny");
        assert_eq!(outcome.decision, Decision::Deny);
        assert_eq!(outcome.credential, None);
    }

    #[test]
    fn backspace_edits_password() {
        let mut vm = SudoApprovalViewModel::new(request(false));
        typestr(&mut vm, "abc");
        vm.handle_key(key(KeyCode::Backspace));
        assert_eq!(vm.password(), "ab");
    }

    #[test]
    fn summary_line_contains_command_runas_and_reason() {
        let vm = SudoApprovalViewModel::new(request(true));
        let line = vm.summary_line();
        assert!(line.contains("systemctl restart docker"));
        assert!(line.contains("as root"));
        assert!(line.contains("docker is wedged"));
    }
}
