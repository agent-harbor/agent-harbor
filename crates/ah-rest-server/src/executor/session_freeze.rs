// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pause and resume of a supervised session this daemon launched or adopted
//! (Agent Session Supervision §4, "Pausing and resuming a daemon-launched
//! session", operator decisions 2026-12-08; milestone M4, deliverable 7).
//!
//! Such a session's agent runs under a runner whose control link is the
//! headless passthrough recorder's, which carries no signals
//! (`crates/ah-tui/src/passthrough_control_bridge.rs`), and a signal to the
//! agent alone would let its builds and helpers run on in any case. So the
//! pause stops the whole tree the runner's manifest records, through the
//! session's containment controller (`ah_session_supervision::session_pause`):
//! it freezes the session cgroup where it can, and otherwise stops the
//! exact process tree with signals. The resume undoes what the pause did.
//!
//! - the session is found to be one by its open, managed obligation and the
//!   execution identity it published; the manifest is the one that identity
//!   names (`runner_manifest_id`, keyed by the session), of the obligation's
//!   current epoch;
//! - `paused` is recorded only after the controller observed every process
//!   stopped, and together with the mechanism that stopped them
//!   (`cgroup-freeze` or `signal-stop`, on the obligation's
//!   `pause_mechanism`), which the REST answer names; `running` only after it
//!   observed them running again;
//! - a resume, also one by a daemon that restarted since the pause, undoes
//!   the mechanism recorded with the pause (a paused session with none
//!   recorded was paused by a build that only froze session cgroups);
//! - a session no mechanism can pause or resume (no running execution, a
//!   refused signal, a tree not seen stopped in time, a platform whose
//!   controller cannot pause yet) is refused with [`SessionControlRefused`],
//!   and its recorded state is not changed here. The REST fan-out restores
//!   the state its transitional write replaced
//!   (`handlers::tasks::task_lifecycle_fanout`).
//!
//! A session without such an obligation (an interactive recording, a session
//! another executor owns) keeps the runtime-controller path of
//! [`pause_session_core`] and [`TaskExecutor::resume_task`].

use super::*;

use ah_proc_contain::PauseMechanism;

/// What a daemon-launched session's control does to its tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionTreeControl {
    /// Pause: stop every process of its containment.
    Pause,
    /// Resume: undo the pause.
    Resume,
}

impl SessionTreeControl {
    fn verb(self) -> &'static str {
        match self {
            Self::Pause => "paused",
            Self::Resume => "resumed",
        }
    }
}

/// A pause or resume of a daemon-launched session that was refused: no
/// mechanism could pause (resume) its whole tree. Whatever a pause did was
/// undone, and the session's state was not changed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("session {session_id} cannot be {verb}: {reason}")]
pub struct SessionControlRefused {
    pub session_id: String,
    /// `paused` or `resumed`.
    pub verb: &'static str,
    pub reason: String,
}

/// Pause or resume the tree of `session_id` when it is a supervised session
/// this daemon launched or adopted; see the [module docs](self).
///
/// Returns `Ok(None)` when it is not one (the caller keeps its other path),
/// and the mechanism once the controller observed the tree paused (resumed)
/// and, for a pause, the mechanism is recorded.
///
/// # Errors
///
/// [`SessionControlRefused`] when it is one and cannot be paused (resumed);
/// any other error when its records cannot be read.
pub(crate) async fn control_session_tree(
    db: &Database,
    session: &Session,
    control: SessionTreeControl,
) -> anyhow::Result<Option<PauseMechanism>> {
    let tenant = tenant_context_for_launch(session)?;
    let obligations = ah_local_db::SessionObligationStore::for_database(db, &tenant);
    let Some(obligation) = obligations.get(&session.id).await? else {
        return Ok(None);
    };
    if !obligation.is_supervised() {
        return Ok(None);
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
        return Err(refused("it has no running execution".to_string()));
    };
    // The mechanism a resume undoes: the one recorded with the pause.
    let paused_by = match control {
        SessionTreeControl::Pause => None,
        SessionTreeControl::Resume => {
            match obligations.pause_mechanism(&session.id).await?.as_deref() {
                None => Some(PauseMechanism::CgroupFreeze),
                Some(name) => match PauseMechanism::from_name(name) {
                    Some(mechanism) => Some(mechanism),
                    None => {
                        return Err(refused(format!(
                            "it was paused by an unknown mechanism {name:?}"
                        )));
                    }
                },
            }
        }
    };
    #[cfg(target_os = "linux")]
    {
        use ah_session_supervision::session_pause::{SESSION_PAUSE_TIMEOUT, pausable_execution};
        let manifest = PathBuf::from(&identity.runner_manifest_id);
        let session_id = session.id.clone();
        let epoch = obligation.execution_epoch;
        let outcome = tokio::task::spawn_blocking(move || {
            let execution = pausable_execution(&manifest, &session_id, epoch)?;
            let mechanism = match paused_by {
                None => execution.pause(SESSION_PAUSE_TIMEOUT)?,
                Some(mechanism) => {
                    execution.resume(mechanism, SESSION_PAUSE_TIMEOUT)?;
                    mechanism
                }
            };
            Ok::<_, ah_session_supervision::session_pause::SessionPauseRefusal>((
                execution, mechanism,
            ))
        })
        .await
        .map_err(|error| anyhow::anyhow!("the session's pause control did not run: {error}"))?;
        let (execution, mechanism) = match outcome {
            Ok(done) => done,
            Err(refusal) => {
                warn!(session_id = %session.id, ?control, %refusal, "the session's pause control was refused");
                return Err(refused(refusal.to_string()));
            }
        };
        match control {
            SessionTreeControl::Pause => {
                if let Err(error) =
                    obligations.record_pause_mechanism(&session.id, Some(mechanism.as_str())).await
                {
                    // A pause whose mechanism is not recorded could not be
                    // undone by a daemon that restarts, so it is undone now
                    // and refused.
                    let undone = tokio::task::spawn_blocking(move || {
                        execution.resume(
                            mechanism,
                            ah_session_supervision::session_pause::SESSION_PAUSE_TIMEOUT,
                        )
                    })
                    .await;
                    warn!(session_id = %session.id, %error, ?undone, "the pause mechanism could not be recorded; the pause was undone");
                    return Err(refused(format!(
                        "the mechanism that paused it ({mechanism}) could not be recorded, so \
                         the pause was undone: {error}"
                    )));
                }
            }
            SessionTreeControl::Resume => {
                // The session runs again whether or not this is recorded; a
                // later pause records its own mechanism before `paused`.
                if let Err(error) = obligations.record_pause_mechanism(&session.id, None).await {
                    warn!(session_id = %session.id, %error, "the resumed session's pause mechanism could not be cleared");
                }
            }
        }
        info!(
            session_id = %session.id,
            ?control,
            %mechanism,
            "the containment controller observed the session's tree paused or running again"
        );
        Ok(Some(mechanism))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (identity, paused_by);
        Err(refused(
            "the containment controller of this platform cannot pause a session's tree yet"
                .to_string(),
        ))
    }
}
