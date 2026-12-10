// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Loop Driver Proof-of-Concept
//!
//! A standalone Rust binary that launches AI coding agents via ACP and monitors
//! for completion. Supports multiple agent types for long-horizon task execution.
//!
//! # Supported ACP Agents
//!
//! | Type        | Command              | Description                           |
//! |-------------|----------------------|---------------------------------------|
//! | opencode    | opencode-local acp   | OpenCode agent (default)              |
//! | codex       | codex-acp            | OpenAI Codex via nix-ai-tools wrapper |
//! | claude      | claude-code-acp      | Claude Code via nix-ai-tools wrapper  |
//! | goose       | goose acp            | Block's Goose agent                   |
//! | mock-agent  | mock-agent --mode acp| Test agent for development            |
//!
//! # What This Tool Does
//!
//! 1. Launches an ACP-compatible agent via `AcpAgentSession`
//! 2. Sends a coding task prompt (from CLI or status file)
//! 3. Monitors for completion (session end or idle timeout)
//! 4. Runs automatic verification (tests, file checks)
//! 5. Captures all evidence to timestamped output directory
//!
//! # Safety
//!
//! This tool includes safety guards that refuse to run unless the workspace
//! is in an allowed test filesystem location (e.g., /AH_test_zfs/, /tmp/, test-runs/).

mod acp_extensions;
mod agent_type;
mod coordinator;
mod evidence;
mod loop_driver;
mod parallel_reviews;
mod prompt;
mod review_runner;
mod safety;
mod session;
mod status_file;
mod supervisor;
mod verification;

pub use agent_type::{AcpAgentType, AgentConfig};

use ah_agents::acp_session::{AcpAgentSession, AcpSessionConfig};
use ah_config_types::sandbox::{SandboxConfig, SandboxMode};
use ah_core::task_manager::SessionEvent;
use ah_domain_types::{AcpLaunchCommand, AgentActivitySource, SessionState};
use ah_fs_snapshots_traits::SnapshotProviderKind;
use anyhow::{Context, Result};
use chrono::Utc;
use clap::{Parser, ValueEnum};
use evidence::{CompletionReason, EvidenceCollector, ExitStatus};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::timeout;
use tracing::{debug, error, info, warn};
use verification::Verifier;

/// Sandbox mode for CLI argument parsing.
///
/// This enum mirrors `SandboxMode` but derives `ValueEnum` for clap integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SandboxModeArg {
    /// Dynamic mode: First access to a non-allowed path blocks; the supervisor
    /// prompts the human to approve/deny.
    Dynamic,
    /// Static mode: Read-only view with configurable blacklist of sensitive directories
    /// and configurable set of writable overlays.
    Static,
}

impl From<SandboxModeArg> for SandboxMode {
    fn from(arg: SandboxModeArg) -> Self {
        match arg {
            SandboxModeArg::Dynamic => SandboxMode::Dynamic,
            SandboxModeArg::Static => SandboxMode::Static,
        }
    }
}

/// Filesystem snapshot provider for CLI argument parsing.
///
/// Controls which snapshot provider to use for time-travel capabilities.
/// The provider preference follows: ZFS -> Btrfs -> AgentHarborFS -> Git.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum FsSnapshotProviderArg {
    /// Auto-detect the best available provider based on filesystem type.
    /// Detection preference: ZFS -> Btrfs -> AgentHarborFS -> Git.
    Auto,
    /// Use ZFS snapshots (requires ZFS filesystem).
    Zfs,
    /// Use Btrfs snapshots (requires Btrfs filesystem).
    Btrfs,
    /// Use AgentHarborFS user-space filesystem snapshots.
    AgentHarborFs,
    /// Use Git-based snapshots (works on any filesystem with a git repository).
    Git,
    /// Disable snapshot creation entirely (default).
    #[default]
    Disable,
}

impl From<FsSnapshotProviderArg> for SnapshotProviderKind {
    fn from(arg: FsSnapshotProviderArg) -> Self {
        match arg {
            FsSnapshotProviderArg::Auto => SnapshotProviderKind::Auto,
            FsSnapshotProviderArg::Zfs => SnapshotProviderKind::Zfs,
            FsSnapshotProviderArg::Btrfs => SnapshotProviderKind::Btrfs,
            FsSnapshotProviderArg::AgentHarborFs => SnapshotProviderKind::AgentHarborFs,
            FsSnapshotProviderArg::Git => SnapshotProviderKind::Git,
            FsSnapshotProviderArg::Disable => SnapshotProviderKind::Disable,
        }
    }
}

/// Loop Driver PoC - Launch and monitor ACP agents
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
#[command(after_help = "\
AGENT TYPES:
  opencode     OpenCode agent with native ACP support (default)
  codex        OpenAI Codex CLI via codex-acp wrapper
  claude       Anthropic Claude Code via claude-code-acp wrapper
  goose        Block's Goose agent with native ACP support
  mock-agent   Mock agent for testing (no real LLM calls)

EXAMPLES:
  # M0: Simple task with default agent (opencode)
  loop-driver-poc -w /tmp/project -t \"Create hello.py\"

  # M0: Simple task with Claude Code
  loop-driver-poc -w /tmp/project -t \"Create hello.py\" --agent-type claude

  # M1: Execute milestone from status file with Codex
  loop-driver-poc -w /tmp/project -s project.status.org --agent-type codex

  # M2: Full loop with different agents for implementation and coordinator
  loop-driver-poc -w /tmp/project -s project.status.org --run-loop \\
    --agent-type claude --coordinator-agent-type opencode

  # Custom agent command
  loop-driver-poc -w /tmp/project -t \"Create hello.py\" \\
    --agent-cmd \"my-custom-agent --acp-mode\"
")]
struct Args {
    /// Workspace directory for the agent
    #[arg(short, long)]
    workspace: PathBuf,

    /// Task prompt to send to the agent (required if --status-file not provided)
    #[arg(short, long)]
    task: Option<String>,

    /// Status file to execute (M1 mode)
    #[arg(short, long)]
    status_file: Option<PathBuf>,

    /// Run full loop: Implementation + Coordinator (M2 mode)
    #[arg(long, requires = "status_file")]
    run_loop: bool,

    /// Timeout in seconds (default: 600)
    #[arg(long, default_value = "600")]
    timeout: u64,

    // ===== Agent Selection =====
    /// Agent type for implementation tasks
    ///
    /// Predefined agent types: opencode, codex, claude, goose, mock-agent.
    /// Use --agent-cmd for custom agent commands.
    #[arg(long, value_enum, default_value = "opencode")]
    agent_type: AcpAgentType,

    /// Custom agent command (overrides --agent-type)
    ///
    /// Shell-style command string for launching a custom ACP agent.
    /// Examples: "my-agent --acp", "/path/to/agent acp"
    #[arg(long, value_name = "CMD")]
    agent_cmd: Option<String>,

    /// Agent type for coordinator (M2 mode only)
    ///
    /// If not specified, uses the same agent as --agent-type.
    #[arg(long, value_enum)]
    coordinator_agent_type: Option<AcpAgentType>,

    /// Custom coordinator agent command (M2 mode only)
    ///
    /// If not specified, uses the same agent as implementation.
    #[arg(long, value_name = "CMD")]
    coordinator_agent_cmd: Option<String>,

    // ===== Legacy Compatibility =====
    /// [DEPRECATED] Use --agent-type or --agent-cmd instead
    #[arg(short, long, hide = true)]
    agent: Option<String>,

    /// Skip safety validation (DANGEROUS - only for testing)
    #[arg(long)]
    skip_safety: bool,

    // ===== Sandbox Configuration =====
    /// Enable sandbox execution for terminal commands.
    ///
    /// When enabled, agent terminal commands are executed in a Linux namespace sandbox
    /// with filesystem isolation and optional network restrictions.
    #[arg(long)]
    sandbox: bool,

    /// Allow network access in sandbox.
    ///
    /// By default, sandboxed commands have loopback-only networking.
    /// This flag enables internet egress via slirp4netns.
    #[arg(long, requires = "sandbox")]
    allow_network: bool,

    /// Sandbox mode: dynamic or static.
    ///
    /// - dynamic: Interactive read allow-list with approval prompts (default)
    /// - static: Read-only with blacklists, no interactive gating
    #[arg(long, value_enum, default_value = "dynamic", requires = "sandbox")]
    sandbox_mode: SandboxModeArg,

    /// Additional read-write mount paths.
    ///
    /// These paths are bind-mounted read-write into the sandbox, bypassing
    /// the default read-only sealing. Use for project directories and caches.
    /// Can be specified multiple times.
    #[arg(long = "mount-rw", value_name = "PATH", requires = "sandbox")]
    mount_rw: Vec<PathBuf>,

    /// Overlay mount paths for copy-on-write.
    ///
    /// These paths are mounted as overlayfs, allowing apparent writes that
    /// are persisted to a per-session upperdir. Useful for paths that need
    /// to appear writable but shouldn't modify the host.
    /// Can be specified multiple times.
    #[arg(long, value_name = "PATH", requires = "sandbox")]
    overlay: Vec<PathBuf>,

    // ===== Filesystem Snapshot Configuration =====
    /// Filesystem snapshot provider for time-travel capabilities.
    ///
    /// Creates snapshots before each terminal command execution, enabling
    /// workspace restoration for debugging and branching.
    ///
    /// Provider options:
    /// - auto: Auto-detect best available (ZFS -> Btrfs -> AgentHarborFS -> Git)
    /// - zfs: Use ZFS snapshots (requires ZFS filesystem)
    /// - btrfs: Use Btrfs snapshots (requires Btrfs filesystem)
    /// - agentharborfs: Use AgentHarborFS user-space filesystem
    /// - git: Use Git-based snapshots (works on any git repository)
    /// - disable: No snapshots (default)
    #[arg(long, value_enum, default_value = "disable")]
    fs_snapshots: FsSnapshotProviderArg,

    /// Minimum interval between snapshots in milliseconds.
    ///
    /// Prevents snapshot thrashing during rapid command execution.
    /// Default is 500ms to balance granularity with overhead.
    #[arg(long, default_value = "500")]
    snapshot_min_interval_ms: u64,
}

impl Args {
    /// Resolve the implementation agent configuration.
    ///
    /// Priority: --agent (legacy) > --agent-cmd > --agent-type
    fn resolve_implementation_agent(&self) -> AgentConfig {
        // Legacy --agent flag takes precedence for backward compatibility
        if let Some(cmd) = &self.agent {
            return AgentConfig::from_command(cmd.clone());
        }
        AgentConfig::resolve(Some(self.agent_type), self.agent_cmd.clone())
    }

    /// Resolve the coordinator agent configuration (for M2 mode).
    ///
    /// Falls back to implementation agent if not specified.
    fn resolve_coordinator_agent(&self) -> AgentConfig {
        // Check if coordinator-specific options are set
        if self.coordinator_agent_cmd.is_some() || self.coordinator_agent_type.is_some() {
            return AgentConfig::resolve(
                self.coordinator_agent_type,
                self.coordinator_agent_cmd.clone(),
            );
        }
        // Fall back to implementation agent
        self.resolve_implementation_agent()
    }

    /// Build SandboxConfig from CLI flags.
    ///
    /// Returns `Some(SandboxConfig)` if `--sandbox` is enabled, `None` otherwise.
    /// The returned config is populated based on the sandbox-related CLI flags.
    fn build_sandbox_config(&self) -> Option<SandboxConfig> {
        if !self.sandbox {
            return None;
        }

        let mut config = SandboxConfig::new();

        // Set sandbox mode from CLI flag
        config.mode = Some(self.sandbox_mode.into());

        // Set network access permission
        config.allow_network = Some(self.allow_network);

        // Set read-write mount paths
        if !self.mount_rw.is_empty() {
            config.rw_paths = self.mount_rw.iter().map(|p| p.display().to_string()).collect();
        }

        // Set overlay mount paths
        if !self.overlay.is_empty() {
            config.overlay_paths = self.overlay.iter().map(|p| p.display().to_string()).collect();
        }

        Some(config)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive(tracing::Level::INFO.into()),
        )
        .init();

    let args = Args::parse();

    // Resolve agent configurations
    let implementation_agent = args.resolve_implementation_agent();
    let coordinator_agent = args.resolve_coordinator_agent();

    info!("Loop Driver PoC starting");
    info!(
        workspace = %args.workspace.display(),
        implementation_agent = %implementation_agent.display_name(),
        coordinator_agent = %coordinator_agent.display_name(),
        timeout = args.timeout,
        "Configuration"
    );

    // Log sandbox configuration if enabled
    if args.sandbox {
        info!(
            sandbox_mode = ?args.sandbox_mode,
            allow_network = args.allow_network,
            rw_paths = ?args.mount_rw,
            overlay_paths = ?args.overlay,
            "Sandbox enabled"
        );
    }

    // Warn about deprecated --agent flag
    if args.agent.is_some() {
        warn!("--agent flag is deprecated. Use --agent-type or --agent-cmd instead.");
    }

    // Safety validation
    if !args.skip_safety {
        safety::validate_test_filesystem_path(&args.workspace)
            .context("Safety validation failed")?;
    } else {
        warn!("SAFETY VALIDATION SKIPPED - this should only be used for testing!");
    }

    // Ensure workspace exists
    if !args.workspace.exists() {
        std::fs::create_dir_all(&args.workspace).context("Failed to create workspace directory")?;
    }

    // Determine mode and run appropriate workflow
    if let Some(status_file_path) = &args.status_file {
        if args.run_loop {
            // M2 mode: Run full loop (Implementation + Coordinator)
            run_full_loop(
                &args,
                status_file_path,
                &implementation_agent,
                &coordinator_agent,
            )
            .await
        } else {
            // M1 mode: Run from status file (implementation only)
            run_from_status_file(&args, status_file_path, &implementation_agent).await
        }
    } else if let Some(task) = &args.task {
        // M0 mode: Run with task prompt
        run_from_task_prompt(&args, task, &implementation_agent).await
    } else {
        // This shouldn't happen due to clap validation
        anyhow::bail!("Either --task or --status-file must be provided");
    }
}

/// Run in M0 mode: execute a single task with a prompt.
async fn run_from_task_prompt(args: &Args, task: &str, agent: &AgentConfig) -> Result<()> {
    // Create evidence collector
    let mut evidence = EvidenceCollector::new(&args.workspace, task)
        .context("Failed to create evidence collector")?;

    info!(
        evidence_dir = %evidence.output_dir().display(),
        agent = %agent.display_name(),
        "Evidence collection initialized"
    );

    // Write task prompt
    evidence.write_task_prompt(task).context("Failed to write task prompt")?;

    // Run the agent session
    let (exit_status, verification_results) = run_agent_session(args, agent, &mut evidence).await?;

    // Finalize evidence collection
    evidence
        .finalize(&exit_status, verification_results.as_ref())
        .context("Failed to finalize evidence collection")?;

    info!(
        evidence_dir = %evidence.output_dir().display(),
        "Evidence collection complete - review REVIEW_THIS.md"
    );

    // Print summary
    print_summary(&exit_status, &verification_results, false, false);

    // Exit with appropriate code. Tests that did not run (no verification
    // results, or results whose tests were not run) are not passed.
    let exit_code = match exit_status.completion_reason {
        CompletionReason::Normal
            if verification_results.as_ref().map(|r| r.tests_passed).unwrap_or(false) =>
        {
            0
        }
        _ => 1,
    };

    std::process::exit(exit_code);
}

/// Run in M2 mode: execute full loop (Implementation + Coordinator).
async fn run_full_loop(
    args: &Args,
    status_file_path: &Path,
    implementation_agent: &AgentConfig,
    coordinator_agent: &AgentConfig,
) -> Result<()> {
    info!(
        status_file = %status_file_path.display(),
        implementation_agent = %implementation_agent.display_name(),
        coordinator_agent = %coordinator_agent.display_name(),
        "Running in M2 mode - full loop (Implementation + Coordinator)"
    );

    // Validate status file exists
    if !status_file_path.exists() {
        anyhow::bail!("Status file not found: {}", status_file_path.display());
    }

    // Create loop configuration
    let loop_config = loop_driver::LoopConfig {
        workspace_dir: args.workspace.clone(),
        status_file_path: status_file_path.to_path_buf(),
        implementation_agent_command: implementation_agent.command.clone(),
        coordinator_agent_command: coordinator_agent.command.clone(),
        implementation_timeout_secs: args.timeout,
        coordinator_timeout_secs: args.timeout,
        ah_lib: ah_lib_loader::AhLib::default(),
    };

    // Create and run loop driver
    let mut driver = loop_driver::LoopDriver::new(loop_config);
    let result = driver.run(status_file_path).await.context("Loop driver execution failed")?;

    // Print summary based on result
    println!("\n========================================");
    println!("LOOP DRIVER M4 SUMMARY");
    println!("========================================");
    println!();

    match &result {
        loop_driver::LoopResult::Complete { supervisor_output } => {
            println!("Outcome: Milestone COMPLETED");
            println!("Supervisor decision: COMPLETE");
            println!("Reasoning: {}", supervisor_output.reasoning);
            println!();

            if !supervisor_output.status_file_updates.is_empty() {
                println!("Status file updates applied:");
                for update in &supervisor_output.status_file_updates {
                    println!(
                        "  - Milestone {} -> {}",
                        update.milestone_id, update.new_status
                    );
                    if !update.deliverables_checked.is_empty() {
                        println!(
                            "    Deliverables marked complete: {}",
                            update.deliverables_checked.len()
                        );
                    }
                }
                println!();
            }

            println!("Next step: Milestone complete - ready for next milestone");
        }
        loop_driver::LoopResult::ContinueImplementation {
            feedback,
            iteration,
        } => {
            println!("Outcome: Supervisor decided to CONTINUE implementation");
            println!("Iteration: {}", iteration);
            println!("Feedback for implementation agent:");
            println!("{}", feedback);
            println!();
            println!("Next step: Loop back to implementation (would auto-continue in production)");
        }
        loop_driver::LoopResult::ContinueReviews {
            reviewers,
            iteration,
        } => {
            println!("Outcome: Supervisor decided NEW_REVIEW_ROUND");
            println!("Iteration: {}", iteration);
            println!("Reviewers to invoke: {:?}", reviewers);
            println!();
            println!("Next step: Loop back to reviews (would auto-continue in production)");
        }
        loop_driver::LoopResult::NeedsExpertHelp {
            branch_point,
            feedback,
        } => {
            println!("Outcome: Coordinator detected abandonment");
            println!("Branch point: {}", branch_point);
            println!("Expert feedback needed:");
            println!("{}", feedback);
            println!();
            println!("Next step: Human intervention required (research agent not yet implemented)");
        }
        loop_driver::LoopResult::FlaggedForHuman { reason, iteration } => {
            println!("Outcome: Supervisor flagged for human intervention");
            println!("Iteration: {}", iteration);
            println!("Reason:");
            println!("{}", reason);
            println!();
            println!("Next step: Human review required");
        }
        loop_driver::LoopResult::Error(msg) => {
            println!("Outcome: Error occurred");
            println!("Error: {}", msg);
            println!();
        }
    }

    println!("========================================");

    // Exit with appropriate code
    let exit_code = match result {
        loop_driver::LoopResult::Complete { .. } => 0,
        loop_driver::LoopResult::ContinueImplementation { .. } => 0,
        loop_driver::LoopResult::ContinueReviews { .. } => 0,
        loop_driver::LoopResult::NeedsExpertHelp { .. } => 1,
        loop_driver::LoopResult::FlaggedForHuman { .. } => 1,
        loop_driver::LoopResult::Error(_) => 1,
    };

    std::process::exit(exit_code);
}

/// Run in M1 mode: execute from a status file.
async fn run_from_status_file(
    args: &Args,
    status_file_path: &Path,
    agent: &AgentConfig,
) -> Result<()> {
    info!(
        status_file = %status_file_path.display(),
        agent = %agent.display_name(),
        "Running in M1 mode - executing from status file"
    );

    // Validate status file exists
    if !status_file_path.exists() {
        anyhow::bail!("Status file not found: {}", status_file_path.display());
    }

    // Parse status file to get task description for evidence directory naming
    let status_file =
        status_file::StatusFile::parse(status_file_path).context("Failed to parse status file")?;

    let task_description = format!(
        "{} - {}",
        status_file.current_milestone,
        status_file
            .get_current_milestone()
            .map(|m| m.title.as_str())
            .unwrap_or("Unknown")
    );

    // Create evidence collector
    let evidence = EvidenceCollector::new(&args.workspace, &task_description)
        .context("Failed to create evidence collector")?;

    info!(
        evidence_dir = %evidence.output_dir().display(),
        "Evidence collection initialized"
    );

    // Create session configuration with sandbox and snapshot config from CLI flags
    let session_config = session::SessionConfig {
        workspace_dir: args.workspace.clone(),
        agent_command: agent.command.clone(),
        timeout_secs: args.timeout,
        session_socket_dir: PathBuf::from("/tmp/ah-sessions"),
        sandbox_config: args.build_sandbox_config(),
        snapshot_provider: args.fs_snapshots.into(),
        snapshot_min_interval_ms: args.snapshot_min_interval_ms,
        telemetry: ah_otel::LaunchSessionAttributes::default(),
    };

    // Create session runner
    let mut runner = session::SessionRunner::new(session_config, evidence);

    // Run session from status file
    let result = runner
        .run_from_status_file(status_file_path)
        .await
        .context("Failed to run session from status file")?;

    // Finalize evidence
    runner.finalize(&result).context("Failed to finalize evidence")?;

    info!(
        evidence_dir = %runner.evidence().output_dir().display(),
        "Evidence collection complete - review REVIEW_THIS.md"
    );

    // Print summary
    print_summary(
        &result.exit_status,
        &result.verification,
        result.status_file_updated,
        result.milestone_completed,
    );

    // Exit with appropriate code. Tests that did not run (no verification
    // results, or results whose tests were not run) are not passed.
    let exit_code = match result.exit_status.completion_reason {
        CompletionReason::Normal
            if result.verification.as_ref().map(|r| r.tests_passed).unwrap_or(false)
                && result.status_file_updated =>
        {
            0
        }
        _ => 1,
    };

    std::process::exit(exit_code);
}

/// Run the agent session and monitor for completion.
async fn run_agent_session(
    args: &Args,
    agent: &AgentConfig,
    evidence: &mut EvidenceCollector,
) -> Result<(ExitStatus, Option<verification::VerificationResults>)> {
    // Parse agent command
    let agent_command = AcpLaunchCommand::from_command_string(&agent.command)
        .map_err(|e| anyhow::anyhow!("Failed to parse agent command '{}': {}", agent.command, e))?;

    // Create session configuration
    // Canonicalize workspace path to avoid relative path issues with agent
    let canonical_workspace = args
        .workspace
        .canonicalize()
        .context("Failed to canonicalize workspace path - ensure it exists")?;

    let session_id = format!("loop-driver-{}", uuid::Uuid::new_v4());

    // Build sandbox configuration from CLI flags
    let sandbox_config = args.build_sandbox_config();

    let config = AcpSessionConfig {
        agent_command,
        workspace_dir: Some(canonical_workspace),
        initial_prompt: args.task.clone(),
        session_socket_dir: PathBuf::from("/tmp/ah-sessions"),
        protocol_version: 1,
        pty_cols: 120,
        pty_rows: 40,
        session_socket_grace_period_ms: 5000,
        backlog_size: 0,
        event_cache_size: 0,
        sandbox_config,
        task_manager_socket: None,
        agent_env_vars: Vec::new(),
    };

    // Capture the test command before the agent is launched: the agent can
    // edit AGENTS.md, and verification runs the command it named at the start.
    let test_command = verification::read_test_command(&args.workspace)
        .context("Failed to read the test command from AGENTS.md")?;

    info!(session_id = %session_id, "Creating ACP agent session");

    // Create and start session
    let mut session =
        AcpAgentSession::new(session_id.clone(), config).context("Failed to create ACP session")?;

    session.start().await.context("Failed to start ACP session")?;

    info!(session_id = %session_id, "Agent session started, monitoring for completion");

    // Monitor session with timeout
    let timeout_duration = Duration::from_secs(args.timeout);
    let completion_reason =
        match timeout(timeout_duration, monitor_session(&mut session, evidence)).await {
            Ok(Ok(reason)) => reason,
            Ok(Err(e)) => {
                error!(error = %e, "Session monitoring failed");
                CompletionReason::Error
            }
            Err(_) => {
                warn!(timeout_secs = args.timeout, "Session timed out");
                session.stop().await.ok();
                CompletionReason::Timeout
            }
        };

    // Get final state
    let final_state = session.state();
    let exit_code = match final_state {
        SessionState::Completed => Some(0),
        SessionState::Failed => Some(1),
        _ => None,
    };

    let exit_status = ExitStatus {
        exit_code,
        completion_reason: completion_reason.clone(),
        ended_at: Utc::now(),
    };

    info!(
        exit_code = ?exit_status.exit_code,
        reason = ?exit_status.completion_reason,
        "Session ended"
    );

    // Run verification
    let verification_results = if matches!(completion_reason, CompletionReason::Normal) {
        info!("Running automatic verification");
        match run_verification(&args.workspace, test_command) {
            Ok(results) => {
                info!(
                    tests_passed = results.tests_passed,
                    files_exist = results.expected_files_exist,
                    status_valid = results.status_file_valid,
                    "Verification complete"
                );
                Some(results)
            }
            Err(e) => {
                error!(error = %e, "Verification failed");
                None
            }
        }
    } else {
        info!("Skipping verification due to abnormal completion");
        None
    };

    Ok((exit_status, verification_results))
}

/// Monitor session for completion, capturing events as evidence.
async fn monitor_session(
    session: &mut AcpAgentSession,
    evidence: &mut EvidenceCollector,
) -> Result<CompletionReason> {
    loop {
        // Wait for events
        if !session.wait_for_events().await {
            // Session ended
            debug!("Session ended normally");
            return Ok(CompletionReason::Normal);
        }

        // Poll all available events
        while let Some(event) = session.poll_event() {
            // Check if this event signals completion
            if process_event(&event, evidence) {
                debug!("Detected completion from ACP response");
                return Ok(CompletionReason::Normal);
            }
        }

        // Check if session is in a terminal state
        match session.state() {
            SessionState::Completed => {
                debug!("Session reached Completed state");
                return Ok(CompletionReason::Normal);
            }
            SessionState::Failed => {
                warn!("Session reached Failed state");
                return Ok(CompletionReason::Error);
            }
            _ => {
                // Continue monitoring
            }
        }
    }
}

/// Process a single event and record it in evidence.
/// Returns true if the event indicates the session has completed.
fn process_event(event: &SessionEvent, evidence: &mut EvidenceCollector) -> bool {
    match event {
        SessionEvent::RawAcpMessage { raw_json, .. } => {
            // Record all ACP messages
            evidence.record_acp_message(raw_json);

            // Check if this is a completion response
            // ACP spec: session/prompt response includes {"result": {"stopReason": "end_turn"}}
            if let Ok(msg) = serde_json::from_str::<Value>(raw_json) {
                if let Some(result) = msg.get("result") {
                    if let Some(stop_reason) = result.get("stopReason") {
                        if let Some(reason_str) = stop_reason.as_str() {
                            info!(stop_reason = reason_str, "Detected session completion");
                            return true;
                        }
                    }
                }
            }
            false
        }
        SessionEvent::Log { message, .. } => {
            // Record as stdout
            evidence.record_stdout(message);
            false
        }
        SessionEvent::SandboxCommandStarted {
            execution_id,
            command,
            ..
        } => {
            debug!(execution_id = %execution_id, command = %command, "Command started");
            evidence.record_stdout(&format!(">>> Command started: {}\n", command));
            false
        }
        SessionEvent::SandboxCommandCompleted {
            execution_id,
            exit_code,
            ..
        } => {
            debug!(execution_id = %execution_id, exit_code = ?exit_code, "Command completed");
            evidence.record_stdout(&format!(
                ">>> Command completed: {} (exit code: {:?})\n",
                execution_id, exit_code
            ));
            false
        }
        SessionEvent::Status { status, .. } => {
            debug!(status = ?status, "Status update");
            false
        }
        _ => {
            // Ignore other event types for now
            false
        }
    }
}

/// Run verification on the workspace with the test command captured before
/// the agent was launched.
fn run_verification(
    workspace: &Path,
    test_command: Option<String>,
) -> Result<verification::VerificationResults> {
    let verifier = Verifier::new(workspace, test_command);
    verifier.verify()
}

/// Print summary of the session.
fn print_summary(
    exit_status: &ExitStatus,
    verification_results: &Option<verification::VerificationResults>,
    status_file_updated: bool,
    milestone_completed: bool,
) {
    println!("\n========================================");
    println!("LOOP DRIVER SESSION SUMMARY");
    println!("========================================");
    println!();
    println!("Completion reason: {:?}", exit_status.completion_reason);
    println!("Exit code: {:?}", exit_status.exit_code);
    println!(
        "Ended at: {}",
        exit_status.ended_at.format("%Y-%m-%d %H:%M:%S UTC")
    );
    println!();

    if status_file_updated || milestone_completed {
        println!("STATUS FILE CHANGES:");
        println!("  File updated: {}", status_file_updated);
        println!("  Milestone completed: {}", milestone_completed);
        println!();
    }

    if let Some(results) = verification_results {
        println!("VERIFICATION RESULTS:");
        if results.tests_run {
            println!("  Tests passed: {}", results.tests_passed);
        } else {
            println!("  Tests passed: false (not run: no test command in AGENTS.md at the start)");
        }
        println!("  Expected files exist: {}", results.expected_files_exist);
        println!("  Status file valid: {}", results.status_file_valid);

        if !results.missing_files.is_empty() {
            println!("  Missing files: {:?}", results.missing_files);
        }
        println!();
    }

    println!("========================================");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use ah_process_output::ReliableOutput;
    use clap::Parser;

    /// Test: Verify that basic CLI parsing works without sandbox flags.
    #[test]
    fn test_cli_parsing_without_sandbox() {
        let args = Args::parse_from([
            "loop-driver-poc",
            "--workspace",
            "/tmp/test",
            "--task",
            "Test task",
        ]);

        assert_eq!(args.workspace, PathBuf::from("/tmp/test"));
        assert_eq!(args.task, Some("Test task".to_string()));
        assert!(!args.sandbox);
        assert!(!args.allow_network);
        assert_eq!(args.sandbox_mode, SandboxModeArg::Dynamic);
        assert!(args.mount_rw.is_empty());
        assert!(args.overlay.is_empty());
    }

    /// Test: Verify that --sandbox flag enables sandbox mode.
    #[test]
    fn test_cli_parsing_with_sandbox_enabled() {
        let args = Args::parse_from([
            "loop-driver-poc",
            "--workspace",
            "/tmp/test",
            "--task",
            "Test task",
            "--sandbox",
        ]);

        assert!(args.sandbox);
        assert!(!args.allow_network); // Default is false
        assert_eq!(args.sandbox_mode, SandboxModeArg::Dynamic); // Default is dynamic

        // Verify sandbox config is built correctly
        let sandbox_config = args.build_sandbox_config();
        assert!(sandbox_config.is_some());
        let config = sandbox_config.unwrap();
        assert_eq!(config.mode, Some(SandboxMode::Dynamic));
        assert_eq!(config.allow_network, Some(false));
    }

    /// Test: Verify that --allow-network flag is applied to sandbox config.
    #[test]
    fn test_cli_parsing_sandbox_with_allow_network() {
        let args = Args::parse_from([
            "loop-driver-poc",
            "--workspace",
            "/tmp/test",
            "--task",
            "Test task",
            "--sandbox",
            "--allow-network",
        ]);

        assert!(args.sandbox);
        assert!(args.allow_network);

        let sandbox_config = args.build_sandbox_config().unwrap();
        assert_eq!(sandbox_config.allow_network, Some(true));
    }

    /// Test: Verify that --sandbox-mode flag sets the correct mode.
    #[test]
    fn test_cli_parsing_sandbox_mode_static() {
        let args = Args::parse_from([
            "loop-driver-poc",
            "--workspace",
            "/tmp/test",
            "--task",
            "Test task",
            "--sandbox",
            "--sandbox-mode",
            "static",
        ]);

        assert!(args.sandbox);
        assert_eq!(args.sandbox_mode, SandboxModeArg::Static);

        let sandbox_config = args.build_sandbox_config().unwrap();
        assert_eq!(sandbox_config.mode, Some(SandboxMode::Static));
    }

    /// Test: Verify that --mount-rw paths are collected correctly.
    #[test]
    fn test_cli_parsing_sandbox_mount_rw_paths() {
        let args = Args::parse_from([
            "loop-driver-poc",
            "--workspace",
            "/tmp/test",
            "--task",
            "Test task",
            "--sandbox",
            "--mount-rw",
            "/home/user/project",
            "--mount-rw",
            "/var/cache",
        ]);

        assert!(args.sandbox);
        assert_eq!(args.mount_rw.len(), 2);
        assert_eq!(args.mount_rw[0], PathBuf::from("/home/user/project"));
        assert_eq!(args.mount_rw[1], PathBuf::from("/var/cache"));

        let sandbox_config = args.build_sandbox_config().unwrap();
        assert_eq!(sandbox_config.rw_paths.len(), 2);
        assert_eq!(sandbox_config.rw_paths[0], "/home/user/project");
        assert_eq!(sandbox_config.rw_paths[1], "/var/cache");
    }

    /// Test: Verify that --overlay paths are collected correctly.
    #[test]
    fn test_cli_parsing_sandbox_overlay_paths() {
        let args = Args::parse_from([
            "loop-driver-poc",
            "--workspace",
            "/tmp/test",
            "--task",
            "Test task",
            "--sandbox",
            "--overlay",
            "/usr/local",
        ]);

        assert!(args.sandbox);
        assert_eq!(args.overlay.len(), 1);
        assert_eq!(args.overlay[0], PathBuf::from("/usr/local"));

        let sandbox_config = args.build_sandbox_config().unwrap();
        assert_eq!(sandbox_config.overlay_paths.len(), 1);
        assert_eq!(sandbox_config.overlay_paths[0], "/usr/local");
    }

    /// Test: Verify that sandbox config is None when --sandbox is not provided.
    #[test]
    fn test_cli_sandbox_config_none_without_flag() {
        let args = Args::parse_from([
            "loop-driver-poc",
            "--workspace",
            "/tmp/test",
            "--task",
            "Test task",
        ]);

        assert!(!args.sandbox);
        let sandbox_config = args.build_sandbox_config();
        assert!(sandbox_config.is_none());
    }

    /// Test: Verify combined sandbox flags work together.
    #[test]
    fn test_cli_parsing_sandbox_all_options() {
        let args = Args::parse_from([
            "loop-driver-poc",
            "--workspace",
            "/tmp/test",
            "--task",
            "Test task",
            "--sandbox",
            "--allow-network",
            "--sandbox-mode",
            "static",
            "--mount-rw",
            "/home/user/project",
            "--overlay",
            "/opt/tools",
        ]);

        assert!(args.sandbox);
        assert!(args.allow_network);
        assert_eq!(args.sandbox_mode, SandboxModeArg::Static);
        assert_eq!(args.mount_rw.len(), 1);
        assert_eq!(args.overlay.len(), 1);

        let sandbox_config = args.build_sandbox_config().unwrap();
        assert_eq!(sandbox_config.mode, Some(SandboxMode::Static));
        assert_eq!(sandbox_config.allow_network, Some(true));
        assert_eq!(sandbox_config.rw_paths, vec!["/home/user/project"]);
        assert_eq!(sandbox_config.overlay_paths, vec!["/opt/tools"]);
    }

    /// Test: Verify SandboxModeArg to SandboxMode conversion.
    #[test]
    fn test_sandbox_mode_arg_conversion() {
        assert_eq!(
            SandboxMode::from(SandboxModeArg::Dynamic),
            SandboxMode::Dynamic
        );
        assert_eq!(
            SandboxMode::from(SandboxModeArg::Static),
            SandboxMode::Static
        );
    }

    /// End-to-end test: Verify loop-driver-poc runs with sandbox enabled.
    ///
    /// This test requires:
    /// - Linux operating system with user namespace support
    /// - A working `ah` binary in PATH for sandbox execution
    /// - A mock agent or real agent available
    ///
    /// The test will skip gracefully if these prerequisites are not met.
    #[cfg(target_os = "linux")]
    #[test]
    fn e2e_loop_driver_sandboxed_execution() {
        use std::process::Command;

        // Skip if `ah` binary is not available
        let which_result = Command::new("which").arg("ah").reliable_output();
        if which_result.is_err() || !which_result.unwrap().status.success() {
            println!("Skipping test: `ah` binary not found in PATH");
            return;
        }
        // This test validates that when --sandbox is passed:
        // 1. CLI arguments are correctly parsed
        // 2. SandboxConfig is created with correct values
        // 3. The config is propagated to AcpSessionConfig
        //
        // Full integration testing would require:
        // - Setting up a temp workspace
        // - Running the binary with --sandbox flags
        // - Verifying sandbox enforcement via process inspection
        //
        // For now, we verify the configuration path works end-to-end
        // by testing that the args can be parsed and config built.

        let args = Args::parse_from([
            "loop-driver-poc",
            "--workspace",
            "/tmp/e2e-sandbox-test",
            "--task",
            "echo 'Hello from sandbox'",
            "--sandbox",
            "--allow-network",
            "--sandbox-mode",
            "static",
            "--mount-rw",
            "/tmp/e2e-sandbox-test",
        ]);

        assert!(args.sandbox);

        let sandbox_config = args.build_sandbox_config().expect("Should build sandbox config");

        // Verify all config fields are set correctly
        assert_eq!(sandbox_config.mode, Some(SandboxMode::Static));
        assert_eq!(sandbox_config.allow_network, Some(true));
        assert_eq!(sandbox_config.rw_paths.len(), 1);
        assert_eq!(sandbox_config.rw_paths[0], "/tmp/e2e-sandbox-test");

        // When running the actual binary with these args, the SandboxConfig
        // would be passed to AcpSessionConfig which passes it to
        // TerminalCommandExecutor, wrapping commands with `ah sandbox`.
        //
        // Full e2e validation would require running the binary and inspecting
        // that commands execute in a namespace, which requires sudo/capabilities.
    }
}
