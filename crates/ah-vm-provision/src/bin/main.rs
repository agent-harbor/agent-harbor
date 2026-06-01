// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VM provisioning CLI tool.
//!
//! This binary provides a command-line interface for provisioning virtual
//! machines with the necessary tools and configuration for Agent Harbor
//! operations.
//!
//! # Usage
//!
//! ```bash
//! # Full provisioning using a config file
//! ah-vm-provision setup --config provision.toml
//!
//! # Direct host specification
//! ah-vm-provision setup --host 192.168.1.100 --user admin --key ~/.ssh/id_ed25519 \
//!     --public-key "ssh-ed25519 AAAA... fleet@example.com"
//!
//! # Verify mode (check without executing)
//! ah-vm-provision verify --config provision.toml
//!
//! # Run specific step
//! ah-vm-provision setup --host linux-vm --step follower-install
//! ah-vm-provision setup --host linux-vm --step fleet-enroll
//! ```

// Allow println!/eprintln! for CLI user interface output per Logging Guidelines.
#![allow(clippy::disallowed_methods)]

use ah_remote_exec::{RemoteExecutor, RemoteHost, SshConfig, SshRemoteExecutor};
use ah_vm_provision::{
    AuthMethod, OperatingSystem, PlanSummary, ProvisionConfig, ProvisionError, ProvisionPlan,
    Result, StepStatus,
};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;
use tracing_subscriber::EnvFilter;

/// VM provisioning CLI for Agent Harbor fleets.
#[derive(Parser, Debug)]
#[command(
    name = "ah-vm-provision",
    about = "Provision virtual machines for Agent Harbor fleet operations",
    version,
    author
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Path to TOML configuration file.
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    /// Target host (hostname or IP address).
    #[arg(long, env = "AH_PROVISION_HOST", global = true)]
    host: Option<String>,

    /// SSH username.
    #[arg(short, long, env = "AH_PROVISION_USER", global = true)]
    user: Option<String>,

    /// SSH port (default: 22).
    #[arg(short, long, default_value = "22", global = true)]
    port: u16,

    /// Path to SSH private key file.
    #[arg(short = 'k', long, global = true)]
    key: Option<PathBuf>,

    /// SSH password (not recommended - use key file instead).
    #[arg(
        long,
        env = "AH_PROVISION_PASSWORD",
        hide_env_values = true,
        global = true
    )]
    password: Option<String>,

    /// SSH public key to add to authorized_keys.
    #[arg(long, env = "AH_PROVISION_PUBLIC_KEY", global = true)]
    public_key: Option<String>,

    /// Custom workspace path.
    #[arg(long, global = true)]
    workspace: Option<String>,

    /// Skip Nix installation.
    #[arg(long, global = true)]
    skip_nix: bool,

    /// Skip build prerequisites.
    #[arg(long, global = true)]
    skip_prereqs: bool,

    /// Skip follower daemon installation.
    #[arg(long, global = true)]
    skip_follower: bool,

    /// Skip fleet enrollment.
    #[arg(long, global = true)]
    skip_enrollment: bool,

    /// Insert the optional ZFS/Btrfs workspace-pool guard step (5b)
    /// between workspace setup and follower install.
    ///
    /// The step verifies that the canonical `ah-workspaces` ZFS pool (or
    /// the configured Btrfs subvolume) already exists on the remote.
    /// Use this when targeting a ZFS-enabled golden image from
    /// `ah-vm-image-templates` (M21).
    #[arg(long, global = true)]
    setup_zfs: bool,

    /// Output results as JSON.
    #[arg(long, global = true)]
    json: bool,

    /// Verbose output.
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Run in verify mode (check without executing) - deprecated, use 'verify' subcommand.
    #[arg(short = 'V', long, global = true, hide = true)]
    verify: bool,
}

/// CLI subcommands.
#[derive(Subcommand, Debug)]
enum Command {
    /// Run full provisioning (default if no subcommand specified).
    Setup {
        /// Run only a specific step.
        #[arg(long)]
        step: Option<String>,
    },
    /// Verify provisioning state without making changes.
    ///
    /// Runs all step precondition checks in read-only mode and reports
    /// per-step pass/fail status.
    Verify,
}

/// Available step names for --step option.
const AVAILABLE_STEPS: &[&str] = &[
    "os-detection",
    "nix-install",
    "build-prereqs",
    "ssh-key-setup",
    "workspace-setup",
    "follower-install",
    "fleet-enroll",
];

impl Args {
    /// Determine if we should run in verify mode.
    fn is_verify_mode(&self) -> bool {
        self.verify || matches!(self.command, Some(Command::Verify))
    }

    /// Get the specific step to run (if any).
    fn specific_step(&self) -> Option<&str> {
        match &self.command {
            Some(Command::Setup { step }) => step.as_deref(),
            _ => None,
        }
    }

    /// Build a ProvisionConfig from CLI arguments.
    fn to_config(&self) -> Result<ProvisionConfig> {
        if let Some(ref path) = self.config {
            // Load from config file.
            let mut config = ProvisionConfig::load(path)?;

            // Override with CLI arguments if provided.
            if let Some(ref host) = self.host {
                config.target.host = host.clone();
            }
            if let Some(ref user) = self.user {
                config.target.username = user.clone();
            }
            if let Some(ref key) = self.key {
                config.target.auth = AuthMethod::KeyFile {
                    path: key.display().to_string(),
                };
            }
            if let Some(ref password) = self.password {
                config.target.auth = AuthMethod::Password {
                    password: password.clone(),
                };
            }
            if let Some(ref pk) = self.public_key {
                config.provisioning.ssh_public_key = pk.clone();
            }
            if let Some(ref ws) = self.workspace {
                config.provisioning.workspace_path = Some(ws.clone());
            }
            if self.is_verify_mode() {
                config.options.verify_only = true;
            }
            if self.skip_nix {
                config.options.skip_nix = true;
            }
            if self.skip_prereqs {
                config.options.skip_prerequisites = true;
            }
            if self.skip_follower {
                config.options.skip_follower = true;
            }
            if self.skip_enrollment {
                config.options.skip_enrollment = true;
            }
            if self.setup_zfs {
                config.options.setup_zfs = true;
            }

            config.validate()?;
            return Ok(config);
        }

        // Build config from CLI arguments.
        let host = self.host.as_ref().ok_or_else(|| {
            ProvisionError::invalid_config("Host is required (use --host or --config)")
        })?;

        let user = self.user.as_ref().ok_or_else(|| {
            ProvisionError::invalid_config("User is required (use --user or --config)")
        })?;

        let public_key = self.public_key.as_ref().ok_or_else(|| {
            ProvisionError::invalid_config("Public key is required (use --public-key or --config)")
        })?;

        let auth = if let Some(ref key) = self.key {
            AuthMethod::KeyFile {
                path: key.display().to_string(),
            }
        } else if let Some(ref password) = self.password {
            AuthMethod::Password {
                password: password.clone(),
            }
        } else {
            AuthMethod::Agent
        };

        let config = ProvisionConfig {
            target: ah_vm_provision::TargetConfig {
                host: host.clone(),
                username: user.clone(),
                port: self.port,
                auth,
            },
            provisioning: ah_vm_provision::ProvisioningConfig {
                ssh_public_key: public_key.clone(),
                workspace_path: self.workspace.clone(),
                ..Default::default()
            },
            options: ah_vm_provision::StepOptions {
                skip_nix: self.skip_nix,
                skip_prerequisites: self.skip_prereqs,
                skip_follower: self.skip_follower,
                skip_enrollment: self.skip_enrollment,
                setup_zfs: self.setup_zfs,
                verify_only: self.is_verify_mode(),
                ..Default::default()
            },
        };

        config.validate()?;
        Ok(config)
    }
}

/// Create a RemoteHost from our config types.
fn create_remote_host(config: &ah_vm_provision::TargetConfig) -> RemoteHost {
    match &config.auth {
        AuthMethod::KeyFile { path } => RemoteHost::with_key_file(
            &config.host,
            &config.username,
            path,
            OperatingSystem::Linux, // Will be detected
        )
        .with_port(config.port),
        AuthMethod::Password { password } => RemoteHost::with_password(
            &config.host,
            &config.username,
            password,
            OperatingSystem::Linux, // Will be detected
        )
        .with_port(config.port),
        AuthMethod::Agent => RemoteHost::with_agent(
            &config.host,
            &config.username,
            OperatingSystem::Linux, // Will be detected
        )
        .with_port(config.port),
    }
}

// Allow println!/eprintln! for CLI user interface output. The provisioning
// summary and error messages are primary CLI output that users expect to see,
// not internal logging. See specs/Public/Logging-Guidelines.md for details.
#[allow(clippy::disallowed_methods)]
#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();

    // Initialize logging.
    let filter = if args.verbose {
        EnvFilter::from_default_env()
            .add_directive("ah_vm_provision=debug".parse().unwrap())
            .add_directive("ah_remote_exec=debug".parse().unwrap())
    } else {
        EnvFilter::from_default_env()
            .add_directive("ah_vm_provision=info".parse().unwrap())
            .add_directive("ah_remote_exec=warn".parse().unwrap())
    };

    tracing_subscriber::fmt().with_env_filter(filter).with_target(false).init();

    // Parse configuration.
    let config = match args.to_config() {
        Ok(c) => c,
        Err(e) => {
            if args.json {
                let error_json = serde_json::json!({
                    "error": e.to_string(),
                    "type": "configuration_error"
                });
                println!("{}", error_json);
            } else {
                eprintln!("Configuration error: {}", e);
            }
            return ExitCode::FAILURE;
        }
    };

    // Create remote executor.
    // First, we need to determine the target OS. Since we don't know it yet,
    // we'll use Linux as a default and the OS detection step will correct it.
    let host = create_remote_host(&config.target);

    let executor = match SshRemoteExecutor::new(host, SshConfig::default()).await {
        Ok(e) => e,
        Err(e) => {
            if args.json {
                let error_json = serde_json::json!({
                    "error": e.to_string(),
                    "type": "connection_error"
                });
                println!("{}", error_json);
            } else {
                eprintln!("Failed to create SSH executor: {}", e);
            }
            return ExitCode::FAILURE;
        }
    };

    // Check connectivity.
    match executor.is_reachable(std::time::Duration::from_secs(10)).await {
        Ok(true) => {
            tracing::info!("Target host is reachable");
        }
        Ok(false) => {
            if args.json {
                let error_json = serde_json::json!({
                    "error": "Target host is not reachable",
                    "type": "connection_error"
                });
                println!("{}", error_json);
            } else {
                eprintln!("Error: Target host {} is not reachable", config.target.host);
            }
            return ExitCode::FAILURE;
        }
        Err(e) => {
            if args.json {
                let error_json = serde_json::json!({
                    "error": e.to_string(),
                    "type": "connection_error"
                });
                println!("{}", error_json);
            } else {
                eprintln!("Error checking connectivity: {}", e);
            }
            return ExitCode::FAILURE;
        }
    }

    // Validate step name if provided.
    if let Some(step_name) = args.specific_step() {
        if !AVAILABLE_STEPS.contains(&step_name) {
            if args.json {
                let error_json = serde_json::json!({
                    "error": format!("Unknown step '{}'. Available steps: {:?}", step_name, AVAILABLE_STEPS),
                    "type": "configuration_error"
                });
                println!("{}", error_json);
            } else {
                eprintln!(
                    "Unknown step '{}'. Available steps: {}",
                    step_name,
                    AVAILABLE_STEPS.join(", ")
                );
            }
            return ExitCode::FAILURE;
        }
    }

    // Create provisioning plan.
    // Use standard plan (without follower/enrollment) unless those steps are explicitly enabled.
    let use_full_plan = !config.options.skip_follower || !config.options.skip_enrollment;
    let zfs_opt = if config.options.setup_zfs {
        Some(config.provisioning.zfs.clone())
    } else {
        None
    };
    let plan = if use_full_plan && !config.provisioning.enrollment.fleet_name.is_empty() {
        ProvisionPlan::full_with_options(
            &config.provisioning.ssh_public_key,
            &config.provisioning.follower,
            &config.provisioning.enrollment,
            &config.target.host,
            zfs_opt,
        )
    } else {
        ProvisionPlan::standard_with_options(
            &config.provisioning.ssh_public_key,
            zfs_opt,
        )
    };

    // Set remote host for enrollment record keeping.
    plan.set_remote_host(&config.target.host).await;

    // Execute or verify.
    let start = std::time::Instant::now();
    let results = if args.is_verify_mode() {
        tracing::info!("Running in verify mode (no changes will be made)");
        match plan.verify(&executor).await {
            Ok(r) => r,
            Err(e) => {
                if args.json {
                    let error_json = serde_json::json!({
                        "error": e.to_string(),
                        "type": "execution_error"
                    });
                    println!("{}", error_json);
                } else {
                    eprintln!("Verification failed: {}", e);
                }
                return ExitCode::FAILURE;
            }
        }
    } else {
        tracing::info!("Starting provisioning");
        match plan.execute(&executor).await {
            Ok(r) => r,
            Err(e) => {
                if args.json {
                    let error_json = serde_json::json!({
                        "error": e.to_string(),
                        "type": "execution_error"
                    });
                    println!("{}", error_json);
                } else {
                    eprintln!("Provisioning failed: {}", e);
                }
                return ExitCode::FAILURE;
            }
        }
    };

    let duration = start.elapsed();
    let summary = PlanSummary::from_results(results, duration);

    // Output results.
    if args.json {
        match serde_json::to_string_pretty(&summary) {
            Ok(json) => println!("{}", json),
            Err(e) => {
                eprintln!("Failed to serialize results: {}", e);
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!();
        println!("Provisioning Summary");
        println!("====================");
        println!("Total steps: {}", summary.total_steps);
        println!("Completed:   {}", summary.completed);
        println!("Skipped:     {}", summary.skipped);
        println!("Failed:      {}", summary.failed);
        println!("Unsupported: {}", summary.unsupported);
        println!("Duration:    {}ms", summary.duration_ms);
        println!();

        for step in &summary.steps {
            let status_icon = match step.status {
                StepStatus::Completed => "[OK]",
                StepStatus::Skipped => "[--]",
                StepStatus::Failed => "[!!]",
                StepStatus::Unsupported => "[NA]",
            };
            println!("{} {}: {}", status_icon, step.step_name, step.message);
        }

        println!();
        if summary.success {
            println!("Provisioning completed successfully.");
        } else {
            println!("Provisioning completed with failures.");
        }
    }

    if summary.success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
