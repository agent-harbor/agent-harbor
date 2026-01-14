// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // Health command prints human-readable output by design

//! Health check commands

mod agents;
mod formatters;
mod fs_snapshot;
mod terminal;
mod types;

use crate::SubcommandOverrides;
use clap::Args;
use formatters::{HumanReadableFormatter, JsonFormatter};
use std::path::PathBuf;
use tracing::{info, warn};

/// Arguments for the health command
#[derive(Args, Debug)]
#[command(about = "Perform diagnostic health checks")]
pub struct HealthArgs {
    /// Supported agent types to check (default: all)
    #[arg(
        long,
        value_delimiter = ',',
        help = "Supported agent types (default: all)"
    )]
    pub(crate) supported_agents: Option<Vec<String>>,

    /// Output in JSON format
    #[arg(long, help = "Output in JSON format")]
    pub(crate) json: bool,

    /// Suppress warnings, only show errors
    #[arg(long, help = "Suppress warnings, only show errors")]
    pub(crate) quiet: bool,

    /// Show credential paths and related info in output (does NOT expose actual tokens/secrets yet)
    #[arg(
        long,
        help = "Show credential paths and related info in output (does NOT expose actual tokens/secrets yet; planned for future)"
    )]
    pub(crate) with_credentials: bool,

    /// Path to analyze for filesystem snapshot provider status (default: current working directory)
    #[arg(long, help = "Path to analyze for filesystem snapshot provider status")]
    pub(crate) path: Option<PathBuf>,

    /// Skip filesystem snapshot provider detection
    #[arg(long, help = "Skip filesystem snapshot provider detection")]
    pub(crate) skip_fs: bool,
}

impl HealthArgs {
    /// Run the health check command
    pub async fn run(self) -> anyhow::Result<()> {
        info!("Starting health check");

        // Collect terminal environment info with versions
        let environments = terminal::get_terminal_environments_with_versions();

        let multiplexers = terminal::get_multiplexer_status();

        // Collect agent health status
        let agent_statuses = agents::collect_agent_health(self.supported_agents.as_deref()).await;

        // Collect FS snapshot provider status unless skipped
        let fs_snapshot_status = if self.skip_fs {
            None
        } else {
            let path =
                self.path.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
            Some(fs_snapshot::collect_fs_snapshot_health(&path))
        };

        // Check if any agent has authentication issues for exit code
        let has_auth_issues =
            agent_statuses.iter().any(|status| status.available && !status.authenticated);

        if has_auth_issues {
            warn!("Some agents are available but not authenticated");
        }

        if self.json {
            let formatter = JsonFormatter;
            let report = formatter.format_full_report(
                &environments,
                &multiplexers,
                &agent_statuses,
                fs_snapshot_status.as_ref(),
                self.with_credentials,
            );
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            let formatter = HumanReadableFormatter;
            print!(
                "{}",
                formatter.format_full_report(
                    &environments,
                    &multiplexers,
                    &agent_statuses,
                    fs_snapshot_status.as_ref(),
                    self.with_credentials
                )
            );
        }

        // Exit with non-zero code if any requested agent tool is present but unauthenticated
        // unless --quiet is set (which permits soft warnings according to spec)
        if has_auth_issues && !self.quiet {
            info!("Exiting with code 1 due to authentication issues");
            std::process::exit(1);
        }

        info!("Health check completed successfully");
        Ok(())
    }
}

impl SubcommandOverrides for HealthArgs {
    fn config_path(&self) -> &'static str {
        "health"
    }

    fn to_config_json(&self) -> serde_json::Value {
        let mut config = serde_json::Map::new();

        // Only include options that were explicitly provided and are config-relevant
        if let Some(ref supported_agents) = self.supported_agents {
            config.insert(
                "supported-agents".to_string(),
                serde_json::to_value(supported_agents).unwrap_or_default(),
            );
        }

        if config.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::Value::Object(config)
        }
    }
}
