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
//! # Using a config file
//! ah-vm-provision --config provision.toml
//!
//! # Direct host specification
//! ah-vm-provision --host 192.168.1.100 --user admin --key ~/.ssh/id_ed25519 \
//!     --public-key "ssh-ed25519 AAAA... fleet@example.com"
//!
//! # Verify mode (check without executing)
//! ah-vm-provision --config provision.toml --verify
//! ```

use ah_remote_exec::{RemoteExecutor, RemoteHost, SshConfig, SshRemoteExecutor};
use std::path::PathBuf;
use ah_vm_provision::{
    AuthMethod, OperatingSystem, PlanSummary, ProvisionConfig, ProvisionError, ProvisionPlan,
    Result, StepStatus,
};
use clap::Parser;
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
    /// Path to TOML configuration file.
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Target host (hostname or IP address).
    #[arg(long, env = "AH_PROVISION_HOST")]
    host: Option<String>,

    /// SSH username.
    #[arg(short, long, env = "AH_PROVISION_USER")]
    user: Option<String>,

    /// SSH port (default: 22).
    #[arg(short, long, default_value = "22")]
    port: u16,

    /// Path to SSH private key file.
    #[arg(short = 'k', long)]
    key: Option<PathBuf>,

    /// SSH password (not recommended - use key file instead).
    #[arg(long, env = "AH_PROVISION_PASSWORD", hide_env_values = true)]
    password: Option<String>,

    /// SSH public key to add to authorized_keys.
    #[arg(long, env = "AH_PROVISION_PUBLIC_KEY")]
    public_key: Option<String>,

    /// Custom workspace path.
    #[arg(long)]
    workspace: Option<String>,

    /// Run in verify mode (check without executing).
    #[arg(short = 'V', long)]
    verify: bool,

    /// Skip Nix installation.
    #[arg(long)]
    skip_nix: bool,

    /// Skip build prerequisites.
    #[arg(long)]
    skip_prereqs: bool,

    /// Output results as JSON.
    #[arg(long)]
    json: bool,

    /// Verbose output.
    #[arg(short, long)]
    verbose: bool,
}

impl Args {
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
            if self.verify {
                config.options.verify_only = true;
            }
            if self.skip_nix {
                config.options.skip_nix = true;
            }
            if self.skip_prereqs {
                config.options.skip_prerequisites = true;
            }

            config.validate()?;
            return Ok(config);
        }

        // Build config from CLI arguments.
        let host = self
            .host
            .as_ref()
            .ok_or_else(|| ProvisionError::invalid_config("Host is required (use --host or --config)"))?;

        let user = self
            .user
            .as_ref()
            .ok_or_else(|| ProvisionError::invalid_config("User is required (use --user or --config)"))?;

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
            },
            options: ah_vm_provision::StepOptions {
                skip_nix: self.skip_nix,
                skip_prerequisites: self.skip_prereqs,
                verify_only: self.verify,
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

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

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

    // Create provisioning plan.
    let plan = ProvisionPlan::standard(&config.provisioning.ssh_public_key);

    // Execute or verify.
    let start = std::time::Instant::now();
    let results = if config.options.verify_only {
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
