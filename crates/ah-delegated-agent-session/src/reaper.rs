// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Background TTL reaper for delegated-agent sessions.
//!
//! See Phase F spec §"Session lifecycle" step 9:
//!
//! > Background reaper:
//! > - Sessions past expires_at → terminate sandbox, free workspace.
//! > - Pending drafts past approval_timeout → escalate (F.9).
//!
//! This crate ships the session half; the pending-draft half lives
//! in F.9.
//!
//! # F.14 idle-reaper entry point
//!
//! [`reap_idle_sessions`] is the free-function shape called out by the
//! Phase F.14 milestone plan.  It is a thin wrapper over
//! [`SessionManager::reap_idle_sessions_at`] that returns the
//! [`DelegatedAgentSessionId`] of each newly-expired session so the
//! caller can audit-log the per-session transition (or fan out
//! follow-on work like operator notifications).  The cron wiring that
//! drives this on a periodic interval lands in Phase S; F.14 ships
//! the function + a unit test that exercises it directly.

use crate::error::SessionError;
use crate::manager::SessionManager;
use ah_domain_types::delegated_agent::DelegatedAgentSessionId;
use chrono::{DateTime, Utc};
use std::time::Duration;
use tokio::task::JoinHandle;

/// F.14 idle-reaper free function.
///
/// Mark sessions whose idle-TTL deadline (`expires_at`, which the
/// session manager bumps via `touch_session` on every inbound) is
/// older than `now` as `Expired`.  Idempotent — already-`Expired`
/// sessions are skipped at the store layer (the
/// `find_expired_sessions` filter is `state IN ('provisioning',
/// 'active')`), so a second call on the same set returns an empty Vec.
///
/// Returns the ids of newly-expired sessions, in the order they were
/// reaped.
///
/// Errors from individual session teardowns are logged via `tracing`
/// but do not halt the pass; the session in question is skipped and
/// the loop continues to the next row.  Only a fatal store error (one
/// that bubbles out of [`SessionManager::reap_idle_sessions_at`])
/// surfaces here.
pub async fn reap_idle_sessions(
    manager: &SessionManager,
    now: DateTime<Utc>,
) -> Result<Vec<DelegatedAgentSessionId>, SessionError> {
    manager.reap_idle_sessions_at(now).await
}

/// Default sweep interval for the background reaper.  Matches the
/// existing notification-routing reaper (`DEFAULT_REAPER_INTERVAL`).
pub const DEFAULT_REAPER_INTERVAL: Duration = Duration::from_secs(30);

/// Background reaper.  Wraps a [`SessionManager`] and calls
/// [`SessionManager::reap_expired`] on a tokio interval.
#[derive(Clone)]
pub struct SessionReaper {
    manager: SessionManager,
}

impl SessionReaper {
    /// Build a reaper.
    pub fn new(manager: SessionManager) -> Self {
        Self { manager }
    }

    /// Run one sweep.  Tests call this directly so they don't have
    /// to wait for the interval to elapse.
    pub async fn run_once(&self) -> u32 {
        match self.manager.reap_expired().await {
            Ok(n) => n,
            Err(err) => {
                tracing::warn!(error = %err, "session reaper sweep failed");
                0
            }
        }
    }

    /// Spawn the long-running background task.  Returns the
    /// `JoinHandle` so callers can abort it on shutdown.  Logs every
    /// sweep at debug level + every reap at info level.
    pub fn spawn(self, interval: Duration) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            // First tick fires immediately; skip it so we don't run
            // the reaper at boot before any sessions exist.
            tick.tick().await;
            loop {
                tick.tick().await;
                let n = self.run_once().await;
                if n > 0 {
                    tracing::info!(reaped = n, "session reaper sweep");
                } else {
                    tracing::trace!("session reaper sweep (no rows)");
                }
            }
        })
    }
}
