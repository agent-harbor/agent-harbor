// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet's sessions on the daemon's own lifecycle feed
//! (`specs/Session-Lifecycle.md` § Every Session on the Lifecycle Feed, FES-M2
//! of `milestones/2026-11-03-Front-End-Surfaces.milestones.org`).
//!
//! The resident daemon follows its connected servers' sessions in its
//! federated index ([`FleetUpstream::sessions`]), and `GET /api/v1/sessions`
//! already merges them into the local list
//! ([`crate::handlers::fleet_sessions`]). A front-end that follows the
//! daemon's `GET /api/v1/session-lifecycle/events` must see the same fleet:
//! each fleet session's creation, status changes and removal, with its
//! `originFrontEnd`, as frames of the daemon's own feed. This relay records
//! the index's changes in the daemon's journal:
//!
//! - an index upsert of a session the daemon does not hold itself is
//!   journalled as the session the merged list shows for it
//!   ([`session_from_fleet`]): `session_created` the first time, a status
//!   change after (the journal drops writes that change no status);
//! - an index removal is journalled as `session_removed`, unless another
//!   catalog name still lists the session;
//! - a bulk change (a server rebuilt from its list, a server dropped, a
//!   lagging follower) re-reads the index and journals the difference.
//!
//! A session this daemon holds itself is journalled by its own store; when it
//! comes back through a connected server (a direct session the daemon
//! registered with a hub), the relay leaves it alone, so it is announced once.
//! Relayed changes are org-level and unscoped, as the merged list shows them:
//! only a single-user server has a fleet.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ah_rest_api_contract::Session;
use futures::StreamExt;

use crate::fleet_upstream::{FleetSession, FleetSessionChange, FleetUpstream};
use crate::handlers::fleet_sessions::{find_fleet_session, fleet_sessions, session_from_fleet};
use crate::models::SessionStore;
use crate::session_lifecycle::{SessionLifecycleJournal, TeamScope};

/// Relayed changes are org-level (`Some(None)`): the feed's scope check then
/// shows them to every caller of the single-user server, as the merged list
/// does, without asking the store, which does not hold them.
const ORG_LEVEL: TeamScope = Some(None);

/// Start relaying `upstream`'s index into `store`'s lifecycle journal; `None`
/// when the store keeps no journal. The task ends when the index's change
/// stream ends (the daemon stops); abort it to stop sooner.
pub fn spawn_fleet_lifecycle_relay(
    store: Arc<dyn SessionStore>,
    upstream: Arc<dyn FleetUpstream>,
) -> Option<tokio::task::JoinHandle<()>> {
    let journal = store.session_lifecycle()?;
    Some(tokio::spawn(async move {
        FleetLifecycleRelay {
            journal,
            store,
            upstream,
            relayed: HashMap::new(),
        }
        .run()
        .await;
    }))
}

struct Relayed {
    /// The catalog name it was relayed from.
    server: String,
    /// Its last journalled state.
    session: Session,
}

struct FleetLifecycleRelay {
    journal: SessionLifecycleJournal,
    store: Arc<dyn SessionStore>,
    upstream: Arc<dyn FleetUpstream>,
    relayed: HashMap<String, Relayed>,
}

impl FleetLifecycleRelay {
    async fn run(mut self) {
        // Subscribe first, then read: a change made in between is seen twice
        // at worst, and the journal drops the repeat.
        let mut changes = self.upstream.session_changes();
        self.reconcile().await;
        while let Some(change) = changes.next().await {
            match change {
                FleetSessionChange::Upserted(row) => {
                    // Two catalog names for one server list a session twice;
                    // the merged list keeps the name that sorts first.
                    let other_name_first = self
                        .relayed
                        .get(&row.session_id)
                        .is_some_and(|relayed| relayed.server < row.server);
                    if !other_name_first {
                        self.upsert(*row).await;
                    }
                }
                FleetSessionChange::Removed { server, session_id } => {
                    if self.relayed.get(&session_id).is_some_and(|relayed| relayed.server == server)
                    {
                        match find_fleet_session(self.upstream.as_ref(), &session_id) {
                            Some(row) => self.upsert(row).await,
                            None => self.remove(&session_id),
                        }
                    }
                }
                FleetSessionChange::Rebuilt => self.reconcile().await,
            }
        }
    }

    /// Journal the index as it is now against what was relayed.
    async fn reconcile(&mut self) {
        let rows = fleet_sessions(self.upstream.as_ref());
        let listed: HashSet<String> = rows.iter().map(|row| row.session_id.clone()).collect();
        for row in rows {
            self.upsert(row).await;
        }
        let gone: Vec<String> =
            self.relayed.keys().filter(|id| !listed.contains(*id)).cloned().collect();
        for id in gone {
            self.remove(&id);
        }
    }

    async fn upsert(&mut self, row: FleetSession) {
        if !self.relayed.contains_key(&row.session_id) && self.held_locally(&row.session_id).await {
            return;
        }
        let session = session_from_fleet(&row);
        match self.relayed.get(&row.session_id) {
            None => self.journal.session_created(&session, ORG_LEVEL),
            Some(previous) => {
                self.journal
                    .session_updated(&session, Some(&previous.session.status), ORG_LEVEL)
            }
        }
        self.relayed.insert(
            row.session_id.clone(),
            Relayed {
                server: row.server,
                session,
            },
        );
    }

    fn remove(&mut self, session_id: &str) {
        if let Some(last) = self.relayed.remove(session_id) {
            self.journal.session_removed(session_id, Some(&last.session), None, ORG_LEVEL);
        }
    }

    /// Whether this server's own store holds `session_id` (then its store
    /// journals it).
    async fn held_locally(&self, session_id: &str) -> bool {
        matches!(self.store.get_session(session_id).await, Ok(Some(_)))
    }
}
