// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Library backing the `ah-fleetctl` CLI.
//! Provides config loading with proper precedence, helpers to construct
//! run-everywhere envelopes, and deterministic mock execution wiring.

use ah_access_pointd::{FleetInventory, hosts_from_followers, inventory_snapshot};
use ah_config_types::fleetctl::{FleetCtlConfig, FleetFollowers, FollowerConfig};
use ah_connectivity::{PathSelector, QuicClientParams, RealQuicBridge, VecEventSink};
use ah_domain_types::{
    FenceMetadata, OperatingSystem, PathMetadata, RunEverywhereOutcome, RunEverywhereRequest,
    TargetSelector, TransportMethod,
};
use ah_followerd::{EnrollmentRecord, execute_mock, host_from_config, parse_tag, stub_fence};
use ah_logging::CliLoggingArgs;
use ah_mutagen_sync::{MutagenConfig, MutagenProject};
use ah_process_output::ReliableOutput;
use ah_ssh_bridge::SshTarget;
use anyhow::Result;
use clap::builder::BoolishValueParser;
use clap::{Parser, Subcommand};
use config_core::merge;
use rustls::{RootCertStore, pki_types::CertificateDer};
use rustls_pemfile::certs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::BufReader;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// CLI surface shared by the bin and integration tests.
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
pub struct Cli {
    /// Additional configuration file to load (applies just below CLI flags)
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Optional repo root to resolve repo-scoped configs.
    #[arg(long)]
    pub repo: Option<PathBuf>,

    /// Select fleet (overrides config default).
    #[arg(long)]
    pub fleet: Option<String>,

    /// Toggle mock execution responses (deprecated, use --real-exec instead).
    #[arg(long, value_parser = BoolishValueParser::new())]
    pub mock_exec: Option<bool>,

    /// Enable real command execution instead of mock responses.
    ///
    /// When enabled, commands are executed directly on the local host using
    /// the appropriate shell. By default, mock execution is used for testing.
    #[arg(long)]
    pub real_exec: bool,

    /// Force non-interactive mode.
    #[arg(long, value_parser = BoolishValueParser::new())]
    pub non_interactive: Option<bool>,

    #[command(flatten)]
    pub logging: CliLoggingArgs,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Enroll a follower and emit enrollment JSON.
    Enroll(EnrollArgs),
    /// List fleet hosts resolved from configuration.
    Fleet(FleetArgs),
    /// Execute a mock run-everywhere request.
    Exec(ExecArgs),
    /// Wait for pending Mutagen sync changes to complete (sync fence).
    SyncFence(SyncFenceArgs),
}

#[derive(Parser, Debug)]
pub struct EnrollArgs {
    /// Name of the follower host.
    #[arg(long)]
    pub name: Option<String>,
    /// Host OS (linux|macos|windows).
    #[arg(long, value_parser = parse_os)]
    pub os: Option<OperatingSystem>,
    /// Tag filters (key=value).
    #[arg(long = "tag", value_parser = parse_tag)]
    pub tags: Vec<ah_domain_types::Tag>,
}

#[derive(Parser, Debug)]
pub struct FleetArgs {
    /// Output inventory as JSON lines (default: true).
    #[arg(long, default_value_t = true)]
    pub json: bool,
}

#[derive(Parser, Debug)]
pub struct ExecArgs {
    /// Explicit host selectors.
    #[arg(long = "host")]
    pub hosts: Vec<String>,
    /// Tag selectors (key=value).
    #[arg(long = "tag", value_parser = parse_tag)]
    pub tags: Vec<ah_domain_types::Tag>,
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
    /// Command (passed after `--`).
    #[arg(trailing_var_arg = true, required = true)]
    pub command: Vec<String>,
}

/// Default timeout for sync-fence operations (in seconds).
pub const DEFAULT_SYNC_FENCE_TIMEOUT_SECS: u64 = 120;

#[derive(Parser, Debug)]
pub struct SyncFenceArgs {
    /// Timeout in seconds for the sync-fence operation.
    ///
    /// The operation will fail if the sync does not complete within this time.
    #[arg(long, default_value_t = DEFAULT_SYNC_FENCE_TIMEOUT_SECS)]
    pub timeout: u64,

    /// Path to the project directory containing mutagen.yml.
    ///
    /// Defaults to the current working directory.
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
}

fn parse_os(raw: &str) -> Result<OperatingSystem> {
    match raw.to_ascii_lowercase().as_str() {
        "linux" => Ok(OperatingSystem::Linux),
        "macos" | "darwin" | "osx" => Ok(OperatingSystem::Macos),
        "windows" | "win" => Ok(OperatingSystem::Windows),
        other => anyhow::bail!("unsupported os {other}"),
    }
}

fn parse_transport(raw: &str) -> Result<TransportMethod> {
    match raw.to_ascii_lowercase().as_str() {
        "direct" => Ok(TransportMethod::Direct),
        "connect" => Ok(TransportMethod::Connect),
        "relay" => Ok(TransportMethod::Relay),
        other => anyhow::bail!("unsupported transport {other}"),
    }
}

#[derive(Debug, Deserialize)]
pub struct ConfigRoot {
    #[serde(default)]
    pub fleetctl: Option<FleetCtlConfig>,
    #[serde(default, rename = "fleet-followers")]
    pub fleet_followers: Vec<FleetFollowers>,
}

/// Effective configuration after precedence has been applied.
#[derive(Debug, Clone)]
pub struct EffectiveConfig {
    pub fleet: String,
    pub mock_exec: bool,
    pub non_interactive: bool,
    pub followers: Vec<FleetFollowers>,
}

impl EffectiveConfig {
    pub fn followers_for_fleet(&self) -> Vec<ah_domain_types::FleetHost> {
        hosts_from_followers(&self.fleet, &self.followers)
    }
}

/// Load configuration layers using config-core, honoring precedence rules and
/// avoiding Clap defaults for values that influence config.
pub fn load_effective_config(cli: &Cli) -> Result<EffectiveConfig> {
    let mut paths = config_core::paths::discover_paths(cli.repo.as_deref());
    paths.cli_config = cli.config.clone();

    // CLI override layer
    let mut cli_layer = serde_json::json!({});
    if let Some(mock) = cli.mock_exec {
        merge::insert_dotted(
            &mut cli_layer,
            "fleetctl.mock-exec",
            serde_json::json!(mock),
        );
    }
    if let Some(non_interactive) = cli.non_interactive {
        merge::insert_dotted(
            &mut cli_layer,
            "fleetctl.non-interactive",
            serde_json::json!(non_interactive),
        );
    }
    if let Some(fleet) = &cli.fleet {
        merge::insert_dotted(
            &mut cli_layer,
            "fleetctl.default-fleet",
            serde_json::json!(fleet),
        );
    }

    let resolved = config_core::load_all(&paths, Some(&cli_layer))?;
    let root: ConfigRoot = serde_json::from_value(resolved.json)?;

    let fleetctl = root.fleetctl.unwrap_or_default();
    let env_mock_exec = bool_env_override(&["AH_FLEETCTL__MOCK_EXEC", "AH_FLEETCTL_MOCK_EXEC"]);
    let env_non_interactive = bool_env_override(&[
        "AH_FLEETCTL__NON_INTERACTIVE",
        "AH_FLEETCTL_NON_INTERACTIVE",
    ]);
    let env_fleet =
        string_env_override(&["AH_FLEETCTL__DEFAULT_FLEET", "AH_FLEETCTL_DEFAULT_FLEET"]);

    // Determine execution mode:
    // - --real-exec flag takes precedence (sets mock_exec = false)
    // - Then --mock-exec flag
    // - Then env/config
    // - Default is mock mode (true)
    let mock_exec = if cli.real_exec {
        false
    } else {
        cli.mock_exec.or(env_mock_exec).or(fleetctl.mock_exec).unwrap_or(true)
    };
    let non_interactive = cli
        .non_interactive
        .or(env_non_interactive)
        .or(fleetctl.non_interactive)
        .unwrap_or(false);
    let fleet = cli
        .fleet
        .clone()
        .or(env_fleet)
        .or(fleetctl.default_fleet)
        .unwrap_or_else(|| "default".to_string());

    Ok(EffectiveConfig {
        fleet,
        mock_exec,
        non_interactive,
        followers: root.fleet_followers,
    })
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

/// Build a target selector from the exec args.
pub fn selector_from_args(args: &ExecArgs) -> TargetSelector {
    TargetSelector {
        hosts: args.hosts.clone(),
        tags: args.tags.clone(),
        all: args.all,
    }
}

fn load_roots_from_pem(path: &str) -> Result<RootCertStore> {
    let file = fs::File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut store = RootCertStore::empty();
    let parsed = certs(&mut reader).collect::<std::io::Result<Vec<CertificateDer<'static>>>>()?;
    let (added, ignored) = store.add_parsable_certificates(parsed);
    if added == 0 {
        warn!(path, "no certificates loaded for QUIC roots");
    } else if ignored > 0 {
        warn!(
            path,
            ignored, "ignored unparsable certificates while loading QUIC roots"
        );
    }
    Ok(store)
}

/// Execute a command locally on a single host.
///
/// This function spawns a shell process to execute the command using the
/// appropriate shell for the host's operating system:
/// - Linux/macOS: `bash -lc "<command>"`
/// - Windows: `powershell -NoProfile -Command "<command>"`
fn execute_real_on_host(
    host: &ah_domain_types::FleetHost,
    command: &[String],
) -> ah_domain_types::HostExecutionResult {
    let start = Instant::now();
    let joined = command.join(" ");

    let (shell, args): (&str, Vec<&str>) = match host.os {
        OperatingSystem::Windows => ("powershell", vec!["-NoProfile", "-Command", &joined]),
        OperatingSystem::Linux | OperatingSystem::Macos => ("bash", vec!["-lc", &joined]),
    };

    debug!(
        host = %host.name,
        shell = shell,
        command = %joined,
        workspace_dir = ?host.workspace_dir,
        "executing real command"
    );

    let mut cmd = Command::new(shell);
    cmd.args(&args).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.env("AH_FLEET_HOST_NAME", &host.name);
    cmd.env("AH_FLEET_HOST_OS", operating_system_env_value(host.os));
    if let Some(ref dir) = host.workspace_dir {
        cmd.current_dir(dir);
        cmd.env("AH_FLEET_WORKSPACE_DIR", dir);
    }
    let result = cmd.reliable_output();

    let elapsed = start.elapsed();

    match result {
        Ok(output) => {
            let exit_code = output.status.code().unwrap_or(-1);
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();

            info!(
                host = %host.name,
                exit_code = exit_code,
                elapsed_ms = elapsed.as_millis(),
                stdout_len = stdout.len(),
                stderr_len = stderr.len(),
                "real execution completed"
            );

            ah_domain_types::HostExecutionResult {
                host: ah_domain_types::HostRef {
                    name: host.name.clone(),
                    os: Some(host.os),
                },
                os: host.os,
                transport: TransportMethod::Direct,
                path: Some(PathMetadata {
                    method: TransportMethod::Direct,
                    relay: None,
                    rtt_ms: Some(elapsed.as_millis() as u64),
                }),
                exit_code,
                stdout: if stdout.is_empty() {
                    None
                } else {
                    Some(stdout)
                },
                stderr: if stderr.is_empty() {
                    None
                } else {
                    Some(stderr)
                },
                filesets: Vec::new(),
            }
        }
        Err(e) => {
            warn!(
                host = %host.name,
                error = %e,
                "failed to execute command"
            );

            ah_domain_types::HostExecutionResult {
                host: ah_domain_types::HostRef {
                    name: host.name.clone(),
                    os: Some(host.os),
                },
                os: host.os,
                transport: TransportMethod::Direct,
                path: None,
                exit_code: -1,
                stdout: None,
                stderr: Some(format!("failed to execute command: {}", e)),
                filesets: Vec::new(),
            }
        }
    }
}

fn operating_system_env_value(os: OperatingSystem) -> &'static str {
    match os {
        OperatingSystem::Linux => "linux",
        OperatingSystem::Macos => "macos",
        OperatingSystem::Windows => "windows",
    }
}

fn maybe_fix_path_metadata(transports: &[TransportMethod]) -> Option<PathMetadata> {
    let endpoint = std::env::var("AH_FLEETCTL_QUIC_ENDPOINT").ok()?;
    let roots_path = std::env::var("AH_FLEETCTL_QUIC_ROOT").ok()?;
    let server_name =
        std::env::var("AH_FLEETCTL_QUIC_SERVER_NAME").unwrap_or_else(|_| "ap.test".to_string());
    let addr: SocketAddr = endpoint.parse().ok()?;
    let roots = load_roots_from_pem(&roots_path).ok()?;

    let params = QuicClientParams::new(server_name, roots);
    let bridge = RealQuicBridge::new(
        vec![(TransportMethod::Direct, addr)],
        params,
        Duration::from_millis(250),
    )
    .ok()?;
    let sink = VecEventSink::default();
    let target = SshTarget {
        host: "connectivity-probe".into(),
        port: 22,
    };
    let mut selector = PathSelector::new(
        bridge,
        sink,
        target,
        transports.to_vec(),
        Duration::from_millis(250),
    );
    selector.establish().ok().map(|fix| PathMetadata {
        method: fix.method,
        relay: fix.relay,
        rtt_ms: Some(fix.rtt_ms),
    })
}

/// Execute the mock pipeline and return both request and response envelopes.
pub fn perform_exec(
    cfg: &EffectiveConfig,
    args: &ExecArgs,
) -> Result<(RunEverywhereRequest, RunEverywhereOutcome)> {
    let transports = if args.transports.is_empty() {
        TransportMethod::preference_order()
    } else {
        args.transports.clone()
    };

    let request = RunEverywhereRequest {
        selectors: selector_from_args(args),
        transport_preference: transports,
        filesets: Vec::new(),
    };

    let mut hosts = cfg.followers_for_fleet();
    // Ensure explicit host selectors always resolve to a host, even when the
    // config lacks predefined entries (keeps the mock path predictable).
    for name in &args.hosts {
        if !hosts.iter().any(|h| h.name == *name) {
            hosts.push(ah_domain_types::FleetHost {
                name: name.clone(),
                os: OperatingSystem::Linux,
                tags: Vec::new(),
                transports: TransportMethod::preference_order(),
                workspace_dir: None,
            });
        }
    }
    let leader = hosts
        .first()
        .map(|h| h.name.clone())
        .unwrap_or_else(|| format!("{}-leader", cfg.fleet));

    // Select which hosts match the selector
    let matched = request.selectors.select(&hosts);
    if matched.is_empty() {
        anyhow::bail!("no hosts matched selector");
    }

    // Execute commands on matched hosts (real or mock based on config)
    let results: Vec<_> = if cfg.mock_exec {
        // Mock execution path
        let runtime = ah_followerd::FollowerRuntime {
            mock_exec: true,
            non_interactive: cfg.non_interactive,
        };
        let (_, mock_results) = execute_mock(
            "fleetctl-session",
            &cfg.fleet,
            &leader,
            &request.selectors,
            &hosts,
            &args.command,
            &runtime,
        )?;
        let path_meta = maybe_fix_path_metadata(&request.transport_preference);
        mock_results
            .into_iter()
            .map(|mut r| {
                if let Some(meta) = &path_meta {
                    r.transport = meta.method;
                    r.path = Some(meta.clone());
                }
                r
            })
            .collect()
    } else {
        // Real execution path - execute commands on each matched host
        info!(
            hosts = matched.len(),
            command = %args.command.join(" "),
            "executing real commands on matched hosts"
        );
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(matched.len());
            for host in &matched {
                handles.push((
                    host.name.clone(),
                    scope.spawn(move || execute_real_on_host(host, &args.command)),
                ));
            }

            handles
                .into_iter()
                .map(|(host_name, handle)| {
                    handle.join().unwrap_or_else(|_| {
                        panic!("real execution worker panicked for host {host_name}")
                    })
                })
                .collect()
        })
    };

    // Build session metadata
    let session = ah_domain_types::SessionMetadata {
        id: "fleetctl-session".to_string(),
        fleet: cfg.fleet.clone(),
        leader,
        started_at: std::time::SystemTime::now().into(),
        completed_at: Some(std::time::SystemTime::now().into()),
    };
    let fence: FenceMetadata = stub_fence(&session);

    let outcome = RunEverywhereOutcome {
        session,
        fence: Some(fence),
        results,
    };

    Ok((request, outcome))
}

/// Generate a fleet inventory.
pub fn fleet_inventory(cfg: &EffectiveConfig) -> FleetInventory {
    inventory_snapshot(&cfg.fleet, &cfg.followers)
}

/// Produce an enrollment record for the first follower in the configured fleet.
///
/// In single-user mode (the default), enrollment uses the default tenant ID.
/// In multi-tenant mode, the org_id would be extracted from an enrollment
/// token (JWT) provided via the CLI or environment.
pub fn enrollment(cfg: &EffectiveConfig, enroll_args: &EnrollArgs) -> EnrollmentRecord {
    let mut follower = cfg
        .followers
        .iter()
        .find(|f| f.fleet == cfg.fleet)
        .and_then(|f| f.followers.first())
        .cloned()
        .unwrap_or_else(|| FollowerConfig {
            name: enroll_args.name.clone().unwrap_or_else(|| format!("{}-follower", cfg.fleet)),
            os: enroll_args.os,
            tags: enroll_args.tags.clone(),
            transports: TransportMethod::preference_order(),
            workspace_dir: None,
        });

    if let Some(name) = &enroll_args.name {
        follower.name = name.clone();
    }
    if enroll_args.os.is_some() {
        follower.os = enroll_args.os;
    }
    if !enroll_args.tags.is_empty() {
        follower.tags = enroll_args.tags.clone();
    }

    // TODO(M5): In multi-tenant mode, extract org_id from enrollment token (JWT)
    // For now, use the default tenant for single-user mode compatibility.
    ah_followerd::enroll_default_tenant(host_from_config(&follower))
}

/// Helper to print JSON lines while keeping logging separate.
pub fn write_json_line<T: Serialize>(value: &T) -> Result<()> {
    // CLI primary output: allowed to use println for user-facing JSON line.
    #[allow(clippy::disallowed_methods)]
    {
        serde_json::to_writer(std::io::stdout(), value)?;
        println!();
    }
    Ok(())
}

/// Perform a sync-fence operation to ensure all pending Mutagen changes are synced.
///
/// This function loads an existing Mutagen project from the specified directory
/// (or current directory if not specified) and flushes any pending changes.
///
/// # Arguments
///
/// * `args` - Sync fence arguments including timeout and optional project directory
///
/// # Returns
///
/// Returns `Ok(())` if the sync fence completed successfully, or an error if:
/// - The mutagen.yml configuration file is not found
/// - The Mutagen project is not running
/// - The flush operation times out
/// - The flush operation fails for any other reason
pub async fn perform_sync_fence(args: &SyncFenceArgs) -> Result<()> {
    let project_dir = args
        .project_dir
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let config_path = project_dir.join("mutagen.yml");

    info!(
        component = "ah-fleetctl",
        config_path = %config_path.display(),
        timeout_secs = args.timeout,
        "performing sync fence"
    );

    // Load the existing Mutagen project configuration
    let project =
        MutagenProject::from_existing_config(&config_path, &project_dir, MutagenConfig::default())
            .map_err(|e| anyhow::anyhow!("Failed to load Mutagen project: {}", e))?;

    // Check if the project is running
    if !project
        .is_running()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to check Mutagen status: {}", e))?
    {
        // Project is not running - this is not necessarily an error, just means
        // there's nothing to sync. Log a warning and return success.
        warn!(
            component = "ah-fleetctl",
            config_path = %config_path.display(),
            "Mutagen project is not running, nothing to flush"
        );
        return Ok(());
    }

    // Flush pending changes with the specified timeout
    let timeout = Duration::from_secs(args.timeout);
    project
        .flush(timeout)
        .await
        .map_err(|e| anyhow::anyhow!("Sync fence failed: {}", e))?;

    info!(
        component = "ah-fleetctl",
        config_path = %config_path.display(),
        "sync fence completed successfully"
    );

    Ok(())
}

/// Entrypoint used by the binary.
///
/// This is an async function that handles all CLI commands, including
/// sync-fence operations that require async execution.
pub async fn run_cli(cli: Cli) -> Result<()> {
    let cfg = load_effective_config(&cli)?;
    tracing::debug!(
        component = "ah-fleetctl",
        fleet = %cfg.fleet,
        mock_exec = cfg.mock_exec,
        non_interactive = cfg.non_interactive,
        "effective config loaded"
    );

    match &cli.command {
        Commands::Enroll(args) => {
            let record = enrollment(&cfg, args);
            info!(
                component = "ah-fleetctl",
                fleet = %cfg.fleet,
                host = %record.host.name,
                "enrollment envelope emitted"
            );
            write_json_line(&record)?;
        }
        Commands::Fleet(_args) => {
            let inventory = fleet_inventory(&cfg);
            info!(
                component = "ah-fleetctl",
                fleet = %inventory.fleet,
                hosts = inventory.hosts.len(),
                "fleet inventory emitted"
            );
            write_json_line(&inventory)?;
        }
        Commands::Exec(args) => {
            // If --fence flag is set, perform sync-fence before execution
            if args.fence {
                info!(
                    component = "ah-fleetctl",
                    fleet = %cfg.fleet,
                    "performing sync fence before execution"
                );
                let fence_args = SyncFenceArgs {
                    timeout: DEFAULT_SYNC_FENCE_TIMEOUT_SECS,
                    project_dir: None,
                };
                perform_sync_fence(&fence_args).await?;
            }

            let (request, outcome) = perform_exec(&cfg, args)?;
            info!(
                component = "ah-fleetctl",
                fleet = %cfg.fleet,
                hosts = outcome.results.len(),
                mock_exec = cfg.mock_exec,
                "run-everywhere mock execution complete"
            );
            write_json_line(&request)?;
            write_json_line(&outcome)?;
        }
        Commands::SyncFence(args) => {
            perform_sync_fence(args).await?;
            info!(
                component = "ah-fleetctl",
                fleet = %cfg.fleet,
                "sync fence operation completed"
            );
        }
    }

    Ok(())
}
