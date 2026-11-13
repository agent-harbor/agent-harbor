// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `SessionExecutionProfileChanged`, the event that records a session's
//! execution profile changing
//! ([`Agent-Session-Supervision.md`] §7.5 step 6).
//!
//! Only the `version` kind exists: a move to a newer executable of the same
//! agent software, model and provider (`specs/Live-Upgrades.md` § Version
//! transitions are a light profile transition), and the rollback of one. It is
//! carried in the session's recording as the activity observation
//! [`SESSION_EXECUTION_PROFILE_CHANGED_EVENT`], whose payload is this type's
//! JSON, so no new `SessionEvent` variant (and no new wire selector) is needed.
//!
//! [`Agent-Session-Supervision.md`]: ../../../specs/Agent-Session-Supervision.md

use serde::{Deserialize, Serialize};

/// The name of the activity observation that carries a
/// [`SessionExecutionProfileChanged`].
pub const SESSION_EXECUTION_PROFILE_CHANGED_EVENT: &str = "session.execution_profile_changed";

/// What kind of profile change happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileChangeKind {
    /// A newer (or, for a rollback, the previous) executable of the same
    /// software.
    Version,
}

/// Which part of the execution changed version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileSubject {
    /// The third-party agent's executable.
    Agent,
    /// Agent Harbor's own runner (the installed build it runs from).
    Runner,
}

/// One side of a version change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileVersionRef {
    /// The version: the agent's version, or for a runner the installed
    /// build's runtime root. `None` when it is not known, never a guess.
    pub version: Option<String>,
    /// The executable: the agent's executable, or for a runner its `ah`
    /// launcher. `None` when it is not known.
    pub executable: Option<String>,
}

impl ProfileVersionRef {
    /// A reference from what a frame or a request said. `?` and the empty
    /// string are how those spell "not known".
    pub fn known(version: &str, executable: &str) -> Self {
        let known = |text: &str| {
            let text = text.trim();
            (!text.is_empty() && text != "?").then(|| text.to_string())
        };
        Self {
            version: known(version),
            executable: known(executable),
        }
    }
}

/// A session's execution profile changed version.
///
/// `epoch` is the session execution epoch the change was made under
/// (`session_execution_epochs`): the fence's epoch for a transition, the
/// rollback's own for a rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionExecutionProfileChanged {
    pub kind: ProfileChangeKind,
    pub subject: ProfileSubject,
    pub from: ProfileVersionRef,
    pub to: ProfileVersionRef,
    pub epoch: u64,
    /// Set on the rollback of a failed transition: the session went back to
    /// the source it left ([`Self::from`] is what failed).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rollback: bool,
    /// Why the transition was rolled back; only on a rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl SessionExecutionProfileChanged {
    /// The event of a completed transition under `epoch`.
    pub fn version(
        subject: ProfileSubject,
        from: ProfileVersionRef,
        to: ProfileVersionRef,
        epoch: u64,
    ) -> Self {
        Self {
            kind: ProfileChangeKind::Version,
            subject,
            from,
            to,
            epoch,
            rollback: false,
            reason: None,
        }
    }

    /// The same change, as the rollback of a transition that failed for
    /// `reason`: it goes back from `self.to` to `self.from`.
    pub fn rolled_back(self, reason: &str, epoch: u64) -> Self {
        Self {
            from: self.to,
            to: self.from,
            epoch,
            rollback: true,
            reason: Some(reason.to_string()),
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The payload the spec writes: `kind`, `subject`, `from`, `to`, `epoch`,
    /// and `rollback` and `reason` only on a rollback.
    #[test]
    fn the_payload_is_the_one_the_spec_writes() {
        let change = SessionExecutionProfileChanged::version(
            ProfileSubject::Agent,
            ProfileVersionRef::known("2.1.312", "/old/claude"),
            ProfileVersionRef::known("?", "/new/claude"),
            1,
        );
        assert_eq!(
            serde_json::to_value(&change).unwrap(),
            serde_json::json!({
                "kind": "version",
                "subject": "agent",
                "from": { "version": "2.1.312", "executable": "/old/claude" },
                "to": { "version": null, "executable": "/new/claude" },
                "epoch": 1,
            })
        );
        let rollback = change.rolled_back("resume-not-confirmed", 2);
        assert_eq!(
            serde_json::to_value(&rollback).unwrap(),
            serde_json::json!({
                "kind": "version",
                "subject": "agent",
                "from": { "version": null, "executable": "/new/claude" },
                "to": { "version": "2.1.312", "executable": "/old/claude" },
                "epoch": 2,
                "rollback": true,
                "reason": "resume-not-confirmed",
            })
        );
        let back: SessionExecutionProfileChanged =
            serde_json::from_value(serde_json::to_value(&rollback).unwrap()).unwrap();
        assert_eq!(back, rollback);
    }

    /// `?` and blanks are "not known", not a version.
    #[test]
    fn an_unknown_version_is_none() {
        assert_eq!(
            ProfileVersionRef::known("?", " "),
            ProfileVersionRef::default()
        );
    }
}
