// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Counters of the side effects a launch performs.
//!
//! `specs/Execution-Profiles.md` § "API and WebUI" requires the execution
//! profile preview to be pure: "without cloning, scripts, token release,
//! subscriptions, or task launch". These counters are incremented at the
//! production sites where each effect happens, so the claim can be checked
//! against a running server rather than asserted:
//!
//! | Effect | Counted where |
//! | ------ | ------------- |
//! | [`SideEffect::TaskCreation`] | `POST /api/v1/tasks` once the task row exists |
//! | [`SideEffect::Clone`] | the executor's workspace provisioning (`ah branch create`) and every project materializer `resolve` (fetch) or `materialize` (clone) the server runs |
//! | [`SideEffect::ScriptExecution`] | the executor spawning a session's agent process |
//! | [`SideEffect::TokenRelease`] | the executor placing a configured (non-placeholder) provider credential in an agent's environment |
//! | [`SideEffect::Subscription`] | registering a parent session's event subscription to a new task's sessions |
//!
//! They are plain atomics owned by the server instance (no global state), read
//! through [`crate::Server::side_effects`]; incrementing one is the only cost
//! in production.

use std::sync::atomic::{AtomicU64, Ordering};

/// A side effect a launch performs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideEffect {
    /// A task row was created.
    TaskCreation,
    /// A repository or workspace was cloned or fetched.
    Clone,
    /// A process was started on the session's behalf.
    ScriptExecution,
    /// A credential was released to a session.
    TokenRelease,
    /// A subscription was registered.
    Subscription,
}

/// The counters of one server instance.
#[derive(Debug, Default)]
pub struct SideEffectCounters {
    task_creations: AtomicU64,
    clones: AtomicU64,
    script_executions: AtomicU64,
    token_releases: AtomicU64,
    subscriptions: AtomicU64,
}

/// A point-in-time reading of the counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SideEffectSnapshot {
    /// Tasks created.
    pub task_creations: u64,
    /// Clones and fetches.
    pub clones: u64,
    /// Processes started.
    pub script_executions: u64,
    /// Credentials released.
    pub token_releases: u64,
    /// Subscriptions registered.
    pub subscriptions: u64,
}

impl SideEffectSnapshot {
    /// Whether every counter is zero.
    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }
}

impl SideEffectCounters {
    /// Count one effect.
    pub fn record(&self, effect: SideEffect) {
        let counter = match effect {
            SideEffect::TaskCreation => &self.task_creations,
            SideEffect::Clone => &self.clones,
            SideEffect::ScriptExecution => &self.script_executions,
            SideEffect::TokenRelease => &self.token_releases,
            SideEffect::Subscription => &self.subscriptions,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Read every counter.
    pub fn snapshot(&self) -> SideEffectSnapshot {
        SideEffectSnapshot {
            task_creations: self.task_creations.load(Ordering::Relaxed),
            clones: self.clones.load(Ordering::Relaxed),
            script_executions: self.script_executions.load(Ordering::Relaxed),
            token_releases: self.token_releases.load(Ordering::Relaxed),
            subscriptions: self.subscriptions.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn each_effect_moves_its_own_counter() {
        let counters = SideEffectCounters::default();
        assert!(counters.snapshot().is_zero());
        for effect in [
            SideEffect::TaskCreation,
            SideEffect::Clone,
            SideEffect::Clone,
            SideEffect::ScriptExecution,
            SideEffect::TokenRelease,
            SideEffect::Subscription,
        ] {
            counters.record(effect);
        }
        assert_eq!(
            counters.snapshot(),
            SideEffectSnapshot {
                task_creations: 1,
                clones: 2,
                script_executions: 1,
                token_releases: 1,
                subscriptions: 1,
            }
        );
    }
}
