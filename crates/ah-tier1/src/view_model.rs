// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use ah_core::{
    EmptyWorkspaceFilesEnumerator, RepositoryFile, SplitMode, WorkspaceFilesEnumerator,
    task_manager::{StartingPoint, TaskLaunchParams},
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_repo::VcsRepo;
use ah_workflows::{
    WorkflowCommand, WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator,
};
use futures::StreamExt;

use crate::{audio::AudioEntryEvent, tray::TrayAudioState};

const MAX_DESKTOP_CAPTURE_EVENTS: usize = 4;

/// Static agent metadata consumed by the launcher selector view-model.
///
/// M12d keeps fixture data local, but the type is intentionally daemon-shaped:
/// later milestones can hydrate the same model from real capability discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDefinition {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub version: String,
}

/// Static repository metadata consumed by the launcher selector view-model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoDefinition {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub branches: Vec<BranchDefinition>,
}

/// Static branch metadata for a repository selector row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchDefinition {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub validation_state: ValidationState,
}

/// Validation state rendered by repository and branch selector rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationState {
    Checking,
    Valid,
    Invalid,
}

impl ValidationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::Valid => "valid",
            Self::Invalid => "invalid",
        }
    }
}

/// Static repository-file metadata consumed by `@` autocomplete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAutocompleteDefinition {
    pub path: String,
    pub detail: String,
}

impl From<RepositoryFile> for FileAutocompleteDefinition {
    fn from(file: RepositoryFile) -> Self {
        Self {
            path: file.path,
            detail: file.detail.unwrap_or_else(|| "Repository file".to_owned()),
        }
    }
}

/// Static workflow metadata consumed by `/` autocomplete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowAutocompleteDefinition {
    pub name: String,
    pub detail: String,
}

impl From<WorkflowCommand> for WorkflowAutocompleteDefinition {
    fn from(command: WorkflowCommand) -> Self {
        Self {
            name: command.name,
            detail: command.description.unwrap_or_else(|| "Workflow command".to_owned()),
        }
    }
}

/// Synchronous autocomplete snapshot used by the Slint launcher.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutocompleteSnapshot {
    pub files: Vec<FileAutocompleteDefinition>,
    pub workflows: Vec<WorkflowAutocompleteDefinition>,
}

impl AutocompleteSnapshot {
    pub fn new(
        files: Vec<FileAutocompleteDefinition>,
        workflows: Vec<WorkflowAutocompleteDefinition>,
    ) -> Self {
        Self { files, workflows }
    }

    pub async fn from_enumerators(
        workspace_files: &dyn WorkspaceFilesEnumerator,
        workspace_workflows: &dyn WorkspaceWorkflowsEnumerator,
    ) -> anyhow::Result<Self> {
        let mut file_stream = workspace_files.stream_repository_files().await?;
        let mut files = Vec::new();
        while let Some(file) = file_stream.next().await {
            files.push(file?.into());
        }

        let workflows = workspace_workflows
            .enumerate_workflow_commands()
            .await?
            .into_iter()
            .map(Into::into)
            .collect();

        Ok(Self { files, workflows })
    }

    pub fn from_workspace_path(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let workflow_config = WorkflowConfig::default();

        match VcsRepo::new(path.as_ref()) {
            Ok(repo) => {
                let workflow_processor = WorkflowProcessor::for_repo(workflow_config, repo.root())
                    .unwrap_or_else(|_| WorkflowProcessor::new(WorkflowConfig::default()));
                runtime.block_on(Self::from_enumerators(&repo, &workflow_processor))
            }
            Err(_) => {
                let workspace_files = EmptyWorkspaceFilesEnumerator;
                let workflow_processor = WorkflowProcessor::new(workflow_config);
                runtime.block_on(Self::from_enumerators(
                    &workspace_files,
                    &workflow_processor,
                ))
            }
        }
    }
}

/// The active autocomplete source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutocompleteKind {
    File,
    Workflow,
}

impl AutocompleteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Workflow => "workflow",
        }
    }
}

/// Render-ready autocomplete row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocompleteOptionView {
    pub label: String,
    pub detail: String,
    pub replacement: String,
    pub kind: AutocompleteKind,
    pub highlighted: bool,
}

/// Render-ready agent option after filtering and keyboard highlighting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentOptionView {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub selected_count: i32,
    pub highlighted: bool,
}

/// Render-ready selected-agent badge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedAgentView {
    pub id: String,
    pub label: String,
    pub count: i32,
}

/// Render-ready repository or branch selector option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorOptionView {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub selected: bool,
    pub validation_state: ValidationState,
}

/// Top-level Slint launcher mode selected by direct shortcut or the mode tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherMode {
    CodingTask,
    WebChat,
}

impl LauncherMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CodingTask => "coding",
            Self::WebChat => "chat",
        }
    }
}

impl std::str::FromStr for LauncherMode {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "coding" => Ok(Self::CodingTask),
            "chat" => Ok(Self::WebChat),
            _ => Err(()),
        }
    }
}

/// Static web-chat service metadata used by the launcher selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatServiceDefinition {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub availability: ChatServiceAvailability,
    pub supports_deep_research: bool,
    pub supports_deep_think: bool,
    pub supports_streaming: bool,
}

/// Availability state rendered for browser-backed web chat services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatServiceAvailability {
    Available,
    AuthNeeded,
    Unavailable,
}

impl ChatServiceAvailability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::AuthNeeded => "sign in",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Per-service result state rendered after a browser-backed fanout attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatServiceRunStatus {
    Completed,
    Failed,
}

impl ChatServiceRunStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Completed => "done",
            Self::Failed => "failed",
        }
    }

    fn tone(self) -> &'static str {
        match self {
            Self::Completed => "success",
            Self::Failed => "error",
        }
    }
}

/// Render-ready web-chat service selector option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatServiceOptionView {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub selected: bool,
    pub availability: ChatServiceAvailability,
    pub capability_detail: String,
    pub supports_deep_research: bool,
    pub supports_deep_think: bool,
    pub supports_streaming: bool,
    pub launch_wired: bool,
    pub status_label: String,
    pub status_tone: String,
    pub highlighted: bool,
}

/// No-load local voice backend health metadata supplied by backend diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceLocalBackendDefinition {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub availability: VoiceLocalBackendAvailability,
    pub requires_model: bool,
}

/// Availability state for local voice backend selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceLocalBackendAvailability {
    Available,
    Unavailable,
}

impl VoiceLocalBackendAvailability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Unavailable => "unavailable",
        }
    }

    fn from_health_availability(availability: &ah_voice::BackendAvailability) -> Self {
        match availability {
            ah_voice::BackendAvailability::Available => Self::Available,
            ah_voice::BackendAvailability::Unavailable { .. } => Self::Unavailable,
        }
    }
}

/// Render-ready local voice backend option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceLocalBackendOptionView {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub selected: bool,
    pub availability: VoiceLocalBackendAvailability,
    pub requires_model: bool,
    pub status_label: String,
}

/// User-visible desktop microphone capture mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopAudioCaptureMode {
    Off,
    PushToTalk,
    HoldToTalk,
    CallActive,
    AlwaysOnLeader,
}

impl DesktopAudioCaptureMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Audio off",
            Self::PushToTalk => "Push-to-talk",
            Self::HoldToTalk => "Hold-to-talk",
            Self::CallActive => "Call active",
            Self::AlwaysOnLeader => "Always-on leader",
        }
    }
}

/// User-visible desktop microphone activity state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopAudioCaptureState {
    Idle,
    Active,
    Processing,
    Transmitting,
    Sent,
    Cancelled,
    Failure,
}

impl DesktopAudioCaptureState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Active => "active",
            Self::Processing => "processing",
            Self::Transmitting => "transmitting",
            Self::Sent => "sent",
            Self::Cancelled => "cancelled",
            Self::Failure => "failed",
        }
    }

    pub fn tone(self) -> &'static str {
        match self {
            Self::Active | Self::Processing | Self::Transmitting => "warning",
            Self::Sent => "success",
            Self::Failure => "error",
            Self::Idle | Self::Cancelled => "neutral",
        }
    }
}

/// User-visible desktop screen/window context mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopScreenContextMode {
    Off,
    MetadataOnly,
    ScreenshotOcr,
    VisionSummary,
}

impl DesktopScreenContextMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Screen off",
            Self::MetadataOnly => "Metadata only",
            Self::ScreenshotOcr => "Screenshot/OCR",
            Self::VisionSummary => "Vision summary",
        }
    }
}

/// Render-ready recent capture event row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopCaptureEventView {
    pub label: String,
    pub detail: String,
    pub tone: String,
}

/// Render-ready retained capture artifact row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopCaptureArtifactView {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub retention_label: String,
    pub delete_eligible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DesktopCaptureArtifact {
    id: String,
    label: String,
    detail: String,
    path: Option<PathBuf>,
    retention: DesktopCaptureArtifactRetention,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesktopCaptureArtifactRetention {
    DeleteAllowed,
    PolicyRetained,
}

impl DesktopCaptureArtifactRetention {
    fn label(self) -> &'static str {
        match self {
            Self::DeleteAllowed => "delete allowed",
            Self::PolicyRetained => "retained by policy",
        }
    }

    fn delete_eligible(self) -> bool {
        matches!(self, Self::DeleteAllowed)
    }
}

/// Static browser profile metadata for web-chat launches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserProfileDefinition {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub validation_state: ValidationState,
}

/// Web-chat result handling options exposed by the visual launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatResultHandling {
    OpenTabs,
    SideBySide,
    Summarize,
}

impl ChatResultHandling {
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenTabs => "Open tabs",
            Self::SideBySide => "Side-by-side",
            Self::Summarize => "Summarize",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::OpenTabs => Self::SideBySide,
            Self::SideBySide => Self::Summarize,
            Self::Summarize => Self::OpenTabs,
        }
    }
}

/// Web-chat options kept separate from coding-task launch options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatOptions {
    pub deep_research: bool,
    pub deep_think: bool,
    pub streaming: bool,
    pub timeout_minutes: i32,
    pub result_handling: ChatResultHandling,
}

impl Default for ChatOptions {
    fn default() -> Self {
        Self {
            deep_research: false,
            deep_think: true,
            streaming: true,
            timeout_minutes: 120,
            result_handling: ChatResultHandling::OpenTabs,
        }
    }
}

/// Advanced launch options exposed by the Tier-1 launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvancedOptions {
    pub split_mode: AdvancedSplitMode,
    pub workspace_mode: AdvancedWorkspaceMode,
    pub timeout_minutes: i32,
    pub record_mode: bool,
    pub delivery: AdvancedDelivery,
    pub allow_web_search: bool,
    pub allow_network: bool,
    pub allow_containers: bool,
    pub context_summary: String,
    pub attachments: String,
}

impl Default for AdvancedOptions {
    fn default() -> Self {
        Self {
            split_mode: AdvancedSplitMode::None,
            workspace_mode: AdvancedWorkspaceMode::Isolated,
            timeout_minutes: 60,
            record_mode: true,
            delivery: AdvancedDelivery::TaskFiles,
            allow_web_search: false,
            allow_network: true,
            allow_containers: false,
            context_summary: String::new(),
            attachments: String::new(),
        }
    }
}

/// Split behavior for new task panes/windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvancedSplitMode {
    None,
    Horizontal,
    Vertical,
    Auto,
}

impl AdvancedSplitMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
            Self::Auto => "auto",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "New window",
            Self::Horizontal => "Horizontal split",
            Self::Vertical => "Vertical split",
            Self::Auto => "Auto split",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::None => Self::Horizontal,
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Auto,
            Self::Auto => Self::None,
        }
    }
}

impl From<AdvancedSplitMode> for SplitMode {
    fn from(value: AdvancedSplitMode) -> Self {
        match value {
            AdvancedSplitMode::None => Self::None,
            AdvancedSplitMode::Horizontal => Self::Horizontal,
            AdvancedSplitMode::Vertical => Self::Vertical,
            AdvancedSplitMode::Auto => Self::Auto,
        }
    }
}

/// Workspace isolation mode for the launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvancedWorkspaceMode {
    Isolated,
    CowOverlay,
    Worktree,
    InPlace,
}

impl AdvancedWorkspaceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Isolated => "isolated",
            Self::CowOverlay => "cow-overlay",
            Self::Worktree => "worktree",
            Self::InPlace => "in-place",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Isolated => "Isolated",
            Self::CowOverlay => "CoW overlay",
            Self::Worktree => "Worktree",
            Self::InPlace => "In place",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Isolated => Self::CowOverlay,
            Self::CowOverlay => Self::Worktree,
            Self::Worktree => Self::InPlace,
            Self::InPlace => Self::Isolated,
        }
    }
}

impl From<AdvancedWorkspaceMode> for ah_core::WorkingCopyMode {
    fn from(value: AdvancedWorkspaceMode) -> Self {
        match value {
            AdvancedWorkspaceMode::Isolated => Self::Isolated,
            AdvancedWorkspaceMode::CowOverlay => Self::CowOverlay,
            AdvancedWorkspaceMode::Worktree => Self::Worktree,
            AdvancedWorkspaceMode::InPlace => Self::InPlace,
        }
    }
}

/// Delivery behavior requested for the task result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvancedDelivery {
    TaskFiles,
    MetadataCommits,
    NotifyOnly,
}

impl AdvancedDelivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TaskFiles => "task-files",
            Self::MetadataCommits => "metadata-commits",
            Self::NotifyOnly => "notify-only",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::TaskFiles => "Task files",
            Self::MetadataCommits => "Metadata commits",
            Self::NotifyOnly => "Notify only",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::TaskFiles => Self::MetadataCommits,
            Self::MetadataCommits => Self::NotifyOnly,
            Self::NotifyOnly => Self::TaskFiles,
        }
    }
}

/// Validation failures from building launch parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchParamsValidationError {
    EmptyPrompt,
    MissingRepository,
    InvalidRepository(String),
    MissingBranch,
    InvalidBranch(String),
    NoAgentsSelected,
    InvalidAgent(String),
    InvalidTimeout,
    Builder(String),
}

impl std::fmt::Display for LaunchParamsValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyPrompt => write!(f, "Prompt cannot be empty"),
            Self::MissingRepository => write!(f, "Select a repository"),
            Self::InvalidRepository(repo) => write!(f, "Selected repository is invalid: {repo}"),
            Self::MissingBranch => write!(f, "Select a branch"),
            Self::InvalidBranch(branch) => write!(f, "Selected branch is invalid: {branch}"),
            Self::NoAgentsSelected => write!(f, "Select at least one agent"),
            Self::InvalidAgent(agent) => write!(f, "Selected agent is invalid: {agent}"),
            Self::InvalidTimeout => write!(f, "Timeout must be between 1 and 1440 minutes"),
            Self::Builder(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for LaunchParamsValidationError {}

/// Testable state and behavior for the M12d coding-task selector skeleton.
#[derive(Debug, Clone)]
pub struct LauncherViewModel {
    launcher_mode: LauncherMode,
    agents: Vec<AgentDefinition>,
    repos: Vec<RepoDefinition>,
    autocomplete: AutocompleteSnapshot,
    chat_services: Vec<ChatServiceDefinition>,
    voice_backends: Vec<VoiceLocalBackendDefinition>,
    browser_profiles: Vec<BrowserProfileDefinition>,
    selected_agents: BTreeMap<String, i32>,
    selected_chat_services: BTreeMap<String, bool>,
    chat_service_run_statuses: BTreeMap<String, ChatServiceRunStatus>,
    chat_launch_wired: bool,
    agent_filter: String,
    highlighted_agent: usize,
    highlighted_chat_service: usize,
    selected_voice_backend_id: String,
    desktop_audio_mode: DesktopAudioCaptureMode,
    desktop_audio_state: DesktopAudioCaptureState,
    desktop_screen_context_mode: DesktopScreenContextMode,
    desktop_context_target_label: String,
    desktop_capture_events: VecDeque<DesktopCaptureEventView>,
    desktop_capture_artifacts: Vec<DesktopCaptureArtifact>,
    selected_repo_id: String,
    selected_branch_id: String,
    selected_browser_profile_id: String,
    active_autocomplete: Option<ActiveAutocomplete>,
    submit_count: u64,
    last_submitted_prompt: Option<String>,
    advanced_options: AdvancedOptions,
    chat_options: ChatOptions,
    advanced_options_visible: bool,
    launch_error: Option<String>,
    launch_notice: Option<String>,
    launch_notice_tone: &'static str,
    submitting: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveAutocomplete {
    kind: AutocompleteKind,
    token: PromptToken,
    token_text: String,
    rows: Vec<AutocompleteCandidate>,
    selected: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PromptToken {
    start: usize,
    end: usize,
    trigger: char,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AutocompleteCandidate {
    label: String,
    detail: String,
    replacement: String,
    kind: AutocompleteKind,
    score: usize,
}

/// Result of handling Enter in the prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptEnterResult {
    Submitted,
    AutocompleteAccepted { prompt: String },
}

impl LauncherViewModel {
    pub fn fixture() -> Self {
        Self::fixture_with_autocomplete(Self::fixture_autocomplete_snapshot())
    }

    pub fn current_workspace_fixture() -> Self {
        let autocomplete = std::env::current_dir()
            .ok()
            .and_then(|cwd| AutocompleteSnapshot::from_workspace_path(cwd).ok())
            .unwrap_or_else(Self::fixture_autocomplete_snapshot);
        Self::fixture_with_autocomplete(autocomplete)
    }

    fn fixture_with_autocomplete(autocomplete: AutocompleteSnapshot) -> Self {
        let fixture_repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let mut model = Self::new_with_autocomplete(
            vec![
                AgentDefinition {
                    id: "codex".to_owned(),
                    name: "Codex CLI".to_owned(),
                    provider: "OpenAI".to_owned(),
                    version: "local".to_owned(),
                },
                AgentDefinition {
                    id: "claude-code".to_owned(),
                    name: "Claude Code".to_owned(),
                    provider: "Anthropic".to_owned(),
                    version: "local".to_owned(),
                },
                AgentDefinition {
                    id: "opencode".to_owned(),
                    name: "OpenCode".to_owned(),
                    provider: "SST".to_owned(),
                    version: "local".to_owned(),
                },
                AgentDefinition {
                    id: "gemini-cli".to_owned(),
                    name: "Gemini CLI".to_owned(),
                    provider: "Google".to_owned(),
                    version: "local".to_owned(),
                },
            ],
            vec![
                RepoDefinition {
                    id: "agent-harbor".to_owned(),
                    name: "agent-harbor".to_owned(),
                    detail: fixture_repo.display().to_string(),
                    branches: vec![
                        BranchDefinition {
                            id: "current".to_owned(),
                            name: "current branch".to_owned(),
                            detail: "checked-out branch".to_owned(),
                            validation_state: ValidationState::Checking,
                        },
                        BranchDefinition {
                            id: "main".to_owned(),
                            name: "main".to_owned(),
                            detail: "base branch".to_owned(),
                            validation_state: ValidationState::Valid,
                        },
                    ],
                },
                RepoDefinition {
                    id: "dotfiles".to_owned(),
                    name: "dotfiles".to_owned(),
                    detail: fixture_repo.display().to_string(),
                    branches: vec![
                        BranchDefinition {
                            id: "current".to_owned(),
                            name: "current branch".to_owned(),
                            detail: "checked-out branch".to_owned(),
                            validation_state: ValidationState::Checking,
                        },
                        BranchDefinition {
                            id: "nix".to_owned(),
                            name: "nix".to_owned(),
                            detail: "home-manager sources".to_owned(),
                            validation_state: ValidationState::Valid,
                        },
                    ],
                },
            ],
            autocomplete,
        );
        model.selected_chat_services.insert("chatgpt".to_owned(), true);
        model.selected_chat_services.insert("claude".to_owned(), true);
        model
    }

    fn fixture_autocomplete_snapshot() -> AutocompleteSnapshot {
        AutocompleteSnapshot::new(
            vec![
                FileAutocompleteDefinition {
                    path: "crates/ah-tier1/src/lib.rs".to_owned(),
                    detail: "Tracked file".to_owned(),
                },
                FileAutocompleteDefinition {
                    path: "crates/ah-tier1/src/view_model.rs".to_owned(),
                    detail: "Tracked file".to_owned(),
                },
                FileAutocompleteDefinition {
                    path: "specs/Public/Auto-Daemonization.status.md".to_owned(),
                    detail: "Tracked file".to_owned(),
                },
            ],
            vec![
                WorkflowAutocompleteDefinition {
                    name: "test-rust".to_owned(),
                    detail: "Run Rust tests".to_owned(),
                },
                WorkflowAutocompleteDefinition {
                    name: "lint-rust".to_owned(),
                    detail: "Run Rust lints".to_owned(),
                },
            ],
        )
    }

    pub fn new(agents: Vec<AgentDefinition>, repos: Vec<RepoDefinition>) -> Self {
        Self::new_with_autocomplete(agents, repos, AutocompleteSnapshot::default())
    }

    pub fn new_with_autocomplete(
        agents: Vec<AgentDefinition>,
        repos: Vec<RepoDefinition>,
        autocomplete: AutocompleteSnapshot,
    ) -> Self {
        let selected_repo_id = repos.first().map(|repo| repo.id.clone()).unwrap_or_default();
        let selected_branch_id = repos
            .first()
            .and_then(|repo| repo.branches.first())
            .map(|branch| branch.id.clone())
            .unwrap_or_default();
        let chat_services = default_chat_services();
        let voice_backends = default_voice_backends();
        let selected_voice_backend_id = voice_backends
            .iter()
            .find(|backend| backend.availability == VoiceLocalBackendAvailability::Available)
            .map(|backend| backend.id.clone())
            .unwrap_or_default();
        let browser_profiles = default_browser_profiles();
        let selected_browser_profile_id =
            browser_profiles.first().map(|profile| profile.id.clone()).unwrap_or_default();

        Self {
            launcher_mode: LauncherMode::CodingTask,
            agents,
            repos,
            autocomplete,
            chat_services,
            voice_backends,
            browser_profiles,
            selected_agents: BTreeMap::new(),
            selected_chat_services: BTreeMap::new(),
            chat_service_run_statuses: BTreeMap::new(),
            chat_launch_wired: false,
            agent_filter: String::new(),
            highlighted_agent: 0,
            highlighted_chat_service: 0,
            selected_voice_backend_id,
            desktop_audio_mode: DesktopAudioCaptureMode::Off,
            desktop_audio_state: DesktopAudioCaptureState::Idle,
            desktop_screen_context_mode: DesktopScreenContextMode::Off,
            desktop_context_target_label: String::new(),
            desktop_capture_events: VecDeque::new(),
            desktop_capture_artifacts: Vec::new(),
            selected_repo_id,
            selected_branch_id,
            selected_browser_profile_id,
            active_autocomplete: None,
            submit_count: 0,
            last_submitted_prompt: None,
            advanced_options: AdvancedOptions::default(),
            chat_options: ChatOptions::default(),
            advanced_options_visible: false,
            launch_error: None,
            launch_notice: None,
            launch_notice_tone: "success",
            submitting: false,
        }
    }

    pub fn launcher_mode(&self) -> LauncherMode {
        self.launcher_mode
    }

    pub fn set_launcher_mode(&mut self, mode: LauncherMode) {
        self.launcher_mode = mode;
        self.active_autocomplete = None;
        self.launch_error = None;
        self.launch_notice = None;
    }

    #[doc(hidden)]
    pub fn reset_visual_capture_state(&mut self) {
        self.launcher_mode = LauncherMode::CodingTask;
        self.chat_services = default_chat_services();
        self.voice_backends = default_voice_backends();
        self.browser_profiles = default_browser_profiles();
        self.selected_agents.clear();
        self.selected_chat_services.clear();
        self.selected_chat_services.insert("chatgpt".to_owned(), true);
        self.selected_chat_services.insert("claude".to_owned(), true);
        self.chat_service_run_statuses.clear();
        self.chat_launch_wired = false;
        self.agent_filter.clear();
        self.highlighted_agent = 0;
        self.highlighted_chat_service = 0;
        self.selected_voice_backend_id = self
            .voice_backends
            .iter()
            .find(|backend| backend.availability == VoiceLocalBackendAvailability::Available)
            .map(|backend| backend.id.clone())
            .unwrap_or_default();
        self.desktop_audio_mode = DesktopAudioCaptureMode::Off;
        self.desktop_audio_state = DesktopAudioCaptureState::Idle;
        self.desktop_screen_context_mode = DesktopScreenContextMode::Off;
        self.desktop_context_target_label.clear();
        self.desktop_capture_events.clear();
        self.desktop_capture_artifacts.clear();
        self.selected_repo_id = self.repos.first().map(|repo| repo.id.clone()).unwrap_or_default();
        self.selected_branch_id = self
            .repos
            .first()
            .and_then(|repo| repo.branches.first())
            .map(|branch| branch.id.clone())
            .unwrap_or_default();
        self.selected_browser_profile_id = self
            .browser_profiles
            .first()
            .map(|profile| profile.id.clone())
            .unwrap_or_default();
        self.advanced_options = AdvancedOptions::default();
        self.chat_options = ChatOptions::default();
        self.advanced_options_visible = false;
        self.active_autocomplete = None;
        self.launch_error = None;
        self.launch_notice = None;
        self.launch_notice_tone = "success";
        self.submitting = false;
    }

    #[doc(hidden)]
    pub fn set_agent_count_for_visual_capture(&mut self, agent_id: &str, count: i32) {
        if count <= 0 {
            self.selected_agents.remove(agent_id);
        } else if self.agents.iter().any(|agent| agent.id == agent_id) {
            self.selected_agents.insert(agent_id.to_owned(), count);
        }
    }

    #[doc(hidden)]
    pub fn set_chat_service_availability_for_visual_capture(
        &mut self,
        service_id: &str,
        availability: ChatServiceAvailability,
    ) {
        if let Some(service) =
            self.chat_services.iter_mut().find(|service| service.id == service_id)
        {
            service.availability = availability;
            service.detail = chat_service_detail_for_availability(service_id, availability);
            if availability != ChatServiceAvailability::Available {
                self.selected_chat_services.remove(service_id);
            }
        }
    }

    #[doc(hidden)]
    pub fn set_chat_service_run_status_for_visual_capture(
        &mut self,
        service_id: &str,
        status: ChatServiceRunStatus,
    ) {
        if self.chat_services.iter().any(|service| service.id == service_id) {
            self.chat_service_run_statuses.insert(service_id.to_owned(), status);
            self.selected_chat_services.insert(service_id.to_owned(), true);
        }
    }

    #[doc(hidden)]
    pub fn set_chat_launch_wired_for_visual_capture(&mut self, wired: bool) {
        self.chat_launch_wired = wired;
    }

    #[doc(hidden)]
    pub fn set_voice_backend_availability_for_visual_capture(
        &mut self,
        backend_id: &str,
        availability: VoiceLocalBackendAvailability,
        detail: impl Into<String>,
    ) {
        if let Some(backend) =
            self.voice_backends.iter_mut().find(|backend| backend.id == backend_id)
        {
            backend.availability = availability;
            backend.detail = detail.into();
        }
    }

    #[doc(hidden)]
    pub fn set_voice_backend_health_for_visual_capture(
        &mut self,
        health: &ah_voice::VoiceBackendHealthReport,
    ) {
        self.voice_backends =
            health.backends.iter().map(VoiceLocalBackendDefinition::from_health).collect();
        self.selected_voice_backend_id = health
            .backends
            .iter()
            .find(|backend| {
                backend.role == ah_voice::VoiceBackendHealthRole::Asr && backend.selected
            })
            .or_else(|| health.backends.iter().find(|backend| backend.selected))
            .or_else(|| health.backends.iter().find(|backend| backend.availability.is_available()))
            .map(|backend| backend.backend_id.clone())
            .unwrap_or_default();
    }

    pub fn set_agent_filter(&mut self, filter: impl Into<String>) {
        self.agent_filter = filter.into();
        self.highlighted_agent = 0;
        self.clamp_highlight();
    }

    pub fn agent_filter(&self) -> &str {
        &self.agent_filter
    }

    pub fn navigate_agent(&mut self, delta: i32) {
        let len = self.filtered_agents().len();
        if len == 0 {
            self.highlighted_agent = 0;
            return;
        }

        let current = self.highlighted_agent.min(len - 1) as i32;
        self.highlighted_agent = (current + delta).clamp(0, len as i32 - 1) as usize;
    }

    pub fn add_highlighted_agent(&mut self) {
        self.adjust_highlighted_agent_count(1);
    }

    pub fn adjust_highlighted_agent_count(&mut self, delta: i32) {
        let Some(agent_id) =
            self.filtered_agents().get(self.highlighted_agent).map(|agent| agent.id.clone())
        else {
            return;
        };

        let next = self.selected_agents.get(&agent_id).copied().unwrap_or(0) + delta;
        if next <= 0 {
            self.selected_agents.remove(&agent_id);
        } else {
            self.selected_agents.insert(agent_id, next);
        }
    }

    pub fn select_repo(&mut self, repo_id: &str) -> bool {
        let Some(repo) = self.repos.iter().find(|repo| repo.id == repo_id) else {
            return false;
        };

        self.selected_repo_id = repo.id.clone();
        self.selected_branch_id =
            repo.branches.first().map(|branch| branch.id.clone()).unwrap_or_default();
        true
    }

    pub fn navigate_repo(&mut self, delta: i32) {
        if self.repos.is_empty() {
            return;
        }
        let current =
            self.repos.iter().position(|repo| repo.id == self.selected_repo_id).unwrap_or(0);
        let next = offset_index(current, delta, self.repos.len());
        let repo_id = self.repos[next].id.clone();
        self.select_repo(&repo_id);
    }

    pub fn set_repo_validation_state(&mut self, repo_id: &str, state: ValidationState) -> bool {
        let Some(repo) = self.repos.iter_mut().find(|repo| repo.id == repo_id) else {
            return false;
        };
        for branch in &mut repo.branches {
            branch.validation_state = state;
        }
        true
    }

    pub fn set_branch_validation_state(
        &mut self,
        repo_id: &str,
        branch_id: &str,
        state: ValidationState,
    ) -> bool {
        let Some(branch) = self
            .repos
            .iter_mut()
            .find(|repo| repo.id == repo_id)
            .and_then(|repo| repo.branches.iter_mut().find(|branch| branch.id == branch_id))
        else {
            return false;
        };
        branch.validation_state = state;
        true
    }

    pub fn select_branch(&mut self, branch_id: &str) -> bool {
        if self
            .selected_repo()
            .is_some_and(|repo| repo.branches.iter().any(|branch| branch.id == branch_id))
        {
            self.selected_branch_id = branch_id.to_owned();
            true
        } else {
            false
        }
    }

    pub fn navigate_branch(&mut self, delta: i32) {
        let Some(repo) = self.selected_repo() else {
            return;
        };
        if repo.branches.is_empty() {
            return;
        }
        let current = repo
            .branches
            .iter()
            .position(|branch| branch.id == self.selected_branch_id)
            .unwrap_or(0);
        let next = offset_index(current, delta, repo.branches.len());
        let branch_id = repo.branches[next].id.clone();
        self.select_branch(&branch_id);
    }

    pub fn selected_repo_id(&self) -> &str {
        &self.selected_repo_id
    }

    pub fn selected_branch_id(&self) -> &str {
        &self.selected_branch_id
    }

    pub fn toggle_chat_service(&mut self, service_id: &str) -> bool {
        let Some(service) = self.chat_services.iter().find(|service| service.id == service_id)
        else {
            return false;
        };
        if service.availability != ChatServiceAvailability::Available {
            return false;
        }

        let selected = self.selected_chat_services.get(service_id).copied().unwrap_or(false);
        if selected {
            self.selected_chat_services.remove(service_id);
        } else {
            self.selected_chat_services.insert(service_id.to_owned(), true);
        }
        true
    }

    pub fn navigate_chat_service(&mut self, delta: i32) {
        if self.chat_services.is_empty() {
            self.highlighted_chat_service = 0;
            return;
        }
        self.highlighted_chat_service = offset_index(
            self.highlighted_chat_service,
            delta,
            self.chat_services.len(),
        );
    }

    pub fn toggle_highlighted_chat_service(&mut self) -> bool {
        let Some(service) = self.chat_services.get(self.highlighted_chat_service) else {
            return false;
        };
        let service_id = service.id.clone();
        self.toggle_chat_service(&service_id)
    }

    pub fn select_browser_profile(&mut self, profile_id: &str) -> bool {
        if self.browser_profiles.iter().any(|profile| profile.id == profile_id) {
            self.selected_browser_profile_id = profile_id.to_owned();
            true
        } else {
            false
        }
    }

    pub fn navigate_browser_profile(&mut self, delta: i32) {
        if self.browser_profiles.is_empty() {
            return;
        }
        let current = self
            .browser_profiles
            .iter()
            .position(|profile| profile.id == self.selected_browser_profile_id)
            .unwrap_or(0);
        let next = offset_index(current, delta, self.browser_profiles.len());
        let profile_id = self.browser_profiles[next].id.clone();
        self.select_browser_profile(&profile_id);
    }

    pub fn set_chat_deep_research(&mut self, enabled: bool) {
        self.chat_options.deep_research = enabled;
    }

    pub fn set_chat_deep_think(&mut self, enabled: bool) {
        self.chat_options.deep_think = enabled;
    }

    pub fn set_chat_streaming(&mut self, enabled: bool) {
        self.chat_options.streaming = enabled;
    }

    pub fn adjust_chat_timeout_minutes(&mut self, delta: i32) {
        self.chat_options.timeout_minutes =
            (self.chat_options.timeout_minutes + delta).clamp(15, 1440);
    }

    pub fn cycle_chat_result_handling(&mut self) {
        self.chat_options.result_handling = self.chat_options.result_handling.next();
    }

    pub fn chat_options(&self) -> &ChatOptions {
        &self.chat_options
    }

    pub fn chat_launch_wired(&self) -> bool {
        self.chat_launch_wired
    }

    pub fn chat_deep_research_supported(&self) -> bool {
        self.selected_available_chat_services()
            .iter()
            .any(|service| service.supports_deep_research)
    }

    pub fn chat_deep_think_supported(&self) -> bool {
        self.selected_available_chat_services()
            .iter()
            .any(|service| service.supports_deep_think)
    }

    pub fn chat_streaming_supported(&self) -> bool {
        self.selected_available_chat_services()
            .iter()
            .any(|service| service.supports_streaming)
    }

    pub fn chat_service_options(&self) -> Vec<ChatServiceOptionView> {
        self.chat_services
            .iter()
            .enumerate()
            .map(|(index, service)| ChatServiceOptionView {
                status_label: self
                    .chat_service_run_statuses
                    .get(&service.id)
                    .map(|status| status.label().to_owned())
                    .unwrap_or_else(|| {
                        chat_service_status_label(
                            self.chat_launch_wired,
                            self.selected_chat_services.get(&service.id).copied().unwrap_or(false),
                            service.availability,
                        )
                        .to_owned()
                    }),
                status_tone: self
                    .chat_service_run_statuses
                    .get(&service.id)
                    .map(|status| status.tone().to_owned())
                    .unwrap_or_else(|| {
                        chat_service_status_tone(self.chat_launch_wired, service.availability)
                            .to_owned()
                    }),
                id: service.id.clone(),
                name: service.name.clone(),
                detail: service.detail.clone(),
                selected: self.selected_chat_services.get(&service.id).copied().unwrap_or(false),
                availability: service.availability,
                capability_detail: chat_service_capability_detail(service),
                supports_deep_research: service.supports_deep_research,
                supports_deep_think: service.supports_deep_think,
                supports_streaming: service.supports_streaming,
                launch_wired: self.chat_launch_wired,
                highlighted: index == self.highlighted_chat_service,
            })
            .collect()
    }

    pub fn voice_backend_options(&self) -> Vec<VoiceLocalBackendOptionView> {
        self.voice_backends
            .iter()
            .map(|backend| VoiceLocalBackendOptionView {
                id: backend.id.clone(),
                name: backend.name.clone(),
                detail: backend.detail.clone(),
                selected: backend.id == self.selected_voice_backend_id,
                availability: backend.availability,
                requires_model: backend.requires_model,
                status_label: backend.availability.as_str().to_owned(),
            })
            .collect()
    }

    pub fn select_voice_backend(&mut self, backend_id: &str) -> bool {
        if self.voice_backends.iter().any(|backend| backend.id == backend_id) {
            self.selected_voice_backend_id = backend_id.to_owned();
            true
        } else {
            false
        }
    }

    pub fn selected_voice_backend_id(&self) -> &str {
        &self.selected_voice_backend_id
    }

    pub fn voice_backend_degraded(&self) -> bool {
        self.voice_backends
            .iter()
            .find(|backend| backend.id == self.selected_voice_backend_id)
            .is_some_and(|backend| backend.availability != VoiceLocalBackendAvailability::Available)
    }

    pub fn desktop_audio_mode(&self) -> DesktopAudioCaptureMode {
        self.desktop_audio_mode
    }

    pub fn desktop_audio_state(&self) -> DesktopAudioCaptureState {
        self.desktop_audio_state
    }

    pub fn desktop_audio_stop_enabled(&self) -> bool {
        self.desktop_audio_mode != DesktopAudioCaptureMode::Off
            || matches!(
                self.desktop_audio_state,
                DesktopAudioCaptureState::Active
                    | DesktopAudioCaptureState::Processing
                    | DesktopAudioCaptureState::Transmitting
                    | DesktopAudioCaptureState::Failure
            )
    }

    pub fn desktop_screen_context_mode(&self) -> DesktopScreenContextMode {
        self.desktop_screen_context_mode
    }

    pub fn desktop_screen_context_stop_enabled(&self) -> bool {
        self.desktop_screen_context_mode != DesktopScreenContextMode::Off
    }

    pub fn desktop_context_target_label(&self) -> &str {
        &self.desktop_context_target_label
    }

    pub fn desktop_capture_events(&self) -> Vec<DesktopCaptureEventView> {
        self.desktop_capture_events.iter().cloned().collect()
    }

    pub fn desktop_capture_artifacts(&self) -> Vec<DesktopCaptureArtifactView> {
        self.desktop_capture_artifacts
            .iter()
            .map(|artifact| DesktopCaptureArtifactView {
                id: artifact.id.clone(),
                label: artifact.label.clone(),
                detail: artifact.detail.clone(),
                retention_label: artifact.retention.label().to_owned(),
                delete_eligible: artifact.retention.delete_eligible(),
            })
            .collect()
    }

    pub fn apply_audio_entry_event(&mut self, event: &AudioEntryEvent) {
        match event {
            AudioEntryEvent::State(state) => self.apply_tray_audio_state(*state),
            AudioEntryEvent::Error(error) => {
                self.desktop_audio_state = DesktopAudioCaptureState::Failure;
                self.push_desktop_capture_event(
                    "Audio error",
                    trim_for_disclosure(error, 72),
                    "error",
                );
            }
            AudioEntryEvent::Sent { wav_path } => {
                let label = wav_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("voice capture")
                    .to_owned();
                self.upsert_desktop_capture_artifact(DesktopCaptureArtifact {
                    id: format!("audio:{}", wav_path.display()),
                    label,
                    detail: "Saved microphone WAV".to_owned(),
                    path: Some(wav_path.clone()),
                    retention: DesktopCaptureArtifactRetention::DeleteAllowed,
                });
                self.push_desktop_capture_event(
                    "Artifact retained",
                    "Microphone WAV saved in local cache",
                    "success",
                );
            }
        }
    }

    pub fn stop_desktop_audio_capture(&mut self) {
        self.desktop_audio_mode = DesktopAudioCaptureMode::Off;
        self.desktop_audio_state = DesktopAudioCaptureState::Idle;
        self.push_desktop_capture_event("Audio stopped", "Microphone capture is off", "neutral");
    }

    #[doc(hidden)]
    pub fn set_desktop_audio_capture_for_visual_capture(
        &mut self,
        mode: DesktopAudioCaptureMode,
        state: DesktopAudioCaptureState,
    ) {
        self.desktop_audio_mode = mode;
        self.desktop_audio_state = state;
        self.push_desktop_capture_event(mode.label(), state.label(), state.tone());
    }

    #[doc(hidden)]
    pub fn set_desktop_screen_context_for_visual_capture(
        &mut self,
        mode: DesktopScreenContextMode,
        target_label: impl Into<String>,
    ) {
        self.desktop_screen_context_mode = mode;
        self.desktop_context_target_label = target_label.into();
        let detail = if self.desktop_context_target_label.trim().is_empty() {
            "No app/window/screen target included".to_owned()
        } else {
            format!("Target: {}", self.desktop_context_target_label)
        };
        self.push_desktop_capture_event(mode.label(), detail, "warning");
    }

    pub fn stop_desktop_screen_context(&mut self) {
        self.desktop_screen_context_mode = DesktopScreenContextMode::Off;
        self.desktop_context_target_label.clear();
        self.push_desktop_capture_event(
            "Screen stopped",
            "Screen/window context is off",
            "neutral",
        );
    }

    #[doc(hidden)]
    pub fn add_desktop_capture_artifact_for_visual_capture(
        &mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        detail: impl Into<String>,
        delete_eligible: bool,
    ) {
        self.upsert_desktop_capture_artifact(DesktopCaptureArtifact {
            id: id.into(),
            label: label.into(),
            detail: detail.into(),
            path: None,
            retention: if delete_eligible {
                DesktopCaptureArtifactRetention::DeleteAllowed
            } else {
                DesktopCaptureArtifactRetention::PolicyRetained
            },
        });
    }

    pub fn delete_desktop_capture_artifact(&mut self, artifact_id: &str) -> bool {
        let Some(index) = self
            .desktop_capture_artifacts
            .iter()
            .position(|artifact| artifact.id == artifact_id)
        else {
            return false;
        };
        if !self.desktop_capture_artifacts[index].retention.delete_eligible() {
            self.push_desktop_capture_event(
                "Delete blocked",
                "Artifact retained by policy",
                "warning",
            );
            return false;
        }

        let artifact = self.desktop_capture_artifacts.remove(index);
        if let Some(path) = artifact.path.clone() {
            if path.exists() {
                if let Err(err) = fs::remove_file(&path) {
                    self.push_desktop_capture_event(
                        "Delete failed",
                        format!("{}: {err}", path.display()),
                        "error",
                    );
                    self.desktop_capture_artifacts.insert(index, artifact);
                    return false;
                }
            }
        }

        self.push_desktop_capture_event("Artifact deleted", artifact.label, "neutral");
        true
    }

    fn apply_tray_audio_state(&mut self, state: TrayAudioState) {
        match state {
            TrayAudioState::Idle => {
                self.desktop_audio_mode = DesktopAudioCaptureMode::Off;
                self.desktop_audio_state = DesktopAudioCaptureState::Idle;
                self.push_desktop_capture_event(
                    "Audio idle",
                    "Microphone capture is off",
                    "neutral",
                );
            }
            TrayAudioState::ListeningEnabled => {
                self.desktop_audio_mode = DesktopAudioCaptureMode::AlwaysOnLeader;
                self.desktop_audio_state = DesktopAudioCaptureState::Active;
                self.push_desktop_capture_event(
                    "Leader listening",
                    "Always-on leader mode is active",
                    "warning",
                );
            }
            TrayAudioState::Capturing => {
                if self.desktop_audio_mode == DesktopAudioCaptureMode::Off {
                    self.desktop_audio_mode = DesktopAudioCaptureMode::HoldToTalk;
                }
                self.desktop_audio_state = DesktopAudioCaptureState::Active;
                self.push_desktop_capture_event(
                    "Audio capture",
                    "Microphone is recording",
                    "warning",
                );
            }
            TrayAudioState::Processing => {
                self.desktop_audio_state = DesktopAudioCaptureState::Processing;
                self.push_desktop_capture_event(
                    "Audio processing",
                    "Captured audio is being prepared",
                    "warning",
                );
            }
            TrayAudioState::Transmitting => {
                self.desktop_audio_state = DesktopAudioCaptureState::Transmitting;
                self.push_desktop_capture_event(
                    "Audio transmitting",
                    "Voice prompt is being sent",
                    "warning",
                );
            }
            TrayAudioState::Sent => {
                self.desktop_audio_state = DesktopAudioCaptureState::Sent;
                self.push_desktop_capture_event(
                    "Audio sent",
                    "Voice prompt was handed off",
                    "success",
                );
            }
            TrayAudioState::Cancelled => {
                self.desktop_audio_mode = DesktopAudioCaptureMode::Off;
                self.desktop_audio_state = DesktopAudioCaptureState::Cancelled;
                self.push_desktop_capture_event(
                    "Audio cancelled",
                    "Microphone capture was cancelled",
                    "neutral",
                );
            }
            TrayAudioState::Failed => {
                self.desktop_audio_state = DesktopAudioCaptureState::Failure;
                self.push_desktop_capture_event(
                    "Audio failed",
                    "Microphone capture failed",
                    "error",
                );
            }
        }
    }

    fn push_desktop_capture_event(
        &mut self,
        label: impl Into<String>,
        detail: impl Into<String>,
        tone: impl Into<String>,
    ) {
        self.desktop_capture_events.push_front(DesktopCaptureEventView {
            label: label.into(),
            detail: detail.into(),
            tone: tone.into(),
        });
        while self.desktop_capture_events.len() > MAX_DESKTOP_CAPTURE_EVENTS {
            self.desktop_capture_events.pop_back();
        }
    }

    fn upsert_desktop_capture_artifact(&mut self, artifact: DesktopCaptureArtifact) {
        if let Some(existing) =
            self.desktop_capture_artifacts.iter_mut().find(|item| item.id == artifact.id)
        {
            *existing = artifact;
        } else {
            self.desktop_capture_artifacts.insert(0, artifact);
        }
    }

    pub fn browser_profile_options(&self) -> Vec<SelectorOptionView> {
        self.browser_profiles
            .iter()
            .map(|profile| SelectorOptionView {
                id: profile.id.clone(),
                label: profile.name.clone(),
                detail: profile.detail.clone(),
                selected: profile.id == self.selected_browser_profile_id,
                validation_state: profile.validation_state,
            })
            .collect()
    }

    pub fn chat_fanout_summary(&self) -> String {
        if !self.chat_service_run_statuses.is_empty() {
            let completed = self
                .chat_service_run_statuses
                .values()
                .filter(|status| **status == ChatServiceRunStatus::Completed)
                .count();
            let failed = self
                .chat_service_run_statuses
                .values()
                .filter(|status| **status == ChatServiceRunStatus::Failed)
                .count();
            return format!("{completed} done / {failed} failed");
        }

        let selected_total =
            self.selected_chat_services.values().filter(|selected| **selected).count();
        let selected = self.selected_available_chat_services().len();
        let available = self
            .chat_services
            .iter()
            .filter(|service| service.availability == ChatServiceAvailability::Available)
            .count();
        if selected_total == 0 && available > 0 {
            format!("0 selected / {available} ready")
        } else if available == 0 {
            "0 ready / sign in".to_owned()
        } else if self.chat_launch_wired {
            match selected {
                0 => format!("0 selected / {available} ready"),
                1 => "1 ready / launch".to_owned(),
                count => format!("{count} ready / launch"),
            }
        } else {
            match selected {
                0 => format!("0 selected / {available} ready"),
                1 => "1 selected / draft".to_owned(),
                count => format!("{count} selected / draft"),
            }
        }
    }

    pub fn chat_capability_summary(&self) -> String {
        let selected = self.selected_available_chat_services();
        if selected.is_empty() {
            return "Select at least one available service before submitting.".to_owned();
        }

        let prefix = if self.chat_launch_wired {
            "Launch ready: browser adapter fanout is available."
        } else {
            "Draft only: browser adapter fanout is not wired yet."
        };
        format!(
            "{prefix} Research: {}. Think/pro: {}. Streaming: {}.",
            support_label(
                self.chat_options.deep_research,
                self.chat_deep_research_supported(),
                self.chat_launch_wired
            ),
            support_label(
                self.chat_options.deep_think,
                self.chat_deep_think_supported(),
                self.chat_launch_wired
            ),
            support_label(
                self.chat_options.streaming,
                self.chat_streaming_supported(),
                self.chat_launch_wired
            )
        )
    }

    pub fn request_submit(&mut self, prompt: impl Into<String>) {
        self.submit_count += 1;
        self.last_submitted_prompt = Some(prompt.into());
    }

    pub fn submit_count(&self) -> u64 {
        self.submit_count
    }

    pub fn last_submitted_prompt(&self) -> Option<&str> {
        self.last_submitted_prompt.as_deref()
    }

    pub fn advanced_options(&self) -> &AdvancedOptions {
        &self.advanced_options
    }

    pub fn advanced_options_visible(&self) -> bool {
        self.advanced_options_visible
    }

    pub fn show_advanced_options(&mut self) {
        self.advanced_options_visible = true;
    }

    pub fn hide_advanced_options(&mut self) {
        self.advanced_options_visible = false;
    }

    pub fn cycle_split_mode(&mut self) {
        self.advanced_options.split_mode = self.advanced_options.split_mode.next();
    }

    pub fn cycle_workspace_mode(&mut self) {
        self.advanced_options.workspace_mode = self.advanced_options.workspace_mode.next();
    }

    pub fn adjust_timeout_minutes(&mut self, delta: i32) {
        self.advanced_options.timeout_minutes =
            (self.advanced_options.timeout_minutes + delta).clamp(1, 1440);
    }

    pub fn set_record_mode(&mut self, enabled: bool) {
        self.advanced_options.record_mode = enabled;
    }

    pub fn cycle_delivery(&mut self) {
        self.advanced_options.delivery = self.advanced_options.delivery.next();
    }

    pub fn set_allow_web_search(&mut self, enabled: bool) {
        self.advanced_options.allow_web_search = enabled;
    }

    pub fn set_allow_network(&mut self, enabled: bool) {
        self.advanced_options.allow_network = enabled;
    }

    pub fn set_allow_containers(&mut self, enabled: bool) {
        self.advanced_options.allow_containers = enabled;
    }

    pub fn set_context_summary(&mut self, value: impl Into<String>) {
        self.advanced_options.context_summary = value.into();
    }

    pub fn set_attachments(&mut self, value: impl Into<String>) {
        self.advanced_options.attachments = value.into();
    }

    pub fn launch_error(&self) -> Option<&str> {
        self.launch_error.as_deref()
    }

    pub fn launch_notice(&self) -> Option<&str> {
        self.launch_notice.as_deref()
    }

    pub fn launch_notice_tone(&self) -> &'static str {
        self.launch_notice_tone
    }

    pub fn submitting(&self) -> bool {
        self.submitting
    }

    pub fn mark_submission_started(&mut self) {
        self.submitting = true;
        self.launch_error = None;
        self.launch_notice = None;
        self.launch_notice_tone = "success";
    }

    pub fn mark_submission_succeeded(&mut self) {
        self.submitting = false;
        self.launch_error = None;
        self.launch_notice = Some("Task handed to daemon; opening the session".to_owned());
        self.launch_notice_tone = "success";
    }

    pub fn mark_submission_failed(&mut self, error: impl Into<String>) {
        self.submitting = false;
        self.launch_error = Some(error.into());
        self.launch_notice = None;
        self.launch_notice_tone = "success";
    }

    #[doc(hidden)]
    pub fn set_submission_notice_for_visual_capture(&mut self, notice: impl Into<String>) {
        self.set_submission_notice_for_visual_capture_with_tone(notice, "success");
    }

    #[doc(hidden)]
    pub fn set_submission_notice_for_visual_capture_with_tone(
        &mut self,
        notice: impl Into<String>,
        tone: &'static str,
    ) {
        self.submitting = false;
        self.launch_error = None;
        self.launch_notice = Some(notice.into());
        self.launch_notice_tone = tone;
    }

    pub fn build_task_launch_params(
        &self,
        prompt: &str,
    ) -> Result<TaskLaunchParams, LaunchParamsValidationError> {
        let description = prompt.trim();
        if description.is_empty() {
            return Err(LaunchParamsValidationError::EmptyPrompt);
        }

        let repo = self.selected_repo().ok_or(LaunchParamsValidationError::MissingRepository)?;
        let repository = resolve_repository_detail(&repo.detail)
            .ok_or_else(|| LaunchParamsValidationError::InvalidRepository(repo.detail.clone()))?;

        let branch = self.selected_branch().ok_or(LaunchParamsValidationError::MissingBranch)?;
        if branch.validation_state == ValidationState::Invalid {
            return Err(LaunchParamsValidationError::InvalidBranch(
                branch.name.clone(),
            ));
        }
        let branch_name = if branch.id == "current" {
            "HEAD".to_owned()
        } else {
            branch.name.trim().to_owned()
        };
        if branch_name.is_empty() {
            return Err(LaunchParamsValidationError::MissingBranch);
        }

        let models = self.selected_agent_choices()?;
        if models.is_empty() {
            return Err(LaunchParamsValidationError::NoAgentsSelected);
        }
        let agent_type = models[0].agent.software;
        let timeout_minutes = self.advanced_options.timeout_minutes;
        if !(1..=1440).contains(&timeout_minutes) {
            return Err(LaunchParamsValidationError::InvalidTimeout);
        }

        let mut labels = Vec::new();
        let context_summary = self.advanced_options.context_summary.trim();
        if !context_summary.is_empty() {
            labels.push(("context_summary".to_owned(), context_summary.to_owned()));
        }
        let attachments = self.advanced_options.attachments.trim();
        if !attachments.is_empty() {
            labels.push(("attachments".to_owned(), attachments.to_owned()));
        }

        let mut builder = TaskLaunchParams::builder()
            .starting_point(StartingPoint::RepositoryBranch {
                repository,
                branch: branch_name,
            })
            .working_copy_mode(self.advanced_options.workspace_mode.into())
            .description(description.to_owned())
            .agents(models)
            .agent_type(agent_type)
            .split_mode(self.advanced_options.split_mode.into())
            .focus(false)
            .record(self.advanced_options.record_mode)
            .record_output(self.advanced_options.record_mode)
            .timeout(format!("{}m", timeout_minutes))
            .delivery_method(self.advanced_options.delivery.as_str().to_owned())
            .allow_egress(self.advanced_options.allow_network)
            .allow_web_search(self.advanced_options.allow_web_search)
            .allow_containers(self.advanced_options.allow_containers)
            .task_id(next_task_id());

        builder = match self.advanced_options.delivery {
            AdvancedDelivery::TaskFiles => builder
                .create_task_files(true)
                .create_metadata_commits(false)
                .notifications(false),
            AdvancedDelivery::MetadataCommits => builder
                .create_task_files(false)
                .create_metadata_commits(true)
                .notifications(false),
            AdvancedDelivery::NotifyOnly => builder
                .create_task_files(false)
                .create_metadata_commits(false)
                .notifications(true),
        };

        if !labels.is_empty() {
            builder = builder.labels(labels);
        }
        if let Some(title) = task_title(description) {
            builder = builder.title(title);
        }

        builder.build().map_err(LaunchParamsValidationError::Builder)
    }

    pub fn validate_web_chat_submit(&self, prompt: &str) -> Result<(), String> {
        if prompt.trim().is_empty() {
            return Err("Prompt cannot be empty".to_owned());
        }
        if self.selected_available_chat_services().is_empty() {
            return Err("Select at least one available web chat service".to_owned());
        }
        Ok(())
    }

    pub fn update_prompt_autocomplete(&mut self, prompt: &str) {
        self.update_prompt_autocomplete_at(prompt, prompt.len());
    }

    pub fn update_prompt_autocomplete_at(&mut self, prompt: &str, cursor: usize) {
        let cursor = cursor.min(prompt.len());
        let Some(token) = active_prompt_token(prompt, cursor) else {
            self.active_autocomplete = None;
            return;
        };

        let kind = match token.trigger {
            '@' => AutocompleteKind::File,
            '/' => AutocompleteKind::Workflow,
            _ => {
                self.active_autocomplete = None;
                return;
            }
        };

        let query = prompt[token.start + token.trigger.len_utf8()..token.end].to_owned();
        let token_text = prompt[token.start..token.end].to_owned();
        let rows = self.autocomplete_candidates(kind, &query);
        if rows.is_empty() {
            self.active_autocomplete = None;
            return;
        }

        let selected = self
            .active_autocomplete
            .as_ref()
            .filter(|active| active.kind == kind)
            .map(|active| active.selected.min(rows.len() - 1))
            .unwrap_or(0);
        self.active_autocomplete = Some(ActiveAutocomplete {
            kind,
            token,
            token_text,
            rows,
            selected,
        });
    }

    pub fn autocomplete_visible(&self) -> bool {
        self.active_autocomplete.is_some()
    }

    pub fn autocomplete_options(&self) -> Vec<AutocompleteOptionView> {
        self.active_autocomplete
            .as_ref()
            .map(|active| {
                active
                    .rows
                    .iter()
                    .enumerate()
                    .map(|(index, candidate)| AutocompleteOptionView {
                        label: candidate.label.clone(),
                        detail: candidate.detail.clone(),
                        replacement: candidate.replacement.clone(),
                        kind: candidate.kind,
                        highlighted: index == active.selected,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn autocomplete_ghost_text(&self, _prompt: &str) -> String {
        let Some(active) = &self.active_autocomplete else {
            return String::new();
        };
        let Some(candidate) = active.rows.get(active.selected) else {
            return String::new();
        };

        if let Some(suffix) = candidate.replacement.strip_prefix(&active.token_text) {
            suffix.to_owned()
        } else {
            candidate.replacement.clone()
        }
    }

    pub fn navigate_autocomplete(&mut self, delta: i32) {
        let Some(active) = &mut self.active_autocomplete else {
            return;
        };
        if active.rows.is_empty() {
            active.selected = 0;
            return;
        }
        let current = active.selected.min(active.rows.len() - 1) as i32;
        active.selected = (current + delta).clamp(0, active.rows.len() as i32 - 1) as usize;
    }

    pub fn accept_autocomplete(&mut self, prompt: &str) -> Option<String> {
        let active = self.active_autocomplete.take()?;
        let candidate = active.rows.get(active.selected)?;
        let mut next = String::new();
        next.push_str(&prompt[..active.token.start]);
        next.push_str(&candidate.replacement);
        next.push_str(&prompt[active.token.end..]);
        Some(next)
    }

    pub fn dismiss_autocomplete(&mut self) {
        self.active_autocomplete = None;
    }

    pub fn handle_prompt_enter(&mut self, prompt: &str) -> PromptEnterResult {
        if let Some(prompt) = self.accept_autocomplete(prompt) {
            PromptEnterResult::AutocompleteAccepted { prompt }
        } else {
            self.request_submit(prompt);
            PromptEnterResult::Submitted
        }
    }

    pub fn agent_options(&self) -> Vec<AgentOptionView> {
        self.filtered_agents()
            .into_iter()
            .enumerate()
            .map(|(index, agent)| AgentOptionView {
                id: agent.id.clone(),
                name: agent.name.clone(),
                detail: format!("{} / {}", agent.provider, agent.version),
                selected_count: self.selected_agents.get(&agent.id).copied().unwrap_or(0),
                highlighted: index == self.highlighted_agent,
            })
            .collect()
    }

    pub fn selected_agent_badges(&self) -> Vec<SelectedAgentView> {
        self.agents
            .iter()
            .filter_map(|agent| {
                self.selected_agents.get(&agent.id).copied().filter(|count| *count > 0).map(
                    |count| SelectedAgentView {
                        id: agent.id.clone(),
                        label: agent.name.clone(),
                        count,
                    },
                )
            })
            .collect()
    }

    pub fn selected_agent_summary(&self) -> String {
        let selected =
            self.selected_agents.values().copied().filter(|count| *count > 0).sum::<i32>();
        match selected {
            0 => "0 selected".to_owned(),
            1 => "1 selected".to_owned(),
            count => format!("{count} selected"),
        }
    }

    pub fn repo_options(&self) -> Vec<SelectorOptionView> {
        self.repos
            .iter()
            .map(|repo| SelectorOptionView {
                id: repo.id.clone(),
                label: repo.name.clone(),
                detail: display_repository_detail(&repo.detail),
                selected: repo.id == self.selected_repo_id,
                validation_state: repo_validation_state(repo),
            })
            .collect()
    }

    pub fn branch_options(&self) -> Vec<SelectorOptionView> {
        self.selected_repo()
            .map(|repo| {
                repo.branches
                    .iter()
                    .map(|branch| SelectorOptionView {
                        id: branch.id.clone(),
                        label: branch.name.clone(),
                        detail: branch.detail.clone(),
                        selected: branch.id == self.selected_branch_id,
                        validation_state: branch.validation_state,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn selected_repo(&self) -> Option<&RepoDefinition> {
        self.repos.iter().find(|repo| repo.id == self.selected_repo_id)
    }

    fn selected_branch(&self) -> Option<&BranchDefinition> {
        self.selected_repo().and_then(|repo| {
            repo.branches.iter().find(|branch| branch.id == self.selected_branch_id)
        })
    }

    fn selected_agent_choices(&self) -> Result<Vec<AgentChoice>, LaunchParamsValidationError> {
        self.agents
            .iter()
            .filter_map(|agent| {
                self.selected_agents
                    .get(&agent.id)
                    .copied()
                    .filter(|count| *count > 0)
                    .map(|count| (agent, count))
            })
            .map(|(agent, count)| {
                let software = agent_software_for_id(&agent.id)
                    .ok_or_else(|| LaunchParamsValidationError::InvalidAgent(agent.id.clone()))?;
                Ok(AgentChoice {
                    agent: AgentSoftwareBuild {
                        software,
                        version: agent.version.clone(),
                    },
                    model: agent.id.clone(),
                    count: count as usize,
                    settings: BTreeMap::new().into_iter().collect(),
                    display_name: Some(agent.name.clone()),
                    acp_stdio_launch_command: None,
                    tier: None,
                })
            })
            .collect()
    }

    fn autocomplete_candidates(
        &self,
        kind: AutocompleteKind,
        query: &str,
    ) -> Vec<AutocompleteCandidate> {
        let mut candidates = match kind {
            AutocompleteKind::File => self
                .autocomplete
                .files
                .iter()
                .filter_map(|file| {
                    fuzzy_score(query, &[&file.path]).map(|score| AutocompleteCandidate {
                        label: file.path.clone(),
                        detail: file.detail.clone(),
                        replacement: format!("@{}", file.path),
                        kind,
                        score,
                    })
                })
                .collect::<Vec<_>>(),
            AutocompleteKind::Workflow => self
                .autocomplete
                .workflows
                .iter()
                .filter_map(|workflow| {
                    fuzzy_score(query, &[&workflow.name, &workflow.detail]).map(|score| {
                        AutocompleteCandidate {
                            label: workflow.name.clone(),
                            detail: workflow.detail.clone(),
                            replacement: format!("/{}", workflow.name),
                            kind,
                            score,
                        }
                    })
                })
                .collect::<Vec<_>>(),
        };

        candidates.sort_by(|left, right| {
            left.score.cmp(&right.score).then_with(|| left.label.cmp(&right.label))
        });
        candidates.truncate(6);
        candidates
    }

    fn filtered_agents(&self) -> Vec<&AgentDefinition> {
        self.agents
            .iter()
            .filter(|agent| {
                fuzzy_match(
                    &self.agent_filter,
                    &[&agent.id, &agent.name, &agent.provider, &agent.version],
                )
            })
            .collect()
    }

    fn selected_available_chat_services(&self) -> Vec<&ChatServiceDefinition> {
        self.chat_services
            .iter()
            .filter(|service| {
                self.selected_chat_services.get(&service.id).copied().unwrap_or(false)
                    && service.availability == ChatServiceAvailability::Available
            })
            .collect()
    }

    fn clamp_highlight(&mut self) {
        let len = self.filtered_agents().len();
        if len == 0 {
            self.highlighted_agent = 0;
        } else if self.highlighted_agent >= len {
            self.highlighted_agent = len - 1;
        }
    }
}

fn repo_validation_state(repo: &RepoDefinition) -> ValidationState {
    if repo
        .branches
        .iter()
        .any(|branch| branch.validation_state == ValidationState::Invalid)
    {
        ValidationState::Invalid
    } else if repo
        .branches
        .iter()
        .any(|branch| branch.validation_state == ValidationState::Checking)
    {
        ValidationState::Checking
    } else {
        ValidationState::Valid
    }
}

fn display_repository_detail(detail: &str) -> String {
    let path = Path::new(detail);
    let components = path
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .filter(|component| !component.is_empty() && *component != "/")
        .collect::<Vec<_>>();
    if components.len() <= 4 {
        detail.to_owned()
    } else {
        format!(".../{}", components[components.len() - 4..].join("/"))
    }
}

fn offset_index(current: usize, delta: i32, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let current = current.min(len - 1) as i32;
    (current + delta).clamp(0, len as i32 - 1) as usize
}

fn default_chat_services() -> Vec<ChatServiceDefinition> {
    vec![
        ChatServiceDefinition {
            id: "chatgpt".to_owned(),
            name: "ChatGPT".to_owned(),
            detail: "OpenAI session".to_owned(),
            availability: ChatServiceAvailability::Available,
            supports_deep_research: true,
            supports_deep_think: true,
            supports_streaming: true,
        },
        ChatServiceDefinition {
            id: "claude".to_owned(),
            name: "Claude".to_owned(),
            detail: "Anthropic profile".to_owned(),
            availability: ChatServiceAvailability::Available,
            supports_deep_research: true,
            supports_deep_think: true,
            supports_streaming: true,
        },
        ChatServiceDefinition {
            id: "gemini".to_owned(),
            name: "Gemini".to_owned(),
            detail: "Google sign-in needed".to_owned(),
            availability: ChatServiceAvailability::AuthNeeded,
            supports_deep_research: true,
            supports_deep_think: false,
            supports_streaming: true,
        },
        ChatServiceDefinition {
            id: "grok".to_owned(),
            name: "Grok".to_owned(),
            detail: "xAI sign-in needed".to_owned(),
            availability: ChatServiceAvailability::AuthNeeded,
            supports_deep_research: false,
            supports_deep_think: true,
            supports_streaming: false,
        },
    ]
}

fn default_voice_backends() -> Vec<VoiceLocalBackendDefinition> {
    vec![
        VoiceLocalBackendDefinition {
            id: "fixture-asr".to_owned(),
            name: "Fixture ASR".to_owned(),
            detail: "deterministic no-model backend".to_owned(),
            availability: VoiceLocalBackendAvailability::Available,
            requires_model: false,
        },
        VoiceLocalBackendDefinition {
            id: "whisper-local".to_owned(),
            name: "Whisper Local".to_owned(),
            detail: "model health not loaded".to_owned(),
            availability: VoiceLocalBackendAvailability::Unavailable,
            requires_model: true,
        },
        VoiceLocalBackendDefinition {
            id: "piper".to_owned(),
            name: "Piper TTS".to_owned(),
            detail: "model health not loaded".to_owned(),
            availability: VoiceLocalBackendAvailability::Unavailable,
            requires_model: true,
        },
    ]
}

impl VoiceLocalBackendDefinition {
    fn from_health(backend: &ah_voice::VoiceBackendHealth) -> Self {
        Self {
            id: backend.backend_id.clone(),
            name: voice_backend_name(backend.role, &backend.backend_id),
            detail: voice_backend_detail(&backend.availability),
            availability: VoiceLocalBackendAvailability::from_health_availability(
                &backend.availability,
            ),
            requires_model: backend.requires_model,
        }
    }
}

fn voice_backend_name(role: ah_voice::VoiceBackendHealthRole, backend_id: &str) -> String {
    let role_label = match role {
        ah_voice::VoiceBackendHealthRole::Asr => "ASR",
        ah_voice::VoiceBackendHealthRole::Tts => "TTS",
        ah_voice::VoiceBackendHealthRole::Vad => "VAD",
    };
    format!("{backend_id} {role_label}")
}

fn voice_backend_detail(availability: &ah_voice::BackendAvailability) -> String {
    match availability {
        ah_voice::BackendAvailability::Available => "available from health diagnostics".to_owned(),
        ah_voice::BackendAvailability::Unavailable { reason } => reason.clone(),
    }
}

fn trim_for_disclosure(value: &str, max_chars: usize) -> String {
    let trimmed = value.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }

    let mut result: String = trimmed.chars().take(max_chars.saturating_sub(3)).collect();
    result.push_str("...");
    result
}

fn chat_service_detail_for_availability(
    service_id: &str,
    availability: ChatServiceAvailability,
) -> String {
    match (service_id, availability) {
        ("chatgpt", ChatServiceAvailability::Available) => "OpenAI session".to_owned(),
        ("claude", ChatServiceAvailability::Available) => "Anthropic profile".to_owned(),
        ("gemini", ChatServiceAvailability::Available) => "Google profile ready".to_owned(),
        ("grok", ChatServiceAvailability::Available) => "xAI profile ready".to_owned(),
        ("chatgpt", ChatServiceAvailability::AuthNeeded) => "OpenAI sign-in needed".to_owned(),
        ("claude", ChatServiceAvailability::AuthNeeded) => "Anthropic sign-in needed".to_owned(),
        ("gemini", ChatServiceAvailability::AuthNeeded) => "Google sign-in needed".to_owned(),
        ("grok", ChatServiceAvailability::AuthNeeded) => "xAI sign-in needed".to_owned(),
        (_, ChatServiceAvailability::Unavailable) => "Service unavailable".to_owned(),
        _ => "Browser service".to_owned(),
    }
}

fn chat_service_status_label(
    launch_wired: bool,
    selected: bool,
    availability: ChatServiceAvailability,
) -> &'static str {
    match (launch_wired, selected, availability) {
        (false, true, ChatServiceAvailability::Available) => "draft",
        (_, _, ChatServiceAvailability::Available) => "ready",
        (_, _, ChatServiceAvailability::AuthNeeded) => "sign in",
        (_, _, ChatServiceAvailability::Unavailable) => "unavailable",
    }
}

fn chat_service_status_tone(
    launch_wired: bool,
    availability: ChatServiceAvailability,
) -> &'static str {
    if !launch_wired {
        return "neutral";
    }

    match availability {
        ChatServiceAvailability::Available => "success",
        ChatServiceAvailability::AuthNeeded => "warning",
        ChatServiceAvailability::Unavailable => "error",
    }
}

fn default_browser_profiles() -> Vec<BrowserProfileDefinition> {
    vec![
        BrowserProfileDefinition {
            id: "default".to_owned(),
            name: "Default browser profile".to_owned(),
            detail: "shared authenticated profile".to_owned(),
            validation_state: ValidationState::Checking,
        },
        BrowserProfileDefinition {
            id: "research".to_owned(),
            name: "Research profile".to_owned(),
            detail: "separate cookies and accounts".to_owned(),
            validation_state: ValidationState::Valid,
        },
    ]
}

fn chat_service_capability_detail(service: &ChatServiceDefinition) -> String {
    let mut capabilities = Vec::new();
    if service.supports_deep_research {
        capabilities.push("research");
    }
    if service.supports_deep_think {
        capabilities.push("pro");
    }
    if service.supports_streaming {
        capabilities.push("stream");
    }
    if capabilities.is_empty() {
        "basic prompt".to_owned()
    } else {
        capabilities.join(" + ")
    }
}

fn support_label(enabled: bool, supported: bool, launch_wired: bool) -> &'static str {
    match (enabled, supported, launch_wired) {
        (true, true, true) => "on",
        (true, true, false) => "requested",
        (true, false, _) => "unsupported",
        (false, true, _) => "available",
        (false, false, _) => "off",
    }
}

fn active_prompt_token(prompt: &str, cursor: usize) -> Option<PromptToken> {
    if cursor > prompt.len() || !prompt.is_char_boundary(cursor) {
        return None;
    }

    let start = prompt[..cursor]
        .char_indices()
        .rev()
        .find_map(|(index, ch)| ch.is_whitespace().then_some(index + ch.len_utf8()))
        .unwrap_or(0);
    let token = &prompt[start..cursor];
    let trigger = token.chars().next()?;
    if matches!(trigger, '@' | '/') {
        Some(PromptToken {
            start,
            end: cursor,
            trigger,
        })
    } else {
        None
    }
}

fn fuzzy_score(query: &str, haystacks: &[&str]) -> Option<usize> {
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return Some(0);
    }

    haystacks
        .iter()
        .filter_map(|haystack| fuzzy_score_one(&query, &haystack.to_ascii_lowercase()))
        .min()
}

fn fuzzy_score_one(query: &str, haystack: &str) -> Option<usize> {
    if haystack.starts_with(query) {
        return Some(haystack.len().saturating_sub(query.len()));
    }
    if let Some(position) = haystack
        .rfind('/')
        .and_then(|index| haystack[index + 1..].starts_with(query).then_some(index + 1))
    {
        return Some(20 + position);
    }
    if let Some(position) = haystack.find(query) {
        return Some(40 + position);
    }

    let mut score = 80;
    let mut chars = query.chars();
    let mut needle = chars.next()?;
    for (index, candidate) in haystack.chars().enumerate() {
        if candidate == needle {
            score += index;
            match chars.next() {
                Some(next) => needle = next,
                None => return Some(score),
            }
        }
    }

    None
}

fn fuzzy_match(query: &str, haystacks: &[&str]) -> bool {
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return true;
    }

    haystacks
        .iter()
        .any(|haystack| fuzzy_match_one(&query, &haystack.to_ascii_lowercase()))
}

fn fuzzy_match_one(query: &str, haystack: &str) -> bool {
    let mut chars = query.chars();
    let Some(mut needle) = chars.next() else {
        return true;
    };

    for candidate in haystack.chars() {
        if candidate == needle {
            match chars.next() {
                Some(next) => needle = next,
                None => return true,
            }
        }
    }

    false
}

fn resolve_repository_detail(detail: &str) -> Option<String> {
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        return Some(trimmed.to_owned());
    }

    let path = expand_home(trimmed);
    path.canonicalize().ok().map(|path| path.display().to_string())
}

fn expand_home(value: &str) -> PathBuf {
    if let Some(rest) = value.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(value)
}

fn agent_software_for_id(id: &str) -> Option<AgentSoftware> {
    match id {
        "codex" => Some(AgentSoftware::Codex),
        "claude-code" => Some(AgentSoftware::Claude),
        "opencode" => Some(AgentSoftware::Opencode),
        "gemini-cli" => Some(AgentSoftware::Gemini),
        _ => AgentSoftware::from_str_flexible(id),
    }
}

fn task_title(description: &str) -> Option<String> {
    let title = description
        .lines()
        .find(|line| !line.trim().is_empty())?
        .trim()
        .chars()
        .take(80)
        .collect::<String>();
    (!title.is_empty()).then_some(title)
}

fn next_task_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    format!("tier1-{millis}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, io::Write};

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-tier1");
            fs::create_dir_all(&dir).expect("create test log directory");
            let path = dir.join(format!("{}-{}.log", name, std::process::id()));
            let file = File::create(&path).expect("create test log");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write test log");
            self.file.flush().expect("flush test log");
        }

        fn hint(&self) -> String {
            let size = fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            format!("log={} size={}B", self.path.display(), size)
        }
    }

    #[test]
    fn agent_filter_navigation_and_count_adjustment_are_stateful() {
        let mut model = LauncherViewModel::fixture();

        model.set_agent_filter("cld");
        assert_eq!(
            model.agent_options().iter().map(|agent| agent.id.as_str()).collect::<Vec<_>>(),
            vec!["claude-code"]
        );

        model.add_highlighted_agent();
        model.adjust_highlighted_agent_count(1);
        assert_eq!(
            model.selected_agent_badges(),
            vec![SelectedAgentView {
                id: "claude-code".to_owned(),
                label: "Claude Code".to_owned(),
                count: 2,
            }]
        );

        model.adjust_highlighted_agent_count(-1);
        assert_eq!(model.selected_agent_badges()[0].count, 1);
        model.adjust_highlighted_agent_count(-1);
        assert!(model.selected_agent_badges().is_empty());
    }

    #[test]
    fn agent_navigation_clamps_to_filtered_results() {
        let mut model = LauncherViewModel::fixture();

        model.navigate_agent(99);
        assert!(model.agent_options().last().expect("last agent").highlighted);

        model.navigate_agent(-99);
        assert!(model.agent_options().first().expect("first agent").highlighted);

        model.set_agent_filter("no matching agent");
        model.navigate_agent(1);
        assert!(model.agent_options().is_empty());
    }

    #[test]
    fn repo_selection_resets_branch_and_rejects_foreign_branches() {
        let mut model = LauncherViewModel::fixture();

        assert_eq!(model.selected_repo_id(), "agent-harbor");
        assert!(model.select_branch("main"));
        assert_eq!(model.selected_branch_id(), "main");

        assert!(model.select_repo("dotfiles"));
        assert_eq!(model.selected_repo_id(), "dotfiles");
        assert_eq!(model.selected_branch_id(), "current");
        assert!(model.branch_options().iter().any(|branch| branch.id == "nix"));

        assert!(!model.select_branch("main"));
        assert_eq!(model.selected_branch_id(), "current");
        assert!(model.select_branch("nix"));
        assert_eq!(model.selected_branch_id(), "nix");
    }

    #[test]
    fn submit_request_records_prompt_without_launching_daemon() {
        let mut model = LauncherViewModel::fixture();

        model.request_submit("fix the failing test");

        assert_eq!(model.submit_count(), 1);
        assert_eq!(model.last_submitted_prompt(), Some("fix the failing test"));
    }

    #[test]
    fn advanced_options_state_changes_are_model_backed() {
        let mut model = LauncherViewModel::fixture();

        assert!(!model.advanced_options_visible());
        model.show_advanced_options();
        assert!(model.advanced_options_visible());

        model.cycle_split_mode();
        model.cycle_workspace_mode();
        model.adjust_timeout_minutes(15);
        model.set_record_mode(false);
        model.cycle_delivery();
        model.set_allow_web_search(true);
        model.set_allow_network(false);
        model.set_allow_containers(true);
        model.set_context_summary("focus on tests");
        model.set_attachments("@crates/ah-tier1/src/lib.rs");

        let options = model.advanced_options();
        assert_eq!(options.split_mode, AdvancedSplitMode::Horizontal);
        assert_eq!(options.workspace_mode, AdvancedWorkspaceMode::CowOverlay);
        assert_eq!(options.timeout_minutes, 75);
        assert!(!options.record_mode);
        assert_eq!(options.delivery, AdvancedDelivery::MetadataCommits);
        assert!(options.allow_web_search);
        assert!(!options.allow_network);
        assert!(options.allow_containers);
        assert_eq!(options.context_summary, "focus on tests");
        assert_eq!(options.attachments, "@crates/ah-tier1/src/lib.rs");
    }

    #[test]
    fn web_chat_options_are_mode_local_and_capability_backed() {
        let mut model = LauncherViewModel::fixture();

        assert_eq!(model.launcher_mode(), LauncherMode::CodingTask);
        model.set_launcher_mode(LauncherMode::WebChat);
        assert_eq!(model.launcher_mode(), LauncherMode::WebChat);
        assert_eq!(model.chat_fanout_summary(), "2 selected / draft");
        assert!(model.chat_service_options().iter().any(|service| {
            service.id == "chatgpt"
                && service.selected
                && service.availability == ChatServiceAvailability::Available
        }));

        assert!(!model.toggle_chat_service("gemini"));
        model.set_chat_service_availability_for_visual_capture(
            "gemini",
            ChatServiceAvailability::Available,
        );
        assert!(model.toggle_chat_service("gemini"));
        model.set_chat_deep_research(true);
        model.set_chat_deep_think(true);
        model.set_chat_streaming(false);
        model.adjust_chat_timeout_minutes(-30);
        model.cycle_chat_result_handling();
        assert_eq!(model.chat_fanout_summary(), "3 selected / draft");
        assert_eq!(model.chat_options().timeout_minutes, 90);
        assert_eq!(
            model.chat_options().result_handling,
            ChatResultHandling::SideBySide
        );
        assert!(model.chat_capability_summary().contains("Research: requested"));
        assert!(model.validate_web_chat_submit("compare adapters").is_ok());

        model.set_chat_service_availability_for_visual_capture(
            "chatgpt",
            ChatServiceAvailability::Unavailable,
        );
        model.set_chat_service_availability_for_visual_capture(
            "claude",
            ChatServiceAvailability::Unavailable,
        );
        model.set_chat_service_availability_for_visual_capture(
            "gemini",
            ChatServiceAvailability::Unavailable,
        );
        assert_eq!(
            model.validate_web_chat_submit("compare adapters").unwrap_err(),
            "Select at least one available web chat service"
        );
    }

    #[test]
    fn web_chat_partial_result_statuses_are_model_backed() {
        let mut model = LauncherViewModel::fixture();
        model.set_launcher_mode(LauncherMode::WebChat);
        model.set_chat_launch_wired_for_visual_capture(true);
        model.set_chat_service_availability_for_visual_capture(
            "claude",
            ChatServiceAvailability::AuthNeeded,
        );
        model.set_chat_service_run_status_for_visual_capture(
            "chatgpt",
            ChatServiceRunStatus::Completed,
        );
        model
            .set_chat_service_run_status_for_visual_capture("claude", ChatServiceRunStatus::Failed);

        assert_eq!(model.chat_fanout_summary(), "1 done / 1 failed");
        let services = model.chat_service_options();
        assert!(services.iter().any(|service| {
            service.id == "chatgpt"
                && service.status_label == "done"
                && service.status_tone == "success"
        }));
        assert!(services.iter().any(|service| {
            service.id == "claude"
                && service.selected
                && service.status_label == "failed"
                && service.status_tone == "error"
        }));
    }

    #[test]
    fn voice_backend_selection_uses_health_without_loading_models() {
        let mut model = LauncherViewModel::fixture();
        let temp_dir = tempfile::tempdir().expect("create health config temp dir");
        let health_config = ah_voice::VoiceConfig::from_toml_str(&format!(
            r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "whisper-local"
default_tts = "fixture-tts"
default_vad = "fixture-vad"

[[voice.backends.asr]]
id = "whisper-local"
kind = "local"
model = "tiny"
# TOML *literal* string (single quotes): a Windows temp path contains
# backslashes, which a basic ("...") string would parse as escape
# sequences (e.g. `\Users` -> invalid `\U` unicode escape).
cache_dir = '{}'

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"

[[voice.backends.vad]]
id = "fixture-vad"
kind = "fixture"
"#,
            temp_dir.path().display(),
        ))
        .expect("parse no-load voice health config");
        let health = ah_voice::VoiceBackendHealthReport::from_config(&health_config);

        assert_eq!(model.selected_voice_backend_id(), "fixture-asr");
        assert!(!model.voice_backend_degraded());
        assert!(model.voice_backend_options().iter().any(|backend| {
            backend.id == "fixture-asr"
                && backend.selected
                && backend.availability == VoiceLocalBackendAvailability::Available
                && !backend.requires_model
        }));

        assert!(model.select_voice_backend("whisper-local"));
        assert_eq!(model.selected_voice_backend_id(), "whisper-local");
        assert!(model.voice_backend_degraded());
        assert!(model.voice_backend_options().iter().any(|backend| {
            backend.id == "whisper-local"
                && backend.selected
                && backend.status_label == "unavailable"
                && backend.requires_model
        }));

        model.set_voice_backend_health_for_visual_capture(&health);
        assert_eq!(model.selected_voice_backend_id(), "whisper-local");
        assert!(model.voice_backend_degraded());
        assert!(model.voice_backend_options().iter().any(|backend| {
            backend.id == "whisper-local"
                && backend.selected
                && backend.detail.contains("Whisper model 'tiny' not found")
                && backend.requires_model
        }));

        model.set_voice_backend_availability_for_visual_capture(
            "whisper-local",
            VoiceLocalBackendAvailability::Available,
            "ggml-tiny.bin present",
        );
        assert!(!model.voice_backend_degraded());
    }

    #[test]
    fn desktop_audio_disclosure_tracks_audio_events_and_retained_wav_artifact() {
        let mut log =
            TestLog::new("desktop_audio_disclosure_tracks_audio_events_and_retained_wav_artifact");
        let mut model = LauncherViewModel::fixture();
        let wav_path = PathBuf::from("/tmp/ah-tier1-disclosure-test.wav");

        model.apply_audio_entry_event(&AudioEntryEvent::State(TrayAudioState::Capturing));
        model.apply_audio_entry_event(&AudioEntryEvent::State(TrayAudioState::Processing));
        model.apply_audio_entry_event(&AudioEntryEvent::State(TrayAudioState::Transmitting));
        model.apply_audio_entry_event(&AudioEntryEvent::State(TrayAudioState::Sent));
        model.apply_audio_entry_event(&AudioEntryEvent::Sent {
            wav_path: wav_path.clone(),
        });
        log.record(format!(
            "mode={:?} state={:?} events={:?} artifacts={:?}",
            model.desktop_audio_mode(),
            model.desktop_audio_state(),
            model.desktop_capture_events(),
            model.desktop_capture_artifacts()
        ));

        assert_eq!(
            model.desktop_audio_mode(),
            DesktopAudioCaptureMode::HoldToTalk,
            "{}",
            log.hint()
        );
        assert_eq!(
            model.desktop_audio_state(),
            DesktopAudioCaptureState::Sent,
            "{}",
            log.hint()
        );
        assert!(
            model
                .desktop_capture_events()
                .iter()
                .any(|event| event.label == "Artifact retained"),
            "{}",
            log.hint()
        );
        assert_eq!(
            model.desktop_capture_artifacts(),
            vec![DesktopCaptureArtifactView {
                id: format!("audio:{}", wav_path.display()),
                label: "ah-tier1-disclosure-test.wav".to_owned(),
                detail: "Saved microphone WAV".to_owned(),
                retention_label: "delete allowed".to_owned(),
                delete_eligible: true,
            }],
            "{}",
            log.hint()
        );
    }

    #[test]
    fn desktop_stop_actions_clear_audio_and_screen_context_disclosure() {
        let mut log =
            TestLog::new("desktop_stop_actions_clear_audio_and_screen_context_disclosure");
        let mut model = LauncherViewModel::fixture();

        model.apply_audio_entry_event(&AudioEntryEvent::State(TrayAudioState::ListeningEnabled));
        model.set_desktop_screen_context_for_visual_capture(
            DesktopScreenContextMode::ScreenshotOcr,
            "Code - crates/ah-tier1/src/lib.rs",
        );
        model.stop_desktop_audio_capture();
        model.stop_desktop_screen_context();
        log.record(format!(
            "audio={:?}/{:?} screen={:?} target={:?} events={:?}",
            model.desktop_audio_mode(),
            model.desktop_audio_state(),
            model.desktop_screen_context_mode(),
            model.desktop_context_target_label(),
            model.desktop_capture_events()
        ));

        assert_eq!(
            model.desktop_audio_mode(),
            DesktopAudioCaptureMode::Off,
            "{}",
            log.hint()
        );
        assert_eq!(
            model.desktop_audio_state(),
            DesktopAudioCaptureState::Idle,
            "{}",
            log.hint()
        );
        assert_eq!(
            model.desktop_screen_context_mode(),
            DesktopScreenContextMode::Off,
            "{}",
            log.hint()
        );
        assert_eq!(model.desktop_context_target_label(), "", "{}", log.hint());
        assert!(
            model
                .desktop_capture_events()
                .iter()
                .any(|event| event.label == "Screen stopped"),
            "{}",
            log.hint()
        );
    }

    #[test]
    fn desktop_artifact_delete_respects_retention_policy() {
        let mut log = TestLog::new("desktop_artifact_delete_respects_retention_policy");
        let mut model = LauncherViewModel::fixture();
        model.add_desktop_capture_artifact_for_visual_capture(
            "screen:summary",
            "vision summary",
            "Current screen summary",
            false,
        );
        model.add_desktop_capture_artifact_for_visual_capture(
            "screen:ocr",
            "screen OCR",
            "OCR text",
            true,
        );

        assert!(
            !model.delete_desktop_capture_artifact("screen:summary"),
            "{}",
            log.hint()
        );
        assert!(
            model.delete_desktop_capture_artifact("screen:ocr"),
            "{}",
            log.hint()
        );
        log.record(format!(
            "artifacts={:?} events={:?}",
            model.desktop_capture_artifacts(),
            model.desktop_capture_events()
        ));

        assert_eq!(
            model
                .desktop_capture_artifacts()
                .iter()
                .map(|artifact| artifact.id.as_str())
                .collect::<Vec<_>>(),
            vec!["screen:summary"],
            "{}",
            log.hint()
        );
        assert!(
            model
                .desktop_capture_events()
                .iter()
                .any(|event| event.label == "Delete blocked"),
            "{}",
            log.hint()
        );
    }

    #[test]
    fn visual_capture_reset_restores_deterministic_launcher_state() {
        let mut model = LauncherViewModel::fixture();
        model.set_launcher_mode(LauncherMode::WebChat);
        model.set_chat_service_availability_for_visual_capture(
            "gemini",
            ChatServiceAvailability::Available,
        );
        model.toggle_chat_service("gemini");
        model.set_agent_count_for_visual_capture("codex", 2);
        model.set_chat_deep_research(true);
        model.set_chat_launch_wired_for_visual_capture(true);
        model.set_chat_service_run_status_for_visual_capture(
            "chatgpt",
            ChatServiceRunStatus::Completed,
        );
        model.set_chat_service_availability_for_visual_capture(
            "chatgpt",
            ChatServiceAvailability::Unavailable,
        );
        model.set_chat_service_availability_for_visual_capture(
            "gemini",
            ChatServiceAvailability::Available,
        );
        model.show_advanced_options();
        model.mark_submission_failed("synthetic failure");

        model.reset_visual_capture_state();

        assert_eq!(model.launcher_mode(), LauncherMode::CodingTask);
        assert!(model.selected_agent_badges().is_empty());
        assert_eq!(model.chat_fanout_summary(), "2 selected / draft");
        assert!(!model.chat_launch_wired());
        let services = model.chat_service_options();
        assert!(services.iter().any(|service| {
            service.id == "chatgpt" && service.availability == ChatServiceAvailability::Available
        }));
        assert!(services.iter().any(|service| {
            service.id == "gemini" && service.availability == ChatServiceAvailability::AuthNeeded
        }));
        assert!(!model.chat_options().deep_research);
        assert!(!model.advanced_options_visible());
        assert_eq!(model.launch_error(), None);
    }

    #[test]
    fn build_task_launch_params_maps_prompt_selectors_and_advanced_options() {
        let mut model = LauncherViewModel::fixture();
        model.add_highlighted_agent();
        assert!(model.select_branch("main"));
        model.cycle_split_mode();
        model.cycle_workspace_mode();
        model.adjust_timeout_minutes(30);
        model.set_record_mode(false);
        model.cycle_delivery();
        model.set_allow_web_search(true);
        model.set_allow_network(false);
        model.set_allow_containers(true);
        model.set_context_summary("summarize repo context");
        model.set_attachments("@crates/ah-tier1/src/view_model.rs");

        let params = model
            .build_task_launch_params(" fix the failing launcher test ")
            .expect("launch params");

        assert_eq!(params.description(), "fix the failing launcher test");
        assert_eq!(params.branch(), "main");
        assert_eq!(params.models().len(), 1);
        assert_eq!(params.models()[0].agent.software, AgentSoftware::Codex);
        assert_eq!(params.models()[0].model, "codex");
        assert_eq!(params.models()[0].count, 1);
        assert_eq!(params.agent_type(), &AgentSoftware::Codex);
        assert_eq!(params.split_mode(), &SplitMode::Horizontal);
        assert_eq!(
            params.working_copy_mode(),
            &ah_core::WorkingCopyMode::CowOverlay
        );
        assert!(!params.record());
        assert_eq!(params.record_output(), Some(false));
        assert_eq!(params.timeout(), Some("90m"));
        assert_eq!(params.delivery_method(), Some("metadata-commits"));
        assert_eq!(params.allow_web_search(), Some(true));
        assert_eq!(params.allow_egress(), Some(false));
        assert_eq!(params.allow_containers(), Some(true));
        assert_eq!(params.create_task_files(), Some(false));
        assert_eq!(params.create_metadata_commits(), Some(true));
        assert_eq!(params.notifications(), Some(false));
        assert!(params.labels().expect("labels").contains(&(
            "context_summary".to_owned(),
            "summarize repo context".to_owned()
        )));
        assert!(params.labels().expect("labels").contains(&(
            "attachments".to_owned(),
            "@crates/ah-tier1/src/view_model.rs".to_owned()
        )));
    }

    #[test]
    fn build_task_launch_params_reports_validation_failures() {
        let mut model = LauncherViewModel::fixture();
        model.add_highlighted_agent();
        assert_eq!(
            model.build_task_launch_params("   ").unwrap_err(),
            LaunchParamsValidationError::EmptyPrompt
        );

        let no_agents = LauncherViewModel::fixture();
        assert_eq!(
            no_agents.build_task_launch_params("do work").unwrap_err(),
            LaunchParamsValidationError::NoAgentsSelected
        );

        let mut invalid_repo = LauncherViewModel::new(
            vec![AgentDefinition {
                id: "codex".to_owned(),
                name: "Codex CLI".to_owned(),
                provider: "OpenAI".to_owned(),
                version: "local".to_owned(),
            }],
            vec![RepoDefinition {
                id: "missing".to_owned(),
                name: "missing".to_owned(),
                detail: "/definitely/not/a/real/agent-harbor/repo".to_owned(),
                branches: vec![BranchDefinition {
                    id: "main".to_owned(),
                    name: "main".to_owned(),
                    detail: "base".to_owned(),
                    validation_state: ValidationState::Valid,
                }],
            }],
        );
        invalid_repo.add_highlighted_agent();
        assert!(matches!(
            invalid_repo.build_task_launch_params("do work").unwrap_err(),
            LaunchParamsValidationError::InvalidRepository(_)
        ));

        let mut invalid_branch = LauncherViewModel::fixture();
        invalid_branch.add_highlighted_agent();
        assert!(invalid_branch.set_branch_validation_state(
            "agent-harbor",
            "current",
            ValidationState::Invalid
        ));
        assert!(matches!(
            invalid_branch.build_task_launch_params("do work").unwrap_err(),
            LaunchParamsValidationError::InvalidBranch(_)
        ));
    }

    #[test]
    fn workspace_snapshot_loads_repository_files_and_workflow_commands() {
        let snapshot = AutocompleteSnapshot::from_workspace_path(env!("CARGO_MANIFEST_DIR"))
            .expect("snapshot");

        assert!(
            snapshot
                .files
                .iter()
                .any(|file| file.path == "crates/ah-tier1/src/view_model.rs")
        );
        assert!(
            snapshot
                .workflows
                .iter()
                .any(|workflow| workflow.name == "cargo" || workflow.name == "git")
        );
    }

    #[test]
    fn file_autocomplete_fuzzy_matches_and_inserts_repository_path() {
        let mut model = LauncherViewModel::fixture();

        model.update_prompt_autocomplete("inspect @view");
        let options = model.autocomplete_options();

        assert!(model.autocomplete_visible());
        assert_eq!(options[0].replacement, "@crates/ah-tier1/src/view_model.rs");
        assert_eq!(options[0].kind, AutocompleteKind::File);

        let prompt = model.accept_autocomplete("inspect @view").expect("accepted file");
        assert_eq!(prompt, "inspect @crates/ah-tier1/src/view_model.rs");
    }

    #[test]
    fn workflow_autocomplete_matches_and_inserts_slash_command() {
        let mut model = LauncherViewModel::fixture();

        model.update_prompt_autocomplete("/lint");
        let options = model.autocomplete_options();

        assert!(model.autocomplete_visible());
        assert_eq!(options[0].replacement, "/lint-rust");
        assert_eq!(options[0].kind, AutocompleteKind::Workflow);

        let prompt = model.accept_autocomplete("/lint").expect("accepted workflow");
        assert_eq!(prompt, "/lint-rust");
    }

    #[test]
    fn autocomplete_ghost_text_comes_from_selected_match() {
        let mut model = LauncherViewModel::fixture();

        model.update_prompt_autocomplete("run /te");
        assert_eq!(model.autocomplete_options()[0].replacement, "/test-rust");
        assert_eq!(model.autocomplete_ghost_text("run /te"), "st-rust");

        model.update_prompt_autocomplete("open @view");
        assert_eq!(
            model.autocomplete_ghost_text("open @view"),
            "@crates/ah-tier1/src/view_model.rs"
        );
    }

    #[test]
    fn selector_validation_states_transition_and_reject_unknown_targets() {
        let mut model = LauncherViewModel::fixture();

        assert_eq!(
            model
                .repo_options()
                .into_iter()
                .find(|repo| repo.id == "agent-harbor")
                .expect("agent-harbor repo")
                .validation_state,
            ValidationState::Checking
        );

        assert!(model.set_branch_validation_state(
            "agent-harbor",
            "current",
            ValidationState::Valid
        ));
        assert_eq!(
            model
                .repo_options()
                .into_iter()
                .find(|repo| repo.id == "agent-harbor")
                .expect("agent-harbor repo")
                .validation_state,
            ValidationState::Valid
        );

        assert!(model.set_branch_validation_state(
            "agent-harbor",
            "main",
            ValidationState::Invalid
        ));
        assert_eq!(
            model
                .branch_options()
                .into_iter()
                .find(|branch| branch.id == "main")
                .expect("main branch")
                .validation_state,
            ValidationState::Invalid
        );
        assert!(!model.set_branch_validation_state(
            "agent-harbor",
            "missing",
            ValidationState::Valid
        ));
        assert!(!model.select_branch("nix"));
    }

    #[test]
    fn enter_accepts_autocomplete_before_submitting_prompt() {
        let mut model = LauncherViewModel::fixture();

        model.update_prompt_autocomplete("run /test");
        assert_eq!(
            model.handle_prompt_enter("run /test"),
            PromptEnterResult::AutocompleteAccepted {
                prompt: "run /test-rust".to_owned(),
            }
        );
        assert_eq!(model.submit_count(), 0);

        assert_eq!(
            model.handle_prompt_enter("run /test-rust"),
            PromptEnterResult::Submitted
        );
        assert_eq!(model.submit_count(), 1);
    }
}
