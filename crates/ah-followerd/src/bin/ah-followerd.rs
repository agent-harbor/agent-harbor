// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_config_types::fleetctl::{FleetCtlConfig, FleetFollowers, FollowerConfig};
use ah_domain_types::{OperatingSystem, Tag};
use ah_followerd::{FollowerRuntime, host_from_config, parse_tag};
use ah_logging::{CliLogLevel, CliLoggingArgs};
use anyhow::Result;
use clap::Parser;
use clap::builder::BoolishValueParser;
use config_core::merge;
use serde::Deserialize;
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

    /// Explicit fleet to enroll into (overrides config default).
    #[arg(long)]
    fleet: Option<String>,

    /// Override follower name.
    #[arg(long)]
    name: Option<String>,

    /// Override follower OS (linux|macos|windows).
    #[arg(long, value_parser = parse_os)]
    os: Option<OperatingSystem>,

    /// Tags to attach to the follower (key=value).
    #[arg(long = "tag", value_parser = parse_tag)]
    tags: Vec<Tag>,

    /// Toggle mock execution responses (deprecated, use --real-exec instead).
    #[arg(long, value_parser = BoolishValueParser::new())]
    mock_exec: Option<bool>,

    /// Enable real command execution instead of mock responses.
    ///
    /// When enabled, commands are executed directly on the local host using
    /// the appropriate shell (bash on Linux/macOS, PowerShell on Windows).
    /// By default, mock execution is used for testing.
    #[arg(long)]
    real_exec: bool,

    /// Force non-interactive mode.
    #[arg(long, value_parser = BoolishValueParser::new())]
    non_interactive: Option<bool>,

    #[command(flatten)]
    logging: CliLoggingArgs,
}

fn parse_os(raw: &str) -> Result<OperatingSystem> {
    match raw.to_ascii_lowercase().as_str() {
        "linux" => Ok(OperatingSystem::Linux),
        "macos" | "darwin" | "osx" => Ok(OperatingSystem::Macos),
        "windows" | "win" => Ok(OperatingSystem::Windows),
        other => anyhow::bail!("unsupported os {other}"),
    }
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
        .init_with_default_level("ah-followerd", false, CliLogLevel::Info)?;

    let mut cfg = load_config(&args)?;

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

    // Determine execution mode:
    // - --real-exec flag takes precedence (sets mock_exec = false)
    // - Then --mock-exec flag
    // - Then config/env
    // - Default is mock mode (true)
    let mock_exec = if args.real_exec {
        false
    } else if let Some(mock) = args.mock_exec {
        mock
    } else {
        fleetctl.mock_exec.unwrap_or(true)
    };

    let runtime = FollowerRuntime {
        mock_exec,
        non_interactive: fleetctl.non_interactive.unwrap_or(false),
    };

    let fleet = args
        .fleet
        .clone()
        .or(fleetctl.default_fleet)
        .unwrap_or_else(|| "default".to_string());

    let follower_cfg =
        resolve_follower(&cfg.fleet_followers, &fleet, &args)?.unwrap_or_else(|| FollowerConfig {
            name: args.name.clone().unwrap_or_else(|| format!("{fleet}-follower")),
            os: args.os,
            tags: args.tags.clone(),
            transports: ah_domain_types::TransportMethod::preference_order(),
        });

    let host = host_from_config(&follower_cfg);
    // TODO(M5): In multi-tenant mode, extract tenant_id from enrollment token (JWT)
    // For now, use the default tenant for single-user mode compatibility.
    let record = ah_followerd::enroll_default_tenant(host.clone());
    info!(
        component = "ah-followerd",
        fleet = %fleet,
        host = %host.name,
        mock_exec = runtime.mock_exec,
        non_interactive = runtime.non_interactive,
        "enrollment record generated"
    );
    debug!(
        component = "ah-followerd",
        fleet = %fleet,
        mock_exec = ?runtime.mock_exec,
        non_interactive = ?runtime.non_interactive,
        "effective config"
    );

    // CLI primary output: allowed to use println for user-facing JSON line.
    #[allow(clippy::disallowed_methods)]
    {
        serde_json::to_writer(std::io::stdout(), &record)?;
        println!();
    }

    Ok(())
}

fn load_config(args: &Args) -> Result<ConfigRoot> {
    let repo = args.repo.as_deref();
    let mut paths = config_core::paths::discover_paths(repo);
    paths.cli_config = args.config.clone();

    // Build CLI override layer only for fleetctl toggles.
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
    let root: ConfigRoot = serde_json::from_value(resolved.json)?;
    Ok(root)
}

fn resolve_follower(
    fleets: &[FleetFollowers],
    fleet: &str,
    args: &Args,
) -> Result<Option<FollowerConfig>> {
    let match_fleet = fleets.iter().find(|f| f.fleet == fleet);
    let mut follower = match_fleet.and_then(|f| f.followers.first()).cloned();

    if let Some(name) = &args.name {
        follower
            .get_or_insert_with(|| FollowerConfig {
                name: name.clone(),
                os: None,
                tags: Vec::new(),
                transports: ah_domain_types::TransportMethod::preference_order(),
            })
            .name = name.clone();
    }
    if let Some(os) = args.os {
        if let Some(f) = follower.as_mut() {
            f.os = Some(os);
        }
    }
    if !args.tags.is_empty() {
        if let Some(f) = follower.as_mut() {
            f.tags = args.tags.clone();
        }
    }

    Ok(follower)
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
