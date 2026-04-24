// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Direct agent launcher commands: `ah codex`, `ah claude`, `ah copilot`, etc.
//!
//! Each command is a thin wrapper around [`AgentStartArgs`] that presets the
//! agent type and exposes a simplified flag surface.
//!
//! ## Refactoring Plan (M6)
//!
//! These commands are designed to replace the inner command in the existing
//! agent launch flow:
//!
//! Current:  `ah agent record "ah agent start --agent codex --prompt '...' ..."`
//! Target:   `ah agent record "ah codex '...' ..."`
//!
//! The refactoring involves updating these call sites:
//!
//! 1. **TUI dashboard** (`crates/ah-tui/src/viewer.rs` → `launch_task_from_instruction`):
//!    Construct `ah codex` / `ah claude` commands instead of `ah agent start --agent codex`.
//!
//! 2. **Task create flow** (`crates/ah-cli/src/task.rs`):
//!    When spawning agents, use launcher commands.
//!
//! 3. **REST server task executor** (`crates/ah-rest-server/`):
//!    When the server launches agents for REST API tasks, use launcher commands.
//!
//! Prerequisites for the refactoring:
//! - All M0-M5 tests passing in CI (done)
//! - Unified E2E test (tests/unified-e2e/) passes with the new flow
//! - `ah agent start --agent codex` continues to work (backward compatibility)

use clap::Args;

use ah_domain_types::AgentSoftware;

use crate::common_agent_flags::CommonAgentFlags;

/// Generate a direct-launcher Args struct for a specific agent.
macro_rules! define_agent_launcher {
    ($struct_name:ident, $agent:expr, $doc:literal) => {
        #[doc = $doc]
        #[derive(Args, Clone)]
        #[command(trailing_var_arg = true)]
        pub struct $struct_name {
            /// Task prompt (optional in interactive mode, required with --non-interactive)
            pub prompt: Option<String>,

            #[command(flatten)]
            pub common: CommonAgentFlags,

            /// Additional arguments passed directly to the agent CLI (after --)
            #[arg(last = true)]
            pub extra_args: Vec<String>,
        }

        impl $struct_name {
            pub async fn run(self) -> anyhow::Result<()> {
                let mut args = self.common.into_agent_start_args($agent)?;
                if let Some(p) = self.prompt {
                    args.prompt = Some(p);
                }
                if !self.extra_args.is_empty() {
                    let extra = self.extra_args.join(" ");
                    args.agent_flags = Some(match args.agent_flags {
                        Some(existing) => format!("{existing} {extra}"),
                        None => extra,
                    });
                }
                args.run().await
            }
        }
    };
}

define_agent_launcher!(CodexArgs, AgentSoftware::Codex, "Launch OpenAI Codex agent");

define_agent_launcher!(
    ClaudeArgs,
    AgentSoftware::Claude,
    "Launch Claude Code agent"
);

define_agent_launcher!(
    CopilotArgs,
    AgentSoftware::Copilot,
    "Launch GitHub Copilot agent"
);

define_agent_launcher!(
    GeminiArgs,
    AgentSoftware::Gemini,
    "Launch Google Gemini agent"
);

define_agent_launcher!(GooseArgs, AgentSoftware::Goose, "Launch Goose agent");

define_agent_launcher!(AmpArgs, AgentSoftware::Amp, "Launch Sourcegraph Amp agent");

define_agent_launcher!(
    CursorArgs,
    AgentSoftware::CursorCli,
    "Launch Cursor CLI agent"
);

define_agent_launcher!(
    OpencodeArgs,
    AgentSoftware::Opencode,
    "Launch OpenCode agent"
);

define_agent_launcher!(QwenArgs, AgentSoftware::Qwen, "Launch Qwen Code agent");
