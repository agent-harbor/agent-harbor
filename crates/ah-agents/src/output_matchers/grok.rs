// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Grok Build CLI Output Matcher (stub for M8; full implementation in M9)
//!
//! Grok's interactive TUI uses alternate-screen rendering with ANSI styling.
//! Until M9 captures real terminal patterns from M1 PoC output, this stub
//! registers a non-null matcher type so message detection wiring is complete
//! without falsely matching PTY lines.

use ah_core::observed_events::AgentType;
use ah_recorder::{LineIndex, TerminalState};

use super::{AgentOutputMatcher, find_indicator_line_default};

/// Minimal Grok output matcher stub pending M9 TUI pattern research.
///
/// All pattern methods return negative results so the detector does not emit
/// false-positive agent messages from unrecognized Grok TUI output.
#[derive(Debug, Clone, Default)]
pub struct GrokOutputMatcher;

impl GrokOutputMatcher {
    /// Create a new Grok output matcher stub.
    pub fn new() -> Self {
        Self
    }
}

impl AgentOutputMatcher for GrokOutputMatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Grok
    }

    fn is_tool_start(&self, _line_content: &str) -> Option<String> {
        None
    }

    fn is_tool_end(&self, _line_content: &str, _tool_name: &str) -> bool {
        false
    }

    fn find_indicator_line(
        &self,
        terminal: &TerminalState,
        _tool_start_line: LineIndex,
        snapshot_line: LineIndex,
    ) -> LineIndex {
        find_indicator_line_default(terminal, snapshot_line, 5)
    }

    fn is_agent_message(&self, _line_content: &str) -> bool {
        false
    }

    fn extract_message_content(&self, _line_content: &str) -> Option<String> {
        None
    }

    fn is_tool_output(&self, _line_content: &str) -> bool {
        false
    }
}
