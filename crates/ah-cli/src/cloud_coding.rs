// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud coding agent CLI commands
//!
//! This module provides CLI commands for interacting with cloud-based coding agents
//! and chat services. These agents run asynchronously in cloud VMs and create pull
//! requests, or provide research assistance via browser automation.
//!
//! The implementation wraps TypeScript adapters using Node.js/tsx for execution.

use anyhow::{Context, Result, anyhow};
use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use std::io::{self, Read};
use std::process::Command;
use std::time::Duration;

/// Internal cloud coding agent commands for TypeScript adapter compatibility
///
/// NOTE: These commands were previously exposed as `ah task cloud submit/status/list/pull`
/// but that interface is deprecated. The user-facing commands are now:
/// - `ah task --agent cloud-codex|cloud-copilot|cloud-cursor|cloud-jules`
/// - `ah agent follow-cloud-task <TASK_ID>`
/// - `ah agent ask-expert`
///
/// This enum is kept for backward compatibility with TypeScript adapters
/// (jules-cloud-adapter.ts, cursor-cloud-adapter.ts) which still use these
/// internal operations via the CLI wrapper.
#[derive(Subcommand, Clone)]
pub enum CloudCodingCommands {
    /// Submit a new task to a cloud coding agent
    Submit(CloudTaskSubmitArgs),
    /// Get status of a cloud coding task
    Status(CloudTaskStatusArgs),
    /// List all cloud coding tasks
    List(CloudTaskListArgs),
    /// Pull results from a completed cloud coding task
    Pull(CloudTaskPullArgs),
}

/// Arguments for submitting a cloud coding task
#[derive(Args, Clone)]
pub struct CloudTaskSubmitArgs {
    /// Cloud coding agent to use (jules-cloud, cursor-cloud)
    #[arg(long, value_name = "AGENT")]
    pub agent: String,

    /// Repository in owner/repo format (e.g., zah/dotfiles)
    #[arg(long, value_name = "REPO")]
    pub repo: String,

    /// Task description/prompt
    #[arg(value_name = "PROMPT")]
    pub prompt: String,

    /// Target branch (optional, will be auto-generated if not specified)
    #[arg(long, value_name = "BRANCH")]
    pub branch: Option<String>,

    /// For cursor-cloud: run in headless mode (default: true)
    #[arg(long, default_value_t = true)]
    pub headless: bool,

    /// For cursor-cloud: show browser window (opposite of headless)
    #[arg(long, conflicts_with = "headless")]
    pub show: bool,

    /// For jules-cloud: number of parallel attempts
    #[arg(long, value_name = "N")]
    pub parallel: Option<u32>,
}

/// Arguments for getting cloud task status
#[derive(Args, Clone)]
pub struct CloudTaskStatusArgs {
    /// Cloud coding agent (jules-cloud, cursor-cloud)
    #[arg(long, value_name = "AGENT")]
    pub agent: String,

    /// Session/task ID
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,
}

/// Arguments for listing cloud tasks
#[derive(Args, Clone)]
pub struct CloudTaskListArgs {
    /// Cloud coding agent (jules-cloud, cursor-cloud)
    #[arg(long, value_name = "AGENT")]
    pub agent: String,
}

/// Arguments for pulling cloud task results
#[derive(Args, Clone)]
pub struct CloudTaskPullArgs {
    /// Cloud coding agent (jules-cloud, cursor-cloud)
    #[arg(long, value_name = "AGENT")]
    pub agent: String,

    /// Session/task ID
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,
}

/// Arguments for following a cloud task (used by agent subcommand)
#[derive(Args, Clone)]
pub struct FollowCloudTaskArgs {
    /// Session/task ID to follow
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,

    /// Cloud coding agent (optional, will try to detect)
    #[arg(long, value_name = "AGENT")]
    pub agent: Option<String>,

    /// Poll interval in seconds (default: 5)
    #[arg(long, value_name = "SECONDS", default_value = "5")]
    pub poll_interval: u64,
}

/// Chat service types for ask-expert command
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ChatService {
    /// ChatGPT (OpenAI)
    #[value(name = "chatgpt")]
    ChatGpt,
    /// Claude (Anthropic)
    #[value(name = "claude")]
    Claude,
    /// Gemini (Google)
    #[value(name = "gemini")]
    Gemini,
    /// Grok (X.AI)
    #[value(name = "grok")]
    Grok,
}

impl std::fmt::Display for ChatService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChatService::ChatGpt => write!(f, "chatgpt"),
            ChatService::Claude => write!(f, "claude"),
            ChatService::Gemini => write!(f, "gemini"),
            ChatService::Grok => write!(f, "grok"),
        }
    }
}

/// Arguments for ask-expert command (used by agent subcommand)
#[derive(Args, Clone)]
pub struct AskExpertArgs {
    /// Chat service to use (chatgpt, claude, gemini, grok)
    #[arg(long, value_name = "SERVICE", default_value = "chatgpt")]
    pub service: ChatService,

    /// Browser profile to use for authentication
    #[arg(long, value_name = "PROFILE")]
    pub browser_profile: Option<String>,

    /// Timeout in seconds (default: 300)
    #[arg(long, value_name = "SECONDS", default_value = "300")]
    pub timeout: u64,

    /// Enable streaming output
    #[arg(long)]
    pub stream: bool,
}

// =============================================================================
// Response Types (matching TypeScript interfaces)
// =============================================================================

/// CLI wrapper response format
#[derive(Debug, Serialize, Deserialize)]
struct CliResponse<T> {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<CliError>,
}

/// CLI error response
#[derive(Debug, Serialize, Deserialize)]
struct CliError {
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<serde_json::Value>,
}

/// Task status enumeration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl std::fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TaskStatus::Queued => write!(f, "queued"),
            TaskStatus::Running => write!(f, "running"),
            TaskStatus::Completed => write!(f, "completed"),
            TaskStatus::Failed => write!(f, "failed"),
            TaskStatus::Cancelled => write!(f, "cancelled"),
        }
    }
}

/// Task submission result
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSubmitResult {
    pub session_id: String,
    pub status: TaskStatus,
    pub repo: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submitted_at: Option<String>,
}

/// Task status information
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStatusInfo {
    pub session_id: String,
    pub status: TaskStatus,
    pub repo: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// Task list entry
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskListEntry {
    pub session_id: String,
    pub repo: String,
    pub status: TaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
}

/// Task results
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskResults {
    pub session_id: String,
    pub repo: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commits: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_modified: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
}

// =============================================================================
// Implementation
// =============================================================================

impl CloudCodingCommands {
    /// Execute the cloud coding command
    pub async fn run(self) -> Result<()> {
        match self {
            CloudCodingCommands::Submit(args) => args.run().await,
            CloudCodingCommands::Status(args) => args.run().await,
            CloudCodingCommands::List(args) => args.run().await,
            CloudCodingCommands::Pull(args) => args.run().await,
        }
    }
}

impl CloudTaskSubmitArgs {
    /// Execute task submission
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self) -> Result<()> {
        // Validate inputs
        validate_agent_name(&self.agent)?;
        validate_repo_name(&self.repo)?;

        if self.prompt.trim().is_empty() {
            anyhow::bail!("Task prompt cannot be empty");
        }

        // Build CLI arguments
        let mut args = vec![
            "submit".to_string(),
            self.agent.clone(),
            self.repo.clone(),
            self.prompt.clone(),
        ];

        // Add optional arguments
        if let Some(branch) = &self.branch {
            args.push("--branch".to_string());
            args.push(branch.clone());
        }

        if let Some(parallel) = self.parallel {
            args.push("--parallel".to_string());
            args.push(parallel.to_string());
        }

        // For cursor-cloud, add headless flag
        if self.agent.to_lowercase().contains("cursor") {
            if self.show {
                args.push("--show".to_string());
            } else if self.headless {
                args.push("--headless".to_string());
            }
        }

        // Execute CLI wrapper
        let result: TaskSubmitResult = execute_cli_wrapper(&args).await?;

        // Display formatted output
        println!("\n⚙️  Submitting task to {}...", self.agent);
        println!("    Repository: {}", self.repo);
        println!("    Prompt: {}", self.prompt);
        println!();
        println!("✓ Task submitted successfully!");
        println!("  Session ID: {}", result.session_id);
        println!("  Status: {}", result.status);
        if let Some(branch) = &result.branch {
            println!("  Branch: {}", branch);
        }
        if let Some(message) = &result.message {
            println!("  Message: {}", message);
        }
        println!();
        println!("Monitor progress with:");
        println!("  ah agent follow-cloud-task {}", result.session_id);

        Ok(())
    }
}

impl CloudTaskStatusArgs {
    /// Execute status query
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self) -> Result<()> {
        validate_agent_name(&self.agent)?;

        let args = vec![
            "status".to_string(),
            self.agent.clone(),
            self.session_id.clone(),
        ];

        let result: TaskStatusInfo = execute_cli_wrapper(&args).await?;

        // Display formatted output
        println!();
        println!("Session: {}", result.session_id);
        println!("Repository: {}", result.repo);
        println!("Status: {}", result.status);
        if let Some(branch) = &result.branch {
            println!("Branch: {}", branch);
        }
        if let Some(progress) = &result.progress {
            println!("Progress: {}", progress);
        }
        if let Some(pr_url) = &result.pr_url {
            println!("PR URL: {}", pr_url);
        }
        if let Some(error) = &result.error {
            println!("Error: {}", error);
        }
        println!();

        Ok(())
    }
}

impl CloudTaskListArgs {
    /// Execute task listing
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self) -> Result<()> {
        validate_agent_name(&self.agent)?;

        let args = vec!["list".to_string(), self.agent.clone()];

        let result: Vec<TaskListEntry> = execute_cli_wrapper(&args).await?;

        // Display formatted output
        if result.is_empty() {
            println!("\nNo tasks found for {}\n", self.agent);
            return Ok(());
        }

        println!();
        println!("{} Tasks:", self.agent);
        println!();
        println!(
            "{:<20} {:<30} {:<12} {:<25}",
            "Session ID", "Repository", "Status", "Branch"
        );
        println!("{}", "-".repeat(90));

        for task in result {
            let branch = task.branch.as_deref().unwrap_or("N/A");
            println!(
                "{:<20} {:<30} {:<12} {:<25}",
                task.session_id, task.repo, task.status, branch
            );
            if let Some(pr_url) = &task.pr_url {
                println!("  PR: {}", pr_url);
            }
        }
        println!();

        Ok(())
    }
}

impl CloudTaskPullArgs {
    /// Execute results pull
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self) -> Result<()> {
        validate_agent_name(&self.agent)?;

        let args = vec![
            "pull".to_string(),
            self.agent.clone(),
            self.session_id.clone(),
        ];

        let result: TaskResults = execute_cli_wrapper(&args).await?;

        // Display formatted output
        println!();
        println!("Session: {}", result.session_id);
        println!("Repository: {}", result.repo);
        if let Some(branch) = &result.branch {
            println!("Branch: {}", branch);
        }
        if let Some(pr_url) = &result.pr_url {
            println!("Pull Request: {}", pr_url);
        }
        if let Some(changes) = &result.changes {
            println!("Changes: {}", changes);
        }
        if let Some(commits) = &result.commits {
            println!("Commits:");
            for commit in commits {
                println!("  - {}", commit);
            }
        }
        if let Some(files) = &result.files_modified {
            println!("Files Modified:");
            for file in files {
                println!("  - {}", file);
            }
        }
        println!();

        Ok(())
    }
}

impl FollowCloudTaskArgs {
    /// Execute task following with polling
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self) -> Result<()> {
        // Determine agent (if not provided, try to detect from session ID or prompt user)
        let agent = if let Some(agent) = self.agent {
            validate_agent_name(&agent)?;
            agent
        } else {
            // Try to detect agent from session ID format
            // Jules uses "ses_" prefix, Cursor uses other formats
            if self.session_id.starts_with("ses_") {
                "jules-cloud".to_string()
            } else {
                // Default to asking user or use cursor-cloud
                println!("⚠️  Agent not specified, defaulting to cursor-cloud");
                "cursor-cloud".to_string()
            }
        };

        println!();
        println!("Following task: {}", self.session_id);
        println!("Agent: {}", agent);
        println!("Poll interval: {} seconds", self.poll_interval);
        println!();

        let poll_duration = Duration::from_secs(self.poll_interval);

        // Poll loop
        loop {
            let args = vec!["status".to_string(), agent.clone(), self.session_id.clone()];

            match execute_cli_wrapper::<TaskStatusInfo>(&args).await {
                Ok(status) => {
                    // Display current status
                    print!("\rStatus: {:<12}", status.status.to_string());
                    if let Some(progress) = &status.progress {
                        print!(" | Progress: {}", progress);
                    }
                    std::io::Write::flush(&mut std::io::stdout())?;

                    // Check if task is complete
                    match status.status {
                        TaskStatus::Completed => {
                            println!();
                            println!();
                            println!("✓ Task completed successfully!");
                            if let Some(pr_url) = &status.pr_url {
                                println!("  PR: {}", pr_url);
                            }
                            if let Some(branch) = &status.branch {
                                println!("  Branch: {}", branch);
                            }
                            println!();
                            break;
                        }
                        TaskStatus::Failed => {
                            println!();
                            println!();
                            println!("✗ Task failed!");
                            if let Some(error) = &status.error {
                                println!("  Error: {}", error);
                            }
                            println!();
                            return Err(anyhow!("Task failed"));
                        }
                        TaskStatus::Cancelled => {
                            println!();
                            println!();
                            println!("⚠️  Task was cancelled");
                            println!();
                            break;
                        }
                        _ => {
                            // Still running or queued, continue polling
                            tokio::time::sleep(poll_duration).await;
                        }
                    }
                }
                Err(e) => {
                    println!();
                    println!();
                    println!("✗ Error querying task status: {}", e);
                    println!();
                    return Err(e);
                }
            }
        }

        Ok(())
    }
}

// =============================================================================
// Helper Functions
// =============================================================================

/// Validate agent name
fn validate_agent_name(agent: &str) -> Result<()> {
    let normalized = agent.to_lowercase();
    if !matches!(
        normalized.as_str(),
        "jules-cloud" | "jules" | "cursor-cloud" | "cursor"
    ) {
        anyhow::bail!(
            "Invalid agent name: {}. Supported agents: jules-cloud, cursor-cloud",
            agent
        );
    }
    Ok(())
}

/// Validate repository name format (owner/repo)
fn validate_repo_name(repo: &str) -> Result<()> {
    if !repo.contains('/') {
        anyhow::bail!(
            "Invalid repository format: {}. Expected format: owner/repo (e.g., zah/dotfiles)",
            repo
        );
    }
    let parts: Vec<&str> = repo.split('/').collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
        anyhow::bail!(
            "Invalid repository format: {}. Expected format: owner/repo (e.g., zah/dotfiles)",
            repo
        );
    }
    Ok(())
}

/// Execute the CLI wrapper script and parse JSON response
///
/// This function invokes the TypeScript CLI wrapper using npx tsx and parses
/// the JSON output. It handles errors from both the process execution and
/// the application logic.
async fn execute_cli_wrapper<T: for<'de> Deserialize<'de>>(args: &[String]) -> Result<T> {
    // Find the script path relative to the workspace root
    // The CLI wrapper is located at: scripts/cloud-agents/cli-wrapper.ts
    let workspace_root = find_workspace_root()?;
    let script_path = workspace_root.join("scripts/cloud-agents/cli-wrapper.ts");

    if !script_path.exists() {
        anyhow::bail!("CLI wrapper script not found at: {}", script_path.display());
    }

    // Build command arguments
    let mut cmd_args = vec![script_path.to_string_lossy().to_string()];
    cmd_args.extend(args.iter().cloned());

    // Execute npx tsx
    let output = Command::new("npx")
        .arg("tsx")
        .args(&cmd_args)
        .output()
        .context("Failed to execute npx tsx. Is Node.js installed?")?;

    // Parse stdout as JSON
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // Check if command succeeded
    if !output.status.success() {
        // Try to parse error from stdout (CLI wrapper outputs JSON errors)
        if let Ok(response) = serde_json::from_str::<CliResponse<serde_json::Value>>(&stdout) {
            if !response.success {
                if let Some(error) = response.error {
                    anyhow::bail!("{}", error.message);
                }
            }
        }

        // Fallback to stderr if JSON parsing failed
        anyhow::bail!(
            "CLI wrapper failed with exit code {}\nStderr: {}",
            output.status.code().unwrap_or(-1),
            stderr
        );
    }

    // Parse response
    let response: CliResponse<T> = serde_json::from_str(&stdout).context(format!(
        "Failed to parse CLI wrapper response. Output: {}",
        stdout
    ))?;

    // Check success flag
    if !response.success {
        if let Some(error) = response.error {
            anyhow::bail!("{}", error.message);
        }
        anyhow::bail!("CLI wrapper returned success=false with no error message");
    }

    // Extract data
    response
        .data
        .ok_or_else(|| anyhow!("CLI wrapper returned success=true but no data"))
}

/// Find the workspace root directory
///
/// Searches upward from the current executable location for a directory
/// containing the scripts/cloud-agents folder.
fn find_workspace_root() -> Result<std::path::PathBuf> {
    // Start from current directory
    let mut current = std::env::current_dir()?;

    // Search upward for workspace root
    // Look for scripts/cloud-agents directory as indicator
    loop {
        let scripts_dir = current.join("scripts").join("cloud-agents");
        if scripts_dir.exists() && scripts_dir.is_dir() {
            return Ok(current);
        }

        // Try parent directory
        if let Some(parent) = current.parent() {
            current = parent.to_path_buf();
        } else {
            // Reached filesystem root without finding workspace
            anyhow::bail!(
                "Could not find workspace root. Please run from within the Agent Harbor workspace."
            );
        }
    }
}

impl AskExpertArgs {
    /// Execute ask-expert command
    ///
    /// Reads research brief from stdin, submits to chat service via browser automation,
    /// and outputs the response to stdout.
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self) -> Result<()> {
        // Read research brief from stdin
        let mut research_brief = String::new();
        io::stdin()
            .read_to_string(&mut research_brief)
            .context("Failed to read research brief from stdin")?;

        if research_brief.trim().is_empty() {
            anyhow::bail!("Research brief cannot be empty. Please provide input via stdin.");
        }

        // TODO: Implement actual chat service integration via browser automation
        // This will call the appropriate TypeScript chat service adapter based on self.service
        //
        // Expected flow:
        // 1. Determine which chat service adapter to use based on self.service
        // 2. Find the appropriate browser profile (if specified) or use default
        // 3. Launch browser automation to submit research brief
        // 4. Collect response (streaming or complete)
        // 5. Output response to stdout
        //
        // For now, return a placeholder error indicating the feature is not yet implemented

        eprintln!("ask-expert command structure created but not yet implemented");
        eprintln!("Service: {}", self.service);
        if let Some(profile) = &self.browser_profile {
            eprintln!("Browser profile: {}", profile);
        }
        eprintln!("Timeout: {} seconds", self.timeout);
        eprintln!("Streaming: {}", self.stream);
        eprintln!("Research brief length: {} chars", research_brief.len());

        anyhow::bail!(
            "The ask-expert command is not yet implemented. \
             This is a placeholder for the chat service integration via browser automation."
        )
    }
}
