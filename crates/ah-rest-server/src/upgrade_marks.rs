// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The upgrade state of each running session, as its daemon judges it
//! (`specs/Live-Upgrades.md` § Display): `runner behind`, a runner on an older
//! Agent Harbor build than the one installed ("information only, not
//! pending"), and an agent upgrade pending, a newer agent executable that a
//! new launch would run (§ Detecting a pending upgrade).
//!
//! Both come from the host: the activation store (the installed version, and
//! the live reference each recorder keeps there naming its runner's runtime
//! root) and the agent file each runner keeps in the runners directory. The
//! daemon installs a source that reads them ([`UpgradeMarks::install`]); the
//! REST layer asks it once per list or detail read, for the running sessions
//! being returned, and marks the sessions it names
//! ([`ah_rest_api_contract::types::SessionActivity::runner_behind`],
//! [`ah_rest_api_contract::types::SessionActivity::agent_upgrade_pending`]).
//! Without a source, as on a server that is not a host's daemon, no session
//! is marked.

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, OnceLock};

use ah_rest_api_contract::{Session, SessionStatus};

/// How long a list or detail read waits for the marks before it answers
/// without them.
pub const SOURCE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

/// The sessions a source marks, by id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpgradeMarkSets {
    pub runner_behind: HashSet<String>,
    pub agent_upgrade_pending: HashSet<String>,
}

/// Given the ids of the running sessions being returned, returns the ones it
/// marks, read at the call.
pub type UpgradeMarkSource = dyn Fn(&[String]) -> UpgradeMarkSets + Send + Sync;

/// The installed source of the upgrade marks. Cheap to clone; every clone
/// sees the source installed through any of them. The default has none.
#[derive(Clone, Default)]
pub struct UpgradeMarks {
    source: Arc<OnceLock<Arc<UpgradeMarkSource>>>,
}

impl fmt::Debug for UpgradeMarks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpgradeMarks")
            .field("installed", &self.source.get().is_some())
            .finish()
    }
}

impl UpgradeMarks {
    /// Install the source. The first one installed stays: a daemon has one
    /// activation store and one runners directory, fixed for its life.
    pub fn install(&self, source: impl Fn(&[String]) -> UpgradeMarkSets + Send + Sync + 'static) {
        let _ = self.source.set(Arc::new(source));
    }

    /// Set each session's `runner_behind` and `agent_upgrade_pending` from
    /// the source. Only a `running` session is marked: one that has ended has
    /// no runner, whatever its last reference or record said. The source is
    /// read only when a running session is there to mark, and on a blocking
    /// thread: it reads files and `/proc`.
    pub async fn attach(&self, sessions: &mut [Session]) {
        self.attach_within(sessions, SOURCE_DEADLINE).await;
    }

    /// [`Self::attach`], waiting at most `deadline` for the source.
    pub async fn attach_within(&self, sessions: &mut [Session], deadline: std::time::Duration) {
        let running: Vec<String> = sessions
            .iter()
            .filter(|session| session.status == SessionStatus::Running)
            .map(|session| session.id.clone())
            .collect();
        let marks = match self.source.get() {
            Some(source) if !running.is_empty() => {
                let source = Arc::clone(source);
                // A source that panics, or takes longer than
                // [`SOURCE_DEADLINE`] (a stalled filesystem), marks nothing
                // rather than failing or holding up the read it decorates.
                let read = tokio::task::spawn_blocking(move || source(&running));
                match tokio::time::timeout(deadline, read).await {
                    Ok(Ok(marks)) => marks,
                    Ok(Err(_)) | Err(_) => UpgradeMarkSets::default(),
                }
            }
            _ => UpgradeMarkSets::default(),
        };
        for session in sessions {
            let running = session.status == SessionStatus::Running;
            session.activity.runner_behind = running && marks.runner_behind.contains(&session.id);
            session.activity.agent_upgrade_pending =
                running && marks.agent_upgrade_pending.contains(&session.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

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

    /// The source is asked about the running sessions only; the ones it names
    /// are marked, an ended one or one it does not name is cleared, whatever
    /// an earlier read said.
    #[tokio::test]
    async fn running_sessions_the_source_names_are_marked() {
        let marks = UpgradeMarks::default();
        let asked = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let recorded = asked.clone();
        marks.clone().install(move |ids| {
            recorded.lock().unwrap().push(ids.to_vec());
            UpgradeMarkSets {
                runner_behind: HashSet::from(["behind".to_string(), "ended".to_string()]),
                agent_upgrade_pending: HashSet::from(["pending".to_string(), "ended".to_string()]),
            }
        });
        let mut sessions = vec![
            session("behind", SessionStatus::Running),
            session("pending", SessionStatus::Running),
            session("current", SessionStatus::Running),
            session("ended", SessionStatus::Completed),
        ];
        sessions[2].activity.runner_behind = true;
        sessions[2].activity.agent_upgrade_pending = true;
        sessions[3].activity.runner_behind = true;

        marks.attach(&mut sessions).await;
        let marked: Vec<(bool, bool)> = sessions
            .iter()
            .map(|session| {
                (
                    session.activity.runner_behind,
                    session.activity.agent_upgrade_pending,
                )
            })
            .collect();
        assert_eq!(
            marked,
            [(true, false), (false, true), (false, false), (false, false)]
        );
        assert_eq!(
            *asked.lock().unwrap(),
            [vec![
                "behind".to_string(),
                "pending".to_string(),
                "current".to_string()
            ]],
            "one read per attach, of the running sessions"
        );

        let mut ended = vec![session("ended", SessionStatus::Completed)];
        marks.attach(&mut ended).await;
        assert_eq!(
            asked.lock().unwrap().len(),
            1,
            "nothing running, nothing read"
        );
    }

    /// A source that stalls does not hold up the read: past the deadline it
    /// answers with no marks.
    #[tokio::test]
    async fn a_stalled_source_marks_nothing_past_the_deadline() {
        let marks = UpgradeMarks::default();
        marks.install(|_| {
            std::thread::sleep(std::time::Duration::from_millis(500));
            UpgradeMarkSets {
                runner_behind: HashSet::from(["s".to_string()]),
                agent_upgrade_pending: HashSet::new(),
            }
        });
        let mut sessions = vec![session("s", SessionStatus::Running)];
        marks.attach_within(&mut sessions, std::time::Duration::from_millis(50)).await;
        assert!(!sessions[0].activity.runner_behind);
    }

    /// Without a source no session is marked, and the fields stay off the
    /// wire.
    #[tokio::test]
    async fn without_a_source_no_session_is_marked() {
        let mut sessions = vec![session("s", SessionStatus::Running)];
        sessions[0].activity.runner_behind = true;
        sessions[0].activity.agent_upgrade_pending = true;
        UpgradeMarks::default().attach(&mut sessions).await;
        assert!(!sessions[0].activity.runner_behind);
        assert!(!sessions[0].activity.agent_upgrade_pending);
        let wire = serde_json::to_value(&sessions[0].activity).unwrap();
        assert!(wire.get("runner_behind").is_none(), "{wire}");
        assert!(wire.get("agent_upgrade_pending").is_none(), "{wire}");
    }
}
