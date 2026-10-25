// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Workspace catalog events** (`specs/Workspaces.md` §"ah workspace delete";
//! campaign milestone WA1).
//!
//! Deleting a workspace from the catalog (`DELETE /api/v1/workspaces/{id}`)
//! emits [`WorkspaceEvent::Deleted`], so the server state keyed by the
//! workspace can be retired — EP5's owned schedules, for one, whose
//! reconciler runs on "server deletion of a workspace". The event is published
//! once, after the deleting transaction committed, so a subscriber never sees
//! a deletion that was rolled back.
//!
//! The channel is in-process and best-effort: a subscriber that lags behind by
//! more than the channel's capacity, or a server replica other than the one
//! that served the request, misses the event. That is why every consumer must
//! also reconcile against the catalog itself (EP5: "a periodic sweep … owned
//! rows whose workspace no longer exists are retired"); the event makes
//! retirement prompt, the sweep makes it certain.

use tokio::sync::broadcast;

/// How many undelivered events a subscriber may fall behind by before it
/// starts missing the oldest ones (it then observes
/// [`broadcast::error::RecvError::Lagged`]).
const CAPACITY: usize = 256;

/// Something that happened to a workspace of the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceEvent {
    /// The workspace was deleted from the catalog.
    Deleted {
        /// The organization that owned it.
        org_id: String,
        /// The team that owned it; `None` for an organization-level workspace.
        team_id: Option<String>,
        /// Its `ws_<ULID>` identity.
        workspace_id: String,
    },
}

/// The publish/subscribe hub for [`WorkspaceEvent`]s of one server.
#[derive(Debug)]
pub struct WorkspaceEvents {
    sender: broadcast::Sender<WorkspaceEvent>,
}

impl Default for WorkspaceEvents {
    fn default() -> Self {
        let (sender, _) = broadcast::channel(CAPACITY);
        Self { sender }
    }
}

impl WorkspaceEvents {
    /// Receive every event published from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<WorkspaceEvent> {
        self.sender.subscribe()
    }

    /// Publish `event` to the current subscribers; answers how many there were.
    /// Having none is not an error: nothing keyed by the workspace may exist.
    pub fn publish(&self, event: WorkspaceEvent) -> usize {
        self.sender.send(event).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn every_subscriber_observes_a_published_event_once() {
        let hub = WorkspaceEvents::default();
        let mut first = hub.subscribe();
        let mut second = hub.subscribe();
        let event = WorkspaceEvent::Deleted {
            org_id: "org".to_string(),
            team_id: None,
            workspace_id: "ws_X".to_string(),
        };
        assert_eq!(hub.publish(event.clone()), 2);
        assert_eq!(first.try_recv().expect("first"), event);
        assert_eq!(second.try_recv().expect("second"), event);
        assert!(first.try_recv().is_err(), "observed once");
        drop((first, second));
        assert_eq!(hub.publish(event), 0, "no subscribers is not an error");
    }
}
