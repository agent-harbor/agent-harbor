// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stops and cancels that reach a session while the executor is launching it.
//!
//! The executor launches a session in stages (`TaskExecutor::start_task_inner`):
//! it claims the queued row, provisions the workspace, marks the session
//! `running`, prepares the launch and only then spawns the agent process and
//! registers it in `running_tasks`. A stop or cancel
//! (`DELETE /api/v1/tasks/{id}`, `POST /api/v1/tasks/{id}/stop`, the
//! scheduled-task runner's in-process cancel) acts on what is registered: until
//! the process exists there is nothing to retire, and the launch went on to
//! overwrite the `cancelled` it found with `running` from its own copy of the
//! session and start the agent anyway. The cancel was lost.
//!
//! A [`LaunchFence`] is the launch's half of the fix: it is open from the claim
//! until the agent is registered, and a stop or cancel records itself on it
//! ([`LaunchFences::withdraw`]). The launch checks it between stages and, held
//! across the spawn and the registration ([`LaunchFence::hold`]), once more
//! immediately before the spawn. So every stop or cancel either reaches the
//! launch before the spawn — the agent is never started and the launch ends the
//! session itself — or waits for the spawn and then finds the process
//! registered and retires it.
//!
//! `specs/REST-Service/API.md` § "Task-level Pause / Resume / Stop" states the
//! guarantee.

use std::collections::HashMap;
use std::sync::Arc;

use ah_rest_api_contract::SessionStatus;

/// A stop or cancel recorded against an in-progress launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Withdrawal {
    /// `POST .../stop`: the session ends `stopped`.
    Stopped,
    /// `DELETE ...`: the session ends `cancelled`. Stronger than a stop: a
    /// cancel recorded after a stop wins, a stop after a cancel does not
    /// undo it.
    Cancelled,
}

impl Withdrawal {
    /// The terminal status the session takes when its launch is abandoned.
    pub(crate) fn status(self) -> SessionStatus {
        match self {
            Withdrawal::Stopped => SessionStatus::Stopped,
            Withdrawal::Cancelled => SessionStatus::Cancelled,
        }
    }

    fn merge(current: Option<Self>, requested: Self) -> Self {
        match current {
            Some(Withdrawal::Cancelled) => Withdrawal::Cancelled,
            _ => requested,
        }
    }
}

type Slot = Arc<tokio::sync::Mutex<Option<Withdrawal>>>;

/// The launches in progress on one executor, by session id.
#[derive(Debug, Default)]
pub(crate) struct LaunchFences {
    /// A plain mutex: it is held only to look up or replace an entry, never
    /// across an await, and [`LaunchFence`]'s `Drop` must take it.
    fences: std::sync::Mutex<HashMap<String, Slot>>,
}

impl LaunchFences {
    /// Open the fence of `session_id`'s launch. The caller has claimed the
    /// session, so no other launch of it is in progress on this executor.
    pub(crate) fn open(self: &Arc<Self>, session_id: &str) -> LaunchFence {
        let slot: Slot = Arc::default();
        self.lock().insert(session_id.to_string(), Arc::clone(&slot));
        LaunchFence {
            fences: Arc::clone(self),
            session_id: session_id.to_string(),
            slot,
        }
    }

    /// Record a stop or cancel of `session_id` on its launch, if one is in
    /// progress; whether one was.
    ///
    /// Waits while the launch holds its fence across the spawn
    /// ([`LaunchFence::hold`]): when this returns, the launch has either seen
    /// the withdrawal or registered its agent process, which the caller then
    /// retires as usual.
    pub(crate) async fn withdraw(&self, session_id: &str, withdrawal: Withdrawal) -> bool {
        let Some(slot) = self.lock().get(session_id).cloned() else {
            return false;
        };
        let mut recorded = slot.lock().await;
        *recorded = Some(Withdrawal::merge(*recorded, withdrawal));
        true
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Slot>> {
        // A panic while the map was held leaves it consistent (every critical
        // section is a single insert, lookup or remove), so poisoning is not a
        // reason to stop honouring cancels.
        self.fences.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// One launch's fence; closed when dropped, whichever way the launch ends.
#[derive(Debug)]
pub(crate) struct LaunchFence {
    fences: Arc<LaunchFences>,
    session_id: String,
    slot: Slot,
}

impl LaunchFence {
    /// The stop or cancel recorded so far, if any.
    pub(crate) async fn withdrawn(&self) -> Option<Withdrawal> {
        *self.slot.lock().await
    }

    /// Hold the fence: no stop or cancel can be recorded until the guard is
    /// dropped. The launch holds it from its last check across the spawn and
    /// the registration of the agent process.
    ///
    /// The guard owns its lock, so the launch can move it into the task that
    /// performs the spawn and the registration and that outlives the future
    /// that started it (`TaskExecutor::start_task_inner`).
    pub(crate) async fn hold(&self) -> tokio::sync::OwnedMutexGuard<Option<Withdrawal>> {
        Arc::clone(&self.slot).lock_owned().await
    }
}

impl Drop for LaunchFence {
    fn drop(&mut self) {
        let mut fences = self.fences.lock();
        // Only this launch's entry: a later launch of the same session (a
        // relaunch after this one ended) owns its own.
        if fences.get(&self.session_id).is_some_and(|slot| Arc::ptr_eq(slot, &self.slot)) {
            fences.remove(&self.session_id);
        }
    }
}

/// Where a launch is, for [`LaunchProbe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchStage {
    /// About to claim the queued session: its status is `queued`.
    Queued,
    /// Claimed (`provisioning`), before the workspace is provisioned.
    Claimed,
    /// The supervision obligation that will own the session's workspace is
    /// committed and the workspace does not exist yet: the last point at which
    /// a crash leaves an obligation with nothing allocated under it.
    WorkspaceIntentCommitted,
    /// The workspace is provisioned; the session is still `provisioning`.
    Provisioned,
    /// The session is `running` and its launch is prepared; the agent process
    /// is not started yet.
    Starting,
}

/// Test-support seam into a launch: awaited at each [`LaunchStage`], so a test
/// can stop or cancel a session at exactly that point instead of hoping a
/// sleep lands there.
///
/// Only code can install it (`TaskExecutor::with_launch_probe`,
/// `DefaultServerDependencies::new_with_launch_probe`): no configuration file
/// or request reaches it, so although the `test-support` feature is on by
/// default it is `None` in every server that is not such a test.
#[cfg(feature = "test-support")]
#[async_trait::async_trait]
pub trait LaunchProbe: Send + Sync + std::fmt::Debug {
    /// `session_id`'s launch reached `stage`.
    async fn reached(&self, session_id: &str, stage: LaunchStage);

    /// `session_id`'s launch attempt is over: `agent_started` says whether it
    /// left an agent process registered.
    async fn ended(&self, _session_id: &str, _agent_started: bool) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_withdrawal_reaches_only_a_launch_in_progress() {
        let fences = Arc::new(LaunchFences::default());
        assert!(
            !fences.withdraw("s", Withdrawal::Cancelled).await,
            "no launch is in progress"
        );
        let fence = fences.open("s");
        assert_eq!(fence.withdrawn().await, None);
        assert!(fences.withdraw("s", Withdrawal::Stopped).await);
        assert_eq!(fence.withdrawn().await, Some(Withdrawal::Stopped));
        // A cancel after a stop wins; a stop after a cancel does not undo it.
        assert!(fences.withdraw("s", Withdrawal::Cancelled).await);
        assert!(fences.withdraw("s", Withdrawal::Stopped).await);
        assert_eq!(fence.withdrawn().await, Some(Withdrawal::Cancelled));
        drop(fence);
        assert!(
            !fences.withdraw("s", Withdrawal::Cancelled).await,
            "the fence closes when the launch ends"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_withdrawal_waits_for_a_held_fence() {
        let fences = Arc::new(LaunchFences::default());
        let fence = fences.open("s");
        let held = fence.hold().await;
        let mut withdrawing = std::pin::pin!(fences.withdraw("s", Withdrawal::Cancelled));
        // While held, the withdrawal cannot complete (the launch is spawning
        // and registering its agent, which the canceller then retires).
        assert!(
            futures::poll!(withdrawing.as_mut()).is_pending(),
            "a withdrawal passed a held fence"
        );
        assert_eq!(*held, None);
        drop(held);
        assert!(withdrawing.await);
        assert_eq!(fence.withdrawn().await, Some(Withdrawal::Cancelled));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn closing_an_old_fence_leaves_a_newer_launch_open() {
        let fences = Arc::new(LaunchFences::default());
        let old = fences.open("s");
        let new = fences.open("s");
        drop(old);
        assert!(fences.withdraw("s", Withdrawal::Cancelled).await);
        assert_eq!(new.withdrawn().await, Some(Withdrawal::Cancelled));
    }
}
