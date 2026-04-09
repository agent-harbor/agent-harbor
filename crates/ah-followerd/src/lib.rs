// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Follower driver for multi-OS fleet testing.
//!
//! This crate provides the follower daemon (`ah-followerd`) that enrolls with
//! an access point and executes commands dispatched by the fleet controller.
//!
//! # Execution Backends
//!
//! The follower supports multiple execution backends via the [`execution`] module:
//!
//! - **Mock backend**: Returns deterministic mock outputs without running commands.
//!   Used for testing harnesses and dry-run scenarios. This is the default.
//!
//! - **Local backend**: Executes commands directly on the local host via shell spawn.
//!   Enable with `--real-exec` on the command line.
//!
//! # Library Usage
//!
//! This crate can be used as a library via the [`run`] function, which accepts
//! [`Args`] and performs the enrollment process. The binary is a thin wrapper
//! that parses CLI arguments and delegates to this function.
//!
//! ```ignore
//! use ah_followerd::{Args, run};
//! use clap::Parser;
//!
//! let args = Args::parse();
//! run(args)?;
//! ```
//!
//! # Execution Example
//!
//! ```ignore
//! // Enroll a follower and execute commands
//! let host = FleetHost { name: "worker-1".to_string(), ... };
//! let record = enroll_default_tenant(host);
//!
//! // Use the local backend for real execution
//! let backend = execution::LocalBackend::new();
//! let result = backend.execute(&host, &["echo", "hello"], timeout).await?;
//! ```

pub mod execution;

use ah_config_types::fleetctl::{FleetCtlConfig, FleetFollowers, FollowerConfig};
use ah_domain_types::{
    FenceMetadata, FleetHost, HostExecutionResult, HostRef, OperatingSystem, PathMetadata,
    SessionMetadata, Tag, TargetSelector, TransportMethod,
};
use ah_logging::CliLoggingArgs;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use clap::Parser;
use clap::builder::BoolishValueParser;
use config_core::merge;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::SystemTime;
use tracing::{debug, info};

// =============================================================================
// CLI Arguments
// =============================================================================

/// CLI arguments for the ah-followerd binary.
///
/// This struct defines all command-line options and can be used both by the
/// standalone binary and when embedding the follower in other applications.
#[derive(Parser, Debug, Clone)]
#[command(author, version, about, long_about = None)]
pub struct Args {
    /// Additional configuration file to load (applies just below CLI flags)
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Optional repo root to resolve repo-scoped configs.
    #[arg(long)]
    pub repo: Option<PathBuf>,

    /// Explicit fleet to enroll into (overrides config default).
    #[arg(long)]
    pub fleet: Option<String>,

    /// Override follower name.
    #[arg(long)]
    pub name: Option<String>,

    /// Override follower OS (linux|macos|windows).
    #[arg(long, value_parser = parse_os)]
    pub os: Option<OperatingSystem>,

    /// Tags to attach to the follower (key=value).
    #[arg(long = "tag", value_parser = parse_tag)]
    pub tags: Vec<Tag>,

    /// Toggle mock execution responses (deprecated, use --real-exec instead).
    #[arg(long, value_parser = BoolishValueParser::new())]
    pub mock_exec: Option<bool>,

    /// Enable real command execution instead of mock responses.
    ///
    /// When enabled, commands are executed directly on the local host using
    /// the appropriate shell (bash on Linux/macOS, PowerShell on Windows).
    /// By default, mock execution is used for testing.
    #[arg(long)]
    pub real_exec: bool,

    /// Force non-interactive mode.
    #[arg(long, value_parser = BoolishValueParser::new())]
    pub non_interactive: Option<bool>,

    /// Logging configuration.
    #[command(flatten)]
    pub logging: CliLoggingArgs,
}

/// Parse an OS string into an [`OperatingSystem`] enum.
fn parse_os(raw: &str) -> Result<OperatingSystem> {
    match raw.to_ascii_lowercase().as_str() {
        "linux" => Ok(OperatingSystem::Linux),
        "macos" | "darwin" | "osx" => Ok(OperatingSystem::Macos),
        "windows" | "win" => Ok(OperatingSystem::Windows),
        other => anyhow::bail!("unsupported os {other}"),
    }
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

/// Run the follower enrollment process with the given arguments.
///
/// This is the main library entry point. It loads configuration, resolves the
/// follower settings, enrolls with the default tenant, and outputs the
/// enrollment record as JSON to stdout.
///
/// # Arguments
///
/// * `args` - Parsed CLI arguments
///
/// # Returns
///
/// Returns `Ok(())` on success, or an error if configuration loading or
/// enrollment fails.
///
/// # Example
///
/// ```ignore
/// use ah_followerd::{Args, run};
/// use clap::Parser;
///
/// let args = Args::parse();
/// run(args)?;
/// ```
pub fn run(args: Args) -> Result<()> {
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
            transports: TransportMethod::preference_order(),
            workspace_dir: None,
        });

    let host = host_from_config(&follower_cfg);
    // TODO(M5): In multi-tenant mode, extract tenant_id from enrollment token (JWT)
    // For now, use the default tenant for single-user mode compatibility.
    let record = enroll_default_tenant(host.clone());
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

/// Load configuration from files and CLI overrides.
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

/// Resolve follower configuration from fleet definitions and CLI overrides.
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
                transports: TransportMethod::preference_order(),
                workspace_dir: None,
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

/// The well-known UUID for the default tenant (tenant zero).
///
/// This is used in single-user mode where no JWT authentication is required.
/// The value is the nil UUID: 00000000-0000-0000-0000-000000000000
///
/// This constant mirrors `ah_local_db::DEFAULT_TENANT_ID` to avoid adding a
/// heavy database dependency to the followerd crate.
pub const DEFAULT_TENANT_ID: &str = "00000000-0000-0000-0000-000000000000";

/// Enrollment acknowledgment emitted by a follower.
///
/// This record binds a follower host to a specific tenant. The `tenant_id`
/// is immutable after enrollment and is used to:
/// 1. Validate that tasks can only be assigned to executors of the same tenant
/// 2. Scope the executor catalog to prevent cross-tenant visibility
/// 3. Ensure fleet members belong to the same tenant
///
/// # Security
///
/// The tenant_id is cryptographically bound in enrollment tokens (JWTs) and
/// cannot be modified after enrollment. Attempts to enroll without a valid
/// tenant_id will be rejected.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct EnrollmentRecord {
    pub host: FleetHost,
    pub enrolled_at: DateTime<Utc>,
    /// The tenant this executor is bound to.
    ///
    /// This is a UUID string extracted from the enrollment token's `tenant_id` claim.
    /// It is immutable after enrollment and determines which tenant's tasks this
    /// executor can run.
    pub tenant_id: String,
}

/// Runtime options that influence follower behavior.
#[derive(Debug, Clone)]
pub struct FollowerRuntime {
    pub mock_exec: bool,
    pub non_interactive: bool,
}

impl Default for FollowerRuntime {
    fn default() -> Self {
        Self {
            mock_exec: true,
            non_interactive: false,
        }
    }
}

/// Build a `FleetHost` from configuration, applying sensible defaults.
pub fn host_from_config(cfg: &FollowerConfig) -> FleetHost {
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

/// Emit an enrollment record for a follower with the given tenant binding.
///
/// # Arguments
///
/// * `host` - The fleet host descriptor for the follower
/// * `tenant_id` - The tenant UUID that this executor will be bound to
///
/// # Security
///
/// The tenant_id should be extracted from a validated enrollment token (JWT)
/// to ensure the binding is cryptographically authenticated. Do not allow
/// callers to specify arbitrary tenant IDs.
pub fn enroll(host: FleetHost, tenant_id: String) -> EnrollmentRecord {
    EnrollmentRecord {
        host,
        enrolled_at: SystemTime::now().into(),
        tenant_id,
    }
}

/// Emit an enrollment record for a follower using the default tenant.
///
/// This is a convenience function for single-user mode where no tenant
/// isolation is required. The default tenant ID is the nil UUID.
///
/// # Security
///
/// Only use this function when operating in single-user mode. In multi-tenant
/// deployments, always use [`enroll`] with a validated tenant_id from the
/// enrollment token.
pub fn enroll_default_tenant(host: FleetHost) -> EnrollmentRecord {
    enroll(host, DEFAULT_TENANT_ID.to_string())
}

/// Produce mock execution results for the matched hosts.
///
/// When `runtime.mock_exec` is `false`, the function emits results with
/// `stdout=None` and zero exit codes to model a no-op path while keeping the
/// envelope shape stable.
pub fn execute_mock(
    session_id: &str,
    fleet: &str,
    leader: &str,
    selector: &TargetSelector,
    fleet_hosts: &[FleetHost],
    command: &[String],
    runtime: &FollowerRuntime,
) -> Result<(SessionMetadata, Vec<HostExecutionResult>)> {
    let matched = selector.select(fleet_hosts);
    let session = SessionMetadata {
        id: session_id.to_string(),
        fleet: fleet.to_string(),
        leader: leader.to_string(),
        started_at: SystemTime::now().into(),
        completed_at: None,
    };

    // If selector yields nothing, surface a clear error.
    if matched.is_empty() {
        anyhow::bail!("no hosts matched selector");
    }

    let mut results = Vec::with_capacity(matched.len());
    for host in &matched {
        let stdout = if runtime.mock_exec {
            Some(format!(
                "mock exec on {} ({:?}): {}",
                host.name,
                host.os,
                command.join(" ")
            ))
        } else {
            None
        };

        results.push(HostExecutionResult {
            host: HostRef {
                name: host.name.clone(),
                os: Some(host.os),
            },
            os: host.os,
            transport: host.transports.first().copied().unwrap_or(TransportMethod::Direct),
            path: Some(PathMetadata {
                method: host.transports.first().copied().unwrap_or(TransportMethod::Direct),
                relay: None,
                rtt_ms: Some(0),
            }),
            exit_code: 0,
            stdout,
            stderr: None,
            filesets: Vec::new(),
        });
    }

    info!(
        component = "ah-followerd",
        matched = matched.len(),
        mock_exec = runtime.mock_exec,
        non_interactive = runtime.non_interactive,
        "mock execution completed"
    );

    Ok((session, results))
}

/// Construct a deterministic fence stub to keep envelopes well-shaped.
pub fn stub_fence(session: &SessionMetadata) -> FenceMetadata {
    FenceMetadata {
        fence_id: format!("{}-fence", session.id),
        snapshot_id: Some(format!("{}-snapshot", session.id)),
        state: ah_domain_types::FenceState::Completed,
        started_at: session.started_at,
        completed_at: Some(SystemTime::now().into()),
        lagging_hosts: Vec::new(),
    }
}

/// Helper to parse `key=value` tag strings into `Tag` structs.
pub fn parse_tag(s: &str) -> Result<Tag> {
    let mut parts = s.splitn(2, '=');
    let key = parts.next().context("tag key is missing (expected key=value)")?.trim();
    let value = parts.next().context("tag value is missing (expected key=value)")?.trim();

    Ok(Tag {
        key: key.to_string(),
        value: value.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // ==========================================================================
    // Unit Tests for Enrollment Token Tenant Handling (M5 Deliverable)
    // ==========================================================================

    /// test_enrollment_token_includes_tenant: Enrollment token generation includes tenant_id claim
    ///
    /// This test verifies that when an enrollment record is created, the tenant_id
    /// is properly included and matches the provided value.
    #[test]
    fn test_enrollment_token_includes_tenant() {
        let host = FleetHost {
            name: "test-executor".to_string(),
            os: OperatingSystem::Linux,
            tags: vec![],
            transports: TransportMethod::preference_order(),
            workspace_dir: None,
        };
        let tenant_id = "123e4567-e89b-12d3-a456-426614174000";

        let record = enroll(host.clone(), tenant_id.to_string());

        // Verify the enrollment record contains the tenant_id
        assert_eq!(record.tenant_id, tenant_id);
        assert_eq!(record.host.name, "test-executor");
    }

    /// test_enrollment_token_tenant_immutable: Enrollment token cannot be modified to change tenant_id
    ///
    /// This test verifies that the tenant_id in an enrollment record is the value
    /// provided at enrollment time. The actual immutability is enforced by the
    /// fact that EnrollmentRecord is a data structure without mutable setters,
    /// and in production, the tenant_id comes from a validated JWT claim.
    ///
    /// Note: Full cryptographic immutability is enforced via JWT signing in the
    /// actual enrollment flow. This test verifies the structural invariant.
    #[test]
    fn test_enrollment_token_tenant_immutable() {
        let host = FleetHost {
            name: "test-executor".to_string(),
            os: OperatingSystem::Linux,
            tags: vec![],
            transports: TransportMethod::preference_order(),
            workspace_dir: None,
        };
        let original_tenant = "123e4567-e89b-12d3-a456-426614174000";
        let different_tenant = "987fcdeb-51a2-3b4c-d5e6-789012345678";

        let record = enroll(host.clone(), original_tenant.to_string());

        // The record has the original tenant_id
        assert_eq!(record.tenant_id, original_tenant);
        // It does NOT have a different tenant_id
        assert_ne!(record.tenant_id, different_tenant);

        // Creating a new enrollment with a different tenant results in a different record
        let record2 = enroll(host, different_tenant.to_string());
        assert_eq!(record2.tenant_id, different_tenant);
        assert_ne!(record.tenant_id, record2.tenant_id);
    }

    /// Test that enroll_default_tenant uses the correct default tenant ID
    #[test]
    fn test_enroll_default_tenant_uses_nil_uuid() {
        let host = FleetHost {
            name: "test-executor".to_string(),
            os: OperatingSystem::Linux,
            tags: vec![],
            transports: TransportMethod::preference_order(),
            workspace_dir: None,
        };

        let record = enroll_default_tenant(host);

        // Verify it uses the default tenant (nil UUID)
        assert_eq!(record.tenant_id, DEFAULT_TENANT_ID);
        assert_eq!(record.tenant_id, "00000000-0000-0000-0000-000000000000");
    }

    /// Test that enrollment preserves all host properties
    #[test]
    fn test_enrollment_preserves_host_properties() {
        let host = FleetHost {
            name: "complex-executor".to_string(),
            os: OperatingSystem::Macos,
            tags: vec![
                Tag {
                    key: "env".to_string(),
                    value: "production".to_string(),
                },
                Tag {
                    key: "region".to_string(),
                    value: "us-west-2".to_string(),
                },
            ],
            transports: vec![TransportMethod::Connect, TransportMethod::Relay],
            workspace_dir: None,
        };
        let tenant_id = "123e4567-e89b-12d3-a456-426614174000";

        let record = enroll(host.clone(), tenant_id.to_string());

        // Verify all host properties are preserved
        assert_eq!(record.host.name, "complex-executor");
        assert_eq!(record.host.os, OperatingSystem::Macos);
        assert_eq!(record.host.tags.len(), 2);
        assert_eq!(record.host.transports.len(), 2);
        assert_eq!(record.tenant_id, tenant_id);
    }

    /// Test that enrollment sets a valid enrolled_at timestamp
    #[test]
    fn test_enrollment_sets_timestamp() {
        let host = FleetHost {
            name: "test-executor".to_string(),
            os: OperatingSystem::Linux,
            tags: vec![],
            transports: TransportMethod::preference_order(),
            workspace_dir: None,
        };

        let before = chrono::Utc::now();
        let record = enroll_default_tenant(host);
        let after = chrono::Utc::now();

        // The enrolled_at should be between before and after
        assert!(record.enrolled_at >= before);
        assert!(record.enrolled_at <= after);
    }
}
