// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud coding agent CLI commands
//!
//! This module provides CLI commands for interacting with cloud-based coding agents
//! and chat services. These agents run asynchronously in cloud VMs and create pull
//! requests, or provide research assistance via browser automation.
//!
//! The implementation wraps TypeScript adapters using Node.js/tsx for execution.

use agent_browser_profiles::{
    self, DiscoveredProfile, ProfileError, load_profile, resolve_profile_dir, resolve_profile_name,
};
use ah_core::nodejs_interpreter::find_electron_binary;
use anyhow::{Context, Result, anyhow};
use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tracing::{debug, trace, warn};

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
// JSON-RPC 2.0 Types for Electron Automation
// =============================================================================

/// JSON-RPC 2.0 request object for Electron automation.
/// Reference: https://www.jsonrpc.org/specification#request_object
#[derive(Debug, Serialize)]
struct JsonRpcRequest {
    jsonrpc: &'static str,
    method: String,
    params: serde_json::Value,
    id: u64,
}

impl JsonRpcRequest {
    fn new(method: impl Into<String>, params: serde_json::Value, id: u64) -> Self {
        Self {
            jsonrpc: "2.0",
            method: method.into(),
            params,
            id,
        }
    }
}

/// JSON-RPC 2.0 response object from Electron automation.
/// Reference: https://www.jsonrpc.org/specification#response_object
#[derive(Debug, Deserialize)]
struct JsonRpcResponse {
    #[allow(dead_code)]
    jsonrpc: String,
    #[serde(default)]
    result: Option<serde_json::Value>,
    #[serde(default)]
    error: Option<JsonRpcErrorObject>,
    id: Option<u64>,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Deserialize)]
struct JsonRpcErrorObject {
    code: i32,
    message: String,
    #[serde(default)]
    data: Option<serde_json::Value>,
}

/// JSON-RPC 2.0 notification (no id field).
#[derive(Debug, Deserialize)]
struct JsonRpcNotification {
    #[allow(dead_code)]
    jsonrpc: String,
    method: String,
    #[serde(default)]
    params: Option<serde_json::Value>,
}

/// Submit research brief request parameters (matching TypeScript SubmitResearchBriefRequest).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SubmitResearchBriefParams {
    provider: String,
    profile_path: String,
    research_brief: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<SubmitResearchBriefOptions>,
}

/// Options for submit research brief request.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SubmitResearchBriefOptions {
    timeout: u64,
    stream: bool,
}

/// Response from submitResearchBrief RPC method.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubmitResearchBriefResponse {
    #[allow(dead_code)]
    session_id: String,
    content: String,
    #[allow(dead_code)]
    model: Option<String>,
    #[allow(dead_code)]
    duration_ms: Option<u64>,
}

/// Streaming event from Electron RPC server.
/// These are sent as JSON-RPC notifications.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResearchBriefEvent {
    #[allow(dead_code)]
    session_id: String,
    event: ChatStreamEventJson,
}

/// Chat stream event types from Electron.
/// Matches TypeScript ChatStreamEventJson type.
#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum ChatStreamEventJson {
    Started {
        #[allow(dead_code)]
        timestamp: String,
        #[allow(dead_code)]
        model: Option<String>,
    },
    TextDelta {
        content: String,
    },
    ThinkingDelta {
        content: String,
        #[allow(dead_code)]
        summarized: bool,
    },
    Completed {
        #[allow(dead_code)]
        duration_ms: Option<u64>,
    },
    Failed {
        error: String,
        #[allow(dead_code)]
        error_code: Option<String>,
    },
    #[serde(other)]
    Unknown,
}

// =============================================================================
// Electron RPC Client
// =============================================================================

/// Client for communicating with Electron automation RPC server over stdio.
struct ElectronRpcClient {
    child: Child,
    next_id: AtomicU64,
}

impl ElectronRpcClient {
    /// Spawn Electron in automation mode and create an RPC client.
    ///
    /// # Arguments
    /// * `electron_path` - Path to the Electron binary
    /// * `profile_path` - Path to the browser profile directory
    fn spawn(electron_path: &std::path::Path, profile_path: &std::path::Path) -> Result<Self> {
        let child = Command::new(electron_path)
            .arg("--automation-mode")
            .arg(format!("--profile-path={}", profile_path.display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| {
                format!(
                    "Failed to spawn Electron at {}. Is the Agent Harbor GUI installed?",
                    electron_path.display()
                )
            })?;

        Ok(Self {
            child,
            next_id: AtomicU64::new(1),
        })
    }

    /// Wait for the "ready" notification from the RPC server.
    fn wait_for_ready(&mut self, timeout: Duration) -> Result<()> {
        let stdout = self.child.stdout.as_mut().ok_or_else(|| anyhow!("No stdout available"))?;
        let reader = BufReader::new(stdout);

        let start = std::time::Instant::now();
        for line in reader.lines() {
            if start.elapsed() > timeout {
                anyhow::bail!("Timeout waiting for Electron RPC server to be ready");
            }

            let line = line.context("Failed to read from Electron stdout")?;
            trace!(line = %line, "Received from Electron");

            // Try to parse as notification
            if let Ok(notification) = serde_json::from_str::<JsonRpcNotification>(&line) {
                if notification.method == "ready" {
                    debug!("Electron RPC server is ready");
                    return Ok(());
                }
            }
        }

        anyhow::bail!("Electron process exited before becoming ready")
    }

    /// Send a JSON-RPC request and collect the response.
    ///
    /// This method handles both the response and any streaming notifications.
    /// If streaming is enabled, events are written to stderr in real-time.
    ///
    /// Note: We intentionally use eprint!/eprintln! for streaming output because
    /// this is the designed user-facing behavior (streaming to stderr) rather than
    /// a logging concern that should go through tracing.
    #[allow(clippy::disallowed_methods)]
    fn call_submit_research_brief(
        &mut self,
        params: SubmitResearchBriefParams,
        stream_to_stderr: bool,
        timeout: Duration,
    ) -> Result<SubmitResearchBriefResponse> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let request =
            JsonRpcRequest::new("submitResearchBrief", serde_json::to_value(&params)?, id);

        // Send request
        let stdin = self.child.stdin.as_mut().ok_or_else(|| anyhow!("No stdin available"))?;
        let request_json = serde_json::to_string(&request)?;
        trace!(request = %request_json, "Sending RPC request");
        writeln!(stdin, "{}", request_json)?;
        stdin.flush()?;

        // Read responses and notifications
        let stdout = self.child.stdout.take().ok_or_else(|| anyhow!("No stdout available"))?;
        let reader = BufReader::new(stdout);

        let start = std::time::Instant::now();
        let mut accumulated_content = String::new();

        for line in reader.lines() {
            if start.elapsed() > timeout {
                anyhow::bail!(
                    "Timeout waiting for response from chat service. \
                     The request took longer than {} seconds.",
                    timeout.as_secs()
                );
            }

            let line = line.context("Failed to read from Electron stdout")?;
            trace!(line = %line, "Received from Electron");

            // First try to parse as a response (has id field)
            if let Ok(response) = serde_json::from_str::<JsonRpcResponse>(&line) {
                if response.id == Some(id) {
                    // This is our response
                    if let Some(error) = response.error {
                        return Err(anyhow!(
                            "RPC error (code {}): {}{}",
                            error.code,
                            error.message,
                            error.data.map(|d| format!("\nDetails: {}", d)).unwrap_or_default()
                        ));
                    }

                    if let Some(result) = response.result {
                        let response: SubmitResearchBriefResponse =
                            serde_json::from_value(result).context("Failed to parse response")?;
                        return Ok(response);
                    }

                    anyhow::bail!("RPC response has neither result nor error");
                }
            }

            // Try to parse as a notification
            if let Ok(notification) = serde_json::from_str::<JsonRpcNotification>(&line) {
                match notification.method.as_str() {
                    "researchBriefEvent" => {
                        if let Some(params) = notification.params {
                            if let Ok(event) =
                                serde_json::from_value::<ResearchBriefEvent>(params.clone())
                            {
                                // Handle streaming events
                                match &event.event {
                                    ChatStreamEventJson::TextDelta { content } => {
                                        accumulated_content.push_str(content);
                                        if stream_to_stderr {
                                            eprint!("{}", content);
                                            std::io::stderr().flush().ok();
                                        }
                                    }
                                    ChatStreamEventJson::ThinkingDelta { content, .. } => {
                                        if stream_to_stderr {
                                            // Show thinking in a different style
                                            eprint!("\x1b[2m{}\x1b[0m", content);
                                            std::io::stderr().flush().ok();
                                        }
                                    }
                                    ChatStreamEventJson::Started { model, .. } => {
                                        if stream_to_stderr {
                                            if let Some(m) = model {
                                                eprintln!("[Using model: {}]", m);
                                            }
                                        }
                                    }
                                    ChatStreamEventJson::Completed { .. } => {
                                        if stream_to_stderr {
                                            eprintln!(); // Newline after streaming content
                                        }
                                    }
                                    ChatStreamEventJson::Failed { error, .. } => {
                                        return Err(anyhow!("Chat service error: {}", error));
                                    }
                                    ChatStreamEventJson::Unknown => {
                                        trace!("Received unknown event type");
                                    }
                                }
                            }
                        }
                    }
                    "researchBriefStarting" => {
                        debug!("Research brief session starting");
                    }
                    "researchBriefAuthenticated" => {
                        debug!("Authenticated with chat service");
                    }
                    "researchBriefCompleted" => {
                        debug!("Research brief completed");
                    }
                    "researchBriefError" => {
                        if let Some(params) = notification.params {
                            let error_msg = params
                                .get("error")
                                .and_then(|e| e.as_str())
                                .unwrap_or("Unknown error");
                            return Err(anyhow!("Research brief error: {}", error_msg));
                        }
                    }
                    "researchBriefTimeout" => {
                        return Err(anyhow!("Research brief timed out in Electron"));
                    }
                    "sessionClosed" => {
                        debug!("Session closed");
                    }
                    other => {
                        trace!(method = %other, "Received unhandled notification");
                    }
                }
            }
        }

        anyhow::bail!("Electron process exited unexpectedly")
    }

    /// Gracefully shutdown the Electron process.
    fn shutdown(mut self) -> Result<()> {
        // Send shutdown request
        if let Some(stdin) = self.child.stdin.as_mut() {
            let request = JsonRpcRequest::new(
                "shutdown",
                serde_json::json!({}),
                self.next_id.fetch_add(1, Ordering::SeqCst),
            );
            if let Ok(json) = serde_json::to_string(&request) {
                let _ = writeln!(stdin, "{}", json);
                let _ = stdin.flush();
            }
        }

        // Wait briefly for graceful exit
        std::thread::sleep(Duration::from_millis(500));

        // Force kill if still running
        let _ = self.child.kill();
        let _ = self.child.wait();

        Ok(())
    }
}

impl Drop for ElectronRpcClient {
    fn drop(&mut self) {
        // Try to kill the child process if it's still running
        let _ = self.child.kill();
    }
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
    ///
    /// # Flow
    ///
    /// 1. Read research brief from stdin
    /// 2. Resolve browser profile (M0, already implemented)
    /// 3. Find Electron binary for automation
    /// 4. Spawn Electron in automation mode
    /// 5. Send submitResearchBrief RPC request
    /// 6. Collect streaming events (output to stderr if --stream)
    /// 7. Output final response to stdout
    ///
    /// # Exit Codes
    ///
    /// - 0: Success
    /// - 1: General error (profile not found, Electron not found, etc.)
    /// - 2: Authentication error
    /// - 3: Timeout error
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

        // Resolve browser profile
        // Priority: explicit --browser-profile > AGENT_BROWSER_PROFILE env > "default"
        let profile = self.resolve_browser_profile()?;

        debug!(
            profile_name = %profile.name,
            profile_path = %profile.path.display(),
            "Resolved browser profile"
        );

        // Validate the profile has appropriate login expectations for the selected service
        let expected_origin = self.service.expected_origin();
        let has_matching_login = profile
            .metadata
            .login_expectations
            .iter()
            .any(|exp| exp.origins.iter().any(|o| o.contains(expected_origin)));

        if !has_matching_login {
            warn!(
                service = %self.service,
                expected_origin = %expected_origin,
                "Profile may not be authenticated for {}. \
                 Consider running 'ah agent setup-browser-profile' first.",
                self.service
            );
        }

        // Find Electron binary
        let electron_path = find_electron_binary().map_err(|e| {
            anyhow!(
                "Could not find Electron binary: {}\n\n\
                 The ask-expert command requires the Agent Harbor GUI to be installed.\n\
                 Please install the GUI application or ensure Electron is available.",
                e
            )
        })?;

        debug!(electron_path = %electron_path.display(), "Found Electron binary");

        // Spawn Electron RPC client
        let mut client = ElectronRpcClient::spawn(&electron_path, &profile.path)?;

        // Wait for RPC server to be ready
        let ready_timeout = Duration::from_secs(30);
        client.wait_for_ready(ready_timeout).context(
            "Electron RPC server failed to become ready. \
             Check if the GUI is properly installed.",
        )?;

        // Prepare RPC request parameters
        let provider = self.service.to_provider_string();
        let params = SubmitResearchBriefParams {
            provider,
            profile_path: profile.path.to_string_lossy().to_string(),
            research_brief: research_brief.trim().to_string(),
            options: Some(SubmitResearchBriefOptions {
                timeout: self.timeout,
                stream: self.stream,
            }),
        };

        // Call RPC method with timeout
        let timeout = Duration::from_secs(self.timeout);
        let result = client.call_submit_research_brief(params, self.stream, timeout);

        // Shutdown Electron gracefully
        if let Err(e) = client.shutdown() {
            debug!(error = %e, "Error during Electron shutdown (non-fatal)");
        }

        // Handle result
        match result {
            Ok(response) => {
                // Output final response to stdout
                println!("{}", response.content);
                Ok(())
            }
            Err(e) => {
                // Check for specific error types for exit codes
                let error_str = e.to_string();
                if error_str.contains("Not authenticated")
                    || error_str.contains("AuthenticationFailed")
                {
                    anyhow::bail!(
                        "Authentication failed for {}. \
                         Please run 'ah agent setup-browser-profile' and log in to {}.",
                        self.service,
                        self.service.expected_origin()
                    );
                }
                if error_str.contains("timed out") || error_str.contains("Timeout") {
                    anyhow::bail!(
                        "Request timed out after {} seconds. \
                         Consider using --timeout to increase the timeout.",
                        self.timeout
                    );
                }
                Err(e)
            }
        }
    }

    /// Resolve the browser profile to use for this command.
    ///
    /// Resolution priority:
    /// 1. Explicit `--browser-profile` argument
    /// 2. `AGENT_BROWSER_PROFILE` environment variable
    /// 3. "default" profile name
    ///
    /// The profile directory is located using:
    /// 1. `AGENT_BROWSER_PROFILES_DIR` environment variable (if set)
    /// 2. Platform-specific default directory:
    ///    - macOS: `~/Library/Application Support/agent-browser-profiles`
    ///    - Linux: `$XDG_DATA_HOME/agent-browser-profiles` or `~/.local/share/agent-browser-profiles`
    ///    - Windows: `%APPDATA%/agent-browser-profiles`
    ///
    /// Returns the discovered profile with its path and metadata, or an error with
    /// helpful guidance on how to create the profile.
    fn resolve_browser_profile(&self) -> Result<DiscoveredProfile> {
        // Resolve profile name: explicit arg > env var > "default"
        let profile_name = resolve_profile_name(self.browser_profile.as_deref())
            .map_err(|e| Self::map_profile_error(e, self.browser_profile.as_deref()))?;

        // Resolve the profile directory path
        let profile_dir = resolve_profile_dir(Some(&profile_name))
            .map_err(|e| Self::map_profile_error(e, Some(&profile_name)))?;

        // Load and validate the profile
        let profile = load_profile(&profile_dir)
            .map_err(|e| Self::map_profile_error(e, Some(&profile_name)))?;

        Ok(profile)
    }

    /// Convert a ProfileError into a user-friendly anyhow::Error with helpful guidance.
    fn map_profile_error(error: ProfileError, profile_name: Option<&str>) -> anyhow::Error {
        match error {
            ProfileError::InvalidProfileName(name) => {
                anyhow!(
                    "Invalid browser profile name '{}'. \
                     Profile names must be lowercase slugs (a-z, 0-9, hyphens, underscores), \
                     1-63 characters, starting with a letter or digit.",
                    name
                )
            }
            ProfileError::InvalidBaseDir(detail) => {
                anyhow!(
                    "Invalid browser profiles directory: {}. \
                     The {} environment variable must be an absolute path.",
                    detail,
                    agent_browser_profiles::ENV_BASE_DIR
                )
            }
            ProfileError::ProfileDirMissing(path) => {
                let name = profile_name.unwrap_or("default");
                anyhow!(
                    "Browser profile '{}' not found at: {}\n\n\
                     To create this profile:\n\
                     1. Run: ah agent setup-browser-profile {}\n\
                     2. Log in to the required service in the opened browser\n\
                     3. Close the browser when done\n\n\
                     Or set {} to use a different profile, \
                     or set {} to use a custom profiles directory.",
                    name,
                    path.display(),
                    name,
                    agent_browser_profiles::ENV_DEFAULT_PROFILE,
                    agent_browser_profiles::ENV_BASE_DIR
                )
            }
            ProfileError::MetadataMissing(path) => {
                let name = profile_name.unwrap_or("unknown");
                anyhow!(
                    "Browser profile '{}' is incomplete: metadata.json not found at {}\n\n\
                     The profile directory exists but is missing its metadata file. \
                     This may indicate a corrupted or manually created profile.\n\n\
                     To fix:\n\
                     1. Delete the profile directory and recreate it: ah agent setup-browser-profile {}\n\
                     2. Or manually create a valid metadata.json file",
                    name,
                    path.display(),
                    name
                )
            }
            ProfileError::MetadataIo { path, source } => {
                anyhow!(
                    "Failed to read browser profile metadata at {}: {}\n\n\
                     Check file permissions and ensure the file is readable.",
                    path.display(),
                    source
                )
            }
            ProfileError::MetadataParse { path, source } => {
                anyhow!(
                    "Invalid browser profile metadata at {}: {}\n\n\
                     The metadata.json file exists but contains invalid JSON. \
                     Please fix the JSON syntax or recreate the profile.",
                    path.display(),
                    source
                )
            }
            ProfileError::MetadataInvalid { path, reason } => {
                anyhow!(
                    "Browser profile metadata validation failed at {}: {}\n\n\
                     The metadata.json file has invalid content. \
                     Please fix the validation error or recreate the profile.",
                    path.display(),
                    reason
                )
            }
            ProfileError::Io(source) => {
                anyhow!("Filesystem error while loading browser profile: {}", source)
            }
        }
    }
}

impl ChatService {
    /// Get the expected origin domain for this chat service.
    ///
    /// Used to validate that a browser profile has login expectations
    /// for the requested service.
    fn expected_origin(&self) -> &'static str {
        match self {
            ChatService::ChatGpt => "chatgpt.com",
            ChatService::Claude => "claude.ai",
            ChatService::Gemini => "gemini.google.com",
            ChatService::Grok => "grok.com",
        }
    }

    /// Convert to the provider string expected by the Electron RPC server.
    ///
    /// These strings must match the `ProviderType` in automation-rpc.ts.
    fn to_provider_string(self) -> String {
        match self {
            ChatService::ChatGpt => "chatgpt".to_string(),
            ChatService::Claude => "claude".to_string(),
            ChatService::Gemini => "gemini".to_string(),
            ChatService::Grok => "grok".to_string(),
        }
    }
}

// =============================================================================
// Tests for Profile Resolution
// =============================================================================

#[cfg(test)]
mod profile_resolution_tests {
    use super::*;
    use agent_browser_profiles::{
        ENV_BASE_DIR, ENV_DEFAULT_PROFILE, LoginExpectation, METADATA_FILE_NAME, ProfileMetadata,
    };
    use chrono::Utc;
    use std::env;
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;
    use tempfile::TempDir;

    /// RAII guard for temporarily setting environment variables in tests.
    /// Restores original values on drop.
    struct EnvGuard {
        previous: Vec<(String, Option<String>)>,
    }

    impl EnvGuard {
        fn set(vars: &[(&str, Option<&str>)]) -> Self {
            let mut previous = Vec::with_capacity(vars.len());
            for (key, value) in vars {
                previous.push((key.to_string(), env::var(key).ok()));
                match value {
                    Some(val) => env::set_var(key, val),
                    None => env::remove_var(key),
                }
            }
            Self { previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.previous.drain(..) {
                match value {
                    Some(v) => env::set_var(&key, v),
                    None => env::remove_var(&key),
                }
            }
        }
    }

    /// Write a test log file for debugging test failures.
    fn write_log(test_name: &str) -> PathBuf {
        let timestamp = Utc::now().timestamp_nanos_opt().expect("timestamp within range");
        let path = env::temp_dir().join(format!(
            "cloud-coding-profile-resolution-{test_name}-{timestamp}.log"
        ));
        let mut file = std::fs::File::create(&path).expect("log file");
        writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
        path
    }

    /// Create sample metadata for a profile with login expectations.
    fn sample_metadata(name: &str, origin: &str, username: &str) -> ProfileMetadata {
        ProfileMetadata {
            schema_version: 1,
            profile_name: name.to_string(),
            description: Some("Sample test profile".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            created_by: vec!["test-suite".to_string(), "v0".to_string()],
            login_expectations: vec![LoginExpectation {
                origins: vec![origin.to_string()],
                username: username.to_string(),
            }],
        }
    }

    /// Write a profile directory with metadata.
    fn write_profile(dir: &std::path::Path, metadata: &ProfileMetadata) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(METADATA_FILE_NAME);
        fs::write(&path, serde_json::to_string_pretty(metadata).unwrap()).unwrap();
        path
    }

    /// Create AskExpertArgs with the specified browser profile.
    fn create_ask_expert_args(browser_profile: Option<String>) -> AskExpertArgs {
        AskExpertArgs {
            service: ChatService::ChatGpt,
            browser_profile,
            timeout: 300,
            stream: false,
        }
    }

    /// Verifies that explicit --browser-profile resolves correctly.
    ///
    /// When a user specifies `--browser-profile my-profile`, the command should
    /// resolve to that specific profile in the profiles directory.
    #[test]
    fn test_profile_resolution_explicit() {
        let _log_path = write_log("test_profile_resolution_explicit");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        fs::create_dir_all(&base).unwrap();
        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, Some(base.to_str().unwrap())),
            (ENV_DEFAULT_PROFILE, None),
        ]);

        // Create the profile
        let profile_dir = base.join("my-profile");
        write_profile(
            &profile_dir,
            &sample_metadata("my-profile", "https://chatgpt.com", "alice@example.com"),
        );

        // Resolve with explicit profile name
        let args = create_ask_expert_args(Some("my-profile".to_string()));
        let result = args.resolve_browser_profile();

        assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
        let profile = result.unwrap();
        assert_eq!(profile.name, "my-profile");
        assert_eq!(profile.path, profile_dir);
        assert_eq!(
            profile.metadata.login_expectations[0].username,
            "alice@example.com"
        );
    }

    /// Verifies that default profile is used when not specified.
    ///
    /// When no --browser-profile is specified and AGENT_BROWSER_PROFILE is not set,
    /// the command should resolve to the "default" profile.
    #[test]
    fn test_profile_resolution_default() {
        let _log_path = write_log("test_profile_resolution_default");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        fs::create_dir_all(&base).unwrap();
        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, Some(base.to_str().unwrap())),
            (ENV_DEFAULT_PROFILE, None),
        ]);

        // Create the default profile
        let profile_dir = base.join("default");
        write_profile(
            &profile_dir,
            &sample_metadata("default", "https://chatgpt.com", "bob@example.com"),
        );

        // Resolve without specifying profile (should use "default")
        let args = create_ask_expert_args(None);
        let result = args.resolve_browser_profile();

        assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
        let profile = result.unwrap();
        assert_eq!(profile.name, "default");
        assert_eq!(profile.path, profile_dir);
    }

    /// Verifies helpful error for non-existent profile.
    ///
    /// When the requested profile does not exist, the error message should:
    /// - Identify which profile was not found
    /// - Show the path where it was expected
    /// - Provide guidance on how to create the profile
    #[test]
    fn test_profile_resolution_missing() {
        let _log_path = write_log("test_profile_resolution_missing");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        fs::create_dir_all(&base).unwrap();
        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, Some(base.to_str().unwrap())),
            (ENV_DEFAULT_PROFILE, None),
        ]);

        // Do NOT create the profile - we want to test the error case

        let args = create_ask_expert_args(Some("nonexistent-profile".to_string()));
        let result = args.resolve_browser_profile();

        assert!(result.is_err(), "Expected Err, got: {:?}", result.ok());
        let error = result.unwrap_err();
        let error_msg = error.to_string();

        // Verify the error message contains helpful information
        assert!(
            error_msg.contains("nonexistent-profile"),
            "Error should mention the profile name: {}",
            error_msg
        );
        assert!(
            error_msg.contains("not found"),
            "Error should indicate profile was not found: {}",
            error_msg
        );
        assert!(
            error_msg.contains("setup-browser-profile"),
            "Error should suggest how to create the profile: {}",
            error_msg
        );
    }

    /// Verifies AGENT_BROWSER_PROFILES_DIR is respected.
    ///
    /// When AGENT_BROWSER_PROFILES_DIR is set, profiles should be resolved
    /// from that directory instead of the platform default.
    #[test]
    fn test_profile_resolution_env_var() {
        let _log_path = write_log("test_profile_resolution_env_var");
        let temp = TempDir::new().unwrap();

        // Create a custom profiles directory in a non-default location
        let custom_base = temp.path().join("custom-profiles-location");
        fs::create_dir_all(&custom_base).unwrap();

        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, Some(custom_base.to_str().unwrap())),
            (ENV_DEFAULT_PROFILE, None),
        ]);

        // Create a profile in the custom location
        let profile_dir = custom_base.join("work-profile");
        write_profile(
            &profile_dir,
            &sample_metadata("work-profile", "https://chatgpt.com", "work@example.com"),
        );

        let args = create_ask_expert_args(Some("work-profile".to_string()));
        let result = args.resolve_browser_profile();

        assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
        let profile = result.unwrap();
        assert_eq!(profile.name, "work-profile");
        // Verify the profile was resolved from the custom location
        assert!(
            profile.path.starts_with(&custom_base),
            "Profile should be in custom location: {:?}",
            profile.path
        );
    }

    /// Verifies AGENT_BROWSER_PROFILE env var overrides default profile name.
    ///
    /// When AGENT_BROWSER_PROFILE is set and no --browser-profile is specified,
    /// the env var value should be used instead of "default".
    #[test]
    fn test_profile_resolution_default_env_override() {
        let _log_path = write_log("test_profile_resolution_default_env_override");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        fs::create_dir_all(&base).unwrap();

        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, Some(base.to_str().unwrap())),
            (ENV_DEFAULT_PROFILE, Some("env-default")),
        ]);

        // Create the env-specified default profile
        let profile_dir = base.join("env-default");
        write_profile(
            &profile_dir,
            &sample_metadata("env-default", "https://chatgpt.com", "env@example.com"),
        );

        // Resolve without specifying profile (should use AGENT_BROWSER_PROFILE)
        let args = create_ask_expert_args(None);
        let result = args.resolve_browser_profile();

        assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
        let profile = result.unwrap();
        assert_eq!(profile.name, "env-default");
    }

    /// Verifies that explicit --browser-profile takes precedence over env var.
    ///
    /// Even when AGENT_BROWSER_PROFILE is set, explicit --browser-profile should win.
    #[test]
    fn test_profile_resolution_explicit_overrides_env() {
        let _log_path = write_log("test_profile_resolution_explicit_overrides_env");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        fs::create_dir_all(&base).unwrap();

        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, Some(base.to_str().unwrap())),
            (ENV_DEFAULT_PROFILE, Some("env-default")),
        ]);

        // Create both profiles
        write_profile(
            &base.join("env-default"),
            &sample_metadata("env-default", "https://chatgpt.com", "env@example.com"),
        );
        let explicit_dir = base.join("explicit-choice");
        write_profile(
            &explicit_dir,
            &sample_metadata(
                "explicit-choice",
                "https://chatgpt.com",
                "explicit@example.com",
            ),
        );

        // Resolve with explicit profile name - should override env var
        let args = create_ask_expert_args(Some("explicit-choice".to_string()));
        let result = args.resolve_browser_profile();

        assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
        let profile = result.unwrap();
        assert_eq!(profile.name, "explicit-choice");
    }

    /// Verifies invalid profile name produces helpful error.
    #[test]
    fn test_profile_resolution_invalid_name() {
        let _log_path = write_log("test_profile_resolution_invalid_name");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        fs::create_dir_all(&base).unwrap();

        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, Some(base.to_str().unwrap())),
            (ENV_DEFAULT_PROFILE, None),
        ]);

        // Try to resolve an invalid profile name (uppercase not allowed)
        let args = create_ask_expert_args(Some("INVALID-UPPERCASE".to_string()));
        let result = args.resolve_browser_profile();

        assert!(result.is_err(), "Expected Err, got: {:?}", result.ok());
        let error = result.unwrap_err();
        let error_msg = error.to_string();

        assert!(
            error_msg.contains("Invalid browser profile name"),
            "Error should indicate invalid name: {}",
            error_msg
        );
        assert!(
            error_msg.contains("lowercase"),
            "Error should mention lowercase requirement: {}",
            error_msg
        );
    }

    /// Verifies profile with missing metadata.json produces helpful error.
    #[test]
    fn test_profile_resolution_missing_metadata() {
        let _log_path = write_log("test_profile_resolution_missing_metadata");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        fs::create_dir_all(&base).unwrap();

        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, Some(base.to_str().unwrap())),
            (ENV_DEFAULT_PROFILE, None),
        ]);

        // Create profile directory but NOT the metadata file
        let profile_dir = base.join("incomplete-profile");
        fs::create_dir_all(&profile_dir).unwrap();

        let args = create_ask_expert_args(Some("incomplete-profile".to_string()));
        let result = args.resolve_browser_profile();

        assert!(result.is_err(), "Expected Err, got: {:?}", result.ok());
        let error = result.unwrap_err();
        let error_msg = error.to_string();

        assert!(
            error_msg.contains("incomplete"),
            "Error should indicate incomplete profile: {}",
            error_msg
        );
        assert!(
            error_msg.contains("metadata"),
            "Error should mention missing metadata: {}",
            error_msg
        );
    }

    /// Verifies ChatService::expected_origin returns correct domains.
    #[test]
    fn test_chat_service_expected_origins() {
        let _log_path = write_log("test_chat_service_expected_origins");

        assert_eq!(ChatService::ChatGpt.expected_origin(), "chatgpt.com");
        assert_eq!(ChatService::Claude.expected_origin(), "claude.ai");
        assert_eq!(ChatService::Gemini.expected_origin(), "gemini.google.com");
        assert_eq!(ChatService::Grok.expected_origin(), "grok.com");
    }
}

// =============================================================================
// Tests for Ask-Expert RPC Client
// =============================================================================

#[cfg(test)]
mod ask_expert_tests {
    use super::*;
    use chrono::Utc;
    use std::env;
    use std::io::Write;
    use std::path::PathBuf;

    /// Write a test log file for debugging test failures.
    fn write_log(test_name: &str) -> PathBuf {
        let timestamp = Utc::now().timestamp_nanos_opt().expect("timestamp within range");
        let path = env::temp_dir().join(format!("ask-expert-{test_name}-{timestamp}.log"));
        let mut file = std::fs::File::create(&path).expect("log file");
        writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
        path
    }

    /// Verifies ChatService::to_provider_string returns correct provider names.
    ///
    /// These provider strings must match the ProviderType enum in automation-rpc.ts.
    #[test]
    fn test_chat_service_to_provider_string() {
        let _log_path = write_log("test_chat_service_to_provider_string");

        assert_eq!(ChatService::ChatGpt.to_provider_string(), "chatgpt");
        assert_eq!(ChatService::Claude.to_provider_string(), "claude");
        assert_eq!(ChatService::Gemini.to_provider_string(), "gemini");
        assert_eq!(ChatService::Grok.to_provider_string(), "grok");
    }

    /// Verifies JSON-RPC request serialization format.
    ///
    /// The request must follow JSON-RPC 2.0 spec: jsonrpc, method, params, id.
    #[test]
    fn test_json_rpc_request_serialization() {
        let _log_path = write_log("test_json_rpc_request_serialization");

        let request = JsonRpcRequest::new(
            "submitResearchBrief",
            serde_json::json!({"provider": "claude", "researchBrief": "test"}),
            42,
        );

        let json = serde_json::to_string(&request).expect("serialize");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse");

        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["method"], "submitResearchBrief");
        assert_eq!(parsed["id"], 42);
        assert_eq!(parsed["params"]["provider"], "claude");
        assert_eq!(parsed["params"]["researchBrief"], "test");
    }

    /// Verifies JSON-RPC response deserialization for success case.
    #[test]
    fn test_json_rpc_response_success_deserialization() {
        let _log_path = write_log("test_json_rpc_response_success_deserialization");

        let json = r#"{
            "jsonrpc": "2.0",
            "result": {"sessionId": "abc-123", "content": "Hello world", "model": "claude-3"},
            "id": 1
        }"#;

        let response: JsonRpcResponse = serde_json::from_str(json).expect("deserialize");

        assert_eq!(response.id, Some(1));
        assert!(response.error.is_none());
        assert!(response.result.is_some());

        let result = response.result.unwrap();
        assert_eq!(result["sessionId"], "abc-123");
        assert_eq!(result["content"], "Hello world");
    }

    /// Verifies JSON-RPC response deserialization for error case.
    #[test]
    fn test_json_rpc_response_error_deserialization() {
        let _log_path = write_log("test_json_rpc_response_error_deserialization");

        let json = r#"{
            "jsonrpc": "2.0",
            "error": {"code": -32003, "message": "Not authenticated"},
            "id": 1
        }"#;

        let response: JsonRpcResponse = serde_json::from_str(json).expect("deserialize");

        assert_eq!(response.id, Some(1));
        assert!(response.result.is_none());
        assert!(response.error.is_some());

        let error = response.error.unwrap();
        assert_eq!(error.code, -32003);
        assert_eq!(error.message, "Not authenticated");
    }

    /// Verifies JSON-RPC notification deserialization.
    #[test]
    fn test_json_rpc_notification_deserialization() {
        let _log_path = write_log("test_json_rpc_notification_deserialization");

        let json = r#"{
            "jsonrpc": "2.0",
            "method": "researchBriefEvent",
            "params": {"sessionId": "abc-123", "event": {"event": "text_delta", "content": "Hello"}}
        }"#;

        let notification: JsonRpcNotification = serde_json::from_str(json).expect("deserialize");

        assert_eq!(notification.method, "researchBriefEvent");
        assert!(notification.params.is_some());
    }

    /// Verifies ChatStreamEventJson text_delta deserialization.
    #[test]
    fn test_chat_stream_event_text_delta() {
        let _log_path = write_log("test_chat_stream_event_text_delta");

        let json = r#"{"event": "text_delta", "content": "Hello world"}"#;
        let event: ChatStreamEventJson = serde_json::from_str(json).expect("deserialize");

        match event {
            ChatStreamEventJson::TextDelta { content } => {
                assert_eq!(content, "Hello world");
            }
            _ => panic!("Expected TextDelta event"),
        }
    }

    /// Verifies ChatStreamEventJson thinking_delta deserialization.
    #[test]
    fn test_chat_stream_event_thinking_delta() {
        let _log_path = write_log("test_chat_stream_event_thinking_delta");

        let json = r#"{"event": "thinking_delta", "content": "Reasoning...", "summarized": false}"#;
        let event: ChatStreamEventJson = serde_json::from_str(json).expect("deserialize");

        match event {
            ChatStreamEventJson::ThinkingDelta {
                content,
                summarized,
            } => {
                assert_eq!(content, "Reasoning...");
                assert!(!summarized);
            }
            _ => panic!("Expected ThinkingDelta event"),
        }
    }

    /// Verifies ChatStreamEventJson completed deserialization.
    #[test]
    fn test_chat_stream_event_completed() {
        let _log_path = write_log("test_chat_stream_event_completed");

        let json = r#"{"event": "completed", "duration_ms": 5000}"#;
        let event: ChatStreamEventJson = serde_json::from_str(json).expect("deserialize");

        match event {
            ChatStreamEventJson::Completed { duration_ms } => {
                assert_eq!(duration_ms, Some(5000));
            }
            _ => panic!("Expected Completed event"),
        }
    }

    /// Verifies ChatStreamEventJson failed deserialization.
    #[test]
    fn test_chat_stream_event_failed() {
        let _log_path = write_log("test_chat_stream_event_failed");

        let json =
            r#"{"event": "failed", "error": "Rate limit exceeded", "error_code": "RATE_LIMIT"}"#;
        let event: ChatStreamEventJson = serde_json::from_str(json).expect("deserialize");

        match event {
            ChatStreamEventJson::Failed { error, error_code } => {
                assert_eq!(error, "Rate limit exceeded");
                assert_eq!(error_code, Some("RATE_LIMIT".to_string()));
            }
            _ => panic!("Expected Failed event"),
        }
    }

    /// Verifies ChatStreamEventJson handles unknown event types gracefully.
    #[test]
    fn test_chat_stream_event_unknown() {
        let _log_path = write_log("test_chat_stream_event_unknown");

        let json = r#"{"event": "some_future_event", "data": "value"}"#;
        let event: ChatStreamEventJson = serde_json::from_str(json).expect("deserialize");

        match event {
            ChatStreamEventJson::Unknown => {
                // Expected - unknown events are handled gracefully
            }
            _ => panic!("Expected Unknown event for unrecognized event types"),
        }
    }

    /// Verifies SubmitResearchBriefParams serialization with camelCase.
    ///
    /// The Electron RPC server expects camelCase field names.
    #[test]
    fn test_submit_research_brief_params_serialization() {
        let _log_path = write_log("test_submit_research_brief_params_serialization");

        let params = SubmitResearchBriefParams {
            provider: "claude".to_string(),
            profile_path: "/path/to/profile".to_string(),
            research_brief: "What is the meaning of life?".to_string(),
            options: Some(SubmitResearchBriefOptions {
                timeout: 300,
                stream: true,
            }),
        };

        let json = serde_json::to_string(&params).expect("serialize");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse");

        // Verify camelCase field names
        assert_eq!(parsed["provider"], "claude");
        assert_eq!(parsed["profilePath"], "/path/to/profile");
        assert_eq!(parsed["researchBrief"], "What is the meaning of life?");
        assert_eq!(parsed["options"]["timeout"], 300);
        assert_eq!(parsed["options"]["stream"], true);
    }

    /// Verifies SubmitResearchBriefResponse deserialization with camelCase.
    #[test]
    fn test_submit_research_brief_response_deserialization() {
        let _log_path = write_log("test_submit_research_brief_response_deserialization");

        let json = r#"{
            "sessionId": "ses-12345",
            "content": "The answer is 42.",
            "model": "claude-3-opus",
            "durationMs": 1234
        }"#;

        let response: SubmitResearchBriefResponse =
            serde_json::from_str(json).expect("deserialize");

        assert_eq!(response.session_id, "ses-12345");
        assert_eq!(response.content, "The answer is 42.");
        assert_eq!(response.model, Some("claude-3-opus".to_string()));
        assert_eq!(response.duration_ms, Some(1234));
    }

    /// Verifies ResearchBriefEvent deserialization.
    #[test]
    fn test_research_brief_event_deserialization() {
        let _log_path = write_log("test_research_brief_event_deserialization");

        let json = r#"{
            "sessionId": "ses-abc",
            "event": {"event": "text_delta", "content": "Hello"}
        }"#;

        let event: ResearchBriefEvent = serde_json::from_str(json).expect("deserialize");

        assert_eq!(event.session_id, "ses-abc");
        match event.event {
            ChatStreamEventJson::TextDelta { content } => {
                assert_eq!(content, "Hello");
            }
            _ => panic!("Expected TextDelta event"),
        }
    }
}
