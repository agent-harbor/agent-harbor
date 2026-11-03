// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who is attached to a session's terminal right now
//! (`specs/Session-Sharing.md` § Roster, presence, and authority).
//!
//! Every attachment this server serves — its own terminal WebSocket and, on a
//! local daemon, the attachments a connected server relays over the reverse
//! stream — holds an [`AttachmentGuard`] for as long as it is connected.
//! `GET /api/v1/sessions/{id}/participants` lists them as the response's
//! `attachments`. Nothing here is recorded: an attachment is presence, not a
//! roster participant, so it never reaches the agent as a join announcement.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use ah_rest_api_contract::{AttachmentRole, SessionAttachment};

/// The live attachments of every session this server serves.
#[derive(Debug, Default)]
pub struct SessionPresence {
    sessions: Mutex<HashMap<String, Vec<SessionAttachment>>>,
}

/// Keeps one attachment listed; dropping it (the attachment ended) unlists it.
#[derive(Debug)]
pub struct AttachmentGuard {
    presence: Weak<SessionPresence>,
    session_id: String,
    attachment_id: String,
}

impl SessionPresence {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<SessionAttachment>>> {
        self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// List an attachment to `session_id` until the returned guard is dropped.
    /// `relayed`: a server relays it from this machine's reverse stream.
    pub fn attach(
        self: &Arc<Self>,
        session_id: &str,
        role: AttachmentRole,
        relayed: bool,
    ) -> AttachmentGuard {
        let attachment_id = uuid::Uuid::new_v4().simple().to_string();
        self.lock().entry(session_id.to_string()).or_default().push(SessionAttachment {
            attachment_id: attachment_id.clone(),
            role,
            relayed,
            launch_terminal: false,
            connected_at: chrono::Utc::now(),
        });
        AttachmentGuard {
            presence: Arc::downgrade(self),
            session_id: session_id.to_string(),
            attachment_id,
        }
    }

    /// The attachments of `session_id`, oldest first.
    pub fn attachments(&self, session_id: &str) -> Vec<SessionAttachment> {
        self.lock().get(session_id).cloned().unwrap_or_default()
    }
}

impl Drop for AttachmentGuard {
    fn drop(&mut self) {
        let Some(presence) = self.presence.upgrade() else {
            return;
        };
        let mut sessions = presence.lock();
        if let Some(attachments) = sessions.get_mut(&self.session_id) {
            attachments.retain(|attachment| attachment.attachment_id != self.attachment_id);
            if attachments.is_empty() {
                sessions.remove(&self.session_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_attachment_is_listed_while_its_guard_lives() {
        let presence = Arc::new(SessionPresence::default());
        let viewer = presence.attach("s", AttachmentRole::Viewer, true);
        let driver = presence.attach("s", AttachmentRole::Driver, false);
        let _elsewhere = presence.attach("t", AttachmentRole::Driver, false);

        let listed = presence.attachments("s");
        assert_eq!(
            listed.iter().map(|a| (a.role, a.relayed)).collect::<Vec<_>>(),
            vec![
                (AttachmentRole::Viewer, true),
                (AttachmentRole::Driver, false)
            ]
        );
        assert_ne!(listed[0].attachment_id, listed[1].attachment_id);

        drop(viewer);
        let listed = presence.attachments("s");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].role, AttachmentRole::Driver);

        drop(driver);
        assert!(presence.attachments("s").is_empty());
        assert!(
            !presence.lock().contains_key("s"),
            "an empty session is forgotten"
        );
        assert_eq!(presence.attachments("t").len(), 1);
    }
}
