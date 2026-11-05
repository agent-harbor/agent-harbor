// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code's sub-agents, as its hooks report them (Live-Upgrades.md §
//! Safe checkpoint: a running sub-agent blocks a checkpoint).
//!
//! Measured on Claude Code 2.1.312 with the lab probe `probe-subagent.sh`
//! (run `run-sub-2.1.312-39615`): a `PreToolUse` hook for the `Agent` tool runs
//! when the call starts and carries the call's `tool_use_id`. The sub-agent's
//! `SubagentStop` hook runs when it finishes and carries only its `agent_id`.
//! The parent transcript links the two: the tool result of the call holds the
//! `agentId` in its `toolUseResult`, next to the `tool_use_id`.

/// The tool whose calls start a sub-agent.
pub const AGENT_TOOL: &str = "Agent";

/// The `tool_use_id` of the `Agent` call that launched `agent_id`, read from the
/// parent transcript (JSON Lines) at `transcript`. `None` when no line links the
/// agent to a call: the result is written when the call returns, so a stop that
/// arrives before it is read can be retried. Lines that are not JSON are skipped.
pub fn tool_use_id_for_agent(transcript: &str, agent_id: &str) -> Option<String> {
    transcript.lines().find_map(|line| {
        let record: serde_json::Value = serde_json::from_str(line).ok()?;
        if record.pointer("/toolUseResult/agentId")?.as_str()? != agent_id {
            return None;
        }
        record
            .pointer("/message/content")?
            .as_array()?
            .iter()
            .find_map(|item| item.get("tool_use_id")?.as_str().map(str::to_string))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tool result of the launch, as Claude Code 2.1.312 wrote it.
    const LAUNCH: &str = r#"{"parentUuid":"09","isSidechain":false,"type":"user","message":{"role":"user","content":[{"tool_use_id":"call_a97e","type":"tool_result","content":[{"type":"text","text":"Async agent launched"}]}]},"toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"a8c01be418f196755","description":"probe sub-agent"}}"#;

    #[test]
    fn the_stop_finds_the_call_that_launched_its_agent() {
        let transcript = format!("not json\n{LAUNCH}\n");
        assert_eq!(
            tool_use_id_for_agent(&transcript, "a8c01be418f196755").as_deref(),
            Some("call_a97e")
        );
    }

    #[test]
    fn an_agent_with_no_launch_in_the_transcript_has_no_call() {
        let transcript = format!("{LAUNCH}\n");
        assert_eq!(tool_use_id_for_agent(&transcript, "0000"), None);
    }

    #[test]
    fn a_transcript_not_yet_written_has_no_call() {
        assert_eq!(tool_use_id_for_agent("", "a8c01be418f196755"), None);
    }

    #[test]
    fn an_agent_id_is_matched_whole_not_by_prefix() {
        let transcript = format!("{LAUNCH}\n");
        assert_eq!(tool_use_id_for_agent(&transcript, "a8c01be4"), None);
    }
}
