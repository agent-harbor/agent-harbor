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
//!
//! A session another machine's daemon registered (one that withholds fields,
//! [`Session::withheld`]) is not this host's to judge: it keeps the marks
//! its daemon reported with its registration, while it is `running`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, OnceLock};

use ah_rest_api_contract::{Session, SessionStatus};

/// How long a list or detail read waits for the marks before it answers
/// with each session's last ones ([`UpgradeMarks::attach`]).
pub const SOURCE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

/// The sessions a source marks, by id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpgradeMarkSets {
    pub runner_behind: HashSet<String>,
    pub agent_upgrade_pending: HashSet<String>,
    /// The sessions whose runner aborted the preparation of an agent
    /// upgrade, with the reason (`SessionActivity::agent_upgrade_failed`).
    pub agent_upgrade_failed: HashMap<String, String>,
    /// The servers that have not accepted each session's registration yet
    /// (`SessionActivity::unregistered_with`), for the sessions that have
    /// any.
    pub unregistered_with: HashMap<String, Vec<String>>,
}

/// Given the ids of the running sessions being returned, returns the ones it
/// marks, read at the call.
pub type UpgradeMarkSource = dyn Fn(&[String]) -> UpgradeMarkSets + Send + Sync;

/// The installed source of the upgrade marks. Cheap to clone; every clone
/// sees the source installed through any of them. The default has none.
#[derive(Clone, Default)]
pub struct UpgradeMarks {
    source: Arc<OnceLock<Arc<UpgradeMarkSource>>>,
    /// Each session's marks as the source last answered them: the sessions
    /// it last marked, per mark. A read the source does not answer reads
    /// these for the sessions it asked about.
    last: Arc<std::sync::Mutex<UpgradeMarkSets>>,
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
            .filter(|session| session.status == SessionStatus::Running && judged_here(session))
            .map(|session| session.id.clone())
            .collect();
        let marks = match self.source.get() {
            Some(source) if !running.is_empty() => {
                let source = Arc::clone(source);
                let asked = running.clone();
                // A source that panics, or takes longer than
                // [`SOURCE_DEADLINE`] (a stalled filesystem), neither fails
                // nor holds up the read it decorates: each session it asked
                // about reads the marks the source last gave it. Not none: a
                // read that could not judge is no judgment that nothing is
                // marked, and the marks go on to every hub the daemon
                // registers its sessions with, where a mark dropped for one
                // read would be withdrawn and sent again. The answer of a
                // read that missed its deadline is not kept when it comes.
                let read = tokio::task::spawn_blocking(move || source(&running));
                let answer = tokio::time::timeout(deadline, read).await;
                let mut last = self.last.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Ok(Ok(marks)) = &answer {
                    remember(&mut last, &asked, marks);
                }
                // Sessions that ended are forgotten, so what is kept stays
                // bounded by the running sessions.
                for session in sessions.iter().filter(|s| s.status != SessionStatus::Running) {
                    last.runner_behind.remove(&session.id);
                    last.agent_upgrade_pending.remove(&session.id);
                    last.agent_upgrade_failed.remove(&session.id);
                    last.unregistered_with.remove(&session.id);
                }
                match answer {
                    Ok(Ok(marks)) => marks,
                    Ok(Err(_)) | Err(_) => last.clone(),
                }
            }
            _ => UpgradeMarkSets::default(),
        };
        for session in sessions {
            let running = session.status == SessionStatus::Running;
            if judged_here(session) {
                session.activity.runner_behind =
                    running && marks.runner_behind.contains(&session.id);
                session.activity.agent_upgrade_pending =
                    running && marks.agent_upgrade_pending.contains(&session.id);
                session.activity.agent_upgrade_failed =
                    marks.agent_upgrade_failed.get(&session.id).filter(|_| running).cloned();
                session.activity.unregistered_with = marks
                    .unregistered_with
                    .get(&session.id)
                    .filter(|_| running)
                    .cloned()
                    .unwrap_or_default();
            } else {
                session.activity.runner_behind &= running;
                session.activity.agent_upgrade_pending &= running;
                if !running {
                    session.activity.agent_upgrade_failed = None;
                }
            }
        }
    }
}

/// Replace what `last` holds for the sessions `asked` about with `marks`.
fn remember(last: &mut UpgradeMarkSets, asked: &[String], marks: &UpgradeMarkSets) {
    for id in asked {
        match marks.agent_upgrade_failed.get(id) {
            Some(reason) => {
                last.agent_upgrade_failed.insert(id.clone(), reason.clone());
            }
            None => {
                last.agent_upgrade_failed.remove(id);
            }
        }
        match marks.unregistered_with.get(id) {
            Some(servers) => {
                last.unregistered_with.insert(id.clone(), servers.clone());
            }
            None => {
                last.unregistered_with.remove(id);
            }
        }
    }
    for (kept, answered) in [
        (&mut last.runner_behind, &marks.runner_behind),
        (
            &mut last.agent_upgrade_pending,
            &marks.agent_upgrade_pending,
        ),
    ] {
        for id in asked {
            if answered.contains(id) {
                kept.insert(id.clone());
            } else {
                kept.remove(id);
            }
        }
    }
}

/// Whether this host judges `session`'s marks: every session but one another
/// machine's daemon registered, which withholds fields and carries the marks
/// that daemon reported.
fn judged_here(session: &Session) -> bool {
    session.withheld.is_empty()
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
                agent_upgrade_failed: HashMap::new(),
                unregistered_with: HashMap::new(),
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
                agent_upgrade_failed: HashMap::new(),
                unregistered_with: HashMap::new(),
            }
        });
        let mut sessions = vec![session("s", SessionStatus::Running)];
        marks.attach_within(&mut sessions, std::time::Duration::from_millis(50)).await;
        assert!(!sessions[0].activity.runner_behind);
    }

    /// A session another machine's daemon registered keeps the marks it
    /// reported, is never asked about, and loses them once it is not running.
    #[tokio::test]
    async fn a_session_another_daemon_registered_keeps_what_it_reported() {
        let marks = UpgradeMarks::default();
        let asked = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded = Arc::clone(&asked);
        marks.install(move |ids: &[String]| {
            recorded.lock().unwrap().extend(ids.iter().cloned());
            UpgradeMarkSets::default()
        });
        let mut sessions = vec![
            session("remote", SessionStatus::Running),
            session("remote-ended", SessionStatus::Completed),
            session("local", SessionStatus::Running),
        ];
        for session in &mut sessions {
            session.activity.runner_behind = true;
            session.activity.agent_upgrade_pending = true;
        }
        for session in &mut sessions[..2] {
            session.withheld = vec![ah_rest_api_contract::SESSION_WITHHELD_WORKSPACE.to_string()];
        }
        marks.attach(&mut sessions).await;
        let read: Vec<(bool, bool)> = sessions
            .iter()
            .map(|s| (s.activity.runner_behind, s.activity.agent_upgrade_pending))
            .collect();
        assert_eq!(read, vec![(true, true), (false, false), (false, false)]);
        assert_eq!(*asked.lock().unwrap(), vec!["local".to_string()]);
    }

    /// A read the source does not answer in time, or answers by panicking,
    /// reads for each session it asked about the marks the source last gave
    /// that session, whatever other sessions were asked about since (the
    /// daemon's upload asks about one session at a time); a session that
    /// ended is forgotten.
    #[tokio::test]
    async fn a_read_the_source_misses_keeps_each_sessions_last_marks() {
        let marks = UpgradeMarks::default();
        // What the source does next: answer, stall until released, or panic.
        let mode = Arc::new(Mutex::new("answer"));
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Arc::new(Mutex::new(released));
        let current = Arc::clone(&mode);
        marks.install(move |ids: &[String]| {
            let mode = *current.lock().unwrap();
            match mode {
                "stall" => {
                    let _ = released.lock().unwrap().recv();
                }
                "panic" => panic!("the source failed"),
                _ => {}
            }
            // X's runner is behind and its agent upgrade pending; Y has
            // nothing.
            let marked = |id: &String| id == "x";
            UpgradeMarkSets {
                runner_behind: ids.iter().filter(|id| marked(id)).cloned().collect(),
                agent_upgrade_pending: ids.iter().filter(|id| marked(id)).cloned().collect(),
                agent_upgrade_failed: HashMap::new(),
                unregistered_with: HashMap::new(),
            }
        });
        let read = |id: &str| vec![session(id, SessionStatus::Running)];
        let state = |sessions: &[Session]| {
            (
                sessions[0].activity.runner_behind,
                sessions[0].activity.agent_upgrade_pending,
            )
        };

        let mut x = read("x");
        marks.attach(&mut x).await;
        assert_eq!(state(&x), (true, true));
        // Another session is asked about, and answered, since.
        let mut y = read("y");
        marks.attach(&mut y).await;
        assert_eq!(state(&y), (false, false));

        let short = std::time::Duration::from_millis(50);
        for failure in ["stall", "panic"] {
            *mode.lock().unwrap() = failure;
            let mut x = read("x");
            marks.attach_within(&mut x, short).await;
            assert_eq!(state(&x), (true, true), "x after a {failure}");
            let mut y = read("y");
            marks.attach_within(&mut y, short).await;
            assert_eq!(state(&y), (false, false), "y after a {failure}");
        }
        // Each stalled read is released, so no blocking thread outlives the
        // test.
        for _ in 0..2 {
            let _ = release.send(());
        }

        // X ended: forgotten, so a later read that cannot judge does not
        // bring its marks back.
        *mode.lock().unwrap() = "panic";
        let mut ended = vec![
            session("x", SessionStatus::Completed),
            session("y", SessionStatus::Running),
        ];
        marks.attach_within(&mut ended, short).await;
        let mut x = read("x");
        marks.attach_within(&mut x, short).await;
        assert_eq!(state(&x), (false, false), "an ended session is forgotten");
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

    /// A session whose runner aborted the preparation of an upgrade carries the
    /// reason while it runs, and the last one is kept for a read the source
    /// does not answer; an ended session or one the source does not name carries
    /// none.
    #[tokio::test]
    async fn the_reason_an_upgrade_aborted_is_carried_while_the_session_runs() {
        let marks = UpgradeMarks::default();
        let answer = Arc::new(Mutex::new(Some("quit-unknown".to_string())));
        let source = Arc::clone(&answer);
        marks.install(move |ids| {
            if ids.iter().any(|id| id == "slow") {
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            UpgradeMarkSets {
                agent_upgrade_failed: source
                    .lock()
                    .unwrap()
                    .clone()
                    .map(|reason| HashMap::from([("failed".to_string(), reason)]))
                    .unwrap_or_default(),
                ..UpgradeMarkSets::default()
            }
        });
        let mut sessions = vec![
            session("failed", SessionStatus::Running),
            session("other", SessionStatus::Running),
        ];
        marks.attach(&mut sessions).await;
        assert_eq!(
            sessions[0].activity.agent_upgrade_failed.as_deref(),
            Some("quit-unknown")
        );
        assert_eq!(sessions[1].activity.agent_upgrade_failed, None);

        // The runner was asked again and the failure cleared.
        *answer.lock().unwrap() = None;
        marks.attach(&mut sessions).await;
        assert_eq!(sessions[0].activity.agent_upgrade_failed, None);

        // A session that ended carries none, whatever the source says.
        *answer.lock().unwrap() = Some("copy-failed".to_string());
        let mut ended = vec![session("failed", SessionStatus::Completed)];
        marks.attach(&mut ended).await;
        assert_eq!(ended[0].activity.agent_upgrade_failed, None);
    }

    /// The servers that have not accepted a running session's registration
    /// are carried while it runs and the source names them; a session the
    /// source no longer names, or one that ended, carries none. A session
    /// another machine's daemon registered is not this host's to judge and
    /// carries none either.
    #[tokio::test]
    async fn the_servers_a_running_session_is_unregistered_with_are_carried() {
        let marks = UpgradeMarks::default();
        let answer = Arc::new(Mutex::new(vec!["hub".to_string()]));
        let source = Arc::clone(&answer);
        marks.install(move |_ids| {
            let servers = source.lock().unwrap().clone();
            UpgradeMarkSets {
                unregistered_with: if servers.is_empty() {
                    HashMap::new()
                } else {
                    HashMap::from([("pending".to_string(), servers)])
                },
                ..UpgradeMarkSets::default()
            }
        });
        let mut sessions = vec![
            session("pending", SessionStatus::Running),
            session("known", SessionStatus::Running),
        ];
        marks.attach(&mut sessions).await;
        assert_eq!(sessions[0].activity.unregistered_with, ["hub"]);
        assert!(sessions[1].activity.unregistered_with.is_empty());

        // The hub accepted it.
        answer.lock().unwrap().clear();
        marks.attach(&mut sessions).await;
        assert!(sessions[0].activity.unregistered_with.is_empty());

        // An ended session carries none, whatever the source says.
        *answer.lock().unwrap() = vec!["hub".to_string()];
        let mut ended = vec![session("pending", SessionStatus::Completed)];
        ended[0].activity.unregistered_with = vec!["hub".to_string()];
        marks.attach(&mut ended).await;
        assert!(ended[0].activity.unregistered_with.is_empty());

        // Another machine's session keeps what it was given: nothing.
        let mut remote = vec![session("pending", SessionStatus::Running)];
        remote[0].withheld = vec!["workspace".to_string()];
        marks.attach(&mut remote).await;
        assert!(remote[0].activity.unregistered_with.is_empty());
    }

    /// A session another machine's daemon registered carries no abort reason
    /// once it is not running, like the other marks.
    #[tokio::test]
    async fn a_session_another_daemon_registered_loses_the_abort_reason_when_it_ends() {
        let marks = UpgradeMarks::default();
        marks.install(|_| UpgradeMarkSets::default());
        let mut ended = session("far", SessionStatus::Completed);
        ended.withheld = vec![ah_rest_api_contract::SESSION_WITHHELD_WORKSPACE.to_string()];
        ended.activity.agent_upgrade_failed = Some("quit-unknown".to_string());
        let mut sessions = vec![ended];
        marks.attach(&mut sessions).await;
        assert_eq!(sessions[0].activity.agent_upgrade_failed, None);
    }
}
