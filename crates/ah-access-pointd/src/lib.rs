// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Access point facade for fleet inventory resolution.
//!
//! This crate provides the access point daemon that exposes fleet inventory
//! to controllers. The binary is a thin wrapper that parses CLI arguments
//! and delegates to the [`run`] function.
//!
//! # Library Usage
//!
//! ```ignore
//! use ah_access_pointd::{Args, run};
//! use clap::Parser;
//!
//! let args = Args::parse();
//! run(args)?;
//! ```

use ah_config_types::fleetctl::{FleetCtlConfig, FleetFollowers, FollowerConfig};
use ah_domain_types::{FleetHost, OperatingSystem, TransportMethod};
use ah_logging::CliLoggingArgs;
use anyhow::Result;
use chrono::{DateTime, Utc};
use clap::Parser;
use clap::builder::BoolishValueParser;
use config_core::merge;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use tracing::{debug, info};

// =============================================================================
// CLI Arguments
// =============================================================================

/// CLI arguments for the ah-access-pointd binary.
#[derive(Parser, Debug, Clone)]
#[command(author, version, about, long_about = None)]
pub struct Args {
    /// Additional configuration file to load (applies just below CLI flags)
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Optional repo root to resolve repo-scoped configs.
    #[arg(long)]
    pub repo: Option<PathBuf>,

    /// Fleet name to expose in the inventory response.
    #[arg(long)]
    pub fleet: Option<String>,

    /// Toggle mock execution responses (propagated via config to followers/ctl).
    #[arg(long, value_parser = BoolishValueParser::new())]
    pub mock_exec: Option<bool>,

    /// Force non-interactive mode.
    #[arg(long, value_parser = BoolishValueParser::new())]
    pub non_interactive: Option<bool>,

    /// Logging configuration.
    #[command(flatten)]
    pub logging: CliLoggingArgs,
}

/// Internal configuration root for loading TOML/JSON configs.
#[derive(Debug, Deserialize)]
struct ConfigRoot {
    #[serde(default)]
    fleetctl: Option<FleetCtlConfig>,
    #[serde(default, rename = "fleet-followers")]
    fleet_followers: Vec<FleetFollowers>,
}

// =============================================================================
// Library Entry Point
// =============================================================================

/// Run the access point daemon with the given arguments.
///
/// This is the main library entry point. It loads configuration, resolves the
/// fleet inventory, and outputs the inventory as JSON to stdout.
pub fn run(args: Args) -> Result<()> {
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
    std::io::stdout().write_all(b"\n")?;

    Ok(())
}

/// Load configuration from files and CLI overrides.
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

/// Check environment variables for boolean overrides.
fn bool_env_override(names: &[&str]) -> Option<bool> {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .and_then(|raw| raw.parse::<bool>().ok())
}

/// Check environment variables for string overrides.
fn string_env_override(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

// =============================================================================
// Core Types and Functions
// =============================================================================

/// Snapshot of the fleet inventory exposed by the access point.
///
/// Fleet inventory is tenant-scoped: each inventory is bound to a specific
/// tenant and only contains hosts that belong to that tenant.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct FleetInventory {
    pub fleet: String,
    pub hosts: Vec<FleetHost>,
    pub generated_at: DateTime<Utc>,
    /// The tenant this fleet inventory belongs to.
    ///
    /// All hosts in this inventory are bound to this tenant. Requests from
    /// other tenants will not see this inventory or its hosts.
    #[serde(default = "default_tenant_id")]
    pub tenant_id: String,
}

/// Returns the default tenant ID (tenant zero) for single-user mode.
fn default_tenant_id() -> String {
    "00000000-0000-0000-0000-000000000000".to_string()
}

/// Convert configuration entries into fleet hosts, applying defaults where the
/// configuration is intentionally terse.
pub fn hosts_from_followers(fleet: &str, followers: &[FleetFollowers]) -> Vec<FleetHost> {
    let mut hosts = Vec::new();
    if let Some(entry) = followers.iter().find(|f| f.fleet == fleet) {
        for f in &entry.followers {
            hosts.push(host_from_config(f));
        }
    }

    // Ensure we always return something deterministic for harness consumption.
    if hosts.is_empty() {
        hosts.push(FleetHost {
            name: format!("{fleet}-leader"),
            os: OperatingSystem::Linux,
            tags: vec![],
            transports: TransportMethod::preference_order(),
            workspace_dir: None,
        });
    }

    hosts
}

fn host_from_config(cfg: &FollowerConfig) -> FleetHost {
    FleetHost {
        name: cfg.name.clone(),
        os: cfg.os.unwrap_or(OperatingSystem::Linux),
        tags: cfg.tags.clone(),
        transports: if cfg.transports.is_empty() {
            TransportMethod::preference_order()
        } else {
            cfg.transports.clone()
        },
        workspace_dir: cfg.workspace_dir.clone(),
    }
}

/// Build an inventory snapshot from configuration.
///
/// The returned inventory includes the tenant_id from the fleet configuration.
/// If the fleet is not found in the configuration, the default tenant ID is used.
pub fn inventory_snapshot(fleet: &str, followers: &[FleetFollowers]) -> FleetInventory {
    // Find the tenant_id from the fleet configuration, defaulting to tenant zero
    let tenant_id = followers
        .iter()
        .find(|f| f.fleet == fleet)
        .map(|f| f.tenant_id.clone())
        .unwrap_or_else(default_tenant_id);

    FleetInventory {
        fleet: fleet.to_string(),
        hosts: hosts_from_followers(fleet, followers),
        generated_at: std::time::SystemTime::now().into(),
        tenant_id,
    }
}
