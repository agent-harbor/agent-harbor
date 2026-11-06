// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The running sessions whose runner is on an older Agent Harbor build than
//! the one installed (`specs/Live-Upgrades.md` § Display: `runner behind`,
//! "information only, not pending").
//!
//! Which build a runner is on is known from the host's activation store: its
//! current pointer names the installed version, and the live reference each
//! recorder keeps there names its runner's runtime root. The daemon that owns
//! the store installs a source that reads both
//! ([`RunnerBuilds::install`]); the REST layer asks it once per list or
//! detail read and marks the sessions it names
//! ([`ah_rest_api_contract::types::SessionActivity::runner_behind`]).
//! Without a source, as on a server that is not a host's daemon, no session
//! is behind.

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, OnceLock};

use ah_rest_api_contract::{Session, SessionStatus};

/// Returns the ids of the sessions whose runner is behind, read at the call.
pub type RunnerBehindSource = dyn Fn() -> HashSet<String> + Send + Sync;

/// The installed source of `runner behind`. Cheap to clone; every clone sees
/// the source installed through any of them. The default has none.
#[derive(Clone, Default)]
pub struct RunnerBuilds {
    source: Arc<OnceLock<Arc<RunnerBehindSource>>>,
}

impl fmt::Debug for RunnerBuilds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunnerBuilds")
            .field("installed", &self.source.get().is_some())
            .finish()
    }
}

impl RunnerBuilds {
    /// Install the source. The first one installed stays: a daemon has one
    /// activation store, and it is fixed for the process's life.
    pub fn install(&self, source: impl Fn() -> HashSet<String> + Send + Sync + 'static) {
        let _ = self.source.set(Arc::new(source));
    }

    /// Set each session's `runner_behind` from the source. Only a `running`
    /// session is behind: one that has ended has no runner, whatever its last
    /// reference said. The source is read only when a running session is
    /// there to mark, and on a blocking thread: it reads files and `/proc`.
    pub async fn attach(&self, sessions: &mut [Session]) {
        let behind = match self.source.get() {
            Some(source)
                if sessions.iter().any(|session| session.status == SessionStatus::Running) =>
            {
                let source = Arc::clone(source);
                // A source that panics marks nothing rather than failing the
                // read it decorates.
                tokio::task::spawn_blocking(move || source()).await.unwrap_or_default()
            }
            _ => HashSet::new(),
        };
        for session in sessions {
            session.activity.runner_behind =
                session.status == SessionStatus::Running && behind.contains(&session.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn session(id: &str, status: SessionStatus) -> Session {
        let mut session: Session = serde_json::from_value(serde_json::json!({
            "id": id,
            "task": {"prompt": "", "attachments": {}, "labels": {}},
            "agent": {"agent": {"software": "claude", "version": "latest"}},
            "runtime": {"type": "local"},
            "workspace": {"snapshotProvider": "git", "mountPath": "/w"},
            "vcs": {"repoUrl": null, "branch": null, "commit": null},
            "status": "running",
            "createdAt": "2026-11-06T00:00:00Z",
            "updatedAt": "2026-11-06T00:00:00Z",
            "links": {"self": "", "events": "", "logs": ""},
        }))
        .expect("a minimal session");
        session.status = status;
        session
    }

    /// The source's sessions are marked when running; an ended one, or one
    /// the source does not name, is cleared, whatever an earlier read said.
    #[tokio::test]
    async fn running_sessions_the_source_names_are_behind() {
        let builds = RunnerBuilds::default();
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        builds.clone().install(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            HashSet::from(["behind".to_string(), "ended".to_string()])
        });
        let mut sessions = vec![
            session("behind", SessionStatus::Running),
            session("current", SessionStatus::Running),
            session("ended", SessionStatus::Completed),
        ];
        sessions[1].activity.runner_behind = true;
        sessions[2].activity.runner_behind = true;

        builds.attach(&mut sessions).await;
        let marked: Vec<bool> =
            sessions.iter().map(|session| session.activity.runner_behind).collect();
        assert_eq!(marked, [true, false, false]);
        assert_eq!(reads.load(Ordering::SeqCst), 1, "one read per attach");

        let mut ended = vec![session("ended", SessionStatus::Completed)];
        builds.attach(&mut ended).await;
        assert_eq!(
            reads.load(Ordering::SeqCst),
            1,
            "nothing running, nothing read"
        );
    }

    /// Without a source no session is behind, and the field stays off the
    /// wire.
    #[tokio::test]
    async fn without_a_source_no_session_is_behind() {
        let mut sessions = vec![session("s", SessionStatus::Running)];
        sessions[0].activity.runner_behind = true;
        RunnerBuilds::default().attach(&mut sessions).await;
        assert!(!sessions[0].activity.runner_behind);
        let wire = serde_json::to_value(&sessions[0].activity).unwrap();
        assert!(wire.get("runner_behind").is_none(), "{wire}");
    }
}
