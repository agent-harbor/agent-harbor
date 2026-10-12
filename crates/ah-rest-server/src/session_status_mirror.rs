// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-inbox bridge shared by the **cache-backed** [`SessionStore`]
//! implementations (the mock control plane and the scenario playback store).
//!
//! # Why a cache-backed store needs this at all
//!
//! Session-Lifecycle makes a durable delivery inbox a *precondition* of
//! session-bound delivery. Without
//! [`SessionStore::session_delivery_store`](crate::models::SessionStore::session_delivery_store)
//! returning `Some`, every one of these fails closed with `501 Not Implemented`:
//!
//! * `POST /tasks/{id}/feedback/{fid}/respond` (`handlers/feedback.rs`),
//! * `POST /sessions/{id}/prompt` (`handlers/sessions.rs`),
//! * suggestion approval (`handlers/suggestions.rs`), and
//! * the delivery/reconciliation paths in `session_delivery.rs`.
//!
//! Those 501s are *harness capability gaps*, not product limitations:
//! `DatabaseSessionStore` always returns `Some`, so none of them is reachable in
//! production. The fix therefore belongs in the test stores — never in a "no
//! inbox → record directly" fallback, which would reopen the non-atomic
//! finalization hole `specs/Session-Lifecycle.md:115` and
//! `milestones/Session-Lifecycle.milestones.org:92` exist to close.
//!
//! # Why `status` cannot be owned by the cache alone
//!
//! The durable inbox mutates `sessions.status` *directly in SQL*, outside any
//! store:
//!
//! * `ah_local_db::SessionDeliveryStore::enqueue*` reserves a dormant resume
//!   with `UPDATE sessions SET status = 'resuming'` in the same transaction that
//!   appends the input, so a concurrent producer queues behind it instead of
//!   launching a second materializer.
//! * `ah_local_db::SessionDeliveryStore::activate_session_if_queue_empty`
//!   completes the transition with
//!   `UPDATE sessions SET status = 'running' WHERE status = 'resuming'`.
//!
//! `crate::session_delivery::RestSessionResumer::materialize_handle` then reads
//! the status back through `SessionStore::get_session` and requires **exactly**
//! `Resuming` before it materializes a runtime. A store that answered that read
//! purely from memory would report the pre-reservation status and abort every
//! resume as `NotRunning` — i.e. it would still fail session-bound delivery even
//! after gaining an inbox.
//!
//! This type owns the two halves of that reconciliation ([`persisted_status`]
//! and [`persist_status`]) plus the inbox accessors, so both cache-backed stores
//! share one implementation instead of drifting apart. What it deliberately does
//! *not* own is the **adoption policy** — when a differing persisted status
//! should overwrite the cached one. That differs by store and is documented at
//! each call site:
//!
//! * [`crate::mock_control_store::MockControlSessionStore`] has no concurrent
//!   local status producer, so SQL is authoritative for `status` outright.
//! * [`crate::mock_dependencies`]'s scenario store has one — timeline playback
//!   runs in a spawned task — so it narrows adoption to the resume window.
//!
//! [`persisted_status`]: DurableSessionStatusMirror::persisted_status
//! [`persist_status`]: DurableSessionStatusMirror::persist_status
//! [`SessionStore`]: crate::models::SessionStore

use crate::models::{DatabaseSessionStore, SessionStore};
use ah_local_db::{
    DEFAULT_TENANT_ID, Database, SessionDeliveryStore as DbSessionDeliveryStore,
    SessionStore as DbSessionRowStore, TenantContext, TenantId,
};
use ah_rest_api_contract::{Session, SessionStatus};
use std::sync::Arc;

/// Mediates between a cache-backed session store and the durable `sessions`
/// rows / delivery journal that live in the surrounding `AppState`'s database.
pub(crate) struct DurableSessionStatusMirror {
    /// The server's database — the very same `Arc<Database>` that becomes
    /// [`crate::state::AppState::db`].
    ///
    /// The owning store is a *cache*, not a second database: `POST /tasks`
    /// already persists a minimal `sessions` row for every session it creates
    /// (`crate::handlers::tasks::create_task`, "Create minimal session record in
    /// the database"), and the feedback / suggestion / session-delivery journals
    /// all live in this same database.
    db: Arc<Database>,
    /// A local/self-hosted [`DatabaseSessionStore`] consulted **only** for its
    /// durable session-delivery inbox accessors.
    ///
    /// Delegating (rather than re-deriving `SessionDeliveryStore::for_database`
    /// / `::new` here) keeps the test stores automatically in step with however
    /// the local deployment wires its journal access. Its own session cache is
    /// intentionally never used: session *visibility* stays owned by the caller,
    /// because that is what keeps parallel fixtures isolated.
    delivery: Arc<DatabaseSessionStore>,
    /// Name of the owning store, used only to attribute diagnostics.
    owner: &'static str,
}

impl DurableSessionStatusMirror {
    /// Build a mirror over the database the surrounding `AppState` uses.
    ///
    /// `db` **must** be that same database: the session rows this reconciles
    /// against and the delivery journal it exposes are rows in it.
    pub(crate) fn new(db: Arc<Database>, owner: &'static str) -> Self {
        Self {
            delivery: Arc::new(DatabaseSessionStore::new(Arc::clone(&db))),
            db,
            owner,
        }
    }

    /// Durable pool for explicitly broad local/background-worker code.
    pub(crate) fn session_delivery_pool(&self) -> Option<sqlx::AnyPool> {
        self.delivery.session_delivery_pool()
    }

    /// Journal store for one already-authorized organization.
    pub(crate) fn session_delivery_store(
        &self,
        org_id: &str,
    ) -> Option<DbSessionDeliveryStore<'_>> {
        self.delivery.session_delivery_store(org_id)
    }

    /// Explicit cross-organization worker journal store.
    pub(crate) fn session_delivery_worker_store(&self) -> Option<DbSessionDeliveryStore<'_>> {
        self.delivery.session_delivery_worker_store()
    }

    /// Read the authoritative persisted lifecycle status of a session, if the
    /// session has a durable row at all.
    ///
    /// Returns `None` when there is no row to reconcile against — a session
    /// seeded straight into the cache (e.g. a `__mock__/state` fixture) keeps
    /// pure-cache behavior — and also when the read itself fails, so a transient
    /// database error can never silently rewrite a session's status.
    pub(crate) async fn persisted_status(
        &self,
        session_id: &str,
        org_id: Option<&str>,
    ) -> Option<SessionStatus> {
        let store = self.session_row_store(org_id)?;
        match store.get(session_id).await {
            Ok(Some(record)) => Some(DatabaseSessionStore::string_to_session_status(
                &record.status,
            )),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(
                    session_id,
                    owner = self.owner,
                    %error,
                    "session store could not read persisted session status; using cached value"
                );
                None
            }
        }
    }

    /// Mirror a cached status change into the durable row so the two
    /// representations cannot drift apart from the cache's side.
    ///
    /// A missing row is not an error: cache-only fixtures have none.
    pub(crate) async fn persist_status(&self, session_id: &str, session: &Session) {
        let Some(store) = self.session_row_store(session.org_id.as_deref()) else {
            return;
        };
        let status = DatabaseSessionStore::session_status_to_string(session.status.clone());
        // Carry `ended_at` through rather than passing `None`: `update_status`
        // writes the column unconditionally, so dropping it here would clear a
        // terminal session's end time on the next unrelated status write.
        let ended_at = session.ended_at.map(|ended| ended.to_rfc3339());
        if let Err(error) = store.update_status(session_id, &status, ended_at.as_deref()).await {
            tracing::warn!(
                session_id,
                owner = self.owner,
                %error,
                "session store could not persist session status"
            );
        }
    }

    /// Publish only terminal lifecycle fields, preserving an earlier terminal
    /// transition. Cache-only mock fixtures have no durable row.
    pub(crate) async fn publish_recorder_terminal_status(
        &self,
        session: &Session,
    ) -> anyhow::Result<SessionStatus> {
        anyhow::ensure!(
            session.status.is_terminal(),
            "recorder publication requires terminal status"
        );
        if let Some(store) = self.session_row_store(session.org_id.as_deref()) {
            store
                .publish_terminal_status(
                    &session.id,
                    &DatabaseSessionStore::session_status_to_string(session.status.clone()),
                    &chrono::Utc::now().to_rfc3339(),
                )
                .await?;
            if let Some(row) = store.get(&session.id).await? {
                return Ok(DatabaseSessionStore::string_to_session_status(&row.status));
            }
        }
        Ok(session.status.clone())
    }

    /// Build the tenant-scoped durable session-row store for `org_id`.
    ///
    /// Returns `None` when the owning organization is not a valid tenant id, in
    /// which case the session cannot have a durable row to reconcile against
    /// (`sessions.org_id` is a UUID column).
    fn session_row_store(&self, org_id: Option<&str>) -> Option<DbSessionRowStore> {
        let org_id = org_id.filter(|id| !id.is_empty()).unwrap_or(DEFAULT_TENANT_ID);
        let tenant = TenantId::new(org_id).ok().map(TenantContext::new)?;
        Some(DbSessionRowStore::for_database(self.db.as_ref(), &tenant))
    }
}

#[async_trait::async_trait]
impl ah_local_db::session_git_state::Store for DurableSessionStatusMirror {
    async fn inspection_load(&self, id: &str) -> anyhow::Result<Option<String>> {
        self.delivery.inspection_load(id).await
    }
    async fn inspection_cas(
        &self,
        id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> anyhow::Result<bool> {
        self.delivery.inspection_cas(id, expected, value).await
    }
}
