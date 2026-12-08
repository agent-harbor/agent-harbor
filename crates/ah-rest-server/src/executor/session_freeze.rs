// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pause and resume of a supervised session this daemon launched or adopted
//! (Agent Session Supervision §4, "Pausing and resuming a daemon-launched
//! session", operator decision 2026-12-08; milestone M4, deliverable 7).
//!
//! Such a session's agent runs under a runner whose control link is the
//! headless passthrough recorder's, which carries no signals
//! (`crates/ah-tui/src/passthrough_control_bridge.rs`), and a signal to the
//! agent alone would let its builds and helpers run on in any case. So the
//! pause freezes the session cgroup the runner's manifest records, and the
//! resume thaws it (`ah_session_supervision::session_pause`):
//!
//! - the session is found to be one by its open, managed obligation and the
//!   execution identity it published; the manifest is the one that identity
//!   names (`runner_manifest_id`, keyed by the session), of the obligation's
//!   current epoch;
//! - `paused` (and `running`) is recorded only after the kernel reported the
//!   cgroup frozen (thawed);
//! - a session whose runner records no session cgroup holding its agent, or
//!   a platform without cgroup v2, is refused with
//!   [`SessionControlRefused`], and its recorded state is not changed here.
//!   The REST fan-out restores the state its transitional write replaced
//!   (`handlers::tasks::task_lifecycle_fanout`).
//!
//! A session without such an obligation (an interactive recording, a session
//! another executor owns) keeps the runtime-controller path of
//! [`pause_session_core`] and [`TaskExecutor::resume_task`].

use super::*;

/// What a daemon-launched session's control does to its session cgroup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionCgroupControl {
    /// Pause: freeze it.
    Freeze,
    /// Resume: thaw it.
    Thaw,
}

impl SessionCgroupControl {
    fn verb(self) -> &'static str {
        match self {
            Self::Freeze => "paused",
            Self::Thaw => "resumed",
        }
    }
}

/// A pause or resume of a daemon-launched session that was refused: the
/// session has no session cgroup to freeze (or thaw), or the kernel did not
/// confirm it. Nothing was frozen and the session's state was not changed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("session {session_id} cannot be {verb}: {reason}")]
pub struct SessionControlRefused {
    pub session_id: String,
    /// `paused` or `resumed`.
    pub verb: &'static str,
    pub reason: String,
}

/// Freeze or thaw the session cgroup of `session_id` when it is a supervised
/// session this daemon launched or adopted; see the [module docs](self).
///
/// Returns `Ok(false)` when it is not one (the caller keeps its other path),
/// and `Ok(true)` once the kernel confirmed the freeze (thaw).
///
/// # Errors
///
/// [`SessionControlRefused`] when it is one and cannot be frozen (thawed);
/// any other error when its records cannot be read.
pub(crate) async fn control_session_cgroup(
    db: &Database,
    session: &Session,
    control: SessionCgroupControl,
) -> anyhow::Result<bool> {
    let tenant = tenant_context_for_launch(session)?;
    let obligations = ah_local_db::SessionObligationStore::for_database(db, &tenant);
    let Some(obligation) = obligations.get(&session.id).await? else {
        return Ok(false);
    };
    if !obligation.is_supervised() {
        return Ok(false);
    }
    let refused = |reason: String| -> anyhow::Error {
        SessionControlRefused {
            session_id: session.id.clone(),
            verb: control.verb(),
            reason,
        }
        .into()
    };
    let Some(identity) = obligation.execution_identity.as_ref() else {
        return Err(refused(
            "it has no running execution with a session cgroup".to_string(),
        ));
    };
    #[cfg(target_os = "linux")]
    {
        use ah_session_supervision::session_pause::{SESSION_FREEZE_TIMEOUT, pausable_execution};
        let manifest = PathBuf::from(&identity.runner_manifest_id);
        let session_id = session.id.clone();
        let epoch = obligation.execution_epoch;
        let outcome = tokio::task::spawn_blocking(move || {
            let record = pausable_execution(&manifest, &session_id, epoch)?;
            match control {
                SessionCgroupControl::Freeze => record.freeze_session(SESSION_FREEZE_TIMEOUT),
                SessionCgroupControl::Thaw => record.thaw_session(SESSION_FREEZE_TIMEOUT),
            }
            .map(|()| record.cgroup)
        })
        .await
        .map_err(|error| anyhow::anyhow!("the session cgroup control did not run: {error}"))?;
        match outcome {
            Ok(cgroup) => {
                info!(
                    session_id = %session.id,
                    cgroup = %cgroup.display(),
                    ?control,
                    "the kernel confirmed the session cgroup's freezer state"
                );
                Ok(true)
            }
            Err(refusal) => {
                warn!(session_id = %session.id, ?control, %refusal, "the session cgroup control was refused");
                Err(refused(refusal.to_string()))
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = identity;
        Err(refused(
            "session cgroups (cgroup v2 `cgroup.freeze`) exist only on Linux".to_string(),
        ))
    }
}
