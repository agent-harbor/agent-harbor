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
    /// `(session id, agent)` of each session skipped because its agent is not
    /// upgraded eagerly, the first time it is skipped.
    pub skipped: Vec<(String, String)>,
}

/// Which sessions were asked about which change, and which policy errors were
/// reported.
#[derive(Debug, Default)]
pub(crate) struct EagerTrigger {
    asked: HashMap<String, String>,
    reported: HashSet<String>,
    /// The sessions already said to be skipped ([`EAGER_SKIPPED_AGENTS`]).
    skipped: HashSet<String>,
}

/// Agents whose sessions an `eager` policy does not reach. The recheck that
/// tells whether a new launch would run another executable is not reliable
/// for Codex, and what to do about it is an operator decision that is still
/// pending, so the daemon asks no Codex runner to prepare an upgrade.
const EAGER_SKIPPED_AGENTS: &[&str] = &["codex"];

impl EagerTrigger {
    /// Of `errors`, the ones not reported yet; and forget the reported ones
    /// that no longer occur, so a recurrence is reported again.
    fn newly_unreadable(&mut self, errors: Vec<String>) -> Vec<String> {
        let current: HashSet<String> = errors.iter().cloned().collect();
        self.reported.retain(|error| current.contains(error));
        errors.into_iter().filter(|error| self.reported.insert(error.clone())).collect()
    }

    /// Whether this is the first time `session_id` is skipped.
    fn newly_skipped(&mut self, session_id: &str) -> bool {
        self.skipped.insert(session_id.to_string())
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
        // Said once per session, for as long as the session runs.
        self.trigger.skipped.retain(|session_id| ids.contains(session_id));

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
        let target_runner = installed.map(|root| root.display().to_string()).unwrap_or_default();
        for session_id in due.into_iter().filter(|id| agents.contains_key(id.as_str())) {
            let agent = agents.get(session_id.as_str()).copied().unwrap_or_default();
            if EAGER_SKIPPED_AGENTS.contains(&agent) {
                if self.trigger.newly_skipped(&session_id) {
                    info!(
                        %session_id,
                        %agent,
                        "an eager upgrade policy does not reach this agent: the recheck is not \
                         reliable for it, and an operator decision is pending"
                    );
                    report.skipped.push((session_id, agent.to_string()));
                }
                continue;
            }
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

    async fn send_prepare_upgrade(
        &self,
        session_id: &str,
        target_agent: &str,
        target_runner: &str,
    ) -> anyhow::Result<()> {
        self.controller.prepare_upgrade(session_id, target_agent, target_runner).await
    }
}

#[cfg(test)]
mod tests;
