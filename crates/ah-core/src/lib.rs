// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core task and session lifecycle orchestration for Agent Harbor.
//!
//! This crate provides the foundational abstractions and orchestration logic for
//! managing agent tasks and sessions, including lifecycle management, state
//! transitions, and coordination with other AH components.

pub mod acp_probing;
pub mod agent_binary;
pub mod agent_catalog;
pub mod agent_executor;
pub mod agent_paths;
pub mod agent_selection;
pub mod agent_tasks;
pub mod async_entrypoint;
pub mod audit_manager;
pub mod autocomplete;
pub mod automation_host;
pub mod branch_ops;
pub mod branches_enumerator;
pub mod browser_version;
pub mod channel_registry;
pub mod child_working_dir;
pub mod communication;
pub mod control_plane_wire;
pub mod daemon_db_key_handoff;
pub mod dashboard_wire;
pub mod db;
pub mod desktop_input;
pub mod devshell;
pub mod editor;
pub mod email_channel;
pub mod error;
pub mod event_matching;
pub mod event_storage_policy;
pub mod expected_events;
pub mod expected_events_client;
pub mod filtered_snapshot_policy;
pub mod heartbeat;
pub mod launch_temp_dir;
pub mod local_branches_enumerator;
pub mod local_repositories_enumerator;
pub mod local_task_manager;
pub mod mitmproxy_parser;
pub mod nodejs_interpreter;
pub mod observed_events;
pub mod onboard;
pub mod session_registry_wire;
pub mod supervised_launch_wire;
pub use ah_proc_contain::server_secrets;
// Path forms of every OS, read lexically on any host: a transcript's working
// directory is classified by the form it was written in.
pub mod path_forms;
pub mod push;
pub mod recorder_control;
pub mod recorder_process;
pub mod remote_branches_enumerator;
pub mod remote_repositories_enumerator;
pub mod remote_workspace_files_enumerator;
pub mod repositories_enumerator;
pub mod repository;
pub mod resident;
pub mod rest_task_manager;
pub mod server_lifecycle;
pub mod session;
pub mod session_control;
pub mod session_forker;
pub mod session_workspace_cleanup;
pub mod structured_prompt;
// Compiled on every platform: `ah review` resolves its subject checkout
// through it everywhere; only the Linux sandbox binds what it discovers.
pub mod repository_isolation;
// M13 — the identity an agent session runs as, and the fail-closed guard
// that keeps a service-hosted daemon from spawning one with its own token.
pub mod fleet_target;
pub mod scratch_workspace;
pub mod session_identity;
pub mod session_report_file;
pub mod session_shim_environment;
pub mod session_writer;
pub mod shim_event_adapter;
pub mod slack_channel;
pub mod starting_point_selector;
pub mod state_roots;
pub mod status_reporter;
pub mod task;
pub mod task_config;
pub mod task_executor;
pub mod task_manager;
pub mod task_manager_ipc;
pub mod task_manager_wire;
pub mod telegram_channel;
#[cfg(test)]
mod test_env;
pub mod user_home;
pub mod webui_channel;
pub mod workspace;
pub mod workspace_files_enumerator;
pub mod workspace_prep;
pub mod workspace_source;
pub mod workspace_terms_enumerator;

/// Core result type used throughout the AH system.
pub type Result<T> = std::result::Result<T, Error>;

/// Core error type that encompasses all AH operations.
pub use error::Error;

/// Task lifecycle management and orchestration.
pub use task::{Task, TaskId, TaskStateManager, TaskStatus};

/// Session lifecycle management and orchestration.
pub use session::{Session, SessionId, SessionManager, SessionStatus};

/// Agent task file management and operations.
pub use agent_tasks::AgentTasks;

/// Interactive editor integration for task content creation.
pub use editor::{
    EDITOR_HINT, EditorError, PLAN_PROMPT_EXTENSION, PLAN_PROMPT_PREFIX, PROMPT_FILE_ENV,
    PROMPT_KIND_ENV, PROMPT_WORKSPACE_ENV, PromptKind, SCRATCH_DIR_NAME, TASK_PROMPT_EXTENSION,
    TASK_PROMPT_PREFIX, classify_prompt_path, edit_content_interactive,
    edit_content_interactive_for, edit_content_interactive_with_hint, prompt_scratch_dir,
};

/// Nix devshell detection and parsing utilities.
pub use devshell::devshell_names;

/// Push operations and remote management utilities.
pub use push::{PushHandler, PushOptions, parse_push_to_remote_flag};

/// Database integration for persistence and utilities.
pub use db::DatabaseManager;

/// Database utilities (partitioning, read replicas).
pub use db::{
    PoolStats, ReplicaAwarePool, ReplicaConfig, create_tenant_partition, drop_tenant_partition,
    partition_name_for_tenant, sanitize_tenant_id,
};

/// Re-export SplitMode from ah-domain-types for convenience
pub use ah_domain_types::SplitMode;
/// Task manager abstraction for different execution modes (local, remote, mock).
pub use task_manager::{
    DelegationKind, OrchestrationKind, PlanEntry, PlanEntryStatus, SessionEvent, TaskLaunchCommand,
    TaskLaunchParams, TaskLaunchResult, TaskManager, TaskStopResult,
};

/// Local task manager for direct execution on the local machine.
/// In M13c the multiplexer-driving code moved out of `ah-core` into
/// `ah-tui-multiplexer`; this is the headless variant.
pub use local_task_manager::LocalTaskManager;

/// Workspace file enumeration for repositories.
pub use remote_workspace_files_enumerator::RemoteWorkspaceFilesEnumerator;

/// Re-export domain types
pub use ah_domain_types::{LogLevel, TaskState, ToolStatus, WorkingCopyMode};

/// Agent execution engine for spawning and managing agent processes.
pub use agent_executor::{AgentExecutionConfig, AgentExecutor, SESSION_RECORDING_AHR_FILE_NAME};

/// Agent catalog and enumeration functionality.
pub use agent_catalog::{
    AgentCatalogError, AgentCatalogProvider, AgentCatalogResult, AgentsEnumerator,
    LocalAgentCatalog, LocalAgentCatalogConfig, MockAgentsEnumerator, RemoteAgentCatalog,
    RemoteAgentCatalogConfig,
};

/// REST API-based task manager implementation.
pub use rest_task_manager::{
    GenericRestTaskManager, RestApiClient, RestTaskManager, session_event_from_contract,
};

/// Repository catalog and discovery infrastructure.
pub use repository::{
    BranchInfo, BranchState, RepositoryInfo, RepositoryProvider, RepositoryRegistry,
    RepositoryRegistryConfig, RepositoryState,
};

/// Workspace files enumeration for repository file discovery.
pub use workspace_files_enumerator::{
    EmptyWorkspaceFilesEnumerator, FileStream, RepositoryError, RepositoryFile,
    WorkspaceFilesEnumerator,
};

/// Workspace term enumeration for autocomplete support.
pub use workspace_terms_enumerator::{
    DefaultWorkspaceTermsEnumerator, LookupOutcome, MockWorkspaceTermsEnumerator, TermEntry,
    WorkspaceTermsEnumerator,
};

/// Repository enumeration for discovering available repositories.
pub use repositories_enumerator::RepositoriesEnumerator;

/// Branch enumeration for discovering branches within repositories.
pub use branches_enumerator::BranchesEnumerator;

/// Local repository enumerator implementation.
pub use local_repositories_enumerator::LocalRepositoriesEnumerator;

/// Remote repository enumerator implementation.
pub use remote_repositories_enumerator::RemoteRepositoriesEnumerator;

/// Local branch enumerator implementation.
pub use local_branches_enumerator::LocalBranchesEnumerator;

/// Remote branch enumerator implementation.
pub use remote_branches_enumerator::RemoteBranchesEnumerator;

/// ACP event capture infrastructure for observing tool executions.
///
/// This module provides data structures for capturing and recording tool execution
/// events when Agent Harbor acts as the ACP client (executing tools on behalf of agents).
pub use observed_events::{
    AgentType, CALL_OUTSIDE_THIS_FILE, FileModificationType, ObservedEvent, ObservedEventKind,
    ObservedEventTimeline, SESSION_INFO_PR_NUMBER, SESSION_INFO_PR_REPOSITORY, SESSION_INFO_PR_URL,
    SessionMetadata, TOOL_CALL_LOCATION_ARG, TOOL_CALL_RECORD_ARG, TOOL_EXECUTION_ID_ARG,
    ToolResult, UNNAMED_TOOL,
};

/// Expected events infrastructure for capturing tool_use blocks from LLM responses.
///
/// This module provides data structures for capturing "expected events" that are extracted
/// from LLM responses BEFORE the agent executes them, enabling predictive filtering
/// and verification.
pub use expected_events::{ApiFormat, ExpectedEvent, ExpectedEventTimeline, ToolArgsSignature};

/// Client for receiving expected event notifications from llm-api-proxy.
///
/// This module provides a client that connects to the notification socket and
/// receives events as they are extracted from LLM responses.
pub use expected_events_client::{
    ExpectedEventData as ClientExpectedEventData,
    ExpectedEventRequest as ClientExpectedEventRequest,
    ExpectedEventResponse as ClientExpectedEventResponse, ExpectedEventsClient,
    ExpectedEventsClientError,
};

/// Event storage policy configuration for session event persistence.
pub use event_storage_policy::EventStoragePolicy;

/// Event matching infrastructure for correlating expected and observed events.
///
/// This module provides logic for matching observed events (actual tool executions)
/// against expected events (tool_use blocks from LLM responses).
pub use event_matching::{
    MatchResult, MatchType, batch_match, find_unmatched_expected, match_observed_to_expected,
    signatures_match,
};

/// Session writer abstraction for generating agent session files.
///
/// This module provides the trait and types for generating, trimming, and modifying
/// session files from observed event timelines. Each agent type has its own session
/// file format.
pub use session_writer::{AgentSessionWriter, SessionFileContent};

/// Shim event adapter for converting command trace protocol events to ObservedEvents.
///
/// This module provides the adapter that bridges the low-level command tracing protocol
/// (from `ah-command-trace-proto`) to the high-level event timeline used by Agent Harbor's
/// observability system.
pub use shim_event_adapter::ShimEventAdapter;

/// Filtered snapshot policy for non-ACP mode.
///
/// This module provides the policy for deciding whether observed events should trigger
/// filesystem snapshots. In non-ACP mode, third-party agents may execute commands internally
/// that are NOT requested by the LLM. The filtered snapshot policy filters these out by
/// comparing observed events against expected events from LLM responses.
pub use filtered_snapshot_policy::{
    FilteredSnapshotPolicy, MatchingConfig, SkipReason, SnapshotDecision, SnapshotPriority,
};

/// Session forking workflow for branching from snapshot points.
///
/// This module provides the [`SessionForker`] orchestrator that enables users to branch
/// from any snapshot point and continue in a new direction. The forking workflow involves
/// restoring filesystem state, generating trimmed session files, injecting user messages,
/// and preparing launch configurations.
pub use session_forker::{
    AgentLaunchConfig, AgentRestoreSupport, ForkAccountAffinityRequest, ForkChildPolicy, ForkError,
    ForkedSession, InPlaceForkTarget, ReconstructedFork, RestoreMethod, ResumeArgsError,
    SessionForker, agent_restore_support, in_place_fork_unsupported_reason,
    prepare_gemini_session_path, replay_turns, resolve_fork_account_affinity, resume_recipe,
};

/// Audit management for sandbox filesystem access logging.
///
/// This module provides the [`AuditManager`] for collecting and persisting
/// audit events from the sandbox supervisor. It supports both real-time streaming
/// and database persistence.
pub use audit_manager::{AuditManager, AuditManagerConfig, AuditQuery};

/// Real user home directory resolution, bypassing `$HOME`.
///
/// Critical for credential copying when Agent Harbor runs inside a sandboxed
/// environment (e.g., Claude Code sets HOME to its agent sandbox directory).
pub use user_home::resolve_real_user_home;

/// Every directory Agent Harbor keeps host state under — the one list a view
/// must keep live. See [`state_roots`].
pub use state_roots::{ah_state_roots, ensure_ah_state_roots_exist};

/// The home this process should treat as `~` — the resolver every **write**
/// must go through, because it is the only one an isolated caller can redirect.
///
/// `dirs::home_dir()` is not a substitute: on Windows it is
/// `SHGetKnownFolderPath(FOLDERID_Profile)` and ignores `HOME`/`USERPROFILE`
/// entirely, so code that writes through it escapes test isolation on Windows
/// while looking correct on Linux. See [`user_home`] for the full analysis.
pub use user_home::{
    AH_TEST_HOME_ENV, ah_base_config_dir, is_callers_own_home, project_materializer_dir,
    resolve_effective_config_dir, resolve_effective_local_data_dir, resolve_effective_user_home,
};

/// REST API server lifecycle management.
///
/// This module provides functionality for on-demand server launch, PID file management,
/// health checks, and graceful shutdown. Use [`ensure_server_running`] to ensure
/// a REST server is available before making API calls.
///
/// [`ensure_server_running`]: server_lifecycle::ensure_server_running
pub use server_lifecycle::{
    DEFAULT_REST_SERVER_PORT, PidFileContents, ServerLifecycle, check_server_health,
    detect_running_server, ensure_server_running, is_process_running, pid_file_path, read_pid_file,
    remove_pid_file, stop_server, write_pid_file,
};

/// Node.js interpreter selection and resolution for the TypeScript loop driver.
///
/// This module provides the logic for locating and validating Node.js interpreters
/// when using the `agent-harbor` task executor. It supports auto-detection,
/// Electron binary location, and explicit path configuration.
///
/// Use [`find_nodejs_interpreter`] to resolve a [`NodejsInterpreter`] configuration
/// to an executable [`NodejsCommand`].
///
/// [`find_nodejs_interpreter`]: nodejs_interpreter::find_nodejs_interpreter
/// [`NodejsInterpreter`]: ah_domain_types::NodejsInterpreter
/// [`NodejsCommand`]: nodejs_interpreter::NodejsCommand
pub use nodejs_interpreter::{
    ElectronLaunchConfig, NodejsCommand, NodejsInterpreterError, find_electron_binary,
    find_electron_for_automation, find_nodejs_interpreter, find_nodejs_interpreter_async,
    find_system_node, validate_interpreter_path,
};

/// Task executor abstraction for native and agent-harbor execution modes.
///
/// This module provides the core executor trait and implementations that enable
/// different execution strategies for agent tasks. Use [`create_executor`] to
/// create an executor based on the configured [`TaskExecutorEngine`].
///
/// [`create_executor`]: task_executor::create_executor
/// [`TaskExecutorEngine`]: ah_domain_types::TaskExecutorEngine
pub use task_executor::{
    AgentHarborExecutor, ExecutorConfig, ExecutorConfigBuilder, ExecutorOutput, ExecutorResult,
    NativeExecutor, TaskExecutor, TaskExecutorError, create_executor, create_executor_with_options,
};
