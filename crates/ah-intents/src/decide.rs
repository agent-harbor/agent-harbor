// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deciding an intent from its origin and its form (`specs/Intents.md` §
//! Deciding, INT-AREQ1 to INT-AREQ4).

use std::fmt;

use ah_config_types::intents::SessionPopupFromLinks;

use crate::intent::{Form, Intent};

/// Who sent an intent, as the process that delivers it states it. Never read
/// from the URL (INT-AREQ1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// A click or a key in Agent Harbor's own UI, handled in process.
    Surface,
    /// An installed Extension, identified by the core from its installed
    /// record, never by the plugin.
    Extension(ExtensionIdentity),
    /// The operating system's URL handler, or `ah open` (D1).
    Os,
}

impl Origin {
    /// The origin's kind, as the audit log and `--intent-origin` spell it.
    pub fn kind(&self) -> OriginKind {
        match self {
            Self::Surface => OriginKind::Surface,
            Self::Extension(_) => OriginKind::Extension,
            Self::Os => OriginKind::Os,
        }
    }
}

/// An [`Origin`] without the Extension's identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OriginKind {
    /// `surface`.
    Surface,
    /// `extension`.
    Extension,
    /// `os`.
    Os,
}

impl OriginKind {
    /// The spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Surface => "surface",
            Self::Extension => "extension",
            Self::Os => "os",
        }
    }

    /// Read a spelling. `extension` is not accepted: an Extension's origin
    /// carries its identity, which only the core states.
    pub fn from_arg(value: &str) -> Option<Self> {
        match value {
            "surface" => Some(Self::Surface),
            "os" => Some(Self::Os),
            _ => None,
        }
    }
}

impl fmt::Display for OriginKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An Extension's identity, as the core resolves it from the installed record
/// of the plugin worker or part that sent the intent.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExtensionIdentity {
    /// The Extension's name.
    pub extension: String,
    /// Its publisher's identity.
    pub publisher: String,
    /// The part type that sent it (`ui_plugin`).
    pub part_type: String,
    /// The part's id.
    pub part_id: String,
}

/// Whether an Extension holds a grant for the intent's form covering the
/// scope the intent needs (`Intent::scope_need`). The caller checks the
/// installed grants; [`decide`] only reads the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grant {
    /// The grant is held and covers the intent.
    Held,
    /// No such grant, or one that does not cover the intent.
    NotHeld,
}

/// The settings that change how a link from `os` is decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinkPolicy {
    /// `intents.from-links.session-popup`, INT-AREQ4's one named exception.
    pub session_popup: SessionPopupFromLinks,
}

/// The confirmation an intent that asks shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirmation {
    /// The layer's own confirmation, naming the origin and the action
    /// (`specs/Intents.md` § Deciding, "Asking").
    Intent,
    /// Switch Account's confirmation (SVSB-AREQ7), with `to` preselected.
    SwitchAccount,
    /// The Create Flow Confirmation of `create?spec=`.
    CreateFlow,
}

/// Why an intent is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalReason {
    /// The Extension holds no grant covering the intent (`not-granted`).
    NotGranted,
    /// The form is not offered to Extensions.
    NotOffered,
}

impl RefusalReason {
    /// The result code an Extension is told.
    pub fn code(self) -> &'static str {
        match self {
            Self::NotGranted => "not-granted",
            Self::NotOffered => "not-granted",
        }
    }

    /// The reason's spelling in the audit log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotGranted => "not-granted",
            Self::NotOffered => "not-offered",
        }
    }
}

/// What the layer does with an intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Dispatch it.
    Run,
    /// Show the confirmation, and dispatch only when the user confirms.
    Ask(Confirmation),
    /// Run nothing.
    Refuse(RefusalReason),
}

impl Decision {
    /// The decision's spelling in the audit log.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Ask(_) => "ask",
            Self::Refuse(_) => "refuse",
        }
    }
}

/// Decide `intent` from `origin` (`specs/Intents.md` § Deciding).
///
/// `grant` is read only for an [`Origin::Extension`]. For a `shared/` link the
/// decision is the link's, not the join's: whether a join asks depends on
/// the grant the server resolves for the token, which only the joiner learns
/// ([`drive_join_asks`]).
pub fn decide(intent: &Intent, origin: &Origin, grant: Grant, policy: &LinkPolicy) -> Decision {
    let form = intent.form();
    match origin {
        Origin::Extension(_) => {
            if form.capability().is_none() {
                Decision::Refuse(RefusalReason::NotOffered)
            } else if grant == Grant::Held {
                Decision::Run
            } else {
                Decision::Refuse(RefusalReason::NotGranted)
            }
        }
        Origin::Surface => match form {
            // Switch Account keeps its confirmation (INT-AREQ2).
            Form::AccountSwitch => Decision::Ask(Confirmation::SwitchAccount),
            Form::Create => Decision::Ask(Confirmation::CreateFlow),
            Form::OpenPage | Form::SessionOpenPopup | Form::InputCommandPrepare => Decision::Run,
        },
        Origin::Os => match form {
            // Today's open-a-page forms run as they do today (INT-AREQ4).
            Form::OpenPage => Decision::Run,
            // INT-AREQ4's one named exception (D3).
            Form::SessionOpenPopup => match policy.session_popup {
                SessionPopupFromLinks::Open => Decision::Run,
                SessionPopupFromLinks::Ask => Decision::Ask(Confirmation::Intent),
            },
            Form::AccountSwitch => Decision::Ask(Confirmation::SwitchAccount),
            Form::InputCommandPrepare => Decision::Ask(Confirmation::Intent),
            Form::Create => Decision::Ask(Confirmation::CreateFlow),
        },
    }
}

/// The grant a share token resolves to, as the joiner learns it from the
/// server after intersecting it with the joiner's authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum JoinGrant {
    /// Read only.
    View,
    /// Prompts go to the owner's approval queue.
    Suggest,
    /// Prompts steer the agent directly.
    Drive,
}

/// Whether a join must ask before it joins (`specs/Intents.md` § Joining a
/// shared session to drive it, D4): only a `drive` grant reached from `os`.
/// A `scope=` hint or `--mode` never reaches this; only the resolved grant.
pub fn drive_join_asks(origin: OriginKind, resolved: JoinGrant) -> bool {
    origin == OriginKind::Os && resolved == JoinGrant::Drive
}

/// One line of the audit log: the origin, the form, the decision and the
/// reason, the Extension's identity, and only the validated ids
/// (`specs/Intents.md` § Deciding, "Audit"). Its `Display` is the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry<'a> {
    /// The intent.
    pub intent: &'a Intent,
    /// Its origin.
    pub origin: &'a Origin,
    /// The decision.
    pub decision: Decision,
}

impl fmt::Display for AuditEntry<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "intent origin={} form={} decision={}",
            self.origin.kind(),
            self.intent.form().as_str(),
            self.decision.as_str()
        )?;
        if let Decision::Refuse(reason) = self.decision {
            write!(f, " reason={}", reason.as_str())?;
        }
        if let Origin::Extension(identity) = self.origin {
            write!(
                f,
                " extension={} publisher={} part={}:{}",
                identity.extension, identity.publisher, identity.part_type, identity.part_id
            )?;
        }
        if let Intent::OpenPage { page, .. } = self.intent {
            write!(f, " target={}", page.target().as_str())?;
        }
        for (name, id) in self.intent.audit_ids() {
            write!(f, " {name}={id}")?;
        }
        Ok(())
    }
}
