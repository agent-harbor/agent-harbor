// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version probe's scenario driver on a host with a terminal multiplexer
//! and the scenario mock (Live-Upgrades.md § Versions no declaration covers,
//! OD-20): it sets an agent up in a scratch home, starts the mock for it, and
//! runs the checks against the real executable.
//!
//! This part holds the checks the screen alone decides ([`run_screen_checks`]),
//! the sub-agent check, which reads what the agent wrote back through its
//! task ledger ([`LabScreenDriver::sub_agent_check`]), and [`join_checks`],
//! which joins them with the relay check into the [`ScenarioObservation`] the
//! probe evaluates. A check the lab cannot exercise
//! for an agent is unavailable for that check (Live-Upgrades.md § Versions no
//! declaration covers, "Unavailable per check"), never `false` and never skipped.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::claude_replay::{
    line_ended_task_ids, line_time_ms, notified_task_ids, read_only_session_lines, replay_lines,
};
use crate::declaration::LiveUpgradeDeclaration;
use crate::probe::{ProbeCheck, ProbeUnavailable};
use crate::probe_agents::{LAB_SUB_AGENT_PROMPT, end_leftovers, prepare_agent_lab};
use crate::probe_exec::{ScenarioDriver, ScenarioObservation, ScratchHome};
use crate::probe_mock::{RequestLog, ScenarioMock, free_port};
use crate::probe_screen::{ScreenObservation, SubAgentTurn, run_screen_checks, run_sub_agent_turn};
use crate::record::Observed;

/// Runs executables through the scenario against the mock binary at
/// `mock_binary` (`llm-api-proxy`).
#[derive(Clone, Debug)]
pub struct LabScreenDriver {
    mock_binary: PathBuf,
}

impl LabScreenDriver {
    pub fn new(mock_binary: impl Into<PathBuf>) -> Self {
        Self {
            mock_binary: mock_binary.into(),
        }
    }

    /// The screen-only checks for `executable`, which reports `version`. An
    /// `Err` is a host that could not run them, never a verdict on the agent.
    pub fn screen_checks(
        &self,
        executable: &Path,
        declaration: &LiveUpgradeDeclaration,
        version: &str,
    ) -> Result<ScreenObservation, ProbeUnavailable> {
        let unavailable = |reason: String| ProbeUnavailable {
            check: ProbeCheck::ScenarioRun,
            reason,
        };
        let root = ScratchHome::create()
            .map_err(|error| unavailable(format!("no scratch space: {error}")))?;
        let port = free_port().map_err(|error| unavailable(format!("no port: {error}")))?;
        let lab = prepare_agent_lab(declaration, executable, root.path(), port)?;
        // Ends what the agent left running (and waits for it) however this
        // function returns, a panic included, before the scratch home goes.
        let _leftovers = Leftovers(lab.leftover_marker.clone());
        let _mock = ScenarioMock::start(
            &self.mock_binary,
            port,
            &lab.scenario_file,
            lab.mock_agent_type,
            version,
            &root.path().join("mock.log"),
            lab.session.request_log.as_ref().map(RequestLog::path),
        )
        .map_err(|error| unavailable(format!("could not start the scenario mock: {error}")))?;
        run_screen_checks(&lab.session)
            .map_err(|error| unavailable(format!("the terminal failed: {error}")))
    }

    /// The sub-agent check for `executable` (Live-Upgrades.md § Versions no
    /// declaration covers, "a sub-agent is reported"), in a scratch home and
    /// against a mock of its own: the agent starts a background sub-agent,
    /// and its transcripts, read back through the task ledger
    /// (Session-Activity-States.md T1, T4), must hold that sub-agent after
    /// its launch and none once it has notified.
    ///
    /// `Ok` is a verdict, given only on a turn that ran through: the agent
    /// answered the launch at its idle prompt and a task notified, so the
    /// transcripts hold what the ledger is judged on. `Err` is the reason
    /// there is no verdict, which makes the check unavailable (the version
    /// is untested and the answer is not cached): an agent the lab drives no
    /// sub-agent for, a host that could not run it, or a turn that did not
    /// get that far (an agent that never drew its prompt, a dialog the lab
    /// did not expect, a mock that answered otherwise), which says nothing
    /// certain about the ledger.
    pub fn sub_agent_check(
        &self,
        executable: &Path,
        declaration: &LiveUpgradeDeclaration,
        version: &str,
    ) -> Result<bool, String> {
        let root = ScratchHome::create().map_err(|error| format!("no scratch space: {error}"))?;
        let port = free_port().map_err(|error| format!("no port: {error}"))?;
        let lab = prepare_agent_lab(declaration, executable, root.path(), port)
            .map_err(|unavailable| unavailable.reason)?;
        let Some(sub_agent) = &lab.sub_agent else {
            return Err(NO_SUB_AGENT_SCENARIO.to_string());
        };
        let _leftovers = Leftovers(lab.leftover_marker.clone());
        let _mock = ScenarioMock::start(
            &self.mock_binary,
            port,
            &sub_agent.scenario_file,
            lab.mock_agent_type,
            version,
            &root.path().join("sub-agent-mock.log"),
            None,
        )
        .map_err(|error| format!("could not start the scenario mock: {error}"))?;
        // The turn is over once some task has notified with a status; a
        // session that cannot be read yet (none written, or not one) is not
        // over.
        let notified = || {
            Ok(read_only_session_lines(&sub_agent.transcripts)
                .map(|lines| !notified_task_ids(&lines).is_empty())
                .unwrap_or(false))
        };
        let turn = run_sub_agent_turn(
            &sub_agent.session,
            LAB_SUB_AGENT_PROMPT,
            &sub_agent.session.reply,
            notified,
        )
        .map_err(|error| format!("the terminal failed: {error}"))?;
        match turn {
            SubAgentTurn::Ran => {}
            SubAgentTurn::NeverIdle => {
                return Err("the agent never drew its idle prompt".to_string());
            }
            SubAgentTurn::NoReply => {
                return Err("the turn that launches the sub-agent did not end in time".to_string());
            }
            SubAgentTurn::NoNotification => {
                return Err("no task notified in time after the turn".to_string());
            }
        }
        let lines = read_only_session_lines(&sub_agent.transcripts)
            .map_err(|error| format!("could not read the session: {error}"))?;
        Ok(ledger_reports_one_sub_agent(&lines))
    }
}

/// Why an agent has no sub-agent reading in the lab.
const NO_SUB_AGENT_SCENARIO: &str = "the lab drives no sub-agent for this agent";

/// Whether the task ledger, replaying `lines`, counted the background
/// sub-agent the scenario launched and ended it by its notification: some
/// prefix holds exactly one sub-agent; the line that first ends that
/// sub-agent's id by a status notification (T4) is the one that takes it out
/// (the ledger holds it just before that line and not just after); and the
/// whole session holds no sub-agent. Each prefix is replayed up to its own
/// last line's time, so no deadline ends a task early.
fn ledger_reports_one_sub_agent(lines: &[Value]) -> bool {
    let sub_agents = |count: usize| {
        let prefix = &lines[..count];
        let until = prefix.iter().map(line_time_ms).max().unwrap_or(0);
        match replay_lines(prefix, until).sub_agents {
            Observed::Known(items) => Some(items),
            Observed::Unobservable => None,
        }
    };
    let ids = |count: usize| {
        sub_agents(count).map(|items| items.into_iter().map(|item| item.id).collect::<Vec<_>>())
    };
    // The one sub-agent the ledger counted, by the id it keeps.
    let Some(id) = (1..=lines.len()).find_map(|count| match ids(count)?.as_slice() {
        [Some(id)] => Some(id.clone()),
        _ => None,
    }) else {
        return false;
    };
    let Some(end) = lines.iter().position(|line| line_ended_task_ids(line).contains(&id)) else {
        return false;
    };
    ids(end) == Some(vec![Some(id)])
        && ids(end + 1) == Some(Vec::new())
        && ids(lines.len()) == Some(Vec::new())
}

/// Ends the processes an agent left behind when dropped. It is declared after
/// the scratch home, so on every exit (a panic included) the leftovers, which hold
/// files in the home, are ended and waited for before the home is removed.
struct Leftovers(Option<String>);

impl Drop for Leftovers {
    fn drop(&mut self) {
        if let Some(marker) = &self.0 {
            end_leftovers(marker);
        }
    }
}

/// Why the lab's driver has no relay reading (decided in LU-M5, see the
/// milestone): the shim relays only shell commands an agent spawns itself, and
/// a reading needs the recorder's command-tree supervisor or a takeover server
/// in the driver, plus a scripted tool call each agent accepts without a dialog.
/// codex runs its tools in an app-server daemon that does not use the relay, and
/// Claude Code's classifier blocks the scripted call.
const NO_RELAY_READING: &str = "the lab has no supervisor or takeover server to read a tool's relay from, and the agents' scripted tool calls are not exercisable here";

impl ScenarioDriver for LabScreenDriver {
    fn run(
        &self,
        executable: &Path,
        declaration: &LiveUpgradeDeclaration,
        version: &str,
    ) -> Result<ScenarioObservation, ProbeUnavailable> {
        let screen = self.screen_checks(executable, declaration, version)?;
        // Made only where the declaration names a sub-agent report: the
        // probe ignores the reading otherwise.
        let sub_agent = if declaration.sub_agent_report.is_some() {
            self.sub_agent_check(executable, declaration, version)
        } else {
            Err(NO_SUB_AGENT_SCENARIO.to_string())
        };
        Ok(join_checks(
            declaration,
            &screen,
            Err(NO_RELAY_READING.to_string()),
            sub_agent,
        ))
    }
}

/// Joins what the screen checks showed, the relay check's reading and the
/// sub-agent check's reading (each `Err` with the reason when the lab could
/// not make it) into the probe's observation.
///
/// - A turn-end reading counts only when the turn reached the idle prompt: a
///   hook that fired on a turn the screen never saw end is not a reading, so
///   it is `false`. No reading at all (agy's hooks run none against the mock)
///   is unavailable.
/// - A declared check that nothing here exercises (`background_command`,
///   `watcher_class`, and `sub_agent_report` without a sub-agent reading) is
///   unavailable, because the probe would otherwise fail a signal nobody
///   observed or pass one it did not check.
/// - A history check the lab could not make (no request log) is unavailable;
///   a resume that did not show the earlier reply is a failure.
///
/// Only checks the declaration requires are marked: the probe ignores the rest.
pub fn join_checks(
    declaration: &LiveUpgradeDeclaration,
    screen: &ScreenObservation,
    relay: Result<bool, String>,
    sub_agent: Result<bool, String>,
) -> ScenarioObservation {
    let mut unavailable = Vec::new();
    let mut mark = |check: ProbeCheck, required: bool, reason: &str| {
        if required {
            unavailable.push(ProbeUnavailable {
                check,
                reason: reason.to_string(),
            });
        }
    };

    let turn_end_fired = match screen.turn_end_fired {
        Some(fired) => fired && screen.turn_ends_at_idle,
        None => {
            mark(
                ProbeCheck::TurnEndReport,
                declaration.turn_end_report.is_some(),
                "the agent's turn-end hook runs none against the scenario mock",
            );
            false
        }
    };
    let tool_is_relay_child = match relay {
        Ok(is_child) => is_child,
        Err(reason) => {
            mark(
                ProbeCheck::ToolRelayChild,
                declaration.observability.tool_executions,
                &reason,
            );
            false
        }
    };
    let sub_agent_reported = match sub_agent {
        Ok(reported) => Some(reported),
        Err(reason) => {
            mark(
                ProbeCheck::SubAgentReport,
                declaration.sub_agent_report.is_some(),
                &reason,
            );
            None
        }
    };
    mark(
        ProbeCheck::BackgroundCommand,
        declaration.observability.background,
        "the scenario starts no background command",
    );
    mark(
        ProbeCheck::WatcherClass,
        declaration.observability.watchers,
        "the scenario starts no watcher",
    );
    let resume_restores_history = match screen.resume_history_sent {
        Some(sent) => screen.resume_shows_reply && sent,
        None => {
            // Not made because the resume showed no earlier reply: a failure.
            // Not made because the session has no request log: the lab's gap.
            if screen.resume_shows_reply {
                mark(
                    ProbeCheck::ResumeRestoresHistory,
                    true,
                    "the session has no request log to read the history from",
                );
            }
            false
        }
    };

    ScenarioObservation {
        turn_end_fired,
        tool_is_relay_child,
        sub_agent_reported,
        background_seen: false,
        watcher_seen: false,
        quit_exits: screen.quit_exits,
        resume_restores_history,
        unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn launch() -> Vec<Value> {
        vec![
            json!({"type": "assistant", "uuid": "u1", "timestamp": "2026-11-13T10:00:00.000Z",
                "message": {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "t1", "name": "Agent", "input": {"run_in_background": true}}]}}),
            json!({"type": "user", "uuid": "u2", "timestamp": "2026-11-13T10:00:01.000Z",
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": "launched"}]},
                "toolUseResult": {"isAsync": true, "status": "async_launched", "agentId": "a1", "description": "d"}}),
        ]
    }

    fn notification() -> Value {
        json!({"type": "queue-operation", "operation": "enqueue", "timestamp": "2026-11-13T10:00:05.000Z",
            "content": "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n</task-notification>"})
    }

    /// The reading the check passes on: the sub-agent counted after its
    /// launch and gone after its notification.
    #[test]
    fn a_sub_agent_counted_and_then_ended_is_reported() {
        let mut lines = launch();
        lines.push(notification());
        assert!(ledger_reports_one_sub_agent(&lines));
    }

    /// A sub-agent that never notified is still running at the end, a launch
    /// the ledger did not read as one (no `async_launched`) never counted,
    /// and a sub-agent that went away without its own notification (another
    /// task's notification came instead) was not ended by it: none is a
    /// report.
    #[test]
    fn a_sub_agent_never_ended_or_never_counted_is_not_reported() {
        assert!(!ledger_reports_one_sub_agent(&launch()));
        let mut foreground = launch();
        foreground[1]["toolUseResult"] = json!({"status": "completed", "agentId": "a1"});
        foreground.push(notification());
        assert!(!ledger_reports_one_sub_agent(&foreground));
        assert!(!ledger_reports_one_sub_agent(&[]));

        let mut stopped = launch();
        stopped.push(json!({"type": "assistant", "uuid": "u3", "timestamp": "2026-11-13T10:00:02.000Z",
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "t2", "name": "TaskStop", "input": {"task_id": "a1"}}]}}));
        stopped.push(
            json!({"type": "user", "uuid": "u4", "timestamp": "2026-11-13T10:00:03.000Z",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t2", "content": "stopped"}]}}),
        );
        stopped.push(json!({"type": "queue-operation", "operation": "enqueue", "timestamp": "2026-11-13T10:00:05.000Z",
            "content": "<task-notification>\n<task-id>b9</task-id>\n<status>completed</status>\n</task-notification>"}));
        assert!(!ledger_reports_one_sub_agent(&stopped));
    }
}
