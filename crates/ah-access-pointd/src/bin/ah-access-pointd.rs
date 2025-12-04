// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_access_pointd::inventory_snapshot;
use ah_config_types::fleetctl::{FleetCtlConfig, FleetFollowers};
use ah_logging::{CliLogLevel, CliLoggingArgs};
use anyhow::Result;
use clap::Parser;
use clap::builder::BoolishValueParser;
use config_core::merge;
use serde::Deserialize;
use std::io::Write;
use std::path::PathBuf;
use tracing::{debug, info};

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Additional configuration file to load (applies just below CLI flags)
    #[arg(long)]
    config: Option<PathBuf>,

    /// Optional repo root to resolve repo-scoped configs.
    #[arg(long)]
    repo: Option<PathBuf>,

    /// Fleet name to expose in the inventory response.
    #[arg(long)]
    fleet: Option<String>,

    /// Toggle mock execution responses (propagated via config to followers/ctl).
    #[arg(long, value_parser = BoolishValueParser::new())]
    mock_exec: Option<bool>,

    /// Force non-interactive mode.
    #[arg(long, value_parser = BoolishValueParser::new())]
    non_interactive: Option<bool>,

    #[command(flatten)]
    logging: CliLoggingArgs,
}

#[derive(Debug, Deserialize)]
struct ConfigRoot {
    #[serde(default)]
    fleetctl: Option<FleetCtlConfig>,
    #[serde(default, rename = "fleet-followers")]
    fleet_followers: Vec<FleetFollowers>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    args.logging
        .clone()
        .init_with_default_level("ah-access-pointd", false, CliLogLevel::Info)?;

    let mut cfg = load_config(&args)?;

    // Apply env overrides explicitly to avoid clap defaults masking precedence.
    let env_mock_exec = bool_env_override(&["AH_FLEETCTL__MOCK_EXEC", "AH_FLEETCTL_MOCK_EXEC"]);
    let env_non_interactive = bool_env_override(&[
        "AH_FLEETCTL__NON_INTERACTIVE",
        "AH_FLEETCTL_NON_INTERACTIVE",
    ]);
    let env_fleet =
        string_env_override(&["AH_FLEETCTL__DEFAULT_FLEET", "AH_FLEETCTL_DEFAULT_FLEET"]);

    let mut fleetctl = cfg.fleetctl.unwrap_or_default();
    fleetctl.mock_exec = env_mock_exec.or(fleetctl.mock_exec);
    fleetctl.non_interactive = env_non_interactive.or(fleetctl.non_interactive);
    fleetctl.default_fleet = env_fleet.or(fleetctl.default_fleet);
    cfg.fleetctl = Some(fleetctl.clone());

    let fleet = args
        .fleet
        .clone()
        .or_else(|| fleetctl.default_fleet.clone())
        .unwrap_or_else(|| "default".to_string());

    let inventory = inventory_snapshot(&fleet, &cfg.fleet_followers);
    info!(
        component = "ah-access-pointd",
        fleet = %inventory.fleet,
        host_count = inventory.hosts.len(),
        "inventory snapshot ready"
    );
    debug!(
        component = "ah-access-pointd",
        mock_exec = ?fleetctl.mock_exec,
        non_interactive = ?fleetctl.non_interactive,
        fleet = %inventory.fleet,
        "effective config"
    );

    serde_json::to_writer(std::io::stdout(), &inventory)?;
    // Keep output to a single JSON line for harness consumption; avoid extra println!.
    std::io::stdout().write_all(b"\n")?;

    Ok(())
}

fn load_config(args: &Args) -> Result<ConfigRoot> {
    let repo = args.repo.as_deref();
    let mut paths = config_core::paths::discover_paths(repo);
    paths.cli_config = args.config.clone();

    let mut cli_layer = serde_json::json!({});
    if let Some(mock) = args.mock_exec {
        merge::insert_dotted(
            &mut cli_layer,
            "fleetctl.mock-exec",
            serde_json::json!(mock),
        );
    }
    if let Some(non_interactive) = args.non_interactive {
        merge::insert_dotted(
            &mut cli_layer,
            "fleetctl.non-interactive",
            serde_json::json!(non_interactive),
        );
    }
    if let Some(fleet) = &args.fleet {
        merge::insert_dotted(
            &mut cli_layer,
            "fleetctl.default-fleet",
            serde_json::json!(fleet),
        );
    }

    let resolved = config_core::load_all(&paths, Some(&cli_layer))?;
    Ok(serde_json::from_value(resolved.json)?)
}

fn bool_env_override(names: &[&str]) -> Option<bool> {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .and_then(|raw| raw.parse::<bool>().ok())
}

fn string_env_override(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}
