// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Domain types for the Agent Harbor software suite
//!
//! This crate contains the core domain types that are shared across
//! different parts of the Agent Harbor system, including the TUI,
//! REST API, local database, and other components.
//!
//! These types represent the business domain entities and should be
//! UI-agnostic, reusable across different contexts.

pub mod account_standing;
pub mod active_proxy;
pub mod agent;
pub mod agent_browser_profile_dirs;
pub mod agent_config_delivery;
pub mod agent_config_names;
pub mod agent_harbor_state;
pub mod agent_version;
pub mod auto_answer_timing;
pub mod beneath;
pub mod browser_profile;
pub mod browser_stores;
pub mod build_channel;
pub mod canonical_json;
pub mod capture_dir;
pub mod cli;
pub mod client_stores;
pub mod cloud_account;
pub mod cloud_session;
pub mod command_diagnostics;
pub mod compaction;
pub mod convergence;
pub mod conversation;
pub mod delegated_agent;
pub mod desktop_artifacts;
pub mod desktop_cadence;
pub mod desktop_protocol;
pub mod desktop_requests;
pub mod desktop_session;
pub mod egress_host;
pub mod executor_features;
pub mod experimental_features;
pub mod extra_capability;
pub mod fs_snapshots;
pub mod history_index_features;
pub mod history_key_storage;
pub mod launch_account;
pub mod login_surface;
pub mod manager_feed;
pub mod manager_feed_launch;
pub mod manager_journal;
pub mod manager_seed;
pub mod mcp;
pub mod model_defaults;
pub mod monitor_bootstrap;
pub mod multi_os;
pub mod notification_notice;
pub mod notification_readers;
pub mod overload_timing;
pub mod owned_process;
pub mod practice_owner;
pub mod prefix_normalization;
pub mod private_dir;
pub mod proxy_note;
pub mod remote_view;
pub mod replica_ids;
pub mod repository;
pub mod sandbox;
pub mod scheduled_task;
pub mod screen_activity;
pub mod secret_patterns;
pub mod session;
pub mod session_account;
pub mod session_event;
pub mod session_execution_profile;
pub mod session_handle;
pub mod session_origin;
pub mod session_priority;
pub mod session_spec;
pub mod session_supervision;
pub mod speech_events;
pub mod spend;
pub mod starting_point;
pub mod task;
pub mod telemetry_badge;
pub mod test_harness;
pub mod tui_inject;
pub mod windows_state_hiding;
pub mod workspace;
pub mod workspace_starting_point;

// Re-export commonly used types
pub use agent::{
    AcpLaunchCommand, AgentCapabilities, AgentCapability, AgentCatalog, AgentChoice, AgentMetadata,
    AgentSoftware, AgentSoftwareAlias, AgentSoftwareAliasMatch, AgentSoftwareBuild,
    AgentSoftwareParseError, CredentialSwitchStrategy, CredentialSwitchingCapability,
    ExtensionPieceSupport, ExtensionTranslationCapability, ModelInfo, REMOTE_PROXY_AGY_AICODE_HOST,
    REMOTE_PROXY_AGY_UNLEASH_HOST, REMOTE_PROXY_AMP_AUTH_HOST, REMOTE_PROXY_AMP_HOST,
    REMOTE_PROXY_AUTH_HOSTS, REMOTE_PROXY_CLAUDE_AUTH_HOST, REMOTE_PROXY_DASHSCOPE_HOSTS,
    REMOTE_PROXY_GITHUB_COPILOT_HOST, REMOTE_PROXY_IDENTITY_HOSTS, REMOTE_PROXY_OPENROUTER_HOST,
    REMOTE_PROXY_SESSION_SCOPED_HOSTS, remote_proxy_all_routed_hosts, remote_proxy_intercept_hosts,
    remote_proxy_optional_ca_hosts, remote_proxy_provider_hosts, remote_proxy_relay_hosts,
    remote_proxy_second_ca_hosts,
};
pub use auto_answer_timing::{AutoAnswerTiming, UnknownAutoAnswerTiming};
pub use build_channel::{
    BUILD_CHANNEL, BuildChannel, BuildIdentity, CHECKOUT_ID, SOURCE_REVISION,
    build_info_exposition, build_info_version, display_version,
};
pub use command_diagnostics::redact_cli_args_for_diagnostics;
pub use convergence::{
    MIN_CLEAN_INDEPENDENT_REVIEWERS, MIN_ROUNDS_WITH_FINDINGS, MIN_SURVIVED_RE_REVIEWS,
    ReviewerVerdict, count_clean_reviewers, meets_findings_history_floor, meets_reviewer_floor,
    meets_survived_re_review_floor, round_counts_as_survived_re_review, round_recorded_a_finding,
};
pub use executor_features::{
    AttributeConstraint, FeatureDescriptor, FeatureHealth, FeatureName, FeatureNameError,
    FeatureScope, FeatureSetHash, RequiredFeature, feature_set_hash,
};
pub use experimental_features::ExperimentalFeature;
pub use fs_snapshots::{SnapshotProviderKind, WorkingCopyMode, WorkspacePrepareOutput};
pub use launch_account::{
    AccountChoice, AccountChoiceError, AccountStrategy, SETTING_ACCOUNT, SETTING_ACCOUNTS_STRATEGY,
    UnknownStrategy,
};
pub use mcp::{McpServerConfig, McpServerConfigEntry, McpServersConfig, McpTransportType};
pub use multi_os::*;
pub use repository::*;
pub use session::{AgentActivitySink, AgentActivitySource, SessionLiveness, SessionState};
pub use session_account::{
    AccountLineageEntry, AccountLineageReason, AccountLineageReplay, ActiveRateLimitWait,
    DISJOINT_DATA_SOURCE_POLICY_CODE, DataSourceGovernance, DecodedAccountEvent,
    DisjointDataSourcePolicy, DisjointDataSourceReason, DurableAccountEvent,
    DurableAccountEventCodec, RateLimitWaitMode, RateLimitWaitOutcome, SessionAccountAffinity,
    SessionAccountEvent, SessionLlmPolicySummary, WorkspaceFacts, account_label,
};
pub use session_event::{
    AgentSessionReport, CostLineage, DelegationKind, LlmUsageRecord, ModalityTokenUsage,
    OrchestrationKind, OutputStats, PermissionOptionKind, PipelineSegmentStatus, PlanEntry,
    PlanEntryStatus, PreventedHaltLeafCount, SessionAgentQuestionKind, SessionAgentQuestionOption,
    SessionEvent, TokenUsage, TokenUsagePhase, TokenUsageSource,
};
pub use session_execution_profile::{
    ProfileChangeKind, ProfileSubject, ProfileVersionRef, SESSION_EXECUTION_PROFILE_CHANGED_EVENT,
    SessionExecutionProfileChanged,
};
pub use session_origin::{
    MAX_FRONT_END_ID_LEN, ORIGIN_FRONT_END_ENV, OriginFrontEnd, ParseOriginFrontEndError,
    TUI_DESCRIPTOR_ID, WEBUI_DESCRIPTOR_ID, is_valid_front_end_id,
};
pub use session_priority::{ParseSessionPriorityError, SessionPriority};
pub use session_spec::SessionSpec;
pub use session_supervision::{
    ActivationPayloadIdentity, ActivationPayloadSource, AhrContinuationCheckpoint, AhrImportMode,
    AuthorizedTerminalAcceptance, BlockedRecovery, BlockedRecoveryKind, CompletionAcceptance,
    CompletionProof, ContinuationOperationEvidence, ContinuationOperationKind,
    ContinuationOperationState, DesiredProgress, ExecutorAssignmentState, ExecutorSelector,
    ExecutorSessionAssignment, ForkParentPreservationEvidence, Initiator, InitiatorKind,
    ObservedExecution, RecoveryCause, RecoveryEvidence, RecoveryEvidenceClass,
    RecoveryEvidenceRecord, SessionContinuationOperation, SessionObligationState,
    SupervisionStateError, TargetExecutionProfile, TerminalAction, TerminalActionKind,
    TerminalEvidence, TerminalTransitionEvidence, WakeBehavior,
    session_obligation_payload_reference_id, session_obligation_release_authority_digest,
};
pub use starting_point::{
    BuildConfig, StartingPoint, StartingPointId, StartingPointKind, StartingPointMode, StorageStats,
};
pub use task::*;

// Re-export shared enums and constants
pub use task::{
    AgentOutputConfig, AgentUiStyle, AutoAnswerCategory, DEFAULT_AGENT_UI_STYLE_STR,
    DEFAULT_NODEJS_INTERPRETER_STR, DEFAULT_TASK_EXECUTOR_STR, MultiplexerType, NodejsInterpreter,
    OutputFormat, SplitMode, TaskExecutorConfig, TaskExecutorEngine, TaskState, TaskStatus,
    ToolStatus,
};

// Re-export workspace utilities
pub use workspace::{
    DaemonPaths, LINUX_SYSTEM_SOCKET_DIR, ZFS_CLONE_MOUNT_ROOT, ah_run_dir, ah_state_base_dir,
    detect_workspace_root, dev_mode_applies, dev_mode_for, get_default_fuse_runtime_dir,
    get_default_log_dir, get_default_mount_point, get_default_socket_path, get_worktree_suffix,
    is_dev_mode, path_hash, workspace_identifier, zfs_clone_mount_component,
};
// Only Linux resolves the machine-wide socket, so the selector is Linux-only;
// the directory it selects from is not (see `LINUX_SYSTEM_SOCKET_DIR`: every
// platform must be able to *recognise* and refuse that socket).
#[cfg(target_os = "linux")]
pub use workspace::select_linux_production_socket;
