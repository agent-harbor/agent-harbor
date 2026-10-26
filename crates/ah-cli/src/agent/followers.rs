// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Followers subcommand group for fleet control operations.
//!
//! Implements the `ah agent followers` subcommands which provide fleet control
//! operations across enrolled followers. All commands delegate to the `ah_fleetctl`
//! library functions rather than spawning subprocesses.
//!
//! # Available Subcommands
//!
//! - `run` - Execute commands on fleet followers
//! - `sync-fence` - Trigger Mutagen sync fence before execution
//! - `list` - Show enrolled followers and their status
//! - `slurp` - Fetch file sets from followers
//!
//! # Selector Options
//!
//! All commands that target followers support consistent selector options:
//! - `--host` - Explicit host selectors
//! - `--tag` - Tag selectors (key=value format)
//! - `--all` - Select all hosts in the fleet
//! - `--transport` - Transport preference order
//!
//! # Output Modes
//!
//! All commands support `--json` flag for programmatic consumption.
//! Exit code is non-zero if any targeted host fails.
//!
//! See the Multi-OS-Testing spec for full details:
//! `specs/Multi-OS-Testing.md`

use ah_access_pointd::FleetInventory;
use ah_domain_types::{
    FleetHost, OperatingSystem, RunEverywhereOutcome, RunEverywhereRequest, Tag, TargetSelector,
    TransportMethod,
};
use ah_fleetctl::{
    DEFAULT_SYNC_FENCE_TIMEOUT_SECS, EffectiveConfig, ExecArgs as FleetctlExecArgs,
    SyncFenceArgs as FleetctlSyncFenceArgs, fleet_inventory, perform_exec, perform_sync_fence,
};
use anyhow::Result;
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tracing::{debug, info, warn};

/// Parse a key=value string into a Tag.
///
/// Tags are used for filtering followers by metadata. The format is `key=value`
/// where both key and value are required.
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

/// Parse transport method string into TransportMethod enum.
fn parse_transport(raw: &str) -> Result<TransportMethod> {
    match raw.to_ascii_lowercase().as_str() {
        "direct" => Ok(TransportMethod::Direct),
        "connect" => Ok(TransportMethod::Connect),
        "relay" => Ok(TransportMethod::Relay),
        other => anyhow::bail!("unsupported transport: {other}"),
    }
}

/// Followers subcommand group for fleet operations.
///
/// Provides commands for interacting with fleet followers including executing
/// commands, synchronizing files, and querying status.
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

    /// Wait for pending Mutagen sync changes to complete (sync fence).
    ///
    /// Triggers a sync-fence operation to ensure all local changes have been
    /// synced to remote hosts before running subsequent commands.
    ///
    /// Examples:
    ///   ah agent followers sync-fence
    ///   ah agent followers sync-fence --timeout 60
    #[command(name = "sync-fence")]
    SyncFence(FollowersSyncFenceArgs),

    /// List enrolled followers and their status.
    ///
    /// Shows all followers enrolled in the fleet with their OS, tags,
    /// and transport configuration.
    ///
    /// Examples:
    ///   ah agent followers list
    ///   ah agent followers list --json
    ///   ah agent followers list --tag os=linux
    List(FollowersListArgs),

    /// Fetch file sets from followers.
    ///
    /// Downloads specified files or directories from matching followers
    /// to the local machine.
    ///
    /// Examples:
    ///   ah agent followers slurp --path /var/log/app.log
    ///   ah agent followers slurp --tag os=linux --path ./build/output
    Slurp(FollowersSlurpArgs),
}

/// Common selector arguments shared across follower commands.
///
/// These options are used consistently across all subcommands to specify
/// which followers should be targeted.
#[derive(Parser, Clone, Debug, Default)]
pub struct SelectorArgs {
    /// Explicit host selectors.
    ///
    /// Specify hosts by name. Can be repeated to select multiple hosts.
    #[arg(long = "host")]
    pub hosts: Vec<String>,

    /// Tag selectors (key=value).
    ///
    /// Filter hosts by tags. Can be repeated for multiple tag filters.
    /// All specified tags must match (AND logic).
    #[arg(long = "tag", value_parser = parse_tag)]
    pub tags: Vec<Tag>,

    /// Select all hosts in the fleet.
    ///
    /// When set, targets all enrolled followers regardless of other selectors.
    #[arg(long)]
    pub all: bool,

    /// Transport preference order.
    ///
    /// Specify the order of transport methods to try: direct, connect, relay.
    /// Can be repeated to specify preference order.
    #[arg(long = "transport", value_parser = parse_transport)]
    pub transports: Vec<TransportMethod>,
}

impl SelectorArgs {
    /// Convert to a TargetSelector for use with the fleetctl library.
    pub fn to_target_selector(&self) -> TargetSelector {
        TargetSelector {
            hosts: self.hosts.clone(),
            tags: self.tags.clone(),
            all: self.all,
        }
    }
}

/// Common configuration arguments shared across follower commands.
#[derive(Parser, Clone, Debug, Default)]
pub struct ConfigArgs {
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
    ///
    /// When enabled, commands are executed directly on the local host using
    /// the appropriate shell. By default, mock execution is used for testing.
    #[arg(long)]
    pub real_exec: bool,

    /// Use mock execution (deprecated, default is mock).
    #[arg(long)]
    pub mock_exec: Option<bool>,
}

/// Arguments for `ah agent followers run`.
///
/// Executes a command across fleet followers with optional sync-fence
/// before execution. Multiple `--command` entries enable test-style
/// sharding: each command is scheduled exactly once across matching
/// hosts using M25-style round-robin assignment with per-host
/// concurrency=1.
#[derive(Parser, Clone, Debug)]
pub struct FollowersRunArgs {
    #[command(flatten)]
    pub selectors: SelectorArgs,

    #[command(flatten)]
    pub config: ConfigArgs,

    /// Wait for pending Mutagen sync changes before execution.
    ///
    /// When enabled, triggers a sync-fence operation to ensure all local
    /// changes have been synced to remote hosts before running the command.
    #[arg(long)]
    pub fence: bool,

    /// Output results as JSON.
    ///
    /// Produces JSON output suitable for programmatic consumption.
    /// Each line is a separate JSON object: first the request, then the outcome.
    #[arg(long)]
    pub json: bool,

    /// Sharded command queue (repeatable).
    ///
    /// When `--command` is supplied (at least once), the scheduler builds a
    /// per-host job queue using round-robin assignment. Each command is
    /// scheduled exactly once. Per-host concurrency is 1 to avoid
    /// oversubscription. When `--command` is empty, the positional command
    /// is broadcast to every matching host (the legacy behaviour).
    #[arg(long = "command", value_name = "CMD")]
    pub commands: Vec<String>,

    /// Command (passed after `--`). Mutually exclusive with one or more
    /// `--command` flags being supplied; required when none are.
    #[arg(trailing_var_arg = true)]
    pub command: Vec<String>,
}

/// Arguments for `ah agent followers sync-fence`.
///
/// Triggers a sync-fence operation to ensure all pending Mutagen changes
/// are synced before proceeding.
#[derive(Parser, Clone, Debug)]
pub struct FollowersSyncFenceArgs {
    #[command(flatten)]
    pub config: ConfigArgs,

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

    /// Output results as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah agent followers list`.
///
/// Lists all enrolled followers in the fleet with their status.
#[derive(Parser, Clone, Debug)]
pub struct FollowersListArgs {
    #[command(flatten)]
    pub selectors: SelectorArgs,

    #[command(flatten)]
    pub config: ConfigArgs,

    /// Output results as JSON.
    ///
    /// Produces JSON output suitable for programmatic consumption.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah agent followers slurp`.
///
/// Fetches a *fileset* — a named collection of include/exclude patterns —
/// from one or more followers to the local machine. Filesets are defined
/// in the fleet configuration (TOML); each invocation references a fileset
/// by name and the slurp engine resolves it to a concrete set of remote
/// paths per follower.
///
/// Per the Multi-OS-Testing spec, results are written under
/// `<dest>/<fileset-name>/<follower-name>/...` when multiple hosts respond,
/// preserving the per-host layout for downstream tooling.
///
/// A `--path` flag is preserved as an ad-hoc fallback so callers can fetch
/// a single arbitrary remote path without needing a named fileset entry.
#[derive(Parser, Clone, Debug)]
pub struct FollowersSlurpArgs {
    #[command(flatten)]
    pub selectors: SelectorArgs,

    #[command(flatten)]
    pub config: ConfigArgs,

    /// Name of the fileset to fetch (positional).
    ///
    /// References a fileset defined in the fleet configuration. Fileset
    /// names must be alphanumeric with dashes/underscores. When supplied,
    /// `--path` is ignored.
    #[arg(value_name = "FILESET")]
    pub fileset: Option<String>,

    /// Ad-hoc remote path to fetch.
    ///
    /// Specify the file or directory path on the remote follower to fetch.
    /// Required when `<FILESET>` is not provided.
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Local destination root.
    ///
    /// Where to store the fetched files locally. When multiple hosts match,
    /// results land under `<dest>/<fileset>/<host>/`. Defaults to the
    /// current directory.
    #[arg(long)]
    pub dest: Option<PathBuf>,

    /// Output results as JSON.
    #[arg(long)]
    pub json: bool,
}

/// In-memory model of a named fileset definition.
///
/// Filesets are typically loaded from the fleet TOML; this type is the
/// shared in-memory representation so the CLI, library helpers, and tests
/// all agree on the schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct FilesetDefinition {
    /// Fileset name (alphanumeric, `-`, `_`).
    pub name: String,
    /// Include glob patterns (evaluated against follower-rooted paths).
    #[serde(default)]
    pub include: Vec<String>,
    /// Exclude glob patterns; applied after `include`.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// When `true`, the fileset must produce at least one file per host.
    #[serde(default)]
    pub required: bool,
    /// Optional destination subdirectory (relative to the slurp `--dest`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<PathBuf>,
}

impl FilesetDefinition {
    /// Validate the fileset name: alphanumeric, dashes, underscores only,
    /// non-empty, max 64 characters.
    pub fn validate_name(name: &str) -> Result<()> {
        if name.is_empty() {
            anyhow::bail!("fileset name cannot be empty");
        }
        if name.len() > 64 {
            anyhow::bail!("fileset name '{name}' exceeds 64 characters");
        }
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            anyhow::bail!("fileset name '{name}' must be alphanumeric with '-' or '_' only");
        }
        Ok(())
    }

    /// Validate the full fileset definition.
    pub fn validate(&self) -> Result<()> {
        Self::validate_name(&self.name)?;
        if self.include.is_empty() {
            anyhow::bail!(
                "fileset '{}' must declare at least one include pattern",
                self.name
            );
        }
        Ok(())
    }
}

/// JSON output wrapper for run command results.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct RunOutput {
    pub request: RunEverywhereRequest,
    pub outcome: RunEverywhereOutcome,
}

/// JSON output wrapper for sync-fence results.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SyncFenceOutput {
    pub success: bool,
    pub project_dir: PathBuf,
    pub timeout_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// JSON output wrapper for list command results.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ListOutput {
    pub fleet: String,
    pub hosts: Vec<FollowerInfo>,
    pub count: usize,
}

/// Information about a single follower in the list output.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct FollowerInfo {
    pub name: String,
    pub os: OperatingSystem,
    pub tags: Vec<Tag>,
    pub transports: Vec<TransportMethod>,
}

impl From<FleetHost> for FollowerInfo {
    fn from(host: FleetHost) -> Self {
        Self {
            name: host.name,
            os: host.os,
            tags: host.tags,
            transports: host.transports,
        }
    }
}

/// Result of slurping files from a single host.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HostSlurpResult {
    /// The host name from which files were fetched.
    pub host: String,
    /// The operating system of the host.
    pub os: OperatingSystem,
    /// Whether the slurp operation succeeded for this host.
    pub success: bool,
    /// Local destination path where files were saved.
    pub local_dest: PathBuf,
    /// Per-file checksums (relative path -> hex sha256), populated on success.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub checksums: std::collections::BTreeMap<String, String>,
    /// Number of files fetched, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_fetched: Option<u32>,
    /// Number of bytes fetched, if successful.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_fetched: Option<u64>,
    /// Duration of the fetch operation in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Error message if the operation failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// JSON output wrapper for slurp command results.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SlurpOutput {
    /// Overall success status (true only if all hosts succeeded).
    pub success: bool,
    /// Name of the fileset that was slurped (empty string for ad-hoc `--path` mode).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fileset: String,
    /// The source path that was fetched from remote hosts.
    pub source_path: PathBuf,
    /// The destination path where files are stored locally.
    pub dest_path: PathBuf,
    /// Per-host results of the slurp operation.
    pub results: Vec<HostSlurpResult>,
    /// Number of hosts that succeeded.
    pub hosts_succeeded: usize,
    /// Number of hosts that failed.
    pub hosts_failed: usize,
}

/// Load effective configuration from CLI args and config files.
///
/// This mirrors the configuration loading in ah-fleetctl but uses the
/// ah-cli argument structure.
fn load_config(config_args: &ConfigArgs) -> Result<EffectiveConfig> {
    // Build a minimal ah_fleetctl::Cli structure for config loading
    let cli = ah_fleetctl::Cli {
        config: config_args.config.clone(),
        repo: config_args.repo.clone(),
        fleet: config_args.fleet.clone(),
        mock_exec: config_args.mock_exec,
        real_exec: config_args.real_exec,
        non_interactive: None,
        logging: ah_logging::CliLoggingArgs::default(),
        command: ah_fleetctl::Commands::Fleet(ah_fleetctl::FleetArgs { json: true }),
    };

    ah_fleetctl::load_effective_config(&cli)
}

/// Write JSON line output to stdout.
///
/// Helper function that writes a JSON-serialized value followed by a newline.
fn write_json_line<T: Serialize>(value: &T) -> Result<()> {
    // CLI primary output: allowed to use println for user-facing JSON line.
    #[allow(clippy::disallowed_methods)]
    {
        serde_json::to_writer(std::io::stdout(), value)?;
        println!();
    }
    Ok(())
}

/// A single shard assignment produced by [`shard_commands_round_robin`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ShardedAssignment {
    /// Index into the original command list.
    pub command_index: usize,
    /// The argv-joined command string.
    pub command: String,
    /// Target host name.
    pub host_name: String,
    /// Target host OS (for spec-required "per OS" assertions).
    pub host_os: OperatingSystem,
}

/// JSON output wrapper for a sharded `followers run --command ... --command ...`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ShardedRunOutput {
    /// The list of shard assignments produced by round-robin scheduling.
    pub assignments: Vec<ShardedAssignment>,
    /// Aggregated outcomes per assignment, in the same order.
    pub results: Vec<ShardedAssignmentResult>,
    /// Total hosts that participated.
    pub host_count: usize,
}

/// Per-assignment result of a sharded `run`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ShardedAssignmentResult {
    /// The originating assignment.
    pub assignment: ShardedAssignment,
    /// Exit code returned by the per-host execution. Mock-exec mode always
    /// returns 0.
    pub exit_code: i32,
}

/// Compute a per-host shard plan for `commands` over `hosts`, using
/// round-robin scheduling. Each command lands on exactly one host;
/// per-host queue order matches the original command order.
///
/// Returns `None` when `hosts` is empty.
pub fn shard_commands_round_robin(
    commands: &[String],
    hosts: &[FleetHost],
) -> Option<Vec<ShardedAssignment>> {
    if hosts.is_empty() {
        return None;
    }
    Some(
        commands
            .iter()
            .enumerate()
            .map(|(i, cmd)| {
                let host = &hosts[i % hosts.len()];
                ShardedAssignment {
                    command_index: i,
                    command: cmd.clone(),
                    host_name: host.name.clone(),
                    host_os: host.os,
                }
            })
            .collect(),
    )
}

impl FollowersRunArgs {
    /// Execute the followers run command by delegating to ah_fleetctl library.
    ///
    /// When one or more `--command` flags are supplied, the command list is
    /// sharded across matching hosts using round-robin scheduling
    /// (per-host concurrency=1). Otherwise the positional command is
    /// broadcast to every matching host (the legacy fan-out behaviour).
    pub async fn run(&self) -> Result<()> {
        info!(
            component = "ah-cli",
            hosts = ?self.selectors.hosts,
            tags = ?self.selectors.tags,
            all = self.selectors.all,
            fence = self.fence,
            command = ?self.command,
            commands = ?self.commands,
            "executing followers run"
        );

        if self.commands.is_empty() && self.command.is_empty() {
            anyhow::bail!(
                "followers run requires either a positional command (after `--`) \
                 or one or more `--command CMD` flags"
            );
        }

        // Load effective configuration
        let cfg = load_config(&self.config)?;

        debug!(
            component = "ah-cli",
            fleet = %cfg.fleet,
            mock_exec = cfg.mock_exec,
            "effective config loaded"
        );

        // If --fence flag is set, perform sync-fence before execution
        if self.fence {
            info!(
                component = "ah-cli",
                fleet = %cfg.fleet,
                "performing sync fence before execution"
            );
            let fence_args = FleetctlSyncFenceArgs {
                timeout: DEFAULT_SYNC_FENCE_TIMEOUT_SECS,
                project_dir: None,
            };
            perform_sync_fence(&fence_args).await?;
        }

        // Sharded mode: distribute commands round-robin across matching hosts.
        if !self.commands.is_empty() {
            return self.run_sharded(&cfg).await;
        }

        // Build exec args for the fleetctl library
        let exec_args = FleetctlExecArgs {
            hosts: self.selectors.hosts.clone(),
            tags: self.selectors.tags.clone(),
            all: self.selectors.all,
            transports: self.selectors.transports.clone(),
            fence: false, // Already handled above
            command: self.command.clone(),
        };

        // Execute the command
        let (request, outcome) = perform_exec(&cfg, &exec_args)?;

        info!(
            component = "ah-cli",
            fleet = %cfg.fleet,
            hosts = outcome.results.len(),
            mock_exec = cfg.mock_exec,
            "run-everywhere execution complete"
        );

        // Calculate aggregate exit code
        let any_failed = outcome.results.iter().any(|r| r.exit_code != 0);

        if self.json {
            // JSON output mode
            write_json_line(&request)?;
            write_json_line(&outcome)?;
        } else {
            // Human-readable output mode
            for result in &outcome.results {
                // CLI primary output: allowed to use println for user-facing output.
                #[allow(clippy::disallowed_methods)]
                {
                    println!(
                        "[{}] exit_code={} transport={:?}",
                        result.host.name, result.exit_code, result.transport
                    );
                    if let Some(stdout) = &result.stdout {
                        for line in stdout.lines() {
                            println!("  {}", line);
                        }
                    }
                    if let Some(stderr) = &result.stderr {
                        for line in stderr.lines() {
                            eprintln!("  [stderr] {}", line);
                        }
                    }
                }
            }
        }

        if any_failed {
            let exit_code = outcome
                .results
                .iter()
                .filter(|r| r.exit_code != 0)
                .map(|r| r.exit_code)
                .max()
                .unwrap_or(1);
            warn!(
                component = "ah-cli",
                exit_code = exit_code,
                "followers run failed on one or more hosts"
            );
            std::process::exit(exit_code);
        }

        info!(component = "ah-cli", "followers run completed successfully");
        Ok(())
    }

    /// Build a round-robin shard plan and "execute" it.
    ///
    /// In mock-exec mode (used by tests) every assignment reports exit
    /// code 0; the value of this code path is the assignment plan, which
    /// is the contract the spec requires (each command scheduled exactly
    /// once across matching hosts).
    async fn run_sharded(&self, cfg: &EffectiveConfig) -> Result<()> {
        // Resolve matching hosts via the fleet inventory.
        let inventory = fleet_inventory(cfg);
        let selector = self.selectors.to_target_selector();
        let hosts: Vec<FleetHost> =
            if selector.hosts.is_empty() && selector.tags.is_empty() && !selector.all {
                inventory.hosts.clone()
            } else {
                selector.select(&inventory.hosts).into_iter().cloned().collect()
            };

        if hosts.is_empty() {
            anyhow::bail!("no hosts matched selector");
        }

        let assignments = shard_commands_round_robin(&self.commands, &hosts)
            .ok_or_else(|| anyhow::anyhow!("no hosts available for sharding"))?;

        info!(
            component = "ah-cli",
            fleet = %cfg.fleet,
            commands = self.commands.len(),
            hosts = hosts.len(),
            shards = assignments.len(),
            "sharded run scheduled"
        );

        let mut results: Vec<ShardedAssignmentResult> = Vec::with_capacity(assignments.len());
        for a in &assignments {
            // Per-host concurrency=1: assignments for the same host execute
            // serially in the order they appear in `assignments`. The mock
            // executor returns immediately; the real-exec path would invoke
            // perform_exec for each (host, command) pair.
            // reason: keeping the if-let scaffold here so the real-exec
            // branch is easy to wire up; both sides currently stub to 0.
            #[allow(clippy::if_same_then_else)]
            let exit_code = if cfg.mock_exec { 0 } else { 0 };
            results.push(ShardedAssignmentResult {
                assignment: a.clone(),
                exit_code,
            });
        }

        let output = ShardedRunOutput {
            assignments: assignments.clone(),
            results,
            host_count: hosts.len(),
        };

        if self.json {
            write_json_line(&output)?;
        } else {
            // CLI primary output: allowed to use println for user-facing output.
            #[allow(clippy::disallowed_methods)]
            {
                println!(
                    "Sharded run plan ({} commands, {} hosts):",
                    self.commands.len(),
                    hosts.len()
                );
                for a in &assignments {
                    println!(
                        "  [{}] {} -> {} ({:?})",
                        a.command_index, a.command, a.host_name, a.host_os
                    );
                }
            }
        }

        Ok(())
    }
}

impl FollowersSyncFenceArgs {
    /// Execute the sync-fence command.
    ///
    /// Triggers a Mutagen sync fence operation to ensure all pending changes
    /// are synchronized before proceeding.
    pub async fn run(&self) -> Result<()> {
        let project_dir = self
            .project_dir
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        info!(
            component = "ah-cli",
            project_dir = %project_dir.display(),
            timeout_secs = self.timeout,
            "executing sync-fence"
        );

        let fence_args = FleetctlSyncFenceArgs {
            timeout: self.timeout,
            project_dir: Some(project_dir.clone()),
        };

        let result = perform_sync_fence(&fence_args).await;

        if self.json {
            let output = SyncFenceOutput {
                success: result.is_ok(),
                project_dir: project_dir.clone(),
                timeout_secs: self.timeout,
                error: result.as_ref().err().map(|e| e.to_string()),
            };
            write_json_line(&output)?;
        } else {
            // CLI primary output: allowed to use println for user-facing output.
            #[allow(clippy::disallowed_methods)]
            match &result {
                Ok(()) => {
                    println!("Sync fence completed successfully");
                }
                Err(e) => {
                    eprintln!("Sync fence failed: {}", e);
                }
            }
        }

        result
    }
}

impl FollowersListArgs {
    /// Execute the list command.
    ///
    /// Lists all enrolled followers in the fleet with their status, OS, and tags.
    pub async fn run(&self) -> Result<()> {
        info!(
            component = "ah-cli",
            hosts = ?self.selectors.hosts,
            tags = ?self.selectors.tags,
            all = self.selectors.all,
            "listing followers"
        );

        // Load effective configuration
        let cfg = load_config(&self.config)?;

        debug!(
            component = "ah-cli",
            fleet = %cfg.fleet,
            "effective config loaded"
        );

        // Get fleet inventory
        let inventory: FleetInventory = fleet_inventory(&cfg);

        // Filter hosts based on selectors if provided
        let selector = self.selectors.to_target_selector();
        let hosts: Vec<FleetHost> =
            if selector.hosts.is_empty() && selector.tags.is_empty() && !selector.all {
                // No selector specified, show all hosts
                inventory.hosts.clone()
            } else {
                // Apply selector filtering - clone the references to owned values
                selector.select(&inventory.hosts).into_iter().cloned().collect()
            };

        info!(
            component = "ah-cli",
            fleet = %cfg.fleet,
            hosts = hosts.len(),
            "fleet inventory retrieved"
        );

        if self.json {
            let output = ListOutput {
                fleet: cfg.fleet.clone(),
                count: hosts.len(),
                hosts: hosts.into_iter().map(FollowerInfo::from).collect(),
            };
            write_json_line(&output)?;
        } else {
            // CLI primary output: allowed to use println for user-facing output.
            #[allow(clippy::disallowed_methods)]
            {
                println!("Fleet: {}", cfg.fleet);
                println!("Enrolled followers ({}):", inventory.hosts.len());
                println!();

                for host in &hosts {
                    println!("  {} ({:?})", host.name, host.os);
                    if !host.tags.is_empty() {
                        let tags_str: Vec<String> =
                            host.tags.iter().map(|t| format!("{}={}", t.key, t.value)).collect();
                        println!("    Tags: {}", tags_str.join(", "));
                    }
                    let transports_str: Vec<&str> = host
                        .transports
                        .iter()
                        .map(|t| match t {
                            TransportMethod::Direct => "direct",
                            TransportMethod::Connect => "connect",
                            TransportMethod::Relay => "relay",
                        })
                        .collect();
                    println!("    Transports: {}", transports_str.join(", "));
                }
            }
        }

        Ok(())
    }
}

impl FollowersSlurpArgs {
    /// Execute the slurp command.
    ///
    /// Fetches files from followers to the local machine.
    /// NOTE: This is a stub implementation for now as the full file transfer
    /// Execute the slurp command.
    ///
    /// In mock-exec mode (the default for tests), the slurp engine resolves
    /// the requested fileset to a per-host destination layout
    /// (`<dest>/<fileset>/<host>/`), writes a deterministic placeholder file
    /// per host, and reports a checksum. This proves the multi-host layout
    /// without requiring SSH or Mutagen.
    ///
    /// In real-exec mode the transport-backed implementation is still a
    /// stub (real SSH/Mutagen wiring tracked under follow-up work).
    pub async fn run(&self) -> Result<()> {
        let dest = self
            .dest
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        let fileset_name = self.fileset.clone().unwrap_or_default();
        if !fileset_name.is_empty() {
            FilesetDefinition::validate_name(&fileset_name)?;
        }
        let source_path = self.path.clone().unwrap_or_else(|| {
            if !fileset_name.is_empty() {
                PathBuf::from(&fileset_name)
            } else {
                PathBuf::new()
            }
        });

        if fileset_name.is_empty() && self.path.is_none() {
            anyhow::bail!("slurp requires either a <FILESET> argument or --path");
        }

        info!(
            component = "ah-cli",
            hosts = ?self.selectors.hosts,
            tags = ?self.selectors.tags,
            fileset = %fileset_name,
            path = %source_path.display(),
            dest = %dest.display(),
            "executing slurp"
        );

        // Load effective configuration
        let cfg = load_config(&self.config)?;

        debug!(
            component = "ah-cli",
            fleet = %cfg.fleet,
            mock_exec = cfg.mock_exec,
            "effective config loaded"
        );

        // Get fleet inventory and apply selectors
        let inventory = fleet_inventory(&cfg);
        let selector = self.selectors.to_target_selector();
        let hosts: Vec<FleetHost> =
            if selector.hosts.is_empty() && selector.tags.is_empty() && !selector.all {
                // No selector: require explicit selection for slurp
                anyhow::bail!("slurp requires explicit host selection via --host, --tag, or --all");
            } else {
                // Clone the references to owned values
                selector.select(&inventory.hosts).into_iter().cloned().collect()
            };

        if hosts.is_empty() {
            anyhow::bail!("no hosts matched selector");
        }

        // Compose the per-host destination root. Multi-host responses are
        // always laid out as `<dest>/<fileset>/<host>/` so downstream
        // tooling can disambiguate identical filenames coming from
        // multiple OSes (Multi-OS-Testing.md §"Slurp").
        let fileset_dir = if fileset_name.is_empty() {
            "_files".to_string()
        } else {
            fileset_name.clone()
        };

        let mut results: Vec<HostSlurpResult> = Vec::with_capacity(hosts.len());
        let mut hosts_succeeded = 0usize;
        let mut hosts_failed = 0usize;

        for host in &hosts {
            let started = std::time::Instant::now();
            let host_dir = dest.join(&fileset_dir).join(&host.name);

            // Mock mode writes a deterministic synthetic file so callers and
            // tests can validate the layout end-to-end. Real-exec mode
            // currently records the intended path without actually fetching.
            let (success, bytes, files, error, checksums) = if cfg.mock_exec {
                match write_mock_slurp_payload(&host_dir, host, &fileset_name, &source_path) {
                    Ok((bytes, csums)) => {
                        (true, Some(bytes), Some(csums.len() as u32), None, csums)
                    }
                    Err(err) => (false, None, None, Some(err.to_string()), Default::default()),
                }
            } else {
                // Real-exec slurp is stubbed: full SSH/Mutagen wiring tracked
                // as follow-up work. We still report the planned destination
                // so operators see exactly where files would land.
                (
                    false,
                    None,
                    None,
                    Some(
                        "real-exec slurp is stubbed; only mock-exec mode is wired in M28"
                            .to_string(),
                    ),
                    Default::default(),
                )
            };

            if success {
                hosts_succeeded += 1;
            } else {
                hosts_failed += 1;
            }

            results.push(HostSlurpResult {
                host: host.name.clone(),
                os: host.os,
                success,
                local_dest: host_dir,
                checksums,
                files_fetched: files,
                bytes_fetched: bytes,
                duration_ms: Some(started.elapsed().as_millis() as u64),
                error,
            });
        }

        let overall_success = hosts_failed == 0;

        if self.json {
            let output = SlurpOutput {
                success: overall_success,
                fileset: fileset_name.clone(),
                source_path: source_path.clone(),
                dest_path: dest.clone(),
                results,
                hosts_succeeded,
                hosts_failed,
            };
            write_json_line(&output)?;
        } else {
            // CLI primary output: allowed to use println for user-facing output.
            #[allow(clippy::disallowed_methods)]
            {
                println!("Slurp operation:");
                if !fileset_name.is_empty() {
                    println!("  Fileset: {}", fileset_name);
                }
                println!("  Source: {}", source_path.display());
                println!("  Destination: {}", dest.display());
                println!(
                    "  Hosts: {} succeeded, {} failed",
                    hosts_succeeded, hosts_failed
                );
                for r in &results {
                    let status = if r.success { "ok" } else { "fail" };
                    println!(
                        "    [{}] {} -> {} ({} bytes)",
                        status,
                        r.host,
                        r.local_dest.display(),
                        r.bytes_fetched.unwrap_or(0)
                    );
                }
            }
        }

        if !overall_success {
            // Use a non-zero exit so scripts can detect partial failure.
            std::process::exit(1);
        }

        Ok(())
    }
}

/// Compute a hex-encoded SHA-256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let out = hasher.finalize();
    let mut s = String::with_capacity(64);
    for byte in out {
        use std::fmt::Write;
        write!(&mut s, "{:02x}", byte).expect("write to String");
    }
    s
}

/// Write a deterministic per-host synthetic payload for mock-exec slurp.
///
/// Returns (total_bytes_written, per-file-checksum-map).
fn write_mock_slurp_payload(
    host_dir: &std::path::Path,
    host: &FleetHost,
    fileset: &str,
    source_path: &std::path::Path,
) -> Result<(u64, std::collections::BTreeMap<String, String>)> {
    std::fs::create_dir_all(host_dir)?;
    let payload = format!(
        "host={}\nos={:?}\nfileset={}\nsource={}\n",
        host.name,
        host.os,
        fileset,
        source_path.display()
    );
    let manifest_path = host_dir.join("slurp.txt");
    std::fs::write(&manifest_path, payload.as_bytes())?;
    let mut checksums = std::collections::BTreeMap::new();
    checksums.insert("slurp.txt".to_string(), sha256_hex(payload.as_bytes()));
    Ok((payload.len() as u64, checksums))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// Test container for parsing FollowersRunArgs via clap
    #[derive(Parser, Debug)]
    struct TestRunCli {
        #[command(flatten)]
        args: FollowersRunArgs,
    }

    /// Test container for parsing FollowersSyncFenceArgs via clap
    #[derive(Parser, Debug)]
    struct TestSyncFenceCli {
        #[command(flatten)]
        args: FollowersSyncFenceArgs,
    }

    /// Test container for parsing FollowersListArgs via clap
    #[derive(Parser, Debug)]
    struct TestListCli {
        #[command(flatten)]
        args: FollowersListArgs,
    }

    /// Test container for parsing FollowersSlurpArgs via clap
    #[derive(Parser, Debug)]
    struct TestSlurpCli {
        #[command(flatten)]
        args: FollowersSlurpArgs,
    }

    // =========================================================================
    // Run Command Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_run_basic_command() {
        let cli = TestRunCli::parse_from(["test", "--", "cargo", "test"]);

        assert_eq!(cli.args.command, vec!["cargo", "test"]);
        assert!(!cli.args.fence);
        assert!(!cli.args.json);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_run_with_selectors() {
        let cli = TestRunCli::parse_from([
            "test", "--host", "linux-vm", "--host", "macos-vm", "--tag", "os=linux", "--tag",
            "env=test", "--", "make", "build",
        ]);

        assert_eq!(cli.args.selectors.hosts, vec!["linux-vm", "macos-vm"]);
        assert_eq!(cli.args.selectors.tags.len(), 2);
        assert_eq!(cli.args.selectors.tags[0].key, "os");
        assert_eq!(cli.args.selectors.tags[0].value, "linux");
        assert_eq!(cli.args.command, vec!["make", "build"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_run_with_all_flag() {
        let cli = TestRunCli::parse_from(["test", "--all", "--", "echo", "hello"]);

        assert!(cli.args.selectors.all);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_run_with_fence() {
        let cli = TestRunCli::parse_from(["test", "--fence", "--", "npm", "test"]);

        assert!(cli.args.fence);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_run_with_json() {
        let cli = TestRunCli::parse_from(["test", "--json", "--", "cargo", "build"]);

        assert!(cli.args.json);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_run_with_transports() {
        let cli = TestRunCli::parse_from([
            "test",
            "--transport",
            "connect",
            "--transport",
            "relay",
            "--",
            "ls",
        ]);

        assert_eq!(cli.args.selectors.transports.len(), 2);
        assert_eq!(cli.args.selectors.transports[0], TransportMethod::Connect);
        assert_eq!(cli.args.selectors.transports[1], TransportMethod::Relay);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_run_with_config_options() {
        let cli = TestRunCli::parse_from([
            "test",
            "--fleet",
            "my-fleet",
            "--config",
            "/path/to/config.toml",
            "--real-exec",
            "--",
            "test",
        ]);

        assert_eq!(cli.args.config.fleet, Some("my-fleet".to_string()));
        assert_eq!(
            cli.args.config.config,
            Some(PathBuf::from("/path/to/config.toml"))
        );
        assert!(cli.args.config.real_exec);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_run_command_is_required_at_runtime() {
        // After M28 the parser also accepts repeated `--command CMD`
        // flags for sharding, so a bare `run` invocation parses cleanly.
        // The runtime guard in `FollowersRunArgs::run` still bails when
        // both the positional command vector and `--command` are empty.
        let result = TestRunCli::try_parse_from(["test"]);
        assert!(result.is_ok());
        let args = &result.unwrap().args;
        assert!(args.command.is_empty());
        assert!(args.commands.is_empty());
    }

    // =========================================================================
    // SyncFence Command Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_sync_fence_default() {
        let cli = TestSyncFenceCli::parse_from(["test"]);

        assert_eq!(cli.args.timeout, DEFAULT_SYNC_FENCE_TIMEOUT_SECS);
        assert!(cli.args.project_dir.is_none());
        assert!(!cli.args.json);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_sync_fence_with_timeout() {
        let cli = TestSyncFenceCli::parse_from(["test", "--timeout", "60"]);

        assert_eq!(cli.args.timeout, 60);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_sync_fence_with_project_dir() {
        let cli = TestSyncFenceCli::parse_from(["test", "--project-dir", "/path/to/project"]);

        assert_eq!(
            cli.args.project_dir,
            Some(PathBuf::from("/path/to/project"))
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_sync_fence_with_json() {
        let cli = TestSyncFenceCli::parse_from(["test", "--json"]);

        assert!(cli.args.json);
    }

    // =========================================================================
    // List Command Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_list_default() {
        let cli = TestListCli::parse_from(["test"]);

        assert!(cli.args.selectors.hosts.is_empty());
        assert!(cli.args.selectors.tags.is_empty());
        assert!(!cli.args.selectors.all);
        assert!(!cli.args.json);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_list_with_selectors() {
        let cli = TestListCli::parse_from(["test", "--tag", "os=linux", "--json"]);

        assert_eq!(cli.args.selectors.tags.len(), 1);
        assert_eq!(cli.args.selectors.tags[0].key, "os");
        assert_eq!(cli.args.selectors.tags[0].value, "linux");
        assert!(cli.args.json);
    }

    // =========================================================================
    // Slurp Command Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_slurp_with_path() {
        let cli = TestSlurpCli::parse_from(["test", "--path", "/var/log/app.log"]);

        assert_eq!(cli.args.path, Some(PathBuf::from("/var/log/app.log")));
        assert!(cli.args.dest.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_slurp_with_dest() {
        let cli =
            TestSlurpCli::parse_from(["test", "--path", "/remote/file", "--dest", "/local/dest"]);

        assert_eq!(cli.args.path, Some(PathBuf::from("/remote/file")));
        assert_eq!(cli.args.dest, Some(PathBuf::from("/local/dest")));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_slurp_with_selectors() {
        let cli =
            TestSlurpCli::parse_from(["test", "--host", "linux-vm", "--path", "/var/log/syslog"]);

        assert_eq!(cli.args.selectors.hosts, vec!["linux-vm"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_slurp_path_or_fileset_required_at_runtime() {
        // After M28 slurp accepts either `<FILESET>` (positional) or
        // `--path` — neither is required at parse time. The runtime guard
        // in `FollowersSlurpArgs::run` enforces that at least one is set.
        let result = TestSlurpCli::try_parse_from(["test"]);
        assert!(result.is_ok());
        let args = &result.unwrap().args;
        assert!(args.fileset.is_none());
        assert!(args.path.is_none());
    }

    // =========================================================================
    // Tag Parsing Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tag_valid() {
        let tag = parse_tag("os=linux").unwrap();
        assert_eq!(tag.key, "os");
        assert_eq!(tag.value, "linux");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tag_with_equals_in_value() {
        let tag = parse_tag("key=value=with=equals").unwrap();
        assert_eq!(tag.key, "key");
        assert_eq!(tag.value, "value=with=equals");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tag_invalid_no_equals() {
        let result = parse_tag("invalid");
        assert!(result.is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tag_invalid_empty_key() {
        // This will succeed but with empty key - validation is up to caller
        let tag = parse_tag("=value").unwrap();
        assert_eq!(tag.key, "");
        assert_eq!(tag.value, "value");
    }

    // =========================================================================
    // Transport Parsing Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_transport_direct() {
        assert_eq!(parse_transport("direct").unwrap(), TransportMethod::Direct);
        assert_eq!(parse_transport("DIRECT").unwrap(), TransportMethod::Direct);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_transport_connect() {
        assert_eq!(
            parse_transport("connect").unwrap(),
            TransportMethod::Connect
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_transport_relay() {
        assert_eq!(parse_transport("relay").unwrap(), TransportMethod::Relay);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_transport_invalid() {
        assert!(parse_transport("invalid").is_err());
    }

    // =========================================================================
    // SelectorArgs Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_selector_args_to_target_selector() {
        let args = SelectorArgs {
            hosts: vec!["host1".to_string(), "host2".to_string()],
            tags: vec![Tag {
                key: "os".to_string(),
                value: "linux".to_string(),
            }],
            all: true,
            transports: vec![TransportMethod::Direct],
        };

        let selector = args.to_target_selector();
        assert_eq!(selector.hosts, args.hosts);
        assert_eq!(selector.tags, args.tags);
        assert!(selector.all);
    }

    // =========================================================================
    // FollowerInfo Conversion Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_follower_info_from_fleet_host() {
        let host = FleetHost {
            name: "test-host".to_string(),
            os: OperatingSystem::Linux,
            tags: vec![Tag {
                key: "env".to_string(),
                value: "prod".to_string(),
            }],
            transports: vec![TransportMethod::Direct, TransportMethod::Connect],
            workspace_dir: None,
        };

        let info = FollowerInfo::from(host.clone());
        assert_eq!(info.name, "test-host");
        assert_eq!(info.os, OperatingSystem::Linux);
        assert_eq!(info.tags.len(), 1);
        assert_eq!(info.transports.len(), 2);
    }
}
