// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NI-M5: real Claude Code confirms the transcript shapes the task ledger
//! reads (`milestones/2026-11-05-Needs-Input-Classifier.milestones.org`,
//! `specs/Session-Activity-States.md` § The task ledger, T1 to T4).
//!
//! The stand-in `claude` of the session-state scenarios writes the lines
//! `ClaudeTranscript` renders. This lab runs the real `claude` (the dev
//! shell's, the version the fleet runs) in its TUI, against the LLM API
//! Proxy playing `tests/scenarios/session-state-lab/ni_m5_background_work.yaml`,
//! which has it start a background sub-agent, a background command and a
//! Monitor that each outlive the turn. Then:
//!
//! * **shapes**: every field the stand-in writes in each launch's
//!   `toolUseResult` is in the real one, with the same JSON type, and each
//!   task's end arrives as a `<task-notification>` with its `<task-id>` and a
//!   `<status>`;
//! * **ledger**: the real lines, main and sub-agent transcripts merged in
//!   time order and replayed through `ClaudeTaskLedger` with their own
//!   timestamps, hold one sub-agent, one background command and one watcher
//!   at the turn's end, and none once their notifications have arrived.
//!
//! Mocks, and why: only the model is scripted (the proxy); Claude Code, its
//! tools, its sub-agent, the shell command and the Monitor all run for real,
//! as `docs/contributors/Designing-Automated-Tests.md` § Mocking Third-Party
//! External Services allows.
//!
//! @tag needs-input
//! @tag real-agent
//! @spec specs/Session-Activity-States.md

use std::path::PathBuf;
use std::time::Duration;

use acp_client_runs_scenario::agent_compaction_harness::CompactionRun;
use acp_client_runs_scenario::agent_types::AgentType as HarnessAgent;
use ah_agent_activity::{
    Observed, line_time_ms, notified_task_ids, read_only_session_lines, replay_lines,
};
use ah_scenario_format::session_state::{ClaudeTranscript, TranscriptEntry};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

/// How long the background work takes to notify: the command sleeps 90 s, the
/// Monitor ticks twice 45 s apart and the sub-agent waits 60 s, plus Claude
/// Code's own turns. The work runs that long so that each task still runs
/// when the main turn ends (three model round trips, the tool search
/// included), on a loaded host too.
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(300);

fn scenario() -> PathBuf {
    acp_client_runs_scenario::workspace_binaries::workspace_root()
        .join("tests/scenarios/session-state-lab/ni_m5_background_work.yaml")
}

/// The `toolUseResult` of the real line that answers the main agent's
/// `name` tool call. A sub-agent's lines (`isSidechain`) are not read: the
/// scenario's sub-agent runs a foreground `Bash` of its own, at about the
/// time the main agent starts its background one.
fn real_result<'a>(lines: &'a [Value], name: &str) -> Option<&'a Value> {
    let main = |line: &&'a Value| line["isSidechain"] != true;
    let id = lines.iter().filter(main).find_map(|line| {
        line["message"]["content"].as_array()?.iter().find_map(|block| {
            (block["type"] == "tool_use" && block["name"] == name).then(|| block["id"].clone())
        })
    })?;
    lines.iter().filter(main).find_map(|line| {
        let answers = line["message"]["content"]
            .as_array()?
            .iter()
            .any(|block| block["type"] == "tool_result" && block["tool_use_id"] == id);
        (answers && line["toolUseResult"].is_object()).then_some(&line["toolUseResult"])
    })
}

/// The `toolUseResult` the stand-in writes for `entry`.
fn stand_in_result(entry: &TranscriptEntry) -> Value {
    ClaudeTranscript::default()
        .lines(entry, None, 0)
        .into_iter()
        .find_map(|line| line.get("toolUseResult").cloned())
        .expect("the stand-in answers its launch with a toolUseResult")
}

/// Every field of `stand_in` is in `real`, with the same JSON type.
fn same_shape(kind: &str, stand_in: &Value, real: &Value) -> Result<()> {
    let type_of = |value: &Value| match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    let fields = stand_in.as_object().context("the stand-in's result is an object")?;
    for (field, value) in fields {
        let Some(actual) = real.get(field) else {
            bail!("{kind}: real Claude Code's toolUseResult has no `{field}`: {real}");
        };
        ensure!(
            type_of(actual) == type_of(value),
            "{kind}: `{field}` is a {} in real Claude Code, a {} in the stand-in: {real}",
            type_of(actual),
            type_of(value)
        );
    }
    Ok(())
}

/// How many items the record holds in each class the ledger reports, after
/// replaying `lines` (each at its own time, read as the recorder reads them:
/// `ah_agent_activity::read_transcript_lines`) and the clock at `until_ms`.
fn replayed_counts(lines: &[Value], until_ms: u64) -> [(String, usize); 3] {
    let record = replay_lines(lines, until_ms);
    let count = |class: &Observed| match class {
        Observed::Known(items) => items.len(),
        Observed::Unobservable => usize::MAX,
    };
    [
        ("sub_agents".into(), count(&record.sub_agents)),
        ("background".into(), count(&record.background)),
        ("watchers".into(), count(&record.watchers)),
    ]
}

/// NI-M5: real Claude Code against the scenario mock launches a background
/// sub-agent, a background command and a Monitor; its transcript lines have
/// the shapes the stand-in emits, and the task ledger reading them counts
/// each task while it runs and none once it has notified.
#[tokio::test(flavor = "multi_thread")]
async fn test_ni_m5_real_claude_background_agent_lab() -> Result<()> {
    let run = CompactionRun::start("ni-m5", HarnessAgent::ClaudeCode, &scenario()).await?;
    let result = async {
        // Monitor is a deferred tool, reached through ToolSearch, which
        // Claude Code offers an endpoint other than Anthropic's only when
        // asked to.
        let tui = run.launch_claude(&[("ENABLE_TOOL_SEARCH", "true")]).await?;
        let projects = run.home.join(".claude/projects");
        let flow = async {
            tui.submit("NI-M5-START").await?;
            tui.wait_for_text("NI-M5-LAUNCHED", Duration::from_secs(120)).await?;
            let deadline = tokio::time::Instant::now() + NOTIFY_TIMEOUT;
            loop {
                let lines = read_only_session_lines(&projects).unwrap_or_default();
                if notified_task_ids(&lines).len() >= 3 {
                    return Ok::<_, anyhow::Error>(lines);
                }
                if tokio::time::Instant::now() >= deadline {
                    bail!(
                        "three tasks did not notify within {NOTIFY_TIMEOUT:?}; notified \
                         {:?}; screen:\n{}",
                        notified_task_ids(&lines),
                        tui.transcript()
                    );
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        .await;
        let _ = tui.stop().await;
        let lines = flow?;

        // Shapes (T1, T2): the stand-in's fields are in the real results.
        let launches = [
            (
                "Agent",
                TranscriptEntry::AsyncAgentLaunched {
                    agent_id: "a1".into(),
                    description: "NI-M5 reviewer".into(),
                },
            ),
            (
                "Bash",
                TranscriptEntry::BackgroundCommand {
                    task_id: "b1".into(),
                    command: "sleep 30".into(),
                    auto: false,
                },
            ),
            (
                "Monitor",
                TranscriptEntry::Monitor {
                    task_id: "m1".into(),
                    timeout_ms: 60_000,
                    persistent: false,
                },
            ),
        ];
        for (name, entry) in &launches {
            let real = real_result(&lines, name)
                .with_context(|| format!("real Claude Code wrote no result of its {name} call"))?;
            same_shape(name, &stand_in_result(entry), real)?;
        }
        let agent = real_result(&lines, "Agent").expect("checked above");
        ensure!(
            agent["status"] == "async_launched",
            "the Agent call launched in the background: {agent}"
        );

        // The sub-agent's wait ran: Claude Code refuses some shell commands
        // (a long foreground `sleep`) with a `tool_use_error`, and a refused
        // wait ends the sub-agent before the main turn does, which the
        // counts below would only report as a missing sub-agent.
        if let Some(refused) = lines
            .iter()
            .find(|line| line["isSidechain"] == true && line.to_string().contains("tool_use_error"))
        {
            bail!("Claude Code refused the sub-agent's tool call: {refused}");
        }

        // The ledger (T1 to T4) on the real lines.
        let turn_end = lines
            .iter()
            .position(|line| {
                line["type"] == "assistant" && line.to_string().contains("NI-M5-LAUNCHED")
            })
            .context("the turn's last answer is in the transcript")?;
        let turn_end_ms = line_time_ms(&lines[turn_end]);
        ensure!(turn_end_ms > 0, "the answer has a timestamp");
        let at_turn_end = replayed_counts(&lines[..=turn_end], turn_end_ms);
        let last_ms = lines.iter().map(line_time_ms).max().unwrap_or(turn_end_ms);
        let at_end = replayed_counts(&lines, last_ms);
        let expected_at_turn_end = [
            ("sub_agents".to_string(), 1),
            ("background".into(), 1),
            ("watchers".into(), 1),
        ];
        ensure!(
            at_turn_end == expected_at_turn_end,
            "the ledger counts each task at the turn's end: {at_turn_end:?}"
        );
        ensure!(
            at_end.iter().all(|(_, count)| *count == 0),
            "the ledger counts none once every task has notified: {at_end:?}"
        );
        Ok(())
    }
    .await;
    match result {
        Ok(()) => run.finish().await,
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!("run kept at {}", kept.display())))
        }
    }
}
