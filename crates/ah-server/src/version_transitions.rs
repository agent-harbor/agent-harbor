// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's half of a version transition
//! (`specs/Live-Upgrades.md` § Stop and resume, "What the daemon does with the
//! runner's frames"; § Version transitions are a light profile transition):
//! the session execution epoch it advances at the runner's fence, and the
//! `SessionExecutionProfileChanged` events it appends when the successor is
//! adopted or the transition is rolled back
//! ([`Agent-Session-Supervision.md`] §7.5).
//!
//! The runner reports; the daemon decides. The recording aggregator hands each
//! frame to this module and writes the events it returns into the session's
//! recording, so the runner's `session.upgrade.*` observations and the daemon's
//! records form one timeline.
//!
//! What the module keeps in memory is only a cache of the session's recording:
//! the open fence is also recorded there (`session.upgrade.fenced`), so a
//! daemon that restarts between the fence and the resume reads it back
//! ([`phase_from_recording`]) and the epoch, which is durable in the daemon's
//! database, is not advanced twice.
//!
//! [`Agent-Session-Supervision.md`]: ../../../specs/Agent-Session-Supervision.md

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_core::task_manager_wire::RunnerReplacingPayload;
use ah_domain_types::{
    ProfileSubject, ProfileVersionRef, SESSION_EXECUTION_PROFILE_CHANGED_EVENT,
    SessionExecutionProfileChanged,
};
use ah_local_db::{AnyPool, FenceDecision, SessionEpoch, SessionEpochStore};
use ah_rest_api_contract::SessionEvent;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::upgrade_frames::UpgradeFrames;

/// Recorded by the daemon when the fence advances the epoch.
pub const FENCED_EVENT: &str = "session.upgrade.fenced";
/// The runner's observation that the new runner confirmed its resume.
pub const COMPLETED_EVENT: &str = "session.upgrade.completed";
/// The runner's observation that the resume was not confirmed.
pub const FAILED_EVENT: &str = "session.upgrade.failed";
/// The runner's observation that the transition aborted.
pub const ABORTED_EVENT: &str = "session.upgrade.aborted";
/// The runner's observation that it took the session back to its source.
pub const ROLLED_BACK_EVENT: &str = "session.upgrade.rolled_back";

/// What the daemon asked a runner to move to (`PrepareUpgrade`), and what it
/// knew of the session's current build when it asked. The daemon fills in what
/// the runner cannot report: the runner's frames carry the agent's versions at
/// best, never the executables.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitionRequest {
    /// The agent executable a new launch would run (`PrepareUpgrade`'s
    /// `target_agent`).
    pub target_agent: String,
    /// The `ah` launcher the new runner starts from (`target_runner`); empty
    /// when the request named none.
    pub target_runner: String,
    /// The executable the session's agent runs now, when the daemon could read
    /// it from the runner's agent file.
    pub from_agent_executable: Option<String>,
    /// The installed build (runtime root) the session's runner runs from.
    pub from_runner: Option<String>,
    /// The installed build (runtime root) the new runner starts from.
    pub to_runner: Option<String>,
}

/// A fence the daemon advanced the epoch for, and has not seen closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenFence {
    /// The `runner_generation` of the runner that fenced.
    pub generation: u64,
    /// The epoch the fence advanced the session to.
    pub epoch: u64,
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<TransitionRequest>,
}

/// Where a session's transition stands, as far as the daemon knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// No fence is open: the last one was closed (adopted, rolled back,
    /// aborted or failed), or none was ever seen.
    Closed,
    /// A fence is open.
    Open(OpenFence),
    /// The resume of an open fence was not confirmed
    /// (`session.upgrade.failed`): nothing is adopted any more, but the
    /// runner's rollback (`session.upgrade.rolled_back`) still follows and
    /// needs the fence it undoes.
    Failed(OpenFence),
    /// The recording holds no fence at all.
    NeverFenced,
}

/// The phase `events`, a session's recording, say it is in. Used by a daemon
/// that has no memory of the session (it restarted): the last
/// `session.upgrade.fenced` that no later record closed is open. What closes
/// one is `session.upgrade.aborted`, `session.upgrade.rolled_back` or the
/// daemon's own `session.execution_profile_changed`; `session.upgrade.failed`
/// leaves it [`Phase::Failed`], open for the rollback that follows.
///
/// `session.upgrade.completed` closes nothing by itself: the daemon's own
/// `session.execution_profile_changed` is what records the adoption, so a
/// `completed` that is already in the recording when this reads it (the one
/// being handled) does not hide the fence it adopts.
pub fn phase_from_recording(events: &[SessionEvent]) -> Phase {
    let mut phase = Phase::NeverFenced;
    for event in events {
        let SessionEvent::SessionActivityObservation(observation) = event else {
            continue;
        };
        let name = String::from_utf8_lossy(&observation.name);
        match name.as_ref() {
            FENCED_EVENT => {
                if let Ok(fence) = serde_json::from_slice::<OpenFence>(&observation.payload) {
                    phase = Phase::Open(fence);
                }
            }
            FAILED_EVENT => {
                if let Phase::Open(fence) = phase {
                    phase = Phase::Failed(fence);
                }
            }
            ABORTED_EVENT | ROLLED_BACK_EVENT | SESSION_EXECUTION_PROFILE_CHANGED_EVENT => {
                if matches!(phase, Phase::Open(_) | Phase::Failed(_)) {
                    phase = Phase::Closed;
                }
            }
            _ => {}
        }
    }
    phase
}

#[derive(Default)]
struct SessionTransition {
    /// What the daemon last asked this session's runner to move to.
    request: Option<TransitionRequest>,
    /// `None` until the recording has been read or a frame has been handled.
    phase: Option<Phase>,
}

struct Inner {
    /// The daemon's database, which holds the durable epoch. `None` (an
    /// aggregator without a database) disables the epoch and the events; the
    /// request bookkeeping still clears a stale failure.
    pool: Option<AnyPool>,
    frames: UpgradeFrames,
    /// Serializes the decisions of all sessions, so two frames that race
    /// (a fence and an adoption on two connections) are decided one by one.
    /// Held across the epoch's database calls.
    serial: tokio::sync::Mutex<()>,
    sessions: Mutex<HashMap<String, SessionTransition>>,
}

/// The daemon's decisions about version transitions; cheap to clone.
#[derive(Clone)]
pub struct VersionTransitions {
    inner: Arc<Inner>,
}

impl VersionTransitions {
    /// Decisions over the daemon database `pool` (none: no epoch and no events)
    /// and the runners' last frames `frames`.
    pub fn new(pool: Option<AnyPool>, frames: UpgradeFrames) -> Self {
        Self {
            inner: Arc::new(Inner {
                pool,
                frames,
                serial: tokio::sync::Mutex::new(()),
                sessions: Mutex::new(HashMap::new()),
            }),
        }
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, SessionTransition>> {
        self.inner.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The daemon sent `PrepareUpgrade` for `session_id`: remember what it asked
    /// for (the adoption records it), and forget the failure the last request
    /// left, since this is the retry the spec allows (a pending change that
    /// changed, or an explicit `ah upgrade <agent>`).
    pub fn note_requested(&self, session_id: &str, request: TransitionRequest) {
        self.inner.frames.note_requested(session_id);
        self.sessions().entry(session_id.to_string()).or_default().request = Some(request);
    }

    /// The session ended; nothing about it is needed any more.
    pub fn forget(&self, session_id: &str) {
        self.sessions().remove(session_id);
    }

    /// Whether this daemon holds a phase for the session: when it does not,
    /// [`Self::seed`] reads one from the session's recording first.
    pub fn knows_phase(&self, session_id: &str) -> bool {
        self.sessions().get(session_id).is_some_and(|session| session.phase.is_some())
    }

    /// Seed the phase of a session this daemon has not decided about yet from
    /// its recording `events`. A phase already held is kept: the cache is
    /// newer than a recording that may not hold the daemon's last writes.
    pub fn seed(&self, session_id: &str, events: &[SessionEvent]) {
        let mut sessions = self.sessions();
        let session = sessions.entry(session_id.to_string()).or_default();
        if session.phase.is_none() {
            session.phase = Some(phase_from_recording(events));
        }
    }

    /// The epoch of `session_id` as the daemon's database holds it; `None`
    /// without a database or when it cannot be read.
    pub async fn epoch(&self, session_id: &str) -> Option<u64> {
        let pool = self.inner.pool.as_ref()?;
        let epoch = SessionEpochStore::new(pool).current(session_id).await.ok()?;
        u64::try_from(epoch.value()).ok()
    }

    /// The runner of `session_id` announced its fence (`RunnerReplacing`):
    /// record the fence, then advance the epoch. A fence that is already open
    /// (the frame came twice) changes nothing.
    ///
    /// The record goes through `record` **before** the epoch advances and names
    /// the epoch it is about to take, so a crash between the two leaves a
    /// recording that says what the epoch should be and a durable epoch one
    /// behind it, which [`Self::ensure_epoch`] makes good at the adoption: the
    /// recovery is idempotent, and no second advance follows.
    pub async fn on_replacing(
        &self,
        session_id: &str,
        payload: &RunnerReplacingPayload,
        record: impl FnOnce(&[SessionEvent]),
    ) {
        let Some(pool) = self.inner.pool.as_ref() else {
            return;
        };
        let _serial = self.inner.serial.lock().await;
        let epochs = SessionEpochStore::new(pool);
        let (open, request) = {
            let sessions = self.sessions();
            let held = sessions.get(session_id);
            let open = match held.and_then(|session| session.phase.as_ref()) {
                Some(Phase::Open(open)) if open.generation == payload.generation => {
                    Some(open.clone())
                }
                _ => None,
            };
            (open, held.and_then(|session| session.request.clone()))
        };
        if let Some(open) = open {
            debug!(%session_id, generation = payload.generation, "the fence is already open");
            self.ensure_epoch(&epochs, session_id, open.epoch).await;
            return;
        }
        let next = match epochs.current(session_id).await {
            Ok(current) => current.next(),
            Err(error) => {
                warn!(%session_id, %error, "could not read the session epoch at the fence");
                return;
            }
        };
        let fence = OpenFence {
            generation: payload.generation,
            epoch: epoch_value(next),
            from: payload.from_text(),
            to: payload.to_text(),
            request,
        };
        record(&[observation(FENCED_EVENT, &fence)]);
        match epochs.bump(session_id).await {
            Ok(epoch) if epoch == next => {
                info!(%session_id, epoch = fence.epoch, generation = fence.generation, "the fence advanced the session epoch");
            }
            Ok(epoch) => {
                warn!(%session_id, recorded = fence.epoch, durable = epoch.value(), "the epoch moved while the fence was recorded");
            }
            // The record stands; the adoption advances the epoch to it.
            Err(error) => {
                warn!(%session_id, %error, "could not advance the session epoch at the fence");
            }
        }
        self.sessions().entry(session_id.to_string()).or_default().phase = Some(Phase::Open(fence));
    }

    /// Advance the durable epoch up to `target` when it is behind (a fence was
    /// recorded and the daemon went away before the advance). Never lowers it.
    async fn ensure_epoch(&self, epochs: &SessionEpochStore<'_>, session_id: &str, target: u64) {
        for _ in 0..16 {
            match epochs.current(session_id).await {
                Ok(current) if epoch_value(current) < target => {
                    if let Err(error) = epochs.bump(session_id).await {
                        warn!(%session_id, %error, "could not bring the session epoch up to the recorded fence");
                        return;
                    }
                }
                _ => return,
            }
        }
    }

    /// The runner answered `PrepareUpgrade` with `aborted`: a fence that was
    /// open is withdrawn. The source never stopped, so the epoch the fence
    /// granted stays and is the source's; nothing is appended.
    pub async fn on_prepare_aborted(&self, session_id: &str) {
        let _serial = self.inner.serial.lock().await;
        let mut sessions = self.sessions();
        if let Some(session) = sessions.get_mut(session_id) {
            if matches!(session.phase, Some(Phase::Open(_))) {
                info!(%session_id, "the fence was withdrawn by an abort");
                session.phase = Some(Phase::Closed);
            }
        }
    }

    /// A `session.upgrade.*` observation of the runner reached the daemon.
    /// Returns the records to write. Anything else is none of this module's
    /// business and costs one string comparison.
    pub async fn on_observation(
        &self,
        session_id: &str,
        name: &[u8],
        payload: &[u8],
    ) -> Vec<SessionEvent> {
        let Some(pool) = self.inner.pool.as_ref() else {
            return Vec::new();
        };
        let name = String::from_utf8_lossy(name);
        if !matches!(
            name.as_ref(),
            COMPLETED_EVENT | FAILED_EVENT | ABORTED_EVENT | ROLLED_BACK_EVENT
        ) {
            return Vec::new();
        }
        let payload: serde_json::Value = serde_json::from_slice(payload).unwrap_or_default();
        let _serial = self.inner.serial.lock().await;
        let (phase, request) = {
            let sessions = self.sessions();
            let held = sessions.get(session_id);
            (
                held.and_then(|session| session.phase.clone()).unwrap_or(Phase::NeverFenced),
                held.and_then(|session| session.request.clone()),
            )
        };
        let epochs = SessionEpochStore::new(pool);
        match name.as_ref() {
            COMPLETED_EVENT => {
                let (fence, bumped) = match phase {
                    Phase::Open(fence) => {
                        self.ensure_epoch(&epochs, session_id, fence.epoch).await;
                        (fence, false)
                    }
                    Phase::Closed | Phase::Failed(_) => {
                        debug!(%session_id, "an adoption for a fence that is closed appends nothing");
                        return Vec::new();
                    }
                    // The `RunnerReplacing` went while no daemon was there and
                    // is not resent: the adoption fences, then adopts.
                    Phase::NeverFenced => {
                        let epoch = match epochs.bump(session_id).await {
                            Ok(epoch) => epoch,
                            Err(error) => {
                                warn!(%session_id, %error, "could not advance the session epoch");
                                return Vec::new();
                            }
                        };
                        (
                            OpenFence {
                                generation: 0,
                                epoch: epoch_value(epoch),
                                from: text(&payload, "from"),
                                to: text(&payload, "to"),
                                request,
                            },
                            true,
                        )
                    }
                };
                // Under the fence's own epoch: a successor whose fence was
                // superseded (a rollback, a newer fence) is stale and adopts
                // nothing.
                match epochs.admit(session_id, SessionEpoch::new(epoch_i64(fence.epoch))).await {
                    Ok(FenceDecision::Admitted { .. }) => {}
                    Ok(FenceDecision::RejectedStale {
                        highest_accepted, ..
                    }) => {
                        info!(
                            %session_id,
                            fence_epoch = fence.epoch,
                            current = highest_accepted.value(),
                            "a stale successor's adoption was rejected"
                        );
                        self.set_phase(session_id, Phase::Closed);
                        return Vec::new();
                    }
                    Err(error) => {
                        warn!(%session_id, %error, "could not check the session epoch");
                        return Vec::new();
                    }
                }
                let reported_to = text(&payload, "to");
                let events = changes(&fence, Some(&reported_to))
                    .into_iter()
                    .map(|change| profile_changed(&change))
                    .collect();
                info!(%session_id, epoch = fence.epoch, fenced_late = bumped, "the successor was adopted");
                self.set_phase(session_id, Phase::Closed);
                events
            }
            ROLLED_BACK_EVENT => {
                // After a resume that was not confirmed too: the rollback
                // follows `session.upgrade.failed`.
                let (Phase::Open(fence) | Phase::Failed(fence)) = phase else {
                    warn!(%session_id, "a rollback with no open fence appends nothing");
                    return Vec::new();
                };
                self.ensure_epoch(&epochs, session_id, fence.epoch).await;
                let epoch = match epochs.bump(session_id).await {
                    Ok(epoch) => epoch_value(epoch),
                    Err(error) => {
                        warn!(%session_id, %error, "could not advance the session epoch for the rollback");
                        return Vec::new();
                    }
                };
                let reason = text(&payload, "reason");
                info!(%session_id, epoch, %reason, "the transition was rolled back");
                self.set_phase(session_id, Phase::Closed);
                // The session shows the failed upgrade until a new request or
                // fence clears it.
                self.inner.frames.note_rolled_back(session_id, &reason);
                changes(&fence, None)
                    .into_iter()
                    .map(|change| change.rolled_back(&reason, epoch))
                    .map(|change| profile_changed(&change))
                    .collect()
            }
            // The resume was not confirmed: nothing is adopted any more, and
            // the rollback may follow.
            FAILED_EVENT => {
                if let Phase::Open(fence) = phase {
                    self.set_phase(session_id, Phase::Failed(fence));
                }
                Vec::new()
            }
            // The transition aborted: the version did not change and the fence
            // is over.
            _ => {
                if matches!(phase, Phase::Open(_) | Phase::Failed(_)) {
                    self.set_phase(session_id, Phase::Closed);
                }
                Vec::new()
            }
        }
    }

    fn set_phase(&self, session_id: &str, phase: Phase) {
        self.sessions().entry(session_id.to_string()).or_default().phase = Some(phase);
    }
}

/// The profile changes `fence` stands for, agent first: the agent's, and the
/// runner's when the request moved the runner's build. `reported_to` is the
/// version the new runner reported at the adoption.
fn changes(fence: &OpenFence, reported_to: Option<&str>) -> Vec<SessionExecutionProfileChanged> {
    let request = fence.request.as_ref();
    let to_version = match reported_to {
        Some(reported) if !reported.is_empty() && reported != "?" => reported,
        _ => fence.to.as_str(),
    };
    let mut changes = vec![SessionExecutionProfileChanged::version(
        ProfileSubject::Agent,
        ProfileVersionRef::known(
            &fence.from,
            request.and_then(|r| r.from_agent_executable.as_deref()).unwrap_or(""),
        ),
        ProfileVersionRef::known(to_version, request.map_or("", |r| r.target_agent.as_str())),
        fence.epoch,
    )];
    if let Some(request) = request {
        if let (Some(from), Some(to)) = (&request.from_runner, &request.to_runner) {
            if from != to {
                changes.push(SessionExecutionProfileChanged::version(
                    ProfileSubject::Runner,
                    ProfileVersionRef::known(from, ""),
                    ProfileVersionRef::known(to, &request.target_runner),
                    fence.epoch,
                ));
            }
        }
    }
    changes
}

fn profile_changed(change: &SessionExecutionProfileChanged) -> SessionEvent {
    observation(SESSION_EXECUTION_PROFILE_CHANGED_EVENT, change)
}

fn observation(name: &str, payload: &impl Serialize) -> SessionEvent {
    SessionEvent::session_activity_observation(
        name,
        serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string()),
        u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0),
    )
}

fn text(payload: &serde_json::Value, key: &str) -> String {
    payload.get(key).and_then(|value| value.as_str()).unwrap_or("").to_string()
}

fn epoch_value(epoch: SessionEpoch) -> u64 {
    u64::try_from(epoch.value()).unwrap_or(0)
}

fn epoch_i64(epoch: u64) -> i64 {
    i64::try_from(epoch).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fenced(generation: u64, epoch: u64) -> SessionEvent {
        observation(
            FENCED_EVENT,
            &OpenFence {
                generation,
                epoch,
                from: "1".into(),
                to: "?".into(),
                request: None,
            },
        )
    }

    fn named(name: &str) -> SessionEvent {
        SessionEvent::session_activity_observation(name, "{}", 1)
    }

    /// A daemon with no memory of a session reads the open fence from its
    /// recording: the last one no later record closed.
    #[test]
    fn the_phase_is_read_from_the_recording() {
        assert_eq!(phase_from_recording(&[]), Phase::NeverFenced);
        let open = phase_from_recording(&[fenced(1, 1)]);
        assert!(
            matches!(open, Phase::Open(ref f) if f.epoch == 1),
            "{open:?}"
        );
        // The runner's `completed` closes nothing: the daemon's profile change
        // does, and the one being handled is already in the recording.
        let adopting = phase_from_recording(&[fenced(1, 1), named(COMPLETED_EVENT)]);
        assert!(matches!(adopting, Phase::Open(_)), "{adopting:?}");
        // A failed resume leaves the fence open for the rollback; the rollback
        // and the abort close it.
        let failed = phase_from_recording(&[fenced(1, 1), named(FAILED_EVENT)]);
        assert!(
            matches!(failed, Phase::Failed(ref f) if f.epoch == 1),
            "{failed:?}"
        );
        assert_eq!(
            phase_from_recording(&[fenced(1, 1), named(FAILED_EVENT), named(ROLLED_BACK_EVENT)]),
            Phase::Closed
        );
        for closer in [
            ABORTED_EVENT,
            ROLLED_BACK_EVENT,
            SESSION_EXECUTION_PROFILE_CHANGED_EVENT,
        ] {
            assert_eq!(
                phase_from_recording(&[fenced(1, 1), named(closer)]),
                Phase::Closed,
                "{closer}"
            );
        }
        // A later fence opens again.
        let again = phase_from_recording(&[
            fenced(1, 1),
            named(SESSION_EXECUTION_PROFILE_CHANGED_EVENT),
            fenced(2, 2),
        ]);
        assert!(
            matches!(again, Phase::Open(ref f) if f.epoch == 2),
            "{again:?}"
        );
        // An abort before any fence has nothing to close.
        assert_eq!(
            phase_from_recording(&[named(ABORTED_EVENT)]),
            Phase::NeverFenced
        );
    }

    /// The runner's move is a change of its own only when the build moved.
    #[test]
    fn the_runner_change_is_present_only_when_the_build_moved() {
        let mut fence = OpenFence {
            generation: 1,
            epoch: 1,
            from: "1".into(),
            to: "?".into(),
            request: Some(TransitionRequest {
                target_agent: "/new".into(),
                target_runner: "/b/bin/ah".into(),
                from_agent_executable: None,
                from_runner: Some("/a".into()),
                to_runner: Some("/b".into()),
            }),
        };
        assert_eq!(changes(&fence, None).len(), 2);
        fence.request.as_mut().unwrap().to_runner = Some("/a".into());
        assert_eq!(changes(&fence, None).len(), 1);
        fence.request = None;
        let only = changes(&fence, Some("2"));
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].to.version.as_deref(), Some("2"));
    }
}
