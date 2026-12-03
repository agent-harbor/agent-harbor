// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's in-memory index of the sessions on its connected servers
//! (Federated-Remote-Daemon M2, `specs/Remote-Mode.md` §3.2).
//!
//! [`crate::lifecycle_sync::LifecycleSync`] keeps it current from each
//! server's coarse lifecycle feed; everything else reads it. It answers which
//! server a session lives on ([`RemoteSessionIndex::server_of`], what M3's
//! session routing table resolves remote sessions through) and what the
//! fleet's sessions look like right now ([`RemoteSessionIndex::sessions`],
//! M4's federated task feed), and it publishes every change
//! ([`RemoteSessionIndex::subscribe`]).
//!
//! Entries are keyed by `(server, session_id)`: two catalog entries can name
//! the same hub, and then the same session is listed once per name.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use ah_rest_api_contract::{Session, SessionLifecycleEvent, SessionLifecycleKind, SessionStatus};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

const CHANGE_CHANNEL_CAPACITY: usize = 1024;

/// What the daemon knows about one remote session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteSessionEntry {
    pub session_id: String,
    /// The catalog name of the server it lives on.
    pub server: String,
    pub status: SessionStatus,
    pub agent: Option<String>,
    pub repo: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    /// The enrolled executor of `server` the session runs on, when it runs on
    /// one: with `server`, the session's origin (Self-Hosted-Fleet.md §3.8).
    /// From the lifecycle feed's `executor`; a resync's session list does not
    /// carry it, so the sync asks `GET /api/v1/sessions/{id}/info` for the
    /// sessions it does not know yet. Kept when a later change leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    /// The front-end the session was started from (FES-AREQ10), from the
    /// feed's frames and the session list alike; `unknown` from a server
    /// that predates it.
    #[serde(default)]
    pub origin_front_end: ah_domain_types::OriginFrontEnd,
    /// The machine the session runs on (its `workspace.host`), from the
    /// feed's frames and the session list alike, when its server knows it.
    /// Kept when a later change leaves it out, like `executor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// What a front-end shows the session as (its server's frames and
    /// list): the prompt's first line, description, handle and branch, and
    /// what its machine withholds. Each kept when a later change leaves it
    /// out (FES-AREQ9: a fleet session is shown as its server shows it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<ah_rest_api_contract::SessionHandleView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub withheld: Vec<String>,
}

impl RemoteSessionEntry {
    /// Keep the display fields `existing` knows and this entry leaves out (a
    /// frame from an older server, a removal's last state).
    fn keep_display_fields_of(&mut self, existing: &RemoteSessionEntry) {
        if self.title.is_none() {
            self.title = existing.title.clone();
        }
        if self.description.is_none() {
            self.description = existing.description.clone();
        }
        if self.handle.is_none() {
            self.handle = existing.handle.clone();
        }
        if self.branch.is_none() {
            self.branch = existing.branch.clone();
        }
        if self.withheld.is_empty() {
            self.withheld = existing.withheld.clone();
        }
    }

    /// The entry a lifecycle change on `server` describes.
    pub fn from_event(server: &str, event: &SessionLifecycleEvent) -> Self {
        Self {
            session_id: event.session_id.clone(),
            server: server.to_string(),
            status: event.status.clone(),
            agent: event.agent.clone(),
            repo: event.repo.clone(),
            created_at: event.created_at,
            updated_at: event.updated_at,
            ended_at: event.ended_at,
            executor: event.executor.clone(),
            origin_front_end: event.origin_front_end.clone(),
            host: event.host.clone(),
            title: event.title.clone(),
            description: event.description.clone(),
            handle: event.handle.clone(),
            branch: event.branch.clone(),
            withheld: event.withheld.clone(),
        }
    }

    /// The entry a listed session on `server` describes.
    pub fn from_session(server: &str, session: &Session) -> Self {
        Self {
            session_id: session.id.clone(),
            server: server.to_string(),
            status: session.status.clone(),
            agent: Some(session.agent.agent.software.to_string()),
            repo: session
                .vcs
                .repo_url
                .as_deref()
                .and_then(ah_rest_api_contract::redact_remote_url),
            created_at: Some(session.created_at),
            updated_at: Some(session.updated_at),
            ended_at: session.ended_at,
            executor: None,
            origin_front_end: session.origin_front_end.clone(),
            host: session.workspace.host.clone(),
            title: ah_rest_api_contract::session_title(session),
            description: session.description.clone(),
            handle: session.handle.clone(),
            branch: session.vcs.branch.clone(),
            withheld: session.withheld.clone(),
        }
    }
}

/// A change of the index, as [`RemoteSessionIndex::subscribe`] publishes it.
#[derive(Debug, Clone, PartialEq)]
pub enum IndexChange {
    /// A session was added or its state changed; `kind` is the lifecycle
    /// change that did it (`None`: a resync listed it).
    /// The entry is boxed: it carries the session's display fields, so the
    /// other variants would otherwise each take its size.
    Upserted {
        entry: Box<RemoteSessionEntry>,
        kind: Option<SessionLifecycleKind>,
    },
    /// A session left the index (deleted on its server, or absent from a
    /// resync's list).
    Removed { server: String, session_id: String },
    /// A server's sessions were rebuilt from its session list.
    Resynced { server: String, sessions: usize },
    /// A server left the catalog; its sessions were dropped.
    ServerDropped { server: String },
}

/// How the index of one server is being kept current.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSyncStatus {
    pub server: String,
    /// Whether the lifecycle feed is open right now.
    pub live: bool,
    /// The cursor of the last change applied (diff recovery resumes here).
    pub cursor: Option<String>,
    /// How often the lifecycle feed was opened.
    pub stream_opens: u64,
    /// Lifecycle changes applied, in all.
    pub events_applied: u64,
    /// Of those, how many a reconnect replayed (diff recovery).
    pub events_replayed: u64,
    /// How often the server's sessions were rebuilt from its session list.
    pub full_resyncs: u64,
    /// Whether the server lacks the lifecycle feed (an older server): its
    /// sessions are then refreshed from the session list on every reconnect.
    pub feed_unsupported: bool,
    /// The last error, without credentials.
    pub last_error: Option<String>,
}

/// The index. Cheap to clone; clones share it.
#[derive(Clone)]
pub struct RemoteSessionIndex {
    inner: Arc<IndexInner>,
}

struct IndexInner {
    state: RwLock<IndexState>,
    changes: broadcast::Sender<IndexChange>,
}

#[derive(Default)]
struct IndexState {
    entries: BTreeMap<(String, String), RemoteSessionEntry>,
    sync: BTreeMap<String, ServerSyncStatus>,
}

impl Default for RemoteSessionIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for RemoteSessionIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteSessionIndex").field("sessions", &self.len()).finish()
    }
}

impl RemoteSessionIndex {
    pub fn new() -> Self {
        let (changes, _) = broadcast::channel(CHANGE_CHANNEL_CAPACITY);
        Self {
            inner: Arc::new(IndexInner {
                state: RwLock::new(IndexState::default()),
                changes,
            }),
        }
    }

    /// Every later change of the index.
    pub fn subscribe(&self) -> broadcast::Receiver<IndexChange> {
        self.inner.changes.subscribe()
    }

    /// The session `session_id`, on the first server (by name) that has it.
    pub fn get(&self, session_id: &str) -> Option<RemoteSessionEntry> {
        self.read()
            .entries
            .values()
            .find(|entry| entry.session_id == session_id)
            .cloned()
    }

    /// The session `session_id` on `server`.
    pub fn get_on(&self, server: &str, session_id: &str) -> Option<RemoteSessionEntry> {
        self.read().entries.get(&(server.to_string(), session_id.to_string())).cloned()
    }

    /// The server `session_id` lives on (the first by name, when several
    /// catalog entries reach the same hub).
    pub fn server_of(&self, session_id: &str) -> Option<String> {
        self.get(session_id).map(|entry| entry.server)
    }

    /// Every session, ordered by server, then session id.
    pub fn sessions(&self) -> Vec<RemoteSessionEntry> {
        self.read().entries.values().cloned().collect()
    }

    /// The sessions on `server`.
    pub fn sessions_on(&self, server: &str) -> Vec<RemoteSessionEntry> {
        self.read()
            .entries
            .values()
            .filter(|entry| entry.server == server)
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.read().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How each server's part of the index is kept current, by name.
    pub fn sync_status(&self) -> Vec<ServerSyncStatus> {
        self.read().sync.values().cloned().collect()
    }

    /// How `server`'s part of the index is kept current.
    pub fn sync_status_of(&self, server: &str) -> Option<ServerSyncStatus> {
        self.read().sync.get(server).cloned()
    }

    // -- writers (the lifecycle sync) ---------------------------------------

    /// Apply one lifecycle change of `server`.
    pub(crate) fn apply(&self, server: &str, event: &SessionLifecycleEvent) {
        let key = (server.to_string(), event.session_id.clone());
        let change = {
            let mut state = self.write();
            if event.kind == SessionLifecycleKind::SessionRemoved {
                state.entries.remove(&key).map(|_| IndexChange::Removed {
                    server: server.to_string(),
                    session_id: event.session_id.clone(),
                })
            } else {
                let mut entry = RemoteSessionEntry::from_event(server, event);
                if let Some(existing) = state.entries.get(&key) {
                    // A change carries the session's full coarse state, but
                    // keep what an older server left out.
                    entry.agent = entry.agent.or_else(|| existing.agent.clone());
                    entry.repo = entry.repo.or_else(|| existing.repo.clone());
                    entry.created_at = entry.created_at.or(existing.created_at);
                    // A session does not lose its executor because a frame
                    // (a removal's last state, an older server) omits it.
                    entry.executor = entry.executor.or_else(|| existing.executor.clone());
                    entry.host = entry.host.or_else(|| existing.host.clone());
                    entry.keep_display_fields_of(existing);
                }
                state.entries.insert(key, entry.clone());
                Some(IndexChange::Upserted {
                    entry: Box::new(entry),
                    kind: Some(event.kind),
                })
            }
        };
        if let Some(change) = change {
            let _ = self.inner.changes.send(change);
        }
    }

    /// Replace `server`'s sessions with `entries` (a resync from its list).
    pub(crate) fn replace_server(&self, server: &str, entries: Vec<RemoteSessionEntry>) {
        let mut changes = Vec::new();
        {
            let mut state = self.write();
            let listed: std::collections::HashSet<&str> =
                entries.iter().map(|entry| entry.session_id.as_str()).collect();
            let gone: Vec<(String, String)> = state
                .entries
                .keys()
                .filter(|(owner, id)| owner == server && !listed.contains(id.as_str()))
                .cloned()
                .collect();
            for key in gone {
                state.entries.remove(&key);
                changes.push(IndexChange::Removed {
                    server: key.0,
                    session_id: key.1,
                });
            }
            let count = entries.len();
            for mut entry in entries {
                let key = (server.to_string(), entry.session_id.clone());
                // The session list does not carry the executor: keep the one
                // the feed (or an earlier lookup) already named.
                if entry.host.is_none() {
                    entry.host = state.entries.get(&key).and_then(|e| e.host.clone());
                }
                if let Some(existing) = state.entries.get(&key) {
                    entry.keep_display_fields_of(existing);
                }
                if entry.executor.is_none() {
                    entry.executor = state.entries.get(&key).and_then(|e| e.executor.clone());
                }
                if state.entries.get(&key) != Some(&entry) {
                    state.entries.insert(key, entry.clone());
                    changes.push(IndexChange::Upserted {
                        entry: Box::new(entry),
                        kind: None,
                    });
                }
            }
            changes.push(IndexChange::Resynced {
                server: server.to_string(),
                sessions: count,
            });
        }
        for change in changes {
            let _ = self.inner.changes.send(change);
        }
    }

    /// Add a session that Federated-Remote-Daemon M3's routing table found on
    /// `entry.server` by asking it directly, before the lifecycle feed listed
    /// it. An entry the index already holds is kept as it is: the feed is the
    /// authority on a session's state, and the lookup only fills a gap.
    /// Returns whether the entry was added.
    pub(crate) fn insert_discovered(&self, entry: RemoteSessionEntry) -> bool {
        let key = (entry.server.clone(), entry.session_id.clone());
        {
            let mut state = self.write();
            if state.entries.contains_key(&key) {
                return false;
            }
            state.entries.insert(key, entry.clone());
        }
        let _ = self.inner.changes.send(IndexChange::Upserted {
            entry: Box::new(entry),
            kind: None,
        });
        true
    }

    /// Drop `server` and its sessions (it left the catalog).
    pub(crate) fn drop_server(&self, server: &str) {
        {
            let mut state = self.write();
            state.entries.retain(|(owner, _), _| owner != server);
            state.sync.remove(server);
        }
        let _ = self.inner.changes.send(IndexChange::ServerDropped {
            server: server.to_string(),
        });
    }

    /// Update `server`'s sync status.
    pub(crate) fn update_sync(&self, server: &str, update: impl FnOnce(&mut ServerSyncStatus)) {
        let mut state = self.write();
        let status = state.sync.entry(server.to_string()).or_insert_with(|| ServerSyncStatus {
            server: server.to_string(),
            ..ServerSyncStatus::default()
        });
        update(status);
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, IndexState> {
        self.inner.state.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, IndexState> {
        self.inner.state.write().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: SessionLifecycleKind, id: &str, status: SessionStatus) -> SessionLifecycleEvent {
        SessionLifecycleEvent {
            kind,
            session_id: id.to_string(),
            status,
            previous_status: None,
            agent: Some("codex".to_string()),
            repo: None,
            created_at: None,
            updated_at: None,
            ended_at: None,
            executor: None,
            origin_front_end: Default::default(),
            host: None,
            title: None,
            description: None,
            handle: None,
            branch: None,
            withheld: Vec::new(),
            at: Utc::now(),
        }
    }

    fn entry(server: &str, id: &str, status: SessionStatus) -> RemoteSessionEntry {
        RemoteSessionEntry {
            session_id: id.to_string(),
            server: server.to_string(),
            status,
            agent: None,
            repo: None,
            created_at: None,
            updated_at: None,
            ended_at: None,
            executor: None,
            origin_front_end: Default::default(),
            host: None,
            title: None,
            description: None,
            handle: None,
            branch: None,
            withheld: Vec::new(),
        }
    }

    #[test]
    fn the_executor_origin_survives_changes_and_resyncs_that_omit_it() {
        let index = RemoteSessionIndex::new();
        let mut created = event(
            SessionLifecycleKind::SessionCreated,
            "s-1",
            SessionStatus::Queued,
        );
        index.apply("hub", &created);
        assert_eq!(index.get("s-1").and_then(|e| e.executor), None);
        created.kind = SessionLifecycleKind::SessionStatusChanged;
        created.status = SessionStatus::Running;
        created.executor = Some("exec-a".to_string());
        index.apply("hub", &created);
        assert_eq!(
            index.get("s-1").and_then(|e| e.executor).as_deref(),
            Some("exec-a")
        );
        // A change without it keeps it.
        created.status = SessionStatus::Completed;
        created.kind = SessionLifecycleKind::SessionCompleted;
        created.executor = None;
        index.apply("hub", &created);
        let entry = index.get("s-1").expect("listed");
        assert_eq!(entry.status, SessionStatus::Completed);
        assert_eq!(entry.executor.as_deref(), Some("exec-a"));
        // So does a resync from the session list, which never carries it.
        index.replace_server(
            "hub",
            vec![self::entry("hub", "s-1", SessionStatus::Completed)],
        );
        assert_eq!(
            index.get("s-1").and_then(|e| e.executor).as_deref(),
            Some("exec-a")
        );
    }

    /// FES-AREQ9: a fleet session's display fields (title, description,
    /// branch, withheld) come from its frames and survive a later frame and
    /// a resync entry that leave them out, as the executor does. Negative
    /// control: a frame that names a new title replaces the old one.
    ///
    /// @tag front-end-surfaces
    /// @spec specs/Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0
    #[test]
    fn display_fields_survive_changes_and_resyncs_that_omit_them() {
        let index = RemoteSessionIndex::new();
        let mut created = event(
            SessionLifecycleKind::SessionCreated,
            "s-1",
            SessionStatus::Running,
        );
        created.title = Some("fix the parser".to_string());
        created.description = Some("parser work".to_string());
        created.branch = Some("fes/parser".to_string());
        created.withheld = vec!["workspace".to_string()];
        index.apply("hub", &created);
        let mut later = event(
            SessionLifecycleKind::SessionCompleted,
            "s-1",
            SessionStatus::Completed,
        );
        index.apply("hub", &later);
        let entry = index.get("s-1").expect("listed");
        assert_eq!(entry.title.as_deref(), Some("fix the parser"));
        assert_eq!(entry.description.as_deref(), Some("parser work"));
        assert_eq!(entry.branch.as_deref(), Some("fes/parser"));
        assert_eq!(entry.withheld, vec!["workspace".to_string()]);
        index.replace_server(
            "hub",
            vec![self::entry("hub", "s-1", SessionStatus::Completed)],
        );
        assert_eq!(
            index.get("s-1").and_then(|e| e.title).as_deref(),
            Some("fix the parser")
        );
        later.title = Some("fix the lexer".to_string());
        index.apply("hub", &later);
        assert_eq!(
            index.get("s-1").and_then(|e| e.title).as_deref(),
            Some("fix the lexer")
        );
    }

    /// Hub Hot-Path Performance L9: a session placed after it was created
    /// is published as `session_status_changed` with its status unchanged
    /// and the new executor. It is an upsert of the one entry: the status
    /// does not move, nothing the entry knew is lost, and the executor is
    /// the new one.
    #[test]
    fn an_executor_only_change_upserts_the_entry_without_a_status_change() {
        let index = RemoteSessionIndex::new();
        let mut running = event(
            SessionLifecycleKind::SessionCreated,
            "s-1",
            SessionStatus::Running,
        );
        running.repo = Some("repo-a".to_string());
        running.created_at = Some(Utc::now());
        index.apply("hub", &running);
        let before = index.get("s-1").expect("listed");
        let mut changes = index.subscribe();

        let mut placed = running.clone();
        placed.kind = SessionLifecycleKind::SessionStatusChanged;
        placed.previous_status = Some(SessionStatus::Running);
        placed.agent = None;
        placed.repo = None;
        placed.created_at = None;
        placed.executor = Some("exec-a".to_string());
        index.apply("hub", &placed);

        assert_eq!(index.sessions().len(), 1, "one entry, not a second");
        let after = index.get("s-1").expect("listed");
        assert_eq!(after.status, SessionStatus::Running, "no status regression");
        assert_eq!(after.executor.as_deref(), Some("exec-a"));
        assert_eq!(
            (after.agent, after.repo, after.created_at),
            (before.agent, before.repo, before.created_at),
            "what the frame omits is kept"
        );
        match changes.try_recv().expect("one change") {
            IndexChange::Upserted { entry, .. } => {
                assert_eq!(entry.status, SessionStatus::Running);
                assert_eq!(entry.executor.as_deref(), Some("exec-a"));
            }
            other => panic!("an upsert, not {other:?}"),
        }
        assert!(changes.try_recv().is_err(), "and only one");
    }

    #[test]
    fn changes_upsert_and_remove_per_server() {
        let index = RemoteSessionIndex::new();
        let mut changes = index.subscribe();
        index.apply(
            "hub",
            &event(
                SessionLifecycleKind::SessionCreated,
                "s-1",
                SessionStatus::Queued,
            ),
        );
        index.apply(
            "lab",
            &event(
                SessionLifecycleKind::SessionCreated,
                "s-2",
                SessionStatus::Queued,
            ),
        );
        index.apply(
            "hub",
            &event(
                SessionLifecycleKind::SessionCompleted,
                "s-1",
                SessionStatus::Failed,
            ),
        );
        assert_eq!(index.server_of("s-1").as_deref(), Some("hub"));
        assert_eq!(
            index.get("s-1").map(|e| e.status),
            Some(SessionStatus::Failed)
        );
        assert_eq!(index.sessions_on("lab").len(), 1);
        index.apply(
            "lab",
            &event(
                SessionLifecycleKind::SessionRemoved,
                "s-2",
                SessionStatus::Queued,
            ),
        );
        assert_eq!(index.server_of("s-2"), None);
        // Removing what is not there publishes nothing.
        index.apply(
            "lab",
            &event(
                SessionLifecycleKind::SessionRemoved,
                "s-2",
                SessionStatus::Queued,
            ),
        );
        let mut seen = Vec::new();
        while let Ok(change) = changes.try_recv() {
            seen.push(change);
        }
        assert_eq!(seen.len(), 4, "{seen:?}");
        assert!(matches!(seen[3], IndexChange::Removed { .. }));
    }

    #[test]
    fn a_resync_replaces_only_its_own_server_and_drop_forgets_it() {
        let index = RemoteSessionIndex::new();
        index.replace_server(
            "hub",
            vec![
                entry("hub", "a", SessionStatus::Running),
                entry("hub", "b", SessionStatus::Running),
            ],
        );
        index.replace_server("lab", vec![entry("lab", "c", SessionStatus::Running)]);
        index.replace_server(
            "hub",
            vec![
                entry("hub", "b", SessionStatus::Completed),
                entry("hub", "d", SessionStatus::Queued),
            ],
        );
        let ids: Vec<_> = index.sessions().into_iter().map(|e| e.session_id).collect();
        assert_eq!(ids, vec!["b", "d", "c"]);
        assert_eq!(
            index.get("b").map(|e| e.status),
            Some(SessionStatus::Completed)
        );
        index.update_sync("lab", |status| status.full_resyncs += 1);
        index.drop_server("lab");
        assert_eq!(index.server_of("c"), None);
        assert_eq!(index.sync_status_of("lab"), None);
        assert_eq!(index.len(), 2);
    }

    #[test]
    fn a_discovered_session_fills_a_gap_but_never_overrides_the_feed() {
        let index = RemoteSessionIndex::new();
        let mut changes = index.subscribe();
        assert!(index.insert_discovered(entry("hub", "s-1", SessionStatus::Running)));
        assert_eq!(index.server_of("s-1").as_deref(), Some("hub"));
        index.apply(
            "hub",
            &event(
                SessionLifecycleKind::SessionCompleted,
                "s-1",
                SessionStatus::Completed,
            ),
        );
        // A later lookup that saw the older state does not roll it back.
        assert!(!index.insert_discovered(entry("hub", "s-1", SessionStatus::Running)));
        assert_eq!(
            index.get("s-1").map(|e| e.status),
            Some(SessionStatus::Completed)
        );
        let mut seen = Vec::new();
        while let Ok(change) = changes.try_recv() {
            seen.push(change);
        }
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(matches!(
            &seen[0],
            IndexChange::Upserted { kind: None, entry } if entry.session_id == "s-1"
        ));
    }
}
