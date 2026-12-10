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
use ah_domain_types::{AgentChoice, AgentOutputConfig, TaskExecution, TaskInfo, TaskState};
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
use ah_local_db::models::DraftRecord;
use async_trait::async_trait;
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

/// `TaskLaunchParams::sandbox_spec` on the wire: the spec's versioned JSON
/// form ([`ah_domain_types::sandbox::SandboxSpec::to_json_value`]), re-validated
/// when read.
mod sandbox_spec_serde {
    use ah_domain_types::sandbox::SandboxSpec;
    use serde::{Deserialize as _, Deserializer, Serialize as _, Serializer};

    pub fn serialize<S: Serializer>(
        spec: &Option<SandboxSpec>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        spec.as_ref().map(SandboxSpec::to_json_value).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<SandboxSpec>, D::Error> {
        Option::<serde_json::Value>::deserialize(deserializer)?
            .map(|value| SandboxSpec::from_json_value(&value).map_err(serde::de::Error::custom))
            .transpose()
    }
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
    /// The sandbox spec the launching command resolved
    /// (`specs/Sandboxing/Sandbox-Spec.md` § Crossing process boundaries):
    /// the agent process is handed it as a file (`--resolved-sandbox-spec`)
    /// and does not resolve again. Takes precedence over `sandbox_profile`.
    #[serde(default, with = "sandbox_spec_serde")]
    sandbox_spec: Option<ah_domain_types::sandbox::SandboxSpec>,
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
    create_metadata_commits: Option<bool>,
    notifications: Option<bool>,
    labels: Option<Vec<(String, String)>>,
    fleet: Option<String>,
    mcp_servers: Option<Vec<McpServerConfig>>,
    /// Extensions (`name[@version][:key=value…]`, a SaaS connector or
    /// department preset among them) the launched agent enables with `--with`.
    with_extensions: Option<Vec<String>>,
    /// Run in headless mode (no TTY required, useful for tests)
    headless: bool,
    /// Human-readable title for the task, used for tmux window names.
    /// Derived from the dashboard card title (e.g. first line of description).
    title: Option<String>,
    /// The front-end that launches the task (`cli`, `tui`, ...), which its
    /// sessions record as their origin (`specs/Session-Lifecycle.md`
    /// FES-AREQ10). `None`: the request names none, and the server decides.
    #[serde(default)]
    origin_front_end: Option<ah_domain_types::OriginFrontEnd>,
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
    sandbox_spec: Option<ah_domain_types::sandbox::SandboxSpec>,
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
    create_metadata_commits: Option<bool>,
    notifications: Option<bool>,
    labels: Option<Vec<(String, String)>>,
    fleet: Option<String>,
    mcp_servers: Option<Vec<McpServerConfig>>,
    /// Extensions (`name[@version][:key=value…]`, a SaaS connector or
    /// department preset among them) the launched agent enables with `--with`.
    with_extensions: Option<Vec<String>>,
    /// Run in headless mode (no TTY required, useful for tests)
    headless: Option<bool>,
    /// Human-readable title for tmux window naming
    title: Option<String>,
    /// The front-end that launches the task (see TaskLaunchParams).
    origin_front_end: Option<ah_domain_types::OriginFrontEnd>,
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

    /// The resolved sandbox spec the agent process runs under, when the
    /// launching command resolved one.
    pub fn sandbox_spec(&self) -> Option<&ah_domain_types::sandbox::SandboxSpec> {
        self.sandbox_spec.as_ref()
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

    /// The `--with` selections the launched agent command carries: empty when
    /// the task asked for none.
    pub fn with_extensions(&self) -> &[String] {
        self.with_extensions.as_deref().unwrap_or_default()
    }

    /// Get headless setting (useful for tests without TTY)
    pub fn headless(&self) -> bool {
        self.headless
    }

    /// Get the human-readable title for tmux window naming
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// The front-end that launches the task, when it named itself.
    pub fn origin_front_end(&self) -> Option<&ah_domain_types::OriginFrontEnd> {
        self.origin_front_end.as_ref()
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
            sandbox_spec: None,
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
            create_metadata_commits: None,
            notifications: None,
            labels: None,
            fleet: None,
            mcp_servers: None,
            with_extensions: None,
            headless: None,
            title: None,
            origin_front_end: None,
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

    /// Set the resolved sandbox spec the agent process runs under (it then
    /// receives the spec, not a profile name or flags).
    pub fn sandbox_spec(mut self, spec: ah_domain_types::sandbox::SandboxSpec) -> Self {
        self.sandbox_spec = Some(spec);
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

    /// Set the Extensions the launched agent enables with `--with` (each
    /// `name[@version][:key=value…]`). Resolved by the agent launch itself, so a
    /// connector or preset expands there and an unknown name fails closed.
    pub fn with_extensions(mut self, selections: Vec<String>) -> Self {
        self.with_extensions = Some(selections);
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

    /// Name the front-end that launches the task (FES-AREQ10).
    pub fn origin_front_end(mut self, origin: ah_domain_types::OriginFrontEnd) -> Self {
        self.origin_front_end = Some(origin);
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
            sandbox_spec: self.sandbox_spec,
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
            create_metadata_commits: self.create_metadata_commits,
            notifications: self.notifications,
            labels: self.labels,
            fleet: self.fleet,
            mcp_servers: self.mcp_servers,
            with_extensions: self.with_extensions,
            headless: self.headless.unwrap_or(false),
            title: self.title,
            origin_front_end: self.origin_front_end,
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

// SessionEvent, PlanEntry, OutputStats, TokenUsage, and associated types are
// defined canonically in `ah-domain-types` and re-exported here for compatibility.
pub use ah_domain_types::session_event::{
    DelegationKind, ModalityTokenUsage, OrchestrationKind, OutputStats, PipelineSegmentStatus,
    PlanEntry, PlanEntryStatus, SessionAgentQuestionKind, SessionAgentQuestionOption, SessionEvent,
    TokenUsage, TokenUsagePhase, TokenUsageSource,
};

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
///
/// Its `Debug` form names the `env` entries and withholds their values: the
/// environment carries the task's own variables, credentials included, in
/// the agent environment channel (`crate::agent_env_channel`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Additional env vars to set on the spawned process (key/value). It
    /// holds the agent environment channel (`AH_AGENT_ENV`) when the task
    /// has variables: hand it to the spawned process's environment only,
    /// never to a command line or a log.
    pub env: Vec<(String, String)>,
    /// Working directory to launch the agent in (the prepared workspace).
    pub working_dir: PathBuf,
    /// Path to the workspace itself when an isolated workspace was
    /// prepared (None for in-place execution).
    pub workspace_path: Option<PathBuf>,
}

impl std::fmt::Debug for PreparedSession {
    /// Shows every field, and of `env` only the names.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedSession")
            .field("session_id", &self.session_id)
            .field("recorder_socket_path", &self.recorder_socket_path)
            .field("agent_argv", &self.agent_argv)
            .field(
                "env",
                &self.env.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
            )
            .field("working_dir", &self.working_dir)
            .field("workspace_path", &self.workspace_path)
            .finish()
    }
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

    /// The Fleet choices a launch may name ([`crate::fleet_target`],
    /// Self-Hosted-Fleet M14): the workstation, then each connected server of
    /// the daemon and each of its executors. Only the daemon's task manager
    /// (over the control socket) knows any servers; every other one offers
    /// the workstation alone.
    async fn fleet_target_choices(&self) -> Vec<String> {
        vec![crate::fleet_target::LOCAL_FLEET_CHOICE.to_string()]
    }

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

    /// Finish the workspace removals a previous task-manager process recorded
    /// and did not complete: remove the recorded workspace of every session
    /// that is not in `live_sessions` (Git-Based-Snapshots.md § Cleanup, "Task
    /// session worktrees"). The daemon calls this on startup, once its
    /// stale-recording reconciliation has decided which sessions still have a
    /// live recorder. Returns how many workspaces were removed. The default,
    /// for implementations that prepare no workspaces, removes nothing.
    async fn reconcile_session_workspaces(
        &self,
        _live_sessions: &std::collections::HashSet<String>,
    ) -> Result<usize, String> {
        Ok(0)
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

#[cfg(test)]
mod prepared_session_tests {
    use super::*;

    /// The `Debug` form of a prepared session names its environment and
    /// shows none of its values, which can be the task's credentials.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_flags_prepared_session_debug_withholds_env_values() {
        let secret = "sk-prepared-session-debug-secret";
        let prepared = PreparedSession {
            session_id: "sess-debug".to_string(),
            recorder_socket_path: PathBuf::from("/tmp/task-manager.sock"),
            agent_argv: vec![OsString::from("ah"), OsString::from("codex")],
            env: vec![
                (
                    "AH_AGENT_ENV".to_string(),
                    format!(r#"{{"v":1,"vars":[["K","{secret}"]]}}"#),
                ),
                ("OPENAI_API_KEY".to_string(), secret.to_string()),
            ],
            working_dir: PathBuf::from("/work"),
            workspace_path: None,
        };
        let shown = format!("{prepared:?} {prepared:#?}");
        for expected in [
            "sess-debug",
            "AH_AGENT_ENV",
            "OPENAI_API_KEY",
            "codex",
            "/work",
        ] {
            assert!(shown.contains(expected), "{expected} is shown: {shown}");
        }
        assert!(!shown.contains(secret), "an env value is shown: {shown}");
    }
}
