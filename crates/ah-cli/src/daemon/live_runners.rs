// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which of the sessions a previous daemon left a starting daemon may stop
//! (`specs/Auto-Daemonization.md` § Foreground reconnection, "Adoption";
//! `specs/Live-Upgrades.md` § Daemon replacement, "Restarts keep live
//! sessions running").

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use tracing::warn;

/// The sessions whose runner process lived when this daemon started, read
/// from the `Runner` live references of the activation store
/// (`runner-<session-id>-<pid>.json`, written by `ah agent record`, which
/// names its session in the reference's `session_id` metadata).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct LiveRunners {
    /// Each session's `Runner` live references.
    runners_by_session: HashMap<String, Vec<ah_activation_store::LiveReference>>,
}

impl LiveRunners {
    /// The runners `references` name with their session. A `Runner`
    /// reference without `session_id` metadata cannot be tied to a session
    /// and spares none.
    pub(super) fn from_references(references: &[ah_activation_store::LiveReference]) -> Self {
        let mut runners_by_session: HashMap<String, Vec<ah_activation_store::LiveReference>> =
            HashMap::new();
        for reference in references {
            if reference.kind != ah_activation_store::LiveReferenceKind::Runner {
                continue;
            }
            let Some(session_id) = reference.metadata.get("session_id") else {
                continue;
            };
            runners_by_session
                .entry(session_id.clone())
                .or_default()
                .push(reference.clone());
        }
        Self { runners_by_session }
    }

    /// Whether a runner of `session_id` lives: a reference whose process is
    /// gone (dead, a zombie, or a reused pid whose start time differs from
    /// the one the reference records) spares nothing
    /// (`specs/Live-Upgrades.md` § Defects, "Stale runner references").
    pub(super) fn lives(&self, session_id: &str) -> bool {
        self.runners_by_session.get(session_id).is_some_and(|runners| {
            runners
                .iter()
                .any(|reference| !super::upgrade::runner_reference_process_gone(reference))
        })
    }

    /// The sessions with a live runner.
    pub(super) fn sessions(&self) -> HashSet<String> {
        self.runners_by_session
            .keys()
            .filter(|session_id| self.lives(session_id))
            .cloned()
            .collect()
    }

    /// [`Self::lives`], for the recording aggregator.
    pub(super) fn probe(self) -> ah_server::recorder::LiveRunnerProbe {
        Arc::new(move |session_id: &str| self.lives(session_id))
    }
}

/// Whether this daemon's start reconciles the sessions a previous daemon
/// left, and which of them it spares for their live runner. `None` for a
/// hot-upgrade successor (`--upgrade-from`): the hand-over adopts its
/// predecessor's sessions, so it runs neither startup pass.
///
/// Any other start reconciles. A live runner spares only its own session:
/// after a crash the relaunched runners start the daemon, so some runner
/// always lives then, and the sessions that died must still be stopped.
/// Without a readable activation store no session is spared for its runner;
/// the startup grace and the recorded recorder process still protect it.
pub(super) fn startup_stale_session_reconciliation(
    upgrade_from: Option<&Path>,
    activation_store: Option<&Path>,
) -> Option<LiveRunners> {
    if upgrade_from.is_some() {
        return None;
    }
    let Some(store_path) = activation_store else {
        return Some(LiveRunners::default());
    };
    let store = match ah_activation_store::ActivationStore::open(store_path) {
        Ok(store) => store,
        Err(error) => {
            warn!(
                path = %store_path.display(),
                %error,
                "failed to open activation store while checking live runners; keeping startup stale-session reconciliation enabled"
            );
            return Some(LiveRunners::default());
        }
    };
    let references = match store.live_references() {
        Ok(references) => references,
        Err(error) => {
            warn!(
                path = %store_path.display(),
                %error,
                "failed to read activation live references; keeping startup stale-session reconciliation enabled"
            );
            return Some(LiveRunners::default());
        }
    };
    Some(LiveRunners::from_references(&references))
}

#[cfg(test)]
mod tests;
