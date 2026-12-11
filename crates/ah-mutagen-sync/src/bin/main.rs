// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI tool for Mutagen-based file synchronization to VM fleets.
//!
//! This binary provides a command-line interface for managing Mutagen sync
//! sessions to remote VMs. It supports starting, stopping, flushing, and
//! querying the status of sync operations.
//!
//! # Usage
//!
//! ```bash
//! # Start Mutagen sync to all VMs in the fleet
//! ah-mutagen-sync start --config fleet.toml
//!
//! # Check sync status
//! ah-mutagen-sync status --config fleet.toml
//!
//! # Flush (ensure all changes synced) before a build
//! ah-mutagen-sync flush --config fleet.toml
//!
//! # Stop the Mutagen sync daemon
//! ah-mutagen-sync stop --config fleet.toml
//!
//! # Generate mutagen.yml without starting
//! ah-mutagen-sync generate --config fleet.toml --output mutagen.yml
//! ```

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use ah_domain_types::OperatingSystem;
use ah_logging::{CliLogLevel, CliLoggingArgs};
use ah_mutagen_sync::{
    FleetSyncConfig, MutagenConfig, MutagenProject, MutagenSyncError, SyncEntry, SyncState,
    generate_yaml_string,
};
use clap::{Parser, Subcommand};

/// CLI for Mutagen-based file synchronization to VM fleets.
#[derive(Parser, Debug)]
#[command(
    name = "ah-mutagen-sync",
    about = "Manage Mutagen file synchronization to remote VMs",
    version,
    author
)]
struct Args {
    #[command(subcommand)]
    command: Command,

    /// Path to fleet configuration file (TOML).
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    /// Path to existing mutagen.yml file.
    #[arg(long, global = true)]
    mutagen_yml: Option<PathBuf>,

    /// Project root directory (alpha path).
    #[arg(long, global = true, default_value = ".")]
    project_dir: PathBuf,

    /// Output results as JSON.
    #[arg(long, global = true)]
    json: bool,

    /// Verbose output.
    #[arg(short, long, global = true)]
    verbose: bool,

    /// The standard `--log-level`, `--log-format`, `--log-dir` and
    /// `--log-file` flags (specs/Logging-Guidelines.md § Required CLI
    /// Parameters). Unlike the flags above they precede the subcommand.
    #[command(flatten)]
    logging: CliLoggingArgs,
}

/// CLI subcommands.
#[derive(Subcommand, Debug)]
enum Command {
    /// Start Mutagen sync to all configured VMs.
    Start,

    /// Stop Mutagen sync (terminate the project).
    Stop,

    /// Flush pending changes and wait for sync to complete.
    Flush {
        /// Timeout in seconds for the flush operation.
        #[arg(short, long, default_value = "120")]
        timeout: u64,
    },

    /// Show sync status for all entries.
    Status,

    /// Pause sync sessions.
    Pause,

    /// Resume paused sync sessions.
    Resume,

    /// Reset sync sessions (can help resolve conflicts).
    Reset,

    /// Generate mutagen.yml from fleet configuration.
    Generate {
        /// Output file path (default: mutagen.yml in project dir).
        #[arg(short, long)]
        output: Option<PathBuf>,
    },

    /// Check if Mutagen is available.
    Check,

    /// Add a sync entry (requires --config or creates new config).
    Add {
        /// Name for the sync entry.
        #[arg(short, long)]
        name: String,

        /// SSH host (e.g., user@hostname).
        #[arg(short = 'H', long)]
        host: String,

        /// Remote path (optional, defaults based on OS).
        #[arg(short, long)]
        path: Option<String>,

        /// Operating system (linux, macos, windows).
        #[arg(short, long, default_value = "linux")]
        os: String,
    },
}

/// Load fleet sync configuration from file or create from CLI arguments.
fn load_config(args: &Args) -> Result<FleetSyncConfig, MutagenSyncError> {
    if let Some(config_path) = &args.config {
        // Load from TOML file
        let content = std::fs::read_to_string(config_path).map_err(|e| {
            MutagenSyncError::invalid_config(format!(
                "Failed to read config file {}: {}",
                config_path.display(),
                e
            ))
        })?;

        let config: FleetSyncConfig = toml::from_str(&content).map_err(|e| {
            MutagenSyncError::invalid_config(format!(
                "Failed to parse config file {}: {}",
                config_path.display(),
                e
            ))
        })?;

        Ok(config)
    } else {
        // Create a minimal config using project directory name
        let project_name = args
            .project_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("project")
            .to_string();

        let config = FleetSyncConfig::new(project_name).with_local_path(&args.project_dir);

        Ok(config)
    }
}

/// Parse operating system from string.
fn parse_os(os: &str) -> Result<OperatingSystem, MutagenSyncError> {
    match os.to_lowercase().as_str() {
        "linux" => Ok(OperatingSystem::Linux),
        "macos" | "darwin" => Ok(OperatingSystem::Macos),
        "windows" | "win" => Ok(OperatingSystem::Windows),
        _ => Err(MutagenSyncError::invalid_config(format!(
            "Unknown OS '{}'. Valid options: linux, macos, windows",
            os
        ))),
    }
}

/// Create a MutagenProject from args, using either config file or mutagen.yml.
async fn create_project(args: &Args) -> Result<MutagenProject, MutagenSyncError> {
    if let Some(mutagen_yml) = &args.mutagen_yml {
        // Use existing mutagen.yml
        MutagenProject::from_existing_config(
            mutagen_yml,
            &args.project_dir,
            MutagenConfig::default(),
        )
    } else {
        // Load fleet config and generate
        let config = load_config(args)?;
        MutagenProject::from_fleet_config(&config)
    }
}

/// Output status in text format.
#[allow(clippy::disallowed_methods)]
fn print_status_text(statuses: &[ah_mutagen_sync::SyncStatus]) {
    if statuses.is_empty() {
        println!("No sync sessions found.");
        return;
    }

    println!("Sync Status:");
    println!("{:-<60}", "");

    for status in statuses {
        let state_icon = match status.state {
            SyncState::Watching => "[OK]",
            SyncState::Syncing => "[..] ",
            SyncState::Paused => "[||]",
            SyncState::Conflicted => "[!!]",
            SyncState::Disconnected => "[DC]",
            SyncState::Error(_) => "[ER]",
        };

        println!(
            "{} {}: {}",
            state_icon,
            status.name,
            status.state.description()
        );

        if !status.conflicts.is_empty() {
            println!("    Conflicts:");
            for conflict in &status.conflicts {
                println!("      - {}", conflict);
            }
        }

        if let Some(last_sync) = &status.last_sync {
            println!("    Last sync: {}", last_sync);
        }
    }
}

// Allow println!/eprintln! for CLI user interface output.
#[allow(clippy::disallowed_methods)]
#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();

    // Logging goes through ah_logging, whose writer scrubs credentials from
    // every record (FOBS-AREQ4), to stderr unless `--log-file`/`--log-dir`
    // name a file, so stdout carries only the results (`--json`). `--verbose`
    // lowers the default level to DEBUG; `--log-level` and `RUST_LOG` win.
    let default_level = if args.verbose {
        CliLogLevel::Debug
    } else {
        CliLogLevel::Info
    };
    let _logging_guard =
        match args
            .logging
            .clone()
            .init_with_default_level("ah-mutagen-sync", false, default_level)
        {
            Ok(guard) => guard,
            Err(error) => {
                eprintln!("Error: cannot initialise logging: {error:#}");
                return ExitCode::FAILURE;
            }
        };

    let result = run_command(&args).await;

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if args.json {
                let error_json = serde_json::json!({
                    "error": e.to_string(),
                    "type": error_type_name(&e)
                });
                println!("{}", serde_json::to_string_pretty(&error_json).unwrap());
            } else {
                eprintln!("Error: {}", e);
            }
            ExitCode::FAILURE
        }
    }
}

/// Get error type name for JSON output.
fn error_type_name(e: &MutagenSyncError) -> &'static str {
    match e {
        MutagenSyncError::MutagenNotFound { .. } => "mutagen_not_found",
        MutagenSyncError::ConfigNotFound { .. } => "config_not_found",
        MutagenSyncError::ProjectStartFailed { .. } => "project_start_failed",
        MutagenSyncError::ProjectTerminateFailed { .. } => "project_terminate_failed",
        MutagenSyncError::FlushFailed { .. } => "flush_failed",
        MutagenSyncError::FlushTimeout(_) => "flush_timeout",
        MutagenSyncError::StatusParseFailed { .. } => "status_parse_failed",
        MutagenSyncError::ConflictDetected { .. } => "conflict_detected",
        MutagenSyncError::Disconnected { .. } => "disconnected",
        MutagenSyncError::InvalidConfig { .. } => "invalid_config",
        MutagenSyncError::YamlGenerationFailed { .. } => "yaml_generation_failed",
        MutagenSyncError::ConfigWriteFailed { .. } => "config_write_failed",
        MutagenSyncError::CommandFailed { .. } => "command_failed",
        MutagenSyncError::CommandTimeout(_) => "command_timeout",
        MutagenSyncError::NoSyncEntries => "no_sync_entries",
        MutagenSyncError::ProjectNotRunning => "project_not_running",
        MutagenSyncError::ProjectAlreadyRunning => "project_already_running",
        MutagenSyncError::FenceSnapshotFailed { .. } => "fence_snapshot_failed",
        MutagenSyncError::IoError(_) => "io_error",
        MutagenSyncError::YamlError(_) => "yaml_error",
        MutagenSyncError::JsonError(_) => "json_error",
        MutagenSyncError::Other(_) => "other",
    }
}

#[allow(clippy::disallowed_methods)]
async fn run_command(args: &Args) -> Result<(), MutagenSyncError> {
    match &args.command {
        Command::Start => {
            let project = create_project(args).await?;

            if args.json {
                println!(
                    r#"{{"status": "starting", "config": "{}"}}"#,
                    project.config_path().display()
                );
            } else {
                println!("Starting Mutagen sync...");
            }

            project.start().await?;

            if args.json {
                println!(r#"{{"status": "started"}}"#);
            } else {
                println!("Sync started successfully.");
                println!("Config: {}", project.config_path().display());
            }
        }

        Command::Stop => {
            let project = create_project(args).await?;

            if !args.json {
                println!("Stopping Mutagen sync...");
            }

            project.terminate().await?;

            if args.json {
                println!(r#"{{"status": "stopped"}}"#);
            } else {
                println!("Sync stopped.");
            }
        }

        Command::Flush { timeout } => {
            let project = create_project(args).await?;
            let timeout_duration = Duration::from_secs(*timeout);

            if !args.json {
                println!("Flushing pending changes (timeout: {}s)...", timeout);
            }

            project.flush(timeout_duration).await?;

            if args.json {
                println!(r#"{{"status": "flushed"}}"#);
            } else {
                println!("All changes synchronized.");
            }
        }

        Command::Status => {
            let project = create_project(args).await?;
            let statuses = project.status().await?;

            if args.json {
                println!("{}", serde_json::to_string_pretty(&statuses)?);
            } else {
                print_status_text(&statuses);
            }
        }

        Command::Pause => {
            let project = create_project(args).await?;

            if !args.json {
                println!("Pausing sync sessions...");
            }

            project.pause().await?;

            if args.json {
                println!(r#"{{"status": "paused"}}"#);
            } else {
                println!("Sync paused.");
            }
        }

        Command::Resume => {
            let project = create_project(args).await?;

            if !args.json {
                println!("Resuming sync sessions...");
            }

            project.resume().await?;

            if args.json {
                println!(r#"{{"status": "resumed"}}"#);
            } else {
                println!("Sync resumed.");
            }
        }

        Command::Reset => {
            let project = create_project(args).await?;

            if !args.json {
                println!("Resetting sync sessions...");
            }

            project.reset().await?;

            if args.json {
                println!(r#"{{"status": "reset"}}"#);
            } else {
                println!("Sync reset complete.");
            }
        }

        Command::Generate { output } => {
            let config = load_config(args)?;

            if config.entries.is_empty() {
                return Err(MutagenSyncError::NoSyncEntries);
            }

            let yaml_content = generate_yaml_string(&config)?;

            let output_path =
                output.clone().unwrap_or_else(|| args.project_dir.join("mutagen.yml"));

            std::fs::write(&output_path, &yaml_content).map_err(|e| {
                MutagenSyncError::ConfigWriteFailed {
                    path: output_path.clone(),
                    message: e.to_string(),
                }
            })?;

            if args.json {
                println!(
                    r#"{{"status": "generated", "path": "{}"}}"#,
                    output_path.display()
                );
            } else {
                println!("Generated: {}", output_path.display());
            }
        }

        Command::Check => {
            let project = MutagenProject::from_existing_config(
                args.project_dir.join("mutagen.yml"),
                &args.project_dir,
                MutagenConfig::default(),
            )
            .unwrap_or_else(|_| {
                // Create a temporary project just to check Mutagen availability
                let config =
                    FleetSyncConfig::new("check").with_local_path(&args.project_dir).with_entry(
                        SyncEntry::new("dummy", "user@localhost", "/tmp", OperatingSystem::Linux),
                    );
                MutagenProject::from_fleet_config(&config).unwrap()
            });

            let available = project.is_mutagen_available().await?;

            if args.json {
                let version = if available {
                    project.mutagen_version().await.ok()
                } else {
                    None
                };
                println!(
                    r#"{{"available": {}, "version": {}}}"#,
                    available,
                    version.map(|v| format!("\"{}\"", v)).unwrap_or_else(|| "null".to_string())
                );
            } else if available {
                let version = project.mutagen_version().await?;
                println!("Mutagen is available: {}", version);
            } else {
                println!("Mutagen is NOT available.");
                println!("Install Mutagen: https://mutagen.io/documentation/installation");
                return Err(MutagenSyncError::MutagenNotFound {
                    path: PathBuf::from("mutagen"),
                });
            }
        }

        Command::Add {
            name,
            host,
            path,
            os,
        } => {
            let os = parse_os(os)?;

            // Load existing config or create new
            let mut config = load_config(args).unwrap_or_else(|_| {
                let project_name = args
                    .project_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("project")
                    .to_string();

                FleetSyncConfig::new(project_name).with_local_path(&args.project_dir)
            });

            // Create entry
            let entry = if let Some(remote_path) = path {
                SyncEntry::new(name, host, remote_path, os)
            } else {
                SyncEntry::with_default_path(name, host, &config.project_name, os)
            };

            config.entries.push(entry.clone());

            // Save config if we have a config path
            if let Some(config_path) = &args.config {
                let toml_content = toml::to_string_pretty(&config).map_err(|e| {
                    MutagenSyncError::invalid_config(format!("Failed to serialize config: {}", e))
                })?;

                std::fs::write(config_path, toml_content).map_err(|e| {
                    MutagenSyncError::ConfigWriteFailed {
                        path: config_path.clone(),
                        message: e.to_string(),
                    }
                })?;
            }

            if args.json {
                println!(
                    r#"{{"status": "added", "name": "{}", "host": "{}", "path": "{}"}}"#,
                    entry.name, entry.host, entry.remote_path
                );
            } else {
                println!("Added sync entry:");
                println!("  Name: {}", entry.name);
                println!("  Host: {}", entry.host);
                println!("  Path: {}", entry.remote_path);
                println!("  OS: {:?}", entry.os);
            }
        }
    }

    Ok(())
}
