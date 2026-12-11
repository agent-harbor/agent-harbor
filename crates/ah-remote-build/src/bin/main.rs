// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI tool for remote build execution on VM fleets.
//!
//! This binary provides a command-line interface for executing builds and tests
//! on remote VMs after Mutagen synchronization.
//!
//! # Usage
//!
//! ```bash
//! # Build on a remote host
//! ah-remote-build build --host user@linux-vm --workspace ~/workspace/project
//!
//! # Run tests on a remote host
//! ah-remote-build test --host user@linux-vm --workspace ~/workspace/project
//!
//! # Run a specific test
//! ah-remote-build test --host user@linux-vm --workspace ~/workspace/project --name my_test
//!
//! # Build with custom timeout
//! ah-remote-build build --host user@linux-vm --workspace ~/workspace/project --timeout 1200
//!
//! # Build using a config file
//! ah-remote-build build --config remote-build.toml --host linux-vm
//! ```

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use ah_domain_types::OperatingSystem;
use ah_logging::{CliLogLevel, CliLoggingArgs};
use ah_remote_build::{RemoteBuild, RemoteBuildConfig, RemoteBuildError};
use ah_remote_exec::{MockRemoteExecutor, RemoteHost, ScriptedResponse};
use clap::{Parser, Subcommand};

/// CLI for remote build execution on VM fleets.
#[derive(Parser, Debug)]
#[command(
    name = "ah-remote-build",
    about = "Execute builds and tests on remote VMs",
    version,
    author
)]
struct Args {
    #[command(subcommand)]
    command: Command,

    /// Path to configuration file (TOML).
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    /// Remote host (user@hostname or SSH config alias).
    #[arg(long, global = true)]
    host: Option<String>,

    /// Operating system of the remote host.
    #[arg(long, global = true, default_value = "linux")]
    os: String,

    /// Remote workspace path.
    #[arg(long, global = true)]
    workspace: Option<String>,

    /// SSH key file path.
    #[arg(long, global = true)]
    key: Option<PathBuf>,

    /// Output results as JSON.
    #[arg(long, global = true)]
    json: bool,

    /// Verbose output.
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Skip Mutagen sync flush before build.
    #[arg(long, global = true)]
    skip_flush: bool,

    /// Use mock executor for testing (does not actually connect).
    #[arg(long, global = true, hide = true)]
    mock: bool,

    /// The standard `--log-level`, `--log-format`, `--log-dir` and
    /// `--log-file` flags (specs/Logging-Guidelines.md § Required CLI
    /// Parameters). Unlike the flags above they precede the subcommand.
    #[command(flatten)]
    logging: CliLoggingArgs,
}

/// CLI subcommands.
#[derive(Subcommand, Debug)]
enum Command {
    /// Execute a build on the remote host.
    Build {
        /// Build timeout in seconds.
        #[arg(short, long, default_value = "600")]
        timeout: u64,

        /// Extra arguments to pass to the build command.
        #[arg(last = true)]
        extra_args: Vec<String>,
    },

    /// Execute tests on the remote host.
    Test {
        /// Test timeout in seconds.
        #[arg(short, long, default_value = "600")]
        timeout: u64,

        /// Name of specific test or test suite to run.
        #[arg(short, long)]
        name: Option<String>,

        /// Extra arguments to pass to the test command.
        #[arg(last = true)]
        extra_args: Vec<String>,
    },

    /// Show the build profile for an OS.
    Profile {
        /// Operating system to show profile for.
        #[arg(default_value = "linux")]
        os: String,
    },

    /// Generate a sample configuration file.
    GenerateConfig {
        /// Output file path.
        #[arg(short, long, default_value = "remote-build.toml")]
        output: PathBuf,
    },
}

/// Parse operating system from string.
fn parse_os(os: &str) -> Result<OperatingSystem, RemoteBuildError> {
    match os.to_lowercase().as_str() {
        "linux" => Ok(OperatingSystem::Linux),
        "macos" | "darwin" => Ok(OperatingSystem::Macos),
        "windows" | "win" => Ok(OperatingSystem::Windows),
        _ => Err(RemoteBuildError::invalid_config(format!(
            "Unknown OS '{}'. Valid options: linux, macos, windows",
            os
        ))),
    }
}

/// Load configuration from file or create default.
fn load_config(args: &Args) -> Result<RemoteBuildConfig, RemoteBuildError> {
    if let Some(ref config_path) = args.config {
        if config_path.exists() {
            return RemoteBuildConfig::from_file(config_path);
        }
    }

    let config = RemoteBuildConfig {
        skip_flush: args.skip_flush,
        ..Default::default()
    };
    Ok(config)
}

/// Create a remote host configuration from CLI args.
fn create_remote_host(args: &Args) -> Result<RemoteHost, RemoteBuildError> {
    let host_str = args
        .host
        .as_ref()
        .ok_or_else(|| RemoteBuildError::invalid_config("--host is required"))?;

    let os = parse_os(&args.os)?;

    // Parse user@host format
    let (username, hostname) = if host_str.contains('@') {
        let parts: Vec<&str> = host_str.splitn(2, '@').collect();
        (parts[0].to_string(), parts[1].to_string())
    } else {
        // Use current user if not specified
        let username = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "user".to_string());
        (username, host_str.clone())
    };

    let host = if let Some(ref key_path) = args.key {
        RemoteHost::with_key_file(hostname, username, key_path, os)
    } else {
        RemoteHost::with_agent(hostname, username, os)
    };

    Ok(host)
}

/// Get workspace path from args or error.
fn get_workspace_path(args: &Args) -> Result<String, RemoteBuildError> {
    args.workspace
        .clone()
        .ok_or_else(|| RemoteBuildError::invalid_config("--workspace is required"))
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
            .init_with_default_level("ah-remote-build", false, default_level)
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
fn error_type_name(e: &RemoteBuildError) -> &'static str {
    match e {
        RemoteBuildError::BuildFailed { .. } => "build_failed",
        RemoteBuildError::TestFailed { .. } => "test_failed",
        RemoteBuildError::Timeout(_) => "timeout",
        RemoteBuildError::SyncFlushFailed { .. } => "sync_flush_failed",
        RemoteBuildError::RemoteExecFailed { .. } => "remote_exec_failed",
        RemoteBuildError::InvalidConfig { .. } => "invalid_config",
        RemoteBuildError::ConfigNotFound { .. } => "config_not_found",
        RemoteBuildError::LogFileCreationFailed { .. } => "log_file_creation_failed",
        RemoteBuildError::LogWriteFailed { .. } => "log_write_failed",
        RemoteBuildError::WorkspacePathNotConfigured { .. } => "workspace_not_configured",
        RemoteBuildError::ProfileNotFound { .. } => "profile_not_found",
        RemoteBuildError::IoError(_) => "io_error",
        RemoteBuildError::TomlError(_) => "toml_error",
        RemoteBuildError::MutagenError(_) => "mutagen_error",
        RemoteBuildError::RemoteExecError(_) => "remote_exec_error",
        RemoteBuildError::Other(_) => "other",
    }
}

#[allow(clippy::disallowed_methods)]
async fn run_command(args: &Args) -> Result<(), RemoteBuildError> {
    match &args.command {
        Command::Build {
            timeout,
            extra_args: _,
        } => {
            let config = load_config(args)?;
            let host = create_remote_host(args)?;
            let workspace = get_workspace_path(args)?;

            // Create executor (mock or real - for now we only support mock in CLI)
            // Real SSH executor would be created here in production
            let executor: Box<dyn ah_remote_exec::RemoteExecutor> = if args.mock {
                let mut mock = MockRemoteExecutor::new(&host.host, &host.username);
                mock.set_default_response(ScriptedResponse::success(
                    "Build completed successfully",
                ));
                Box::new(mock)
            } else {
                // For now, error out - full SSH support would require async executor creation
                return Err(RemoteBuildError::invalid_config(
                    "Direct SSH execution not yet implemented in CLI. Use --mock for testing.",
                ));
            };

            let remote_build = RemoteBuild::without_sync(executor, host, workspace, config);

            if !args.json {
                println!("Starting build on {}...", remote_build.remote_host().host);
            }

            let result = remote_build.build(Duration::from_secs(*timeout)).await?;

            if args.json {
                println!("{}", serde_json::to_string_pretty(&result).unwrap());
            } else if result.is_success() {
                println!("Build succeeded in {:?}", result.duration);
                println!("Log: {}", result.log_path.display());
            } else {
                println!("Build failed with exit code {}", result.exit_code);
                println!(
                    "Log: {} ({} bytes)",
                    result.log_path.display(),
                    result.log_file_size().unwrap_or(0)
                );
                if !result.stderr.is_empty() {
                    println!("\nStderr (last 10 lines):");
                    let lines: Vec<_> = result.stderr_lines().collect();
                    for line in lines.iter().rev().take(10).rev() {
                        println!("  {}", line);
                    }
                }
            }
        }

        Command::Test {
            timeout,
            name,
            extra_args: _,
        } => {
            let config = load_config(args)?;
            let host = create_remote_host(args)?;
            let workspace = get_workspace_path(args)?;

            let executor: Box<dyn ah_remote_exec::RemoteExecutor> = if args.mock {
                let mut mock = MockRemoteExecutor::new(&host.host, &host.username);
                mock.set_default_response(ScriptedResponse::success(
                    "running 10 tests\ntest result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
                ));
                Box::new(mock)
            } else {
                return Err(RemoteBuildError::invalid_config(
                    "Direct SSH execution not yet implemented in CLI. Use --mock for testing.",
                ));
            };

            let remote_build = RemoteBuild::without_sync(executor, host, workspace, config);

            let test_desc = name.as_deref().unwrap_or("all tests");
            if !args.json {
                println!(
                    "Running {} on {}...",
                    test_desc,
                    remote_build.remote_host().host
                );
            }

            let result = remote_build.test(name.as_deref(), Duration::from_secs(*timeout)).await?;

            if args.json {
                println!("{}", serde_json::to_string_pretty(&result).unwrap());
            } else if result.is_success() {
                println!("Tests passed in {:?}", result.duration);
                if let (Some(passed), Some(failed)) = (result.tests_passed, result.tests_failed) {
                    println!("Results: {} passed, {} failed", passed, failed);
                }
                println!("Log: {}", result.log_path.display());
            } else {
                println!("Tests failed with exit code {}", result.exit_code);
                println!(
                    "Log: {} ({} bytes)",
                    result.log_path.display(),
                    result.log_file_size().unwrap_or(0)
                );
            }
        }

        Command::Profile { os } => {
            let config = load_config(args)?;
            let os_enum = parse_os(os)?;
            let profile = config.profile_for_os(os_enum);

            if args.json {
                println!("{}", serde_json::to_string_pretty(&profile).unwrap());
            } else {
                println!("Build profile for {}:", os);
                println!("  Build command: {}", profile.build_command);
                println!("  Test command: {}", profile.test_command);
                if !profile.env.is_empty() {
                    println!("  Environment:");
                    for (key, value) in &profile.env {
                        println!("    {}={}", key, value);
                    }
                }
            }
        }

        Command::GenerateConfig { output } => {
            let config = RemoteBuildConfig::default();
            let toml_content = toml::to_string_pretty(&config).map_err(|e| {
                RemoteBuildError::invalid_config(format!("Failed to serialize config: {}", e))
            })?;

            std::fs::write(output, &toml_content)?;

            if args.json {
                println!(
                    r#"{{"status": "generated", "path": "{}"}}"#,
                    output.display()
                );
            } else {
                println!("Generated config file: {}", output.display());
            }
        }
    }

    Ok(())
}
