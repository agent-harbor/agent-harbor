// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's trigger for the `eager` agent policy
//! (`specs/Live-Upgrades.md` § Policy, § Stop and resume step 1).
//!
//! On a timer the daemon rechecks each running session's agent without a
//! list or detail read asking ([`AgentRecheck`]; "a recheck that runs
//! without a read, which the `eager` policy needs"), reads the `[upgrades]`
//! policy for the sessions found pending ([`AgentRecheck::eager_pending`],
//! which names a session's agent from the daemon's own session row, never
//! from the agent-writable record) and sends `PrepareUpgrade` to the runner
//! of each one whose policy is `eager`.
//!
//! It asks **at most once per pending change**: a session is asked again only
//! when the file a new launch would run changes (a newer install while the
//! first upgrade has not happened), or after the session stopped being
//! pending. In particular a session whose upgrade was rolled back stays
//! pending on the same change and is not asked again (§ Failure and
//! rollback). A request that cannot be delivered (the runner's control
//! connection is not there yet) is not counted as asked and is tried again on
//! the next tick. A policy the daemon cannot read restarts nothing, and its
//! error is logged once until the policy reads again.
//!
//! Sending does not stop the agent: the runner waits for its own checkpoint,
//! fences, and answers (`ah_core::task_manager_wire::UpgradePreparedPayload`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use tracing::{debug, info, warn};

use crate::upgrade_cmd::{
    AgentRecheck, UpgradePolicies, judge_agent_upgrades, pending_change_without_running,
};

/// How often the daemon looks for sessions to upgrade eagerly. The recheck
/// behind it is judged at most every 10 minutes per session and at once when
/// the installed version changes, so a tick that finds nothing stale only
/// reads the session list.
pub(crate) const EAGER_TICK: std::time::Duration = std::time::Duration::from_secs(30);

/// A running session as the daemon's own row names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunningSession {
    pub id: String,
    /// The agent the row says the session runs (`claude`, `codex`, ...).
    pub agent: Option<String>,
}

/// What the trigger needs from the daemon.
#[async_trait]
pub(crate) trait EagerHost: Send + Sync {
    /// The running sessions.
    async fn running_sessions(&self) -> Vec<RunningSession>;
    /// The root of the installed build, when known.
    fn installed_root(&self) -> Option<PathBuf>;
    /// The executable the new runner is started from: the installed build's
    /// `ah` launcher, an executable file. `None` when there is no installed
    /// build or it has no launcher; the request then names none and the old
    /// runner starts its successor from its own executable
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 4).
    fn installed_launcher(&self) -> Option<PathBuf>;
    /// Send `PrepareUpgrade` to the session's runner.
    async fn send_prepare_upgrade(
        &self,
        session_id: &str,
        target_agent: &str,
        target_runner: &str,
    ) -> anyhow::Result<()>;
}

/// What was asked and what was said on one tick, for the log and the tests.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct TickReport {
    /// `(session id, change key)` of each request delivered.
    pub sent: Vec<(String, String)>,
    /// Policy errors reported on this tick (not those already reported).
    pub unreadable: Vec<String>,
}

/// Which sessions were asked about which change, and which policy errors were
/// reported.
#[derive(Debug, Default)]
pub(crate) struct EagerTrigger {
    asked: HashMap<String, String>,
    reported: HashSet<String>,
}

impl EagerTrigger {
    /// Of `errors`, the ones not reported yet; and forget the reported ones
    /// that no longer occur, so a recurrence is reported again.
    fn newly_unreadable(&mut self, errors: Vec<String>) -> Vec<String> {
        let current: HashSet<String> = errors.iter().cloned().collect();
        self.reported.retain(|error| current.contains(error));
        errors.into_iter().filter(|error| self.reported.insert(error.clone())).collect()
    }

    fn already_asked(&self, session_id: &str, change: &str) -> bool {
        self.asked.get(session_id).is_some_and(|asked| asked == change)
    }

    fn record_asked(&mut self, session_id: &str, change: &str) {
        self.asked.insert(session_id.to_string(), change.to_string());
    }

    /// Forget the sessions that are not pending any more.
    fn retain_pending(&mut self, pending: &HashSet<String>) {
        self.asked.retain(|session_id, _| pending.contains(session_id));
    }
}

/// The eager driver: the shared recheck and the trigger's memory.
pub(crate) struct EagerUpgrades {
    recheck: Arc<Mutex<AgentRecheck>>,
    trigger: EagerTrigger,
}

impl EagerUpgrades {
    pub(crate) fn new(recheck: Arc<Mutex<AgentRecheck>>) -> Self {
        Self {
            recheck,
            trigger: EagerTrigger::default(),
        }
    }

    fn recheck(&self) -> std::sync::MutexGuard<'_, AgentRecheck> {
        self.recheck.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// One look at the running sessions: recheck the stale judgements (off the
    /// async threads: they read files), and ask the runner of each session
    /// whose policy is `eager` and whose pending change it was not asked about.
    pub(crate) async fn tick(
        &mut self,
        host: &dyn EagerHost,
        policies: &UpgradePolicies,
        now: Instant,
    ) -> TickReport {
        let sessions = host.running_sessions().await;
        let ids: Vec<String> = sessions.iter().map(|session| session.id.clone()).collect();
        let installed = host.installed_root();
        let (pending, stale) = self.recheck().split(&ids, installed.as_deref(), now);
        let mut pending = pending;
        if !stale.is_empty() {
            let judged = tokio::task::spawn_blocking(move || judge_agent_upgrades(&stale))
                .await
                .unwrap_or_default();
            for (session_id, verdict) in &judged {
                if *verdict {
                    pending.insert(session_id.clone());
                } else {
                    pending.remove(session_id);
                }
            }
            self.recheck().store(judged, installed.as_deref(), now);
        }
        self.trigger.retain_pending(&pending);

        let agents: HashMap<&str, &str> = sessions
            .iter()
            .filter_map(|session| Some((session.id.as_str(), session.agent.as_deref()?)))
            .collect();
        let (due, unreadable) = self.recheck().eager_pending(policies, &|id| {
            agents.get(id).map(|agent| (*agent).to_string())
        });
        let mut report = TickReport {
            unreadable: self.trigger.newly_unreadable(unreadable),
            ..TickReport::default()
        };
        for error in &report.unreadable {
            warn!(%error, "the [upgrades] policy cannot be read; no session is upgraded eagerly");
        }
        // The `target_runner` is the program the runner spawns, so the build's
        // launcher executable and not its runtime root (a directory).
        let target_runner = host
            .installed_launcher()
            .map(|launcher| launcher.display().to_string())
            .unwrap_or_default();
        for session_id in due.into_iter().filter(|id| agents.contains_key(id.as_str())) {
            let lookup = session_id.clone();
            let change =
                tokio::task::spawn_blocking(move || pending_change_without_running(&lookup))
                    .await
                    .ok()
                    .flatten();
            let Some(change) = change else {
                continue;
            };
            if self.trigger.already_asked(&session_id, &change.key) {
                continue;
            }
            match host
                .send_prepare_upgrade(
                    &session_id,
                    &change.executable.display().to_string(),
                    &target_runner,
                )
                .await
            {
                Ok(()) => {
                    info!(%session_id, change = %change.key, "asked the runner to prepare an agent upgrade");
                    self.trigger.record_asked(&session_id, &change.key);
                    report.sent.push((session_id, change.key));
                }
                Err(error) => {
                    debug!(%session_id, %error, "could not ask the runner to prepare an upgrade; trying again");
                }
            }
        }
        report
    }
}

/// Run the trigger until the daemon ends.
pub(crate) async fn run_eager_upgrades(
    mut driver: EagerUpgrades,
    host: Arc<dyn EagerHost>,
    load_policies: impl Fn() -> UpgradePolicies + Send + Sync + Clone + 'static,
) {
    let mut interval = tokio::time::interval(EAGER_TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        // The configuration is read at each tick: it is files, and a change
        // reaches the next tick without a daemon restart.
        let load = load_policies.clone();
        let Ok(policies) = tokio::task::spawn_blocking(load).await else {
            continue;
        };
        driver.tick(host.as_ref(), &policies, Instant::now()).await;
    }
}

/// The daemon as the trigger's host: its session rows, its installed build
/// and the task controller that holds the runners' control connections.
pub(crate) struct DaemonEagerHost {
    pub store: Arc<dyn ah_rest_server::models::SessionStore>,
    pub controller: Arc<dyn ah_rest_server::dependencies::TaskController>,
    pub pid_file: PathBuf,
    /// The daemon's bookkeeping of version transitions: told what each request
    /// asks for, so that the adoption can record it
    /// (`specs/Live-Upgrades.md` § Stop and resume, "What the daemon does with
    /// the runner's frames").
    pub transitions: ah_server::version_transitions::VersionTransitions,
}

#[async_trait]
impl EagerHost for DaemonEagerHost {
    async fn running_sessions(&self) -> Vec<RunningSession> {
        let filters = ah_rest_api_contract::FilterQuery {
            status: Some(ah_rest_api_contract::SessionStatus::Running.to_string()),
            // Every running session, not the first page.
            per_page: Some(0),
            ..ah_rest_api_contract::FilterQuery::default()
        };
        match self.store.list_sessions(&filters).await {
            Ok(sessions) => sessions
                .into_iter()
                .map(|session| RunningSession {
                    // The agent the daemon's own row names.
                    agent: Some(session.agent.agent.software.cli_arg().to_string()),
                    id: session.id,
                })
                .collect(),
            Err(error) => {
                debug!(%error, "could not list the running sessions for the eager upgrade check");
                Vec::new()
            }
        }
    }

    fn installed_root(&self) -> Option<PathBuf> {
        match ah_server::current_build::CurrentBuild::lookup_for_daemon(&self.pid_file) {
            ah_server::current_build::CurrentLookup::Current(build) => {
                Some(build.root().to_path_buf())
            }
            _ => None,
        }
    }

    fn installed_launcher(&self) -> Option<PathBuf> {
        launcher_of(&ah_server::current_build::CurrentBuild::lookup_for_daemon(
            &self.pid_file,
        ))
    }

    async fn send_prepare_upgrade(
        &self,
        session_id: &str,
        target_agent: &str,
        target_runner: &str,
    ) -> anyhow::Result<()> {
        // Noted before the request goes: the runner may answer (and abort) at
        // once, and a note that came after the answer would clear it. A
        // request that cannot be delivered leaves a note no frame refers to,
        // which the next one replaces.
        let session = session_id.to_string();
        let (agent, runner) = (target_agent.to_string(), target_runner.to_string());
        let request = tokio::task::spawn_blocking(move || {
            let from_agent = ah_agents::agent_record::AgentRecord::read(
                &ah_core::task_manager_wire::runner_agent_file(&session),
            )
            .ok()
            .map(|record| record.canonical_executable);
            let (runners, _unreadable) = crate::upgrade_cmd::runner_references();
            let from_runner = crate::upgrade_cmd::runner_of(&runners, &session)
                .map(|reference| reference.runtime_root.root.clone());
            crate::upgrade_cmd::transition_request(
                &agent,
                &runner,
                from_agent.as_deref(),
                from_runner.as_deref(),
            )
        })
        .await
        .unwrap_or_default();
        self.transitions.note_requested(session_id, request);
        self.controller.prepare_upgrade(session_id, target_agent, target_runner).await
    }
}

/// The `ah` launcher (`<runtime root>/bin/ah`) of the build `lookup` found:
/// the program the runner starts its successor from. It is the executable
/// file and not the runtime root: the root is a directory, and spawning it
/// failed every real eager upgrade after the agent had been quit.
pub(crate) fn launcher_of(lookup: &ah_server::current_build::CurrentLookup) -> Option<PathBuf> {
    match lookup {
        ah_server::current_build::CurrentLookup::Current(build) => build.launcher(),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
