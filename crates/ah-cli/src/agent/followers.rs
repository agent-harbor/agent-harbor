// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Followers run-everywhere command.
//!
//! Implements `ah agent followers run` which executes commands across fleet followers
//! with optional sync-fence before execution.
//!
//! See the Multi-OS-Testing spec for full details:
//! `specs/Public/Multi-OS-Testing.md`

use ah_domain_types::{Tag, TransportMethod};
use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use tracing::{debug, info, warn};

/// Parse a key=value string into a Tag.
fn parse_tag(raw: &str) -> Result<Tag> {
    let parts: Vec<&str> = raw.splitn(2, '=').collect();
    if parts.len() != 2 {
        anyhow::bail!("invalid tag format: expected key=value, got: {raw}");
    }
    Ok(Tag {
        key: parts[0].to_string(),
        value: parts[1].to_string(),
    })
}

fn parse_transport(raw: &str) -> Result<TransportMethod> {
    match raw.to_ascii_lowercase().as_str() {
        "direct" => Ok(TransportMethod::Direct),
        "connect" => Ok(TransportMethod::Connect),
        "relay" => Ok(TransportMethod::Relay),
        other => anyhow::bail!("unsupported transport: {other}"),
    }
}

/// Followers subcommand group for fleet operations.
#[derive(Subcommand, Clone, Debug)]
pub enum FollowersCommands {
    /// Execute a command on fleet followers.
    ///
    /// Runs the specified command on all matching followers and aggregates
    /// the results. Exit code is non-zero if any follower fails.
    ///
    /// Examples:
    ///   ah agent followers run -- cargo test
    ///   ah agent followers run --tag os=linux -- make build
    ///   ah agent followers run --all --fence -- npm test
    Run(FollowersRunArgs),
}

/// Arguments for `ah agent followers run`.
#[derive(Parser, Clone, Debug)]
pub struct FollowersRunArgs {
    /// Explicit host selectors.
    #[arg(long = "host")]
    pub hosts: Vec<String>,

    /// Tag selectors (key=value).
    #[arg(long = "tag", value_parser = parse_tag)]
    pub tags: Vec<Tag>,

    /// Select all hosts in the fleet.
    #[arg(long)]
    pub all: bool,

    /// Transport preference order.
    #[arg(long = "transport", value_parser = parse_transport)]
    pub transports: Vec<TransportMethod>,

    /// Wait for pending Mutagen sync changes before execution.
    ///
    /// When enabled, triggers a sync-fence operation to ensure all local
    /// changes have been synced to remote hosts before running the command.
    #[arg(long)]
    pub fence: bool,

    /// Fleet to target (overrides config default).
    #[arg(long)]
    pub fleet: Option<String>,

    /// Configuration file path.
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Repository root path.
    #[arg(long)]
    pub repo: Option<PathBuf>,

    /// Use real execution instead of mock mode.
    #[arg(long)]
    pub real_exec: bool,

    /// Use mock execution (deprecated, default is mock).
    #[arg(long)]
    pub mock_exec: Option<bool>,

    /// Command (passed after `--`).
    #[arg(trailing_var_arg = true, required = true)]
    pub command: Vec<String>,
}

impl FollowersRunArgs {
    /// Execute the followers run command by delegating to ah-fleetctl exec.
    pub async fn run(&self) -> Result<()> {
        info!(
            component = "ah-cli",
            hosts = ?self.hosts,
            tags = ?self.tags,
            all = self.all,
            fence = self.fence,
            command = ?self.command,
            "executing followers run"
        );

        // Build the ah-fleetctl exec command
        let mut cmd = Command::new("ah-fleetctl");

        // Add global options
        if let Some(config) = &self.config {
            cmd.arg("--config").arg(config);
        }
        if let Some(repo) = &self.repo {
            cmd.arg("--repo").arg(repo);
        }
        if let Some(fleet) = &self.fleet {
            cmd.arg("--fleet").arg(fleet);
        }
        if self.real_exec {
            cmd.arg("--real-exec");
        }
        if let Some(mock) = self.mock_exec {
            cmd.arg(format!("--mock-exec={}", mock));
        }

        // Add exec subcommand
        cmd.arg("exec");

        // Add selectors
        for host in &self.hosts {
            cmd.arg("--host").arg(host);
        }
        for tag in &self.tags {
            cmd.arg("--tag").arg(format!("{}={}", tag.key, tag.value));
        }
        if self.all {
            cmd.arg("--all");
        }
        for transport in &self.transports {
            cmd.arg("--transport").arg(match transport {
                TransportMethod::Direct => "direct",
                TransportMethod::Connect => "connect",
                TransportMethod::Relay => "relay",
            });
        }
        if self.fence {
            cmd.arg("--fence");
        }

        // Add command separator and command
        cmd.arg("--");
        for part in &self.command {
            cmd.arg(part);
        }

        debug!(
            component = "ah-cli",
            cmd = ?cmd,
            "executing ah-fleetctl"
        );

        // Execute and stream output
        let output = cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit()).output()?;

        if !output.status.success() {
            let exit_code = output.status.code().unwrap_or(1);
            warn!(
                component = "ah-cli",
                exit_code = exit_code,
                "followers run failed"
            );
            std::process::exit(exit_code);
        }

        info!(component = "ah-cli", "followers run completed successfully");

        Ok(())
    }
}
