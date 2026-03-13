// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Health status formatters for different output formats

mod guidance;
mod human;
mod json;

pub use human::HumanReadableFormatter;
pub use json::JsonFormatter;

use crate::health::types::{
    AgentHealthStatus, BrowserProfilesHealth, FsSnapshotHealthStatus, ShellInfo,
    TerminalEnvironmentInfo,
};
use std::collections::HashMap;

/// Trait for formatting health status in different output formats
pub trait HealthFormatter {
    /// Format a single agent's health status
    fn format_agent_status(&self, status: &AgentHealthStatus, with_credentials: bool) -> String;

    /// Format multiple agents' health status
    fn format_agents_summary(&self, agents: &[AgentHealthStatus], with_credentials: bool)
    -> String;

    /// Format terminal environment information
    fn format_terminal_info(
        &self,
        shell: Option<&ShellInfo>,
        environments: &[TerminalEnvironmentInfo],
        multiplexers: &HashMap<String, String>,
    ) -> String;

    /// Format FS snapshot provider health status
    fn format_fs_snapshot_status(&self, status: &FsSnapshotHealthStatus) -> String;

    /// Format browser profiles health status
    fn format_browser_profiles(&self, health: &BrowserProfilesHealth) -> String;
}
