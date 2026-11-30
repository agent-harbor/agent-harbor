// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ViewModel Layer - UI State and Presentation Models
//!
//! This module contains the presentation models and UI state management
//! that bridge the domain model to the UI rendering layer. The ViewModel
//! layer handles all UI logic, input processing, and state transformations.
//!
//! ## What Belongs Here:
//!
//! ✅ **Presentation Models**: ViewModel structs that transform domain data for UI
//! ✅ **UI State Management**: Focus tracking, selection states, modal states
//! ✅ **Input Processing**: Key handling, mouse event processing, validation
//! ✅ **State Transformations**: Domain objects → UI display formats
//! ✅ **UI Logic**: Navigation, focus management, interaction handling
//! ✅ **Network Operations**: API calls and data fetching are allowed here!
//!
//! ## Architecture Deviation from Classic MVVM:
//!
//! Unlike classic MVVM architecture, we allow network API calls to be implemented
//! directly within the ViewModel. This enables the most natural code expression
//! without requiring complex message passing for input handling, network requests,
//! and responses.
//!
//! ## Primary Mission: Headless Testing
//!
//! The main goal of the ViewModel is to enable **fully headless testing** that can
//! run with simulated time at maximum CPU speed. This is made possible by Tokio's
//! fake time support, allowing the ViewModel's mission to be accomplished while
//! keeping the code simple and natural.
//!
//! ## What Does NOT Belong Here:
//!
//! ❌ **Business Logic**: Domain rules, validation, data operations
//! ❌ **Rendering**: Ratatui widget creation, styling, layout
//! ❌ **Domain Entities**: Core business objects, persistence
//!
//! ## Architecture Role:
//!
//! The ViewModel is the reactive bridge between Model and View:
//! 1. **Receives Domain Events** - Updates from the Model layer
//! 2. **Manages UI State** - Focus, selection, navigation state
//! 3. **Processes Input** - Key events, mouse events, user interactions
//! 4. **Transforms Data** - Domain objects → presentation models
//! 5. **Updates View** - Notifies View of state changes for re-rendering
//!
//! ## Design Principles:
//!
//! - **Reactive Updates**: ViewModel responds to domain changes and user input
//! - **State Encapsulation**: All UI state is managed in one place
//! - **Input Abstraction**: Platform-agnostic input event handling
//! - **Data Transformation**: Domain → UI data structure conversions
//! - **Event-Driven**: Clear separation of input → processing → output
//! - **Testability**: Fully headless testing with mocked external APIs
//!   and simulated time

pub mod account_picker;
pub mod account_popup;
pub mod account_switch;
pub mod activity_presentation;
pub mod agent_session_model;
pub mod agents_selector_model;
pub mod analytics_model;
pub mod arena;
pub mod autocomplete;
pub mod branch_creation_model;
pub mod branch_selector_model;
pub mod changes_modal;
pub mod context_breakdown;
pub mod context_endpoint;
pub mod contributed_widgets;
pub mod cost_popup;
pub mod credentials_model;
pub mod dashboard_inbox;
pub mod dashboard_model;
pub mod domain_approval_model;
pub mod event_text_marks;
pub mod extensions_defaults;
pub mod fleet_status;
pub mod hydration;
pub mod input;
pub mod moment_source;
pub mod picker;
pub mod plan_modal;
pub mod repository_selector_model;
pub mod session_contraction;
pub mod session_indicators;
pub mod session_viewer_model;
pub mod settings_dialog;
pub mod share_modal;
pub mod sudo_approval_model;
pub mod task_entry;
pub mod task_execution;
pub mod task_title;
pub mod team_management;
pub mod token_usage;
pub mod version_popup;

// Re-export the main types
pub use account_picker::{
    AccountPickerApi, AccountPickerSource, AccountPickerState, AgentAccountChoice, SystemWallClock,
    WallClock, account_picker_items, account_picker_options, account_rows_for,
    apply_account_choices, choice_of_item_id, item_id_of_choice,
};
pub use agent_session_model::AGENT_ACTIVITY_RETAIN_MAX;
pub use agent_session_model::{AgentSessionMsg, AgentSessionViewModel};
pub use agents_selector_model::{
    AgentSelectionViewModel, DashboardFocusState, FooterAction, ModalType, ModalViewModel,
    MouseAction, Msg, SettingsFieldType, SettingsFieldViewModel, StatusBarViewModel, TaskCardInfo,
    TaskCardTypeEnum, TaskItem, ViewModel, create_draft_card_from_task, joiner_window_args,
};
pub use analytics_model::{AnalyticsScopeTier, AnalyticsViewModel};
pub use autocomplete::{AutocompleteKeyResult, InlineAutocomplete, Item, MenuContext, Trigger};
pub use branch_creation_model::{
    BranchCreationFocus, BranchCreationParams, BranchCreationViewModel, BranchNameValidation,
};
pub use branch_selector_model::{
    BranchDisplayItem, BranchIcon, BranchRestriction, BranchSortOrder, BranchState,
    IN_PLACE_REASON, branch_picker, branch_picker_from_domain_branches, determine_icon_for_branch,
    display_item_from_domain_branch, format_relative_time,
};
pub use changes_modal::{ChangesModalRow, ChangesModalViewModel};
pub use domain_approval_model::{DomainApprovalAction, DomainApprovalViewModel};
pub use fleet_status::{
    FenceStateVM, FenceStatusVM, FleetInfoVM, FleetStatusViewModel, HostStatusVM, HostSummaryVM,
    OperatingSystemVM, SessionStatusVM,
};
pub use hydration::{
    hydrate_activity_rows, hydrate_activity_rows_system_clock, hydrate_agent_session_view_model,
    recorded_usage_events,
};
pub use picker::{
    CONSECUTIVE_BONUS, DEFAULT_PAGE_SIZE, FuzzyMatch, MATCHED_CHAR_SCORE, MatchKind, MatchRank,
    PickerFocus, PickerHit, PickerInput, PickerItem, PickerLoad, PickerOptions, PickerOutcome,
    PickerRow, PickerSegment, PickerStyle, PickerTone, PickerViewModel, SUBSTRING_SCORE,
    fuzzy_match, visible_window,
};
pub use plan_modal::{
    PLAN_EDITOR_TEMPLATE, PlanIterationPicker, PlanModalFocus, PlanModalViewModel,
    format_plan_editor_template, infer_output_path as infer_plan_output_path, phase_to_status_text,
    strip_template_comments,
};
pub use repository_selector_model::{
    RepositoryDisplayItem, RepositoryIcon, RepositorySortOrder, repository_picker,
    repository_picker_from_repositories,
};
pub use session_indicators::{FsSnapshotMode, SessionIndicatorsViewModel};
pub use session_viewer_model::{
    DisplayItem, SessionViewerFocusState as RecorderFocusState, SessionViewerMode,
    SessionViewerMouseAction, SessionViewerMsg as RecorderMsg,
    SessionViewerViewModel as RecorderViewModel, StatusBarViewModel as RecorderStatusBarViewModel,
};
pub use settings_dialog::{
    ActiveAgentsTabState, AgentSettingsTabState, ConfigurationScope, ExtensionsTabState,
    GeneralTabState, KeyboardShortcutsTabState, SettingsDialogState, SettingsTab,
    ShortcutEditingState,
};
pub use share_modal::{
    ClipboardWriter, SessionShareApi, ShareField, ShareModalIntent, ShareModalViewModel, SharePage,
    ShareTtl, share_copy_link, share_refresh_links, share_revoke_link,
};
pub use sudo_approval_model::{SudoApprovalAction, SudoApprovalFocus, SudoApprovalViewModel};
pub use task_entry::{SubmissionState, TaskEntryControlsViewModel, TaskEntryViewModel};
pub use task_execution::{
    AgentActivityRow, AgentQuestionRow, InboxBucket, TaskCardType, TaskExecutionFocusState,
    TaskExecutionInfoViewModel, TaskExecutionViewModel, TaskMetadataViewModel,
};
pub use team_management::{
    TEAM_UNAVAILABLE_NOTICE, TeamApi, TeamApiError, TeamInput, TeamInputKind, TeamIntent, TeamRole,
    TeamsTabState, perform_team_intent, team_load_roster, teams_refresh,
};
pub use token_usage::TokenUsageVM;

// Filter bar types are defined in this module, no need to re-export them

// External dependencies
use ratatui::style::Color;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ModalState {
    None,
    RepositorySearch,
    BranchSearch,
    BranchCreation,
    ModelSearch,
    TaskSearch,
    Settings,
    LaunchOptions,
    /// Read-only task execution info modal
    TaskInfo,
    /// Phase S.8 / Wave D: full-screen Scheduled Tasks list view
    /// adopted from `crate::scheduled_tasks` into the main dashboard.
    /// The view replaces the dashboard's central panel until
    /// dismissed; it is rendered like a modal so existing focus /
    /// dismiss-overlay machinery routes input to it.
    ScheduledTasks,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ButtonStyle {
    Normal,
    Focused,
    Active,
    Disabled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ButtonViewModel {
    pub text: String,
    pub is_focused: bool,
    pub style: ButtonStyle,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DraftSaveState {
    Saved,
    Saving,
    Unsaved,
    Error,
}

/// Search and filter modes
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SearchMode {
    /// No search active
    None,
    /// Fuzzy search mode
    Fuzzy,
    /// Text search mode
    Text,
}

/// UI display indicators for delivery status
#[derive(Debug, Clone, PartialEq)]
pub enum DeliveryIndicator {
    BranchCreated,
    PrCreated { pr_number: u32, title: String },
    PrMerged { pr_number: u32 },
}

/// Filter options for task list display
#[derive(Debug, Clone, PartialEq)]
pub struct FilterOptions {
    pub status: TaskStatusFilter,
    pub time_range: TimeRangeFilter,
    pub search_query: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TaskStatusFilter {
    All,
    Active,
    Completed,
    Merged,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TimeRangeFilter {
    AllTime,
    Today,
    Week,
    Month,
}

/// Auto-save state for UI display
#[derive(Debug, Clone, PartialEq)]
pub enum AutoSaveState {
    Saved,
    Saving,
    Unsaved,
    Error(String),
}

/// Filter control types for task filtering
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FilterControl {
    Repository,
    Status,
    Creator,
}

impl FilterControl {
    pub fn index(self) -> usize {
        match self {
            FilterControl::Repository => 0,
            FilterControl::Status => 1,
            FilterControl::Creator => 2,
        }
    }
}

/// Filter bar view model containing all state needed for rendering
#[derive(Debug, Clone)]
pub struct FilterBarViewModel {
    pub repository_value: String,
    pub status_value: String,
    pub creator_value: String,
    pub focused_element: Option<FilterControl>,
    pub filter_bar_focused: bool,
}

impl Default for FilterBarViewModel {
    fn default() -> Self {
        Self {
            repository_value: "All".to_string(),
            status_value: "All".to_string(),
            creator_value: "All".to_string(),
            focused_element: None,
            filter_bar_focused: false,
        }
    }
}

/// Theme for filter bar styling
#[derive(Debug, Clone)]
pub struct FilterBarTheme {
    pub border: Color,
    pub border_focused: Color,
    pub text: Color,
    pub muted: Color,
    pub primary: Color,
}

impl Default for FilterBarTheme {
    fn default() -> Self {
        Self {
            border: Color::Blue,
            border_focused: Color::Cyan,
            text: Color::White,
            muted: Color::Gray,
            primary: Color::Blue,
        }
    }
}
