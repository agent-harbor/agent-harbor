// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Triggering a compaction through the session's terminal.
//!
//! Each surveyed agent compacts on a slash command typed into its TUI:
//! Claude Code `/compact <instructions>`, Codex `/compact`, Gemini CLI
//! `/compress`. [`compaction_command`] spells the command for an agent,
//! [`keystroke_plan`] turns it into what each TUI accepts as a submitted
//! command, and [`trigger_compaction`] drives the plan into any
//! [`RunningAgent`] that takes raw terminal input (a PTY session, or one run
//! under the recorder).
//!
//! Codex also compacts on the app-server's `thread/compact/start`
//! ([`crate::agent_fork::CodexAppServerHost::compact_thread`]) where the
//! app-server is what runs the session.
//!
//! The keystroke plans are the ones the native-TUI scenario harness found the
//! composers need (`tests/e2e-tests/acp-client-runs-scenario/src/native_tui_harness.rs`):
//!
//! - Claude Code and Codex tell Ctrl+J (LF, a composer newline) from Enter
//!   (CR, submit), and a CR in the same write as the text can leave it parked
//!   in the composer, so the text goes first and Enter after a pause.
//! - Gemini CLI's Ink composer treats a burst of characters as a paste and
//!   protects a paste from an immediate Enter, so the command is typed one
//!   character at a time and Enter follows a longer pause.

use std::time::Duration;

use ah_core::AgentType;
use ah_running_agent::{AgentInput, RunningAgent};

/// Why a compaction cannot be triggered as asked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CompactionTriggerError {
    /// No compaction command is known for the agent.
    #[error("no compaction command is known for {0}")]
    UnsupportedAgent(String),
    /// The agent takes no per-compaction instructions.
    #[error(
        "{agent} takes no per-compaction instructions ({how}); \
         drop them or configure them at launch where the agent supports that"
    )]
    InstructionsNotAccepted {
        /// The agent.
        agent: String,
        /// Where its instructions go instead, if anywhere.
        how: &'static str,
    },
    /// The instructions contain a terminal control character other than a
    /// newline, which the composer would act on rather than insert.
    #[error("compaction instructions contain a control character ({0:?})")]
    ControlCharacter(char),
    /// Sending to the session failed.
    #[error("driving the compaction command into the session failed: {0}")]
    Send(String),
}

/// The slash command that compacts `agent`'s session, carrying `instructions`
/// where the agent takes them per call.
///
/// Only Claude Code takes instructions per call. Codex takes them at launch
/// (`compact_prompt`, see [`super::launch::codex_config_overrides`]) and
/// Gemini CLI not at all; asking either to carry instructions here is an
/// error rather than a silent drop. Newlines (`\n`, `\r\n`, `\r`) are kept
/// as composer newlines; any other control character is refused.
pub fn compaction_command(
    agent: &AgentType,
    instructions: Option<&str>,
) -> Result<String, CompactionTriggerError> {
    let key = super::capability::agent_key(agent);
    let instructions = instructions.map(str::trim).filter(|text| !text.is_empty());
    match agent {
        AgentType::ClaudeCode => match instructions {
            None => Ok("/compact".to_string()),
            Some(text) => {
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                if let Some(control) = text.chars().find(|c| c.is_control() && *c != '\n') {
                    return Err(CompactionTriggerError::ControlCharacter(control));
                }
                Ok(format!("/compact {text}"))
            }
        },
        AgentType::Codex => match instructions {
            None => Ok("/compact".to_string()),
            Some(_) => Err(CompactionTriggerError::InstructionsNotAccepted {
                agent: key,
                how: "Codex reads them from compact_prompt, set at launch",
            }),
        },
        AgentType::Gemini => match instructions {
            None => Ok("/compress".to_string()),
            Some(_) => Err(CompactionTriggerError::InstructionsNotAccepted {
                agent: key,
                how: "/compress takes no argument",
            }),
        },
        _ => Err(CompactionTriggerError::UnsupportedAgent(key)),
    }
}

/// One write to the terminal and the pause after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeystrokeStep {
    /// The bytes written.
    pub bytes: Vec<u8>,
    /// How long to wait before the next step.
    pub pause_after: Duration,
}

/// How long Claude Code and Codex need between the text and Enter.
const SUBMIT_PAUSE: Duration = Duration::from_millis(500);
/// Gemini CLI's per-character typing interval.
const INK_TYPING_INTERVAL: Duration = Duration::from_millis(40);
/// Gemini CLI's pause before Enter, past its paste-protection window.
const INK_SUBMIT_PAUSE: Duration = Duration::from_millis(800);

/// The keystrokes that submit `command` to `agent`'s composer. A newline in
/// the command is sent as Ctrl+J (LF), the composers' newline; Enter (CR)
/// submits.
pub fn keystroke_plan(agent: &AgentType, command: &str) -> Vec<KeystrokeStep> {
    let text = command.replace("\r\n", "\n");
    let enter = KeystrokeStep {
        bytes: b"\r".to_vec(),
        pause_after: Duration::ZERO,
    };
    match agent {
        AgentType::Gemini | AgentType::Qwen => {
            let mut steps: Vec<KeystrokeStep> = text
                .chars()
                .map(|c| KeystrokeStep {
                    bytes: c.to_string().into_bytes(),
                    pause_after: INK_TYPING_INTERVAL,
                })
                .collect();
            if let Some(last) = steps.last_mut() {
                last.pause_after = INK_SUBMIT_PAUSE;
            }
            steps.push(enter);
            steps
        }
        _ => vec![
            KeystrokeStep {
                bytes: text.into_bytes(),
                pause_after: SUBMIT_PAUSE,
            },
            enter,
        ],
    }
}

/// Trigger a compaction of the session `running` hosts: type `agent`'s
/// compaction command, with `instructions` where it takes them, into its
/// terminal.
///
/// This returns once the command is submitted. That the compaction started
/// and ended is reported by the agent ([`super::observer`]), not assumed.
pub async fn trigger_compaction(
    running: &dyn RunningAgent,
    agent: &AgentType,
    instructions: Option<&str>,
) -> Result<(), CompactionTriggerError> {
    let command = compaction_command(agent, instructions)?;
    for step in keystroke_plan(agent, &command) {
        running
            .send_input(AgentInput::Keystrokes(step.bytes))
            .await
            .map_err(|error| CompactionTriggerError::Send(error.to_string()))?;
        if !step.pause_after.is_zero() {
            tokio::time::sleep(step.pause_after).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn commands_per_agent() {
        assert_eq!(
            compaction_command(&AgentType::ClaudeCode, Some("  keep refs\r\nand SHAs ")).unwrap(),
            "/compact keep refs\nand SHAs"
        );
        assert_eq!(
            compaction_command(&AgentType::ClaudeCode, None).unwrap(),
            "/compact"
        );
        assert_eq!(
            compaction_command(&AgentType::Codex, None).unwrap(),
            "/compact"
        );
        assert_eq!(
            compaction_command(&AgentType::Gemini, Some("")).unwrap(),
            "/compress"
        );
        assert!(matches!(
            compaction_command(&AgentType::Codex, Some("x")),
            Err(CompactionTriggerError::InstructionsNotAccepted { .. })
        ));
        assert!(matches!(
            compaction_command(&AgentType::Gemini, Some("x")),
            Err(CompactionTriggerError::InstructionsNotAccepted { .. })
        ));
        assert!(matches!(
            compaction_command(&AgentType::ClaudeCode, Some("a\x1bb")),
            Err(CompactionTriggerError::ControlCharacter('\x1b'))
        ));
        assert!(matches!(
            compaction_command(&AgentType::Goose, None),
            Err(CompactionTriggerError::UnsupportedAgent(_))
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn plans_submit_with_a_separate_enter() {
        let claude = keystroke_plan(&AgentType::ClaudeCode, "/compact a\nb");
        assert_eq!(claude.len(), 2);
        assert_eq!(claude[0].bytes, b"/compact a\nb");
        assert_eq!(claude[1].bytes, b"\r");

        let gemini = keystroke_plan(&AgentType::Gemini, "/compress");
        assert_eq!(gemini.len(), "/compress".len() + 1);
        assert!(gemini[..9].iter().all(|step| step.bytes.len() == 1));
        assert_eq!(gemini[8].pause_after, INK_SUBMIT_PAUSE);
        assert_eq!(gemini[9].bytes, b"\r");
    }

    /// `trigger_compaction` types the agent's compaction command into the
    /// session it drives and submits it with a separate Enter (Claude Code:
    /// `/compact <instructions>` in one write, then CR). A command that cannot
    /// be built (Codex takes no per-call instructions) is refused before
    /// anything is typed, and a session that takes no raw terminal input is a
    /// `Send` error, never a reported success. Tokio's clock is paused, so the
    /// pause before Enter passes at once.
    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn trigger_types_the_command_then_enter_into_the_session() {
        use ah_running_agent::AgentCapabilities;
        use ah_running_agent::mock::MockRunningAgent;

        let typed = |inputs: Vec<AgentInput>| -> Vec<Vec<u8>> {
            inputs
                .into_iter()
                .map(|input| match input {
                    AgentInput::Keystrokes(bytes) => bytes,
                    other => panic!("a compaction is typed as keystrokes: {other:?}"),
                })
                .collect()
        };

        let session = MockRunningAgent::new("compaction-trigger", Vec::new());
        trigger_compaction(&session, &AgentType::ClaudeCode, Some("keep refs"))
            .await
            .expect("Claude Code takes per-call instructions");
        assert_eq!(
            typed(session.recorded_inputs().await),
            vec![b"/compact keep refs".to_vec(), b"\r".to_vec()]
        );

        let refused = MockRunningAgent::new("compaction-trigger-refused", Vec::new());
        assert!(matches!(
            trigger_compaction(&refused, &AgentType::Codex, Some("keep refs")).await,
            Err(CompactionTriggerError::InstructionsNotAccepted { .. })
        ));
        assert!(
            refused.recorded_inputs().await.is_empty(),
            "a refused compaction types nothing"
        );

        let no_keystrokes = MockRunningAgent::with_capabilities(
            "compaction-trigger-no-keystrokes",
            Vec::new(),
            AgentCapabilities::ACP,
        );
        assert!(matches!(
            trigger_compaction(&no_keystrokes, &AgentType::ClaudeCode, None).await,
            Err(CompactionTriggerError::Send(_))
        ));
    }
}
