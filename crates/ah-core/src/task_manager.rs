// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task Manager - Abstract Task Launching Interface
//!
//! This module defines the `TaskManager` trait that abstracts task launching
//! functionality across different execution modes (local, remote, mock).
//!
//! ## Architecture Overview
//!
//! The TaskManager trait provides a clean abstraction for launching tasks,
//! allowing the ViewModel to be decoupled from the specifics of task execution.
//! Different implementations handle local execution, remote REST API calls,
//! and mock testing scenarios.
//!
//! ## Design Principles
//!
//! ### Location and Dependencies
//!
//! The `TaskManager` trait is intentionally located in `ah-core` because:
//!
//! 1. **ah-core contains everything necessary for task execution**: Whether
//!    executing tasks locally through multiplexers or remotely via REST APIs,
//!    ah-core provides the full execution environment and coordination logic.
//!
//! 2. **ah-core implements TaskManager for all execution modes**: It contains
//!    implementations that use local multiplexers (`LocalTaskManager`) and
//!    REST API clients (`GenericRestTaskManager`).
//!
//! 3. **The RestApiClient trait stays in ah-core**: It defines a subset of REST
//!    API features that ah-core needs for task execution. This trait abstracts
//!    the HTTP client implementation, allowing ah-core to work with both real
//!    REST clients and mock clients for testing.
//!
//! ### Separation from REST Client Crate
//!
//! The `ah-rest-client` crate intentionally does NOT implement the `TaskManager`
//! trait to maintain minimal dependencies. This design allows:
//!
//! 1. **Third-party usage**: External software can use `ah-rest-client` to
//!    interact with Agent Harbor APIs without pulling in the heavy dependencies
//!    of ah-core (multiplexers, local execution, database, etc.).
//!
//! 2. **Clean dependency boundaries**: ah-core depends on ah-rest-client for
//!    HTTP communication, but ah-rest-client does not depend on ah-core.
//!
//! 3. **Flexible composition**: ah-core can compose TaskManager implementations
//!    that use the REST client, while the REST client remains a lightweight
//!    HTTP library.
//!
//! ## Usage in MVVM Architecture
//!
//! The ViewModel holds a reference to a TaskManager and calls `launch_task()`
//! when the user initiates task creation. The TaskManager handles the actual
//! execution details and returns a result that the ViewModel can translate
//! into domain messages for the Model.

use ah_domain_types::McpServerConfig;
use ah_domain_types::SplitMode;
use ah_domain_types::{
    AgentChoice, AgentOutputConfig, LogLevel, TaskExecution, TaskInfo, TaskState, ToolStatus,
};
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
use ah_local_db::models::DraftRecord;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use tracing::debug;

pub(crate) fn agent_choices_from_persisted_draft(raw: &str) -> Result<Vec<AgentChoice>, String> {
    match ah_rest_api_contract::decode_persisted_draft(raw)? {
        ah_rest_api_contract::PersistedDraftModels::Legacy(agents) => Ok(agents),
        ah_rest_api_contract::PersistedDraftModels::Draft(draft) => draft
            .agents
            .into_iter()
            .map(|agent| {
                let software =
                    AgentSoftware::from_str_flexible(&agent.agent_type).ok_or_else(|| {
                        format!(
                            "unknown agent type in persisted draft: {}",
                            agent.agent_type
                        )
                    })?;
                Ok(AgentChoice {
                    agent: AgentSoftwareBuild {
                        software,
                        version: agent.version,
                    },
                    model: String::new(),
                    count: agent.instances,
                    settings: Default::default(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                    tier: None,
                })
            })
            .collect(),
    }
}

/// Result of a draft task save operation
// WHY: Serialize/Deserialize required so the daemon control-plane RPC
// (M4) can ferry this over a JSON-in-SSZ wire envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SaveDraftResult {
    /// The draft was successfully saved
    Success,
    /// The save operation failed with an error message
    Failure { error: String },
}

/// Starting point for task execution - defines where to start the task from
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartingPoint {
    /// Start from a repository branch (traditional approach)
    RepositoryBranch { repository: String, branch: String },
    /// Start from a specific repository commit
    RepositoryCommit { repository: String, commit: String },
    /// Start from a filesystem snapshot
    FilesystemSnapshot { snapshot_id: String },
}

/// Parameters for launching a task
// WHY: Serialize/Deserialize required so the daemon control-plane RPC
// (M4) can ferry this over a JSON-in-SSZ wire envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskLaunchParams {
    starting_point: StartingPoint,
    working_copy_mode: crate::WorkingCopyMode,
    description: String,
    models: Vec<AgentChoice>,
    agent_type: AgentSoftware,
    split_mode: SplitMode,
    focus: bool,
    record: bool,
    task_id: String,

    // Output configuration (required)
    output_config: AgentOutputConfig,

    // Advanced launch options
    sandbox_profile: Option<String>,
    fs_snapshots: Option<String>,
    devcontainer_path: Option<String>,
    allow_egress: Option<bool>,
    allow_containers: Option<bool>,
    allow_vms: Option<bool>,
    allow_web_search: Option<bool>,
    interactive_mode: Option<bool>,
    record_output: Option<bool>,
    timeout: Option<String>,
    llm_provider: Option<String>,
    environment_variables: Option<Vec<(String, String)>>,
    delivery_method: Option<String>,
    target_branch: Option<String>,
    create_task_files: Option<bool>,
    create_metadata_commits: Option<bool>,
    notifications: Option<bool>,
    labels: Option<Vec<(String, String)>>,
    fleet: Option<String>,
    mcp_servers: Option<Vec<McpServerConfig>>,
    /// Run in headless mode (no TTY required, useful for tests)
    headless: bool,
    /// Human-readable title for the task, used for tmux window names.
    /// Derived from the dashboard card title (e.g. first line of description).
    title: Option<String>,
    /// Workspace isolation mode for arena launches.
    ///
    /// When set, the arena workspace setup in `local_task_manager` uses this mode
    /// instead of hardcoding `CowOverlay`. Defaults to `CowOverlay` when arena
    /// mode is enabled and the user hasn't explicitly selected a different mode.
    /// When `InPlace`, workspace isolation is skipped entirely (shared directory).
    arena_workspace_mode: Option<ah_fs_snapshots_traits::WorkingCopyMode>,
}

/// Builder for TaskLaunchParams
#[derive(Debug, Clone)]
pub struct TaskLaunchParamsBuilder {
    starting_point: Option<StartingPoint>,
    working_copy_mode: Option<crate::WorkingCopyMode>,
    description: Option<String>,
    models: Option<Vec<AgentChoice>>,
    agent_type: Option<AgentSoftware>,
    split_mode: Option<SplitMode>,
    focus: Option<bool>,
    record: Option<bool>,
    task_id: Option<String>,

    // Output configuration
    output_config: Option<AgentOutputConfig>,

    // Advanced launch options
    sandbox_profile: Option<String>,
    fs_snapshots: Option<String>,
    devcontainer_path: Option<String>,
    allow_egress: Option<bool>,
    allow_containers: Option<bool>,
    allow_vms: Option<bool>,
    allow_web_search: Option<bool>,
    interactive_mode: Option<bool>,
    record_output: Option<bool>,
    timeout: Option<String>,
    llm_provider: Option<String>,
    environment_variables: Option<Vec<(String, String)>>,
    delivery_method: Option<String>,
    target_branch: Option<String>,
    create_task_files: Option<bool>,
    create_metadata_commits: Option<bool>,
    notifications: Option<bool>,
    labels: Option<Vec<(String, String)>>,
    fleet: Option<String>,
    mcp_servers: Option<Vec<McpServerConfig>>,
    /// Run in headless mode (no TTY required, useful for tests)
    headless: Option<bool>,
    /// Human-readable title for tmux window naming
    title: Option<String>,
    /// Workspace isolation mode for arena launches (see TaskLaunchParams).
    arena_workspace_mode: Option<ah_fs_snapshots_traits::WorkingCopyMode>,
}

impl TaskLaunchParams {
    /// Create a new builder for TaskLaunchParams
    pub fn builder() -> TaskLaunchParamsBuilder {
        TaskLaunchParamsBuilder::new()
    }

    /// Get the starting point
    pub fn starting_point(&self) -> &StartingPoint {
        &self.starting_point
    }

    /// Get the working copy mode
    pub fn working_copy_mode(&self) -> &crate::WorkingCopyMode {
        &self.working_copy_mode
    }

    /// Get the repository (for backward compatibility, extracts from starting_point)
    pub fn repository(&self) -> &str {
        match &self.starting_point {
            StartingPoint::RepositoryBranch { repository, .. } => repository,
            StartingPoint::RepositoryCommit { repository, .. } => repository,
            StartingPoint::FilesystemSnapshot { .. } => "",
        }
    }

    /// Get the branch (for backward compatibility, extracts from starting_point)
    pub fn branch(&self) -> &str {
        match &self.starting_point {
            StartingPoint::RepositoryBranch { branch, .. } => branch,
            StartingPoint::RepositoryCommit { .. } => "",
            StartingPoint::FilesystemSnapshot { .. } => "",
        }
    }

    /// Get the description
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Get the models
    pub fn models(&self) -> &[AgentChoice] {
        &self.models
    }

    /// Get the agent type
    pub fn agent_type(&self) -> &AgentSoftware {
        &self.agent_type
    }

    /// Get the split mode
    pub fn split_mode(&self) -> &SplitMode {
        &self.split_mode
    }

    /// Get the focus setting
    pub fn focus(&self) -> bool {
        self.focus
    }

    /// Get the record setting
    pub fn record(&self) -> bool {
        self.record
    }

    /// Get the task ID
    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    /// Replace the task id in-place. Used by `SessionLauncher` to derive
    /// per-session ids from a multi-model launch.
    pub fn set_task_id(&mut self, task_id: String) {
        self.task_id = task_id;
    }

    /// Replace the models in-place. Used by `SessionLauncher` to fan a
    /// multi-model launch out into per-session prepare_session calls.
    pub fn set_models(&mut self, models: Vec<AgentChoice>) {
        self.models = models;
    }

    // Advanced launch options getters
    pub fn sandbox_profile(&self) -> Option<&str> {
        self.sandbox_profile.as_deref()
    }

    pub fn fs_snapshots(&self) -> Option<&str> {
        self.fs_snapshots.as_deref()
    }

    pub fn devcontainer_path(&self) -> Option<&str> {
        self.devcontainer_path.as_deref()
    }

    pub fn allow_egress(&self) -> Option<bool> {
        self.allow_egress
    }

    pub fn allow_containers(&self) -> Option<bool> {
        self.allow_containers
    }

    pub fn allow_vms(&self) -> Option<bool> {
        self.allow_vms
    }

    pub fn allow_web_search(&self) -> Option<bool> {
        self.allow_web_search
    }

    pub fn interactive_mode(&self) -> Option<bool> {
        self.interactive_mode
    }

    /// Get the output configuration
    pub fn output_config(&self) -> &AgentOutputConfig {
        &self.output_config
    }

    pub fn record_output(&self) -> Option<bool> {
        self.record_output
    }

    pub fn timeout(&self) -> Option<&str> {
        self.timeout.as_deref()
    }

    pub fn llm_provider(&self) -> Option<&str> {
        self.llm_provider.as_deref()
    }

    pub fn environment_variables(&self) -> Option<&[(String, String)]> {
        self.environment_variables.as_deref()
    }

    pub fn delivery_method(&self) -> Option<&str> {
        self.delivery_method.as_deref()
    }

    pub fn target_branch(&self) -> Option<&str> {
        self.target_branch.as_deref()
    }

    pub fn create_task_files(&self) -> Option<bool> {
        self.create_task_files
    }

    pub fn create_metadata_commits(&self) -> Option<bool> {
        self.create_metadata_commits
    }

    pub fn notifications(&self) -> Option<bool> {
        self.notifications
    }

    pub fn labels(&self) -> Option<&[(String, String)]> {
        self.labels.as_deref()
    }

    pub fn fleet(&self) -> Option<&str> {
        self.fleet.as_deref()
    }

    /// Get MCP server configurations
    pub fn mcp_servers(&self) -> Option<&Vec<McpServerConfig>> {
        self.mcp_servers.as_ref()
    }

    /// Get headless setting (useful for tests without TTY)
    pub fn headless(&self) -> bool {
        self.headless
    }

    /// Get the human-readable title for tmux window naming
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Get the arena workspace isolation mode.
    ///
    /// Returns `None` for non-arena launches or when the caller should fall
    /// back to the default (`CowOverlay`).
    pub fn arena_workspace_mode(&self) -> Option<ah_fs_snapshots_traits::WorkingCopyMode> {
        self.arena_workspace_mode
    }

    /// Create TaskLaunchParams from a DraftRecord
    ///
    /// This is useful for resuming draft tasks.
    pub fn from_draft(draft: &DraftRecord) -> Result<Self, String> {
        let models = agent_choices_from_persisted_draft(&draft.models)?;

        // Use the first model as the primary model
        let _model = models.first().ok_or_else(|| "No models found in draft".to_string())?;

        let starting_point = StartingPoint::RepositoryBranch {
            repository: draft.repository.clone(),
            branch: draft.branch.clone().unwrap_or_else(|| "main".to_string()),
        };

        Self::builder()
            .starting_point(starting_point)
            .description(draft.description.clone())
            .agents(models)
            .agent_type(AgentSoftware::Codex) // Default agent type for drafts
            .task_id(draft.id.clone()) // Use the draft's existing ID
            .build()
    }
}

impl TaskLaunchParamsBuilder {
    /// Create a new builder with default values
    pub fn new() -> Self {
        Self {
            starting_point: None,
            working_copy_mode: Some(crate::WorkingCopyMode::Isolated), // Default to isolated execution
            description: None,
            models: None,
            agent_type: Some(AgentSoftware::Codex), // Default agent type
            split_mode: Some(SplitMode::None),      // Default split mode
            focus: Some(false),                     // Default focus
            record: Some(true),                     // Default record
            task_id: None,

            // Output configuration defaults to standard settings
            output_config: Some(AgentOutputConfig::default()),

            // Advanced launch options defaults
            sandbox_profile: None,
            fs_snapshots: None,
            devcontainer_path: None,
            allow_egress: None,
            allow_containers: None,
            allow_vms: None,
            allow_web_search: None,
            interactive_mode: None,
            record_output: None,
            timeout: None,
            llm_provider: None,
            environment_variables: None,
            delivery_method: None,
            target_branch: None,
            create_task_files: None,
            create_metadata_commits: None,
            notifications: None,
            labels: None,
            fleet: None,
            mcp_servers: None,
            headless: None,
            title: None,
            arena_workspace_mode: None,
        }
    }

    /// Set the starting point
    pub fn starting_point(mut self, starting_point: StartingPoint) -> Self {
        self.starting_point = Some(starting_point);
        self
    }

    /// Set the working copy mode
    pub fn working_copy_mode(mut self, working_copy_mode: crate::WorkingCopyMode) -> Self {
        self.working_copy_mode = Some(working_copy_mode);
        self
    }

    /// Set repository and branch (backward compatibility)
    pub fn repository(mut self, repository: String) -> Self {
        // If we already have a starting_point, update it; otherwise create a new one
        if let Some(StartingPoint::RepositoryBranch { branch, .. }) = self.starting_point {
            self.starting_point = Some(StartingPoint::RepositoryBranch { repository, branch });
        } else {
            self.starting_point = Some(StartingPoint::RepositoryBranch {
                repository,
                branch: "main".to_string(), // Default branch
            });
        }
        self
    }

    /// Set the branch (backward compatibility)
    pub fn branch(mut self, branch: String) -> Self {
        // If we already have a starting_point, update it; otherwise create a new one
        if let Some(StartingPoint::RepositoryBranch { repository, .. }) = self.starting_point {
            self.starting_point = Some(StartingPoint::RepositoryBranch { repository, branch });
        } else {
            self.starting_point = Some(StartingPoint::RepositoryBranch {
                repository: "".to_string(), // Empty repository for now
                branch,
            });
        }
        self
    }

    /// Set the description
    pub fn description(mut self, description: String) -> Self {
        self.description = Some(description);
        self
    }

    /// Set the models
    pub fn agents(mut self, models: Vec<AgentChoice>) -> Self {
        self.models = Some(models);
        self
    }

    /// Set the agent type
    pub fn agent_type(mut self, agent_type: AgentSoftware) -> Self {
        self.agent_type = Some(agent_type);
        self
    }

    /// Set the split mode
    pub fn split_mode(mut self, split_mode: SplitMode) -> Self {
        self.split_mode = Some(split_mode);
        self
    }

    /// Set the focus setting
    pub fn focus(mut self, focus: bool) -> Self {
        self.focus = Some(focus);
        self
    }

    /// Set the record setting
    pub fn record(mut self, record: bool) -> Self {
        self.record = Some(record);
        self
    }

    /// Set the task ID
    pub fn task_id(mut self, task_id: String) -> Self {
        self.task_id = Some(task_id);
        self
    }

    /// Set the sandbox profile
    pub fn sandbox_profile(mut self, sandbox_profile: String) -> Self {
        self.sandbox_profile = Some(sandbox_profile);
        self
    }

    /// Set the filesystem snapshots
    /// TODO: Map to --fs-snapshots CLI flag when implemented
    pub fn fs_snapshots(mut self, fs_snapshots: String) -> Self {
        self.fs_snapshots = Some(fs_snapshots);
        self
    }

    /// Set the devcontainer path
    /// TODO: Map to --devcontainer-path CLI flag when implemented
    pub fn devcontainer_path(mut self, devcontainer_path: String) -> Self {
        self.devcontainer_path = Some(devcontainer_path);
        self
    }

    /// Set allow egress
    pub fn allow_egress(mut self, allow_egress: bool) -> Self {
        self.allow_egress = Some(allow_egress);
        self
    }

    /// Set allow containers
    pub fn allow_containers(mut self, allow_containers: bool) -> Self {
        self.allow_containers = Some(allow_containers);
        self
    }

    /// Set allow VMs
    pub fn allow_vms(mut self, allow_vms: bool) -> Self {
        self.allow_vms = Some(allow_vms);
        self
    }

    /// Set allow web search
    pub fn allow_web_search(mut self, allow_web_search: bool) -> Self {
        self.allow_web_search = Some(allow_web_search);
        self
    }

    /// Set interactive mode
    pub fn interactive_mode(mut self, interactive_mode: bool) -> Self {
        self.interactive_mode = Some(interactive_mode);
        self
    }

    /// Set output configuration
    pub fn output_config(mut self, output_config: AgentOutputConfig) -> Self {
        self.output_config = Some(output_config);
        self
    }

    /// Set record output
    /// TODO: Map to --no-record-output CLI flag when implemented
    pub fn record_output(mut self, record_output: bool) -> Self {
        self.record_output = Some(record_output);
        self
    }

    /// Set timeout
    /// TODO: Map to --timeout CLI flag when implemented
    pub fn timeout(mut self, timeout: String) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Set LLM provider
    pub fn llm_provider(mut self, llm_provider: String) -> Self {
        self.llm_provider = Some(llm_provider);
        self
    }

    /// Set environment variables
    pub fn environment_variables(mut self, environment_variables: Vec<(String, String)>) -> Self {
        self.environment_variables = Some(environment_variables);
        self
    }

    /// Set delivery method
    /// TODO: Map to --delivery-method CLI flag when implemented
    pub fn delivery_method(mut self, delivery_method: String) -> Self {
        self.delivery_method = Some(delivery_method);
        self
    }

    /// Set target branch
    /// TODO: Map to --target-branch CLI flag when implemented
    pub fn target_branch(mut self, target_branch: String) -> Self {
        self.target_branch = Some(target_branch);
        self
    }

    /// Set create task files
    /// TODO: Map to --no-create-task-files CLI flag when implemented
    pub fn create_task_files(mut self, create_task_files: bool) -> Self {
        self.create_task_files = Some(create_task_files);
        self
    }

    /// Set create metadata commits
    /// TODO: Map to --no-create-metadata-commits CLI flag when implemented
    pub fn create_metadata_commits(mut self, create_metadata_commits: bool) -> Self {
        self.create_metadata_commits = Some(create_metadata_commits);
        self
    }

    /// Set notifications
    /// TODO: Map to --notifications CLI flag when implemented
    pub fn notifications(mut self, notifications: bool) -> Self {
        self.notifications = Some(notifications);
        self
    }

    /// Set labels
    /// TODO: Map to --label KEY=VALUE CLI flag when implemented
    pub fn labels(mut self, labels: Vec<(String, String)>) -> Self {
        self.labels = Some(labels);
        self
    }

    /// Set fleet
    /// TODO: Map to --fleet CLI flag when implemented
    pub fn fleet(mut self, fleet: String) -> Self {
        self.fleet = Some(fleet);
        self
    }

    /// Set MCP server configurations
    pub fn mcp_servers(mut self, servers: Vec<McpServerConfig>) -> Self {
        self.mcp_servers = Some(servers);
        self
    }

    /// Set headless mode (no TTY required, useful for tests)
    ///
    /// When headless is true, the `ah agent record` command will be passed `--headless`
    /// which disables terminal setup. This is useful for running agents in test
    /// environments where no TTY is available.
    pub fn headless(mut self, headless: bool) -> Self {
        self.headless = Some(headless);
        self
    }

    /// Set a human-readable title for the task (used for tmux window naming).
    ///
    /// When set, the tmux window hosting this task's agent session will be
    /// renamed to this title, making it easy to identify in `tmux list-windows`
    /// or `Ctrl+B w`.
    pub fn title(mut self, title: String) -> Self {
        self.title = Some(title);
        self
    }

    /// Set the arena workspace isolation mode.
    ///
    /// When set, arena launches in `local_task_manager` use this mode for
    /// workspace isolation instead of the default `CowOverlay`.
    pub fn arena_workspace_mode(mut self, mode: ah_fs_snapshots_traits::WorkingCopyMode) -> Self {
        self.arena_workspace_mode = Some(mode);
        self
    }

    /// Build the TaskLaunchParams with validation
    ///
    /// # Errors
    ///
    /// Returns an error if any required fields are missing or invalid:
    /// - Starting point must be set and valid
    /// - Working copy mode must be set
    /// - Description must be set and non-empty
    /// - Models must be set and non-empty
    /// - Task ID must be set and non-empty
    /// - Repository in starting point must be a valid URL or file path
    pub fn build(self) -> Result<TaskLaunchParams, String> {
        // Extract required fields
        let starting_point =
            self.starting_point.ok_or_else(|| "Starting point is required".to_string())?;
        let working_copy_mode = self
            .working_copy_mode
            .ok_or_else(|| "Working copy mode is required".to_string())?;
        let description = self.description.ok_or_else(|| "Description is required".to_string())?;
        let models = self.models.ok_or_else(|| "Models are required".to_string())?;
        let task_id = self.task_id.ok_or_else(|| "Task ID is required".to_string())?;

        // Use defaults for optional fields
        let agent_type = self.agent_type.unwrap_or(AgentSoftware::Codex);
        let split_mode = self.split_mode.unwrap_or(SplitMode::None);
        let focus = self.focus.unwrap_or(false);
        let record = self.record.unwrap_or(true);
        let output_config = self.output_config.unwrap_or_default();

        // Validate description
        if description.trim().is_empty() {
            return Err("Task description cannot be empty".to_string());
        }

        // Validate models
        if models.is_empty() {
            return Err("At least one model must be selected".to_string());
        }

        // Validate task_id
        if task_id.trim().is_empty() {
            return Err("Task ID cannot be empty".to_string());
        }

        // Validate starting point
        match &starting_point {
            StartingPoint::RepositoryBranch { repository, branch } => {
                if repository.trim().is_empty() {
                    return Err("Repository cannot be empty".to_string());
                }
                if branch.trim().is_empty() {
                    return Err("Branch cannot be empty".to_string());
                }
                // Validate repository format (URL or file path)
                if let Err(url_err) = url::Url::parse(repository) {
                    // If URL parsing fails, check if it's a valid file path
                    if let Err(path_err) = std::path::Path::new(repository).canonicalize() {
                        return Err(format!(
                            "Invalid repository: not a valid URL ({}) or file path ({}): {}",
                            url_err, path_err, repository
                        ));
                    }
                }
            }
            StartingPoint::RepositoryCommit { repository, commit } => {
                if repository.trim().is_empty() {
                    return Err("Repository cannot be empty".to_string());
                }
                if commit.trim().is_empty() {
                    return Err("Commit cannot be empty".to_string());
                }
                // Validate repository format (URL or file path)
                if let Err(url_err) = url::Url::parse(repository) {
                    // If URL parsing fails, check if it's a valid file path
                    if let Err(path_err) = std::path::Path::new(repository).canonicalize() {
                        return Err(format!(
                            "Invalid repository: not a valid URL ({}) or file path ({}): {}",
                            url_err, path_err, repository
                        ));
                    }
                }
            }
            StartingPoint::FilesystemSnapshot { snapshot_id } => {
                if snapshot_id.trim().is_empty() {
                    return Err("Snapshot ID cannot be empty".to_string());
                }
            }
        }

        debug!("Starting point: {:?}", starting_point);
        debug!("Working copy mode: {:?}", working_copy_mode);
        debug!("Description: {}", description);
        debug!("Models: {:?}", models);
        debug!("Agent type: {:?}", agent_type);
        debug!("Split mode: {:?}", split_mode);
        debug!("Focus: {:?}", focus);
        debug!("Record: {:?}", record);
        debug!("Task ID: {}", task_id);

        Ok(TaskLaunchParams {
            starting_point,
            working_copy_mode,
            description,
            models,
            agent_type,
            split_mode,
            focus,
            record,
            task_id,
            output_config,

            // Advanced launch options
            sandbox_profile: self.sandbox_profile,
            fs_snapshots: self.fs_snapshots,
            devcontainer_path: self.devcontainer_path,
            allow_egress: self.allow_egress,
            allow_containers: self.allow_containers,
            allow_vms: self.allow_vms,
            allow_web_search: self.allow_web_search,
            interactive_mode: self.interactive_mode,
            record_output: self.record_output,
            timeout: self.timeout,
            llm_provider: self.llm_provider,
            environment_variables: self.environment_variables,
            delivery_method: self.delivery_method,
            target_branch: self.target_branch,
            create_task_files: self.create_task_files,
            create_metadata_commits: self.create_metadata_commits,
            notifications: self.notifications,
            labels: self.labels,
            fleet: self.fleet,
            mcp_servers: self.mcp_servers,
            headless: self.headless.unwrap_or(false),
            title: self.title,
            arena_workspace_mode: self.arena_workspace_mode,
        })
    }
}

impl Default for TaskLaunchParamsBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Result of a task launch operation
// WHY: Serialize/Deserialize required so the daemon control-plane RPC
// (M4) can ferry this over a JSON-in-SSZ wire envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TaskLaunchResult {
    /// Task launched successfully with the assigned session ID(s) and their working directories
    Success {
        session_ids: Vec<String>,
        working_dirs: Vec<std::path::PathBuf>,
    },
    /// Task launch failed with an error message
    Failure { error: String },
}

/// Debug information about the command used to launch a task session.
// WHY: Serialize/Deserialize required so the daemon control-plane RPC
// (M13c N3e) can ferry this over a JSON-in-SSZ wire envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskLaunchCommand {
    /// Session ID associated with this command line.
    pub session_id: String,
    /// Fully rendered command line used to launch the session.
    pub command: String,
}

/// Result of a task stop operation
// WHY: Serialize/Deserialize required so the daemon control-plane RPC
// (M4) can ferry this over a JSON-in-SSZ wire envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TaskStopResult {
    /// Task stop request was accepted
    Success,
    /// Task stop request failed with an error message
    Failure { error: String },
}

impl TaskLaunchResult {
    /// Check if the launch was successful
    pub fn is_success(&self) -> bool {
        matches!(self, TaskLaunchResult::Success { .. })
    }

    /// Get all session IDs if successful
    pub fn session_ids(&self) -> Option<&[String]> {
        match self {
            TaskLaunchResult::Success { session_ids, .. } => Some(session_ids),
            TaskLaunchResult::Failure { .. } => None,
        }
    }

    /// Get the error message if failed
    pub fn error(&self) -> Option<&str> {
        match self {
            TaskLaunchResult::Success { .. } => None,
            TaskLaunchResult::Failure { error } => Some(error),
        }
    }
}

impl fmt::Display for TaskLaunchResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TaskLaunchResult::Success { session_ids, .. } => {
                if session_ids.len() == 1 {
                    write!(f, "Session launched successfully: {}", session_ids[0])
                } else {
                    write!(
                        f,
                        "Sessions launched successfully: {}",
                        session_ids.join(", ")
                    )
                }
            }
            TaskLaunchResult::Failure { error } => {
                write!(f, "Task launch failed: {error}")
            }
        }
    }
}

/// A single entry in an agent's plan/todo list
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlanEntry {
    /// Description of the task
    pub content: String,
    /// Priority level (1 = highest)
    pub priority: Option<u32>,
    /// Current status of the entry
    pub status: PlanEntryStatus,
}

/// Status of a plan entry
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlanEntryStatus {
    Pending,
    InProgress,
    Completed,
}

/// Delegation lifecycle kind
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegationKind {
    Started,
    Step,
    Completed,
}

impl fmt::Display for DelegationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DelegationKind::Started => write!(f, "started"),
            DelegationKind::Step => write!(f, "step"),
            DelegationKind::Completed => write!(f, "completed"),
        }
    }
}

impl DelegationKind {
    /// Parse from string, returning the kind or falling back to `Step` for unknown values.
    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "started" => DelegationKind::Started,
            "step" => DelegationKind::Step,
            "completed" => DelegationKind::Completed,
            _ => DelegationKind::Step,
        }
    }
}

/// Orchestration event kind
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Each variant maps to a specific action the manager harness can take
/// through Agent Harbor's REST API. The UI surfaces these distinctly.
#[serde(rename_all = "snake_case")]
pub enum OrchestrationKind {
    /// Created a new task via POST /api/v1/tasks
    TaskCreated,
    /// Created a new agent session via POST /api/v1/sessions
    SessionCreated,
    /// Sent a follow-up prompt to a session
    PromptSent,
    /// Cancelled a running session
    SessionCancelled,
    /// Created a filesystem snapshot
    SnapshotCreated,
    /// Created a branch from a snapshot (forked session)
    BranchCreated,
    /// Updated a milestone in a status/milestones file
    MilestoneUpdated,
    /// Requested a code review for a session's work
    ReviewRequested,
    /// Wrote to agent memory files
    MemoryUpdated,
    /// Queried the semantic index for specs
    SpecsSearched,
}

impl fmt::Display for OrchestrationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OrchestrationKind::TaskCreated => write!(f, "task_created"),
            OrchestrationKind::SessionCreated => write!(f, "session_created"),
            OrchestrationKind::PromptSent => write!(f, "prompt_sent"),
            OrchestrationKind::SessionCancelled => write!(f, "session_cancelled"),
            OrchestrationKind::SnapshotCreated => write!(f, "snapshot_created"),
            OrchestrationKind::BranchCreated => write!(f, "branch_created"),
            OrchestrationKind::MilestoneUpdated => write!(f, "milestone_updated"),
            OrchestrationKind::ReviewRequested => write!(f, "review_requested"),
            OrchestrationKind::MemoryUpdated => write!(f, "memory_updated"),
            OrchestrationKind::SpecsSearched => write!(f, "specs_searched"),
        }
    }
}

impl OrchestrationKind {
    /// Parse from string, returning the kind or falling back to `TaskCreated` for unknown values.
    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "task_created" => OrchestrationKind::TaskCreated,
            "session_created" => OrchestrationKind::SessionCreated,
            "prompt_sent" => OrchestrationKind::PromptSent,
            "session_cancelled" => OrchestrationKind::SessionCancelled,
            "snapshot_created" => OrchestrationKind::SnapshotCreated,
            "branch_created" => OrchestrationKind::BranchCreated,
            "milestone_updated" => OrchestrationKind::MilestoneUpdated,
            "review_requested" => OrchestrationKind::ReviewRequested,
            "memory_updated" => OrchestrationKind::MemoryUpdated,
            "specs_searched" => OrchestrationKind::SpecsSearched,
            _ => OrchestrationKind::TaskCreated,
        }
    }
}

/// Statistics about command output for tracking context budget and resource usage
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OutputStats {
    /// Total bytes written to stdout
    pub stdout_bytes: usize,
    /// Total bytes written to stderr
    pub stderr_bytes: usize,
    /// Total number of output lines
    pub total_lines: usize,
    /// Estimated token count for context budget tracking (optional)
    pub estimated_tokens: Option<usize>,
}

/// Status information for a single segment in a command pipeline
///
/// When executing commands with pipes (e.g., `cmd1 | cmd2`), each segment
/// has its own exit status and output statistics.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PipelineSegmentStatus {
    /// The command that was executed in this pipeline segment
    pub command: String,
    /// Exit code of this pipeline segment (None if killed by signal)
    pub exit_code: Option<u32>,
    /// Total bytes output by this segment
    pub output_bytes: usize,
}

/// Provenance for token usage figures attached to an LLM request event.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TokenUsageSource {
    /// No provenance is known. Used only for backward-compatible defaults.
    #[default]
    Unknown,
    /// Counts were reported by the model provider response or native agent session file.
    ProviderReported,
    /// Counts were decoded from a native third-party agent session file.
    SessionFile,
    /// Counts were extracted from a plaintext response captured by Agent Harbor's proxy/MITM path.
    ProxyResponse,
    /// Counts were estimated locally with a tokenizer rather than reported by the provider.
    TokenizerEstimate,
}

/// Phase of an LLM exchange for modality-specific token details.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TokenUsagePhase {
    Input,
    Cache,
    Output,
    ToolInput,
}

/// Modality-specific token detail as reported by providers such as Gemini.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModalityTokenUsage {
    pub phase: TokenUsagePhase,
    pub modality: String,
    pub tokens: u64,
}

/// Provider-token-usage superset captured for an LLM API exchange.
///
/// This is intentionally a superset of the usage fields currently exposed by
/// OpenAI, Anthropic, and Gemini/Vertex. Unknown future provider fields are
/// preserved in `raw_provider_usage_json` so AHR remains forward-compatible.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct TokenUsage {
    pub source: TokenUsageSource,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub input_cached_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
    pub cache_creation_ephemeral_5m_input_tokens: Option<u64>,
    pub cache_creation_ephemeral_1h_input_tokens: Option<u64>,
    pub cached_content_tokens: Option<u64>,
    pub input_audio_tokens: Option<u64>,
    pub output_audio_tokens: Option<u64>,
    pub output_reasoning_tokens: Option<u64>,
    pub output_thoughts_tokens: Option<u64>,
    pub accepted_prediction_tokens: Option<u64>,
    pub rejected_prediction_tokens: Option<u64>,
    pub tool_use_prompt_tokens: Option<u64>,
    pub server_web_search_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modality_details: Vec<ModalityTokenUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_provider_usage_json: Option<String>,
}

impl TokenUsage {
    /// Build a minimal usage record from the legacy input/output counters.
    pub fn from_counts(source: TokenUsageSource, input_tokens: u64, output_tokens: u64) -> Self {
        Self {
            source,
            input_tokens: Some(input_tokens),
            output_tokens: Some(output_tokens),
            total_tokens: Some(input_tokens.saturating_add(output_tokens)),
            ..Self::default()
        }
    }
}

impl From<&ah_rest_api_contract::types::TokenUsageSource> for TokenUsageSource {
    fn from(source: &ah_rest_api_contract::types::TokenUsageSource) -> Self {
        match source {
            ah_rest_api_contract::types::TokenUsageSource::Unknown => Self::Unknown,
            ah_rest_api_contract::types::TokenUsageSource::ProviderReported => {
                Self::ProviderReported
            }
            ah_rest_api_contract::types::TokenUsageSource::SessionFile => Self::SessionFile,
            ah_rest_api_contract::types::TokenUsageSource::ProxyResponse => Self::ProxyResponse,
            ah_rest_api_contract::types::TokenUsageSource::TokenizerEstimate => {
                Self::TokenizerEstimate
            }
        }
    }
}

impl From<&TokenUsageSource> for ah_rest_api_contract::types::TokenUsageSource {
    fn from(source: &TokenUsageSource) -> Self {
        match source {
            TokenUsageSource::Unknown => Self::Unknown,
            TokenUsageSource::ProviderReported => Self::ProviderReported,
            TokenUsageSource::SessionFile => Self::SessionFile,
            TokenUsageSource::ProxyResponse => Self::ProxyResponse,
            TokenUsageSource::TokenizerEstimate => Self::TokenizerEstimate,
        }
    }
}

impl From<&ah_rest_api_contract::types::TokenUsagePhase> for TokenUsagePhase {
    fn from(phase: &ah_rest_api_contract::types::TokenUsagePhase) -> Self {
        match phase {
            ah_rest_api_contract::types::TokenUsagePhase::Input => Self::Input,
            ah_rest_api_contract::types::TokenUsagePhase::Cache => Self::Cache,
            ah_rest_api_contract::types::TokenUsagePhase::Output => Self::Output,
            ah_rest_api_contract::types::TokenUsagePhase::ToolInput => Self::ToolInput,
        }
    }
}

impl From<&TokenUsagePhase> for ah_rest_api_contract::types::TokenUsagePhase {
    fn from(phase: &TokenUsagePhase) -> Self {
        match phase {
            TokenUsagePhase::Input => Self::Input,
            TokenUsagePhase::Cache => Self::Cache,
            TokenUsagePhase::Output => Self::Output,
            TokenUsagePhase::ToolInput => Self::ToolInput,
        }
    }
}

impl From<&ah_rest_api_contract::types::ModalityTokenUsage> for ModalityTokenUsage {
    fn from(detail: &ah_rest_api_contract::types::ModalityTokenUsage) -> Self {
        Self {
            phase: TokenUsagePhase::from(&detail.phase),
            modality: String::from_utf8_lossy(&detail.modality).to_string(),
            tokens: detail.tokens,
        }
    }
}

impl From<&ModalityTokenUsage> for ah_rest_api_contract::types::ModalityTokenUsage {
    fn from(detail: &ModalityTokenUsage) -> Self {
        Self {
            phase: ah_rest_api_contract::types::TokenUsagePhase::from(&detail.phase),
            modality: detail.modality.as_bytes().to_vec(),
            tokens: detail.tokens,
        }
    }
}

impl From<&ah_rest_api_contract::types::TokenUsage> for TokenUsage {
    fn from(usage: &ah_rest_api_contract::types::TokenUsage) -> Self {
        Self {
            source: TokenUsageSource::from(&usage.source),
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            total_tokens: usage.total_tokens,
            input_cached_tokens: usage.input_cached_tokens,
            cache_read_input_tokens: usage.cache_read_input_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
            cache_creation_ephemeral_5m_input_tokens: usage
                .cache_creation_ephemeral_5m_input_tokens,
            cache_creation_ephemeral_1h_input_tokens: usage
                .cache_creation_ephemeral_1h_input_tokens,
            cached_content_tokens: usage.cached_content_tokens,
            input_audio_tokens: usage.input_audio_tokens,
            output_audio_tokens: usage.output_audio_tokens,
            output_reasoning_tokens: usage.output_reasoning_tokens,
            output_thoughts_tokens: usage.output_thoughts_tokens,
            accepted_prediction_tokens: usage.accepted_prediction_tokens,
            rejected_prediction_tokens: usage.rejected_prediction_tokens,
            tool_use_prompt_tokens: usage.tool_use_prompt_tokens,
            server_web_search_requests: usage.server_web_search_requests,
            modality_details: usage.modality_details.iter().map(ModalityTokenUsage::from).collect(),
            raw_provider_usage_json: usage
                .raw_provider_usage_json
                .as_ref()
                .map(|json| String::from_utf8_lossy(json).to_string()),
        }
    }
}

impl From<&TokenUsage> for ah_rest_api_contract::types::TokenUsage {
    fn from(usage: &TokenUsage) -> Self {
        Self {
            source: ah_rest_api_contract::types::TokenUsageSource::from(&usage.source),
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            total_tokens: usage.total_tokens,
            input_cached_tokens: usage.input_cached_tokens,
            cache_read_input_tokens: usage.cache_read_input_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
            cache_creation_ephemeral_5m_input_tokens: usage
                .cache_creation_ephemeral_5m_input_tokens,
            cache_creation_ephemeral_1h_input_tokens: usage
                .cache_creation_ephemeral_1h_input_tokens,
            cached_content_tokens: usage.cached_content_tokens,
            input_audio_tokens: usage.input_audio_tokens,
            output_audio_tokens: usage.output_audio_tokens,
            output_reasoning_tokens: usage.output_reasoning_tokens,
            output_thoughts_tokens: usage.output_thoughts_tokens,
            accepted_prediction_tokens: usage.accepted_prediction_tokens,
            rejected_prediction_tokens: usage.rejected_prediction_tokens,
            tool_use_prompt_tokens: usage.tool_use_prompt_tokens,
            server_web_search_requests: usage.server_web_search_requests,
            modality_details: usage
                .modality_details
                .iter()
                .map(ah_rest_api_contract::types::ModalityTokenUsage::from)
                .collect(),
            raw_provider_usage_json: usage
                .raw_provider_usage_json
                .as_ref()
                .map(|json| json.as_bytes().to_vec()),
        }
    }
}

/// Session event types corresponding to SSE events from API.md
///
/// These events represent the lifecycle and activity of an agent session,
/// including status changes, tool usage, file operations, and command tracing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    /// Status change event (queued, provisioning, running, etc.)
    Status {
        status: TaskState,
        ts: DateTime<Utc>,
    },
    /// Log message from the task execution
    Log {
        level: LogLevel,
        message: String,
        tool_execution_id: Option<String>,
        ts: DateTime<Utc>,
    },
    /// Agent thought/reasoning event
    Thought {
        thought: String,
        reasoning: Option<String>,
        ts: DateTime<Utc>,
    },
    /// Tool usage started
    ToolUse {
        tool_name: String,
        tool_args: serde_json::Value,
        tool_execution_id: String,
        status: ToolStatus,
        ts: DateTime<Utc>,
    },
    /// Tool execution completed
    ToolResult {
        tool_name: String,
        tool_output: String,
        tool_execution_id: String,
        status: ToolStatus,
        ts: DateTime<Utc>,
    },
    /// File modification event
    FileEdit {
        file_path: String,
        lines_added: usize,
        lines_removed: usize,
        description: Option<String>,
        ts: DateTime<Utc>,
    },
    /// File read operation performed by agent
    FileRead {
        file_path: String,
        ts: DateTime<Utc>,
    },
    /// User input event
    UserInput {
        author: String,
        content: String,
        ts: DateTime<Utc>,
    },
    /// Agent plan update event with todo items
    Plan {
        entries: Vec<PlanEntry>,
        is_update: bool,
        ts: DateTime<Utc>,
    },
    /// LLM turn completion event with stop reason and token usage.
    ///
    /// Emitted when the LLM finishes responding to a prompt. The stop_reason
    /// indicates why the model stopped generating (e.g., "end_turn", "tool_use",
    /// "max_tokens"), and the token counts come from the LLM API response.
    TurnComplete {
        /// Why the LLM stopped generating
        stop_reason: String,
        /// Input tokens consumed for this turn
        input_tokens: u64,
        /// Output tokens generated for this turn
        output_tokens: u64,
        ts: DateTime<Utc>,
    },
    /// A command or pipeline was started in the sandbox
    ///
    /// This is an abstract event emitted when the ACP client executes a command
    /// via terminal/create. The underlying ACP protocol details are handled
    /// internally - consumers see only the high-level command execution.
    SandboxCommandStarted {
        /// Unique execution ID for correlating output and completion events
        execution_id: String,
        /// The command being executed (for display purposes)
        command: String,
        /// Working directory where the command is executed
        cwd: Option<PathBuf>,
        /// Session socket path for followers to connect in access point mode
        /// Only populated when the consumer needs to provide follower access
        session_socket_path: Option<PathBuf>,
        /// Shell process ID for correlating child process events from command-trace shim.
        /// When available, this enables linking `CommandStart` events (which include
        /// `parent_pid`) back to the shell execution that spawned them.
        shell_pid: Option<u32>,
        ts: DateTime<Utc>,
    },
    /// A sandbox command completed execution
    ///
    /// This event is emitted when a command started via SandboxCommandStarted
    /// has finished executing. The execution_id correlates with the start event.
    SandboxCommandCompleted {
        /// Execution ID matching the SandboxCommandStarted event
        execution_id: String,
        /// Exit code (None if killed by signal)
        exit_code: Option<u32>,
        /// Signal number if the command was killed by a signal
        signal: Option<i32>,
        /// Final output statistics
        stats: OutputStats,
        /// Per-pipeline-segment status for commands with pipes (e.g., `cmd1 | cmd2`)
        pipeline_status: Option<Vec<PipelineSegmentStatus>>,
        ts: DateTime<Utc>,
    },
    /// Event from a sub-agent session, wrapping a regular SessionEvent.
    /// This enables recursive event nesting — a sub-agent of a sub-agent works naturally.
    SubAgent {
        sub_agent_id: String,
        parent_session_id: String,
        /// The actual event from the sub-agent
        event: Box<SessionEvent>,
        ts: DateTime<Utc>,
    },
    /// Delegation lifecycle event
    Delegation {
        kind: DelegationKind,
        description: Option<String>,
        active_sub_agents: u32,
        total_sub_agents: u32,
        payload: Option<serde_json::Value>,
        ts: DateTime<Utc>,
    },
    /// Manager orchestration event
    Orchestration {
        kind: OrchestrationKind,
        target_session_id: Option<String>,
        description: Option<String>,
        payload: Option<serde_json::Value>,
        ts: DateTime<Utc>,
    },
    /// Raw ACP message for passthrough in access point mode
    ///
    /// Preserves original JSON for zero-loss forwarding to downstream clients.
    /// Note: terminal/create messages are NOT passed through - they are
    /// intercepted and handled locally via SandboxCommandStarted events.
    RawAcpMessage {
        /// Original JSON-RPC message as received from the agent
        raw_json: String,
        /// Parsed method name for routing decisions (e.g., "session/update")
        method: Option<String>,
        /// Extracted session ID if present in the message
        session_id: Option<String>,
        ts: DateTime<Utc>,
    },
    /// Fine-grained command start event from the command trace shim
    ///
    /// This event is emitted when the command trace shim intercepts a process
    /// execution (via LD_PRELOAD). It provides detailed process information
    /// including the exact executable, arguments, and environment.
    ///
    /// Unlike `SandboxCommandStarted` which is emitted at the ACP terminal/create
    /// level, this event captures each individual process in a pipeline.
    CommandStart {
        /// Unique execution ID for correlating output and completion events
        execution_id: String,
        /// Executable path being run
        executable: String,
        /// Command line arguments (argv)
        args: Vec<String>,
        /// Process ID of the command
        pid: u32,
        /// Parent process ID
        parent_pid: Option<u32>,
        /// Working directory
        cwd: Option<String>,
        ts: DateTime<Utc>,
    },
    /// Command output chunk from the trace shim
    ///
    /// This event carries raw output data from a traced command's stdout or stderr.
    /// Multiple chunks may be emitted for a single command execution.
    CommandChunk {
        /// Execution ID correlating with CommandStart
        execution_id: String,
        /// Raw output data
        data: Vec<u8>,
        /// True if this is stderr output, false for stdout
        is_stderr: bool,
        ts: DateTime<Utc>,
    },
    /// Command execution completed event from the trace shim
    ///
    /// This event is emitted when a traced command exits, either normally
    /// with an exit code or due to a signal.
    CommandEnd {
        /// Execution ID correlating with CommandStart
        execution_id: String,
        /// Exit code (None if killed by signal)
        exit_code: Option<i32>,
        /// Signal number if terminated by signal
        signal: Option<i32>,
        ts: DateTime<Utc>,
    },
    /// Workspace prepared for task execution
    ///
    /// Emitted after workspace preparation completes successfully, providing
    /// the working directory path where the agent will execute.
    WorkspacePrepared {
        /// The working directory where the agent executes
        working_dir: PathBuf,
        /// The working copy mode used (e.g., "worktree", "cow_overlay", "in_place")
        working_copy: String,
        /// The snapshot provider used (e.g., "git", "zfs", "btrfs", "none")
        provider: String,
        ts: DateTime<Utc>,
    },
    /// File write event detected by the command trace shim
    ///
    /// This event is emitted when the shim intercepts a file write operation,
    /// allowing the recorder to track file modifications made by commands.
    /// Unlike `FileEdit` which captures structured diff information, this event
    /// captures raw write operations at the syscall level.
    FileWrite {
        /// Command execution ID that performed the write (if attributable)
        /// "0" indicates the write could not be attributed to a specific command
        execution_id: String,
        /// Full path to the file that was written
        file_path: String,
        /// Number of bytes written in this operation
        bytes_written: u64,
        /// Whether this was a file creation (true) or modification of existing file (false)
        is_create: bool,
        ts: DateTime<Utc>,
    },
    /// Context files tracking event
    ContextFiles {
        /// "added", "removed", "snapshot"
        kind: String,
        /// JSON-encoded array of {path, contentHash, reason}
        files_json: String,
        /// Total count of files currently in context
        total_count: u32,
        ts: DateTime<Utc>,
    },
    /// Agent message detected from PTY output
    ///
    /// This event is emitted when the AgentMessageDetector identifies an agent
    /// message in the terminal output. Agent messages are the text the agent
    /// displays to explain its reasoning (e.g., "I'll create a file for you").
    ///
    /// These events are used to:
    /// - Populate the ObservedEventTimeline for session forking
    /// - Provide real-time visibility into agent thinking
    /// - Enable message replay in forked sessions
    AgentMessage {
        /// Unique identifier for this message
        message_id: String,
        /// The clean text content of the message (ANSI codes stripped)
        content: String,
        /// Whether this is a "thinking" message (internal reasoning) vs user-facing
        is_thinking: bool,
        /// PTY byte offset where this message was detected
        pty_byte_offset: u64,
        ts: DateTime<Utc>,
    },
    /// LLM API request/response captured by the tracking proxy.
    ///
    /// Emitted when --capture-all-llm-requests is enabled. Classified as either
    /// "session-tied" (part of the conversation flow) or "auxiliary" (one-off
    /// requests like summarization, context compression, etc.)
    LlmRequest {
        /// Model used for this request
        model: String,
        /// Number of messages in the request
        message_count: u32,
        /// Summary of the response (first 500 chars)
        response_summary: String,
        /// Whether the response included tool calls
        has_tool_calls: bool,
        /// Exhaustive provider token usage, when available.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Box<TokenUsage>>,
        /// Serving credentials-account name the proxy used for THIS request
        /// (Platform-Analytics PM1). `None` when the capture path did not
        /// record it. Per-request because the proxy may switch credentials
        /// mid-session under throttling.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        serving_credential_account: Option<String>,
        /// Whether this request is tied to the main session conversation
        /// (contains tool_results, matches main system prompt) vs an auxiliary
        /// request (summarization, context compression, etc.)
        is_session_tied: bool,
        ts: DateTime<Utc>,
    },
    /// The native/third-party agent is **blocked on a synchronous question**
    /// and the session has parked awaiting an answer (Agent-Question-Automation
    /// M4/M7). Bridged 1:1 from the contract
    /// [`ah_rest_api_contract::SessionEvent::AgentQuestion`] so the TUI can
    /// surface it as an inline, answerable "AGENT QUESTION" activity card drawn
    /// with the blocked accent. Released **only** by delivering an answer
    /// through `Session::deliver` (the same answer path the follow-up prompt
    /// channel backs). See `specs/Public/Agent-Question-Automation.md`
    /// §"Human Fallback: Inline Card + Inbox-on-Stop".
    AgentQuestion {
        /// The originating request id that opened the wait (correlates with the
        /// `SessionAwaitingInput` emitted for the same park).
        request: String,
        /// The kind of question the agent is blocked on.
        kind: ah_rest_api_contract::types::SessionAgentQuestionKind,
        /// The question text shown to the user.
        prompt: String,
        /// The selectable options (for choice kinds); empty for
        /// `free_form` / `confirmation`.
        options: Vec<ah_rest_api_contract::types::SessionAgentQuestionOption>,
        ts: DateTime<Utc>,
    },
}

/// Result of [`TaskManager::prepare_session`].
///
/// Captures the session-level metadata that the daemon's headless
/// `LocalTaskManager` produces *before* a multiplexer pane is created.
/// In M13c the TUI uses this to spawn the agent process in a local
/// terminal pane it owns; the daemon never spawns the agent itself.
///
/// `agent_argv[0]` is the executable; subsequent entries are arguments.
/// The `env` vector lists key/value pairs to set on the spawned process
/// in addition to the inherited environment (the multiplexer pane the
/// TUI creates inherits the user's terminal env, so this list is
/// typically used for AH-specific overrides like `AH_*` variables and
/// the `--task-manager-socket` plumbing).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedSession {
    /// The session id allocated for this preparation.
    pub session_id: String,
    /// Path to the daemon's task-manager socket. The TUI must pass this
    /// to the spawned agent (typically as `--task-manager-socket=<path>`)
    /// so the recorder embedded in the agent can connect back and stream
    /// events to the daemon.
    pub recorder_socket_path: PathBuf,
    /// Argv for the agent process — `[0]` is the binary, rest are args.
    pub agent_argv: Vec<OsString>,
    /// Additional env vars to set on the spawned process (key/value).
    pub env: Vec<(String, String)>,
    /// Working directory to launch the agent in (the prepared workspace).
    pub working_dir: PathBuf,
    /// Path to the workspace itself when an isolated workspace was
    /// prepared (None for in-place execution).
    pub workspace_path: Option<PathBuf>,
}

/// Abstract trait for task launching functionality
///
/// This trait defines the interface that all task managers must implement.
/// Different implementations handle different execution modes:
/// - Local: Execute tasks using local ah-core crate
/// - Remote: Execute tasks via REST API calls
/// - Mock: Simulate task execution for testing
#[async_trait]
pub trait TaskManager: Send + Sync {
    /// Update the MCP config path for agent execution
    fn set_mcp_config_path(&self, mcp_config_path: Option<String>);

    /// Launch a task with the given parameters
    ///
    /// Returns a TaskLaunchResult indicating success or failure.
    /// Real implementations may involve network calls, process spawning,
    /// or other async operations.
    ///
    /// The TaskLaunchParams includes a starting_point field that defines
    /// where the task should start from (repository branch, commit, or snapshot).
    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult;

    /// Prepare a session without spawning the agent process.
    ///
    /// This is the M13c "prepare/register" split: the daemon's headless
    /// task manager prepares a workspace and computes the agent argv +
    /// env, then hands the result to the TUI which is responsible for
    /// creating the multiplexer pane and spawning the agent. After the
    /// agent is spawned, the TUI calls [`TaskManager::register_external_session`]
    /// to tell the daemon to start tracking it.
    ///
    /// Implementations that don't support this split (RPC, REST, mock)
    /// return `Err("not supported by this TaskManager")` by default.
    async fn prepare_session(&self, _params: TaskLaunchParams) -> Result<PreparedSession, String> {
        Err("prepare_session not supported by this TaskManager".to_string())
    }

    /// Register a session that was spawned externally (typically by the
    /// TUI's multiplexer driver) so the task manager can begin tracking
    /// it for events, status, and database persistence.
    ///
    /// This is the back half of [`TaskManager::prepare_session`]: the
    /// caller invoked `prepare_session` to obtain argv + env, spawned
    /// the agent itself (in a multiplexer pane), and now reports the
    /// resulting metadata back so the daemon's task manager can wire
    /// up its event broadcast channels and wait for the recorder to
    /// connect on the task-manager socket.
    ///
    /// `mux_kind`, `window_ref`, `pane_ref` are diagnostic strings
    /// (e.g. `"tmux"`, `"%42"`, `"%43"`); the daemon does not parse
    /// them — it stores them for later display and logging.
    ///
    /// Implementations that don't support this return
    /// `Err("not supported by this TaskManager")` by default.
    async fn register_external_session(
        &self,
        _session_id: String,
        _agent_pid: u32,
        _mux_kind: String,
        _window_ref: String,
        _pane_ref: String,
        _agent_choice: AgentChoice,
    ) -> Result<(), String> {
        Err("register_external_session not supported by this TaskManager".to_string())
    }

    /// Get a receiver for task events for the given task ID
    ///
    /// Returns a receiver that yields task events as they occur during execution.
    /// The receiver should continue to receive events until the task completes or fails.
    /// Real implementations connect to SSE streams or monitoring systems.
    fn task_events_receiver(&self, task_id: &str)
    -> tokio::sync::broadcast::Receiver<SessionEvent>;

    /// Get a watch-channel receiver for the latest task status.
    ///
    /// Unlike `task_events_receiver()` (broadcast channel, can lag), the watch channel
    /// uses latest-value semantics: receivers always see the most recent `TaskState`
    /// regardless of how fast events arrive. This is used by TUI consumers to recover
    /// after a `RecvError::Lagged` on the broadcast channel.
    ///
    /// Returns `None` if the implementation doesn't support watch channels (e.g. REST)
    /// or if no task with the given ID exists.
    fn task_status_watcher(
        &self,
        _task_id: &str,
    ) -> Option<tokio::sync::watch::Receiver<TaskState>> {
        None
    }

    /// Get initial set of tasks to display in the UI
    ///
    /// Returns separate collections for draft tasks and completed tasks that should be shown
    /// when the application starts. Drafts are editable, tasks are read-only.
    async fn get_initial_tasks(&self) -> (Vec<TaskInfo>, Vec<TaskExecution>);

    /// Auto-save modifications to a draft task
    ///
    /// Persists changes to a draft task to prevent data loss.
    async fn save_draft_task(
        &self,
        draft_id: &str,
        description: &str,
        repository: &str,
        branch: &str,
        models: &[AgentChoice],
    ) -> SaveDraftResult;

    /// Stop a running task/session
    async fn stop_task(&self, task_id: &str) -> TaskStopResult;

    /// Send a follow-up prompt to a running session.
    ///
    /// This injects a new user prompt mid-session so the agent can continue the
    /// conversation. The default implementation returns an error to signal that
    /// the concrete `TaskManager` does not yet support mid-session prompt
    /// injection.
    ///
    /// `LocalTaskManager` implements this by routing the text through the
    /// recorder/launcher's task-manager socket as `TaskManagerMessage::SendPrompt`.
    /// `RpcTaskManager` proxies the call to the daemon, which dispatches into
    /// the daemon's `LocalTaskManager` via the same control-plane RPC envelope
    /// as the other task-manager methods.
    async fn send_prompt(&self, _task_id: &str, _text: String) -> Result<(), String> {
        Err("send_prompt not supported by this TaskManager".to_string())
    }

    /// Clear/terminate a task/session.
    ///
    /// This is stronger than [`TaskManager::stop_task`]: implementations should
    /// best-effort force termination of the underlying session/process.
    ///
    /// Default behavior falls back to `stop_task` so existing implementations
    /// remain compatible.
    async fn clear_task(&self, task_id: &str) -> TaskStopResult {
        self.stop_task(task_id).await
    }

    /// Clean up an arena workspace for a given session ID.
    ///
    /// Called after the loser of an arena match has been stopped and its split-screen
    /// view collapsed. Implementations that provide COW workspace isolation should
    /// tear down the loser's branch/overlay. The default is a no-op for implementations
    /// that don't support workspace isolation.
    async fn cleanup_arena_workspace(&self, _session_id: &str) -> Result<(), String> {
        Ok(())
    }

    /// M13d (N4a): prepare a writable workspace ahead of session launch.
    ///
    /// The default implementation invokes the local `ah agent workspace
    /// prepare` flow directly. `RpcTaskManager` overrides this to drive
    /// the daemon's `PrepareWorkspace` control-plane RPC instead, so
    /// every consumer (TUI, REST, in-process) sees the same prepared
    /// workspace state for a given (repo, starting_point, mode).
    async fn prepare_workspace(
        &self,
        repo_path: std::path::PathBuf,
        starting_point: StartingPoint,
        working_copy_mode: crate::WorkingCopyMode,
        fs_snapshots: Option<String>,
        task_id: Option<String>,
    ) -> Result<crate::workspace_prep::PreparedWorkspace, String> {
        let payload = crate::workspace_prep::PrepareWorkspaceRequestPayload {
            repo_path,
            starting_point,
            working_copy_mode,
            fs_snapshots,
            task_id,
        };
        crate::workspace_prep::prepare_workspace_local(&payload).await
    }

    /// M13d (N4d): clean up a workspace previously returned by
    /// [`TaskManager::prepare_workspace`].
    ///
    /// The default implementation invokes the local cleanup helper.
    /// `RpcTaskManager` overrides this to drive the daemon's
    /// `CleanupWorkspace` RPC.
    async fn cleanup_workspace(
        &self,
        cleanup_token: &str,
        exec_path: &std::path::Path,
    ) -> Result<(), String> {
        crate::workspace_prep::cleanup_workspace_local(cleanup_token, exec_path).await
    }

    /// Get a human-readable description of this task manager
    fn description(&self) -> &str;

    /// Return the launch command lines for the provided parameters, if available.
    ///
    /// Local task managers can surface the exact commands they will run. Remote
    /// task managers typically return an empty list.
    fn launch_commands(&self, _params: &TaskLaunchParams) -> Vec<TaskLaunchCommand> {
        Vec::new()
    }
}

#[cfg(test)]
mod persisted_draft_tests {
    use super::*;

    #[test]
    fn persisted_draft_decoder_accepts_legacy_and_maps_versioned_agents() {
        assert!(
            agent_choices_from_persisted_draft("[]")
                .expect("legacy empty agent list")
                .is_empty()
        );

        let agents = agent_choices_from_persisted_draft(
            r#"{"format":"agent-harbor-rest-draft-v1","draft":{"prompt":"ship it","repo":{"mode":"git","url":"https://github.com/agent-harbor/main.git","branch":"main"},"agents":[{"type":"codex","version":"latest","instances":2}],"runtime":{"type":"devcontainer"},"delivery":{"mode":"pr"}}}"#,
        )
        .expect("versioned draft agents");
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].agent.software, AgentSoftware::Codex);
        assert_eq!(agents[0].agent.version, "latest");
        assert_eq!(agents[0].count, 2);
    }

    #[test]
    fn persisted_draft_decoder_fails_closed_for_unknown_agents_and_malformed_values() {
        assert!(
            agent_choices_from_persisted_draft(
                r#"{"format":"agent-harbor-rest-draft-v1","draft":{"prompt":"","repo":{"mode":"none"},"agents":[{"type":"not-a-real-agent","version":"latest","instances":1}],"runtime":{"type":"local"},"delivery":{"mode":"patch"}}}"#,
            )
            .expect_err("unknown agent type must fail")
            .contains("unknown agent type")
        );
        assert!(agent_choices_from_persisted_draft("{}").is_err());
        assert!(agent_choices_from_persisted_draft("not-json").is_err());
    }
}
