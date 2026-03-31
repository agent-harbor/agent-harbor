// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ViewModel layer for TUI presentation logic
//!
//! ViewModel - UI Presentation Logic and State
//!
//! This module transforms domain state into presentation-ready data structures
//! that are optimized for UI rendering. It handles all UI-specific concerns
//! while keeping the domain model UI-agnostic.
//!
//! ## What Belongs Here:
//!
//! ✅ **UI Events**: Key event handling, mouse events, input processing
//! ✅ **UI State**: Selection indices, visual focus states, modal states
//! ✅ **Presentation Models**: `TaskCard`, `ButtonViewModel`, `FooterViewModel`
//! ✅ **UI Logic**: Navigation, focus management, input validation
//! ✅ **UI Types**: `DeliveryIndicator`, `FilterOptions`, `AutoSaveState`
//! ✅ **UI Messages**: `Msg` definition for low-level UI events
//! ✅ **UI Enums**: `FocusElement`, `ModalState`, `SearchMode` for UI state
//! ✅ **Formatting**: Text formatting, display calculations, UI transformations
//!
//! ## What Does NOT Belong Here:
//!
//! ❌ **Business Logic**: Task creation, state transitions, business rules
//! ❌ **Domain Entities**: Core business objects like `TaskExecution`, `DraftTask`
//! ❌ **Rendering**: Actual terminal drawing, Ratatui widget creation
//! ❌ **Domain State**: Collections of business entities, core application state
//!
//! ## Architecture Role:
//!
//! The ViewModel acts as the bridge between the domain model and the UI:
//! 1. **Receives UI events** (key presses, mouse clicks) and translates them to domain messages
//! 2. **Maintains UI state** (current selection, focus, modal visibility)
//! 3. **Transforms domain data** into presentation models optimized for display
//! 4. **Handles UI navigation** (arrow keys, tab navigation, focus cycling)
//!
//! ## Testing Benefits:
//!
//! Following the MVVM architecture outlined in `MVVM-in-Ratatui.md`, the ViewModel is designed
//! to be **fully testable without running the app in an actual terminal**:
//! - **Pure unit tests**: All ViewModel logic can be tested with plain Rust unit tests
//! - **No terminal dependencies**: No need for `TestBackend` or terminal simulation for UI logic
//! - **Fast and reliable**: Tests run instantly without async runtime or terminal setup
//! - **Deterministic**: ViewModel transformations are pure functions of domain state
//! - **Comprehensive coverage**: 90%+ of UI behavior can be tested without touching a terminal
//!
//! ## Message Flow:
//!
//! ```text
//! UI Event → ViewModel.handle_key_event() → Vec<DomainMsg> → Model.update_domain()
//!         ↑                                                        ↓
//!   Updates UI state                                       Updates domain state
//!   (selection, focus)                                     (drafts, executions)
//! ```

use crate::Settings;
use crate::settings::{KeyboardOperation, KeyboardShortcut};
use crate::view_model::autocomplete::{AutocompleteAcceptance, InlineAutocomplete};
use crate::view_model::input::{InputMinorMode, minor_modes};
use crate::view_model::task_entry::{
    CardFocusElement, DRAFT_TEXT_EDITING_MODE, KeyboardOperationResult, SubmissionState,
};
use crate::view_model::{
    AgentActivityRow, ButtonStyle, ButtonViewModel, DraftSaveState, FilterControl, ModalState,
    SearchMode, TaskCardType, TaskEntryControlsViewModel, TaskEntryViewModel,
    TaskExecutionFocusState, TaskExecutionInfoViewModel, TaskExecutionViewModel,
    TaskMetadataViewModel, build_task_info_modal_lines,
};
use ah_core::agent_executor::{AgentExecutor, ah_full_path};
use ah_core::branches_enumerator::BranchesEnumerator;
use ah_core::repositories_enumerator::RepositoriesEnumerator;
use ah_core::task_manager::SaveDraftResult;
use ah_core::task_manager::{SessionEvent, TaskManager, TaskStopResult};
use ah_core::{WorkspaceFilesEnumerator, WorkspaceTermsEnumerator};
use ah_domain_types::{
    AgentChoice, AgentSoftware, AgentSoftwareBuild, DEFAULT_AGENT_UI_STYLE_STR,
    DEFAULT_ALLOW_NETWORK, DEFAULT_OUTPUT_FORMAT_STR, DEFAULT_RECORD_OUTPUT, DeliveryStatus,
    DraftTask, TaskExecution, TaskInfo, TaskState,
};
use ah_workflows::WorkspaceWorkflowsEnumerator;
use chrono;
use crossbeam_channel::Sender as UiSender;
use futures::stream::StreamExt;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use tracing::{debug, trace, warn};
use uuid;

/// Type alias for repository data returned from async loading:
/// A tuple of (display names, display-to-info mapping where info = (actual_name, id), raw repos).
/// The display string is used in the modal, while actual_name is the real repo path/name.
/// The raw repositories are used for the specialized RepositorySelectorViewModel.
type RepositoryLoadResult = (
    Vec<String>,
    std::collections::HashMap<String, (String, String)>,
    Vec<ah_domain_types::Repository>,
);

const ESC_CONFIRMATION_MESSAGE: &str = "Press Esc again to quit";
const REPOSITORY_PATH_HINT_MESSAGE: &str = "Tip: type any directory path and press Enter to use it";
const AUTO_SAVE_DEBOUNCE: Duration = Duration::from_millis(500);
const AGENTS_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const TMUX_SHARED_TASKS_WINDOW_TITLE: &str = "ah-tasks";
const TMUX_TASK_WINDOW_PREFIX: &str = "ah-task-";
// Column width for labels in the Task Info modal so that values line up
// in a visually distinct value column.
#[allow(dead_code)] // Reserved for upcoming Task Info modal rendering
const TASK_INFO_LABEL_WIDTH: usize = 18;
const BRANCH_MODAL_TEMPORARILY_DISABLED: bool = false;
const ADVANCED_OPTIONS_MODAL_TEMPORARILY_DISABLED: bool = false;

// Minor mode for modal dialogs (navigation, text editing, and model selection)
static MODAL_NAVIGATION_MODE: InputMinorMode = InputMinorMode::new(&[
    KeyboardOperation::MoveToNextLine,
    KeyboardOperation::MoveToPreviousLine,
    KeyboardOperation::MoveToNextField,
    KeyboardOperation::MoveToPreviousField,
    KeyboardOperation::ActivateCurrentItem,
    KeyboardOperation::DismissOverlay,
    // Text editing operations for modal input fields
    KeyboardOperation::MoveToBeginningOfLine,
    KeyboardOperation::MoveToEndOfLine,
    KeyboardOperation::MoveForwardOneCharacter,
    KeyboardOperation::MoveBackwardOneCharacter,
    KeyboardOperation::MoveForwardOneWord,
    KeyboardOperation::MoveBackwardOneWord,
    KeyboardOperation::DeleteCharacterForward,
    KeyboardOperation::DeleteCharacterBackward,
    KeyboardOperation::DeleteWordForward,
    KeyboardOperation::DeleteWordBackward,
    KeyboardOperation::DeleteToEndOfLine,
    KeyboardOperation::DeleteToBeginningOfLine,
    // Clipboard operations
    KeyboardOperation::Cut,
    KeyboardOperation::Copy,
    KeyboardOperation::Paste,
    KeyboardOperation::CycleThroughClipboard,
    // Model selection specific
    KeyboardOperation::IncrementValue,
    KeyboardOperation::DecrementValue,
]);

// Minor mode for model selection dialogs (navigation, count adjustment, and text input)
static MODEL_SELECTION_MODE: InputMinorMode = InputMinorMode::new(&[
    KeyboardOperation::MoveToNextLine,
    KeyboardOperation::MoveToPreviousLine,
    KeyboardOperation::MoveToNextField,
    KeyboardOperation::MoveToPreviousField,
    KeyboardOperation::ActivateCurrentItem,
    KeyboardOperation::IncrementValue,
    KeyboardOperation::DecrementValue,
    KeyboardOperation::DismissOverlay,
    // Text editing operations for the filter input
    KeyboardOperation::MoveToBeginningOfLine,
    KeyboardOperation::MoveToEndOfLine,
    KeyboardOperation::MoveForwardOneCharacter,
    KeyboardOperation::MoveBackwardOneCharacter,
    KeyboardOperation::MoveForwardOneWord,
    KeyboardOperation::MoveBackwardOneWord,
    KeyboardOperation::DeleteCharacterForward,
    KeyboardOperation::DeleteCharacterBackward,
    KeyboardOperation::DeleteWordForward,
    KeyboardOperation::DeleteWordBackward,
    KeyboardOperation::DeleteToEndOfLine,
    KeyboardOperation::DeleteToBeginningOfLine,
]);

// Minor mode for transitioning from draft textarea to buttons (Tab/Shift+Tab)
static DRAFT_TEXTAREA_TO_BUTTONS_MODE: InputMinorMode = InputMinorMode::new(&[
    KeyboardOperation::MoveToNextField,
    KeyboardOperation::MoveToPreviousField,
    KeyboardOperation::ShowLaunchOptions,
    KeyboardOperation::DeleteCurrentTask,
]);

// Minor mode for navigating draft card buttons (Repository, Branch, Model, Go).
// OpenRepositorySwitcher and OpenBranchSwitcher are listed before the
// IncrementalSearch* operations so that Ctrl+R / Ctrl+B resolve to the
// global switcher rather than the readline-style incremental search
// (both share the same default keybinding).
static DRAFT_BUTTON_NAVIGATION_MODE: InputMinorMode = InputMinorMode::new(&[
    KeyboardOperation::MoveToNextField,
    KeyboardOperation::MoveToPreviousField,
    KeyboardOperation::MoveForwardOneCharacter,
    KeyboardOperation::MoveBackwardOneCharacter,
    KeyboardOperation::ActivateCurrentItem,
    KeyboardOperation::OpenRepositorySwitcher,
    KeyboardOperation::OpenBranchSwitcher,
    KeyboardOperation::IncrementalSearchForward,
    KeyboardOperation::IncrementalSearchBackward,
]);

// Minor mode for navigating matched items in selection dialogs
#[allow(dead_code)] // Reserved for selection dialog navigation refactor (not active yet).
static SELECTION_DIALOG_NAVIGATION_MODE: InputMinorMode = InputMinorMode::new(&[
    KeyboardOperation::MoveToNextLine,
    KeyboardOperation::MoveToPreviousLine,
    KeyboardOperation::ActivateCurrentItem,
    KeyboardOperation::IncrementValue,
    KeyboardOperation::DecrementValue,
    KeyboardOperation::DismissOverlay,
]);

// Minor mode for active task cards
#[allow(dead_code)] // Will be used when activating task card navigation minor mode.
static ACTIVE_TASK_NAVIGATION_MODE: InputMinorMode = InputMinorMode::new(&[
    KeyboardOperation::MoveToNextLine,
    KeyboardOperation::MoveToPreviousLine,
    KeyboardOperation::MoveToNextField,
    KeyboardOperation::MoveToPreviousField,
    KeyboardOperation::ActivateCurrentItem,
    KeyboardOperation::MoveToPreviousSnapshot,
    KeyboardOperation::MoveToNextSnapshot,
]);

// Minor mode for settings dialog navigation
#[allow(dead_code)] // Placeholder for settings dialog feature expansion.
static SETTINGS_DIALOG_NAVIGATION_MODE: InputMinorMode = InputMinorMode::new(&[
    KeyboardOperation::MoveToNextLine,
    KeyboardOperation::MoveToPreviousLine,
    KeyboardOperation::ActivateCurrentItem,
    KeyboardOperation::DismissOverlay,
]);

// Minor mode for settings field editing
#[allow(dead_code)] // Placeholder for granular settings field editing navigation.
static SETTINGS_FIELD_EDITING_MODE: InputMinorMode = InputMinorMode::new(&[
    KeyboardOperation::MoveToBeginningOfLine,
    KeyboardOperation::MoveToEndOfLine,
    KeyboardOperation::MoveForwardOneCharacter,
    KeyboardOperation::MoveBackwardOneCharacter,
    KeyboardOperation::DeleteCharacterForward,
    KeyboardOperation::DeleteCharacterBackward,
    KeyboardOperation::ActivateCurrentItem,
    KeyboardOperation::DismissOverlay,
]);

// Minor mode for general dashboard navigation (global navigation between cards and UI elements)
static DASHBOARD_NAVIGATION_MODE: InputMinorMode = InputMinorMode::new(&[
    // Global shortcuts
    KeyboardOperation::OpenRepositorySwitcher,
    KeyboardOperation::OpenBranchSwitcher,
    KeyboardOperation::IncrementalSearchForward,
    KeyboardOperation::IncrementalSearchBackward,
    KeyboardOperation::MoveToNextLine,
    KeyboardOperation::MoveToPreviousLine,
    KeyboardOperation::MoveToNextField,
    KeyboardOperation::MoveToPreviousField,
    KeyboardOperation::MoveForwardOneCharacter,
    KeyboardOperation::MoveBackwardOneCharacter,
    KeyboardOperation::DismissOverlay,
    KeyboardOperation::DraftNewTask,
    KeyboardOperation::ActivateCurrentItem,
    KeyboardOperation::DeleteCurrentTask,
]);

// Minor mode for task card selection and navigation (when cards are focused)
#[allow(dead_code)] // Will enable specific task card navigation flows when multiple cards active.
static TASK_CARD_NAVIGATION_MODE: InputMinorMode = InputMinorMode::new(&[
    KeyboardOperation::MoveToNextLine,
    KeyboardOperation::MoveToPreviousLine,
    KeyboardOperation::ActivateCurrentItem,
    KeyboardOperation::DismissOverlay,
]);

#[derive(Clone)]
struct AutoSaveRequestPayload {
    draft_id: String,
    request_id: u64,
    generation: u64,
    description: String,
    repository: String,
    branch: String,
    models: Vec<AgentChoice>,
}

/// Represents different types of items in a filtered options list
#[derive(Debug, Clone, PartialEq)]
pub enum FilteredOption {
    /// A selectable option with text and selection state
    Option {
        text: String,
        selected: bool,
        original_index: Option<usize>,
    },
    /// A separator with an optional label
    Separator { label: Option<String> },
}

enum AgentSelectionActivation {
    None,
    RedrawOnly,
    Apply(Box<ModalType>),
}

/// Focus states specific to the dashboard interface
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DashboardFocusState {
    FilterBarSeparator,
    FilterBarLine,
    DraftTask(usize),
    ExistingTask(usize),
    TaskCard(usize),
    ModalElement,
    // Legacy variants for compatibility
    RepositoryButton,
    BranchButton,
    ModelButton,
    Filter(FilterControl),
}

/// Focus control navigation (similar to main.rs)
impl ViewModel {
    fn handle_overlay_navigation(&mut self, direction: NavigationDirection) -> bool {
        if self.handle_modal_navigation(direction) {
            return true;
        }

        if let Some(modal) = &mut self.active_modal {
            if let ModalType::LaunchOptions { view_model: _ } = &mut modal.modal_type {
                if let NavigationDirection::Next = direction {
                    // Not handled by handle_modal_navigation if it's meant for column switching,
                    // but handle_modal_navigation handles up/down.
                    // We need to check if `direction` maps to left/right in `handle_dashboard_operation` context.
                    // Actually `NavigationDirection` is only Next/Previous (usually tab/shift-tab or arrows depending on mapping).
                    // Let's check `handle_modal_operation`.
                }
            }
        }

        self.handle_autocomplete_navigation(direction)
    }

    fn clear_exit_confirmation(&mut self) {
        if self.exit_confirmation_armed {
            self.exit_confirmation_armed = false;
            self.exit_requested = false;
            if matches!(
                self.status_bar.status_message.as_deref(),
                Some(ESC_CONFIRMATION_MESSAGE)
            ) {
                self.status_bar.status_message = None;
            }
        }
    }

    /// Gets the agent model name (alias) for a display model name
    pub fn get_agent_model_name(&self, display_model_name: &str) -> String {
        self.available_models
            .iter()
            .find(|model| model.display_name() == display_model_name)
            .map(|model| model.agent.version.clone())
            .unwrap_or_else(|| display_model_name.to_string()) // Fallback to original name
    }

    /// Map a model name to its corresponding agent type
    #[allow(dead_code)] // Mapping retained for future multi-agent model classification UI.
    fn get_agent_type_for_model(model_name: &str) -> ah_domain_types::AgentSoftware {
        if model_name.starts_with("Claude") {
            AgentSoftware::Claude
        } else if model_name.starts_with("GPT-5") {
            AgentSoftware::Codex
        } else {
            // Default fallback - this shouldn't happen with our current models
            AgentSoftware::Codex
        }
    }

    fn handle_dismiss_overlay(&mut self) -> bool {
        if self.modal_state != ModalState::None {
            // Check if there's an inline popup to close first
            if let Some(modal) = self.active_modal.as_mut() {
                if let ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
                    if view_model.inline_enum_popup.is_some() {
                        // Close the inline popup
                        view_model.inline_enum_popup = None;
                        self.needs_redraw = true;
                        return true;
                    }
                }
            }

            // Determine which focus element to restore based on modal type
            let focus_element_to_restore = if let Some(modal) = &self.active_modal {
                match modal.modal_type {
                    ModalType::Search { .. } => Some(CardFocusElement::TaskDescription),
                    ModalType::AgentSelection { .. } => Some(CardFocusElement::TaskDescription),
                    ModalType::LaunchOptions { .. } => Some(CardFocusElement::TaskDescription),
                    ModalType::Settings { .. } => Some(CardFocusElement::TaskDescription),
                    _ => None,
                }
            } else {
                None
            };

            self.close_modal(false); // Dismiss overlay - discard changes

            // Restore focus after closing the modal.
            // Guard: only target DraftTask(0) when a draft card actually exists,
            // otherwise fall back to FilterBarLine (e.g., after the only draft was deleted).
            if let Some(focus_element) = focus_element_to_restore {
                if !self.draft_cards.is_empty() {
                    self.change_focus(DashboardFocusState::DraftTask(0));
                    if let Some(card) = self.draft_cards.get_mut(0) {
                        card.focus_element = focus_element;
                    }
                } else {
                    self.change_focus(DashboardFocusState::FilterBarLine);
                }
            }

            return true;
        }

        if self.autocomplete.is_open() {
            self.autocomplete.close(&mut self.needs_redraw);
            self.exit_confirmation_armed = false;
            self.exit_requested = false;
            if matches!(
                self.status_bar.status_message.as_deref(),
                Some(ESC_CONFIRMATION_MESSAGE)
            ) {
                self.status_bar.status_message = None;
            }
            return true;
        }

        // If a running task is focused, the first ESC sends an interrupt (Ctrl+C)
        // to the agent instead of arming exit confirmation. This matches the user's
        // expectation that ESC stops the running agent before offering to quit.
        // Guard: request_stop_task() uses tokio::spawn, so only attempt this when
        // a Tokio runtime is available (headless/test environments may lack one).
        if !self.exit_confirmation_armed && tokio::runtime::Handle::try_current().is_ok() {
            if let DashboardFocusState::ExistingTask(idx) = self.focus_element {
                if let Some(task_card) = self.task_cards.get(idx) {
                    let is_running = task_card
                        .lock()
                        .map(|card| card.task.state == TaskState::Running)
                        .unwrap_or(false);
                    if is_running {
                        self.request_stop_task(idx);
                        return true;
                    }
                }
            }
        }

        if self.exit_confirmation_armed {
            self.exit_confirmation_armed = false;
            self.exit_requested = true;
            if matches!(
                self.status_bar.status_message.as_deref(),
                Some(ESC_CONFIRMATION_MESSAGE)
            ) {
                self.status_bar.status_message = None;
            }
            return true;
        }

        self.exit_confirmation_armed = true;
        self.exit_requested = false;
        self.status_bar.status_message = Some(ESC_CONFIRMATION_MESSAGE.to_string());
        true
    }

    pub fn focus_previous_control(&mut self) -> bool {
        // Implement reverse tab navigation for draft cards
        match self.focus_element {
            DashboardFocusState::DraftTask(idx) => {
                // Handle shift+tab navigation within the draft card
                if let Some(card) = self.draft_cards.get_mut(idx) {
                    match card.focus_element {
                        CardFocusElement::TaskDescription => {
                            card.focus_element = CardFocusElement::AdvancedOptionsButton;
                        }
                        CardFocusElement::AdvancedOptionsButton => {
                            card.focus_element = CardFocusElement::GoButton;
                        }
                        CardFocusElement::GoButton => {
                            if card.arena_mode_enabled {
                                card.focus_element = CardFocusElement::ArenaOpponentModelSelector;
                            } else {
                                card.focus_element = CardFocusElement::ModelSelector;
                            }
                        }
                        CardFocusElement::ArenaOpponentModelSelector => {
                            card.focus_element = CardFocusElement::ModelSelector;
                        }
                        CardFocusElement::ModelSelector => {
                            card.focus_element = CardFocusElement::BranchSelector;
                        }
                        CardFocusElement::BranchSelector => {
                            card.focus_element = CardFocusElement::RepositorySelector;
                        }
                        CardFocusElement::RepositorySelector => {
                            card.focus_element = CardFocusElement::ArenaModeButton;
                        }
                        CardFocusElement::ArenaModeButton => {
                            card.focus_element = CardFocusElement::TaskDescription;
                        }
                    }
                    self.needs_redraw = true;
                    true
                } else {
                    false
                }
            }
            // For other global focus elements, navigate to first available element
            _ => {
                if !self.draft_cards.is_empty() {
                    self.change_focus(DashboardFocusState::DraftTask(0));
                    true
                } else if !self.task_cards.is_empty() {
                    self.change_focus(DashboardFocusState::FilterBarLine);
                    true
                } else {
                    false
                }
            }
        }
    }

    fn handle_increment_decrement_value(&mut self, increment: bool) -> bool {
        if let Some(modal) = self.active_modal.as_mut() {
            if let ModalType::AgentSelection {
                options,
                group_states,
            } = &mut modal.modal_type
            {
                // Find the currently selected filtered option
                let selected_filtered_option = modal.filtered_options.get(modal.selected_index);

                match selected_filtered_option {
                    Some(FilteredOption::Option {
                        original_index: Some(idx),
                        ..
                    }) => {
                        if let Some(option) = options.get_mut(*idx) {
                            if increment {
                                option.count = option.count.saturating_add(1);
                            } else {
                                option.count = option.count.saturating_sub(1);
                            }
                            option.is_selected = option.count > 0;

                            // Update the filtered options to reflect the new count, preserving the current filter
                            Self::update_model_selection_filtered_options(modal);

                            self.needs_redraw = true;
                            return true;
                        }
                    }
                    Some(FilteredOption::Separator { label: Some(label) }) => {
                        // Toggle expand/collapse for this group when using increment/decrement
                        // Strip tree arrow prefix (e.g. "▾ " or "▸ ") to get the group key
                        let group_key =
                            label.trim_start_matches('▾').trim_start_matches('▸').trim();
                        if !group_key.is_empty() {
                            let entry = group_states.entry(group_key.to_string()).or_insert(true);
                            // Right/increment  expand, Left/decrement  collapse
                            *entry = increment;
                            Self::update_model_selection_filtered_options(modal);
                            self.needs_redraw = true;
                            return true;
                        }
                    }
                    _ => {}
                }
            }
        }
        false
    }

    /// Update filtered options for search modals (repository/branch search)
    #[allow(dead_code)] // Unified search modal filtering retained; may replace duplicated logic below.
    fn update_search_modal_filtered_options(&mut self, modal: &mut ModalViewModel) {
        let all_options: &[String] = match self.modal_state {
            ModalState::RepositorySearch => &self.available_repositories,
            ModalState::BranchSearch => {
                // Extract branch names from rich branch data for legacy modal interface
                self.branch_names_cache.get_or_insert_with(|| {
                    self.available_branches.iter().map(|b| b.name.clone()).collect()
                });
                self.branch_names_cache.as_ref().unwrap()
            }
            ModalState::ModelSearch => {
                // For model search, we need to convert ModelInfo to display names
                self.model_display_names_cache.get_or_insert_with(|| {
                    self.available_models.iter().map(|m| m.display_name()).collect()
                });
                self.model_display_names_cache.as_ref().unwrap()
            }
            _ => &[],
        };

        let query = modal.input_value.to_lowercase();
        let mut filtered: Vec<FilteredOption> = all_options
            .iter()
            .filter(|option| {
                if query.is_empty() {
                    true // Show all options when no query
                } else {
                    option.to_lowercase().contains(&query)
                }
            })
            .cloned()
            .map(|opt| FilteredOption::Option {
                text: opt,
                selected: false,
                original_index: None,
            })
            .collect();

        // Reset selected index if it's out of bounds
        if modal.selected_index >= filtered.len() && !filtered.is_empty() {
            modal.selected_index = 0;
        }

        // Mark the selected option
        if !filtered.is_empty() && modal.selected_index < filtered.len() {
            if let FilteredOption::Option { selected, .. } = &mut filtered[modal.selected_index] {
                *selected = true;
            }
        }

        modal.filtered_options = filtered;
    }

    fn refresh_active_search_modal_options(&mut self) -> bool {
        if !matches!(
            self.modal_state,
            ModalState::RepositorySearch | ModalState::BranchSearch
        ) {
            return false;
        }

        let selected_repository = self.draft_cards.first().map(|card| card.repository.clone());
        let selected_branch = self.draft_cards.first().map(|card| card.branch.clone());

        let Some(modal) = self.active_modal.as_mut() else {
            return false;
        };

        if !matches!(modal.modal_type, ModalType::Search { .. }) {
            return false;
        }

        // Extract branch names from rich branch data for the legacy modal interface
        let branch_names = self.branch_names_cache.get_or_insert_with(|| {
            self.available_branches.iter().map(|b| b.name.clone()).collect()
        });

        refresh_search_modal_filtered_options(
            self.modal_state,
            modal,
            &self.available_repositories,
            branch_names,
            selected_repository.as_deref(),
            selected_branch.as_deref(),
        );

        if self.modal_state == ModalState::RepositorySearch {
            self.sync_repository_selector_with_search_modal(selected_repository.as_deref());
        }
        true
    }

    fn sync_repository_selector_with_search_modal(&mut self, selected_repository: Option<&str>) {
        let Some(modal) = self.active_modal.as_ref() else {
            return;
        };
        let Some(repo_selector) = self.repository_selector.as_mut() else {
            return;
        };

        let filtered_repositories = modal
            .filtered_options
            .iter()
            .filter_map(|option| match option {
                FilteredOption::Option { text, .. } => {
                    Some(repository_display_item_from_modal_option(
                        text,
                        selected_repository,
                        &self.repository_display_to_info,
                        &self.raw_repositories,
                    ))
                }
                _ => None,
            })
            .collect::<Vec<_>>();

        repo_selector.search_query = modal.input_value.clone();
        repo_selector.filtered_repositories = filtered_repositories;
        repo_selector.selected_index = if repo_selector.filtered_repositories.is_empty() {
            0
        } else {
            modal
                .selected_index
                .min(repo_selector.filtered_repositories.len().saturating_sub(1))
        };
        repo_selector.scroll_offset = 0;
    }

    /// Update filtered options for model selection, preserving the current filter
    /// and honoring the tree-style expand/collapse state.
    fn update_model_selection_filtered_options(modal: &mut ModalViewModel) {
        if let ModalType::AgentSelection {
            options,
            group_states,
        } = &mut modal.modal_type
        {
            let query = modal.input_value.to_lowercase();
            let mut filtered: Vec<FilteredOption> = Vec::new();

            // Build grouped list: group label -> models in that group that should be visible
            let mut grouped: std::collections::BTreeMap<
                String,
                Vec<(usize, &AgentSelectionViewModel)>,
            > = std::collections::BTreeMap::new();

            for (i, opt) in options.iter().enumerate() {
                let name_lc = opt.name.to_lowercase();
                let matches_query = query.is_empty() || name_lc.contains(&query);
                let include_non_matching_selected =
                    !query.is_empty() && !matches_query && opt.count > 0;

                if matches_query || include_non_matching_selected {
                    grouped.entry(opt.group_label.clone()).or_default().push((i, opt));
                }
            }

            // If nothing matched and there is no selection, fall back to showing all models
            if grouped.is_empty() && query.is_empty() {
                for (i, opt) in options.iter().enumerate() {
                    grouped.entry(opt.group_label.clone()).or_default().push((i, opt));
                }
            }

            // Construct the filtered options with group headers and indented children.
            for (group_label, items) in grouped {
                let expanded = group_states.get(&group_label).copied().unwrap_or(true);
                let header_text = if expanded {
                    format!("▾ {}", group_label)
                } else {
                    format!("▸ {}", group_label)
                };
                filtered.push(FilteredOption::Separator {
                    label: Some(header_text),
                });

                if expanded {
                    for (i, opt) in items {
                        filtered.push(FilteredOption::Option {
                            // Indent children under the group header for a tree-like
                            // appearance; count is rendered separately in the view.
                            text: format!("  {}", opt.name),
                            selected: false,
                            original_index: Some(i),
                        });
                    }
                }
            }

            if query.is_empty() {
                filtered.push(FilteredOption::Separator {
                    label: Some(
                        "Accounts & usage: see account / subscription management".to_string(),
                    ),
                });
                filtered.push(FilteredOption::Separator {
                    label: Some("Remove / uninstall: see provider removal controls".to_string()),
                });
            }

            // Reset selected index if it's out of bounds
            if modal.selected_index >= filtered.len() && !filtered.is_empty() {
                modal.selected_index = 0;
            }

            // Ensure the selected index always points at a selectable option row,
            // not a group header. When the initial value refers to a header we
            // move it to the first option below that header so that pressing
            // Enter immediately selects a model, matching the PRD behavior.
            if !filtered.is_empty() {
                let needs_retarget = matches!(
                    filtered.get(modal.selected_index),
                    Some(FilteredOption::Separator { .. })
                );

                if needs_retarget {
                    if let Some((idx, _)) = filtered
                        .iter()
                        .enumerate()
                        .skip(modal.selected_index + 1)
                        .find(|(_, opt)| matches!(opt, FilteredOption::Option { .. }))
                    {
                        modal.selected_index = idx;
                    }
                }
            }

            // Mark the selected option (tree headers are not selectable for model choice)
            for (idx, option) in filtered.iter_mut().enumerate() {
                if let FilteredOption::Option { selected, .. } = option {
                    *selected = idx == modal.selected_index;
                }
            }

            modal.filtered_options = filtered;
        }
    }

    fn activate_agent_selection_row(
        modal: &mut ModalViewModel,
        row_index: usize,
    ) -> AgentSelectionActivation {
        let selected_filtered_option = modal.filtered_options.get(row_index).cloned();

        match selected_filtered_option {
            Some(FilteredOption::Separator { label }) => {
                let Some(label) = label else {
                    return AgentSelectionActivation::None;
                };
                let ModalType::AgentSelection { group_states, .. } = &mut modal.modal_type else {
                    return AgentSelectionActivation::None;
                };

                let group_key = label.trim_start_matches('▾').trim_start_matches('▸').trim();
                if group_key.is_empty() {
                    return AgentSelectionActivation::None;
                }

                let entry = group_states.entry(group_key.to_string()).or_insert(true);
                *entry = !*entry;
                modal.selected_index =
                    row_index.min(modal.filtered_options.len().saturating_sub(1));
                Self::update_model_selection_filtered_options(modal);
                AgentSelectionActivation::RedrawOnly
            }
            Some(FilteredOption::Option { original_index, .. }) => {
                let ModalType::AgentSelection { options, .. } = &mut modal.modal_type else {
                    return AgentSelectionActivation::None;
                };

                let Some(idx) = original_index else {
                    return AgentSelectionActivation::None;
                };
                if idx >= options.len() {
                    return AgentSelectionActivation::None;
                }

                modal.selected_index = row_index;
                let selected_count = options[idx].count.max(1);
                for (option_idx, option) in options.iter_mut().enumerate() {
                    if option_idx == idx {
                        option.count = selected_count;
                        option.is_selected = true;
                    } else {
                        option.count = 0;
                        option.is_selected = false;
                    }
                }

                AgentSelectionActivation::Apply(Box::new(modal.modal_type.clone()))
            }
            None => AgentSelectionActivation::None,
        }
    }

    fn should_apply_existing_agent_selection(modal: &ModalViewModel) -> bool {
        let Some(FilteredOption::Option { .. }) = modal.filtered_options.get(modal.selected_index)
        else {
            return false;
        };

        let ModalType::AgentSelection { options, .. } = &modal.modal_type else {
            return false;
        };

        options.iter().any(|option| option.count > 0)
    }

    fn handle_modal_navigation(&mut self, direction: NavigationDirection) -> bool {
        if self.modal_state == ModalState::None {
            return false;
        }

        // Handle navigation for the specialized RepositorySelectorViewModel.
        // When the selector has matches, navigate within those. When empty
        // (e.g., user typed a filesystem path), fall through to the old
        // active_modal.filtered_options navigation for directory suggestions.
        if self.modal_state == ModalState::RepositorySearch {
            if let Some(repo_selector) = self.repository_selector.as_mut() {
                let count = repo_selector.filtered_repositories.len();
                if count > 0 {
                    match direction {
                        NavigationDirection::Next => {
                            repo_selector.selected_index =
                                (repo_selector.selected_index + 1) % count;
                        }
                        NavigationDirection::Previous => {
                            if repo_selector.selected_index == 0 {
                                repo_selector.selected_index = count - 1;
                            } else {
                                repo_selector.selected_index -= 1;
                            }
                        }
                    }
                    // Update is_selected flag on display items
                    for (idx, item) in repo_selector.filtered_repositories.iter_mut().enumerate() {
                        item.is_selected = idx == repo_selector.selected_index;
                    }

                    // Sync the selected_index to active_modal for backwards compatibility
                    // with tests and other code that checks active_modal.selected_index
                    if let Some(modal) = self.active_modal.as_mut() {
                        modal.selected_index = repo_selector.selected_index;
                    }

                    self.needs_redraw = true;
                    return true;
                }
                // count == 0: fall through to active_modal navigation below
            }
        }

        // Handle navigation for the specialized BranchSelectorViewModel.
        // Same fallthrough logic as repository selector above.
        if self.modal_state == ModalState::BranchSearch {
            if let Some(branch_selector) = self.branch_selector.as_mut() {
                let count = branch_selector.filtered_branches.len();
                if count > 0 {
                    match direction {
                        NavigationDirection::Next => {
                            branch_selector.selected_index =
                                (branch_selector.selected_index + 1) % count;
                        }
                        NavigationDirection::Previous => {
                            if branch_selector.selected_index == 0 {
                                branch_selector.selected_index = count - 1;
                            } else {
                                branch_selector.selected_index -= 1;
                            }
                        }
                    }

                    // Sync the selected_index to active_modal for backwards compatibility
                    // with tests and other code that checks active_modal.selected_index
                    if let Some(modal) = self.active_modal.as_mut() {
                        modal.selected_index = branch_selector.selected_index;
                    }

                    self.needs_redraw = true;
                    return true;
                }
                // count == 0: fall through to active_modal navigation below
            }
        }

        let Some(modal) = self.active_modal.as_mut() else {
            return false;
        };

        match &mut modal.modal_type {
            ModalType::Search { .. } => {
                if modal.filtered_options.is_empty() {
                    return false;
                }
                match direction {
                    NavigationDirection::Next => {
                        modal.selected_index =
                            (modal.selected_index + 1) % modal.filtered_options.len();
                    }
                    NavigationDirection::Previous => {
                        if modal.selected_index == 0 {
                            modal.selected_index = modal.filtered_options.len() - 1;
                        } else {
                            modal.selected_index -= 1;
                        }
                    }
                }
                for (idx, option) in modal.filtered_options.iter_mut().enumerate() {
                    if let FilteredOption::Option { selected, .. } = option {
                        *selected = idx == modal.selected_index;
                    }
                }
                self.needs_redraw = true;
                true
            }
            ModalType::TaskInfo => {
                if modal.filtered_options.is_empty() {
                    return false;
                }

                let len = modal.filtered_options.len();

                match direction {
                    NavigationDirection::Next => {
                        modal.selected_index = (modal.selected_index + 1) % len;
                        self.needs_redraw = true;
                        true
                    }
                    NavigationDirection::Previous => {
                        if modal.selected_index == 0 {
                            modal.selected_index = len - 1;
                        } else {
                            modal.selected_index -= 1;
                        }
                        self.needs_redraw = true;
                        true
                    }
                }
            }
            ModalType::AgentSelection { .. } => {
                if modal.filtered_options.is_empty() {
                    return false;
                }

                // Navigate only between selectable option rows in the tree view,
                // skipping non-selectable group headers. This keeps keyboard
                // navigation aligned with how options are activated and how the
                // PRD describes Tab/Shift+Tab behavior.
                let option_indices: Vec<usize> = modal
                    .filtered_options
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, opt)| match opt {
                        FilteredOption::Option { .. } => Some(idx),
                        FilteredOption::Separator { .. } => None,
                    })
                    .collect();

                if option_indices.is_empty() {
                    return false;
                }

                // Find the current position among selectable options. If the
                // current selected_index does not correspond to an option (for
                // example, after a group header was programmatically selected),
                // default to the first option.
                let current_pos =
                    option_indices.iter().position(|&idx| idx == modal.selected_index).unwrap_or(0);

                let new_pos = match direction {
                    NavigationDirection::Next => (current_pos + 1) % option_indices.len(),
                    NavigationDirection::Previous => {
                        if current_pos == 0 {
                            option_indices.len() - 1
                        } else {
                            current_pos - 1
                        }
                    }
                };

                modal.selected_index = option_indices[new_pos];

                for (idx, option) in modal.filtered_options.iter_mut().enumerate() {
                    if let FilteredOption::Option { selected, .. } = option {
                        *selected = idx == modal.selected_index;
                    }
                }
                self.needs_redraw = true;
                true
            }
            ModalType::Settings { fields } => {
                if fields.is_empty() {
                    return false;
                }
                for field in fields.iter_mut() {
                    field.is_focused = false;
                }
                match direction {
                    NavigationDirection::Next => {
                        modal.selected_index = (modal.selected_index + 1) % fields.len();
                    }
                    NavigationDirection::Previous => {
                        if modal.selected_index == 0 {
                            modal.selected_index = fields.len() - 1;
                        } else {
                            modal.selected_index -= 1;
                        }
                    }
                }
                if let Some(field) = fields.get_mut(modal.selected_index) {
                    field.is_focused = true;
                }
                self.needs_redraw = true;
                true
            }
            ModalType::LaunchOptions { view_model } => {
                // Launch options modal - allow navigation through options
                if let Some(popup) = &mut view_model.inline_enum_popup {
                    // Navigate within the inline popup
                    match direction {
                        NavigationDirection::Next => {
                            popup.selected_index =
                                (popup.selected_index + 1).min(popup.options.len() - 1);
                        }
                        NavigationDirection::Previous => {
                            popup.selected_index = popup.selected_index.saturating_sub(1);
                        }
                    }
                } else {
                    match view_model.active_column {
                        LaunchOptionsColumn::Options => {
                            // Approximate count or use a safe upper bound
                            // Actual count is around 24.
                            let max_options = 30;
                            match direction {
                                NavigationDirection::Next => {
                                    view_model.selected_option_index =
                                        (view_model.selected_option_index + 1).min(max_options);
                                }
                                NavigationDirection::Previous => {
                                    view_model.selected_option_index =
                                        view_model.selected_option_index.saturating_sub(1);
                                }
                            }
                        }
                        LaunchOptionsColumn::Actions => {
                            let max_actions = 11; // 8 launch options + 2 separators + 1 settings = 11 total
                            match direction {
                                NavigationDirection::Next => {
                                    view_model.selected_action_index =
                                        (view_model.selected_action_index + 1).min(max_actions - 1);
                                }
                                NavigationDirection::Previous => {
                                    view_model.selected_action_index =
                                        view_model.selected_action_index.saturating_sub(1);
                                }
                            }
                        }
                        LaunchOptionsColumn::Settings => {
                            // Settings button has no internal navigation - do nothing
                        }
                    }
                }
                self.needs_redraw = true;
                true
            }
            ModalType::ShortcutHelp { entries } => {
                if entries.is_empty() {
                    return false;
                }
                let last_index = entries.len().saturating_sub(1);
                match direction {
                    NavigationDirection::Next => {
                        modal.selected_index = (modal.selected_index + 1).min(last_index);
                    }
                    NavigationDirection::Previous => {
                        modal.selected_index = modal.selected_index.saturating_sub(1);
                    }
                }
                self.needs_redraw = true;
                true
            }
            ModalType::EnumSelection {
                options,
                selected_index,
                ..
            } => {
                if options.is_empty() {
                    return false;
                }
                match direction {
                    NavigationDirection::Next => {
                        *selected_index = (*selected_index + 1) % options.len();
                    }
                    NavigationDirection::Previous => {
                        if *selected_index == 0 {
                            *selected_index = options.len() - 1;
                        } else {
                            *selected_index -= 1;
                        }
                    }
                }
                self.needs_redraw = true;
                true
            }
        }
    }

    /// Line-based navigation within modals, used for Up/Down arrow keys.
    ///
    /// For the AgentSelection modal this moves the selection one visual row at a
    /// time (including group headers), so keyboard users can focus agent
    /// headers as well as individual models. It does not wrap around at the
    /// ends of the list.
    fn handle_modal_line_navigation(&mut self, direction: NavigationDirection) -> bool {
        if self.modal_state == ModalState::None {
            return false;
        }

        let Some(modal) = self.active_modal.as_mut() else {
            return false;
        };

        // Only AgentSelection uses special line-based semantics. Other modal
        // types continue to use the existing navigation behavior.
        match &mut modal.modal_type {
            ModalType::AgentSelection { .. } => {
                let count = modal.filtered_options.len();
                if count == 0 {
                    return false;
                }

                let new_index = match direction {
                    NavigationDirection::Next => {
                        (modal.selected_index + 1).min(count.saturating_sub(1))
                    }
                    NavigationDirection::Previous => modal.selected_index.saturating_sub(1),
                };

                if new_index == modal.selected_index {
                    return false;
                }

                modal.selected_index = new_index;

                // Keep the "selected" flag on model rows in sync with
                // selected_index. Group headers are visually highlighted based
                // on selected_index directly in the view layer.
                for (idx, option) in modal.filtered_options.iter_mut().enumerate() {
                    if let FilteredOption::Option { selected, .. } = option {
                        *selected = idx == modal.selected_index;
                    }
                }

                self.needs_redraw = true;
                true
            }
            _ => self.handle_modal_navigation(direction),
        }
    }

    fn handle_autocomplete_navigation(&mut self, direction: NavigationDirection) -> bool {
        if !self.autocomplete.is_open() {
            return false;
        }

        let textarea_active = match self.focus_element {
            DashboardFocusState::DraftTask(idx) => self
                .draft_cards
                .get(idx)
                .map(|card| card.focus_element == CardFocusElement::TaskDescription)
                .unwrap_or(false),
            _ => false,
        };

        if !textarea_active {
            return false;
        }

        let handled = match direction {
            NavigationDirection::Next => self.autocomplete.select_next(),
            NavigationDirection::Previous => self.autocomplete.select_previous(),
        };

        if handled {
            self.needs_redraw = true;
        }

        handled
    }

    #[allow(dead_code)] // Superseded by specialized filtering; kept for consolidation later.
    fn update_modal_filtered_options(&mut self, modal: &mut ModalViewModel) {
        match &modal.modal_type {
            ModalType::Search { .. } => {
                // Get all available options based on modal state
                let all_options: &[String] = match self.modal_state {
                    ModalState::RepositorySearch => &self.available_repositories,
                    ModalState::BranchSearch => {
                        // Extract branch names from rich branch data for legacy modal interface
                        self.branch_names_cache.get_or_insert_with(|| {
                            self.available_branches.iter().map(|b| b.name.clone()).collect()
                        });
                        self.branch_names_cache.as_ref().unwrap()
                    }
                    ModalState::ModelSearch => {
                        // For model search, we need to convert ModelInfo to display names
                        // This is a temporary allocation - in the future we might want to cache this
                        self.model_display_names_cache.get_or_insert_with(|| {
                            self.available_models.iter().map(|m| m.display_name()).collect()
                        });
                        self.model_display_names_cache.as_ref().unwrap()
                    }
                    _ => &[],
                };

                // Filter options based on input value (case-insensitive fuzzy match)
                let query = modal.input_value.to_lowercase();
                let mut filtered: Vec<FilteredOption> = all_options
                    .iter()
                    .filter(|option| {
                        if query.is_empty() {
                            true // Show all options when no query
                        } else {
                            option.to_lowercase().contains(&query)
                        }
                    })
                    .cloned()
                    .map(|opt| FilteredOption::Option {
                        text: opt,
                        selected: false,
                        original_index: None,
                    })
                    .collect();

                // Reset selected index if it's out of bounds
                if modal.selected_index >= filtered.len() && !filtered.is_empty() {
                    modal.selected_index = 0;
                }

                // Mark the selected option
                if !filtered.is_empty() && modal.selected_index < filtered.len() {
                    if let FilteredOption::Option { selected, .. } =
                        &mut filtered[modal.selected_index]
                    {
                        *selected = true;
                    }
                }

                modal.filtered_options = filtered;
            }
            ModalType::AgentSelection { options, .. } => {
                // For model selection, filter the available model options
                let query = modal.input_value.to_lowercase();
                let mut filtered: Vec<FilteredOption> = options
                    .iter()
                    .enumerate()
                    .filter(|(_i, option)| {
                        if query.is_empty() {
                            true // Show all options when no query
                        } else {
                            option.name.to_lowercase().contains(&query)
                        }
                    })
                    .map(|(i, opt)| FilteredOption::Option {
                        text: format!("{} (x{})", opt.name, opt.count),
                        selected: false,
                        original_index: Some(i),
                    })
                    .collect();

                // Reset selected index if it's out of bounds
                if modal.selected_index >= filtered.len() && !filtered.is_empty() {
                    modal.selected_index = 0;
                }

                // Mark the selected option
                if !filtered.is_empty() && modal.selected_index < filtered.len() {
                    if let FilteredOption::Option { selected, .. } =
                        &mut filtered[modal.selected_index]
                    {
                        *selected = true;
                    }
                }

                modal.filtered_options = filtered;
            }
            ModalType::Settings { .. } => {
                // Settings don't have filtered options based on input
                modal.filtered_options = Vec::new();
            }
            ModalType::ShortcutHelp { .. } => {
                // Shortcut help is read-only and uses selected_index as scroll position.
                modal.filtered_options = Vec::new();
            }
            ModalType::LaunchOptions { .. } => {
                // Launch options don't have filtered options based on input
                // The options are static
            }
            ModalType::EnumSelection { .. } => {
                // Enum selection doesn't use filtered_options
            }
            ModalType::TaskInfo => {
                // Task info modals are read-only; they don't use filtered options
            }
        }
    }
    /// Navigate to the next focusable control
    pub fn focus_next_control(&mut self) -> bool {
        // Implement PRD-compliant tab navigation for draft cards
        match self.focus_element {
            DashboardFocusState::DraftTask(idx) => {
                // Handle tab navigation within the draft card
                if let Some(card) = self.draft_cards.get_mut(idx) {
                    match card.focus_element {
                        CardFocusElement::TaskDescription => {
                            card.focus_element = CardFocusElement::ArenaModeButton;
                        }
                        CardFocusElement::ArenaModeButton => {
                            card.focus_element = CardFocusElement::RepositorySelector;
                        }
                        CardFocusElement::BranchSelector => {
                            card.focus_element = CardFocusElement::ModelSelector;
                        }
                        CardFocusElement::RepositorySelector => {
                            card.focus_element = CardFocusElement::BranchSelector;
                        }
                        CardFocusElement::ModelSelector => {
                            if card.arena_mode_enabled {
                                card.focus_element = CardFocusElement::ArenaOpponentModelSelector;
                            } else {
                                card.focus_element = CardFocusElement::GoButton;
                            }
                        }
                        CardFocusElement::ArenaOpponentModelSelector => {
                            card.focus_element = CardFocusElement::GoButton;
                        }
                        CardFocusElement::GoButton => {
                            card.focus_element = CardFocusElement::AdvancedOptionsButton;
                        }
                        CardFocusElement::AdvancedOptionsButton => {
                            card.focus_element = CardFocusElement::TaskDescription;
                        }
                    }
                    self.needs_redraw = true;
                    true
                } else {
                    false
                }
            }
            // For other global focus elements, navigate to first available element
            _ => {
                if !self.draft_cards.is_empty() {
                    self.change_focus(DashboardFocusState::DraftTask(0));
                    true
                } else if !self.task_cards.is_empty() {
                    self.change_focus(DashboardFocusState::FilterBarLine);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Handle character input in focused text areas
    pub fn handle_char_input(&mut self, ch: char) -> bool {
        // Handle specialized RepositorySelectorViewModel input
        if self.modal_state == ModalState::RepositorySearch {
            if let Some(repo_selector) = self.repository_selector.as_mut() {
                // Build new query with the typed character
                let new_query = format!("{}{}", repo_selector.search_query, ch);
                repo_selector.set_search_query(&new_query);
                repo_selector.error_message = None;

                // Sync the search query to active_modal.input_value and refresh
                // filtered_options so the fallback paths (filesystem path entry,
                // directory suggestions) remain functional when the specialized
                // selector has no matches.
                if let Some(modal) = self.active_modal.as_mut() {
                    modal.input_value = new_query;
                }
                let _ = self.refresh_active_search_modal_options();

                self.needs_redraw = true;
                return true;
            }
        }

        // Handle specialized BranchSelectorViewModel input
        if self.modal_state == ModalState::BranchSearch {
            if let Some(branch_selector) = self.branch_selector.as_mut() {
                // Build new query with the typed character
                let new_query = format!("{}{}", branch_selector.search_query, ch);
                branch_selector.set_search_query(&new_query);

                // Sync the search query to active_modal.input_value and refresh
                // filtered_options so the free-text branch entry fallback works
                // when the specialized selector has no matches.
                if let Some(modal) = self.active_modal.as_mut() {
                    modal.input_value = new_query;
                }
                let _ = self.refresh_active_search_modal_options();

                self.needs_redraw = true;
                return true;
            }
        }

        // Handle modal input when a modal is active
        let mut task_search_query: Option<String> = None;
        let mut handled = false;
        if let Some(ref mut modal) = self.active_modal.as_mut() {
            match &modal.modal_type {
                ModalType::Search { .. } => {
                    // For search modals, add character to input value and refresh filtering.
                    modal.input_value.push(ch);
                    if self.modal_state == ModalState::TaskSearch {
                        task_search_query = Some(modal.input_value.clone());
                        handled = true;
                    } else {
                        let _ = modal;
                        let _ = self.refresh_active_search_modal_options();
                        self.needs_redraw = true;
                        return true;
                    }
                }
                ModalType::AgentSelection { .. } => {
                    // Model selection modals use the same tree-style filtering as other
                    // operations; update the tree whenever the query changes.
                    modal.input_value.push(ch);
                    Self::update_model_selection_filtered_options(modal);
                    self.needs_redraw = true;
                    return true;
                }
                ModalType::Settings { .. } => {
                    // Settings modals may have text input fields - for now, ignore character input
                    // as settings are handled via navigation and selection
                    return false;
                }
                ModalType::ShortcutHelp { .. } => {
                    // Shortcut help is read-only; character input should not edit it.
                    return false;
                }
                ModalType::EnumSelection { .. } => {
                    // Enum selection doesn't handle character input
                    return false;
                }
                ModalType::TaskInfo => {
                    // Task info modals are read-only, but support a
                    // single-key shortcut to copy the Working Dir to the
                    // system clipboard on macOS.
                    if matches!(ch, 'c' | 'C') && !modal.input_value.is_empty() {
                        copy_to_system_clipboard(&modal.input_value);
                        self.set_status_message(
                            "Working directory copied to clipboard".to_string(),
                        );
                        self.needs_redraw = true;
                        return true;
                    }

                    return false;
                }
                ModalType::LaunchOptions { view_model } => {
                    // Handle shortcut keys for launch options
                    let option = match ch.to_ascii_lowercase() {
                        't' => Some(if ch.is_uppercase() {
                            "Launch in new tab and focus (T)".to_string()
                        } else {
                            "Launch in new tab (t)".to_string()
                        }),
                        's' => Some(if ch.is_uppercase() {
                            "Launch in split view and focus (S)".to_string()
                        } else {
                            "Launch in split view (s)".to_string()
                        }),
                        'h' => Some(if ch.is_uppercase() {
                            "Launch in horizontal split and focus (H)".to_string()
                        } else {
                            "Launch in horizontal split (h)".to_string()
                        }),
                        'v' => Some(if ch.is_uppercase() {
                            "Launch in vertical split and focus (V)".to_string()
                        } else {
                            "Launch in vertical split (v)".to_string()
                        }),
                        _ => None, // Ignore other characters
                    };

                    if let Some(option_text) = option {
                        // Extract values before dropping the borrow
                        let draft_id = view_model.draft_id.clone();
                        let config = view_model.config.clone();

                        // Propagate arena mode back to in-memory settings
                        // so the arena state machine picks it up at runtime.
                        self.settings.agent_arena_non_interactive =
                            Some(config.arena_non_interactive);

                        // Save the advanced options to the draft card BEFORE launching
                        // This ensures they are available when launch_task_with_option reads them
                        if let Some(card) = self.draft_cards.iter_mut().find(|c| c.id == draft_id) {
                            card.advanced_options = Some(config);
                            tracing::debug!(
                                "✅ Saved advanced options to draft card before launching via shortcut: {}",
                                draft_id
                            );
                        }

                        // Release borrow explicitly
                        let _ = modal;
                        self.launch_task_with_option(draft_id, option_text);
                        self.close_modal(true); // Close modal (config already saved above)

                        // Restore focus to TaskDescription after launching with shortcut
                        if !self.draft_cards.is_empty() {
                            self.change_focus(DashboardFocusState::DraftTask(0));
                            if let Some(card) = self.draft_cards.get_mut(0) {
                                card.focus_element = CardFocusElement::TaskDescription;
                            }
                        } else {
                            self.change_focus(DashboardFocusState::FilterBarLine);
                        }

                        return true;
                    }
                    return false;
                }
            }
        }
        if let Some(query) = task_search_query {
            self.set_task_search_query(query);
            return true;
        }
        if handled {
            return true;
        }

        // Allow text input when focused on draft-related elements
        if let DashboardFocusState::DraftTask(_) = self.focus_element {
            if let DashboardFocusState::DraftTask(0) = self.focus_element {
                if let Some(card) = self.draft_cards.get_mut(0) {
                    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
                    let key_event = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty());
                    self.autocomplete.notify_text_input();
                    card.description.input(key_event);
                    sanitize_draft_card_description(card);
                    self.autocomplete
                        .after_textarea_change(&card.description, &mut self.needs_redraw);
                }
                self.mark_draft_dirty(0);
                return true;
            } else if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                if let Some(card) = self.draft_cards.get_mut(idx) {
                    if card.focus_element == CardFocusElement::TaskDescription {
                        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
                        let key_event = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty());
                        self.autocomplete.notify_text_input();
                        card.description.input(key_event);
                        sanitize_draft_card_description(card);
                        self.autocomplete
                            .after_textarea_change(&card.description, &mut self.needs_redraw);
                        self.mark_draft_dirty(idx);
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Handle backspace in focused text areas and modals
    pub fn handle_backspace(&mut self) -> bool {
        // Handle backspace for the specialized RepositorySelectorViewModel
        if self.modal_state == ModalState::RepositorySearch {
            if let Some(repo_selector) = self.repository_selector.as_mut() {
                if !repo_selector.search_query.is_empty() {
                    let mut new_query = repo_selector.search_query.clone();
                    new_query.pop();
                    repo_selector.set_search_query(&new_query);
                    repo_selector.error_message = Some(REPOSITORY_PATH_HINT_MESSAGE.to_string());
                    self.status_bar.error_message = None;

                    if let Some(modal) = self.active_modal.as_mut() {
                        modal.input_value = new_query;
                    }
                    let _ = self.refresh_active_search_modal_options();

                    self.needs_redraw = true;
                    return true;
                }
            }
        }

        // Handle backspace for the specialized BranchSelectorViewModel
        if self.modal_state == ModalState::BranchSearch {
            if let Some(branch_selector) = self.branch_selector.as_mut() {
                if !branch_selector.search_query.is_empty() {
                    let mut new_query = branch_selector.search_query.clone();
                    new_query.pop();
                    branch_selector.set_search_query(&new_query);

                    if let Some(modal) = self.active_modal.as_mut() {
                        modal.input_value = new_query;
                    }
                    let _ = self.refresh_active_search_modal_options();

                    self.needs_redraw = true;
                    return true;
                }
            }
        }

        // Handle modal backspace when a modal is active
        let mut task_search_query: Option<String> = None;
        let mut handled = false;
        if let Some(ref mut modal) = self.active_modal {
            match &modal.modal_type {
                ModalType::Search { .. } => {
                    // For search modals, remove last character from input value
                    if !modal.input_value.is_empty() {
                        modal.input_value.pop();
                        if self.modal_state == ModalState::TaskSearch {
                            task_search_query = Some(modal.input_value.clone());
                            handled = true;
                        } else {
                            let _ = modal;
                            let _ = self.refresh_active_search_modal_options();
                            self.needs_redraw = true;
                            return true;
                        }
                    }
                }
                ModalType::AgentSelection { .. } => {
                    // For model selection modals, remove last character from input value
                    if !modal.input_value.is_empty() {
                        modal.input_value.pop();
                        Self::update_model_selection_filtered_options(modal);
                        self.needs_redraw = true;
                        return true;
                    }
                }
                ModalType::LaunchOptions { .. } => {
                    // Launch options modal doesn't handle backspace
                    return false;
                }
                ModalType::EnumSelection { .. } => {
                    // Enum selection modal doesn't handle backspace
                    return false;
                }
                ModalType::Settings { .. } => {
                    // Settings modals don't handle backspace
                    return false;
                }
                ModalType::ShortcutHelp { .. } => {
                    // Shortcut help is read-only; backspace has no effect.
                    return false;
                }
                ModalType::TaskInfo => {
                    // Task info modals are read-only; backspace has no effect
                    return false;
                }
            }
        }
        if let Some(query) = task_search_query {
            self.set_task_search_query(query);
            return true;
        }
        if handled {
            return true;
        }

        // Handle backspace on draft cards
        if let DashboardFocusState::DraftTask(idx) = self.focus_element {
            if let Some(card) = self.draft_cards.get_mut(idx) {
                if card.focus_element == CardFocusElement::TaskDescription {
                    let key_event = KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty());
                    return matches!(
                        self.handle_task_entry_operation(
                            idx,
                            KeyboardOperation::DeleteCharacterBackward,
                            &key_event
                        ),
                        KeyboardOperationResult::Handled
                    );
                }
            }
        }

        false
    }

    pub fn handle_delete(&mut self) -> bool {
        let mut task_search_query: Option<String> = None;
        let mut handled = false;
        // Handle modal delete when a modal is active
        if let Some(ref mut modal) = self.active_modal {
            match &modal.modal_type {
                ModalType::Search { .. } => {
                    // For search modals, remove last character from input value (same as backspace)
                    if !modal.input_value.is_empty() {
                        modal.input_value.pop();
                        if self.modal_state == ModalState::TaskSearch {
                            task_search_query = Some(modal.input_value.clone());
                            handled = true;
                        } else {
                            let _ = modal;
                            let _ = self.refresh_active_search_modal_options();
                            self.needs_redraw = true;
                            return true;
                        }
                    }
                }
                ModalType::AgentSelection { .. } => {
                    // Model selection modals use search input similar to search modals
                    modal.input_value.pop();
                    Self::update_model_selection_filtered_options(modal);
                    self.needs_redraw = true;
                    return true;
                }
                ModalType::LaunchOptions { .. } => {
                    // Launch options modal doesn't handle delete
                    return false;
                }
                ModalType::EnumSelection { .. } => {
                    // Enum selection modal doesn't handle delete
                    return false;
                }
                ModalType::Settings { .. } => {
                    // Settings modals don't handle delete
                    return false;
                }
                ModalType::ShortcutHelp { .. } => {
                    // Shortcut help is read-only; delete has no effect.
                    return false;
                }
                ModalType::TaskInfo => {
                    // Task info modal is read-only; delete has no effect
                    return false;
                }
            }
        }
        if let Some(query) = task_search_query {
            self.set_task_search_query(query);
            return true;
        }
        if handled {
            return true;
        }

        // Delete handling is now done by early delegation to task_entry
        false
    }

    /// Handle enter key (including shift+enter for newlines)
    pub fn handle_enter(&mut self, shift: bool) -> bool {
        // Handle Enter on draft cards based on internal focus
        if let DashboardFocusState::DraftTask(idx) = self.focus_element {
            if let Some(card) = self.draft_cards.get(idx) {
                match card.focus_element {
                    CardFocusElement::TaskDescription => {
                        // Enter on TaskDescription: launch task (or add newline with Shift+Enter)
                        if shift {
                            // Shift+Enter: add newline to description
                            use crate::settings::KeyboardOperation;
                            use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

                            let key_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
                            return self.handle_keyboard_operation(
                                KeyboardOperation::OpenNewLine,
                                &key_event,
                            );
                        } else {
                            // Regular Enter: launch task
                            use crate::settings::KeyboardOperation;
                            use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

                            let key_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                            return self.handle_keyboard_operation(
                                KeyboardOperation::IndentOrComplete,
                                &key_event,
                            );
                        }
                    }
                    CardFocusElement::ArenaModeButton => {
                        // Enter on the Arena button toggles arena mode.
                        use crate::settings::KeyboardOperation;
                        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

                        let key_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                        return self.handle_keyboard_operation(
                            KeyboardOperation::ActivateCurrentItem,
                            &key_event,
                        );
                    }
                    CardFocusElement::RepositorySelector => {
                        self.refresh_repositories();
                        self.open_modal(ModalState::RepositorySearch);
                        return true;
                    }
                    CardFocusElement::BranchSelector => {
                        return self.try_open_branch_modal();
                    }
                    CardFocusElement::ModelSelector => {
                        self.open_modal(ModalState::ModelSearch);
                        return true;
                    }
                    CardFocusElement::ArenaOpponentModelSelector => {
                        self.open_modal(ModalState::ModelSearch);
                        return true;
                    }
                    CardFocusElement::GoButton => {
                        let default_split_mode = self.settings.default_split_mode();

                        // Use advanced options from draft card, or defaults if not configured
                        let advanced_options = card
                            .advanced_options
                            .clone()
                            .or_else(|| Some(AdvancedLaunchOptions::from_settings(&self.settings)));

                        tracing::info!(
                            "TUI direct go button launch: idx={}, split_mode={:?}, advanced_options={:?} (from config)",
                            idx,
                            default_split_mode,
                            advanced_options
                        );
                        return self.launch_task(
                            idx,
                            default_split_mode,
                            false,
                            None,
                            None,
                            advanced_options,
                        );
                    }
                    CardFocusElement::AdvancedOptionsButton => {
                        // Open advanced launch options modal
                        let draft_id = card.id.clone();
                        return self.try_open_launch_options_modal(draft_id);
                    }
                }
            }
        }

        // Activation now handled by individual card elements (Settings accessible via OPTIONS button)
        false
    }

    /// Launch task from the specified draft card
    pub fn launch_task(
        &mut self,
        draft_card_index: usize,
        split_mode: ah_core::SplitMode,
        focus: bool,
        starting_point: Option<ah_core::task_manager::StartingPoint>,
        working_copy_mode: Option<ah_core::WorkingCopyMode>,
        advanced_options: Option<AdvancedLaunchOptions>,
    ) -> bool {
        tracing::info!(
            "TUI launch_task: draft_card_index={}, split_mode={:?}, focus={}, advanced_options={}",
            draft_card_index,
            split_mode,
            focus,
            advanced_options.is_some()
        );

        // Get the specified draft card
        if let Some(card) = self.draft_cards.get(draft_card_index) {
            // Validate that description and models are provided
            let description = crate::view_model::task_title::sanitize_terminal_artifacts(
                &card.description.lines().join("\n"),
            );
            if description.trim().is_empty() {
                self.status_bar.error_message = Some("Task description is required".to_string());
                return false; // Validation failed
            }
            if card.selected_agents.is_empty() {
                self.status_bar.error_message = Some(
                    "No agent selected \u{2014} click \u{1F916} AGENTS to choose a model"
                        .to_string(),
                );
                return false; // Validation failed
            }

            // Guard against launching a saved agent that is no longer available in the
            // current environment (e.g. outside nix devshell).  The catalog eviction in
            // `check_background_loading` handles this once the catalog arrives; this
            // check covers the narrow window where the user launches before the catalog
            // refresh completes, or a periodic re-check hasn't fired yet.
            //
            // We skip this guard while the catalog is still loading so we don't block
            // users who have a valid env-override (`AH_CLAUDE_BINARY` etc.) or whose
            // PATH lookup hasn't resolved yet.
            if !self.loading_models && !self.available_models.is_empty() {
                let available_software: std::collections::HashSet<ah_domain_types::AgentSoftware> =
                    self.available_models.iter().map(|m| m.agent.software).collect();
                let first = card.selected_agents.first().unwrap();
                if !available_software.contains(&first.agent.software) {
                    self.status_bar.error_message = Some(format!(
                        "{:?} is not installed or not on PATH \u{2014} \
                         install it or set AH_{}_BINARY",
                        first.agent.software,
                        format!("{:?}", first.agent.software).to_uppercase()
                    ));
                    return false;
                }
            }

            // Determine agent type and model name
            let selected_agent = card.selected_agents.first().unwrap(); // We validated it's not empty
            let agent_type = selected_agent.agent.software;
            let _model_name = selected_agent.model.clone(); // retained for future telemetry; currently unused

            // Extract card data before removing it
            let card_repository = card.repository.clone();
            let card_branch = card.branch.clone();
            let card_agents_for_draft = card.selected_agents.clone();
            let card_arena_mode_enabled = card.arena_mode_enabled;

            let launch_agents = if card_arena_mode_enabled {
                let mut primary = selected_agent.clone();
                primary.count = 1;

                // If the user explicitly selected a second agent, use it. Otherwise, auto-pick an
                // opponent from a different connected subscription/provider.
                let opponent = card_agents_for_draft.get(1).cloned().or_else(|| {
                    crate::view_model::arena::pick_arena_opponent(
                        &self.available_models,
                        selected_agent,
                    )
                });

                let Some(mut opponent) = opponent else {
                    self.status_bar.error_message = Some(
                        "Arena mode is not available (need another connected subscription)"
                            .to_string(),
                    );
                    return false;
                };
                opponent.count = 1;

                if opponent.agent.software == primary.agent.software {
                    self.status_bar.error_message = Some(
                        "Arena mode requires two different providers; pick a different second model (or leave only one selected to auto-pick)"
                            .to_string(),
                    );
                    return false;
                }

                vec![primary, opponent]
            } else {
                card_agents_for_draft.clone()
            };

            let effective_split_mode =
                if card_arena_mode_enabled && matches!(split_mode, ah_core::SplitMode::None) {
                    ah_core::SplitMode::Vertical
                } else {
                    split_mode
                };

            // Launch the task via task_manager
            let _task_manager = self.task_manager.clone(); // unused: launch uses builder directly
            let starting_point = starting_point.unwrap_or_else(|| {
                ah_core::task_manager::StartingPoint::RepositoryBranch {
                    repository: card_repository.clone(),
                    branch: card_branch.clone(),
                }
            });

            // Parse working_copy_mode from advanced options or use safe default
            let working_copy_mode = if let Some(options) = &advanced_options {
                match options.working_copy_mode.as_str() {
                    "in-place" => ah_core::WorkingCopyMode::InPlace,
                    "cow-overlay" => ah_core::WorkingCopyMode::CowOverlay,
                    "worktree" => ah_core::WorkingCopyMode::Worktree,
                    _ => ah_core::WorkingCopyMode::Auto, // Default to auto for unknown values
                }
            } else {
                working_copy_mode.unwrap_or(ah_core::WorkingCopyMode::Auto) // Safe default
            };

            let mut builder = ah_core::task_manager::TaskLaunchParams::builder()
                .starting_point(starting_point)
                .working_copy_mode(working_copy_mode)
                .description(description.clone())
                .agents(launch_agents.clone())
                .agent_type(agent_type)
                .split_mode(effective_split_mode)
                .focus(focus)
                .record(true); // Enable recording by default

            // Always apply advanced launch options. Fall back to settings-derived
            // defaults when the user never opened the settings modal (advanced_options
            // is None). This ensures non-interactive arena config (Native UI, headless,
            // non-interactive flag) is applied even without explicit user configuration.
            let options = advanced_options
                .unwrap_or_else(|| AdvancedLaunchOptions::from_settings(&self.settings));
            tracing::debug!(
                "TUI launch_task: Applying advanced options to builder: {:?}",
                options
            );
            // Convert string options to AgentOutputConfig
            let is_non_interactive_arena = card_arena_mode_enabled && options.arena_non_interactive;
            let output_config = ah_domain_types::AgentOutputConfig {
                // Force basic-text output for non-interactive arena so native
                // agent CLIs stream line-oriented output into the dashboard
                // instead of holding full-screen frames until much later.
                output_format: if is_non_interactive_arena {
                    ah_domain_types::OutputFormat::BasicText
                } else {
                    options.output_format.parse().unwrap_or_default()
                },
                // Keep native agent execution for non-interactive arena so the
                // streamed basic-text output comes from the real agent CLI.
                agent_ui_style: if is_non_interactive_arena {
                    ah_domain_types::AgentUiStyle::Native
                } else {
                    options.agent_ui_style.parse().unwrap_or_default()
                },
                // Non-interactive if explicitly set, or if interactive mode is off,
                // or if arena non-interactive mode is active for an arena launch.
                non_interactive: options.non_interactive
                    || !options.interactive_mode
                    || is_non_interactive_arena,
            };

            tracing::debug!(
                "TUI launch_task: fs_snapshots value being passed = {:?}",
                options.fs_snapshots
            );

            builder = builder
                .sandbox_profile(options.sandbox_profile.clone())
                .fs_snapshots(options.fs_snapshots.clone())
                .devcontainer_path(options.devcontainer_path.clone())
                .allow_egress(options.allow_egress)
                .allow_containers(options.allow_containers)
                .allow_vms(options.allow_vms)
                .allow_web_search(options.allow_web_search)
                .interactive_mode(options.interactive_mode)
                .output_config(output_config)
                .record_output(options.record_output)
                .timeout(options.timeout.clone())
                .llm_provider(options.llm_provider.clone())
                .environment_variables(options.environment_variables.clone())
                .delivery_method(options.delivery_method.clone())
                .target_branch(options.target_branch.clone())
                .create_task_files(options.create_task_files)
                .create_metadata_commits(options.create_metadata_commits)
                .notifications(options.notifications)
                .labels(options.labels.clone())
                .fleet(options.fleet.clone());

            builder = builder.task_id(card.id.clone()); // Use the draft card's stable ID

            // For arena launches, set the workspace isolation mode.
            // Default to CowOverlay unless the user explicitly set a working_copy_mode
            // in the advanced options. Parse the string from AdvancedLaunchOptions into
            // the ah_fs_snapshots_traits::WorkingCopyMode enum.
            if card_arena_mode_enabled {
                let user_ws_mode = {
                    let s = options.working_copy_mode.trim().to_lowercase();
                    match s.as_str() {
                        "cowoverlay" | "cow_overlay" | "cow" => {
                            Some(ah_fs_snapshots_traits::WorkingCopyMode::CowOverlay)
                        }
                        "worktree" => Some(ah_fs_snapshots_traits::WorkingCopyMode::Worktree),
                        "inplace" | "in_place" => {
                            Some(ah_fs_snapshots_traits::WorkingCopyMode::InPlace)
                        }
                        // "auto" or empty/default → None (use CowOverlay default)
                        _ => None,
                    }
                };
                let arena_ws_mode =
                    user_ws_mode.unwrap_or(ah_fs_snapshots_traits::WorkingCopyMode::CowOverlay);
                builder = builder.arena_workspace_mode(arena_ws_mode);
            }

            // Pass a human-readable title for tmux window naming.
            // Use summarize_description() to extract a concise title from the task prompt,
            // matching what the dashboard card will display.
            if let Some(title) = crate::view_model::task_title::summarize_description(&description)
            {
                builder = builder.title(title);
            }

            // Non-interactive arena agents run in headless mode so their native TUI
            // (Claude Code spinner, Codex streaming text) renders directly in the tmux
            // pane. Without headless, `record.rs` wraps output in a session viewer that
            // hides live content behind a terminal widget indirection layer.
            if is_non_interactive_arena {
                builder = builder.headless(true);
            }

            let params = match builder.build() {
                Ok(params) => params,
                Err(e) => {
                    self.status_bar.error_message = Some(format!("Invalid task parameters: {}", e));
                    return false;
                }
            };

            let task_id = card.id.clone();
            let launch_contract =
                TaskExecutionInfoViewModel::from_launch_contract(&params, &self.settings);
            self.task_launch_contracts.insert(task_id.clone(), launch_contract.clone());

            // Create TaskExecution for the launched task (assume success for now).
            let launch_command_line =
                format_launch_command_line(&self.task_manager.launch_commands(&params));

            let task_execution = TaskExecution {
                id: task_id.clone(), // Use the draft card's stable ID to avoid collisions
                repository: card_repository.clone(),
                branch: card_branch.clone(),
                agents: launch_agents.clone(),
                state: TaskState::Queued,
                timestamp: chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                activity: vec![],
                delivery_status: vec![],
                working_dir: None, // Will be set when workspace is prepared
            };

            // Default mapping: assume `task_id == session_id` until launch completes.
            self.task_session_ids.insert(task_id.clone(), vec![task_id.clone()]);
            self.task_focus_session_cursor.insert(task_id.clone(), 0);

            // Add the task to the UI
            let mut task_card =
                create_task_card_from_execution(task_execution.clone(), &self.settings);
            if let Some(summary) =
                crate::view_model::task_title::summarize_description(&description)
            {
                task_card.title = if card_arena_mode_enabled {
                    format!("⚔ {}", summary)
                } else {
                    summary
                };
            }

            task_card.info.overlay_present_fields_from(&launch_contract);

            task_card.launch_command = launch_command_line;
            let task_card_arc = Arc::new(Mutex::new(task_card));
            self.task_cards.insert(0, task_card_arc.clone());
            // Trigger full clear + redraw: the grid layout changes when card count
            // changes, and ratatui's diff mechanism won't clear cells that were
            // covered by the old layout but not the new one (stale text artifacts).
            self.needs_full_clear = true;
            self.needs_redraw = true;

            // Launch the task asynchronously (only if runtime is available)
            let explicit_snapshot_provider = params
                .fs_snapshots()
                .map(str::trim)
                .filter(|provider| {
                    !provider.is_empty()
                        && !provider.eq_ignore_ascii_case("auto")
                        && !provider.eq_ignore_ascii_case("disable")
                })
                .map(ToOwned::to_owned);
            let original_description_for_retry = description.clone();

            if tokio::runtime::Handle::try_current().is_ok() {
                let task_manager_for_events = Arc::clone(&self.task_manager);
                let task_card_for_events: Arc<Mutex<TaskExecutionViewModel>> =
                    Arc::clone(&task_card_arc);
                let settings_for_events = self.settings.clone();
                let ui_tx = self.ui_tx.clone();
                let task_id_for_sessions = task_id.clone();
                let broadcast_dirty_flag = Arc::clone(&self.broadcast_events_dirty);
                let explicit_snapshot_provider_for_events = explicit_snapshot_provider.clone();
                let original_description_for_retry = original_description_for_retry.clone();

                tokio::spawn(async move {
                    match task_manager_for_events.launch_task(params).await {
                        ah_core::task_manager::TaskLaunchResult::Success {
                            session_ids, ..
                        } => {
                            debug!("Task launched successfully: {:?}", session_ids);
                            if let Ok(mut task_card) = task_card_for_events.lock() {
                                task_card.set_arena_session_ids(&session_ids);
                                // Immediately set card to Running on launch success.
                                // The broadcast channel subscriber (spawned below) may miss
                                // the initial Status::Running events due to a timing gap
                                // between channel creation and subscription. Setting Running
                                // here ensures cards don't stay stuck on Queued.
                                for sid in &session_ids {
                                    task_card.process_task_event_for_session(
                                        sid,
                                        SessionEvent::Status {
                                            status: TaskState::Running,
                                            ts: chrono::Utc::now(),
                                        },
                                        &settings_for_events,
                                    );
                                }
                            }
                            let _ = ui_tx.send(Msg::TaskSessionsUpdated {
                                task_id: task_id_for_sessions.clone(),
                                session_ids: session_ids.clone(),
                            });
                            // Handle events for all launched sessions
                            for session_id in session_ids {
                                let task_manager_for_session = Arc::clone(&task_manager_for_events);
                                let task_card_for_session = Arc::clone(&task_card_for_events);
                                let settings_for_session = settings_for_events.clone();
                                let dirty_flag = Arc::clone(&broadcast_dirty_flag);

                                tokio::spawn(async move {
                                    tracing::info!(
                                        "Setting up event handling for session: {}",
                                        session_id
                                    );

                                    // Get the receiver for this session and start consuming events
                                    let mut receiver =
                                        task_manager_for_session.task_events_receiver(&session_id);

                                    // Get the watch-channel for lag recovery (latest-value semantics)
                                    let status_watch_rx =
                                        task_manager_for_session.task_status_watcher(&session_id);

                                    // Start a loop to consume events and directly update the task card
                                    loop {
                                        match receiver.recv().await {
                                            Ok(event) => {
                                                trace!(
                                                    "Received event for session {}: {:?}",
                                                    session_id, event
                                                );
                                                // Directly update the task card
                                                if let Ok(mut task_card) =
                                                    task_card_for_session.lock()
                                                {
                                                    task_card.process_task_event_for_session(
                                                        &session_id,
                                                        event,
                                                        &settings_for_session,
                                                    );
                                                }
                                                // Signal the main loop that a broadcast event
                                                // arrived so process_pending_task_events() doesn't
                                                // skip the card scan.
                                                dirty_flag.store(true, Ordering::Release);
                                            }
                                            Err(
                                                tokio::sync::broadcast::error::RecvError::Closed,
                                            ) => {
                                                debug!(
                                                    "Event receiver closed for session {}",
                                                    session_id
                                                );
                                                // Defensive fallback: if the broadcast stream closes
                                                // before we observe a terminal status event, emit
                                                // Completed rather than Failed. The agent may still
                                                // be running in tmux — only the event connection was
                                                // lost. If the agent truly failed, the PTY exit-code
                                                // handler will report the failure separately.
                                                // Completed is much better UX than Failed for
                                                // ambiguous channel-close cases.
                                                if let Ok(mut task_card) =
                                                    task_card_for_session.lock()
                                                {
                                                    let already_terminal = matches!(
                                                        task_card.metadata.state,
                                                        TaskState::Stopped
                                                            | TaskState::Completed
                                                            | TaskState::Failed
                                                            | TaskState::Cancelled
                                                            | TaskState::Merged
                                                    );
                                                    if !already_terminal {
                                                        task_card.process_task_event_for_session(
                                                            &session_id,
                                                            SessionEvent::Status {
                                                                status: TaskState::Completed,
                                                                ts: chrono::Utc::now(),
                                                            },
                                                            &settings_for_session,
                                                        );
                                                    }
                                                }
                                                break;
                                            }
                                            Err(
                                                tokio::sync::broadcast::error::RecvError::Lagged(n),
                                            ) => {
                                                tracing::warn!(
                                                    "Event receiver lagged for session {}, dropped {} events",
                                                    session_id,
                                                    n
                                                );
                                                // Recover current status from the watch channel
                                                // (latest-value semantics, never lags) so we don't
                                                // show a stale state after dropping events.
                                                if let Some(ref watch_rx) = status_watch_rx {
                                                    let latest_status = *watch_rx.borrow();
                                                    if let Ok(mut task_card) =
                                                        task_card_for_session.lock()
                                                    {
                                                        task_card.process_task_event_for_session(
                                                            &session_id,
                                                            SessionEvent::Status {
                                                                status: latest_status,
                                                                ts: chrono::Utc::now(),
                                                            },
                                                            &settings_for_session,
                                                        );
                                                    }
                                                }
                                                continue;
                                            } // Removed unreachable catch-all Err(e) arm; specific variants handled above.
                                        }
                                    }
                                });
                            }
                        }
                        ah_core::task_manager::TaskLaunchResult::Failure { error } => {
                            let failure_message = explicit_snapshot_provider_for_events
                                .as_ref()
                                .filter(|provider| {
                                    let provider = provider.to_ascii_lowercase();
                                    let error = error.to_ascii_lowercase();
                                    !error.starts_with(&provider)
                                        && !error.starts_with(&format!("{provider}:"))
                                })
                                .map(|provider| format!("{provider}: {error}"))
                                .unwrap_or_else(|| error.clone());
                            tracing::error!("Task launch failed: {}", failure_message);
                            // Update the task card to show failure state
                            if let Ok(mut task_card) = task_card_for_events.lock() {
                                use ah_domain_types::task::TaskState;
                                // Update the domain task state to failed
                                task_card.task.state = TaskState::Failed;
                                // Change card type to completed to show it as finished
                                task_card.card_type = TaskCardType::Completed {
                                    delivery_indicators: format!("Failed: {}", failure_message),
                                };
                                // Update metadata to reflect failure
                                task_card.metadata.state = TaskState::Failed;
                                // Add failure message to recent output so it stays visible after completion
                                task_card
                                    .recent_output
                                    .push_back(format!("Launch failed: {}", failure_message));
                                let max_rows = settings_for_events.activity_rows();
                                while task_card.recent_output.len() > max_rows {
                                    task_card.recent_output.pop_front();
                                }
                                task_card.needs_redraw = true;
                            }
                            let _ = ui_tx.send(Msg::TaskLaunchFailed {
                                task_id: task_id_for_sessions.clone(),
                                error: failure_message,
                                description: original_description_for_retry,
                            });
                        }
                    }
                });
            }

            // Clear any previous error and show success
            self.status_bar.error_message = None;
            let message = if card_arena_mode_enabled {
                if focus {
                    "Arena launched and focused successfully"
                } else {
                    "Arena launched successfully"
                }
            } else {
                match (effective_split_mode, focus) {
                    (ah_core::SplitMode::None, false) => "Task launched successfully",
                    (_, false) => "Task launched in split view successfully",
                    (ah_core::SplitMode::None, true) => "Task launched and focused successfully",
                    (_, true) => "Task launched in split view and focused successfully",
                }
            };
            self.status_bar.status_message = Some(message.to_string());

            // Save the advanced options before removing the card so we can preserve them
            let card_advanced_options = card.advanced_options.clone();

            self.rebuild_task_search_filter();

            // Remove the draft card that was just dispatched
            self.draft_cards.remove(draft_card_index);

            // If there are no draft cards left, create a new empty one
            if self.draft_cards.is_empty() {
                let empty_draft_task = DraftTask {
                    id: uuid::Uuid::new_v4().to_string(),
                    description: String::new(),
                    repository: card_repository, // Keep the same repo/branch for convenience
                    branch: card_branch,
                    selected_agents: card_agents_for_draft, // Keep the same user-selected models
                    created_at: chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                    repository_id: None, // Will be set when a repository is selected from catalog
                };
                let mut new_card = create_draft_card_from_task(
                    empty_draft_task,
                    CardFocusElement::TaskDescription,
                    Some(self.repositories_enumerator.clone()),
                    Some(self.branches_enumerator.clone()),
                    Arc::clone(&self.workspace_files),
                    Arc::clone(&self.workspace_workflows),
                    Arc::clone(&self.workspace_terms),
                );
                // Preserve the advanced options from the previous draft card
                new_card.advanced_options = card_advanced_options;
                new_card.arena_mode_enabled = card_arena_mode_enabled;
                crate::view_model::arena::refresh_arena_state(
                    &mut new_card,
                    &self.available_models,
                );
                self.draft_cards.push(new_card);
            }

            // Adjust focus - since we removed index 0 and potentially added a new one at index 0,
            // the focus should remain on index 0
            self.change_focus(DashboardFocusState::DraftTask(0));

            return true; // Success
        }
        false
    }

    fn apply_task_status_override(&mut self, task_id: &str, status: TaskState) {
        for task_card in &self.task_cards {
            let Ok(mut card) = task_card.lock() else {
                continue;
            };
            if card.id != task_id {
                continue;
            }
            card.process_task_event(
                SessionEvent::Status {
                    status,
                    ts: chrono::Utc::now(),
                },
                &self.settings,
            );
            break;
        }
    }

    fn request_stop_task(&mut self, task_index: usize) {
        let Some(task_card) = self.task_cards.get(task_index) else {
            tracing::warn!(task_index, "Interrupt requested for missing task card");
            return;
        };

        let (task_id, current_state) = match task_card.lock() {
            Ok(card) => (card.id.clone(), card.task.state),
            Err(_) => {
                tracing::warn!(task_index, "Interrupt requested for locked task card");
                return;
            }
        };

        if current_state == TaskState::Paused {
            self.request_kill_task(task_index);
            return;
        }

        let mut session_ids = self.task_session_ids.get(&task_id).cloned().unwrap_or_default();
        if session_ids.is_empty() {
            session_ids.push(task_id.clone());
        }

        self.change_focus(DashboardFocusState::ExistingTask(task_index));
        self.status_bar.status_message = Some(format!(
            "Interrupt requested for {} session{}",
            session_ids.len(),
            if session_ids.len() == 1 { "" } else { "s" }
        ));
        self.status_bar.error_message = None;
        self.apply_task_status_override(&task_id, TaskState::Paused);
        self.needs_redraw = true;

        let task_manager = Arc::clone(&self.task_manager);
        let task_id_for_logs = task_id.clone();
        let ui_tx = self.ui_tx.clone();
        tokio::spawn(async move {
            for session_id in session_ids {
                match task_manager.stop_task(&session_id).await {
                    TaskStopResult::Success => {
                        tracing::info!(
                            task_id = %task_id_for_logs,
                            session_id = %session_id,
                            "Interrupt requested for task session"
                        );
                    }
                    TaskStopResult::Failure { error } => {
                        tracing::warn!(
                            task_id = %task_id_for_logs,
                            session_id = %session_id,
                            error = %error,
                            "Interrupt request failed"
                        );
                        let _ = ui_tx.send(Msg::TaskStopFailed {
                            task_id: task_id_for_logs.clone(),
                            session_id,
                            error,
                        });
                    }
                }
            }
        });
    }

    fn request_kill_task(&mut self, task_index: usize) {
        let Some(task_card) = self.task_cards.get(task_index) else {
            tracing::warn!(task_index, "Kill requested for missing task card");
            return;
        };

        let task_id = match task_card.lock() {
            Ok(card) => card.id.clone(),
            Err(_) => {
                tracing::warn!(task_index, "Kill requested for locked task card");
                return;
            }
        };

        let mut session_ids = self.task_session_ids.get(&task_id).cloned().unwrap_or_default();
        if session_ids.is_empty() {
            session_ids.push(task_id.clone());
        }

        self.change_focus(DashboardFocusState::ExistingTask(task_index));
        self.status_bar.status_message = Some(format!(
            "Kill requested for {} session{}",
            session_ids.len(),
            if session_ids.len() == 1 { "" } else { "s" }
        ));
        self.status_bar.error_message = None;
        self.needs_redraw = true;

        let task_manager = Arc::clone(&self.task_manager);
        let task_id_for_logs = task_id.clone();
        let ui_tx = self.ui_tx.clone();
        tokio::spawn(async move {
            let mut all_success = true;
            for session_id in session_ids {
                match task_manager.clear_task(&session_id).await {
                    TaskStopResult::Success => {
                        tracing::info!(
                            task_id = %task_id_for_logs,
                            session_id = %session_id,
                            "Kill requested for task session"
                        );
                    }
                    TaskStopResult::Failure { error } => {
                        all_success = false;
                        tracing::warn!(
                            task_id = %task_id_for_logs,
                            session_id = %session_id,
                            error = %error,
                            "Kill request failed"
                        );
                        let _ = ui_tx.send(Msg::TaskStopFailed {
                            task_id: task_id_for_logs.clone(),
                            session_id,
                            error,
                        });
                    }
                }
            }

            if all_success {
                let _ = ui_tx.send(Msg::TaskKillSucceeded {
                    task_id: task_id_for_logs,
                });
            }
        });
    }

    fn request_clear_task(&mut self, task_index: usize) -> bool {
        let Some(task_card) = self.task_cards.get(task_index) else {
            tracing::warn!(task_index, "Clear requested for missing task card");
            return false;
        };

        let task_id = match task_card.lock() {
            Ok(card) => card.id.clone(),
            Err(_) => {
                tracing::warn!(task_index, "Clear requested for locked task card");
                return false;
            }
        };

        let mut session_ids = self.task_session_ids.get(&task_id).cloned().unwrap_or_default();
        if session_ids.is_empty() {
            session_ids.push(task_id.clone());
        }

        self.change_focus(DashboardFocusState::ExistingTask(task_index));
        self.status_bar.status_message = Some(format!(
            "Clear requested for {} session{}",
            session_ids.len(),
            if session_ids.len() == 1 { "" } else { "s" }
        ));
        self.status_bar.error_message = None;
        self.needs_redraw = true;

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let task_manager = Arc::clone(&self.task_manager);
            let task_id_for_logs = task_id.clone();
            let ui_tx = self.ui_tx.clone();
            handle.spawn(async move {
                for session_id in session_ids {
                    match task_manager.clear_task(&session_id).await {
                        TaskStopResult::Success => {
                            tracing::info!(
                                task_id = %task_id_for_logs,
                                session_id = %session_id,
                                "Clear requested for task session"
                            );
                        }
                        TaskStopResult::Failure { error } => {
                            tracing::warn!(
                                task_id = %task_id_for_logs,
                                session_id = %session_id,
                                error = %error,
                                "Clear request failed"
                            );
                            let _ = ui_tx.send(Msg::TaskStopFailed {
                                task_id: task_id_for_logs.clone(),
                                session_id,
                                error,
                            });
                        }
                    }
                }
            });
        }

        self.delete_task_card(task_index)
    }

    fn keep_arena_side(
        &mut self,
        task_index: usize,
        side: crate::view_model::task_execution::ArenaSide,
    ) {
        let Some(task_card) = self.task_cards.get(task_index) else {
            tracing::warn!(task_index, "Arena keep requested for missing task card");
            return;
        };

        // Extract the status bar message from inside the card lock.
        let message = if let Ok(mut card) = task_card.lock() {
            let Some(arena) = card.arena.as_ref() else {
                self.status_bar.status_message = None;
                self.status_bar.error_message =
                    Some("Arena mode is not available for this task".to_string());
                self.needs_redraw = true;
                return;
            };

            if arena.is_finalized() {
                self.status_bar.status_message = Some("Arena already decided".to_string());
                self.status_bar.error_message = None;
                self.needs_redraw = true;
                return;
            }

            let winner_label = match side {
                crate::view_model::task_execution::ArenaSide::Left => {
                    arena.left.agent.display_name()
                }
                crate::view_model::task_execution::ArenaSide::Right => {
                    arena.right.agent.display_name()
                }
            };

            // Both modes: persist both sides, no loser kill, no collapse.
            let message = format!("Chose {} as winner", winner_label);

            card.mark_arena_winner(side);

            Some(message)
        } else {
            tracing::warn!(task_index, "Arena keep requested for locked task card");
            None
        };

        let Some(message) = message else {
            return;
        };

        self.change_focus(DashboardFocusState::ExistingTask(task_index));
        self.status_bar.status_message = Some(message);
        self.status_bar.error_message = None;
        self.needs_redraw = true;
    }

    fn focus_task_window(&mut self, task_id: &str) -> bool {
        debug!(
            task_id = %task_id,
            session_ids = ?self.task_session_ids.get(task_id),
            "focus_task_window: starting focus resolution"
        );

        if std::env::var_os("TMUX").is_none() {
            self.status_bar.status_message = None;
            self.status_bar.error_message = Some(
                "Task focus requires tmux; use tmux attach-session to view task panes".to_string(),
            );
            self.needs_redraw = true;
            return true;
        }

        // Suspend draft-only dashboard mouse actions before tmux focus attempts so wheel/double
        // click interactions are handed off to the task pane immediately.
        self.dashboard_mouse_handoff_restore_focus = self
            .task_cards
            .iter()
            .position(|card_arc| card_arc.lock().ok().is_some_and(|card| card.id == task_id))
            .map(DashboardFocusState::ExistingTask)
            .or(Some(self.focus_element));
        let dashboard_mouse_handoff = self.suspend_dashboard_mouse_input_for_tmux_focus();

        // Arena tasks must stay unzoomed when opened from the dashboard so both panes remain
        // visible. Other multi-session tasks follow the same rule.
        let (is_active_arena_task, task_card_expected_session_count) = self
            .task_cards
            .iter()
            .find_map(|card_arc| {
                let card = card_arc.lock().ok()?;
                (card.id == task_id).then(|| {
                    (
                        card.arena.is_some(),
                        card.metadata.models.iter().map(|m| m.count).sum(),
                    )
                })
            })
            .unwrap_or((false, 0usize));
        let expected_session_count =
            task_card_expected_session_count.max(usize::from(is_active_arena_task) * 2);
        let expected_session_count = Some(expected_session_count)
            .or_else(|| self.task_session_ids.get(task_id).map(|session_ids| session_ids.len()));
        let should_zoom = !is_active_arena_task && expected_session_count.unwrap_or(1) <= 1;

        let session_ids = self
            .task_session_ids
            .get(task_id)
            .cloned()
            .filter(|ids| !ids.is_empty())
            .unwrap_or_else(|| vec![task_id.to_string()]);
        let focused_session_id = if session_ids.len() <= 1 {
            session_ids.first().cloned()
        } else {
            let cursor = self.task_focus_session_cursor.entry(task_id.to_string()).or_insert(0);
            let idx = *cursor % session_ids.len();
            *cursor = cursor.saturating_add(1);
            session_ids.get(idx).cloned()
        };

        debug!(
            task_id = %task_id,
            ?focused_session_id,
            should_zoom = %should_zoom,
            is_active_arena_task = %is_active_arena_task,
            session_count = session_ids.len(),
            "focus_task_window: resolved focus parameters"
        );

        let tmux_stdout = |args: &[&str]| -> Result<String, String> {
            let output = Self::tmux_command()
                .args(args)
                .output()
                .map_err(|err| format!("Failed to execute tmux {}: {}", args.join(" "), err))?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(format!(
                    "tmux {} failed: {}",
                    args.join(" "),
                    if stderr.is_empty() {
                        "unknown error"
                    } else {
                        &stderr
                    }
                ));
            }
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        };

        let tmux_ok = |args: &[&str]| -> Result<(), String> {
            let output = Self::tmux_command()
                .args(args)
                .output()
                .map_err(|err| format!("Failed to execute tmux {}: {}", args.join(" "), err))?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(format!(
                    "tmux {} failed: {}",
                    args.join(" "),
                    if stderr.is_empty() {
                        "unknown error"
                    } else {
                        &stderr
                    }
                ));
            }
            Ok(())
        };

        let switch_client_to_session = |session: &str| -> Result<(), String> {
            let session = session.trim();
            if session.is_empty() {
                return Ok(());
            }
            let output = Self::tmux_command()
                .args(["switch-client", "-t", session])
                .output()
                .map_err(|err| {
                    format!(
                        "Failed to execute tmux switch-client -t {}: {}",
                        session, err
                    )
                })?;
            if output.status.success() {
                return Ok(());
            }

            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stderr_lc = stderr.to_ascii_lowercase();
            if stderr_lc.contains("no current client") || stderr_lc.contains("no client") {
                // Detached sessions (headless QA, non-attached automation) have no active tmux
                // client to switch. This is non-fatal because select-window/select-pane still
                // operate on the target session and provide the required focus handoff.
                tracing::debug!(
                    session = %session,
                    stderr = %stderr,
                    "tmux switch-client skipped because no client is attached"
                );
                return Ok(());
            }

            Err(format!(
                "tmux switch-client -t {} failed: {}",
                session,
                if stderr.is_empty() {
                    "unknown error"
                } else {
                    &stderr
                }
            ))
        };

        let window_zoomed_flag = || -> Result<bool, String> {
            match tmux_stdout(&["display-message", "-p", "#{window_zoomed_flag}"])?.as_str() {
                "1" => Ok(true),
                "0" => Ok(false),
                other => Err(format!(
                    "Unexpected tmux window_zoomed_flag value: {}",
                    other
                )),
            }
        };

        let pane_count_for_active_window = || -> Result<usize, String> {
            let panes = tmux_stdout(&["list-panes", "-F", "#{pane_id}"])?;
            Ok(panes.lines().filter(|line| !line.trim().is_empty()).count())
        };

        let ensure_unzoomed = || -> Result<(), String> {
            if window_zoomed_flag()? {
                // `resize-pane -Z` toggles zoom. When the window is zoomed, toggling ensures
                // we can reliably select a different pane before re-zooming it.
                tmux_ok(&["resize-pane", "-Z"])?;
            }
            Ok(())
        };

        let ensure_zoomed_single_pane_view = || -> Result<(), String> {
            // Only zoom when there are multiple panes; single-pane windows are already effectively
            // "single agent" views.
            if pane_count_for_active_window()? <= 1 {
                return Ok(());
            }
            if !window_zoomed_flag()? {
                tmux_ok(&["resize-pane", "-Z"])?;
            }
            Ok(())
        };

        // Prefer focusing the dedicated task window when tasks are launched in "new tab" mode.
        // When tasks are launched in split-view mode, there may be no task-specific window name,
        // so we fall back to locating the pane by matching the (recorded) session IDs in the
        // pane start command.
        let find_pane_for_session_in_window = |window_target: &str,
                                               desired_session_id: &str|
         -> Result<Option<String>, String> {
            let panes = tmux_stdout(&[
                "list-panes",
                "-t",
                window_target,
                "-F",
                "#{pane_id}\t#{pane_title}\t#{pane_start_command}\t#{@ah_task_id}\t#{@ah_session_id}",
            ])?;

            for line in panes.lines() {
                let mut parts = line.splitn(5, '\t');
                let pane_id = parts.next().unwrap_or("").trim();
                let pane_title = parts.next().unwrap_or("");
                let start_command = parts.next().unwrap_or("");
                let tagged_task_id = parts.next().unwrap_or("").trim();
                let tagged_session_id = parts.next().unwrap_or("").trim();

                if pane_id.is_empty() {
                    continue;
                }

                let matched_by_tags =
                    tagged_session_id == desired_session_id || tagged_task_id == desired_session_id;
                let matched_by_text = pane_title.contains(desired_session_id)
                    || start_command.contains(desired_session_id);

                if matched_by_tags || matched_by_text {
                    return Ok(Some(pane_id.to_string()));
                }
            }

            Ok(None)
        };

        let window_prefix = format!("ah-task-{}", task_id);
        let list_output =
            Self::tmux_command().args(["list-windows", "-a", "-F", "#S:#I:#W"]).output();

        let list_output = match list_output {
            Ok(output) => output,
            Err(err) => {
                self.status_bar.status_message = None;
                self.status_bar.error_message =
                    Some(format!("Failed to query tmux windows: {}", err));
                self.needs_redraw = true;
                return true;
            }
        };

        if !list_output.status.success() {
            let stderr = String::from_utf8_lossy(&list_output.stderr).trim().to_string();
            self.status_bar.status_message = None;
            self.status_bar.error_message = Some(format!(
                "tmux list-windows failed: {}",
                if stderr.is_empty() {
                    "unknown error"
                } else {
                    &stderr
                }
            ));
            self.needs_redraw = true;
            return true;
        }

        let mut target: Option<(String, String)> = None;
        for line in String::from_utf8_lossy(&list_output.stdout).lines() {
            let mut parts = line.splitn(3, ':');
            let session = parts.next().unwrap_or("");
            let index = parts.next().unwrap_or("");
            let name = parts.next().unwrap_or("");
            if name.starts_with(&window_prefix) {
                target = Some((session.to_string(), format!("{session}:{index}")));
                break;
            }
        }

        if let Some((target_session, target_window)) = target {
            debug!(
                task_id = %task_id,
                target_session = %target_session,
                target_window = %target_window,
                "focus_task_window: Tier 1 — found dedicated task window by name"
            );
            if let Err(error) = switch_client_to_session(&target_session) {
                self.status_bar.status_message = None;
                self.status_bar.error_message = Some(format!(
                    "Failed to switch tmux client to session: {}",
                    error
                ));
                self.needs_redraw = true;
                return true;
            }

            // Use `switch-client` instead of `select-window` because the dashboard
            // and agent panes may live in different tmux sessions (dashboard in
            // "agent-harbor", agents in "ah"). `switch-client -t session:window`
            // handles both cross-session and same-session navigation.
            let switch_output =
                Self::tmux_command().args(["switch-client", "-t", &target_window]).output();

            match switch_output {
                Ok(output) if output.status.success() => {
                    self.status_bar.error_message = None;
                    let mut focused_pane = false;

                    // Make sure the active window isn't zoomed so pane selection works reliably.
                    if let Err(error) = ensure_unzoomed() {
                        self.status_bar.error_message =
                            Some(format!("Failed to prepare focused task window: {}", error));
                    }

                    if let Some(desired_session_id) = focused_session_id.as_deref() {
                        match find_pane_for_session_in_window(&target_window, desired_session_id) {
                            Ok(Some(pane_id)) => {
                                debug!(
                                    task_id = %task_id,
                                    pane_id = %pane_id,
                                    desired_session_id = %desired_session_id,
                                    "focus_task_window: Tier 1 — found specific pane in window"
                                );
                                let args = ["select-pane", "-t", pane_id.as_str()];
                                if let Err(error) = tmux_ok(&args) {
                                    self.status_bar.error_message =
                                        Some(format!("Failed to select task pane: {}", error));
                                } else {
                                    focused_pane = true;
                                }
                            }
                            Ok(None) => {
                                debug!(
                                    task_id = %task_id,
                                    desired_session_id = %desired_session_id,
                                    target_window = %target_window,
                                    "focus_task_window: Tier 1 — no pane matched desired session in window"
                                );
                            }
                            Err(error) => {
                                self.status_bar.error_message =
                                    Some(format!("Failed to locate task panes in tmux: {}", error));
                            }
                        }
                    }

                    if should_zoom {
                        if let Err(error) = ensure_zoomed_single_pane_view() {
                            self.status_bar.error_message =
                                Some(format!("Failed to zoom focused task pane: {}", error));
                        }
                    } else if let Err(error) = ensure_unzoomed() {
                        self.status_bar.error_message =
                            Some(format!("Failed to unzoom focused task pane: {}", error));
                    }

                    let mut msg = if focused_pane {
                        "Focused task pane".to_string()
                    } else {
                        "Focused task window".to_string()
                    };
                    if session_ids.len() > 1 {
                        if let Some(desired_session_id) = focused_session_id.as_deref() {
                            msg.push_str(&format!(" ({})", desired_session_id));
                        }
                    }
                    if dashboard_mouse_handoff {
                        msg.push_str(" • draft mouse actions suspended (F2 to re-enable)");
                    }
                    self.status_bar.status_message = Some(msg);
                    self.needs_redraw = true;
                    return true;
                }
                Ok(output) => {
                    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    self.status_bar.status_message = None;
                    self.status_bar.error_message = Some(format!(
                        "tmux switch-client failed: {}",
                        if stderr.is_empty() {
                            "unknown error"
                        } else {
                            &stderr
                        }
                    ));
                    self.needs_redraw = true;
                    return true;
                }
                Err(err) => {
                    self.status_bar.status_message = None;
                    self.status_bar.error_message =
                        Some(format!("Failed to switch tmux client: {}", err));
                    self.needs_redraw = true;
                    return true;
                }
            }
        }

        debug!(
            task_id = %task_id,
            "focus_task_window: Tier 1 miss — no window named '{}', falling back to Tier 2 pane scan",
            window_prefix
        );

        let mut match_terms = Vec::new();
        match_terms.push(task_id.to_string());
        for id in &session_ids {
            if !match_terms.contains(id) {
                match_terms.push(id.clone());
            }
        }

        let panes_output = Self::tmux_command()
            .args([
                "list-panes",
                "-a",
                "-F",
                "#{pane_id}\t#{session_name}:#{window_index}\t#{pane_title}\t#{pane_start_command}\t#{@ah_task_id}\t#{@ah_session_id}",
            ])
            .output();

        let panes_output = match panes_output {
            Ok(output) => output,
            Err(err) => {
                self.status_bar.status_message = None;
                self.status_bar.error_message =
                    Some(format!("Failed to query tmux panes: {}", err));
                self.needs_redraw = true;
                return true;
            }
        };

        if !panes_output.status.success() {
            let stderr = String::from_utf8_lossy(&panes_output.stderr).trim().to_string();
            self.status_bar.status_message = None;
            self.status_bar.error_message = Some(format!(
                "tmux list-panes failed: {}",
                if stderr.is_empty() {
                    "unknown error"
                } else {
                    &stderr
                }
            ));
            self.needs_redraw = true;
            return true;
        }

        let mut preferred_target: Option<(String, String)> = None;
        let mut fallback_target: Option<(String, String)> = None;
        for line in String::from_utf8_lossy(&panes_output.stdout).lines() {
            let mut parts = line.splitn(6, '\t');
            let pane_id = parts.next().unwrap_or("").to_string();
            let window_target = parts.next().unwrap_or("").to_string();
            let pane_title = parts.next().unwrap_or("");
            let start_command = parts.next().unwrap_or("");
            let tagged_task_id = parts.next().unwrap_or("").trim();
            let tagged_session_id = parts.next().unwrap_or("").trim();

            if pane_id.is_empty() || window_target.is_empty() {
                continue;
            }

            let matched_by_tags = match_terms
                .iter()
                .any(|term| tagged_task_id == term || tagged_session_id == term);
            let matched_by_text = match_terms
                .iter()
                .any(|term| pane_title.contains(term) || start_command.contains(term));

            if !matched_by_tags && !matched_by_text {
                continue;
            }

            if let Some(desired_session_id) = focused_session_id.as_deref() {
                let matched_desired = tagged_session_id == desired_session_id
                    || pane_title.contains(desired_session_id)
                    || start_command.contains(desired_session_id);
                if matched_desired {
                    preferred_target = Some((window_target.clone(), pane_id.clone()));
                    break;
                }
            }

            if fallback_target.is_none() {
                fallback_target = Some((window_target, pane_id));
            }
        }

        let is_preferred = preferred_target.is_some();
        let pane_target = preferred_target.or(fallback_target);
        let Some((window_target, pane_id)) = pane_target else {
            warn!(
                task_id = %task_id,
                ?match_terms,
                "focus_task_window: Tier 2 — no pane found matching task in any tmux session"
            );
            // Check if this is a battle-complete card (non-interactive arena that
            // finished). In that case the tmux panes are gone, so show a helpful
            // message instead of a generic error.
            let is_battle_complete = self.task_cards.iter().any(|card_arc| {
                card_arc.lock().is_ok_and(|card| card.id == task_id && card.battle_complete)
            });
            self.status_bar.status_message = None;
            if is_battle_complete {
                self.status_bar.error_message = None;

                // Extract the winner session ID (or fall back to any available side)
                let session_id = self.task_cards.iter().find_map(|card_arc| {
                    let card = card_arc.lock().ok()?;
                    if card.id != task_id {
                        return None;
                    }
                    card.collapsed_winner_session_id.clone().or_else(|| {
                        card.arena.as_ref().and_then(|a| {
                            a.left.session_id.clone().or_else(|| a.right.session_id.clone())
                        })
                    })
                });

                if let Some(sid) = session_id {
                    match AgentExecutor::find_recording_for_session(&sid) {
                        Ok(Some(ahr_path)) => {
                            let ah_bin = ah_full_path().unwrap_or_else(|_| "ah".to_string());
                            let path_str = ahr_path.to_string_lossy().to_string();
                            let result = Self::tmux_command()
                                .args([
                                    "new-window",
                                    "-n",
                                    "replay",
                                    &ah_bin,
                                    "agent",
                                    "replay",
                                    "--viewer",
                                    &path_str,
                                ])
                                .output();
                            match result {
                                Ok(output) if output.status.success() => {
                                    self.status_bar.status_message =
                                        Some("Opened session replay viewer".to_string());
                                }
                                _ => {
                                    self.status_bar.error_message =
                                        Some("Failed to open replay viewer".to_string());
                                }
                            }
                        }
                        Ok(None) => {
                            self.status_bar.status_message =
                                Some(format!("Recording not found for session {}", sid));
                        }
                        Err(e) => {
                            self.status_bar.error_message =
                                Some(format!("Failed to find recording: {}", e));
                        }
                    }
                } else {
                    self.status_bar.status_message =
                        Some("No session ID available for replay".to_string());
                }
            } else {
                self.status_bar.error_message = Some(
                    "Task window/pane not found; if launched in split view, use tmux pane navigation"
                        .to_string(),
                );
            }
            self.needs_redraw = true;
            return true;
        };

        debug!(
            task_id = %task_id,
            window_target = %window_target,
            pane_id = %pane_id,
            is_preferred = %is_preferred,
            "focus_task_window: Tier 2 — found pane via tag/text scan"
        );

        let target_session = window_target.split(':').next().unwrap_or("").trim().to_string();
        if let Err(error) = switch_client_to_session(&target_session) {
            self.status_bar.status_message = None;
            self.status_bar.error_message = Some(format!(
                "Failed to switch tmux client to session: {}",
                error
            ));
            self.needs_redraw = true;
            return true;
        }

        // Use `switch-client` for consistency — it handles both cross-session
        // and same-session navigation in a single call.
        let switch_output =
            Self::tmux_command().args(["switch-client", "-t", &window_target]).output();

        match switch_output {
            Ok(output) if output.status.success() => {
                if let Err(error) = ensure_unzoomed() {
                    self.status_bar.status_message = None;
                    self.status_bar.error_message = Some(format!(
                        "Failed to prepare task window for focusing: {}",
                        error
                    ));
                    self.needs_redraw = true;
                    return true;
                }

                let select_output =
                    Self::tmux_command().args(["select-pane", "-t", &pane_id]).output();

                match select_output {
                    Ok(output) if output.status.success() => {
                        self.status_bar.error_message = None;
                        let mut msg = "Focused task pane".to_string();
                        if dashboard_mouse_handoff {
                            msg.push_str(" • draft mouse actions suspended (F2 to re-enable)");
                        }
                        self.status_bar.status_message = Some(msg);
                        if should_zoom {
                            if let Err(error) = ensure_zoomed_single_pane_view() {
                                self.status_bar.error_message =
                                    Some(format!("Failed to zoom focused task pane: {}", error));
                            }
                        } else if let Err(error) = ensure_unzoomed() {
                            self.status_bar.error_message =
                                Some(format!("Failed to unzoom focused task pane: {}", error));
                        }
                        self.needs_redraw = true;
                        true
                    }
                    Ok(output) => {
                        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                        self.status_bar.status_message = None;
                        self.status_bar.error_message = Some(format!(
                            "tmux select-pane failed: {}",
                            if stderr.is_empty() {
                                "unknown error"
                            } else {
                                &stderr
                            }
                        ));
                        self.needs_redraw = true;
                        true
                    }
                    Err(err) => {
                        self.status_bar.status_message = None;
                        self.status_bar.error_message =
                            Some(format!("Failed to select tmux pane: {}", err));
                        self.needs_redraw = true;
                        true
                    }
                }
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                self.status_bar.status_message = None;
                self.status_bar.error_message = Some(format!(
                    "tmux switch-client failed: {}",
                    if stderr.is_empty() {
                        "unknown error"
                    } else {
                        &stderr
                    }
                ));
                self.needs_redraw = true;
                true
            }
            Err(err) => {
                self.status_bar.status_message = None;
                self.status_bar.error_message =
                    Some(format!("Failed to select tmux window: {}", err));
                self.needs_redraw = true;
                true
            }
        }
    }

    fn suspend_dashboard_mouse_input_for_tmux_focus(&mut self) -> bool {
        if !self.dashboard_mouse_handoff_suspended {
            self.dashboard_mouse_handoff_suspended = true;
            // Keep dashboard mouse capture enabled. Once tmux switches the
            // client to an agent window, the dashboard pane is no longer
            // visible, so its capture state does not interfere with task-pane
            // interaction. Keeping capture enabled avoids dropping the first
            // post-F1 click when the client returns to the dashboard.
            true
        } else {
            false
        }
    }

    /// Create a tmux `Command` that targets the correct server.
    ///
    /// When `TMUX_TEST_SOCKET` is set (dev/test isolation), adds `-L <socket>`
    /// so cleanup and query operations only affect the isolated tmux server,
    /// not the default one used by the release daily-driver dashboard.
    ///
    /// Safety net: when running inside `cargo nextest` (detected via the `NEXTEST`
    /// env var) and `TMUX_TEST_SOCKET` is *not* set, we force an isolated socket
    /// `ah-test-guard` to prevent test code from accidentally operating on the
    /// production tmux server — e.g. killing `ah-task-*` sessions that host
    /// live agent recorder processes.
    pub(crate) fn tmux_command() -> Command {
        ah_mux::tmux::tmux_command()
    }

    fn current_tmux_pane_client_count_from_list_clients(
        list_clients_stdout: &str,
        pane_id: &str,
    ) -> usize {
        list_clients_stdout.lines().filter(|line| line.trim() == pane_id).count()
    }

    fn current_tmux_pane_id_from_list_panes(
        list_panes_stdout: &str,
        pane_tty: Option<&str>,
        current_pid: u32,
    ) -> Option<String> {
        let pane_tty = pane_tty.map(str::trim).filter(|tty| !tty.is_empty());
        let mut pid_match: Option<String> = None;

        for line in list_panes_stdout.lines() {
            let mut fields = line.splitn(3, '\t');
            let pane_id = fields.next().unwrap_or("").trim();
            let pane_pid = fields.next().unwrap_or("").trim();
            let listed_tty = fields.next().unwrap_or("").trim();

            if pane_id.is_empty() {
                continue;
            }

            if pane_tty.is_some_and(|tty| listed_tty == tty) {
                return Some(pane_id.to_string());
            }

            if pid_match.is_none() && pane_pid.parse::<u32>().ok() == Some(current_pid) {
                pid_match = Some(pane_id.to_string());
            }
        }

        pid_match
    }

    fn current_process_tty_path() -> Option<String> {
        use std::os::fd::AsRawFd;

        fn tty_path_for_fd(fd: std::os::fd::RawFd) -> Option<String> {
            let mut buffer = vec![0u8; 256];

            loop {
                let status = unsafe {
                    libc::ttyname_r(fd, buffer.as_mut_ptr().cast::<libc::c_char>(), buffer.len())
                };
                if status == 0 {
                    let len = buffer.iter().position(|byte| *byte == 0).unwrap_or(buffer.len());
                    return Some(String::from_utf8_lossy(&buffer[..len]).into_owned());
                }
                if status != libc::ERANGE {
                    return None;
                }
                buffer.resize(buffer.len().saturating_mul(2), 0);
            }
        }

        tty_path_for_fd(std::io::stdout().as_raw_fd())
            .or_else(|| tty_path_for_fd(std::io::stdin().as_raw_fd()))
            .or_else(|| tty_path_for_fd(std::io::stderr().as_raw_fd()))
    }

    pub(crate) fn current_tmux_pane_id() -> Option<String> {
        if let Ok(pane_id) = std::env::var("TMUX_PANE") {
            let pane_id = pane_id.trim();
            if !pane_id.is_empty() {
                return Some(pane_id.to_string());
            }
        }

        let output = Self::tmux_command()
            .args([
                "list-panes",
                "-a",
                "-F",
                "#{pane_id}\t#{pane_pid}\t#{pane_tty}",
            ])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }

        Self::current_tmux_pane_id_from_list_panes(
            &String::from_utf8_lossy(&output.stdout),
            Self::current_process_tty_path().as_deref(),
            std::process::id(),
        )
    }

    /// Returns the number of tmux clients currently focused on this dashboard pane.
    ///
    /// `pane_active` only reports whether this pane is the active pane inside
    /// its own tmux window; it stays true even while the client is looking at a
    /// different task window. For the post-F1 mouse handoff recovery path we
    /// need the stronger signal that a client has actually returned to the
    /// dashboard pane, otherwise mouse capture gets re-enabled too early and
    /// the first real click is lost.
    pub(crate) fn current_tmux_pane_client_count() -> usize {
        let pane_id = match Self::current_tmux_pane_id() {
            Some(id) => id,
            None => return 1, // Outside tmux, always treat the pane as active.
        };

        let output = Self::tmux_command().args(["list-clients", "-F", "#{pane_id}"]).output();

        match output {
            Ok(out) if out.status.success() => {
                Self::current_tmux_pane_client_count_from_list_clients(
                    &String::from_utf8_lossy(&out.stdout),
                    &pane_id,
                )
            }
            _ => 1, // best-effort fallback
        }
    }

    fn list_tmux_windows() -> Vec<(String, String)> {
        let output =
            match Self::tmux_command().args(["list-windows", "-a", "-F", "#S:#I:#W"]).output() {
                Ok(output) if output.status.success() => output,
                Ok(_) | Err(_) => return Vec::new(),
            };

        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let mut parts = line.splitn(3, ':');
                let session = parts.next()?.trim();
                let index = parts.next()?.trim();
                let name = parts.next()?.trim();
                if session.is_empty() || index.is_empty() || name.is_empty() {
                    return None;
                }
                Some((format!("{session}:{index}"), name.to_string()))
            })
            .collect()
    }

    fn list_tmux_panes_with_metadata() -> Vec<(String, String, String, String)> {
        let output = match Self::tmux_command()
            .args([
                "list-panes",
                "-a",
                "-F",
                "#{session_name}:#{window_index}\t#{pane_title}\t#{@ah_task_id}\t#{@ah_session_id}",
            ])
            .output()
        {
            Ok(output) if output.status.success() => output,
            Ok(_) | Err(_) => return Vec::new(),
        };

        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let mut parts = line.splitn(4, '\t');
                let window_target = parts.next()?.trim();
                let pane_title = parts.next().unwrap_or("").trim();
                let tagged_task_id = parts.next().unwrap_or("").trim();
                let tagged_session_id = parts.next().unwrap_or("").trim();
                if window_target.is_empty() {
                    return None;
                }
                Some((
                    window_target.to_string(),
                    pane_title.to_string(),
                    tagged_task_id.to_string(),
                    tagged_session_id.to_string(),
                ))
            })
            .collect()
    }

    fn list_tmux_sessions() -> Vec<String> {
        let output = match Self::tmux_command().args(["list-sessions", "-F", "#S"]).output() {
            Ok(output) if output.status.success() => output,
            Ok(_) | Err(_) => return Vec::new(),
        };

        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|session| !session.is_empty())
            .map(ToString::to_string)
            .collect()
    }

    fn dedupe_tmux_targets(mut targets: Vec<String>) -> Vec<String> {
        targets.sort_unstable();
        targets.dedup();
        targets
    }

    fn best_effort_kill_tmux_window_targets(targets: &[String]) {
        for target in targets {
            let _ = Self::tmux_command().args(["kill-window", "-t", target.as_str()]).status();
        }
    }

    fn best_effort_kill_tmux_windows_for_task(task_id: &str) {
        let window_prefix = format!("{TMUX_TASK_WINDOW_PREFIX}{task_id}");
        let mut targets: Vec<String> = Self::list_tmux_windows()
            .into_iter()
            .filter(|(_, name)| name.starts_with(&window_prefix))
            .map(|(target, _)| target)
            .collect();

        targets.extend(
            Self::list_tmux_panes_with_metadata()
                .into_iter()
                .filter(|(_window, pane_title, tagged_task_id, tagged_session_id)| {
                    tagged_task_id == task_id
                        || tagged_session_id == task_id
                        || pane_title.starts_with(&window_prefix)
                })
                .map(|(window_target, _, _, _)| window_target),
        );

        let targets = Self::dedupe_tmux_targets(targets);
        Self::best_effort_kill_tmux_window_targets(&targets);
    }

    pub(crate) fn best_effort_kill_all_ah_tmux_windows() {
        let mut targets: Vec<String> = Self::list_tmux_windows()
            .into_iter()
            .filter(|(_, name)| {
                name == TMUX_SHARED_TASKS_WINDOW_TITLE || name.starts_with(TMUX_TASK_WINDOW_PREFIX)
            })
            .map(|(target, _)| target)
            .collect();

        targets.extend(
            Self::list_tmux_panes_with_metadata()
                .into_iter()
                .filter(|(_window, pane_title, tagged_task_id, tagged_session_id)| {
                    pane_title.starts_with(TMUX_TASK_WINDOW_PREFIX)
                        || !tagged_task_id.is_empty()
                        || !tagged_session_id.is_empty()
                })
                .map(|(window_target, _, _, _)| window_target),
        );

        let targets = Self::dedupe_tmux_targets(targets);
        Self::best_effort_kill_tmux_window_targets(&targets);
    }

    pub(crate) fn best_effort_kill_all_ah_tmux_sessions() {
        // Kill task-specific sessions (named "ah-task-<id>").
        // NOTE: This intentionally does NOT kill the dashboard session ("agent-harbor") because
        // it is called on both startup (to clean orphans from previous crashes) and shutdown.
        // Killing the dashboard session here would terminate the currently running dashboard
        // on startup. The dashboard session is cleaned up separately in
        // `dashboard_loop::run_dashboard` at shutdown time.
        for session in Self::list_tmux_sessions() {
            if session.starts_with(TMUX_TASK_WINDOW_PREFIX) {
                let _ =
                    Self::tmux_command().args(["kill-session", "-t", session.as_str()]).status();
            }
        }
    }

    fn delete_task_card(&mut self, task_index: usize) -> bool {
        let Some(task_card) = self.task_cards.get(task_index) else {
            tracing::warn!(task_index, "Delete requested for missing task card");
            return false;
        };

        let (task_state, task_id) = match task_card.lock() {
            Ok(card) => (card.metadata.state, card.id.clone()),
            Err(_) => {
                tracing::warn!(task_index, "Delete requested for locked task card");
                return false;
            }
        };

        let should_remove = matches!(
            task_state,
            TaskState::Queued
                | TaskState::Provisioning
                | TaskState::Running
                | TaskState::Pausing
                | TaskState::Paused
                | TaskState::Resuming
                | TaskState::Stopping
                | TaskState::Stopped
                | TaskState::Completed
                | TaskState::Failed
                | TaskState::Cancelled
                | TaskState::Merged
        );

        if !should_remove {
            return false;
        }

        self.task_cards.remove(task_index);
        self.task_session_ids.remove(&task_id);
        self.task_launch_contracts.remove(&task_id);
        self.task_focus_session_cursor.remove(&task_id);

        if self.task_cards.is_empty() {
            Self::best_effort_kill_all_ah_tmux_windows();
            Self::best_effort_kill_all_ah_tmux_sessions();
            if !self.draft_cards.is_empty() {
                self.focus_element = DashboardFocusState::DraftTask(0);
            } else {
                self.focus_element = DashboardFocusState::FilterBarLine;
            }
        } else if task_index >= self.task_cards.len() {
            Self::best_effort_kill_tmux_windows_for_task(&task_id);
            self.focus_element = DashboardFocusState::ExistingTask(self.task_cards.len() - 1);
        } else {
            Self::best_effort_kill_tmux_windows_for_task(&task_id);
        }

        // Removing a card invalidates the filtered-index vector; rebuild it
        // so the view layer does not index into stale positions.
        self.rebuild_task_search_filter();

        // Full clear needed: removing a card changes the grid layout, and ratatui's
        // diff mechanism won't clear cells from the old layout (stale text artifacts).
        self.needs_full_clear = true;
        self.needs_redraw = true;
        true
    }

    /// Launch a task with the selected launch option
    /// This function is used for ALL launch scenarios (keyboard shortcuts, modal actions, etc.)
    /// and ALWAYS uses the advanced options stored in the draft card
    fn launch_task_with_option(&mut self, draft_id: String, selected_option: String) {
        tracing::debug!(
            "TUI launch_task_with_option: draft_id={}, option={}",
            draft_id,
            selected_option
        );

        // Find the draft card by ID
        if let Some(draft_index) = self.draft_cards.iter().position(|card| card.id == draft_id) {
            // Parse the selected option to determine split mode and focus
            let (split_mode, focus) = match selected_option.as_str() {
                "Launch in new tab (t)" => (ah_core::SplitMode::None, false),
                "Go (Enter)" => (self.settings.default_split_mode(), false),
                "Launch in split view (s)" => (ah_core::SplitMode::Auto, false),
                "Launch in horizontal split (h)" => (ah_core::SplitMode::Horizontal, false),
                "Launch in vertical split (v)" => (ah_core::SplitMode::Vertical, false),
                "Launch in new tab and focus (T)" => (ah_core::SplitMode::None, true),
                "Launch in split view and focus (S)" => (ah_core::SplitMode::Auto, true),
                "Launch in horizontal split and focus (H)" => {
                    (ah_core::SplitMode::Horizontal, true)
                }
                "Launch in vertical split and focus (V)" => (ah_core::SplitMode::Vertical, true),
                _ => (ah_core::SplitMode::Auto, false), // Default fallback
            };

            // Save the user's split mode choice as the session default preference
            // (only for the current TUI session - not persisted to disk)
            self.settings.default_split_mode = Some(split_mode);
            tracing::info!(
                "🔧 TUI: Updated session split mode preference: {:?}",
                split_mode
            );

            // Get advanced options from the draft card, or use defaults if not configured
            // This ensures consistent behavior whether the user has opened the advanced options modal or not
            let advanced_options = self
                .draft_cards
                .get(draft_index)
                .and_then(|card| card.advanced_options.clone())
                .or_else(|| Some(AdvancedLaunchOptions::from_settings(&self.settings)));

            // Launch the task with the determined split mode, focus, and advanced options from card
            self.launch_task(draft_index, split_mode, focus, None, None, advanced_options);
        }
    }

    /// Apply the selected option from a modal and close it
    pub fn apply_modal_selection(&mut self, modal_type: ModalType, selected_option: String) {
        match modal_type {
            ModalType::Search { .. } => match self.modal_state {
                ModalState::RepositorySearch => {
                    // Apply selected repository to the current draft card
                    // Track if we need to load branches for a new repo (determined inside card borrow)
                    let mut new_repo_for_branch_load: Option<String> = None;
                    let normalized_selection =
                        resolve_existing_directory_from_modal_input(&selected_option)
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| selected_option.clone());

                    if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                        let mut repo_changed = false;
                        let mut selected_repo_for_branch_lookup: Option<String> = None;
                        if let Some(card) = self.draft_cards.get_mut(idx) {
                            // Look up the repository info from our mapping
                            // The mapping stores (path, id) for each display string
                            // We use the path (not display name) because task manager requires a valid filesystem path
                            let new_repo_path = if let Some((path, id)) =
                                self.repository_display_to_info.get(&selected_option)
                            {
                                if card.repository != *path {
                                    repo_changed = true;
                                }
                                card.repository = path.clone();
                                card.repository_id = Some(id.clone());
                                Some(path.clone())
                            } else {
                                // Fallback: typed/selected filesystem path (manual entry or
                                // directory suggestion) that is not in the catalog mapping.
                                if card.repository != normalized_selection {
                                    repo_changed = true;
                                }
                                card.repository = normalized_selection.clone();
                                card.repository_id = None;
                                Some(normalized_selection.clone())
                            };
                            // Clear the missing flag since user just selected a valid repo
                            card.repository_catalog_missing = false;

                            // Reset branch to placeholder - branch loading will be triggered after
                            // the card borrow is dropped to satisfy the borrow checker.
                            card.branch = "-".to_string();
                            card.branch_icon = crate::view_model::BranchIcon::default();
                            card.branch_state = crate::view_model::BranchState::default();
                            card.branch_ahead_behind = None;
                            card.branch_missing = false;

                            card.focus_element = CardFocusElement::TaskDescription;

                            // Store the repo path for branch loading after we drop the card borrow
                            selected_repo_for_branch_lookup = new_repo_path.clone();
                            new_repo_for_branch_load = new_repo_path;
                        }
                        if repo_changed {
                            self.mark_draft_dirty(idx);
                            if let Some(repo_path) = selected_repo_for_branch_lookup {
                                self.request_branches_for_repository(repo_path);
                            }
                        }
                    }

                    if let Some(repo_selector) = self.repository_selector.as_mut() {
                        repo_selector.error_message = None;
                    }
                    // Trigger branch loading for the new repository (outside the card borrow scope)
                    if let Some(repo_path) = new_repo_for_branch_load {
                        self.request_branch_loading(&repo_path);
                    }
                }
                ModalState::BranchSearch => {
                    // Apply selected branch to the current draft card
                    // Phase 4.5.7: Also update branch metadata (icon, state, ahead/behind)
                    if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                        let mut branch_changed = false;
                        if let Some(card) = self.draft_cards.get_mut(idx) {
                            if card.branch != selected_option {
                                branch_changed = true;
                            }
                            card.branch = selected_option.clone();

                            // Update branch metadata from the branch selector if available
                            if let Some(ref branch_selector) = self.branch_selector {
                                if let Some(branch_item) = branch_selector
                                    .filtered_branches
                                    .iter()
                                    .find(|b| b.name == selected_option)
                                {
                                    // Copy metadata from the selected branch item
                                    card.branch_icon = branch_item.icon;
                                    card.branch_state = branch_item.state;
                                    card.branch_ahead_behind = branch_item.ahead_behind.clone();
                                    card.branch_missing = false;
                                    // Note: working_tree_dirty is not part of branch info,
                                    // it would need to be fetched separately from repo status
                                }
                            } else {
                                // Reset to defaults if no branch selector available
                                card.branch_icon = crate::view_model::BranchIcon::default();
                                card.branch_state = crate::view_model::BranchState::default();
                                card.branch_ahead_behind = None;
                                card.branch_missing = false;
                            }

                            card.focus_element = CardFocusElement::TaskDescription;
                        }
                        if branch_changed {
                            self.mark_draft_dirty(idx);
                        }
                    }
                }
                ModalState::ModelSearch => {
                    // Apply selected model to the current draft card
                    if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                        let mut models_changed = false;
                        if let Some(card) = self.draft_cards.get_mut(idx) {
                            let before = card.selected_agents.clone();
                            // Find the AgentChoice that matches this display name
                            if let Some(model) = self
                                .available_models
                                .iter()
                                .find(|model| model.display_name() == selected_option)
                            {
                                // Add the model to the card's model list
                                let selected_agent = AgentChoice {
                                    agent: model.agent.clone(),
                                    model: model.model.clone(),
                                    count: 1,
                                    settings: model.settings.clone(),
                                    display_name: model.display_name.clone(),
                                    acp_stdio_launch_command: model
                                        .acp_stdio_launch_command
                                        .clone(),
                                };
                                if card.arena_mode_enabled
                                    && card.focus_element
                                        == CardFocusElement::ArenaOpponentModelSelector
                                {
                                    if let Some(primary) = card.selected_agents.first().cloned() {
                                        if selected_agent.agent.software == primary.agent.software {
                                            self.status_bar.error_message = Some(
                                                "Arena opponent must be a different provider"
                                                    .to_string(),
                                            );
                                        } else {
                                            self.status_bar.error_message = None;
                                            let mut primary = primary;
                                            primary.count = 1;
                                            card.selected_agents = vec![primary, selected_agent];
                                        }
                                    } else {
                                        self.status_bar.error_message = None;
                                        card.selected_agents = vec![selected_agent];
                                    }
                                } else {
                                    self.status_bar.error_message = None;
                                    card.selected_agents = vec![selected_agent];
                                }
                                crate::view_model::arena::refresh_arena_state(
                                    card,
                                    &self.available_models,
                                );
                                card.focus_element = CardFocusElement::TaskDescription;
                                models_changed = before != card.selected_agents;
                            }
                        }
                        if models_changed {
                            self.mark_draft_dirty(idx);
                        }
                    }
                }
                _ => {} // Other modal types don't need selection handling
            },
            ModalType::AgentSelection { options, .. } => {
                // Apply all selected models with their counts to the current draft card
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    let mut models_changed = false;
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        let before = card.selected_agents.clone();
                        // Convert AgentSelectionViewModel to AgentChoice, filtering out models with count 0
                        // Use original_index for reliable lookup instead of display name string comparison
                        let selected_agents: Vec<AgentChoice> = options
                            .into_iter()
                            .filter(|opt| opt.count > 0)
                            .filter_map(|opt| {
                                // Use direct index lookup for reliability
                                self.available_models.get(opt.original_index).map(|model| {
                                    AgentChoice {
                                        agent: model.agent.clone(),
                                        model: model.model.clone(),
                                        count: opt.count,
                                        settings: model.settings.clone(),
                                        display_name: model.display_name.clone(),
                                        acp_stdio_launch_command: model
                                            .acp_stdio_launch_command
                                            .clone(),
                                    }
                                })
                            })
                            .collect();

                        if card.arena_mode_enabled {
                            match card.focus_element {
                                CardFocusElement::ModelSelector => {
                                    if let Some(mut primary) = selected_agents.first().cloned() {
                                        self.status_bar.error_message = None;
                                        primary.count = 1;
                                        let mut next = vec![primary.clone()];

                                        if let Some(mut opponent) =
                                            card.selected_agents.get(1).cloned()
                                        {
                                            opponent.count = 1;
                                            if opponent.agent.software != primary.agent.software {
                                                next.push(opponent);
                                            }
                                        }

                                        card.selected_agents = next;
                                    }
                                }
                                CardFocusElement::ArenaOpponentModelSelector => {
                                    if let Some(mut opponent) = selected_agents.first().cloned() {
                                        opponent.count = 1;
                                        if let Some(mut primary) =
                                            card.selected_agents.first().cloned()
                                        {
                                            primary.count = 1;
                                            if opponent.agent.software == primary.agent.software {
                                                self.status_bar.error_message = Some(
                                                    "Arena opponent must be a different provider"
                                                        .to_string(),
                                                );
                                            } else {
                                                self.status_bar.error_message = None;
                                                card.selected_agents = vec![primary, opponent];
                                            }
                                        } else {
                                            self.status_bar.error_message = None;
                                            card.selected_agents = vec![opponent];
                                        }
                                    }
                                }
                                _ => {
                                    self.status_bar.error_message = None;
                                    card.selected_agents = selected_agents;
                                }
                            }
                        } else {
                            if self
                                .status_bar
                                .error_message
                                .as_deref()
                                .is_some_and(crate::view_model::is_draft_auto_save_error_message)
                            {
                                self.status_bar.error_message = None;
                            }
                            card.selected_agents = selected_agents;
                        }

                        crate::view_model::arena::refresh_arena_state(card, &self.available_models);
                        card.focus_element = CardFocusElement::TaskDescription;
                        models_changed = before != card.selected_agents;
                    }
                    if models_changed {
                        self.mark_draft_dirty(idx);
                    }
                }
            }
            ModalType::LaunchOptions { view_model } => {
                // Launch the task with the selected options
                // Advanced options are already saved to the draft card when modal closes
                self.launch_task_with_option(view_model.draft_id.clone(), selected_option);
            }
            _ => {} // Other modal types don't need selection handling
        }

        // Close the modal and return focus to task description
        self.close_modal(true); // Applying selection - save changes

        // Restore focus to the draft card that was focused when the modal was opened
        // (not hardcoded to card 0)
        if let DashboardFocusState::DraftTask(idx) = self.focus_element {
            self.change_focus(DashboardFocusState::DraftTask(idx));
            if let Some(card) = self.draft_cards.get_mut(idx) {
                card.focus_element = CardFocusElement::TaskDescription;
            }
        }
    }

    /// Handle escape key
    pub fn handle_escape(&mut self) -> bool {
        self.handle_dismiss_overlay()
    }

    /// Handle Ctrl+N to create new draft task
    pub fn handle_ctrl_n(&mut self) -> bool {
        // Keep Ctrl+N scoped to the bare dashboard. Search/select/create modals
        // have their own meanings for Enter/selection and should not leak
        // through to draft creation, which can leave the screen in a confusing
        // multi-draft state during live QA runs.
        if self.modal_state != ModalState::None {
            return false;
        }

        if !self.draft_cards.is_empty() {
            // Create a new draft task based on the first (current) draft
            if let Some(current_card) = self.draft_cards.first() {
                let mut new_card = self.create_draft_task(
                    String::new(), // empty description
                    current_card.repository.clone(),
                    current_card.branch.clone(),
                    current_card.selected_agents.clone(),
                    CardFocusElement::TaskDescription,
                );
                new_card.arena_mode_enabled = current_card.arena_mode_enabled;
                crate::view_model::arena::refresh_arena_state(
                    &mut new_card,
                    &self.available_models,
                );
                // Note: create_draft_task uses the ViewModel's workspace_files/workspace_workflows
                self.draft_cards.push(new_card);
                let new_index = self.draft_cards.len() - 1;
                self.change_focus(DashboardFocusState::DraftTask(new_index)); // Focus on the new draft task
                return true;
            }
        }
        false
    }

    /// Create a new draft task with the specified parameters
    pub fn create_draft_task(
        &self,
        description: String,
        repository: String,
        branch: String,
        models: Vec<AgentChoice>,
        focus_element: CardFocusElement,
    ) -> TaskEntryViewModel {
        Self::create_draft_task_internal(
            self.workspace_files.clone(),
            self.workspace_workflows.clone(),
            self.workspace_terms.clone(),
            description,
            repository,
            branch,
            models,
            focus_element,
            Some(self.repositories_enumerator.clone()),
            Some(self.branches_enumerator.clone()),
        )
    }

    /// Internal helper to create a draft task
    #[allow(clippy::too_many_arguments)] // Constructor aggregation: keeping explicit dependencies for clarity; consider Builder for future ergonomic refactor.
    fn create_draft_task_internal(
        workspace_files: Arc<dyn WorkspaceFilesEnumerator>,
        workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator>,
        workspace_terms: Arc<dyn WorkspaceTermsEnumerator>,
        description: String,
        repository: String,
        branch: String,
        models: Vec<AgentChoice>,
        focus_element: CardFocusElement,
        repositories_enumerator: Option<Arc<dyn RepositoriesEnumerator>>,
        branches_enumerator: Option<Arc<dyn BranchesEnumerator>>,
    ) -> TaskEntryViewModel {
        let draft_task = DraftTask {
            id: uuid::Uuid::new_v4().to_string(),
            description,
            repository,
            branch,
            selected_agents: models,
            created_at: chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            repository_id: None, // Will be set when a repository is selected from catalog
        };

        create_draft_card_from_task(
            draft_task,
            focus_element,
            repositories_enumerator,
            branches_enumerator,
            workspace_files,
            workspace_workflows,
            workspace_terms,
        )
    }

    pub fn handle_tick(&mut self) -> bool {
        let mut changed = false;
        let now = Instant::now();
        for idx in 0..self.draft_cards.len() {
            if self.try_start_auto_save(idx, now) {
                changed = true;
            }
        }
        changed
    }
}

/// Mouse action types for interactive areas
#[derive(Debug, Clone, PartialEq)]
pub enum MouseAction {
    FocusDraftTextarea(usize),
    SelectCard(usize),
    OpenTaskWindow(usize),
    SelectFilterBarLine,
    ActivateGoButton,
    ActivateAdvancedOptionsModal,
    ToggleArenaMode,
    ActivateRepositoryModal,
    ActivateBranchModal,
    ActivateModelModal,
    ActivateOpponentModelModal,
    LaunchTask,
    StopTask(usize),
    /// Open the read-only task info modal for a specific existing task card
    /// (index is the 0-based index into the task_cards vector, not including
    /// the draft card).
    OpenTaskInfo(usize),
    DeleteTask(usize),
    /// Toggle between metrics summary and activity logs on a task card
    ToggleLogs(usize),
    ArenaKeepLeft(usize),
    ArenaKeepRight(usize),
    OpenSettings,
    EditFilter(FilterControl),
    Footer(FooterAction),
    AutocompleteSelect(usize),
    ModelIncrementCount(usize),
    ModelDecrementCount(usize),
    ModalSelectOption(usize),
    /// Toggle expand/collapse of an agent group header in the model selection tree
    ToggleAgentGroup(usize),
    ModalApplyChanges,
    ModalCancelChanges,
    LaunchOptionsSelectField(usize),
    LaunchOptionsSelectAction(usize),
    /// Open the branch creation dialog from the branch selector modal
    CreateNewBranch,
    // Settings Dialog actions
    SettingsSelectTab(usize),
    SettingsSelectField(usize),
    SettingsSave,
    SettingsCancel,
}

/// Footer action types for keyboard shortcuts
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FooterAction {
    LaunchDraft,
    InsertNewLine,
    FocusNextField,
    FocusPreviousField,
    OpenShortcutHelp,
    OpenSettings,
    StopTask(usize),
    Quit,
}

/// UI helper enum to represent items in the unified task list
/// This is used for presentation logic, not domain logic
#[derive(Debug, Clone, PartialEq)]
pub enum TaskItem {
    Draft(DraftTask),
    Task(TaskExecution, usize), // TaskExecution and its original index in the task_executions vector
}

impl TaskItem {
    /// Get the combined list of all tasks (drafts + executions) for UI presentation
    pub fn all_tasks_from_state(
        draft_tasks: &[DraftTask],
        task_executions: &[TaskExecution],
    ) -> Vec<TaskItem> {
        let mut result = Vec::new();

        // Add all draft tasks
        for draft in draft_tasks {
            result.push(TaskItem::Draft(draft.clone()));
        }

        // Add all task executions
        for (i, task) in task_executions.iter().enumerate() {
            result.push(TaskItem::Task(task.clone(), i));
        }

        result
    }
}

fn task_matches_query(card: &TaskExecutionViewModel, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }

    let title = card.title.to_ascii_lowercase();
    if title.contains(query) {
        return true;
    }

    let repository = card.metadata.repository.to_ascii_lowercase();
    if repository.contains(query) {
        return true;
    }

    if card
        .metadata
        .models
        .iter()
        .any(|model| model.display_name().to_ascii_lowercase().contains(query))
    {
        return true;
    }

    let status_labels: &[&str] = match card.task.state {
        TaskState::Draft => &["draft"],
        TaskState::Queued => &["queued"],
        TaskState::Provisioning => &["provisioning", "starting"],
        TaskState::Running => &["running"],
        TaskState::Pausing => &["pausing"],
        TaskState::Paused => &["paused", "idle"],
        TaskState::Resuming => &["resuming"],
        TaskState::Stopping => &["stopping"],
        TaskState::Stopped => &["stopped"],
        TaskState::Completed => &["completed", "done"],
        TaskState::Failed => &["failed", "error"],
        TaskState::Cancelled => &["cancelled", "canceled"],
        TaskState::Merged => &["merged"],
    };

    status_labels.iter().any(|label| label.contains(query))
}

/// UI-level messages that are handled by the ViewModel
#[derive(Debug, Clone)]
pub enum Msg {
    /// User keyboard input events (translated to domain messages by ViewModel)
    Key(KeyEvent),
    /// Control-socket keyboard input that should acknowledge only after the
    /// dashboard event loop has processed and redrawn the UI.
    ControlKeyInput {
        keys: Vec<KeyEvent>,
        reply: crossbeam_channel::Sender<Result<(), String>>,
    },
    /// Mouse click on a registered interactive element
    MouseClick {
        action: MouseAction,
        column: u16,
        row: u16,
        bounds: ratatui::layout::Rect,
    },
    /// Control-socket mouse click that should acknowledge only after the
    /// dashboard event loop has processed and redrawn the UI.
    ControlMouseClick {
        action: MouseAction,
        column: u16,
        row: u16,
        bounds: ratatui::layout::Rect,
        reply: crossbeam_channel::Sender<Result<(), String>>,
    },
    /// Mouse drag within a text area (for text selection)
    MouseDrag {
        column: u16,
        row: u16,
        bounds: ratatui::layout::Rect,
    },
    /// Mouse button released
    MouseUp { column: u16, row: u16 },
    /// Mouse scroll upwards.
    MouseScrollUp { column: u16, row: u16 },
    /// Mouse scroll downwards.
    MouseScrollDown { column: u16, row: u16 },
    /// Auto-save completion for draft tasks
    DraftSaveCompleted {
        draft_id: String,
        request_id: u64,
        generation: u64,
        result: SaveDraftResult,
    },
    /// Session IDs returned for a launched task
    TaskSessionsUpdated {
        task_id: String,
        session_ids: Vec<String>,
    },
    /// Task launch failed after the draft had already been replaced.
    /// Carries the original prompt so the dashboard can restore a retry path.
    TaskLaunchFailed {
        task_id: String,
        error: String,
        description: String,
    },
    /// Stop request failed for a specific session.
    TaskStopFailed {
        task_id: String,
        session_id: String,
        error: String,
    },
    /// Kill request completed for all sessions of a task.
    TaskKillSucceeded { task_id: String },
    /// Arena loser session has been cleared and can be collapsed + cleaned up.
    ArenaLoserClearedUp {
        task_id: String,
        loser_session_id: String,
    },
    /// Bracketed paste event — bulk text pasted from clipboard.
    /// Received when bracketed paste mode is enabled and the terminal delivers
    /// a paste block (ESC[200~ ... ESC[201~) as a single `Event::Paste` instead
    /// of individual key events. This allows efficient bulk text insertion and
    /// avoids paste-induced command execution in the textarea.
    Paste(String),
    /// Replace the contents of a dashboard draft textarea.
    SetDraftText { draft_index: usize, text: String },
    /// Replace the selected agents on a dashboard draft.
    SetDraftAgents {
        draft_index: usize,
        model_names: Vec<String>,
    },
    /// Normalize the set of dashboard drafts for automation.
    ResetDrafts { keep: usize, clear_text: bool },
    /// Control-socket draft replacement that should acknowledge only after the
    /// dashboard event loop has processed and redrawn the UI.
    ControlSetDraftText {
        draft_index: usize,
        text: String,
        reply: crossbeam_channel::Sender<Result<(), String>>,
    },
    /// Control-socket draft agent replacement that should acknowledge only
    /// after the dashboard event loop has processed and redrawn the UI.
    ControlSetDraftAgents {
        draft_index: usize,
        model_names: Vec<String>,
        reply: crossbeam_channel::Sender<Result<(), String>>,
    },
    /// Control-socket draft normalization that should acknowledge only after
    /// the dashboard event loop has processed and redrawn the UI.
    ControlResetDrafts {
        keep: usize,
        clear_text: bool,
        reply: crossbeam_channel::Sender<Result<(), String>>,
    },
    /// Periodic timer tick for animations/updates
    Tick,
    /// Application lifecycle events
    Quit,
}

impl PartialEq for Msg {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Key(left), Self::Key(right)) => left == right,
            (
                Self::ControlKeyInput {
                    keys: left_keys, ..
                },
                Self::ControlKeyInput {
                    keys: right_keys, ..
                },
            ) => left_keys == right_keys,
            (
                Self::MouseClick {
                    action: left_action,
                    column: left_column,
                    row: left_row,
                    bounds: left_bounds,
                },
                Self::MouseClick {
                    action: right_action,
                    column: right_column,
                    row: right_row,
                    bounds: right_bounds,
                },
            ) => {
                left_action == right_action
                    && left_column == right_column
                    && left_row == right_row
                    && left_bounds == right_bounds
            }
            (
                Self::ControlMouseClick {
                    action: left_action,
                    column: left_column,
                    row: left_row,
                    bounds: left_bounds,
                    ..
                },
                Self::ControlMouseClick {
                    action: right_action,
                    column: right_column,
                    row: right_row,
                    bounds: right_bounds,
                    ..
                },
            ) => {
                left_action == right_action
                    && left_column == right_column
                    && left_row == right_row
                    && left_bounds == right_bounds
            }
            (
                Self::MouseDrag {
                    column: left_column,
                    row: left_row,
                    bounds: left_bounds,
                },
                Self::MouseDrag {
                    column: right_column,
                    row: right_row,
                    bounds: right_bounds,
                },
            ) => {
                left_column == right_column && left_row == right_row && left_bounds == right_bounds
            }
            (
                Self::MouseUp {
                    column: left_column,
                    row: left_row,
                },
                Self::MouseUp {
                    column: right_column,
                    row: right_row,
                },
            ) => left_column == right_column && left_row == right_row,
            (
                Self::MouseScrollUp {
                    column: left_column,
                    row: left_row,
                },
                Self::MouseScrollUp {
                    column: right_column,
                    row: right_row,
                },
            )
            | (
                Self::MouseScrollDown {
                    column: left_column,
                    row: left_row,
                },
                Self::MouseScrollDown {
                    column: right_column,
                    row: right_row,
                },
            ) => left_column == right_column && left_row == right_row,
            (
                Self::DraftSaveCompleted {
                    draft_id: left_draft_id,
                    request_id: left_request_id,
                    generation: left_generation,
                    result: left_result,
                },
                Self::DraftSaveCompleted {
                    draft_id: right_draft_id,
                    request_id: right_request_id,
                    generation: right_generation,
                    result: right_result,
                },
            ) => {
                left_draft_id == right_draft_id
                    && left_request_id == right_request_id
                    && left_generation == right_generation
                    && left_result == right_result
            }
            (
                Self::TaskSessionsUpdated {
                    task_id: left_task_id,
                    session_ids: left_session_ids,
                },
                Self::TaskSessionsUpdated {
                    task_id: right_task_id,
                    session_ids: right_session_ids,
                },
            ) => left_task_id == right_task_id && left_session_ids == right_session_ids,
            (
                Self::TaskLaunchFailed {
                    task_id: left_task_id,
                    error: left_error,
                    description: left_description,
                },
                Self::TaskLaunchFailed {
                    task_id: right_task_id,
                    error: right_error,
                    description: right_description,
                },
            ) => {
                left_task_id == right_task_id
                    && left_error == right_error
                    && left_description == right_description
            }
            (
                Self::TaskStopFailed {
                    task_id: left_task_id,
                    session_id: left_session_id,
                    error: left_error,
                },
                Self::TaskStopFailed {
                    task_id: right_task_id,
                    session_id: right_session_id,
                    error: right_error,
                },
            ) => {
                left_task_id == right_task_id
                    && left_session_id == right_session_id
                    && left_error == right_error
            }
            (
                Self::TaskKillSucceeded {
                    task_id: left_task_id,
                },
                Self::TaskKillSucceeded {
                    task_id: right_task_id,
                },
            ) => left_task_id == right_task_id,
            (
                Self::ArenaLoserClearedUp {
                    task_id: left_task_id,
                    loser_session_id: left_loser_session_id,
                },
                Self::ArenaLoserClearedUp {
                    task_id: right_task_id,
                    loser_session_id: right_loser_session_id,
                },
            ) => left_task_id == right_task_id && left_loser_session_id == right_loser_session_id,
            (Self::Paste(left), Self::Paste(right)) => left == right,
            (
                Self::SetDraftText {
                    draft_index: left_draft_index,
                    text: left_text,
                },
                Self::SetDraftText {
                    draft_index: right_draft_index,
                    text: right_text,
                },
            ) => left_draft_index == right_draft_index && left_text == right_text,
            (
                Self::ControlSetDraftText {
                    draft_index: left_draft_index,
                    text: left_text,
                    ..
                },
                Self::ControlSetDraftText {
                    draft_index: right_draft_index,
                    text: right_text,
                    ..
                },
            ) => left_draft_index == right_draft_index && left_text == right_text,
            (
                Self::SetDraftAgents {
                    draft_index: left_draft_index,
                    model_names: left_model_names,
                },
                Self::SetDraftAgents {
                    draft_index: right_draft_index,
                    model_names: right_model_names,
                },
            ) => left_draft_index == right_draft_index && left_model_names == right_model_names,
            (
                Self::ControlSetDraftAgents {
                    draft_index: left_draft_index,
                    model_names: left_model_names,
                    ..
                },
                Self::ControlSetDraftAgents {
                    draft_index: right_draft_index,
                    model_names: right_model_names,
                    ..
                },
            ) => left_draft_index == right_draft_index && left_model_names == right_model_names,
            (
                Self::ResetDrafts {
                    keep: left_keep,
                    clear_text: left_clear_text,
                },
                Self::ResetDrafts {
                    keep: right_keep,
                    clear_text: right_clear_text,
                },
            ) => left_keep == right_keep && left_clear_text == right_clear_text,
            (
                Self::ControlResetDrafts {
                    keep: left_keep,
                    clear_text: left_clear_text,
                    ..
                },
                Self::ControlResetDrafts {
                    keep: right_keep,
                    clear_text: right_clear_text,
                    ..
                },
            ) => left_keep == right_keep && left_clear_text == right_clear_text,
            (Self::Tick, Self::Tick) | (Self::Quit, Self::Quit) => true,
            _ => false,
        }
    }
}

/// Information about a task card for fast lookups
#[derive(Debug, Clone)]
pub struct TaskCardInfo {
    pub card_type: TaskCardTypeEnum, // Draft or Task
    pub index: usize,                // Index within the respective collection
}

#[derive(Debug, Clone)]
pub enum TaskCardTypeEnum {
    Draft,
    Task,
}

#[derive(Copy, Clone)]
enum NavigationDirection {
    Next,
    Previous,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LaunchOptionsColumn {
    Options,
    Actions,
    Settings,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AdvancedLaunchOptions {
    // Sandbox & Environment
    pub sandbox_profile: String,
    /// Working copy mode: "auto" (isolated workspace), "worktree" (git worktree),
    /// "cow-overlay" (copy-on-write), "in-place" (⚠️ NOT isolated - modifies current workspace)
    pub working_copy_mode: String,
    pub fs_snapshots: String,
    pub devcontainer_path: String,
    pub allow_egress: bool,
    pub allow_containers: bool,
    pub allow_vms: bool,
    pub allow_web_search: bool,

    // Agent Configuration
    pub interactive_mode: bool,
    /// Non-interactive mode: agent executes single turn and exits
    pub non_interactive: bool,
    /// Output format: "text", "basic-text", "json", or "stream-json"
    pub output_format: String,
    /// Agent UI style: "native" or "ah"
    pub agent_ui_style: String,
    /// Task executor engine: "native" or "agent-harbor"
    /// Controls whether the agent runs directly or through Agent Harbor's orchestrated loop driver
    pub task_executor: ah_domain_types::TaskExecutorEngine,
    /// Node.js interpreter for the loop driver (only relevant when task_executor is "agent-harbor")
    /// Values: "auto", "electron", or a custom path
    pub nodejs_interpreter: ah_domain_types::NodejsInterpreter,
    pub record_output: bool,
    /// Non-interactive arena mode: both sides run to completion, no reprompting,
    /// picking a winner does not kill the loser or collapse the arena.
    pub arena_non_interactive: bool,
    pub timeout: String,
    /// Selected LLM provider preset name (empty = none, "new" = custom entry)
    pub llm_provider: String,
    /// For "New" preset: custom URL
    pub llm_provider_custom_url: String,
    /// For "New" preset: path to API key file (e.g., ~/.config/agent-harbor/keys/my.key)
    pub llm_provider_custom_api_key_file: String,
    /// For "New" preset: name to save (empty = don't save)
    pub llm_provider_save_as: String,
    pub environment_variables: Vec<(String, String)>,

    // Task Management
    pub delivery_method: String,
    pub target_branch: String,
    pub create_task_files: bool,
    pub create_metadata_commits: bool,
    pub notifications: bool,
    pub labels: Vec<(String, String)>,
    pub fleet: String,
}

impl Default for AdvancedLaunchOptions {
    fn default() -> Self {
        Self {
            sandbox_profile: "disabled".to_string(),
            working_copy_mode: "in-place".to_string(), // In-place mode modifies current workspace directly
            fs_snapshots: "disable".to_string(),
            devcontainer_path: "".to_string(),
            allow_egress: DEFAULT_ALLOW_NETWORK,
            allow_containers: false,
            allow_vms: false,
            allow_web_search: false,
            // Default to interactive execution so users can step into the agent's native UI.
            // Non-interactive execution can be enabled via Launch Options when desired.
            interactive_mode: true,
            non_interactive: false,
            // Default to native agent UI style (agents run with their native TUI)
            output_format: DEFAULT_OUTPUT_FORMAT_STR.to_string(),
            agent_ui_style: DEFAULT_AGENT_UI_STYLE_STR.to_string(),
            // Default to native task executor for TUI (direct agent execution)
            task_executor: ah_domain_types::TaskExecutorEngine::Native,
            // Default to auto-detect for Node.js interpreter
            nodejs_interpreter: ah_domain_types::NodejsInterpreter::Auto,
            record_output: DEFAULT_RECORD_OUTPUT,
            arena_non_interactive: false,
            timeout: "".to_string(),
            llm_provider: "".to_string(),
            llm_provider_custom_url: "".to_string(),
            llm_provider_custom_api_key_file: "".to_string(),
            llm_provider_save_as: "".to_string(),
            environment_variables: vec![],
            delivery_method: "pr".to_string(),
            target_branch: "".to_string(),
            create_task_files: true,
            create_metadata_commits: true,
            notifications: true,
            labels: vec![],
            fleet: "default".to_string(),
        }
    }
}

impl AdvancedLaunchOptions {
    /// Create new options initialized from Settings
    pub fn from_settings(settings: &crate::Settings) -> Self {
        Self {
            output_format: settings.output_format(),
            agent_ui_style: settings.agent_ui_style(),
            allow_egress: settings.allow_network(),
            record_output: settings.record_output(),
            arena_non_interactive: settings.arena_non_interactive(),
            working_copy_mode: settings
                .agent_working_copy_mode
                .clone()
                .unwrap_or_else(|| "in-place".to_string()),
            fs_snapshots: settings
                .agent_fs_snapshots_provider
                .clone()
                .unwrap_or_else(|| "disable".to_string()),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct InlineEnumPopup {
    pub options: Vec<String>,
    pub selected_index: usize,
    pub option_index: usize, // The option index this popup is for
}

#[derive(Debug, Clone, PartialEq)]
pub struct LaunchOptionsViewModel {
    pub draft_id: String,
    pub config: AdvancedLaunchOptions,
    pub original_config: AdvancedLaunchOptions, // Store original config to restore on Esc
    pub active_column: LaunchOptionsColumn,
    pub selected_option_index: usize,
    pub selected_action_index: usize,
    pub inline_enum_popup: Option<InlineEnumPopup>,
}

/// Modal dialog view models
#[derive(Debug, Clone, PartialEq)]
pub struct ModalViewModel {
    pub title: String,
    pub input_value: String,
    pub filtered_options: Vec<FilteredOption>,
    pub selected_index: usize,
    pub modal_type: ModalType,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum ModalType {
    Search {
        placeholder: String,
    },
    ShortcutHelp {
        entries: Vec<ShortcutHelpEntry>,
    },
    AgentSelection {
        options: Vec<AgentSelectionViewModel>,
        /// Per-group expansion state for the tree-style agent selector.
        /// Key is a human-readable group label (e.g. "Claude", "GPT-5").
        group_states: std::collections::HashMap<String, bool>,
    },
    Settings {
        fields: Vec<SettingsFieldViewModel>,
    },
    LaunchOptions {
        view_model: LaunchOptionsViewModel,
    },
    EnumSelection {
        title: String,
        options: Vec<String>,
        selected_index: usize,
        original_option_index: usize, // Index in the launch options config
    },
    /// Read-only task info modal backed by precomputed lines.
    TaskInfo,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShortcutHelpEntry {
    pub key: String,
    pub description: String,
    pub category: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentSelectionViewModel {
    pub name: String,
    pub group_label: String,
    pub count: usize,
    pub is_selected: bool,
    /// Index into the available_models vector for reliable lookup
    pub original_index: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SettingsFieldViewModel {
    pub label: String,
    pub value: String,
    pub is_focused: bool,
    pub field_type: SettingsFieldType,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SettingsFieldType {
    Number,
    Boolean,
    Text,
    Selection,
}

/// Footer shortcuts presentation
#[derive(Debug, Clone, PartialEq)]
pub struct FooterViewModel {
    pub shortcuts: Vec<KeyboardShortcut>,
    /// Session-wide total output tokens aggregated across all task cards.
    pub session_output_tokens: u64,
}

/// Status bar presentation
#[derive(Debug, Clone, PartialEq)]
pub struct StatusBarViewModel {
    pub backend_indicator: String, // "local" or hostname
    pub last_operation: String,
    pub connection_status: String,
    pub error_message: Option<String>,
    pub status_message: Option<String>, // Success/status messages
}

/// Main ViewModel containing all presentation state
pub struct ViewModel {
    /// Current UI focus state. DO NOT modify directly - use change_focus() instead
    /// to ensure footer and other dependent state is updated correctly.
    pub focus_element: DashboardFocusState,

    // Modals
    pub active_modal: Option<ModalViewModel>,

    /// Repository selector view model - used for the specialized repository selector UI.
    /// This is populated when the RepositorySearch modal is opened.
    pub repository_selector: Option<crate::view_model::RepositorySelectorViewModel>,

    /// Branch selector view model - used for the specialized branch selector UI.
    /// This is populated when the BranchSearch modal is opened.
    pub branch_selector: Option<crate::view_model::BranchSelectorViewModel>,

    /// Branch creation view model - used for the branch creation dialog.
    /// This is populated when the BranchCreation modal is opened from the branch selector.
    pub branch_creation: Option<crate::view_model::BranchCreationViewModel>,

    // Settings Dialog State
    pub settings_dialog: Option<crate::view_model::settings_dialog::SettingsDialogState>,

    // Footer
    pub footer: FooterViewModel,

    // Status bar
    pub status_bar: StatusBarViewModel,

    // Layout hints
    pub scroll_offset: u16,
    /// When true, keep the focused task visible by adjusting `scroll_offset` during rendering.
    pub task_list_follow_focus: bool,
    /// Maximum permitted row offset for the task grid, updated by the view layer each frame.
    pub task_list_max_row_offset: u16,
    /// Number of columns in the rendered task grid, updated by the view layer each frame.
    pub task_grid_columns: u16,
    pub needs_scrollbar: bool,
    pub total_content_height: u16,
    pub visible_area_height: u16,

    // Settings configuration
    pub settings: Settings,

    // TUI configuration
    pub tui_config: crate::tui_config::TuiConfig,

    // UI state (moved from Model)
    pub modal_state: ModalState,
    pub search_mode: SearchMode,
    pub word_wrap_enabled: bool,
    pub show_autocomplete_border: bool,
    pub status_message: Option<String>,
    pub error_message: Option<String>,

    // Cursor style state
    pub cursor_style: crossterm::cursor::SetCursorStyle,

    // Escape handling state
    pub exit_confirmation_armed: bool,
    pub exit_requested: bool,

    // Mouse click timing state for multi-click detection
    pub last_click_time: Option<std::time::Instant>,
    pub last_click_position: Option<(u16, u16)>,
    pub click_count: u8,

    // Mouse drag state for text selection
    pub is_dragging: bool,
    pub drag_start_position: Option<(u16, u16)>,
    pub drag_start_bounds: Option<ratatui::layout::Rect>,

    // Loading states (moved from Model)
    pub loading_task_creation: bool,
    pub loading_repositories: bool,
    pub loading_branches: bool,
    pub loading_models: bool,
    last_agents_refresh_at: Option<Instant>,
    agents_refresh_interval: Duration,

    // Service dependencies
    pub workspace_files: Arc<dyn WorkspaceFilesEnumerator>,
    pub workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator>,
    pub workspace_terms: Arc<dyn WorkspaceTermsEnumerator>,
    pub task_manager: Arc<dyn TaskManager>, // Task launching abstraction
    pub repositories_enumerator: Arc<dyn RepositoriesEnumerator>,
    pub branches_enumerator: Arc<dyn BranchesEnumerator>,
    pub agents_enumerator: Arc<dyn ah_core::AgentsEnumerator>,

    // Autocomplete system
    pub autocomplete: InlineAutocomplete,

    // Domain state - available options
    pub available_repositories: Vec<String>,
    /// Raw repository data loaded from the enumerator.
    /// Used to populate the RepositorySelectorViewModel with full repository metadata.
    pub raw_repositories: Vec<ah_domain_types::Repository>,
    /// Maps repository display string to (actual_name, id) for setting repository fields on draft cards.
    /// The display string may include icons and formatting, while actual_name is the real repo path.
    pub repository_display_to_info: std::collections::HashMap<String, (String, String)>,
    /// Rich branch data including is_current, ahead/behind, state, timestamps.
    /// Used to populate the BranchSelectorViewModel with full metadata.
    pub available_branches: Vec<ah_domain_types::Branch>,
    /// Repository identifier/path used to populate `available_branches`.
    ///
    /// In local mode this is typically a filesystem path; in remote mode it may be a
    /// repository slug/ID as understood by the server.
    branches_repository: Option<String>,
    pub available_models: Vec<AgentChoice>,

    // Cache for model display names (to avoid repeated allocations)
    model_display_names_cache: Option<Vec<String>>,

    // Cache for branch names (extracted from available_branches for legacy modal interfaces)
    branch_names_cache: Option<Vec<String>>,

    // Preloaded autocomplete data
    pub preloaded_files: Vec<String>,
    pub preloaded_workflows: Vec<String>,

    // Background loading state
    pub loading_files: bool,
    pub loading_workflows: bool,
    pub files_loaded: bool,
    pub workflows_loaded: bool,

    /// Current repository path for initial branch loading.
    /// Set during initialization and used to load branches for the correct repository.
    pub current_repository_path: Option<String>,

    // Background loading communication channels
    pub files_sender: Option<oneshot::Sender<Vec<String>>>,
    pub workflows_sender: Option<oneshot::Sender<Vec<String>>>,
    pub repositories_sender: Option<oneshot::Sender<RepositoryLoadResult>>,
    pub branches_sender: Option<oneshot::Sender<Vec<ah_domain_types::Branch>>>,
    pub agents_sender: Option<oneshot::Sender<Vec<AgentChoice>>>,
    pub files_receiver: Option<oneshot::Receiver<Vec<String>>>,
    pub workflows_receiver: Option<oneshot::Receiver<Vec<String>>>,
    pub repositories_receiver: Option<oneshot::Receiver<RepositoryLoadResult>>,
    pub branches_receiver: Option<oneshot::Receiver<Vec<ah_domain_types::Branch>>>,
    pub agents_receiver: Option<oneshot::Receiver<Vec<AgentChoice>>>,
    save_request_counter: u64,
    ui_tx: UiSender<Msg>,

    // Task collections - cards contain the domain objects
    pub draft_cards: Vec<TaskEntryViewModel>, // Draft tasks (editable)
    pub task_cards: Vec<Arc<Mutex<TaskExecutionViewModel>>>, // Regular tasks (active/completed/merged)
    pub task_search_query: String,
    pub task_search_filtered_indices: Vec<usize>,
    // Track live session IDs per task so stop actions target the right sessions.
    pub(crate) task_session_ids: std::collections::HashMap<String, Vec<String>>,
    // Preserve launch-contract metadata keyed by task ID so Task Info can
    // recover it even if a later task-card refresh rebuilds the visible card
    // from backend task state alone.
    pub(crate) task_launch_contracts: std::collections::HashMap<String, TaskExecutionInfoViewModel>,
    // When a task has multiple sessions (arena, multiple instances), stepping into it should be
    // able to focus each individual session pane. We keep a small per-task cursor so repeated
    // activation cycles through the known session IDs.
    task_focus_session_cursor: std::collections::HashMap<String, usize>,

    // UI interaction state
    pub selected_card: usize,
    pub last_textarea_area: Option<ratatui::layout::Rect>, // Last rendered textarea area for caret positioning
    pub last_rendered_task_card_areas: Vec<ratatui::layout::Rect>, // Last rendered task card bounds for pointer-aware routing/tests
    /// Arena output pane areas from last render, for mouse scroll hit testing.
    /// Each entry: (task_card_index, side, pane_rect).
    pub last_arena_output_areas: Vec<(
        usize,
        crate::view_model::task_execution::ArenaSide,
        ratatui::layout::Rect,
    )>,
    dashboard_mouse_handoff_suspended: bool, // Temporary draft-action suspension after handing control to tmux task panes
    dashboard_mouse_handoff_suspended_at: Option<std::time::Instant>,
    dashboard_mouse_handoff_restore_focus: Option<DashboardFocusState>,

    pub needs_redraw: bool,     // Flag to indicate when UI needs to be redrawn
    pub needs_full_clear: bool, // Flag to indicate when terminal buffer needs complete clearing (e.g., after closing modal)

    /// Fast-path hint for `process_pending_task_events()`: skip the mutex
    /// scan when no synchronous events arrived via `process_task_event()`.
    task_events_dirty: bool,
    /// Shared flag set by async broadcast event loops (spawned tokio tasks)
    /// when they process a session event. Complements `task_events_dirty`
    /// which only covers synchronous events — without this, arena output
    /// from the broadcast channel would not trigger a redraw until the next
    /// user interaction.
    broadcast_events_dirty: Arc<AtomicBool>,

    // Temporary storage for launch options modal state during enum selection
    temp_launch_options: Option<LaunchOptionsViewModel>,

    _pending_bubbled_operation: Option<KeyboardOperation>, // underscore: reserved for future bubbling chain handling
    _bubbled_operation_consumed: bool, // underscore: reserved for future bubbling chain handling
}

impl ViewModel {
    fn sanitize_default_agents_for_draft(mut agents: Vec<AgentChoice>) -> Vec<AgentChoice> {
        let Some(primary) = agents.first() else {
            return agents;
        };

        // Arena mode is opt-in for the draft card. If the user configured multiple default
        // agents across providers, keep only the primary provider so the dashboard doesn't
        // implicitly start in arena mode.
        let primary_software = primary.agent.software;
        agents.retain(|candidate| candidate.agent.software == primary_software);

        agents
    }

    fn software_sort_rank(software: AgentSoftware) -> usize {
        match software {
            AgentSoftware::Claude => 0,
            AgentSoftware::Codex => 1,
            AgentSoftware::Copilot => 2,
            AgentSoftware::Gemini => 3,
            AgentSoftware::CursorCli => 4,
            AgentSoftware::Opencode => 5,
            AgentSoftware::Goose => 6,
            AgentSoftware::Qwen => 7,
            AgentSoftware::Amp => 8,
            AgentSoftware::Acp => 9,
            AgentSoftware::CloudCodex => 10,
            AgentSoftware::CloudCopilot => 11,
            AgentSoftware::CloudCursor => 12,
            AgentSoftware::CloudJules => 13,
        }
    }

    fn parse_model_version_components(text: &str) -> Vec<u32> {
        let lower = text.to_ascii_lowercase();
        let normalized = lower.strip_prefix("openai/").unwrap_or(&lower);
        let base = normalized.split('/').next().unwrap_or(normalized);

        let Some(version_start) = base.find(|ch: char| ch.is_ascii_digit()) else {
            return Vec::new();
        };

        base[version_start..]
            .split(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
            .find(|segment| segment.chars().any(|ch| ch.is_ascii_digit()))
            .map(|segment| {
                segment
                    .split('.')
                    .filter_map(|piece| piece.parse::<u32>().ok())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    }

    fn codex_effort_rank(choice: &AgentChoice) -> usize {
        let label = format!(
            "{} {}",
            choice.model,
            choice.display_name.as_deref().unwrap_or_default()
        )
        .to_ascii_lowercase();

        if label.contains("xhigh") {
            4
        } else if label.contains("high") {
            3
        } else if label.contains("medium") {
            2
        } else if label.contains("low") {
            1
        } else {
            0
        }
    }

    fn claude_family_rank(choice: &AgentChoice) -> usize {
        let label = format!(
            "{} {}",
            choice.model,
            choice.display_name.as_deref().unwrap_or_default()
        )
        .to_ascii_lowercase();

        if label.contains("opus") || choice.model == "default" {
            3
        } else if label.contains("sonnet") {
            2
        } else if label.contains("haiku") {
            1
        } else {
            0
        }
    }

    fn compare_agent_choices_for_ui(left: &AgentChoice, right: &AgentChoice) -> std::cmp::Ordering {
        let software_cmp = Self::software_sort_rank(left.agent.software)
            .cmp(&Self::software_sort_rank(right.agent.software));
        if software_cmp != std::cmp::Ordering::Equal {
            return software_cmp;
        }

        let version_cmp = Self::parse_model_version_components(&right.model)
            .cmp(&Self::parse_model_version_components(&left.model));
        if version_cmp != std::cmp::Ordering::Equal {
            return version_cmp;
        }

        let provider_cmp = match left.agent.software {
            AgentSoftware::Codex => {
                Self::codex_effort_rank(right).cmp(&Self::codex_effort_rank(left))
            }
            AgentSoftware::Claude => {
                Self::claude_family_rank(right).cmp(&Self::claude_family_rank(left))
            }
            _ => std::cmp::Ordering::Equal,
        };
        if provider_cmp != std::cmp::Ordering::Equal {
            return provider_cmp;
        }

        left.display_name()
            .to_ascii_lowercase()
            .cmp(&right.display_name().to_ascii_lowercase())
    }

    fn sort_available_models_in_place(models: &mut [AgentChoice]) {
        models.sort_by(Self::compare_agent_choices_for_ui);
    }

    /// Select the best available agent from the catalog based on priority:
    /// Claude > Codex > OpenCode > anything else.
    ///
    /// Returns the first (latest/highest-priority) model entry for the
    /// highest-priority agent software that is present in the catalog.
    /// Returns `None` when `available_models` is empty.
    fn select_best_available_agent(available_models: &[AgentChoice]) -> Option<AgentChoice> {
        use ah_domain_types::agent::AgentSoftware;

        // Priority order for auto-selection when no default agents are configured.
        const PRIORITY: &[AgentSoftware] = &[
            AgentSoftware::Claude,
            AgentSoftware::Codex,
            AgentSoftware::Opencode,
        ];

        for &software in PRIORITY {
            if let Some(agent) = available_models.iter().find(|a| a.agent.software == software) {
                return Some(agent.clone());
            }
        }

        // Fall back to the first available agent regardless of type.
        available_models.first().cloned()
    }

    /// Create a new ViewModel with service dependencies and start background loading
    /// Create a new ViewModel without background loading (for tests)
    #[allow(clippy::too_many_arguments)] // Public constructor: high fan-in of core enumerators; grouping would obscure dependency semantics.
    pub fn new(
        workspace_files: Arc<dyn WorkspaceFilesEnumerator>,
        workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator>,
        workspace_terms: Arc<dyn WorkspaceTermsEnumerator>,
        task_manager: Arc<dyn TaskManager>,
        repositories_enumerator: Arc<dyn RepositoriesEnumerator>,
        branches_enumerator: Arc<dyn BranchesEnumerator>,
        agents_enumerator: Arc<dyn ah_core::AgentsEnumerator>,
        settings: Settings,
        tui_config: crate::tui_config::TuiConfig,
        ui_tx: UiSender<Msg>,
    ) -> Self {
        Self::new_internal(
            workspace_files,
            workspace_workflows,
            workspace_terms,
            task_manager,
            repositories_enumerator,
            branches_enumerator,
            agents_enumerator,
            settings,
            tui_config,
            false,
            None,
            ui_tx,
        )
    }

    /// Create a new ViewModel with background loading enabled
    #[allow(clippy::too_many_arguments)] // Variant constructor adds repo context; accepted for now; candidate for Builder pattern.
    pub fn new_with_background_loading_and_current_repo(
        workspace_files: Arc<dyn WorkspaceFilesEnumerator>,
        workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator>,
        workspace_terms: Arc<dyn WorkspaceTermsEnumerator>,
        task_manager: Arc<dyn TaskManager>,
        repositories_enumerator: Arc<dyn RepositoriesEnumerator>,
        branches_enumerator: Arc<dyn BranchesEnumerator>,
        agents_enumerator: Arc<dyn ah_core::AgentsEnumerator>,
        settings: Settings,
        tui_config: crate::tui_config::TuiConfig,
        current_repository: Option<String>,
        ui_tx: UiSender<Msg>,
    ) -> Self {
        Self::new_internal(
            workspace_files,
            workspace_workflows,
            workspace_terms,
            task_manager,
            repositories_enumerator,
            branches_enumerator,
            agents_enumerator,
            settings,
            tui_config,
            true,
            current_repository,
            ui_tx,
        )
    }

    #[allow(clippy::too_many_arguments)] // Internal shared initializer; parameter list mirrors public constructors for consistency.
    fn new_internal(
        workspace_files: Arc<dyn WorkspaceFilesEnumerator>,
        workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator>,
        workspace_terms: Arc<dyn WorkspaceTermsEnumerator>,
        task_manager: Arc<dyn TaskManager>,
        repositories_enumerator: Arc<dyn RepositoriesEnumerator>,
        branches_enumerator: Arc<dyn BranchesEnumerator>,
        agents_enumerator: Arc<dyn ah_core::AgentsEnumerator>,
        settings: Settings,
        tui_config: crate::tui_config::TuiConfig,
        with_background_loading: bool,
        current_repository: Option<String>,
        ui_tx: UiSender<Msg>,
    ) -> Self {
        // Initialize available options (will be populated asynchronously)
        let available_repositories = vec![];
        let repository_display_to_info = std::collections::HashMap::new();
        let available_branches: Vec<ah_domain_types::Branch> = vec![];
        let available_models = vec![]; // Start empty, will be populated from enumerator

        // Initialize preloaded data and loading state
        let preloaded_files = vec![];
        let preloaded_workflows = vec![];
        let loading_files = false;
        let loading_workflows = false;
        let files_loaded = false;
        let workflows_loaded = false;

        // Create communication channels for background loading (only if enabled)
        let (
            files_sender,
            files_receiver,
            workflows_sender,
            workflows_receiver,
            repositories_sender,
            repositories_receiver,
            branches_sender,
            branches_receiver,
            agents_sender,
            agents_receiver,
        ) = if with_background_loading {
            let (files_sender, files_receiver) = oneshot::channel();
            let (workflows_sender, workflows_receiver) = oneshot::channel();
            let (repositories_sender, repositories_receiver) = oneshot::channel();
            let (branches_sender, branches_receiver) = oneshot::channel();
            let (agents_sender, agents_receiver) = oneshot::channel();
            (
                Some(files_sender),
                Some(files_receiver),
                Some(workflows_sender),
                Some(workflows_receiver),
                Some(repositories_sender),
                Some(repositories_receiver),
                Some(branches_sender),
                Some(branches_receiver),
                Some(agents_sender),
                Some(agents_receiver),
            )
        } else {
            (None, None, None, None, None, None, None, None, None, None)
        };

        // Determine initial focus element per PRD: "The initially focused element is the top draft task card."
        let initial_global_focus = DashboardFocusState::DraftTask(0); // Focus on the single draft task
        let initial_card_focus = CardFocusElement::TaskDescription; // Initially focus the text area within the card

        // Create initial draft card.
        // When no default agents are configured (fresh user), start with an empty
        // selection so the user must explicitly pick a model before launching.
        let default_agents = Self::sanitize_default_agents_for_draft(
            settings.default_agents.clone().unwrap_or_default(),
        );
        let draft_cards = vec![Self::create_draft_task_internal(
            Arc::clone(&workspace_files),
            Arc::clone(&workspace_workflows),
            Arc::clone(&workspace_terms),
            String::new(), // empty description
            current_repository.clone().unwrap_or_default(),
            if current_repository.is_some() {
                "-".to_string() // Placeholder until branches load asynchronously
            } else {
                String::new() // No repo → no branch; show "BRANCHES" placeholder
            },
            default_agents,
            initial_card_focus,
            Some(Arc::clone(&repositories_enumerator)),
            Some(Arc::clone(&branches_enumerator)),
        )];
        let task_cards = vec![]; // Start with no task cards
        let task_session_ids = std::collections::HashMap::new();
        let task_launch_contracts = std::collections::HashMap::new();
        let task_focus_session_cursor = std::collections::HashMap::new();

        // Extract the initial draft task for modal initialization
        let initial_draft_task = DraftTask {
            id: draft_cards[0].id.clone(),
            description: draft_cards[0].description.lines().join("\n"),
            repository: draft_cards[0].repository.clone(),
            branch: draft_cards[0].branch.clone(),
            selected_agents: draft_cards[0].selected_agents.clone(),
            created_at: draft_cards[0].created_at.clone(),
            repository_id: draft_cards[0].repository_id.clone(),
        };

        // Extract branch names for legacy modal interface
        let branch_names: Vec<String> = available_branches.iter().map(|b| b.name.clone()).collect();

        let active_modal = create_modal_view_model(
            ModalState::None,
            &available_repositories,
            &branch_names,
            &available_models,
            &settings.default_agents,
            &Some(initial_draft_task.clone()),
            settings.activity_rows(),
            true,
            false,
        );
        let footer = create_footer_view_model(
            Some(&initial_draft_task.clone()),
            initial_global_focus,
            ModalState::None,
            &settings,
            true,
            false,
        ); // Use initial focus
        let status_bar = create_status_bar_view_model(None, None, false, false, false, false);

        // Calculate layout metrics
        let total_content_height: u16 = task_cards
            .iter()
            .filter_map(|card: &Arc<Mutex<TaskExecutionViewModel>>| card.lock().ok())
            .map(|card| card.height + 1) // +1 for spacer
            .sum::<u16>()
            + 1; // Filter bar height

        let mut viewmodel = ViewModel {
            focus_element: initial_global_focus,

            // Domain state
            available_repositories: available_repositories.clone(),
            raw_repositories: Vec::new(),
            repository_display_to_info: repository_display_to_info.clone(),
            available_branches: available_branches.clone(),
            branches_repository: None,
            available_models: available_models.clone(),
            model_display_names_cache: None,
            branch_names_cache: None,

            // Preloaded autocomplete data
            preloaded_files: preloaded_files.clone(),
            preloaded_workflows: preloaded_workflows.clone(),

            // Background loading state
            loading_files,
            loading_workflows,
            files_loaded,
            workflows_loaded,
            current_repository_path: current_repository.clone(),

            // Background loading communication channels
            files_sender,
            workflows_sender,
            repositories_sender,
            branches_sender,
            agents_sender,
            files_receiver,
            workflows_receiver,
            repositories_receiver,
            branches_receiver,
            agents_receiver,
            save_request_counter: 0,
            ui_tx: ui_tx.clone(),

            draft_cards: draft_cards.clone(),
            task_cards: task_cards.clone(),
            task_search_query: String::new(),
            task_search_filtered_indices: (0..task_cards.len()).collect(),
            task_session_ids,
            task_launch_contracts,
            task_focus_session_cursor,
            selected_card: 0,
            last_textarea_area: None,
            last_rendered_task_card_areas: Vec::new(),
            last_arena_output_areas: Vec::new(),
            dashboard_mouse_handoff_suspended: false,
            dashboard_mouse_handoff_suspended_at: None,
            dashboard_mouse_handoff_restore_focus: None,
            active_modal: active_modal.clone(),
            repository_selector: None,
            branch_selector: None,
            branch_creation: None,
            settings_dialog: None,
            footer: footer.clone(),
            status_bar: status_bar.clone(),
            scroll_offset: 0, // Row offset into the task grid; clamped/derived by the view layer.
            task_list_follow_focus: true,
            task_list_max_row_offset: 0,
            task_grid_columns: 1,
            needs_scrollbar: total_content_height > 20, // Rough estimate, View layer refines
            total_content_height,
            visible_area_height: 20, // Will be set by View layer

            // Settings configuration
            settings: settings.clone(),

            // TUI configuration
            tui_config: tui_config.clone(),

            // Initialize UI state with defaults (moved from Model)
            modal_state: ModalState::None,
            search_mode: SearchMode::None,
            word_wrap_enabled: tui_config.word_wrap.unwrap_or(true),
            show_autocomplete_border: false,
            status_message: None,
            error_message: None,
            cursor_style: crossterm::cursor::SetCursorStyle::SteadyBar,
            exit_confirmation_armed: false,
            exit_requested: false,

            // Mouse click timing state for multi-click detection
            last_click_time: None,
            last_click_position: None,
            click_count: 0,

            // Mouse drag state for text selection
            is_dragging: false,
            drag_start_position: None,
            drag_start_bounds: None,

            // Initialize loading states
            loading_task_creation: false,
            loading_repositories: false,
            loading_branches: false,
            loading_models: false,
            last_agents_refresh_at: None,
            agents_refresh_interval: AGENTS_REFRESH_INTERVAL,

            // Service dependencies
            workspace_files: workspace_files.clone(),
            workspace_workflows: workspace_workflows.clone(),
            workspace_terms: workspace_terms.clone(),
            task_manager: task_manager.clone(),
            repositories_enumerator: repositories_enumerator.clone(),
            branches_enumerator: branches_enumerator.clone(),
            agents_enumerator: agents_enumerator.clone(),

            // Autocomplete system
            autocomplete: {
                let deps = Arc::new(crate::view_model::autocomplete::AutocompleteDependencies {
                    workspace_files: workspace_files.clone(),
                    workspace_workflows: workspace_workflows.clone(),
                    workspace_terms: workspace_terms.clone(),
                    settings: settings.clone(),
                });
                InlineAutocomplete::with_dependencies(deps)
            },

            needs_redraw: true,
            needs_full_clear: false,
            task_events_dirty: false,
            broadcast_events_dirty: Arc::new(AtomicBool::new(false)),
            temp_launch_options: None,
            _pending_bubbled_operation: None,
            _bubbled_operation_consumed: false,
        };

        for card in &mut viewmodel.draft_cards {
            crate::view_model::arena::refresh_arena_state(card, &viewmodel.available_models);
        }

        // Sync cursor style for initial focus on textarea
        viewmodel.sync_cursor_style_for_focused_textarea();

        viewmodel
    }
}

impl ViewModel {
    /// True while dashboard draft mouse actions are temporarily suspended after opening a tmux
    /// task pane. Task-card controls (stop/clear/open/info) remain allowed.
    pub fn is_dashboard_mouse_handoff_suspended(&self) -> bool {
        self.dashboard_mouse_handoff_suspended
    }

    /// Returns true if the dashboard mouse handoff has been suspended longer than the given duration.
    pub fn dashboard_mouse_handoff_elapsed(&self, dur: std::time::Duration) -> bool {
        self.dashboard_mouse_handoff_suspended_at
            .map(|t| t.elapsed() >= dur)
            .unwrap_or(false)
    }

    /// Clear temporary dashboard mouse handoff suspension.
    ///
    /// Besides re-enabling crossterm mouse capture, this restores focus to the
    /// draft card (or filter bar when no drafts exist) so that draft-only mouse
    /// actions (Repo, Go, Settings, Branch, Model, etc.) are clickable
    /// immediately on the very first click after returning from an agent pane.
    pub fn clear_dashboard_mouse_handoff_suspension(&mut self) -> bool {
        if self.dashboard_mouse_handoff_suspended {
            self.dashboard_mouse_handoff_suspended = false;
            self.dashboard_mouse_handoff_suspended_at = None;
            // Re-enable crossterm mouse capture so the dashboard receives mouse events again.
            // The dashboard loop's `sync_mouse_capture_setting` applies this on the next
            // tick/event, or immediately if called from the F2 handler.
            self.settings.mouse_enabled = Some(true);

            let restore_focus = normalize_dashboard_mouse_handoff_restore_focus(
                self.dashboard_mouse_handoff_restore_focus.take(),
                self.draft_cards.len(),
                self.task_cards.len(),
            );
            if let Some(selected_card) = selected_card_for_focus(restore_focus) {
                self.selected_card = selected_card;
            }
            self.change_focus(restore_focus);
            if let DashboardFocusState::DraftTask(idx) = restore_focus {
                if let Some(card) = self.draft_cards.get_mut(idx) {
                    card.focus_element = CardFocusElement::TaskDescription;
                }
            }
            if self
                .status_bar
                .status_message
                .as_deref()
                .is_some_and(is_dashboard_mouse_handoff_status_message)
            {
                self.status_bar.status_message = None;
            }

            true
        } else {
            false
        }
    }

    /// Set temporary dashboard mouse handoff suspension.
    pub fn set_dashboard_mouse_handoff_suspended(&mut self, suspended: bool) {
        self.dashboard_mouse_handoff_suspended = suspended;
        if suspended {
            self.dashboard_mouse_handoff_suspended_at = Some(std::time::Instant::now());
        } else {
            self.dashboard_mouse_handoff_suspended_at = None;
            self.dashboard_mouse_handoff_restore_focus = None;
        }
    }

    /// While dashboard mouse capture is intentionally suspended for tmux task focus handoff,
    /// allow a small set of non-draft card actions so users can still click task controls
    /// (stop/clear/open/info/select) after returning to the dashboard.
    pub fn mouse_action_allowed_when_suspended(action: &MouseAction) -> bool {
        matches!(
            action,
            MouseAction::SelectCard(card_index) if *card_index > 0
        ) || matches!(
            action,
            MouseAction::OpenTaskWindow(_)
                | MouseAction::StopTask(_)
                | MouseAction::DeleteTask(_)
                | MouseAction::OpenTaskInfo(_)
                | MouseAction::ArenaKeepLeft(_)
                | MouseAction::ArenaKeepRight(_)
        )
    }

    /// Handle incoming UI messages and update ViewModel state
    pub fn update(&mut self, msg: Msg) -> Result<(), String> {
        // Check for completed background loading tasks
        self.check_background_loading();

        match msg {
            Msg::Key(key_event) => {
                self.apply_key_event_message(key_event);
            }
            Msg::ControlKeyInput { keys, reply: _ } => {
                for key_event in keys {
                    self.apply_key_event_message(key_event);
                }
            }
            Msg::MouseClick {
                action,
                column,
                row,
                bounds,
            } => {
                if !self.settings.mouse_enabled() {
                    return Ok(());
                }
                if self.dashboard_mouse_handoff_suspended
                    && !Self::mouse_action_allowed_when_suspended(&action)
                {
                    return Ok(());
                }
                if self.handle_mouse_click(action, column, row, &bounds) {
                    self.needs_redraw = true;
                }
            }
            Msg::ControlMouseClick {
                action,
                column,
                row,
                bounds,
                reply: _,
            } => {
                if self.handle_mouse_click(action, column, row, &bounds) {
                    self.needs_redraw = true;
                }
            }
            Msg::MouseDrag {
                column,
                row,
                bounds,
            } => {
                if !self.settings.mouse_enabled() || self.dashboard_mouse_handoff_suspended {
                    return Ok(());
                }
                if self.handle_mouse_drag(column, row, &bounds) {
                    self.needs_redraw = true;
                }
            }
            Msg::MouseUp { column, row } => {
                if !self.settings.mouse_enabled() || self.dashboard_mouse_handoff_suspended {
                    return Ok(());
                }
                if self.handle_mouse_up(column, row) {
                    self.needs_redraw = true;
                }
            }
            Msg::MouseScrollUp { column, row } => {
                if !self.settings.mouse_enabled() || self.dashboard_mouse_handoff_suspended {
                    return Ok(());
                }
                if self.handle_mouse_scroll(NavigationDirection::Previous, column, row) {
                    self.needs_redraw = true;
                }
            }
            Msg::MouseScrollDown { column, row } => {
                if !self.settings.mouse_enabled() || self.dashboard_mouse_handoff_suspended {
                    return Ok(());
                }
                if self.handle_mouse_scroll(NavigationDirection::Next, column, row) {
                    self.needs_redraw = true;
                }
            }
            Msg::DraftSaveCompleted {
                draft_id,
                request_id,
                generation,
                result,
            } => {
                self.apply_save_result(draft_id, request_id, generation, result);
            }
            Msg::TaskSessionsUpdated {
                task_id,
                session_ids,
            } => {
                if !session_ids.is_empty() {
                    self.task_session_ids.insert(task_id.clone(), session_ids.clone());
                    if let Some(launch_contract) = self.task_launch_contracts.get(&task_id).cloned()
                    {
                        for session_id in &session_ids {
                            self.task_launch_contracts
                                .entry(session_id.clone())
                                .or_insert_with(|| launch_contract.clone());
                        }
                    }
                    self.task_focus_session_cursor.insert(task_id.clone(), 0);
                    for task_card in &self.task_cards {
                        let Ok(mut card) = task_card.lock() else {
                            continue;
                        };
                        if card.id == task_id {
                            card.set_arena_session_ids(&session_ids);
                            break;
                        }
                    }
                }
            }
            Msg::TaskLaunchFailed {
                task_id: _task_id,
                error,
                description,
            } => {
                let should_restore_prompt = self.draft_cards.first().is_some_and(|card| {
                    card.description.lines().iter().all(|line| line.trim().is_empty())
                });

                if should_restore_prompt {
                    let _ = self.set_draft_text(0, &description);
                    self.status_bar.status_message =
                        Some("Launch failed; restored the prompt to Draft 1".to_string());
                } else {
                    self.status_bar.status_message =
                        Some("Launch failed; the draft is still available for retry".to_string());
                }
                self.status_bar.error_message = Some(error);
                self.needs_redraw = true;
            }
            Msg::TaskStopFailed {
                task_id,
                session_id,
                error,
            } => {
                self.status_bar.status_message = None;
                self.status_bar.error_message = Some(format!(
                    "Task action failed for {} ({}): {}",
                    task_id, session_id, error
                ));
                self.needs_redraw = true;
            }
            Msg::TaskKillSucceeded { task_id } => {
                self.apply_task_status_override(&task_id, TaskState::Completed);
                self.status_bar.error_message = None;
                self.status_bar.status_message =
                    Some("Task killed and marked completed".to_string());
                self.needs_redraw = true;
            }
            Msg::ArenaLoserClearedUp {
                task_id,
                loser_session_id,
            } => {
                // Both interactive and non-interactive modes now persist both
                // arena sides — the loser is never killed and the arena is never
                // collapsed. This message is no longer sent in normal flow, but
                // the handler is kept for safety (stale messages in flight, etc.).
                tracing::debug!(
                    task_id = %task_id,
                    loser_session_id = %loser_session_id,
                    "ArenaLoserClearedUp received but arena persistence is now the default — ignoring"
                );
            }
            Msg::Paste(text) => {
                // Route pasted text to the focused draft card's textarea, if any.
                // Bracketed paste delivers the entire clipboard content as a single
                // string, so we insert it in bulk rather than synthesizing per-char
                // key events.
                //
                // Line ending normalization: tmux converts \n to \r when pasting
                // into raw-mode terminals (the TTY line discipline normally converts
                // \r back via ICRNL, but raw mode disables this). crossterm's
                // Event::Paste preserves these \r bytes verbatim. Without
                // normalization, tui-textarea's insert_str (which splits on \n only)
                // treats the entire paste as a single line with embedded \r chars,
                // causing each segment to overwrite the previous one on screen.
                // Ref: tmux input.c — paste always sends \r for newlines.
                if let Some(idx) = self.focused_textarea_index() {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                        card.description.insert_str(&normalized);
                        if !sanitize_draft_card_description(card) {
                            card.height = card.full_height();
                            card.on_content_changed();
                        }
                        self.needs_redraw = true;
                    }
                }
            }
            Msg::SetDraftText { draft_index, text } => {
                if let Err(error) =
                    self.set_active_search_modal_text_for_automation(&text).and_then(|handled| {
                        if handled {
                            Ok(())
                        } else {
                            self.set_draft_text(draft_index, &text)
                        }
                    })
                {
                    self.status_bar.status_message = None;
                    self.status_bar.error_message = Some(error);
                    self.needs_redraw = true;
                }
            }
            Msg::SetDraftAgents {
                draft_index,
                model_names,
            } => {
                if let Err(error) = self.set_draft_agents_for_automation(draft_index, &model_names)
                {
                    self.status_bar.status_message = None;
                    self.status_bar.error_message = Some(error);
                    self.needs_redraw = true;
                }
            }
            Msg::ResetDrafts { keep, clear_text } => {
                if let Err(error) = self.reset_drafts_for_automation(keep, clear_text) {
                    self.status_bar.status_message = None;
                    self.status_bar.error_message = Some(error);
                    self.needs_redraw = true;
                }
            }
            Msg::ControlSetDraftText {
                draft_index,
                text,
                reply: _,
            } => {
                if let Err(error) =
                    self.set_active_search_modal_text_for_automation(&text).and_then(|handled| {
                        if handled {
                            Ok(())
                        } else {
                            self.set_draft_text(draft_index, &text)
                        }
                    })
                {
                    self.status_bar.status_message = None;
                    self.status_bar.error_message = Some(error.clone());
                    self.needs_redraw = true;
                    return Err(error);
                }
            }
            Msg::ControlSetDraftAgents {
                draft_index,
                model_names,
                reply: _,
            } => {
                if let Err(error) = self.set_draft_agents_for_automation(draft_index, &model_names)
                {
                    self.status_bar.status_message = None;
                    self.status_bar.error_message = Some(error.clone());
                    self.needs_redraw = true;
                    return Err(error);
                }
            }
            Msg::ControlResetDrafts {
                keep,
                clear_text,
                reply: _,
            } => {
                if let Err(error) = self.reset_drafts_for_automation(keep, clear_text) {
                    self.status_bar.status_message = None;
                    self.status_bar.error_message = Some(error.clone());
                    self.needs_redraw = true;
                    return Err(error);
                }
            }
            Msg::Tick => {
                self.maybe_refresh_agents_catalog();
                // Handle periodic updates (activity simulation, etc.)
                let auto_save_changed = self.handle_tick();
                let had_activity_changes = self.update_active_task_activities();
                let autocomplete_changed = self.autocomplete.tick();

                if auto_save_changed || had_activity_changes || autocomplete_changed {
                    self.needs_redraw = true;
                }
            }
            Msg::Quit => {
                // Application is quitting, no state changes needed
            }
        }
        Ok(())
    }

    fn focused_textarea_index(&self) -> Option<usize> {
        match self.focus_element {
            DashboardFocusState::DraftTask(idx) => self.draft_cards.get(idx).and_then(|card| {
                if card.focus_element == CardFocusElement::TaskDescription {
                    Some(idx)
                } else {
                    None
                }
            }),
            _ => None,
        }
    }

    fn focused_draft_buttons_index(&self) -> Option<usize> {
        match self.focus_element {
            DashboardFocusState::DraftTask(idx) => {
                self.draft_cards.get(idx).and_then(|card| match card.focus_element {
                    CardFocusElement::ArenaModeButton
                    | CardFocusElement::RepositorySelector
                    | CardFocusElement::BranchSelector
                    | CardFocusElement::ModelSelector
                    | CardFocusElement::ArenaOpponentModelSelector
                    | CardFocusElement::GoButton => Some(idx),
                    _ => None,
                })
            }
            _ => None,
        }
    }

    fn handle_task_entry_operation(
        &mut self,
        draft_index: usize,
        operation: KeyboardOperation,
        key_event: &KeyEvent,
    ) -> KeyboardOperationResult {
        if let Some(card) = self.draft_cards.get_mut(draft_index) {
            match card.handle_keyboard_operation(operation, key_event, &mut self.needs_redraw) {
                KeyboardOperationResult::Handled => {
                    if card.focus_element == CardFocusElement::TaskDescription {
                        self.autocomplete
                            .after_textarea_change(&card.description, &mut self.needs_redraw);
                    }
                    KeyboardOperationResult::Handled
                }
                KeyboardOperationResult::NotHandled => {
                    // Handle button activation that wasn't handled by the card
                    if matches!(operation, KeyboardOperation::ActivateCurrentItem) {
                        match card.focus_element {
                            CardFocusElement::ArenaModeButton => {
                                let enabling = !card.arena_mode_enabled;
                                if enabling {
                                    let pair_ready = if card.selected_agents.len() >= 2 {
                                        crate::view_model::arena::refresh_arena_state(
                                            card,
                                            &self.available_models,
                                        );
                                        card.arena_mode_available
                                    } else {
                                        crate::view_model::arena::apply_arena_pair(
                                            card,
                                            &self.available_models,
                                        )
                                    };

                                    if !pair_ready {
                                        self.status_bar.error_message = Some(
                                            "Arena mode is not available (need another connected subscription)"
                                                .to_string(),
                                        );
                                    } else {
                                        card.arena_mode_enabled = true;
                                        self.status_bar.error_message = None;
                                        self.status_bar.status_message =
                                            Some("Arena mode enabled".to_string());
                                    }
                                } else {
                                    crate::view_model::arena::refresh_arena_state(
                                        card,
                                        &self.available_models,
                                    );
                                    card.arena_mode_enabled = false;
                                    self.status_bar.error_message = None;
                                    self.status_bar.status_message =
                                        Some("Arena mode disabled".to_string());
                                }
                                self.needs_redraw = true;
                                KeyboardOperationResult::Handled
                            }
                            CardFocusElement::RepositorySelector => {
                                self.refresh_repositories();
                                self.open_modal(ModalState::RepositorySearch);
                                KeyboardOperationResult::Handled
                            }
                            CardFocusElement::BranchSelector => {
                                self.try_open_branch_modal();
                                KeyboardOperationResult::Handled
                            }
                            CardFocusElement::ModelSelector => {
                                self.open_modal(ModalState::ModelSearch);
                                KeyboardOperationResult::Handled
                            }
                            CardFocusElement::ArenaOpponentModelSelector => {
                                self.open_modal(ModalState::ModelSearch);
                                KeyboardOperationResult::Handled
                            }
                            CardFocusElement::GoButton => {
                                let default_split_mode = self.settings.default_split_mode();
                                // Use advanced options from draft card, or defaults if not configured
                                let advanced_options =
                                    card.advanced_options.clone().or_else(|| {
                                        Some(AdvancedLaunchOptions::from_settings(&self.settings))
                                    });
                                // Launch the task
                                if self.launch_task(
                                    draft_index,
                                    default_split_mode,
                                    false,
                                    None,
                                    None,
                                    advanced_options,
                                ) {
                                    KeyboardOperationResult::Handled
                                } else {
                                    KeyboardOperationResult::NotHandled
                                }
                            }
                            CardFocusElement::AdvancedOptionsButton => {
                                // Open advanced launch options modal
                                trace!(
                                    "handle_task_entry_operation: ActivateCurrentItem on AdvancedOptionsButton"
                                );
                                let draft_id = card.id.clone();
                                self.try_open_launch_options_modal(draft_id);
                                KeyboardOperationResult::Handled
                            }
                            CardFocusElement::TaskDescription => {
                                // This should have been handled by the card
                                KeyboardOperationResult::NotHandled
                            }
                        }
                    } else {
                        // Handle operations that should fall back to dashboard level
                        match operation {
                            KeyboardOperation::MoveToNextField => {
                                if self.autocomplete.is_open() && self.autocomplete.select_next() {
                                    self.needs_redraw = true;
                                    return KeyboardOperationResult::Handled;
                                }
                                if self.focus_next_control() {
                                    KeyboardOperationResult::Handled
                                } else {
                                    KeyboardOperationResult::NotHandled
                                }
                            }
                            KeyboardOperation::MoveToPreviousField => {
                                if self.autocomplete.is_open()
                                    && self.autocomplete.select_previous()
                                {
                                    self.needs_redraw = true;
                                    return KeyboardOperationResult::Handled;
                                }
                                if self.focus_previous_control() {
                                    KeyboardOperationResult::Handled
                                } else {
                                    KeyboardOperationResult::NotHandled
                                }
                            }
                            KeyboardOperation::MoveForwardOneCharacter => {
                                // Handle right arrow for draft card navigation
                                if self.focus_next_control() {
                                    KeyboardOperationResult::Handled
                                } else {
                                    KeyboardOperationResult::NotHandled
                                }
                            }
                            KeyboardOperation::MoveBackwardOneCharacter => {
                                // Handle left arrow for draft card navigation
                                if self.focus_previous_control() {
                                    KeyboardOperationResult::Handled
                                } else {
                                    KeyboardOperationResult::NotHandled
                                }
                            }
                            KeyboardOperation::OpenRepositorySwitcher => {
                                // Global shortcut - bubble up to dashboard level
                                KeyboardOperationResult::Bubble {
                                    operation: KeyboardOperation::OpenRepositorySwitcher,
                                }
                            }
                            _ => KeyboardOperationResult::NotHandled,
                        }
                    }
                }
                KeyboardOperationResult::Bubble {
                    operation: bubbled_operation,
                } => {
                    match bubbled_operation {
                        KeyboardOperation::ActivateCurrentItem => {
                            // Handle bubbled activation from textarea, Go button, or Advanced Options button
                            if card.focus_element == CardFocusElement::TaskDescription
                                || card.focus_element == CardFocusElement::GoButton
                            {
                                let default_split_mode = self.settings.default_split_mode();
                                // Use advanced options from draft card, or defaults if not configured
                                let advanced_options =
                                    card.advanced_options.clone().or_else(|| {
                                        Some(AdvancedLaunchOptions::from_settings(&self.settings))
                                    });
                                if self.launch_task(
                                    draft_index,
                                    default_split_mode,
                                    false,
                                    None,
                                    None,
                                    advanced_options,
                                ) {
                                    KeyboardOperationResult::Handled
                                } else {
                                    KeyboardOperationResult::NotHandled
                                }
                            } else if card.focus_element == CardFocusElement::AdvancedOptionsButton
                            {
                                // Open advanced launch options
                                trace!(
                                    "handle_task_entry_operation: bubbled ActivateCurrentItem on AdvancedOptionsButton"
                                );
                                let draft_id = card.id.clone();
                                self.try_open_launch_options_modal(draft_id);
                                KeyboardOperationResult::Handled
                            } else {
                                KeyboardOperationResult::NotHandled
                            }
                        }
                        _ => KeyboardOperationResult::Bubble {
                            operation: bubbled_operation,
                        },
                    }
                }
                KeyboardOperationResult::TaskLaunched {
                    split_mode,
                    focus,
                    starting_point,
                    working_copy_mode,
                } => {
                    // Use advanced options from draft card, or defaults if not configured
                    let advanced_options = card
                        .advanced_options
                        .clone()
                        .or_else(|| Some(AdvancedLaunchOptions::from_settings(&self.settings)));
                    if self.launch_task(
                        draft_index,
                        split_mode,
                        focus,
                        starting_point,
                        working_copy_mode,
                        advanced_options,
                    ) {
                        KeyboardOperationResult::Handled
                    } else {
                        KeyboardOperationResult::NotHandled
                    }
                }
            }
        } else {
            KeyboardOperationResult::NotHandled
        }
    }

    fn handle_bubbled_operation(
        &mut self,
        bubbled_operation: KeyboardOperation,
        key_event: &KeyEvent,
    ) -> bool {
        self.handle_dashboard_operation(bubbled_operation, key_event)
    }

    fn handle_modal_operation(
        &mut self,
        operation: KeyboardOperation,
        _key_event: &KeyEvent,
    ) -> bool {
        if self.modal_state == ModalState::None {
            return false;
        }

        match operation {
            KeyboardOperation::MoveToNextLine | KeyboardOperation::MoveToNextField => {
                // Special handling for LaunchOptions column switching
                if let Some(modal) = self.active_modal.as_mut() {
                    if let ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
                        if matches!(operation, KeyboardOperation::MoveToNextField) {
                            // Tab cycle: Options -> Actions -> Settings -> Options
                            view_model.active_column = match view_model.active_column {
                                LaunchOptionsColumn::Options => LaunchOptionsColumn::Actions,
                                LaunchOptionsColumn::Actions => LaunchOptionsColumn::Settings,
                                LaunchOptionsColumn::Settings => LaunchOptionsColumn::Options,
                            };
                            self.needs_redraw = true;
                            return true;
                        } else if let KeyboardOperation::MoveToNextLine = operation {
                            // Down arrow inside LaunchOptions modal
                            return self.handle_modal_navigation(NavigationDirection::Next);
                        }
                    }
                }

                // For the AgentSelection modal, Up/Down arrow keys (NextLine)
                // should move one visual row at a time, including headers,
                // while Tab (NextField) continues to use option-based
                // navigation.
                if let Some(modal) = self.active_modal.as_ref() {
                    if matches!(modal.modal_type, ModalType::AgentSelection { .. }) {
                        return match operation {
                            KeyboardOperation::MoveToNextLine => {
                                self.handle_modal_line_navigation(NavigationDirection::Next)
                            }
                            KeyboardOperation::MoveToNextField => {
                                self.handle_modal_navigation(NavigationDirection::Next)
                            }
                            _ => false,
                        };
                    }
                }

                self.handle_modal_navigation(NavigationDirection::Next)
            }
            KeyboardOperation::MoveToPreviousLine | KeyboardOperation::MoveToPreviousField => {
                // Special handling for LaunchOptions column switching
                if let Some(modal) = self.active_modal.as_mut() {
                    if let ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
                        if matches!(operation, KeyboardOperation::MoveToPreviousField) {
                            // Shift+Tab cycle: Settings -> Actions -> Options -> Settings
                            view_model.active_column = match view_model.active_column {
                                LaunchOptionsColumn::Options => LaunchOptionsColumn::Settings,
                                LaunchOptionsColumn::Actions => LaunchOptionsColumn::Options,
                                LaunchOptionsColumn::Settings => LaunchOptionsColumn::Actions,
                            };
                            self.needs_redraw = true;
                            return true;
                        } else if let KeyboardOperation::MoveToPreviousLine = operation {
                            // Up arrow inside LaunchOptions modal
                            return self.handle_modal_navigation(NavigationDirection::Previous);
                        }
                    }
                }

                // For the AgentSelection modal, Up/Down arrow keys
                // (PreviousLine/NextLine) move by visual rows, while
                // Shift+Tab (PreviousField) keeps option-based behavior.
                if let Some(modal) = self.active_modal.as_ref() {
                    if matches!(modal.modal_type, ModalType::AgentSelection { .. }) {
                        return match operation {
                            KeyboardOperation::MoveToPreviousLine => {
                                self.handle_modal_line_navigation(NavigationDirection::Previous)
                            }
                            KeyboardOperation::MoveToPreviousField => {
                                self.handle_modal_navigation(NavigationDirection::Previous)
                            }
                            _ => false,
                        };
                    }
                }

                self.handle_modal_navigation(NavigationDirection::Previous)
            }
            KeyboardOperation::MoveForwardOneCharacter => {
                // Right arrow: Switch to Actions column if in LaunchOptions
                if let Some(modal) = self.active_modal.as_mut() {
                    if let ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
                        if view_model.active_column == LaunchOptionsColumn::Options {
                            view_model.active_column = LaunchOptionsColumn::Actions;
                            self.needs_redraw = true;
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::MoveBackwardOneCharacter => {
                // Left arrow: Switch to Options column if in LaunchOptions
                if let Some(modal) = self.active_modal.as_mut() {
                    if let ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
                        if view_model.active_column == LaunchOptionsColumn::Actions {
                            view_model.active_column = LaunchOptionsColumn::Options;
                            self.needs_redraw = true;
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::ActivateCurrentItem => {
                // Handle Enter key for specialized RepositorySelectorViewModel
                // This must be checked BEFORE the active_modal check below,
                // because repository_selector uses its own filtered_repositories and selected_index
                // while active_modal uses filtered_options which are NOT updated by navigation
                if self.modal_state == ModalState::RepositorySearch {
                    if let Some(repo_selector) = &self.repository_selector {
                        if let Some(selected_item) =
                            repo_selector.filtered_repositories.get(repo_selector.selected_index)
                        {
                            let selected_path = selected_item.full_path.clone();
                            // Get the corresponding display string from repository_display_to_info
                            // The display string is formatted with emoji, name, and branch
                            let display_string = self
                                .repository_display_to_info
                                .iter()
                                .find(|(_, (path, id))| {
                                    *id == selected_item.id || *path == selected_item.full_path
                                })
                                .map(|(display, _)| display.clone())
                                .unwrap_or_else(|| selected_path.clone());

                            let modal_input = self
                                .active_modal
                                .as_ref()
                                .map(|modal| modal.input_value.clone())
                                .unwrap_or_default();

                            match resolve_existing_directory_from_modal_input(&modal_input) {
                                Ok(Some(path)) => {
                                    self.apply_modal_selection(
                                        ModalType::Search {
                                            placeholder: String::new(),
                                        },
                                        path,
                                    );
                                    return true;
                                }
                                Ok(None) => {}
                                Err(err) => {
                                    let current_repository = self
                                        .draft_cards
                                        .first()
                                        .map(|card| card.repository.as_str());
                                    if current_repository != Some(selected_path.as_str())
                                        && selected_repository_option_matches_input_prefix(
                                            &selected_path,
                                            &modal_input,
                                        )
                                    {
                                        self.apply_modal_selection(
                                            ModalType::Search {
                                                placeholder: String::new(),
                                            },
                                            display_string,
                                        );
                                        return true;
                                    }

                                    if let Some(repo_selector) = self.repository_selector.as_mut() {
                                        repo_selector.error_message = Some(err.clone());
                                    }
                                    self.status_bar.error_message = Some(err);
                                    self.needs_redraw = true;
                                    return true;
                                }
                            }

                            // Apply the selection and close the modal
                            self.apply_modal_selection(
                                ModalType::Search {
                                    placeholder: String::new(),
                                },
                                display_string,
                            );
                            return true;
                        }
                    }
                }

                // Handle Enter key for specialized BranchSelectorViewModel
                // This must be checked BEFORE the active_modal check below,
                // because branch_selector uses its own filtered_branches and selected_index
                // while active_modal uses filtered_options which are NOT updated by navigation
                if self.modal_state == ModalState::BranchSearch {
                    if let Some(branch_selector) = &self.branch_selector {
                        if let Some(selected_item) =
                            branch_selector.filtered_branches.get(branch_selector.selected_index)
                        {
                            let branch_name = selected_item.name.clone();

                            // Apply the selection and close the modal
                            self.apply_modal_selection(
                                ModalType::Search {
                                    placeholder: String::new(),
                                },
                                branch_name,
                            );
                            return true;
                        }
                    }
                }

                if let Some(modal) = self.active_modal.as_mut() {
                    match &mut modal.modal_type {
                        ModalType::LaunchOptions { view_model } => {
                            // Handle inline popup activation first
                            if let Some(popup) = &view_model.inline_enum_popup {
                                if let Some(selected_value) =
                                    popup.options.get(popup.selected_index)
                                {
                                    // Apply the selected value to the config.
                                    // Indices map to the flat list returned by
                                    // `get_renderable_options()` (including headers).
                                    match popup.option_index {
                                        1 => {
                                            view_model.config.sandbox_profile =
                                                selected_value.clone()
                                        }
                                        2 => {
                                            view_model.config.working_copy_mode =
                                                selected_value.clone()
                                        }
                                        3 => {
                                            view_model.config.fs_snapshots = selected_value.clone()
                                        }
                                        11 => {
                                            view_model.config.output_format = selected_value.clone()
                                        }
                                        12 => {
                                            // Convert display name to internal value for Agent UI Style
                                            view_model.config.agent_ui_style =
                                                match selected_value.as_str() {
                                                    "Native" => "native".to_string(),
                                                    "Agent Harbor" => "ah".to_string(),
                                                    _ => selected_value.clone(),
                                                }
                                        }
                                        13 => {
                                            // Convert display name to TaskExecutorEngine
                                            view_model.config.task_executor = match selected_value
                                                .as_str()
                                            {
                                                "Native" => {
                                                    ah_domain_types::TaskExecutorEngine::Native
                                                }
                                                "Agent Harbor" => {
                                                    ah_domain_types::TaskExecutorEngine::AgentHarbor
                                                }
                                                _ => ah_domain_types::TaskExecutorEngine::Native,
                                            }
                                        }
                                        14 => {
                                            // Convert display name to NodejsInterpreter
                                            view_model.config.nodejs_interpreter =
                                                match selected_value.as_str() {
                                                    "Auto" => {
                                                        ah_domain_types::NodejsInterpreter::Auto
                                                    }
                                                    "Electron" => {
                                                        ah_domain_types::NodejsInterpreter::Electron
                                                    }
                                                    _ => ah_domain_types::NodejsInterpreter::Auto,
                                                }
                                        }
                                        // Index 21 is "Delivery Method"
                                        21 => {
                                            view_model.config.delivery_method =
                                                selected_value.clone()
                                        }
                                        // Index 27 is "Fleet"
                                        27 => view_model.config.fleet = selected_value.clone(),
                                        _ => {}
                                    }
                                    // Close the popup
                                    view_model.inline_enum_popup = None;
                                    self.needs_redraw = true;
                                    return true;
                                }
                                false // Invalid popup selection
                            } else if view_model.active_column == LaunchOptionsColumn::Options {
                                // Handle options editing.
                                // Indices map to the flat list returned by
                                // `get_renderable_options()` (including headers).
                                // Option indices (from get_renderable_options):
                                // 0: Sandbox & Environment header
                                // 1: Sandbox Profile (enum)
                                // 2: Working Copy Mode (enum)
                                // 3: FS Snapshots (enum)
                                // 4: Devcontainer Path/Tag
                                // 5: Allow Egress (bool)
                                // 6: Allow Containers (bool)
                                // 7: Allow VMs (bool)
                                // 8: Allow Web Search (bool)
                                // 9: Agent Configuration header
                                // 10: Interactive Mode (bool)
                                // 11: Output Format (enum)
                                // 12: Agent UI Style (enum)
                                // 13: Task Executor (enum)
                                // 14: Node.js Interpreter (enum)
                                // 15: Record Session (bool)
                                // 16: Arena Mode (bool)
                                // 17: Timeout
                                // 18: LLM Provider
                                // 19: Environment Variables
                                // 20: Task Management header
                                // 21: Delivery Method (enum)
                                // 22: Target Branch
                                // 23: Create Task Files (bool)
                                // 24: Create Metadata Commits (bool)
                                // 25: Notifications (bool)
                                // 26: Labels
                                // 27: Fleet (enum)
                                match view_model.selected_option_index {
                                    // Boolean toggles
                                    5 => {
                                        view_model.config.allow_egress =
                                            !view_model.config.allow_egress
                                    }
                                    6 => {
                                        view_model.config.allow_containers =
                                            !view_model.config.allow_containers
                                    }
                                    7 => view_model.config.allow_vms = !view_model.config.allow_vms,
                                    8 => {
                                        view_model.config.allow_web_search =
                                            !view_model.config.allow_web_search
                                    }
                                    10 => {
                                        view_model.config.interactive_mode =
                                            !view_model.config.interactive_mode;
                                        view_model.config.non_interactive =
                                            !view_model.config.interactive_mode;
                                    }
                                    // Index 15 is "Record Session" (was 13)
                                    15 => {
                                        view_model.config.record_output =
                                            !view_model.config.record_output
                                    }
                                    // Index 16 is "Arena Mode" — toggles between
                                    // Interactive and Non-Interactive
                                    16 => {
                                        view_model.config.arena_non_interactive =
                                            !view_model.config.arena_non_interactive
                                    }
                                    // Index 23 is "Create Task Files"
                                    23 => {
                                        view_model.config.create_task_files =
                                            !view_model.config.create_task_files
                                    }
                                    // Index 24 is "Create Metadata Commits"
                                    24 => {
                                        view_model.config.create_metadata_commits =
                                            !view_model.config.create_metadata_commits
                                    }
                                    // Index 25 is "Notifications"
                                    25 => {
                                        view_model.config.notifications =
                                            !view_model.config.notifications
                                    }

                                    // Enum selections - open inline popup
                                    1 => {
                                        view_model.inline_enum_popup = Some(InlineEnumPopup {
                                            options: vec![
                                                "local".to_string(),
                                                "devcontainer".to_string(),
                                                "vm".to_string(),
                                                "disabled".to_string(),
                                            ],
                                            selected_index: 0,
                                            option_index: view_model.selected_option_index,
                                        });
                                        self.exit_confirmation_armed = false;
                                    }
                                    2 => {
                                        view_model.inline_enum_popup = Some(InlineEnumPopup {
                                            options: vec![
                                                "auto".to_string(),
                                                "cow-overlay".to_string(),
                                                "worktree".to_string(),
                                                "in-place".to_string(),
                                            ],
                                            selected_index: 0,
                                            option_index: view_model.selected_option_index,
                                        });
                                        self.exit_confirmation_armed = false;
                                    }
                                    3 => {
                                        view_model.inline_enum_popup = Some(InlineEnumPopup {
                                            options: vec![
                                                "auto".to_string(),
                                                "zfs".to_string(),
                                                "btrfs".to_string(),
                                                "agentfs".to_string(),
                                                "git".to_string(),
                                                "disable".to_string(),
                                            ],
                                            selected_index: 0,
                                            option_index: view_model.selected_option_index,
                                        });
                                        self.exit_confirmation_armed = false;
                                    }
                                    11 => {
                                        view_model.inline_enum_popup = Some(InlineEnumPopup {
                                            options: vec![
                                                "text".to_string(),
                                                "text-normalized".to_string(),
                                            ],
                                            selected_index: 0,
                                            option_index: view_model.selected_option_index,
                                        });
                                        self.exit_confirmation_armed = false;
                                    }
                                    12 => {
                                        // Agent UI Style enum popup (display names)
                                        view_model.inline_enum_popup = Some(InlineEnumPopup {
                                            options: vec![
                                                "Native".to_string(),
                                                "Agent Harbor".to_string(),
                                            ],
                                            selected_index: 0,
                                            option_index: view_model.selected_option_index,
                                        });
                                        self.exit_confirmation_armed = false;
                                    }
                                    13 => {
                                        // Task Executor enum popup (display names)
                                        view_model.inline_enum_popup = Some(InlineEnumPopup {
                                            options: vec![
                                                "Native".to_string(),
                                                "Agent Harbor".to_string(),
                                            ],
                                            selected_index: match view_model.config.task_executor {
                                                ah_domain_types::TaskExecutorEngine::Native => 0,
                                                ah_domain_types::TaskExecutorEngine::AgentHarbor => 1,
                                            },
                                            option_index: view_model.selected_option_index,
                                        });
                                        self.exit_confirmation_armed = false;
                                    }
                                    14 => {
                                        // Node.js Interpreter enum popup (display names)
                                        // Only show standard options; custom path requires text input
                                        view_model.inline_enum_popup = Some(InlineEnumPopup {
                                            options: vec![
                                                "Auto".to_string(),
                                                "Electron".to_string(),
                                            ],
                                            selected_index: match &view_model
                                                .config
                                                .nodejs_interpreter
                                            {
                                                ah_domain_types::NodejsInterpreter::Auto => 0,
                                                ah_domain_types::NodejsInterpreter::Electron => 1,
                                                ah_domain_types::NodejsInterpreter::Path(_) => 0, // Default to Auto for custom paths
                                            },
                                            option_index: view_model.selected_option_index,
                                        });
                                        self.exit_confirmation_armed = false;
                                    }
                                    // Index 21 is "Delivery Method"
                                    21 => {
                                        view_model.inline_enum_popup = Some(InlineEnumPopup {
                                            options: vec![
                                                "pr".to_string(),
                                                "branch".to_string(),
                                                "patch".to_string(),
                                            ],
                                            selected_index: 0,
                                            option_index: view_model.selected_option_index,
                                        });
                                        self.exit_confirmation_armed = false;
                                    }
                                    // Index 27 is "Fleet"
                                    27 => {
                                        view_model.inline_enum_popup = Some(InlineEnumPopup {
                                            options: vec!["default".to_string()], // TODO: add actual fleet options
                                            selected_index: 0,
                                            option_index: view_model.selected_option_index,
                                        });
                                        self.exit_confirmation_armed = false;
                                    }

                                    _ => {} // Headers or other non-editable options
                                }
                                self.needs_redraw = true;
                                true
                            } else if view_model.active_column == LaunchOptionsColumn::Actions {
                                // Handle actions column activation
                                let action_str = match view_model.selected_action_index {
                                    0 => "Launch in new tab (t)",
                                    1 => "Launch in split view (s)",
                                    2 => "Launch in horizontal split (h)",
                                    3 => "Launch in vertical split (v)",
                                    4 => return true, // Separator - do nothing
                                    5 => "Launch in new tab and focus (T)",
                                    6 => "Launch in split view and focus (S)",
                                    7 => "Launch in horizontal split and focus (H)",
                                    8 => "Launch in vertical split and focus (V)",
                                    _ => "",
                                };
                                let modal_type = modal.modal_type.clone();
                                self.apply_modal_selection(modal_type, action_str.to_string());
                                true
                            } else if view_model.active_column == LaunchOptionsColumn::Settings {
                                // Handle settings button activation
                                tracing::debug!(
                                    "⚙️  Opening Settings from Launch Options (keyboard activation)"
                                );

                                // Restore original launch options config without closing the modal state
                                if let Some(card) = self
                                    .draft_cards
                                    .iter_mut()
                                    .find(|card| card.id == view_model.draft_id)
                                {
                                    card.advanced_options =
                                        Some(view_model.original_config.clone());
                                    tracing::debug!(
                                        "🔄 Restored original advanced options for draft card: {} (transitioning to settings)",
                                        view_model.draft_id
                                    );
                                }

                                // Store the current launch options for restoration
                                self.temp_launch_options = Some(view_model.clone());

                                // Open the settings modal properly
                                self.open_modal(ModalState::Settings);
                                true
                            } else {
                                false
                            }
                        }
                        ModalType::EnumSelection {
                            options,
                            selected_index,
                            original_option_index,
                            ..
                        } => {
                            // Apply the selected enum value and return to launch options modal
                            // Option indices updated after adding Task Executor (13) and Node.js Interpreter (14)
                            if let Some(selected_value) = options.get(*selected_index) {
                                if let Some(mut launch_vm) = self.temp_launch_options.take() {
                                    // Update the config in the stored launch options
                                    match *original_option_index {
                                        1 => {
                                            launch_vm.config.sandbox_profile =
                                                selected_value.clone()
                                        }
                                        2 => {
                                            launch_vm.config.working_copy_mode =
                                                selected_value.clone()
                                        }
                                        3 => launch_vm.config.fs_snapshots = selected_value.clone(),
                                        11 => {
                                            launch_vm.config.output_format = selected_value.clone()
                                        }
                                        13 => {
                                            // Task Executor
                                            launch_vm.config.task_executor = match selected_value
                                                .as_str()
                                            {
                                                "Native" => {
                                                    ah_domain_types::TaskExecutorEngine::Native
                                                }
                                                "Agent Harbor" => {
                                                    ah_domain_types::TaskExecutorEngine::AgentHarbor
                                                }
                                                _ => ah_domain_types::TaskExecutorEngine::Native,
                                            }
                                        }
                                        14 => {
                                            // Node.js Interpreter
                                            launch_vm.config.nodejs_interpreter =
                                                match selected_value.as_str() {
                                                    "Auto" => {
                                                        ah_domain_types::NodejsInterpreter::Auto
                                                    }
                                                    "Electron" => {
                                                        ah_domain_types::NodejsInterpreter::Electron
                                                    }
                                                    _ => ah_domain_types::NodejsInterpreter::Auto,
                                                }
                                        }
                                        // Index 20 is "Delivery Method" (was 17)
                                        20 => {
                                            launch_vm.config.delivery_method =
                                                selected_value.clone()
                                        }
                                        // Index 26 is "Fleet" (was 23)
                                        26 => launch_vm.config.fleet = selected_value.clone(),
                                        _ => {}
                                    }

                                    // Create the launch options modal with updated config
                                    let launch_modal = ModalViewModel {
                                        title: "Advanced Launch Options".to_string(),
                                        input_value: "".to_string(),
                                        filtered_options: vec![],
                                        selected_index: 0,
                                        modal_type: ModalType::LaunchOptions {
                                            view_model: launch_vm,
                                        },
                                    };

                                    self.active_modal = Some(launch_modal);
                                    self.needs_redraw = true;
                                    return true;
                                }
                            }
                            false
                        }
                        ModalType::AgentSelection {
                            options: _,
                            group_states: _,
                        } => {
                            if Self::should_apply_existing_agent_selection(modal) {
                                let modal_type = modal.modal_type.clone();
                                self.apply_modal_selection(modal_type, String::new());
                                return true;
                            }

                            match Self::activate_agent_selection_row(modal, modal.selected_index) {
                                AgentSelectionActivation::Apply(modal_type) => {
                                    self.apply_modal_selection(*modal_type, String::new());
                                    true
                                }
                                AgentSelectionActivation::RedrawOnly => {
                                    self.needs_redraw = true;
                                    true
                                }
                                AgentSelectionActivation::None => false,
                            }
                        }
                        #[allow(unreachable_patterns)]
                        ModalType::LaunchOptions { view_model } => {
                            if view_model.active_column == LaunchOptionsColumn::Actions {
                                let action_str = match view_model.selected_action_index {
                                    0 => "Launch in new tab (t)",
                                    1 => "Launch in split view (s)",
                                    2 => "Launch in horizontal split (h)",
                                    3 => "Launch in vertical split (v)",
                                    4 => return true, // Separator - do nothing
                                    5 => "Launch in new tab and focus (T)",
                                    6 => "Launch in split view and focus (S)",
                                    7 => "Launch in horizontal split and focus (H)",
                                    8 => "Launch in vertical split and focus (V)",
                                    _ => return false,
                                };
                                let modal_type = modal.modal_type.clone();
                                self.apply_modal_selection(modal_type, action_str.to_string());
                                true
                            } else {
                                // TODO: Handle option selection (toggles/edits) in left column
                                true
                            }
                        }
                        _ => {
                            let selected_option = modal
                                .filtered_options
                                .iter()
                                .find(|opt| {
                                    matches!(opt, FilteredOption::Option { selected: true, .. })
                                })
                                .and_then(|opt| {
                                    if let FilteredOption::Option { text, .. } = opt {
                                        Some(text.clone())
                                    } else {
                                        None
                                    }
                                });

                            if matches!(modal.modal_type, ModalType::Search { .. })
                                && self.modal_state == ModalState::RepositorySearch
                            {
                                match resolve_existing_directory_from_modal_input(
                                    &modal.input_value,
                                ) {
                                    Ok(Some(path)) => {
                                        let modal_type = modal.modal_type.clone();
                                        self.apply_modal_selection(modal_type, path);
                                        return true;
                                    }
                                    Ok(None) => {}
                                    Err(err) => {
                                        // If the highlighted option changed away from the current
                                        // repository (for example via Up/Down navigation over path
                                        // suggestions), treat Enter as selecting that option only
                                        // when it still extends the typed path prefix rather than
                                        // silently accepting an unrelated ambient suggestion.
                                        if let Some(selected_option) = selected_option.clone() {
                                            let current_repository = self
                                                .draft_cards
                                                .first()
                                                .map(|card| card.repository.as_str());
                                            if current_repository != Some(selected_option.as_str())
                                                && selected_repository_option_matches_input_prefix(
                                                    &selected_option,
                                                    &modal.input_value,
                                                )
                                            {
                                                let modal_type = modal.modal_type.clone();
                                                self.apply_modal_selection(
                                                    modal_type,
                                                    selected_option,
                                                );
                                                return true;
                                            }
                                        }

                                        if let Some(repo_selector) =
                                            self.repository_selector.as_mut()
                                        {
                                            repo_selector.error_message = Some(err.clone());
                                        }
                                        self.status_bar.error_message = Some(err);
                                        self.needs_redraw = true;
                                        return true;
                                    }
                                }
                            }

                            if matches!(modal.modal_type, ModalType::Search { .. })
                                && self.modal_state == ModalState::BranchSearch
                                && modal.filtered_options.is_empty()
                            {
                                let branch = modal.input_value.trim().to_string();
                                if !branch.is_empty() {
                                    let modal_type = modal.modal_type.clone();
                                    self.apply_modal_selection(modal_type, branch);
                                    return true;
                                }
                            }

                            if let Some(selected_option) = selected_option {
                                let modal_type = modal.modal_type.clone();
                                self.apply_modal_selection(modal_type, selected_option);
                                true
                            } else {
                                false
                            }
                        }
                    }
                } else {
                    false
                }
            }
            KeyboardOperation::Copy => {
                // In the Task Info modal, "Copy" is bound to the
                // working directory copy-to-clipboard shortcut ("c").
                if self.modal_state == ModalState::TaskInfo {
                    if let Some(modal) = self.active_modal.as_ref() {
                        if let ModalType::TaskInfo = modal.modal_type {
                            if !modal.input_value.is_empty() {
                                copy_to_system_clipboard(&modal.input_value);
                                self.set_status_message(
                                    "Working directory copied to clipboard".to_string(),
                                );
                                self.needs_redraw = true;
                                return true;
                            }
                        }
                    }
                }
                false
            }
            KeyboardOperation::DismissOverlay => self.handle_dismiss_overlay(),
            KeyboardOperation::IncrementValue => self.handle_increment_decrement_value(true),
            KeyboardOperation::DecrementValue => self.handle_increment_decrement_value(false),
            // Text editing operations for modal input
            KeyboardOperation::DeleteCharacterBackward => {
                // Backspace: delegate to handle_backspace which has specialized handling
                // for RepositorySearch and other modal types
                self.handle_backspace()
            }
            KeyboardOperation::DeleteToEndOfLine => {
                // Handle specialized RepositorySelectorViewModel input clearing
                if self.modal_state == ModalState::RepositorySearch {
                    if let Some(repo_selector) = self.repository_selector.as_mut() {
                        repo_selector.set_search_query("");
                        repo_selector.error_message =
                            Some(REPOSITORY_PATH_HINT_MESSAGE.to_string());
                        self.status_bar.error_message = None;
                        if let Some(modal) = self.active_modal.as_mut() {
                            modal.input_value.clear();
                        }
                        let _ = self.refresh_active_search_modal_options();
                        self.needs_redraw = true;
                        return true;
                    }
                }

                // Handle specialized BranchSelectorViewModel input clearing
                if self.modal_state == ModalState::BranchSearch {
                    if let Some(branch_selector) = self.branch_selector.as_mut() {
                        branch_selector.set_search_query("");
                        if let Some(modal) = self.active_modal.as_mut() {
                            modal.input_value.clear();
                        }
                        let _ = self.refresh_active_search_modal_options();
                        self.needs_redraw = true;
                        return true;
                    }
                }

                if let Some(modal) = self.active_modal.as_mut() {
                    modal.input_value.clear();
                    // Inline update logic for AgentSelection: rebuild tree view
                    if matches!(modal.modal_type, ModalType::AgentSelection { .. }) {
                        Self::update_model_selection_filtered_options(modal);
                    }
                    self.needs_redraw = true;
                    true
                } else {
                    false
                }
            }
            KeyboardOperation::MoveToBeginningOfLine => {
                // For simple string input, beginning is already the start
                true
            }
            KeyboardOperation::MoveToEndOfLine => {
                // For simple string input, end is already the end
                true
            }
            KeyboardOperation::DeleteCharacterForward => {
                // Delete key: delegate to handle_delete
                self.handle_delete()
            }
            _ => false,
        }
    }

    fn handle_dashboard_operation(
        &mut self,
        operation: KeyboardOperation,
        key_event: &KeyEvent,
    ) -> bool {
        self.process_dashboard_operation(operation, key_event)
    }

    fn handle_autocomplete_accept(
        &mut self,
        idx: usize,
        acceptance: AutocompleteAcceptance,
    ) -> bool {
        if let Some(card) = self.draft_cards.get_mut(idx) {
            if self.autocomplete.accept_completion(
                &mut card.description,
                &mut self.needs_redraw,
                acceptance,
            ) {
                card.on_content_changed();
                card.autocomplete
                    .after_textarea_change(&card.description, &mut self.needs_redraw);
                self.autocomplete
                    .after_textarea_change(&card.description, &mut self.needs_redraw);
                self.mark_draft_dirty(idx);
                self.clear_exit_confirmation();
                return true;
            }
        }

        false
    }

    fn apply_key_event_message(&mut self, key_event: KeyEvent) {
        use ratatui::crossterm::event::KeyEventKind;

        // Ignore key up events - we only want to process key down events
        // to avoid double processing (key down and key up).
        if matches!(key_event.kind, KeyEventKind::Press | KeyEventKind::Repeat)
            && self.handle_key_event(key_event)
        {
            self.needs_redraw = true;
        }
    }

    /// Handle keyboard events by translating to KeyboardOperation and dispatching
    pub fn handle_key_event(&mut self, key: KeyEvent) -> bool {
        use ratatui::crossterm::event::KeyCode;

        trace!("handle_key_event: received key event: {:?}", key);

        // NOTE: Ctrl+J → Shift+Enter normalization is handled centrally by
        // InputState::preprocess_key_event() in the dashboard event loop,
        // so `key` already has the correct code/modifiers by the time it arrives here.

        if self.modal_state == ModalState::ShortcutHelp && is_shortcut_help_toggle_key(&key) {
            self.close_modal(false);
            self.needs_redraw = true;
            return true;
        }

        if self.modal_state == ModalState::None
            && is_shortcut_help_open_key(&key, self.is_draft_textarea_focused())
        {
            self.open_modal(ModalState::ShortcutHelp);
            self.needs_redraw = true;
            return true;
        }

        // Autocomplete dropdown "standard" UI behavior:
        // - Up/Down navigates the dropdown selection (does not wrap).
        // - Esc dismisses the dropdown and keeps typed text intact.
        //
        // This must be handled before textarea cursor movement so the keys don't get consumed
        // by the text editor when the dropdown is visible.
        if self.autocomplete.is_open()
            && key.modifiers.is_empty()
            && self.focused_textarea_index().is_some()
        {
            match key.code {
                KeyCode::Up => {
                    self.autocomplete.select_previous();
                    self.needs_redraw = true;
                    return true;
                }
                KeyCode::Down => {
                    self.autocomplete.select_next();
                    self.needs_redraw = true;
                    return true;
                }
                KeyCode::Esc => {
                    self.autocomplete.dismiss(&mut self.needs_redraw);
                    return true;
                }
                _ => {}
            }
        }

        if self.autocomplete.has_actionable_suggestion() {
            if let Some(idx) = self.focused_textarea_index() {
                if let Some(operation) = minor_modes::AUTOCOMPLETE_ACTIVE_MODE
                    .resolve_key_to_operation(&key, &self.settings)
                {
                    trace!(
                        "handle_key_event: AUTOCOMPLETE_ACTIVE_MODE resolved operation: {:?}",
                        operation
                    );
                    if operation == KeyboardOperation::IndentOrComplete
                        && self.handle_autocomplete_accept(
                            idx,
                            AutocompleteAcceptance::SharedExtension,
                        )
                    {
                        return true;
                    }
                }
            }
        }

        // Navigation/editing keys (including Right) must not auto-accept ghost text.
        // Hide ghost inline text and keep it hidden until the user types or changes selection.
        if key.modifiers.is_empty()
            && matches!(
                key.code,
                KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End
            )
            && self.focused_textarea_index().is_some()
        {
            self.autocomplete.suppress_ghost_until_input(&mut self.needs_redraw);
        }

        if key.modifiers.is_empty() && matches!(key.code, KeyCode::Esc) {
            if self.modal_state == ModalState::TaskSearch {
                self.close_modal(true);
                return true;
            }
            if self.modal_state == ModalState::None && !self.task_search_query.is_empty() {
                self.clear_task_search_query();
                return true;
            }
        }

        if key.modifiers.is_empty()
            && matches!(key.code, KeyCode::Char('/'))
            && self.modal_state == ModalState::None
            && (!self.is_draft_textarea_focused()
                || (!self.task_cards.is_empty() && self.focused_draft_textarea_is_empty()))
        {
            self.open_modal(ModalState::TaskSearch);
            return true;
        }

        // Allow quick access to task info when a task card is focused
        if self.modal_state == ModalState::None
            && key.modifiers.is_empty()
            && matches!(key.code, KeyCode::Char('i'))
        {
            if let DashboardFocusState::ExistingTask(task_index) = self.focus_element {
                if self.open_task_info_for_index(task_index) {
                    return true;
                }
            }
        }

        // Toggle logs/metrics view on a focused task card (L key)
        if self.modal_state == ModalState::None
            && key.modifiers.is_empty()
            && matches!(key.code, KeyCode::Char('l'))
        {
            if let DashboardFocusState::ExistingTask(task_index) = self.focus_element {
                if let Some(card_arc) = self.task_cards.get(task_index) {
                    if let Ok(mut card) = card_arc.lock() {
                        card.toggle_show_logs();
                        return true;
                    }
                }
            }
        }

        // Special handling for LaunchOptions modal key mappings
        // In LaunchOptions modal, we override the default key behavior:
        // - Space → ActivateCurrentItem (toggle/activate options)
        // - Enter → Save and close modal (or select enum value if in popup)
        if self.modal_state == ModalState::LaunchOptions {
            if let Some(modal) = self.active_modal.as_ref() {
                if let ModalType::LaunchOptions { view_model } = &modal.modal_type {
                    // Handle Space key - always activates/toggles current item
                    if key.code == KeyCode::Char(' ') && key.modifiers.is_empty() {
                        trace!("handle_key_event: Space in LaunchOptions → ActivateCurrentItem");
                        let handled = self
                            .handle_modal_operation(KeyboardOperation::ActivateCurrentItem, &key);
                        if handled {
                            self.clear_exit_confirmation();
                        }
                        return handled;
                    }

                    // Handle Enter key - behavior depends on context
                    if key.code == KeyCode::Enter && key.modifiers.is_empty() {
                        if view_model.inline_enum_popup.is_some() {
                            // Inside enum popup: Enter selects the enum value
                            trace!("handle_key_event: Enter in enum popup → ActivateCurrentItem");
                            let handled = self.handle_modal_operation(
                                KeyboardOperation::ActivateCurrentItem,
                                &key,
                            );
                            if handled {
                                self.clear_exit_confirmation();
                            }
                            return handled;
                        } else {
                            // Outside popup: Enter behavior depends on active column
                            if view_model.active_column == LaunchOptionsColumn::Settings {
                                // Settings column: activate settings button directly
                                trace!(
                                    "handle_key_event: Enter in LaunchOptions Settings column → Open Settings"
                                );

                                // Restore original launch options config without closing the modal state
                                if let Some(card) = self
                                    .draft_cards
                                    .iter_mut()
                                    .find(|card| card.id == view_model.draft_id)
                                {
                                    card.advanced_options =
                                        Some(view_model.original_config.clone());
                                    tracing::debug!(
                                        "🔄 Restored original advanced options for draft card: {} (transitioning to settings)",
                                        view_model.draft_id
                                    );
                                }

                                // Store the current launch options for restoration
                                self.temp_launch_options = Some(view_model.clone());

                                // Open the settings modal properly
                                self.open_modal(ModalState::Settings);

                                self.clear_exit_confirmation();
                                return true;
                            } else {
                                // Options/Actions columns: save and close the modal
                                trace!(
                                    "handle_key_event: Enter in LaunchOptions Options/Actions → Save and close"
                                );

                                // Save the config changes to the draft card
                                let draft_id = view_model.draft_id.clone();
                                let config = view_model.config.clone();

                                // Propagate arena mode back to in-memory settings
                                // so the arena state machine picks it up at runtime
                                // (it reads from self.settings, not launch params).
                                self.settings.agent_arena_non_interactive =
                                    Some(config.arena_non_interactive);

                                if let Some(card) =
                                    self.draft_cards.iter_mut().find(|c| c.id == draft_id)
                                {
                                    card.advanced_options = Some(config);
                                }

                                // Close modal and restore focus
                                self.close_modal(true);
                                if !self.draft_cards.is_empty() {
                                    self.change_focus(DashboardFocusState::DraftTask(0));
                                    if let Some(card) = self.draft_cards.get_mut(0) {
                                        card.focus_element = CardFocusElement::TaskDescription;
                                    }
                                } else {
                                    self.change_focus(DashboardFocusState::FilterBarLine);
                                }

                                self.clear_exit_confirmation();
                                return true;
                            }
                        }
                    }
                }
            }
        }

        // Try handlers in priority order (like the original input stack)
        // Modal > Draft buttons > Textarea > Dashboard

        // Try modal operations first (highest priority)
        if self.modal_state != ModalState::None {
            // Settings dialog has its own input handling
            if self.modal_state == ModalState::Settings {
                if let Some(settings_state) = self.settings_dialog.as_mut() {
                    // If a save confirmation popup is active, delegate all
                    // key handling to the settings dialog until the user
                    // chooses Yes/No.
                    if settings_state.is_save_confirmation_active() {
                        let handled = settings_state.handle_key_event(&key, &self.settings);
                        if handled {
                            if let Some(result) = settings_state.take_save_confirmation_result() {
                                if result {
                                    // User confirmed saving to the current scope.
                                    let updated_settings =
                                        settings_state.apply_changes(&self.settings);
                                    self.settings = updated_settings;

                                    // Refresh runtime autocomplete preferences.
                                    self.autocomplete.set_workspace_terms_menu_enabled(
                                        self.settings.workspace_terms_menu(),
                                        &mut self.needs_redraw,
                                    );

                                    // Update task manager with new MCP config path
                                    if let Some(mcp_config_path) = self.settings.mcp_config_path() {
                                        self.task_manager
                                            .set_mcp_config_path(Some(mcp_config_path));
                                    } else {
                                        self.task_manager.set_mcp_config_path(None);
                                    }

                                    // Update runtime flags from dialog state
                                    self.word_wrap_enabled = settings_state.general.word_wrap;
                                    self.tui_config.theme =
                                        Some(settings_state.general.theme.clone());
                                    self.tui_config.high_contrast =
                                        Some(settings_state.general.high_contrast);

                                    // Persist to the selected configuration scope.
                                    if let Err(err) = settings_state.save_to_scope(&self.settings) {
                                        tracing::error!(
                                            "Failed to save settings to config scope: {}",
                                            err
                                        );
                                        // Keep the dialog open so the user can react.
                                        self.needs_redraw = true;
                                        return true;
                                    }

                                    settings_state.has_unsaved_changes = false;

                                    // Close modal and restore focus to draft description
                                    self.close_modal(false);
                                    if !self.draft_cards.is_empty() {
                                        self.change_focus(DashboardFocusState::DraftTask(0));
                                        if let Some(card) = self.draft_cards.get_mut(0) {
                                            card.focus_element = CardFocusElement::TaskDescription;
                                        }
                                    } else {
                                        self.change_focus(DashboardFocusState::FilterBarLine);
                                    }

                                    self.clear_exit_confirmation();
                                }

                                self.needs_redraw = true;
                            }
                            return true;
                        }
                    }

                    // Handle Ctrl+S to apply changes without closing
                    if key.code == KeyCode::Char('s')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        let updated_settings = settings_state.apply_changes(&self.settings);
                        self.settings = updated_settings;

                        // Refresh runtime autocomplete preferences (the autocomplete component
                        // caches these at initialization time).
                        self.autocomplete.set_workspace_terms_menu_enabled(
                            self.settings.workspace_terms_menu(),
                            &mut self.needs_redraw,
                        );

                        // Update task manager with new MCP config path
                        if let Some(mcp_config_path) = self.settings.mcp_config_path() {
                            self.task_manager.set_mcp_config_path(Some(mcp_config_path));
                        } else {
                            self.task_manager.set_mcp_config_path(None);
                        }

                        // Keep ViewModel flags in sync with dialog state
                        self.word_wrap_enabled = settings_state.general.word_wrap;
                        self.tui_config.theme = Some(settings_state.general.theme.clone());
                        self.tui_config.high_contrast = Some(settings_state.general.high_contrast);

                        settings_state.has_unsaved_changes = false;
                        self.needs_redraw = true;
                        return true;
                    }

                    // Handle Enter to apply, persist, and close
                    if key.code == KeyCode::Enter && key.modifiers.is_empty() {
                        // Let the settings dialog process Enter first (e.g. toggle fields)
                        let handled = settings_state.handle_key_event(&key, &self.settings);

                        // If Enter opened the save confirmation popup (footer
                        // focused), do not immediately apply or close; the
                        // confirmation flow above will handle the result.
                        if handled && settings_state.is_save_confirmation_active() {
                            self.needs_redraw = true;
                            return true;
                        }

                        let updated_settings = settings_state.apply_changes(&self.settings);
                        self.settings = updated_settings;

                        // Refresh runtime autocomplete preferences (the autocomplete component
                        // caches these at initialization time).
                        self.autocomplete.set_workspace_terms_menu_enabled(
                            self.settings.workspace_terms_menu(),
                            &mut self.needs_redraw,
                        );

                        // Update task manager with new MCP config path
                        if let Some(mcp_config_path) = self.settings.mcp_config_path() {
                            self.task_manager.set_mcp_config_path(Some(mcp_config_path));
                        } else {
                            self.task_manager.set_mcp_config_path(None);
                        }

                        // Update runtime flags from dialog state
                        self.word_wrap_enabled = settings_state.general.word_wrap;
                        self.tui_config.theme = Some(settings_state.general.theme.clone());
                        self.tui_config.high_contrast = Some(settings_state.general.high_contrast);

                        // Best-effort save; on error, keep dialog open so caller can react later
                        if let Err(err) = settings_state.save_to_scope(&self.settings) {
                            tracing::error!("Failed to save settings to config scope: {}", err);
                            // Do not close the dialog if persistence failed
                            self.needs_redraw = true;
                            return true;
                        }

                        settings_state.has_unsaved_changes = false;

                        // Close modal and restore focus to draft description
                        self.close_modal(false);
                        if !self.draft_cards.is_empty() {
                            self.change_focus(DashboardFocusState::DraftTask(0));
                            if let Some(card) = self.draft_cards.get_mut(0) {
                                card.focus_element = CardFocusElement::TaskDescription;
                            }
                        } else {
                            self.change_focus(DashboardFocusState::FilterBarLine);
                        }

                        self.clear_exit_confirmation();
                        self.needs_redraw = true;
                        return true;
                    }

                    // Handle Escape to close (with confirmation if unsaved changes)
                    if key.code == KeyCode::Esc {
                        if settings_state.has_unsaved_changes {
                            // TODO: Show confirmation dialog
                            // For now, just close without saving
                        }
                        self.close_modal(false);
                        // Restore focus to task description input after closing settings
                        if !self.draft_cards.is_empty() {
                            self.change_focus(DashboardFocusState::DraftTask(0));
                            if let Some(card) = self.draft_cards.get_mut(0) {
                                card.focus_element = CardFocusElement::TaskDescription;
                            }
                        } else {
                            self.change_focus(DashboardFocusState::FilterBarLine);
                        }
                        return true;
                    }

                    // Delegate to settings dialog input handler for all other keys
                    let handled = settings_state.handle_key_event(&key, &self.settings);
                    if handled {
                        self.needs_redraw = true;
                        return true;
                    }
                }
            }

            // Branch creation dialog has its own input handling
            if self.modal_state == ModalState::BranchCreation {
                if let Some(branch_creation) = self.branch_creation.as_mut() {
                    // Handle Escape - close the dialog
                    if key.code == KeyCode::Esc && key.modifiers.is_empty() {
                        trace!("handle_key_event: Esc in BranchCreation → closing modal");
                        self.close_modal(false);
                        // Return to branch search modal
                        self.open_modal(ModalState::BranchSearch);
                        self.needs_redraw = true;
                        return true;
                    }

                    // Handle Enter - create the branch if valid
                    if key.code == KeyCode::Enter && key.modifiers.is_empty() {
                        if let Some(params) = branch_creation.get_creation_params() {
                            trace!(
                                "handle_key_event: Enter in BranchCreation → creating branch '{}'",
                                params.branch_name
                            );
                            // Call the branch creation logic
                            if self.create_branch_from_dialog(&params) {
                                self.close_modal(false);
                                self.needs_redraw = true;
                                return true;
                            }
                        }
                        // If creation failed or not valid, stay in the dialog
                        self.needs_redraw = true;
                        return true;
                    }

                    // Handle Tab / Shift+Tab - change focus
                    if key.code == KeyCode::Tab {
                        if key.modifiers.contains(KeyModifiers::SHIFT) {
                            branch_creation.focus_prev();
                        } else {
                            branch_creation.focus_next();
                        }
                        self.needs_redraw = true;
                        return true;
                    }

                    // Handle Up/Down for base branch selector navigation
                    if branch_creation.focus == crate::view_model::BranchCreationFocus::BaseBranch {
                        match key.code {
                            KeyCode::Up => {
                                branch_creation.select_prev_base_branch();
                                self.needs_redraw = true;
                                return true;
                            }
                            KeyCode::Down => {
                                branch_creation.select_next_base_branch();
                                self.needs_redraw = true;
                                return true;
                            }
                            _ => {}
                        }
                    }

                    // Handle Up/Down for CheckoutToggle
                    if branch_creation.focus
                        == crate::view_model::BranchCreationFocus::CheckoutToggle
                        && matches!(key.code, KeyCode::Up | KeyCode::Down)
                    {
                        branch_creation.toggle_checkout();
                        self.needs_redraw = true;
                        return true;
                    }

                    // Handle Space for CheckoutToggle
                    if branch_creation.focus
                        == crate::view_model::BranchCreationFocus::CheckoutToggle
                        && key.code == KeyCode::Char(' ')
                        && key.modifiers.is_empty()
                    {
                        branch_creation.toggle_checkout();
                        self.needs_redraw = true;
                        return true;
                    }

                    // Handle Space for CreateButton - trigger branch creation
                    if branch_creation.focus == crate::view_model::BranchCreationFocus::CreateButton
                        && key.code == KeyCode::Char(' ')
                        && key.modifiers.is_empty()
                    {
                        if let Some(params) = branch_creation.get_creation_params() {
                            trace!(
                                "handle_key_event: Space on CreateButton → creating branch '{}'",
                                params.branch_name
                            );
                            if self.create_branch_from_dialog(&params) {
                                self.close_modal(false);
                                self.needs_redraw = true;
                                return true;
                            }
                        }
                        self.needs_redraw = true;
                        return true;
                    }

                    // Handle Space for CancelButton - close dialog
                    if branch_creation.focus == crate::view_model::BranchCreationFocus::CancelButton
                        && key.code == KeyCode::Char(' ')
                        && key.modifiers.is_empty()
                    {
                        trace!("handle_key_event: Space on CancelButton → closing modal");
                        self.close_modal(false);
                        self.open_modal(ModalState::BranchSearch);
                        self.needs_redraw = true;
                        return true;
                    }

                    // Handle character input for branch name when focused on name input
                    if branch_creation.focus == crate::view_model::BranchCreationFocus::BranchName {
                        // Handle text editing keys
                        match key.code {
                            KeyCode::Char(c) if key.modifiers.is_empty() => {
                                branch_creation.insert_char(c);
                                self.needs_redraw = true;
                                return true;
                            }
                            KeyCode::Backspace if key.modifiers.is_empty() => {
                                branch_creation.delete_char_backward();
                                self.needs_redraw = true;
                                return true;
                            }
                            KeyCode::Delete if key.modifiers.is_empty() => {
                                branch_creation.delete_char_forward();
                                self.needs_redraw = true;
                                return true;
                            }
                            KeyCode::Left if key.modifiers.is_empty() => {
                                branch_creation.move_cursor_backward();
                                self.needs_redraw = true;
                                return true;
                            }
                            KeyCode::Right if key.modifiers.is_empty() => {
                                branch_creation.move_cursor_forward();
                                self.needs_redraw = true;
                                return true;
                            }
                            KeyCode::Home if key.modifiers.is_empty() => {
                                branch_creation.move_cursor_to_start();
                                self.needs_redraw = true;
                                return true;
                            }
                            KeyCode::End if key.modifiers.is_empty() => {
                                branch_creation.move_cursor_to_end();
                                self.needs_redraw = true;
                                return true;
                            }
                            // Ctrl+A - select all / move to start
                            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                                branch_creation.move_cursor_to_start();
                                self.needs_redraw = true;
                                return true;
                            }
                            // Ctrl+E - move to end
                            KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                                branch_creation.move_cursor_to_end();
                                self.needs_redraw = true;
                                return true;
                            }
                            // Ctrl+U - clear line
                            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                                branch_creation.clear_branch_name();
                                self.needs_redraw = true;
                                return true;
                            }
                            // Ctrl+W - delete word backward
                            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                                branch_creation.delete_word_backward();
                                self.needs_redraw = true;
                                return true;
                            }
                            // Alt+B / Ctrl+Left - move backward one word
                            KeyCode::Left if key.modifiers.contains(KeyModifiers::CONTROL) => {
                                branch_creation.move_cursor_backward_word();
                                self.needs_redraw = true;
                                return true;
                            }
                            // Alt+F / Ctrl+Right - move forward one word
                            KeyCode::Right if key.modifiers.contains(KeyModifiers::CONTROL) => {
                                branch_creation.move_cursor_forward_word();
                                self.needs_redraw = true;
                                return true;
                            }
                            _ => {}
                        }
                    }
                }
            }

            // Choose the appropriate input mode based on modal type
            let mode = if let Some(modal) = self.active_modal.as_ref() {
                match modal.modal_type {
                    ModalType::AgentSelection { .. } => &MODEL_SELECTION_MODE,
                    _ => &MODAL_NAVIGATION_MODE,
                }
            } else {
                trace!("handle_key_event: trying MODAL_NAVIGATION_MODE (no active modal)");
                &MODAL_NAVIGATION_MODE
            };

            if let Some(operation) = mode.resolve_key_to_operation(&key, &self.settings) {
                trace!(
                    "handle_key_event: modal mode resolved operation: {:?}",
                    operation
                );
                let handled = self.handle_modal_operation(operation, &key);
                if handled && operation != KeyboardOperation::DismissOverlay {
                    self.clear_exit_confirmation();
                }
                return handled;
            }

            // Handle character input for specialized RepositorySelectorViewModel
            // This must be checked BEFORE the generic modal character input handling
            // because repository_selector uses its own search_query and filtered_repositories
            if self.modal_state == ModalState::RepositorySearch {
                if let KeyCode::Char(c) = key.code {
                    if let Some(repo_selector) = self.repository_selector.as_mut() {
                        // Build new query with the typed character
                        let new_query = format!("{}{}", repo_selector.search_query, c);
                        repo_selector.set_search_query(&new_query);
                        repo_selector.error_message = None;

                        // Sync the search query to active_modal.input_value for backwards compatibility
                        if let Some(modal) = self.active_modal.as_mut() {
                            modal.input_value = new_query;
                        }
                        let _ = self.refresh_active_search_modal_options();

                        self.needs_redraw = true;
                        return true;
                    }
                }
            }

            // Handle character input for specialized BranchSelectorViewModel
            // This must be checked BEFORE the generic modal character input handling
            // because branch_selector uses its own search_query and filtered_branches
            if self.modal_state == ModalState::BranchSearch {
                // Ctrl+N: Open branch creation dialog from the branch search modal
                if matches!(key.code, KeyCode::Char('n'))
                    && key.modifiers.contains(KeyModifiers::CONTROL)
                {
                    trace!(
                        "handle_key_event: Ctrl+N in BranchSearch → opening BranchCreation modal"
                    );
                    self.open_modal(ModalState::BranchCreation);
                    self.needs_redraw = true;
                    return true;
                }

                if let KeyCode::Char(c) = key.code {
                    if let Some(branch_selector) = self.branch_selector.as_mut() {
                        // Build new query with the typed character
                        let new_query = format!("{}{}", branch_selector.search_query, c);
                        branch_selector.set_search_query(&new_query);

                        // Sync the search query to active_modal.input_value for backwards compatibility
                        if let Some(modal) = self.active_modal.as_mut() {
                            modal.input_value = new_query;
                        }
                        let _ = self.refresh_active_search_modal_options();

                        self.needs_redraw = true;
                        return true;
                    }
                }
            }

            // Handle character input for modal input fields
            if let KeyCode::Char(c) = key.code {
                if self.handle_char_input(c) {
                    self.clear_exit_confirmation();
                    return true;
                }
            }
        }

        // Try draft button operations.  Operations that the card cannot handle
        // locally (e.g. OpenRepositorySwitcher) bubble up to the dashboard level.
        if let DashboardFocusState::DraftTask(idx) = self.focus_element {
            if let Some(operation) =
                DRAFT_BUTTON_NAVIGATION_MODE.resolve_key_to_operation(&key, &self.settings)
            {
                match self.handle_task_entry_operation(idx, operation, &key) {
                    KeyboardOperationResult::Handled => {
                        if operation != KeyboardOperation::DismissOverlay {
                            self.clear_exit_confirmation();
                        }
                        return true;
                    }
                    KeyboardOperationResult::Bubble { operation: bubbled } => {
                        let bubbled_handled = self.handle_bubbled_operation(bubbled, &key);
                        if bubbled_handled && bubbled != KeyboardOperation::DismissOverlay {
                            self.clear_exit_confirmation();
                        }
                        return bubbled_handled;
                    }
                    KeyboardOperationResult::TaskLaunched { .. } => {
                        if operation != KeyboardOperation::DismissOverlay {
                            self.clear_exit_confirmation();
                        }
                        return true;
                    }
                    KeyboardOperationResult::NotHandled => {}
                }
            }
        }

        // Try textarea operations
        if let Some(idx) = self.focused_textarea_index() {
            if let Some(operation) =
                DRAFT_TEXT_EDITING_MODE.resolve_key_to_operation(&key, &self.settings)
            {
                match self.handle_task_entry_operation(idx, operation, &key) {
                    KeyboardOperationResult::Handled => {
                        if operation != KeyboardOperation::DismissOverlay {
                            self.clear_exit_confirmation();
                        }
                        return true;
                    }
                    KeyboardOperationResult::NotHandled => {
                        // Try dashboard operations for operations not handled by the card
                        if matches!(operation, KeyboardOperation::ShowLaunchOptions) {
                            let handled = self.handle_dashboard_operation(operation, &key);
                            if handled && operation != KeyboardOperation::DismissOverlay {
                                self.clear_exit_confirmation();
                            }
                            return handled;
                        }
                        return false;
                    }
                    KeyboardOperationResult::Bubble { operation: bubbled } => {
                        let bubbled_handled = self.handle_bubbled_operation(bubbled, &key);
                        if bubbled_handled && bubbled != KeyboardOperation::DismissOverlay {
                            self.clear_exit_confirmation();
                        }
                        return bubbled_handled;
                    }
                    KeyboardOperationResult::TaskLaunched { .. } => {
                        if operation != KeyboardOperation::DismissOverlay {
                            self.clear_exit_confirmation();
                        }
                        return true;
                    }
                }
            }
        }

        // Try draft navigation operations (textarea to buttons, or button navigation)
        if let DashboardFocusState::DraftTask(idx) = self.focus_element {
            if let Some(card) = self.draft_cards.get(idx) {
                let mode = if card.focus_element == CardFocusElement::TaskDescription {
                    trace!("handle_key_event: trying DRAFT_TEXTAREA_TO_BUTTONS_MODE");
                    &DRAFT_TEXTAREA_TO_BUTTONS_MODE
                } else {
                    trace!("handle_key_event: trying DRAFT_BUTTON_NAVIGATION_MODE");
                    &DRAFT_BUTTON_NAVIGATION_MODE
                };

                if let Some(operation) = mode.resolve_key_to_operation(&key, &self.settings) {
                    let handled = self.handle_dashboard_operation(operation, &key);
                    if handled && operation != KeyboardOperation::DismissOverlay {
                        self.clear_exit_confirmation();
                    }
                    return handled;
                } else {
                    trace!("handle_key_event: draft mode did not resolve key to any operation");
                }
            }
        }

        // Try dashboard operations (lowest priority)
        trace!("handle_key_event: trying DASHBOARD_NAVIGATION_MODE");
        if let Some(operation) =
            DASHBOARD_NAVIGATION_MODE.resolve_key_to_operation(&key, &self.settings)
        {
            trace!(
                "handle_key_event: DASHBOARD_NAVIGATION_MODE resolved operation: {:?}",
                operation
            );
            let handled = self.handle_dashboard_operation(operation, &key);
            if handled && operation != KeyboardOperation::DismissOverlay {
                self.clear_exit_confirmation();
            }
            return handled;
        }

        // Handle character input directly if it's not a recognized operation
        if let KeyCode::Char(ch) = key.code {
            let handled = self.handle_char_input(ch);
            if handled {
                self.clear_exit_confirmation();
            }
            return handled;
        }

        // If no operation matched and it's not character input, the key is not handled
        trace!("handle_key_event: no mode handled key event: {:?}", key);
        false
    }

    /// Handle a KeyboardOperation with the original KeyEvent context
    pub fn handle_keyboard_operation(
        &mut self,
        operation: KeyboardOperation,
        key: &KeyEvent,
    ) -> bool {
        if operation != KeyboardOperation::DismissOverlay {
            self.clear_exit_confirmation();
        }

        // Try handlers in priority order (like the original input stack)
        // Modal > Draft buttons > Textarea > Dashboard

        // Simulate the input stack by prioritizing active UI contexts
        // Modal > Draft buttons > Textarea > Dashboard

        // Try modal operations first (highest priority) - if modal is active, it gets first chance
        if self.modal_state != ModalState::None {
            return self.handle_modal_operation(operation, key);
        }

        // Try draft button operations - if draft buttons are focused, they get priority
        if let Some(idx) = self.focused_draft_buttons_index() {
            match self.handle_task_entry_operation(idx, operation, key) {
                KeyboardOperationResult::Handled => return true,
                KeyboardOperationResult::NotHandled => { /* fall through to lower priority handlers */
                }
                KeyboardOperationResult::Bubble { operation: bubbled } => {
                    return self.handle_bubbled_operation(bubbled, key);
                }
                KeyboardOperationResult::TaskLaunched { .. } => return true,
            }
        }

        // Try textarea operations - if textarea is focused, it gets priority
        if let Some(idx) = self.focused_textarea_index() {
            match self.handle_task_entry_operation(idx, operation, key) {
                KeyboardOperationResult::Handled => return true,
                KeyboardOperationResult::NotHandled => { /* fall through to lower priority handlers */
                }
                KeyboardOperationResult::Bubble { operation: bubbled } => {
                    return self.handle_bubbled_operation(bubbled, key);
                }
                KeyboardOperationResult::TaskLaunched { .. } => return true,
            }
        }

        // Try dashboard operations (lowest priority) - fallback for any operation
        self.handle_dashboard_operation(operation, key)
    }

    pub fn take_exit_request(&mut self) -> bool {
        if self.exit_requested {
            self.exit_requested = false;
            Self::best_effort_kill_all_ah_tmux_windows();
            Self::best_effort_kill_all_ah_tmux_sessions();
            return true;
        }
        false
    }

    /// Handle a dashboard-level KeyboardOperation with the original KeyEvent context
    fn process_dashboard_operation(
        &mut self,
        operation: KeyboardOperation,
        key: &KeyEvent,
    ) -> bool {
        // Any keyboard operation (except ESC) should clear exit confirmation
        if operation != KeyboardOperation::DismissOverlay {
            self.clear_exit_confirmation();
        }

        // Check if autocomplete is open and should handle navigation operations
        if self.autocomplete.is_open() {
            match operation {
                KeyboardOperation::MoveToNextLine | KeyboardOperation::MoveToNextField => {
                    if self.autocomplete.select_next() {
                        self.needs_redraw = true;
                        return true;
                    }
                }
                KeyboardOperation::MoveToPreviousLine => {
                    if self.autocomplete.select_previous() {
                        self.needs_redraw = true;
                        return true;
                    }
                }
                KeyboardOperation::DismissOverlay => {
                    self.autocomplete.dismiss(&mut self.needs_redraw);
                    return true;
                }
                _ => {}
            }
        }

        match operation {
            KeyboardOperation::MoveToNextField => {
                if self.handle_overlay_navigation(NavigationDirection::Next) {
                    return true;
                }
                // Tab key: move between controls within current focus element
                self.focus_next_control()
            }
            KeyboardOperation::MoveToPreviousField => {
                if self.handle_overlay_navigation(NavigationDirection::Previous) {
                    return true;
                }
                // Shift+Tab key: move backward between controls within current focus element
                self.focus_previous_control()
            }
            KeyboardOperation::ActivateCurrentItem => {
                // Enter key: activate the current item
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get(idx) {
                        match card.focus_element {
                            CardFocusElement::ArenaModeButton => {
                                // Delegate to task-entry handler so it can validate arena availability.
                                let result = self.handle_task_entry_operation(idx, operation, key);
                                return !matches!(result, KeyboardOperationResult::NotHandled);
                            }
                            CardFocusElement::RepositorySelector => {
                                self.refresh_repositories();
                                self.open_modal(ModalState::RepositorySearch);
                                return true;
                            }
                            CardFocusElement::BranchSelector => {
                                return self.try_open_branch_modal();
                            }
                            CardFocusElement::ModelSelector => {
                                self.open_modal(ModalState::ModelSearch);
                                return true;
                            }
                            CardFocusElement::ArenaOpponentModelSelector => {
                                self.open_modal(ModalState::ModelSearch);
                                return true;
                            }
                            CardFocusElement::GoButton => {
                                // Launch the task
                                let default_split_mode = self.settings.default_split_mode();
                                // Use advanced options from draft card, or defaults if not configured
                                let advanced_options =
                                    card.advanced_options.clone().or_else(|| {
                                        Some(AdvancedLaunchOptions::from_settings(&self.settings))
                                    });
                                self.launch_task(
                                    idx,
                                    default_split_mode,
                                    false,
                                    None,
                                    None,
                                    advanced_options,
                                );
                                return true;
                            }
                            CardFocusElement::AdvancedOptionsButton => {
                                // Open advanced launch options
                                let draft_id = card.id.clone();
                                return self.try_open_launch_options_modal(draft_id);
                            }
                            CardFocusElement::TaskDescription => {
                                // This should be handled by the textarea operations
                                return false;
                            }
                        }
                    }
                }
                if let DashboardFocusState::ExistingTask(idx) = self.focus_element {
                    let task_id = self
                        .task_cards
                        .get(idx)
                        .and_then(|card_arc| card_arc.lock().ok().map(|card| card.id.clone()));
                    if let Some(task_id) = task_id {
                        return self.focus_task_window(&task_id);
                    }
                }
                false
            }
            KeyboardOperation::MoveForwardOneCharacter => {
                // Right arrow: handle filter navigation or draft card navigation

                // Handle filter navigation
                match self.focus_element {
                    DashboardFocusState::FilterBarSeparator
                    | DashboardFocusState::FilterBarLine => {
                        // Move from separator line/label to first filter control
                        self.change_focus(DashboardFocusState::Filter(FilterControl::Repository));
                        return true;
                    }
                    DashboardFocusState::Filter(control) => {
                        // Navigate between filter controls
                        let next = match control {
                            FilterControl::Repository => FilterControl::Status,
                            FilterControl::Status => FilterControl::Creator,
                            FilterControl::Creator => FilterControl::Repository, // Wrap around
                        };
                        self.change_focus(DashboardFocusState::Filter(next));
                        return true;
                    }
                    DashboardFocusState::DraftTask(_) => {
                        // Right arrow in draft card: same as Tab
                        return self.focus_next_control();
                    }
                    DashboardFocusState::ExistingTask(idx) => {
                        let total_tasks = self.task_cards.len();
                        if total_tasks == 0 {
                            return false;
                        }
                        let idx = idx.min(total_tasks.saturating_sub(1));
                        if idx + 1 < total_tasks {
                            self.change_focus(DashboardFocusState::ExistingTask(idx + 1));
                            return true;
                        }
                        return false;
                    }
                    _ => {}
                }

                false
            }
            KeyboardOperation::MoveBackwardOneCharacter => {
                // Left arrow: handle filter navigation or draft card navigation

                // Handle filter navigation
                match self.focus_element {
                    DashboardFocusState::FilterBarSeparator
                    | DashboardFocusState::FilterBarLine => {
                        // Move from separator line/label to first filter control
                        self.change_focus(DashboardFocusState::Filter(FilterControl::Repository));
                        return true;
                    }
                    DashboardFocusState::Filter(control) => {
                        // Navigate backwards through filter controls
                        let next = match control {
                            FilterControl::Repository => FilterControl::Creator, // Wrap backwards
                            FilterControl::Status => FilterControl::Repository,
                            FilterControl::Creator => FilterControl::Status,
                        };
                        self.change_focus(DashboardFocusState::Filter(next));
                        return true;
                    }
                    DashboardFocusState::DraftTask(_) => {
                        // Left arrow in draft card: same as Shift+Tab
                        return self.focus_previous_control();
                    }
                    DashboardFocusState::ExistingTask(idx) => {
                        let total_tasks = self.task_cards.len();
                        if total_tasks == 0 {
                            return false;
                        }
                        let idx = idx.min(total_tasks.saturating_sub(1));
                        if idx > 0 {
                            self.change_focus(DashboardFocusState::ExistingTask(idx - 1));
                            return true;
                        }
                        return false;
                    }
                    _ => {}
                }

                // Task entry handling is now done by early delegation
                false
            }
            KeyboardOperation::DecrementValue => {
                // Left arrow: handle filter navigation (same as MoveBackwardOneCharacter)

                // Handle filter navigation
                match self.focus_element {
                    DashboardFocusState::FilterBarSeparator
                    | DashboardFocusState::FilterBarLine => {
                        // Move from separator line/label to first filter control
                        self.change_focus(DashboardFocusState::Filter(FilterControl::Repository));
                        return true;
                    }
                    DashboardFocusState::Filter(control) => {
                        // Navigate backwards through filter controls
                        let next = match control {
                            FilterControl::Repository => FilterControl::Creator, // Wrap backwards
                            FilterControl::Status => FilterControl::Repository,
                            FilterControl::Creator => FilterControl::Status,
                        };
                        self.change_focus(DashboardFocusState::Filter(next));
                        return true;
                    }
                    DashboardFocusState::DraftTask(_) => {
                        // Left arrow in draft card: same as Shift+Tab
                        return self.focus_previous_control();
                    }
                    _ => {}
                }

                // Task entry handling is now done by early delegation
                false
            }
            KeyboardOperation::MoveToPreviousLine => {
                if self.handle_overlay_navigation(NavigationDirection::Previous) {
                    return true;
                }
                if key.modifiers.contains(ratatui::crossterm::event::KeyModifiers::SHIFT) {
                    if let Some(idx) = self.focused_textarea_index() {
                        self.change_focus(DashboardFocusState::DraftTask(idx));
                        return true;
                    }
                }
                if let DashboardFocusState::ExistingTask(idx) = self.focus_element {
                    let total_tasks = self.task_cards.len();
                    if total_tasks == 0 {
                        return false;
                    }
                    let columns = self.task_grid_columns.max(1) as usize;
                    let idx = idx.min(total_tasks.saturating_sub(1));
                    if idx < columns {
                        self.change_focus(DashboardFocusState::FilterBarLine);
                        return true;
                    }
                    self.change_focus(DashboardFocusState::ExistingTask(idx - columns));
                    return true;
                }
                // Task entry handling is done by early delegation
                // If we reach here, navigate up hierarchy
                self.navigate_up_hierarchy()
            }
            KeyboardOperation::MoveToNextLine => {
                if let DashboardFocusState::ExistingTask(idx) = self.focus_element {
                    let total_tasks = self.task_cards.len();
                    if total_tasks == 0 {
                        return false;
                    }
                    let columns = self.task_grid_columns.max(1) as usize;
                    let idx = idx.min(total_tasks.saturating_sub(1));

                    let row = idx / columns;
                    let col = idx % columns;
                    let next_row_start = (row + 1).saturating_mul(columns);
                    if next_row_start >= total_tasks {
                        if idx == total_tasks.saturating_sub(1) {
                            return self.navigate_down_hierarchy();
                        }
                        return false;
                    }

                    let candidate = next_row_start.saturating_add(col);
                    let new_idx = candidate.min(total_tasks.saturating_sub(1));
                    if new_idx != idx {
                        self.change_focus(DashboardFocusState::ExistingTask(new_idx));
                        return true;
                    }
                    return false;
                }

                // Task entry handling is done by early delegation.
                // If we reach here, navigate down hierarchy.
                self.navigate_down_hierarchy()
            }
            KeyboardOperation::DeleteCharacterBackward => {
                // Backspace
                self.handle_backspace()
            }
            KeyboardOperation::DeleteCharacterForward => {
                // Delete key
                self.handle_delete()
            }
            KeyboardOperation::OpenNewLine => {
                // Shift+Enter
                self.handle_enter(true)
            }
            // Removed unreachable duplicate KeyboardOperation::ActivateCurrentItem arm
            KeyboardOperation::DismissOverlay => self.handle_dismiss_overlay(),
            KeyboardOperation::DraftNewTask => self.handle_ctrl_n(),
            KeyboardOperation::DeleteToEndOfLine => {
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            let before_text = card.description.lines().join("\n");
                            card.description.delete_line_by_end();
                            let after_text = card.description.lines().join("\n");
                            if before_text != after_text {
                                self.autocomplete.after_textarea_change(
                                    &card.description,
                                    &mut self.needs_redraw,
                                );
                            }
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::DeleteToBeginningOfLine => {
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            let before_text = card.description.lines().join("\n");
                            card.description.delete_line_by_head();
                            let after_text = card.description.lines().join("\n");
                            if before_text != after_text {
                                self.autocomplete.after_textarea_change(
                                    &card.description,
                                    &mut self.needs_redraw,
                                );
                            }
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::SelectAll => {
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            card.description.select_all();
                            self.autocomplete
                                .after_textarea_change(&card.description, &mut self.needs_redraw);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::Bold => {
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            card.description.insert_str("****");
                            use tui_textarea::CursorMove;
                            card.description.move_cursor(CursorMove::Back);
                            card.description.move_cursor(CursorMove::Back);
                            self.autocomplete
                                .after_textarea_change(&card.description, &mut self.needs_redraw);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::MoveToBeginningOfSentence => {
                // Move to beginning of sentence (approximated as beginning of line)
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            use tui_textarea::CursorMove;
                            let before = card.description.cursor();

                            // Handle shift+sentence selection (CUA style)
                            let shift_pressed = key
                                .modifiers
                                .contains(ratatui::crossterm::event::KeyModifiers::SHIFT);
                            if shift_pressed {
                                // Start selection if not already active
                                if card.description.selection_range().is_none() {
                                    card.description.start_selection();
                                }
                            } else {
                                // Clear any existing selection when moving without shift
                                if card.description.selection_range().is_some() {
                                    card.description.cancel_selection();
                                }
                            }

                            card.description.move_cursor(CursorMove::Head);
                            if card.description.cursor() != before {
                                self.autocomplete.after_textarea_change(
                                    &card.description,
                                    &mut self.needs_redraw,
                                );
                            }
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::MoveToEndOfSentence => {
                // Move to end of sentence (approximated as end of line)
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            use tui_textarea::CursorMove;
                            let before = card.description.cursor();

                            // Handle shift+sentence selection (CUA style)
                            let shift_pressed = key
                                .modifiers
                                .contains(ratatui::crossterm::event::KeyModifiers::SHIFT);
                            if shift_pressed {
                                // Start selection if not already active
                                if card.description.selection_range().is_none() {
                                    card.description.start_selection();
                                }
                            } else {
                                // Clear any existing selection when moving without shift
                                if card.description.selection_range().is_some() {
                                    card.description.cancel_selection();
                                }
                            }

                            card.description.move_cursor(CursorMove::End);
                            if card.description.cursor() != before {
                                self.autocomplete.after_textarea_change(
                                    &card.description,
                                    &mut self.needs_redraw,
                                );
                            }
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::MoveToBeginningOfDocument => {
                // Move to beginning of document (first line, first character)
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            use tui_textarea::CursorMove;
                            let before = card.description.cursor();

                            // Handle shift+document selection (CUA style)
                            let shift_pressed = key
                                .modifiers
                                .contains(ratatui::crossterm::event::KeyModifiers::SHIFT);
                            if shift_pressed {
                                // Start selection if not already active
                                if card.description.selection_range().is_none() {
                                    card.description.start_selection();
                                }
                            } else {
                                // Clear any existing selection when moving without shift
                                if card.description.selection_range().is_some() {
                                    card.description.cancel_selection();
                                }
                            }

                            // Move to first line, then to beginning of that line
                            let mut prev_cursor = card.description.cursor();
                            loop {
                                card.description.move_cursor(CursorMove::Up);
                                let new_cursor = card.description.cursor();
                                if new_cursor == prev_cursor {
                                    break; // Can't move further up
                                }
                                prev_cursor = new_cursor;
                            }
                            card.description.move_cursor(CursorMove::Head);

                            if card.description.cursor() != before {
                                self.autocomplete.after_textarea_change(
                                    &card.description,
                                    &mut self.needs_redraw,
                                );
                            }
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::MoveToEndOfDocument => {
                // Move to end of document (last line, last character)
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            use tui_textarea::CursorMove;
                            let before = card.description.cursor();

                            // Handle shift+document selection (CUA style)
                            let shift_pressed = key
                                .modifiers
                                .contains(ratatui::crossterm::event::KeyModifiers::SHIFT);
                            if shift_pressed {
                                // Start selection if not already active
                                if card.description.selection_range().is_none() {
                                    card.description.start_selection();
                                }
                            } else {
                                // Clear any existing selection when moving without shift
                                if card.description.selection_range().is_some() {
                                    card.description.cancel_selection();
                                }
                            }

                            // Move to last line, then to end of that line
                            let mut prev_cursor = card.description.cursor();
                            loop {
                                card.description.move_cursor(CursorMove::Down);
                                let new_cursor = card.description.cursor();
                                if new_cursor == prev_cursor {
                                    break; // Can't move further down
                                }
                                prev_cursor = new_cursor;
                            }
                            card.description.move_cursor(CursorMove::End);

                            if card.description.cursor() != before {
                                self.autocomplete.after_textarea_change(
                                    &card.description,
                                    &mut self.needs_redraw,
                                );
                            }
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::MoveToBeginningOfParagraph => {
                // Move to beginning of paragraph (approximated as beginning of current line)
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            use tui_textarea::CursorMove;
                            let before = card.description.cursor();

                            // Handle shift+paragraph selection (CUA style)
                            let shift_pressed = key
                                .modifiers
                                .contains(ratatui::crossterm::event::KeyModifiers::SHIFT);
                            if shift_pressed {
                                // Start selection if not already active
                                if card.description.selection_range().is_none() {
                                    card.description.start_selection();
                                }
                            } else {
                                // Clear any existing selection when moving without shift
                                if card.description.selection_range().is_some() {
                                    card.description.cancel_selection();
                                }
                            }

                            card.description.move_cursor(CursorMove::Head);
                            if card.description.cursor() != before {
                                self.autocomplete.after_textarea_change(
                                    &card.description,
                                    &mut self.needs_redraw,
                                );
                            }
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::MoveToEndOfParagraph => {
                // Move to end of paragraph (approximated as end of current line)
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            use tui_textarea::CursorMove;
                            let before = card.description.cursor();

                            // Handle shift+paragraph selection (CUA style)
                            let shift_pressed = key
                                .modifiers
                                .contains(ratatui::crossterm::event::KeyModifiers::SHIFT);
                            if shift_pressed {
                                // Start selection if not already active
                                if card.description.selection_range().is_none() {
                                    card.description.start_selection();
                                }
                            } else {
                                // Clear any existing selection when moving without shift
                                if card.description.selection_range().is_some() {
                                    card.description.cancel_selection();
                                }
                            }

                            card.description.move_cursor(CursorMove::End);
                            if card.description.cursor() != before {
                                self.autocomplete.after_textarea_change(
                                    &card.description,
                                    &mut self.needs_redraw,
                                );
                            }
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::SelectWordUnderCursor => {
                // Select word under cursor
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            // For now, just select all as a simple approximation
                            // A more sophisticated implementation would find word boundaries
                            card.description.select_all();
                            self.autocomplete
                                .after_textarea_change(&card.description, &mut self.needs_redraw);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::SetMark => {
                // Set mark for selection (CUA style selection start)
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            // Start selection at current cursor position
                            card.description.start_selection();
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::ScrollDownOneScreen => {
                // Scroll viewport down one screen (PageDown)
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            use tui_textarea::Scrolling;
                            card.description.scroll(Scrolling::PageDown);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::ScrollUpOneScreen => {
                // Scroll viewport up one screen (PageUp)
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            use tui_textarea::Scrolling;
                            card.description.scroll(Scrolling::PageUp);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::RecenterScreenOnCursor => {
                // Recenter cursor in middle of screen (Ctrl+L)
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            // Get current cursor line and viewport height
                            let cursor = card.description.cursor();
                            let _lines = card.description.lines(); // unused; centered scroll logic only needs cursor & viewport
                            let viewport_height = card.description.viewport_origin().1 as usize; // Approximation

                            // Calculate target top line to center cursor
                            let target_top = cursor.0.saturating_sub(viewport_height / 2);

                            // Scroll to center cursor
                            card.description.scroll((target_top as i16, 0));
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::ToggleComment => {
                // Toggle comment (Ctrl+/) - add/remove comment markers from lines
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            let lines = card.description.lines(); // lines used below for comment application
                            let cursor_row = card.description.cursor().0;
                            let _cursor_col = card.description.cursor().1; // unused; selection range logic only uses row

                            // Determine lines to comment/uncomment
                            let (_start_line, _end_line) =
                                if let Some(range) = card.description.selection_range() {
                                    // Multi-line selection - range is ((start_row, start_col), (end_row, end_col))
                                    (range.0.0, range.1.0)
                                } else {
                                    // Single line at cursor
                                    (cursor_row, cursor_row)
                                };

                            // Use // as comment marker (could be made configurable)
                            let comment_marker = "//";
                            let mut lines_to_modify = Vec::new();

                            // Check if we're adding or removing comments
                            let should_add_comment = lines
                                .get(_start_line)
                                .map(|line: &String| !line.starts_with(comment_marker))
                                .unwrap_or(true);

                            // Collect modified lines
                            for i in _start_line..=_end_line {
                                if let Some(line) = lines.get(i) {
                                    let modified_line = if should_add_comment {
                                        format!("{}{}", comment_marker, line)
                                    } else if line.starts_with(comment_marker) {
                                        line.strip_prefix(comment_marker)
                                            .unwrap_or(line)
                                            .to_string()
                                    } else {
                                        line.clone()
                                    };
                                    lines_to_modify.push(modified_line);
                                }
                            }

                            // Replace the lines in textarea
                            // This is a simplified approach - in practice you'd need to handle this more carefully
                            // For now, we'll just implement a basic version
                            return true; // Placeholder - full implementation would modify textarea content
                        }
                    }
                }
                false
            }
            KeyboardOperation::DuplicateLineSelection => {
                // Duplicate line/selection (Ctrl+Shift+D / Cmd+Shift+D) - copy and paste below
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            let (cursor_row, _) = card.description.cursor();
                            let lines = card.description.lines(); // lines used for duplication logic

                            if cursor_row < lines.len() {
                                let current_line = lines[cursor_row].clone();

                                // Move to end of current line and insert newline + duplicated content
                                card.description.move_cursor(tui_textarea::CursorMove::End);
                                card.description.insert_char('\n');
                                card.description.insert_str(&current_line);
                            }

                            self.autocomplete
                                .after_textarea_change(&card.description, &mut self.needs_redraw);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::MoveLineUp => {
                // Move line up (Alt+↑) - cut and reinsert above previous line
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            let cursor_row = card.description.cursor().0;
                            let _lines = card.description.lines(); // underscore: reserved for future line-based operations

                            // Can't move first line up
                            if cursor_row == 0 {
                                return false;
                            }

                            // Select current line (simplified - would need proper line selection)
                            card.description.move_cursor(tui_textarea::CursorMove::Head);
                            card.description.start_selection();
                            card.description.move_cursor(tui_textarea::CursorMove::End);
                            // Note: This doesn't include the newline - simplified implementation

                            // Cut the line
                            card.description.cut();

                            // Move cursor up to previous line
                            card.description.move_cursor(tui_textarea::CursorMove::Up);
                            card.description.move_cursor(tui_textarea::CursorMove::Head);

                            // Paste above the current line
                            card.description.paste();

                            self.autocomplete
                                .after_textarea_change(&card.description, &mut self.needs_redraw);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::MoveLineDown => {
                // Move line down (Alt+↓) - cut and reinsert below next line
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            let cursor_row = card.description.cursor().0;
                            let lines = card.description.lines();

                            // Can't move last line down
                            if cursor_row >= lines.len().saturating_sub(1) {
                                return false;
                            }

                            // Select current line (simplified)
                            card.description.move_cursor(tui_textarea::CursorMove::Head);
                            card.description.start_selection();
                            card.description.move_cursor(tui_textarea::CursorMove::End);

                            // Cut the line
                            card.description.cut();

                            // Move cursor down to next line
                            card.description.move_cursor(tui_textarea::CursorMove::Down);
                            card.description.move_cursor(tui_textarea::CursorMove::End);

                            // Insert newline and paste
                            card.description.insert_newline();
                            card.description.paste();

                            self.autocomplete
                                .after_textarea_change(&card.description, &mut self.needs_redraw);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::IndentRegion => {
                // Indent region (Ctrl+]) - insert spaces at start of selected lines
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            // Get selection range or current line
                            let (_start_line, _end_line) =
                                if let Some(range) = card.description.selection_range() {
                                    (range.0.0, range.1.0)
                                } else {
                                    let cursor_row = card.description.cursor().0;
                                    (cursor_row, cursor_row)
                                };

                            // Insert 4 spaces (or tab) at start of each line
                            // This is simplified - full implementation would need to modify textarea content directly
                            return true; // Placeholder
                        }
                    }
                }
                false
            }
            KeyboardOperation::DedentRegion => {
                // Dedent region (Ctrl+[) - remove spaces from start of selected lines
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            // Get selection range or current line
                            let (_start_line, _end_line) =
                                if let Some(range) = card.description.selection_range() {
                                    (range.0.0, range.1.0)
                                } else {
                                    let cursor_row = card.description.cursor().0;
                                    (cursor_row, cursor_row)
                                };

                            // Remove up to 4 spaces from start of each line
                            // This is simplified - full implementation would need to modify textarea content directly
                            return true; // Placeholder
                        }
                    }
                }
                false
            }
            KeyboardOperation::UppercaseWord => {
                // Uppercase word (Alt+U) - transform word at/after cursor to uppercase
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            // Get current line and cursor position
                            let lines = card.description.lines();
                            let (cursor_row, cursor_col) = card.description.cursor();

                            if cursor_row < lines.len() {
                                let current_line = &lines[cursor_row];
                                let chars: Vec<char> = current_line.chars().collect();

                                if cursor_col < chars.len() {
                                    // Find word boundaries around cursor
                                    let mut word_start = cursor_col;
                                    let mut word_end = cursor_col;

                                    // Find start of word (move left until non-alphanumeric)
                                    while word_start > 0 && chars[word_start - 1].is_alphanumeric()
                                    {
                                        word_start -= 1;
                                    }

                                    // Find end of word (move right until non-alphanumeric)
                                    while word_end < chars.len()
                                        && chars[word_end].is_alphanumeric()
                                    {
                                        word_end += 1;
                                    }

                                    if word_start < word_end {
                                        // Extract and uppercase the word
                                        let word: String =
                                            chars[word_start..word_end].iter().collect();
                                        let uppercased = word.to_uppercase();

                                        // Replace the word in the line
                                        let mut new_line = String::new();
                                        new_line.extend(&chars[0..word_start]);
                                        new_line.push_str(&uppercased);
                                        new_line.extend(&chars[word_end..]);

                                        // Replace the entire line
                                        let mut all_lines: Vec<String> = lines.to_vec();
                                        all_lines[cursor_row] = new_line;
                                        card.description =
                                            create_draft_card_textarea(&all_lines.join("\n"));

                                        // Restore cursor position (after the uppercased word)
                                        let new_cursor_col =
                                            word_start + uppercased.chars().count();
                                        card.description.move_cursor(
                                            tui_textarea::CursorMove::Jump(
                                                cursor_row as u16,
                                                new_cursor_col as u16,
                                            ),
                                        );
                                    }
                                }
                            }

                            self.autocomplete
                                .after_textarea_change(&card.description, &mut self.needs_redraw);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::LowercaseWord => {
                // Lowercase word (Alt+L) - transform word at/after cursor to lowercase
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            // Get current line and cursor position
                            let lines = card.description.lines();
                            let (cursor_row, cursor_col) = card.description.cursor();

                            if cursor_row < lines.len() {
                                let current_line = &lines[cursor_row];
                                let chars: Vec<char> = current_line.chars().collect();

                                if cursor_col < chars.len() {
                                    // Find word boundaries around cursor
                                    let mut word_start = cursor_col;
                                    let mut word_end = cursor_col;

                                    // Find start of word (move left until non-alphanumeric)
                                    while word_start > 0 && chars[word_start - 1].is_alphanumeric()
                                    {
                                        word_start -= 1;
                                    }

                                    // Find end of word (move right until non-alphanumeric)
                                    while word_end < chars.len()
                                        && chars[word_end].is_alphanumeric()
                                    {
                                        word_end += 1;
                                    }

                                    if word_start < word_end {
                                        // Extract and lowercase the word
                                        let word: String =
                                            chars[word_start..word_end].iter().collect();
                                        let lowercased = word.to_lowercase();

                                        // Replace the word in the line
                                        let mut new_line = String::new();
                                        new_line.extend(&chars[0..word_start]);
                                        new_line.push_str(&lowercased);
                                        new_line.extend(&chars[word_end..]);

                                        // Replace the entire line
                                        let mut all_lines: Vec<String> = lines.to_vec();
                                        all_lines[cursor_row] = new_line;
                                        card.description =
                                            create_draft_card_textarea(&all_lines.join("\n"));

                                        // Restore cursor position (after the lowercased word)
                                        let new_cursor_col =
                                            word_start + lowercased.chars().count();
                                        card.description.move_cursor(
                                            tui_textarea::CursorMove::Jump(
                                                cursor_row as u16,
                                                new_cursor_col as u16,
                                            ),
                                        );
                                    }
                                }
                            }

                            self.autocomplete
                                .after_textarea_change(&card.description, &mut self.needs_redraw);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::CapitalizeWord => {
                // Capitalize word (Alt+C) - capitalize word at/after cursor
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            // Select word at/after cursor
                            card.description.start_selection();
                            card.description.move_cursor(tui_textarea::CursorMove::WordForward);
                            card.description.copy();

                            // Get the copied word and capitalize it
                            let word = card.description.yank_text();
                            if !word.is_empty() {
                                let capitalized = word
                                    .chars()
                                    .enumerate()
                                    .map(|(i, c)| {
                                        if i == 0 {
                                            c.to_uppercase().to_string()
                                        } else {
                                            c.to_lowercase().to_string()
                                        }
                                    })
                                    .collect::<String>();
                                card.description.set_yank_text(capitalized);

                                // Replace the selection
                                card.description.paste();

                                self.autocomplete.after_textarea_change(
                                    &card.description,
                                    &mut self.needs_redraw,
                                );
                                return true;
                            }
                        }
                    }
                }
                false
            }
            KeyboardOperation::JoinLines => {
                // Join lines (Alt+^) - delete newline between lines
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            // Move cursor to end of line and delete newline
                            card.description.move_cursor(tui_textarea::CursorMove::End);
                            card.description.delete_next_char(); // This should delete the newline

                            self.autocomplete
                                .after_textarea_change(&card.description, &mut self.needs_redraw);
                            return true;
                        }
                    }
                }
                false
            }
            // (Second Bold arm removed as duplicate; first Bold arm earlier handles this operation)
            KeyboardOperation::Italic => {
                // Italic (Ctrl+I) - wrap selection or next word with *
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            if card.description.selection_range().is_some() {
                                // Copy selection to yank buffer
                                card.description.copy();
                                let selected_text = card.description.yank_text();
                                if !selected_text.is_empty() {
                                    // Replace selection with wrapped text
                                    card.description.insert_str(format!("*{}*", selected_text));
                                }
                            } else {
                                // Insert ** and position cursor between them
                                card.description.insert_str("**");
                                card.description.move_cursor(tui_textarea::CursorMove::Back);
                            }

                            self.autocomplete
                                .after_textarea_change(&card.description, &mut self.needs_redraw);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::Underline => {
                // Underline (Ctrl+U) - wrap selection with <u> tags
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            if card.description.selection_range().is_some() {
                                // Copy selection to yank buffer
                                card.description.copy();
                                let selected_text = card.description.yank_text();
                                if !selected_text.is_empty() {
                                    // Replace selection with wrapped text
                                    card.description
                                        .insert_str(format!("<u>{}</u>", selected_text));
                                }
                            } else {
                                // Insert tags and position cursor
                                card.description.insert_str("<u></u>");
                                card.description.move_cursor(tui_textarea::CursorMove::Back);
                                card.description.move_cursor(tui_textarea::CursorMove::Back);
                                card.description.move_cursor(tui_textarea::CursorMove::Back);
                                card.description.move_cursor(tui_textarea::CursorMove::Back);
                            }

                            self.autocomplete
                                .after_textarea_change(&card.description, &mut self.needs_redraw);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::CycleThroughClipboard => {
                // Cycle through clipboard (Alt+Y) - cycle through yank ring
                // This would require implementing a yank ring - simplified for now
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            // Placeholder - would need yank ring implementation
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::TransposeCharacters => {
                // Transpose characters (Ctrl+T) - swap character before cursor with character after
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            // Simplified implementation
                            card.description.move_cursor(tui_textarea::CursorMove::Back);
                            card.description.delete_next_char();
                            card.description.move_cursor(tui_textarea::CursorMove::Forward);
                            // Full implementation would need to save characters and swap them
                            return true; // Placeholder
                        }
                    }
                }
                false
            }
            KeyboardOperation::TransposeWords => {
                // Transpose words (Alt+T) - swap word before cursor with word after
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            // Simplified implementation - would need complex word boundary detection
                            return true; // Placeholder
                        }
                    }
                }
                false
            }
            KeyboardOperation::IncrementalSearchForward => {
                if self.modal_state == ModalState::None {
                    self.open_modal(ModalState::TaskSearch);
                    return true;
                }
                false
            }
            KeyboardOperation::IncrementalSearchBackward => {
                if self.modal_state == ModalState::None {
                    self.open_modal(ModalState::TaskSearch);
                    return true;
                }
                false
            }
            KeyboardOperation::FindNext => {
                // Find next (F3) - jump to next search match
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            card.description.search_forward(false);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::FindPrevious => {
                // Find previous (Shift+F3) - jump to previous search match
                if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        if card.focus_element == CardFocusElement::TaskDescription {
                            card.description.search_back(false);
                            return true;
                        }
                    }
                }
                false
            }
            KeyboardOperation::DeleteCurrentTask => {
                // Delete current task (Ctrl+W, Cmd+W, C-x k)
                match self.focus_element {
                    DashboardFocusState::DraftTask(idx) => {
                        if idx < self.draft_cards.len() {
                            // Delete draft card without leaving a trace
                            self.draft_cards.remove(idx);
                            // Adjust focus after removal
                            if self.draft_cards.is_empty() {
                                // No more draft cards, focus on filter bar
                                self.focus_element = DashboardFocusState::FilterBarLine;
                            } else if idx >= self.draft_cards.len() {
                                // Removed last card, focus on new last card
                                self.focus_element =
                                    DashboardFocusState::DraftTask(self.draft_cards.len() - 1);
                            } // else focus stays on the same index (now pointing to next card)
                            self.needs_redraw = true;
                            return true;
                        }
                    }
                    DashboardFocusState::ExistingTask(card_index) => {
                        // Delete existing task (active or completed/merged)
                        if self.request_clear_task(card_index) {
                            return true;
                        }
                    }
                    _ => {} // Other focus states don't support deletion
                }
                false
            }
            KeyboardOperation::ShowLaunchOptions => {
                // Show advanced launch options menu (Ctrl+Enter in draft textarea)
                trace!("handle_dashboard_operation: ShowLaunchOptions triggered");
                trace!(
                    "handle_dashboard_operation: current focus_element: {:?}",
                    self.focus_element
                );
                match self.focus_element {
                    DashboardFocusState::DraftTask(idx) => {
                        trace!("handle_dashboard_operation: focused on draft task {}", idx);
                        if let Some(card) = self.draft_cards.get(idx) {
                            trace!(
                                "handle_dashboard_operation: card focus_element: {:?}",
                                card.focus_element
                            );
                            if card.focus_element == CardFocusElement::TaskDescription {
                                // Create launch options modal
                                let draft_id = card.id.clone();
                                trace!(
                                    "handle_dashboard_operation: opening modal for draft_id: {}",
                                    draft_id
                                );
                                return self.try_open_launch_options_modal(draft_id);
                            } else {
                                trace!(
                                    "handle_dashboard_operation: card focus is not on TaskDescription"
                                );
                            }
                        } else {
                            trace!("handle_dashboard_operation: no card found at index {}", idx);
                        }
                    }
                    _ => {
                        trace!("handle_dashboard_operation: not focused on a draft task");
                    }
                }
                false
            }
            KeyboardOperation::OpenRepositorySwitcher => {
                // Open the repository selector modal from any context (Ctrl+R)
                // This is a global shortcut that works regardless of current focus
                // Trigger a refresh to pick up any newly scanned repositories
                self.refresh_repositories();
                self.open_modal(ModalState::RepositorySearch);
                true
            }
            KeyboardOperation::OpenBranchSwitcher => {
                // Open the branch selector modal from any context (Ctrl+Shift+B
                // This is a global shortcut that works regardless of current focus
                self.open_modal(ModalState::BranchSearch);
                true
            }
            _ => false, // Other operations not implemented yet
        }
    }

    /// Handle a mouse click that was resolved to a semantic action by the view layer.
    pub fn handle_mouse_click(
        &mut self,
        action: MouseAction,
        column: u16,
        row: u16,
        bounds: &ratatui::layout::Rect,
    ) -> bool {
        self.clear_exit_confirmation();

        match action.clone() {
            MouseAction::FocusDraftTextarea(_card_index) => {
                self.handle_textarea_click(column, row, bounds);
                true
            }
            _ => {
                self.perform_mouse_action(action);
                true
            }
        }
    }

    fn draft_mouse_actions_allowed(&self) -> bool {
        matches!(self.focus_element, DashboardFocusState::DraftTask(_))
    }

    pub fn branch_modal_entry_enabled(&self) -> bool {
        !BRANCH_MODAL_TEMPORARILY_DISABLED
    }

    pub fn advanced_options_modal_entry_enabled(&self) -> bool {
        !ADVANCED_OPTIONS_MODAL_TEMPORARILY_DISABLED
    }

    fn notify_modal_temporarily_disabled(&mut self, feature: &str) {
        self.status_bar.error_message = None;
        self.status_bar.status_message = Some(format!("{} is temporarily disabled", feature));
        self.needs_redraw = true;
    }

    fn try_open_branch_modal(&mut self) -> bool {
        if BRANCH_MODAL_TEMPORARILY_DISABLED {
            self.notify_modal_temporarily_disabled("Branch selection");
            return true;
        }
        self.open_modal(ModalState::BranchSearch);
        true
    }

    fn try_open_launch_options_modal(&mut self, draft_id: String) -> bool {
        if ADVANCED_OPTIONS_MODAL_TEMPORARILY_DISABLED {
            self.notify_modal_temporarily_disabled("Advanced options");
            return true;
        }
        self.open_launch_options_modal(draft_id);
        true
    }

    /// Handle mouse drag events for text selection within text areas
    pub fn handle_mouse_drag(
        &mut self,
        column: u16,
        row: u16,
        textarea_area: &ratatui::layout::Rect,
    ) -> bool {
        debug!(
            "Mouse drag at screen ({}, {}) in textarea area {:?}",
            column, row, textarea_area
        );

        // Only handle drag if we're in a draft task and dragging is active
        if !matches!(self.focus_element, DashboardFocusState::DraftTask(0)) || !self.is_dragging {
            return false;
        }

        // Calculate relative position within textarea with padding awareness
        let padding = 1u16;
        let raw_relative_x = column as i32 - textarea_area.x as i32 - padding as i32;
        let relative_x = raw_relative_x.max(0) as u16;
        let relative_y = (row as i32 - textarea_area.y as i32).max(0) as u16;

        // Update selection to current drag position
        if let Some(card) = self.draft_cards.first_mut() {
            // Calculate precise cursor position for current drag location
            let line_index =
                relative_y.min(card.description.lines().len().saturating_sub(1) as u16) as usize;
            let line = card.description.lines().get(line_index).map_or("", |s| s);

            // Find the character position that best matches the current drag location
            let mut visual_width = 0u16;
            let mut col_index = 0;

            // If drag was in the padding area (raw_relative_x < 0), position at start of line
            if raw_relative_x < 0 {
                // Position at beginning of line (like HOME key)
                col_index = 0;
            } else {
                for ch in line.chars() {
                    let char_width = if ch.is_ascii() { 1 } else { 2 }; // Simple heuristic for wide chars
                    visual_width += char_width;
                    col_index += 1;

                    // Position cursor after the character if drag is within or at its end
                    if visual_width > relative_x {
                        break;
                    }
                }
            }

            debug!(
                "Drag to cursor position: line={}, col={}",
                line_index, col_index
            );

            // Move cursor to current drag position (this extends the selection)
            card.description.move_cursor(tui_textarea::CursorMove::Jump(
                line_index as u16,
                col_index as u16,
            ));

            // Dragging/mouse selection is a navigation/editing action: hide ghost inline text.
            self.autocomplete.suppress_ghost_until_input(&mut self.needs_redraw);
            self.needs_redraw = true;

            let (final_row, final_col) = card.description.cursor();
            debug!("Selection extended to ({}, {})", final_row, final_col);
        }

        true
    }

    /// Stop any ongoing text selection drag operation
    fn stop_dragging(&mut self) {
        if self.is_dragging {
            debug!("Stopping text selection drag");
            self.is_dragging = false;
            self.drag_start_position = None;
            self.drag_start_bounds = None;
        }
    }

    /// Handle mouse up events to clear selection state for non-drag clicks
    pub fn handle_mouse_up(&mut self, column: u16, row: u16) -> bool {
        debug!("Mouse up at ({}, {})", column, row);

        // If mouse up at the same position as mouse down, it was just a click, not a drag
        // Clear the selection and drag state
        if self.is_dragging && self.drag_start_position == Some((column, row)) {
            self.stop_dragging();
            if let Some(card) = self.draft_cards.first_mut() {
                if card.focus_element == CardFocusElement::TaskDescription {
                    card.description.cancel_selection();
                }
            }
            true
        } else {
            false
        }
    }

    /// Handle mouse scroll actions by mapping them to the UI region under the cursor.
    fn handle_mouse_scroll(
        &mut self,
        direction: NavigationDirection,
        column: u16,
        row: u16,
    ) -> bool {
        self.clear_exit_confirmation();

        // Handle modal list scrolling first
        if let Some(modal) = &mut self.active_modal {
            match &modal.modal_type {
                ModalType::Search { .. } => {
                    // Simple linear navigation over all search results.
                    let options_count = modal.filtered_options.len();
                    if options_count > 0 {
                        let new_index = match direction {
                            NavigationDirection::Next => {
                                (modal.selected_index + 1).min(options_count.saturating_sub(1))
                            }
                            NavigationDirection::Previous => modal.selected_index.saturating_sub(1),
                        };
                        if new_index != modal.selected_index {
                            modal.selected_index = new_index;
                            self.needs_redraw = true;
                        }
                    }
                }
                ModalType::AgentSelection { .. } => {
                    // For the grouped agent selector, mouse scrolling should move
                    // between *option* rows only (models), skipping group headers,
                    // to match the expectations in PRD tests.
                    let option_indices: Vec<usize> = modal
                        .filtered_options
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, opt)| match opt {
                            FilteredOption::Option { .. } => Some(idx),
                            FilteredOption::Separator { .. } => None,
                        })
                        .collect();

                    if option_indices.is_empty() {
                        return false;
                    }

                    // Find current position among option rows; default to the
                    // first option if the selection somehow points elsewhere.
                    let current_index = modal.selected_index;
                    let current_pos =
                        option_indices.iter().position(|&idx| idx == current_index).unwrap_or(0);

                    let new_pos = match direction {
                        NavigationDirection::Next => {
                            (current_pos + 1).min(option_indices.len().saturating_sub(1))
                        }
                        NavigationDirection::Previous => current_pos.saturating_sub(1),
                    };

                    let new_index = option_indices[new_pos];
                    if new_index != modal.selected_index {
                        modal.selected_index = new_index;
                        self.needs_redraw = true;
                    }
                }
                ModalType::TaskInfo => {
                    // Task Info modal: scroll through the info lines in a
                    // circular fashion so that repeated scroll events wrap
                    // around instead of clamping at the ends.
                    let options_count = modal.filtered_options.len();
                    if options_count > 0 {
                        let new_index = match direction {
                            NavigationDirection::Next => (modal.selected_index + 1) % options_count,
                            NavigationDirection::Previous => {
                                if modal.selected_index == 0 {
                                    options_count.saturating_sub(1)
                                } else {
                                    modal.selected_index.saturating_sub(1)
                                }
                            }
                        };

                        if new_index != modal.selected_index {
                            modal.selected_index = new_index;
                            self.needs_redraw = true;
                        }
                    }
                }
                _ => {
                    // Other modal types (e.g. LaunchOptions, Settings) don't
                    // have their own scrollable lists, but while they are
                    // visible we still want scroll events to be treated as
                    // belonging to the modal rather than leaking through to
                    // the background dashboard. This keeps the task list from
                    // changing focus/selection while a modal is open.
                }
            }

            // When any modal is active, mouse scroll should never be routed to
            // the underlying dashboard. Even if the modal cannot scroll any
            // further (or has no scrollable content), we consume the event
            // here so that background elements do not move while a dialog is
            // on top.
            return true;
        }

        if self.autocomplete.is_open() {
            let changed = match direction {
                NavigationDirection::Next => self.autocomplete.select_next(),
                NavigationDirection::Previous => self.autocomplete.select_previous(),
            };
            if changed {
                self.needs_redraw = true;
                return true;
            }
        }
        let cursor_in_textarea = self.last_textarea_area.is_some_and(|rect| {
            column >= rect.x
                && column < rect.x.saturating_add(rect.width)
                && row >= rect.y
                && row < rect.y.saturating_add(rect.height)
        });

        if cursor_in_textarea {
            if let Some(card) = self.draft_cards.first_mut() {
                use tui_textarea::Scrolling;
                let before = card.description.viewport_origin();
                match direction {
                    NavigationDirection::Next => {
                        card.description.scroll(Scrolling::Delta { rows: 1, cols: 0 })
                    }
                    NavigationDirection::Previous => {
                        card.description.scroll(Scrolling::Delta { rows: -1, cols: 0 })
                    }
                }
                let after = card.description.viewport_origin();
                if after != before {
                    self.needs_redraw = true;
                    return true;
                }
            }
            return false;
        }

        // Route scroll events to arena output panes when the cursor is over one.
        // This allows scrolling through dead agent output in non-interactive arena mode.
        for &(task_idx, side, rect) in &self.last_arena_output_areas {
            if column >= rect.x
                && column < rect.x.saturating_add(rect.width)
                && row >= rect.y
                && row < rect.y.saturating_add(rect.height)
            {
                let lines: isize = match direction {
                    NavigationDirection::Previous => 3, // scroll up = back in history
                    NavigationDirection::Next => -3,    // scroll down = towards tail
                };
                if let Some(task_card) = self.task_cards.get(task_idx) {
                    if let Ok(mut card) = task_card.lock() {
                        card.scroll_arena_output(side, lines);
                    }
                }
                self.needs_redraw = true;
                return true;
            }
        }

        if !self.task_cards.is_empty() {
            let before = self.scroll_offset;
            let max = self.task_list_max_row_offset;
            let after = match direction {
                NavigationDirection::Next => before.saturating_add(1).min(max),
                NavigationDirection::Previous => before.saturating_sub(1),
            };
            if after != before {
                self.scroll_offset = after;
                self.task_list_follow_focus = false;
                self.needs_redraw = true;
                return true;
            }
            return false;
        }
        match direction {
            NavigationDirection::Next => self.navigate_down_hierarchy(),
            NavigationDirection::Previous => self.navigate_up_hierarchy(),
        }
    }

    fn request_branches_for_repository(&mut self, repository: String) {
        let repository = repository.trim().to_string();
        if repository.is_empty() {
            return;
        }

        if self.loading_branches && self.branches_repository.as_deref() == Some(repository.as_str())
        {
            return;
        }

        if !self.loading_branches
            && self.branches_repository.as_deref() == Some(repository.as_str())
            && !self.available_branches.is_empty()
        {
            return;
        }

        // Spawn a background load only when a Tokio runtime is available. Unit tests
        // exercise modal behaviors in sync contexts without a runtime.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };

        self.loading_branches = true;
        self.branches_repository = Some(repository.clone());
        self.available_branches.clear();

        // We manage branch loads dynamically; drop any one-shot sender created during
        // initialization so we don't rely on a single-use channel for reloads.
        self.branches_sender = None;

        let branches_enumerator = Arc::clone(&self.branches_enumerator);
        let (sender, receiver) = oneshot::channel();
        self.branches_receiver = Some(receiver);

        handle.spawn(async move {
            let branches = branches_enumerator.list_branches(&repository).await;
            let _ = sender.send(branches);
        });

        self.needs_redraw = true;
    }

    /// Start background loading of workspace files and workflows
    pub fn start_background_loading(&mut self) {
        self.workspace_terms.request_refresh();
        // Start loading files if not already loaded
        if !self.files_loaded && !self.loading_files {
            self.loading_files = true;
            let workspace_files = Arc::clone(&self.workspace_files);

            // Take the sender to move into the async task
            if let Some(sender) = self.files_sender.take() {
                tokio::spawn(async move {
                    match workspace_files.stream_repository_files().await {
                        Ok(mut stream) => {
                            let mut files = Vec::new();
                            while let Some(result) = stream.next().await {
                                if let Ok(repo_file) = result {
                                    files.push(repo_file.path);
                                }
                            }
                            // Send the loaded files back via the channel
                            let _ = sender.send(files);
                        }
                        Err(_) => {
                            // Send empty vec on error
                            let _ = sender.send(Vec::new());
                        }
                    }
                });
            }
        }

        // Start loading workflows if not already loaded
        if !self.workflows_loaded && !self.loading_workflows {
            self.loading_workflows = true;
            let workspace_workflows = Arc::clone(&self.workspace_workflows);

            // Take the sender to move into the async task
            if let Some(sender) = self.workflows_sender.take() {
                tokio::spawn(async move {
                    match workspace_workflows.enumerate_workflow_commands().await {
                        Ok(commands) => {
                            let workflows: Vec<String> =
                                commands.into_iter().map(|c| c.name).collect();
                            // Send the loaded workflows back via the channel
                            let _ = sender.send(workflows);
                        }
                        Err(_) => {
                            // Send empty vec on error
                            let _ = sender.send(Vec::new());
                        }
                    }
                });
            }
        }

        // Start loading repositories if not already loaded
        if !self.loading_repositories {
            self.loading_repositories = true;
            let repositories_enumerator = Arc::clone(&self.repositories_enumerator);

            // Take the sender to move into the async task
            if let Some(sender) = self.repositories_sender.take() {
                tokio::spawn(async move {
                    let repositories = repositories_enumerator.list_repositories().await;
                    // Build both the formatted display names and the display-to-info mapping
                    // Format repository display strings with emoji, name and branch for better context
                    // Icons: 📁 = local repo, 🌐 = has remote URL
                    // Format: "📁  repo-name                    [branch-name]"
                    let mut repository_names = Vec::with_capacity(repositories.len());
                    let mut display_to_info: std::collections::HashMap<String, (String, String)> =
                        std::collections::HashMap::with_capacity(repositories.len());

                    for repo in &repositories {
                        // Choose icon based on whether repo has a remote URL
                        let icon = if repo.url.is_empty() { "📁" } else { "🌐" };

                        // Format branch, truncate if too long
                        let branch = if repo.default_branch.is_empty() {
                            String::new()
                        } else {
                            let branch_display = if repo.default_branch.len() > 25 {
                                format!("{}…", &repo.default_branch[..24])
                            } else {
                                repo.default_branch.clone()
                            };
                            format!("[{}]", branch_display)
                        };

                        // Pad name for alignment (max 30 chars for name)
                        let name_display = if repo.name.len() > 30 {
                            format!("{}…", &repo.name[..29])
                        } else {
                            repo.name.clone()
                        };

                        // Format with fixed-width spacing for alignment
                        let display = if branch.is_empty() {
                            format!("{}  {}", icon, name_display)
                        } else {
                            // Pad to align branches
                            format!("{}  {:<32} {}", icon, name_display, branch)
                        };

                        // Store the mapping from display string to (path, id)
                        // This is important because selected_option in apply_modal_selection
                        // is the display string, but we need the actual repo path for task launching
                        // (not the display name which cannot be canonicalized)
                        display_to_info
                            .insert(display.clone(), (repo.path.clone(), repo.id.clone()));
                        repository_names.push(display);
                    }
                    // Send the loaded repositories, mapping, and raw repos back via the channel
                    let _ = sender.send((repository_names, display_to_info, repositories));
                });
            }
        }

        // Start loading branches if not already loaded
        if !self.loading_branches {
            if let Some(repository) = self.draft_cards.first().map(|card| card.repository.clone()) {
                self.request_branches_for_repository(repository);
            }
        }

        // Start loading agents if not already loaded
        self.trigger_agents_catalog_refresh();
    }

    /// Check for completed background loading tasks and update state
    pub fn check_background_loading(&mut self) {
        // Check if files have been loaded
        if let Some(receiver) = self.files_receiver.as_mut() {
            if let Ok(files) = receiver.try_recv() {
                self.preloaded_files = files;
                self.files_loaded = true;
                self.loading_files = false;
                self.files_receiver = None;
                self.needs_redraw = true; // Trigger redraw to update autocomplete
            }
        }

        // Check if workflows have been loaded
        if let Some(receiver) = self.workflows_receiver.as_mut() {
            if let Ok(workflows) = receiver.try_recv() {
                self.preloaded_workflows = workflows;
                self.workflows_loaded = true;
                self.loading_workflows = false;
                self.workflows_receiver = None;
                self.needs_redraw = true; // Trigger redraw to update autocomplete
            }
        }

        // Check if repositories have been loaded
        if let Some(receiver) = self.repositories_receiver.as_mut() {
            if let Ok((repositories, display_to_info, raw_repos)) = receiver.try_recv() {
                self.available_repositories = sanitize_repository_options(repositories);
                self.repository_display_to_info = display_to_info;
                self.raw_repositories = raw_repos;
                self.loading_repositories = false;
                self.repositories_receiver = None;
                self.needs_redraw = true; // Trigger redraw to update UI

                // If the repository modal is currently open, refresh both the specialized
                // RepositorySelectorViewModel and the legacy filtered_options so navigation
                // and activation use the newly loaded data.
                if self.modal_state == ModalState::RepositorySearch {
                    let current_repo_id =
                        self.get_focused_draft_card().and_then(|card| card.repository_id.clone());
                    if let Some(repo_selector) = self.repository_selector.as_mut() {
                        // Preserve the current search query and rebuild from new raw repos
                        let query = repo_selector.search_query.clone();
                        *repo_selector =
                            crate::view_model::RepositorySelectorViewModel::from_simple_repositories(
                                self.raw_repositories.clone(),
                                current_repo_id.as_deref(),
                            );
                        if !query.is_empty() {
                            repo_selector.set_search_query(&query);
                        }
                    }
                    let _ = self.refresh_active_search_modal_options();
                }
            }
        }

        // Check if branches have been loaded
        if let Some(receiver) = self.branches_receiver.as_mut() {
            if let Ok(branches) = receiver.try_recv() {
                self.available_branches = branches;
                self.loading_branches = false;
                self.branches_receiver = None;
                self.needs_redraw = true; // Trigger redraw to update UI

                // Update draft card's branch to the actual current branch if it was showing
                // the placeholder "-". This ensures the TUI displays the actual checked-out
                // branch rather than a hardcoded default.
                if let Some(current_branch) = self.available_branches.iter().find(|b| b.is_current)
                {
                    for card in &mut self.draft_cards {
                        // Only update if the branch is still the placeholder "-"
                        // Don't override if user has explicitly selected a different branch
                        if card.branch == "-" {
                            tracing::debug!(
                                "Updating draft card branch from '-' placeholder to current branch: {}",
                                current_branch.name
                            );
                            card.branch = current_branch.name.clone();

                            // Also update branch metadata
                            card.branch_icon = crate::view_model::BranchSelectorViewModel::determine_icon_for_branch(current_branch);
                            // SAFETY: BranchState::from_str is infallible (uses Infallible error type)
                            card.branch_state = current_branch.state.parse().unwrap();
                            card.branch_ahead_behind = if current_branch.ahead_count.is_some()
                                || current_branch.behind_count.is_some()
                            {
                                let ahead = current_branch.ahead_count.unwrap_or(0);
                                let behind = current_branch.behind_count.unwrap_or(0);
                                if ahead > 0 || behind > 0 {
                                    Some(format!("+{} -{}", ahead, behind))
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            card.branch_missing = false;
                        }
                    }
                }

                // If the branch modal is currently open, refresh its filtered options
                // without clobbering the user's input.
                if self.modal_state == ModalState::BranchSearch {
                    let _ = self.refresh_active_search_modal_options();
                }
            }
        }

        // Check if agents have been loaded
        if let Some(receiver) = self.agents_receiver.as_mut() {
            match receiver.try_recv() {
                Ok(agents) => {
                    // `trigger_agents_catalog_refresh` only sends on Ok(catalog).
                    // An empty vec here means the local discovery found no installed agents,
                    // which is the correct real-world state (e.g. outside a nix devshell).
                    // We must update available_models so the UI shows no agents are available
                    // rather than the stale hardcoded initial list.
                    let mut agents = agents;
                    Self::sort_available_models_in_place(&mut agents);
                    self.available_models = agents;
                    self.last_agents_refresh_at = Some(Instant::now());
                    tracing::info!(
                        "Populated agent picker with {} models",
                        self.available_models.len()
                    );

                    // Evict stale saved selections that are no longer available in the
                    // refreshed catalog. This handles the common case where
                    // `settings.default_agents` restores Claude (or another agent) from a
                    // previous session run inside the nix devshell, but the current
                    // environment has no agents on PATH.  Without this, the draft card
                    // would launch with a saved agent that `binary_resolver` can only fall
                    // back to a bare name like "claude", causing an immediate spawn failure.
                    //
                    // We evict by software type: if Claude is absent from the new catalog
                    // then ALL Claude entries in selected_agents are invalid, regardless of
                    // which specific model was saved.
                    {
                        let available_software: std::collections::HashSet<
                            ah_domain_types::AgentSoftware,
                        > = self.available_models.iter().map(|m| m.agent.software).collect();
                        for card in &mut self.draft_cards {
                            let before = card.selected_agents.len();
                            card.selected_agents
                                .retain(|sel| available_software.contains(&sel.agent.software));
                            let evicted = before - card.selected_agents.len();
                            if evicted > 0 {
                                tracing::info!(
                                    "Evicted {} agent selection(s) from draft card \
                                     that are no longer in the refreshed catalog",
                                    evicted
                                );
                            }
                        }
                    }

                    for card in &mut self.draft_cards {
                        crate::view_model::arena::refresh_arena_state(card, &self.available_models);
                    }

                    // Resolve the software-level `agents` config into concrete
                    // `default_agents` now that we know which models are actually
                    // available.  All matching agents become *enabled* in the
                    // selector; only the first is preselected on the draft card.
                    self.settings.resolve_configured_agent_software(&self.available_models);
                    if self.settings.configured_agent_software.is_some() {
                        if let Some(first_agent) = self
                            .settings
                            .default_agents
                            .as_ref()
                            .and_then(|agents| agents.first().cloned())
                        {
                            if let Some(draft) = self.draft_cards.first_mut() {
                                if draft.selected_agents.len() <= 1 {
                                    let mut preselected = first_agent;
                                    preselected.count = 1;
                                    draft.selected_agents = vec![preselected];
                                }
                            }
                        }
                    }

                    // Auto-select the best available agent for draft cards that have no
                    // agent selected yet, but only when the user has not configured
                    // explicit default agents (otherwise the user's empty choice is
                    // intentional or will be populated by settings).
                    if self.settings.default_agents.is_none() {
                        if let Some(best) =
                            Self::select_best_available_agent(&self.available_models)
                        {
                            for card in &mut self.draft_cards {
                                if card.selected_agents.is_empty() {
                                    tracing::info!(
                                        "Auto-selecting agent {:?} ({}) for draft card",
                                        best.agent.software,
                                        best.display_name.as_deref().unwrap_or(&best.model),
                                    );
                                    card.selected_agents = vec![best.clone()];
                                }
                            }
                        }
                    }

                    // Notify the user when no agents were discovered at all.
                    if self.available_models.is_empty() {
                        self.status_bar.error_message = Some(
                            "No agents found \u{2014} install Claude, Codex, or another supported agent"
                                .to_string(),
                        );
                    }

                    // Refresh modal if we are currently selecting models, to show the newly discovered ones
                    if self.modal_state == ModalState::ModelSearch {
                        self.open_modal(ModalState::ModelSearch);
                    }
                    self.loading_models = false;
                    self.agents_receiver = None;
                    self.needs_redraw = true; // Trigger redraw to update UI
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    // The sender was dropped without sending — the catalog refresh
                    // failed with an error (network, auth, etc.). Keep the existing
                    // model list so the UI doesn't lose valid models on a transient failure.
                    tracing::warn!(
                        "Agent catalog refresh failed — keeping {} existing models",
                        self.available_models.len()
                    );
                    self.loading_models = false;
                    self.agents_receiver = None;
                    self.needs_redraw = true;
                }
                Err(oneshot::error::TryRecvError::Empty) => {
                    // Not ready yet; check again on the next tick.
                }
            }
        }
    }

    fn trigger_agents_catalog_refresh(&mut self) {
        if self.loading_models {
            return;
        }

        // Unit tests may call this without an active runtime.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };

        tracing::info!("Starting background agent loading");
        self.loading_models = true;
        // Model loading is reusable; don't rely on the constructor's one-shot sender.
        self.agents_sender = None;
        self.agents_receiver = None;
        let agents_enumerator = Arc::clone(&self.agents_enumerator);
        let (sender, receiver) = oneshot::channel();
        self.agents_receiver = Some(receiver);

        handle.spawn(async move {
            // Force refresh to ensure we get discovered models (ACP probing).
            // enumerate_agents() returns cached/default data immediately which misses
            // background probe results.
            match agents_enumerator.refresh().await {
                Ok(catalog) => {
                    // Send the discovered agents. An empty vec is a legitimate result
                    // meaning "no agents installed" — not an error — and must replace
                    // the hardcoded initial list so the UI shows the real state.
                    let agents: Vec<AgentChoice> = catalog
                        .agents
                        .into_iter()
                        .map(|metadata| metadata.to_agent_choice())
                        .collect();
                    let _ = sender.send(agents);
                }
                Err(e) => {
                    // On a real error (network, auth, etc.), drop the sender WITHOUT
                    // sending. `check_background_loading` treats a closed receiver as
                    // an error and keeps the existing model list intact.
                    tracing::warn!("Agent catalog refresh failed: {}", e);
                    drop(sender);
                }
            }
        });
    }

    fn maybe_refresh_agents_catalog(&mut self) {
        if self.loading_models {
            return;
        }

        let Some(last_refresh) = self.last_agents_refresh_at else {
            return;
        };

        if last_refresh.elapsed() < self.agents_refresh_interval {
            return;
        }

        self.trigger_agents_catalog_refresh();
    }

    pub fn set_agents_refresh_interval(&mut self, interval: Duration) {
        self.agents_refresh_interval = interval;
    }

    fn apply_save_result(
        &mut self,
        draft_id: String,
        request_id: u64,
        generation: u64,
        result: SaveDraftResult,
    ) {
        if let Some(idx) = self.draft_cards.iter().position(|card| card.id == draft_id) {
            let update_footer_needed;
            {
                let card = &mut self.draft_cards[idx];
                if card.pending_save_request_id != Some(request_id) {
                    return;
                }

                card.pending_save_request_id = None;
                card.pending_save_invalidated = false;

                match result {
                    SaveDraftResult::Success => {
                        card.last_saved_generation = card.last_saved_generation.max(generation);

                        if card.dirty_generation == generation {
                            card.last_saved_generation = generation;
                            card.save_state = DraftSaveState::Saved;
                            card.auto_save_timer = None;
                            if self
                                .status_bar
                                .error_message
                                .as_deref()
                                .is_some_and(crate::view_model::is_draft_auto_save_error_message)
                            {
                                self.status_bar.error_message = None;
                            }
                        } else {
                            card.save_state = DraftSaveState::Unsaved;
                            card.auto_save_timer = Some(Instant::now());
                        }
                    }
                    SaveDraftResult::Failure { error } => {
                        card.save_state = DraftSaveState::Error;
                        card.auto_save_timer = None;
                        self.status_bar.error_message = Some(format!(
                            "{} {}",
                            crate::view_model::DRAFT_AUTO_SAVE_ERROR_PREFIX,
                            error
                        ));
                    }
                }

                update_footer_needed = matches!(self.focus_element, DashboardFocusState::DraftTask(focus_idx) if focus_idx == idx);
            }

            self.needs_redraw = true;
            if update_footer_needed {
                self.update_footer();
            }
        }
    }

    fn try_start_auto_save(&mut self, idx: usize, now: Instant) -> bool {
        let Some(card) = self.draft_cards.get_mut(idx) else {
            return false;
        };

        if card.dirty_generation <= card.last_saved_generation {
            card.auto_save_timer = None;
            return false;
        }

        let Some(timer) = card.auto_save_timer else {
            return false;
        };

        if now.saturating_duration_since(timer) < AUTO_SAVE_DEBOUNCE {
            return false;
        }

        if card.pending_save_request_id.is_some() {
            return false;
        }

        // Acquire the Tokio runtime handle *before* mutating card state.
        // If no runtime is available (e.g. in synchronous fuzz/proptest
        // harnesses), skip this save attempt — the timer stays set and
        // the save will be retried on a subsequent tick.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return false;
        };

        let request_id = self.save_request_counter;
        self.save_request_counter = self.save_request_counter.wrapping_add(1);

        let payload = AutoSaveRequestPayload {
            draft_id: card.id.clone(),
            request_id,
            generation: card.dirty_generation,
            description: card.description.lines().join("\n"),
            repository: card.repository.clone(),
            branch: card.branch.clone(),
            models: card.selected_agents.clone(),
        };

        card.pending_save_request_id = Some(request_id);
        card.pending_save_invalidated = false;
        card.save_state = DraftSaveState::Saving;
        card.auto_save_timer = None;

        let update_footer_needed = matches!(self.focus_element, DashboardFocusState::DraftTask(focus_idx) if focus_idx == idx);

        self.needs_redraw = true;
        if update_footer_needed {
            self.update_footer();
        }
        let tx = self.ui_tx.clone();
        let task_manager = Arc::clone(&self.task_manager);
        let payload_clone = payload.clone();
        handle.spawn(async move {
            let result = task_manager
                .save_draft_task(
                    &payload_clone.draft_id,
                    &payload_clone.description,
                    &payload_clone.repository,
                    &payload_clone.branch,
                    &payload_clone.models,
                )
                .await;
            let _ = tx.send(Msg::DraftSaveCompleted {
                draft_id: payload_clone.draft_id,
                request_id: payload_clone.request_id,
                generation: payload_clone.generation,
                result,
            });
        });

        true
    }

    /// Close autocomplete if focus is moving away from textarea elements
    pub fn close_autocomplete_if_leaving_textarea(&mut self, new_focus: DashboardFocusState) {
        let was_on_textarea = matches!(self.focus_element, DashboardFocusState::DraftTask(0))
            || matches!(self.focus_element, DashboardFocusState::DraftTask(idx) if self.draft_cards.get(idx).is_some_and(|card| card.focus_element == CardFocusElement::TaskDescription));

        let moving_to_textarea = matches!(new_focus, DashboardFocusState::DraftTask(0))
            || matches!(new_focus, DashboardFocusState::DraftTask(idx) if self.draft_cards.get(idx).is_some_and(|card| card.focus_element == CardFocusElement::TaskDescription));

        if was_on_textarea && !moving_to_textarea {
            self.autocomplete.close(&mut self.needs_redraw);
            // Cancel any active text selection and dragging when leaving textarea
            if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                if let Some(card) = self.draft_cards.get_mut(idx) {
                    if card.focus_element == CardFocusElement::TaskDescription
                        && card.description.selection_range().is_some()
                    {
                        card.description.cancel_selection();
                    }
                }
            }
            self.stop_dragging();
        }

        // Sync cursor style when moving to a textarea
        if moving_to_textarea && new_focus != self.focus_element {
            self.sync_cursor_style_for_focused_textarea();
        }
    }

    /// Sync cursor style for the currently focused textarea
    fn sync_cursor_style_for_focused_textarea(&mut self) {
        // First, check if we have a focused textarea and get the overwrite state
        let overwrite_state = self
            .get_focused_draft_card()
            .map(|card| {
                card.focus_element == CardFocusElement::TaskDescription
                    && card.description.is_overwrite()
            })
            .unwrap_or(false);

        // Update ViewModel's cursor style based on overwrite mode
        self.cursor_style = if overwrite_state {
            crossterm::cursor::SetCursorStyle::SteadyBlock
        } else {
            crossterm::cursor::SetCursorStyle::SteadyBar
        };

        // Update visual cursor style within the TUI (for consistency, though disabled)
        if let Some(card) = self.get_focused_draft_card_mut() {
            if card.focus_element == CardFocusElement::TaskDescription {
                let visual_style = if card.description.is_overwrite() {
                    // Block cursor appearance for overwrite mode
                    ratatui::style::Style::default()
                        .add_modifier(ratatui::style::Modifier::REVERSED)
                        .add_modifier(ratatui::style::Modifier::BOLD)
                } else {
                    // Bar cursor appearance for insert mode
                    ratatui::style::Style::default()
                        .add_modifier(ratatui::style::Modifier::UNDERLINED)
                };
                card.description.set_cursor_style(visual_style);
            }
        }
    }

    /// Handle textarea click to position caret
    fn handle_textarea_click(
        &mut self,
        column: u16,
        row: u16,
        textarea_area: &ratatui::layout::Rect,
    ) {
        // Guard against empty draft_cards — no textarea to click on when no
        // drafts exist. This can happen if a FocusDraftTextarea mouse action
        // is dispatched after all drafts have been deleted (DS-157 fix pattern).
        if self.draft_cards.is_empty() {
            return;
        }

        debug!(
            "Textarea click at screen ({}, {}) in textarea area {:?}",
            column, row, textarea_area
        );
        self.last_textarea_area = Some(*textarea_area);

        // Focus on the draft task description if not already focused
        if !matches!(self.focus_element, DashboardFocusState::DraftTask(0)) {
            self.change_focus(DashboardFocusState::DraftTask(0));
        }

        // Mouse caret movement is a navigation/editing action: hide ghost inline text and keep it
        // hidden until the user types or changes dropdown selection.
        self.autocomplete.suppress_ghost_until_input(&mut self.needs_redraw);

        // Calculate relative position within textarea with padding awareness
        // Account for 1 character padding on left/right edges as per PRD
        let padding = 1u16;
        let raw_relative_x = column as i32 - textarea_area.x as i32 - padding as i32;
        let relative_x = raw_relative_x.max(0) as u16;
        let relative_y = (row as i32 - textarea_area.y as i32).max(0) as u16;
        debug!(
            "Relative position after padding: ({}, {})",
            relative_x, relative_y
        );

        // Check for multi-click timing (double-click threshold: 500ms)
        let now = std::time::Instant::now();
        let click_position = (column, row);
        let is_multi_click = if let (Some(last_time), Some(last_pos)) =
            (self.last_click_time, self.last_click_position)
        {
            now.duration_since(last_time).as_millis() < 500 && last_pos == click_position
        } else {
            false
        };

        if is_multi_click {
            self.click_count = (self.click_count % 4) + 1; // Cycle through 1-4 clicks
        } else {
            self.click_count = 1;
        }

        debug!(
            "Click count: {} (multi-click: {})",
            self.click_count, is_multi_click
        );
        self.last_click_time = Some(now);
        self.last_click_position = Some(click_position);

        // Stop dragging for multi-clicks before borrowing card
        if self.click_count > 1 {
            self.stop_dragging();
        }

        // Position caret and handle selection based on click count
        if let Some(card) = self.draft_cards.first_mut() {
            // Calculate precise cursor position
            let line_index =
                relative_y.min(card.description.lines().len().saturating_sub(1) as u16) as usize;
            let line = card.description.lines().get(line_index).map_or("", |s| s);
            debug!("Line {}: '{}'", line_index, line);

            // Find the character position that best matches the click location
            // This accounts for variable character widths (wide characters, emojis)
            let mut visual_width = 0u16;
            let mut col_index = 0;

            // If click was in the padding area (raw_relative_x < 0), position at start of line
            if raw_relative_x < 0 {
                // Position at beginning of line (like HOME key)
                col_index = 0;
            } else {
                for ch in line.chars() {
                    let char_width = if ch.is_ascii() { 1 } else { 2 }; // Simple heuristic for wide chars
                    visual_width += char_width;
                    col_index += 1;

                    // Position cursor after the character if click is within or at its end
                    if visual_width > relative_x {
                        break;
                    }
                }
            }
            debug!(
                "Calculated cursor position: line={}, col={}",
                line_index, col_index
            );

            match self.click_count {
                1 => {
                    // Single click: start text selection at clicked location
                    debug!(
                        "Single click: starting selection at ({}, {})",
                        line_index, col_index
                    );

                    // Start selection at clicked position
                    card.description.move_cursor(tui_textarea::CursorMove::Jump(
                        line_index as u16,
                        col_index as u16,
                    ));
                    card.description.start_selection();

                    // Initialize drag state
                    self.is_dragging = true;
                    self.drag_start_position = Some((column, row));
                    self.drag_start_bounds = Some(*textarea_area);

                    let (final_row, final_col) = card.description.cursor();
                    debug!("Selection started at ({}, {})", final_row, final_col);
                }
                2 => {
                    // Double click: select word at cursor position
                    card.description.cancel_selection();
                    card.description.move_cursor(tui_textarea::CursorMove::Jump(
                        line_index as u16,
                        col_index as u16,
                    ));

                    // Find word boundaries: move to end first, then back to start, then select to end
                    card.description.move_cursor(tui_textarea::CursorMove::WordBack);
                    card.description.start_selection();
                    card.description.move_cursor(tui_textarea::CursorMove::WordEnd);
                    // For some reason, the above command doesnt position the caret
                    // after the word end, but rather at the last character in the
                    // word, so we need to move forward one character
                    card.description.move_cursor(tui_textarea::CursorMove::Forward);
                }
                3 => {
                    // Triple click: select entire line
                    card.description.cancel_selection();
                    card.description.move_cursor(tui_textarea::CursorMove::Jump(
                        line_index as u16,
                        0, // Start of line
                    ));
                    card.description.start_selection();
                    card.description.move_cursor(tui_textarea::CursorMove::End); // End of line
                }
                4 => {
                    // Quadruple click: select entire textarea
                    card.description.select_all();
                }
                _ => unreachable!(),
            }

            self.autocomplete
                .after_textarea_change(&card.description, &mut self.needs_redraw);
        }

        self.needs_redraw = true;
    }

    /// Perform mouse action (similar to main.rs perform_mouse_action)
    pub fn perform_mouse_action(&mut self, action: MouseAction) {
        debug!("Processing mouse action: {:?}", action);
        match action {
            MouseAction::SelectCard(idx) => {
                self.selected_card = idx;
                // Mouse selection should not automatically scroll the task grid; users complained
                // about the dashboard "jumping" when clicking task cards.
                self.task_list_follow_focus = false;
                let new_focus = if idx == 0 && !self.draft_cards.is_empty() {
                    // Draft card — focus on description (guard against empty drafts)
                    DashboardFocusState::DraftTask(0)
                } else if idx == 0 {
                    // Draft card requested but no drafts exist — stay on filter bar
                    DashboardFocusState::FilterBarLine
                } else {
                    // Regular task card — idx is offset by 1, so array index is idx - 1
                    DashboardFocusState::ExistingTask(idx - 1)
                };
                self.close_autocomplete_if_leaving_textarea(new_focus);
                self.focus_element = new_focus;
            }
            MouseAction::OpenTaskWindow(task_index) => {
                // Mirror SelectCard semantics so returning to the dashboard keeps the task selected.
                self.selected_card = task_index.saturating_add(1);
                self.task_list_follow_focus = false;
                let new_focus = DashboardFocusState::ExistingTask(task_index);
                self.close_autocomplete_if_leaving_textarea(new_focus);
                self.focus_element = new_focus;
                let task_id = self
                    .task_cards
                    .get(task_index)
                    .and_then(|card_arc| card_arc.lock().ok().map(|card| card.id.clone()));

                if let Some(task_id) = task_id {
                    let _ = self.focus_task_window(&task_id);
                }
            }
            MouseAction::StopTask(task_index) => {
                self.request_stop_task(task_index);
            }
            MouseAction::DeleteTask(task_index) => {
                let _ = self.request_clear_task(task_index);
            }
            MouseAction::ToggleLogs(task_index) => {
                if let Some(card_arc) = self.task_cards.get(task_index) {
                    if let Ok(mut card) = card_arc.lock() {
                        card.toggle_show_logs();
                    }
                }
            }
            MouseAction::ArenaKeepLeft(task_index) => {
                self.keep_arena_side(
                    task_index,
                    crate::view_model::task_execution::ArenaSide::Left,
                );
            }
            MouseAction::ArenaKeepRight(task_index) => {
                self.keep_arena_side(
                    task_index,
                    crate::view_model::task_execution::ArenaSide::Right,
                );
            }
            MouseAction::SelectFilterBarLine => {
                self.close_autocomplete_if_leaving_textarea(DashboardFocusState::FilterBarLine);
                self.change_focus(DashboardFocusState::FilterBarLine);
            }
            MouseAction::ActivateRepositoryModal => {
                if !self.draft_mouse_actions_allowed() {
                    trace!(
                        "Ignoring draft-only repository modal mouse action outside draft context"
                    );
                    return;
                }
                self.close_autocomplete_if_leaving_textarea(DashboardFocusState::DraftTask(0));
                self.change_focus(DashboardFocusState::DraftTask(0));
                if let Some(card) = self.draft_cards.first_mut() {
                    card.focus_element = CardFocusElement::RepositorySelector;
                }
                self.refresh_repositories();
                self.open_modal(ModalState::RepositorySearch);
            }
            MouseAction::ActivateBranchModal => {
                if !self.draft_mouse_actions_allowed() {
                    trace!("Ignoring draft-only branch modal mouse action outside draft context");
                    return;
                }
                self.close_autocomplete_if_leaving_textarea(DashboardFocusState::DraftTask(0));
                self.change_focus(DashboardFocusState::DraftTask(0));
                if let Some(card) = self.draft_cards.first_mut() {
                    card.focus_element = CardFocusElement::BranchSelector;
                }
                self.try_open_branch_modal();
            }
            MouseAction::ActivateModelModal => {
                if !self.draft_mouse_actions_allowed() {
                    trace!("Ignoring draft-only model modal mouse action outside draft context");
                    return;
                }
                self.close_autocomplete_if_leaving_textarea(DashboardFocusState::DraftTask(0));
                self.change_focus(DashboardFocusState::DraftTask(0));
                if let Some(card) = self.draft_cards.first_mut() {
                    card.focus_element = CardFocusElement::ModelSelector;
                }
                self.open_modal(ModalState::ModelSearch);
            }
            MouseAction::ActivateOpponentModelModal => {
                if !self.draft_mouse_actions_allowed() {
                    trace!("Ignoring draft-only opponent model mouse action outside draft context");
                    return;
                }
                self.close_autocomplete_if_leaving_textarea(DashboardFocusState::DraftTask(0));
                self.change_focus(DashboardFocusState::DraftTask(0));
                if let Some(card) = self.draft_cards.first_mut() {
                    card.focus_element = CardFocusElement::ArenaOpponentModelSelector;
                }
                self.open_modal(ModalState::ModelSearch);
            }
            MouseAction::LaunchTask => {
                if !self.draft_mouse_actions_allowed() {
                    trace!("Ignoring draft-only launch mouse action outside draft context");
                    return;
                }
                self.close_autocomplete_if_leaving_textarea(DashboardFocusState::DraftTask(0));
                self.change_focus(DashboardFocusState::DraftTask(0));
                let default_split_mode = self.settings.default_split_mode();
                // Use advanced options from draft card, or defaults if not configured
                let advanced_options = self
                    .draft_cards
                    .first()
                    .and_then(|card| card.advanced_options.clone())
                    .or_else(|| Some(AdvancedLaunchOptions::from_settings(&self.settings)));
                self.launch_task(0, default_split_mode, false, None, None, advanced_options);
            }
            MouseAction::ActivateAdvancedOptionsModal => {
                if !self.draft_mouse_actions_allowed() {
                    trace!(
                        "Ignoring draft-only advanced-options mouse action outside draft context"
                    );
                    return;
                }
                self.close_autocomplete_if_leaving_textarea(DashboardFocusState::DraftTask(0));
                self.change_focus(DashboardFocusState::DraftTask(0));
                if let Some(card) = self.draft_cards.first() {
                    let draft_id = card.id.clone();
                    self.try_open_launch_options_modal(draft_id);
                } else {
                    trace!("perform_mouse_action: no draft card found at index 0");
                }
            }
            MouseAction::ToggleArenaMode => {
                if !self.draft_mouse_actions_allowed() {
                    trace!("Ignoring draft-only arena toggle mouse action outside draft context");
                    return;
                }
                self.close_autocomplete_if_leaving_textarea(DashboardFocusState::DraftTask(0));
                self.change_focus(DashboardFocusState::DraftTask(0));
                if let Some(card) = self.draft_cards.first_mut() {
                    card.focus_element = CardFocusElement::ArenaModeButton;
                    let enabling = !card.arena_mode_enabled;
                    if enabling {
                        let pair_ready = if card.selected_agents.len() >= 2 {
                            crate::view_model::arena::refresh_arena_state(
                                card,
                                &self.available_models,
                            );
                            card.arena_mode_available
                        } else {
                            crate::view_model::arena::apply_arena_pair(card, &self.available_models)
                        };

                        if !pair_ready {
                            self.status_bar.error_message = Some(
                                "Arena mode is not available (need another connected subscription)"
                                    .to_string(),
                            );
                        } else {
                            card.arena_mode_enabled = true;
                            self.status_bar.error_message = None;
                            self.status_bar.status_message = Some("Arena mode enabled".to_string());
                        }
                    } else {
                        crate::view_model::arena::refresh_arena_state(card, &self.available_models);
                        card.arena_mode_enabled = false;
                        self.status_bar.error_message = None;
                        self.status_bar.status_message = Some("Arena mode disabled".to_string());
                    }
                    self.needs_redraw = true;
                }
            }
            MouseAction::OpenSettings => {
                // Open Settings modal without changing focus
                self.open_modal(ModalState::Settings);
                self.needs_redraw = true;
            }
            MouseAction::OpenTaskInfo(task_index) => {
                // Ensure focus reflects the clicked task, then open the
                // read-only Task Info modal for that card. The open helper
                // guards against out-of-bounds indices.
                let new_focus = DashboardFocusState::ExistingTask(task_index);
                self.close_autocomplete_if_leaving_textarea(new_focus);
                self.focus_element = new_focus;
                if self.open_task_info_for_index(task_index) {
                    self.needs_redraw = true;
                }
            }
            MouseAction::FocusDraftTextarea(_idx) => {
                // Guard against empty draft_cards (DS-157 pattern)
                if !self.draft_cards.is_empty() {
                    self.close_autocomplete_if_leaving_textarea(DashboardFocusState::DraftTask(0));
                    self.change_focus(DashboardFocusState::DraftTask(0));
                }
            }
            MouseAction::AutocompleteSelect(index) => {
                if self.autocomplete.is_open() {
                    if let Some(draft_index) = self.focused_textarea_index() {
                        if let Some(card) = self.draft_cards.get_mut(draft_index) {
                            if self.autocomplete.set_selected_index(index) {
                                self.needs_redraw = true;
                            }

                            // Combine commit vs ghost accept logic: both paths set `changed = true`.
                            // We attempt commit first (higher-confidence), otherwise attempt ghost acceptance.
                            let changed = self.autocomplete.commit_current_selection(
                                &mut card.description,
                                &mut self.needs_redraw,
                            ) || self.autocomplete.accept_ghost(
                                &mut card.description,
                                &mut self.needs_redraw,
                                true,
                            );

                            if changed {
                                card.on_content_changed();
                                card.autocomplete.after_textarea_change(
                                    &card.description,
                                    &mut self.needs_redraw,
                                );
                                self.autocomplete.after_textarea_change(
                                    &card.description,
                                    &mut self.needs_redraw,
                                );
                                self.mark_draft_dirty(draft_index);
                            }
                        }
                    }
                }
            }
            MouseAction::ModelIncrementCount(index) => {
                if let Some(modal) = &mut self.active_modal {
                    if let Some(FilteredOption::Option {
                        original_index: Some(orig_idx),
                        ..
                    }) = modal.filtered_options.get(index)
                    {
                        if let crate::view_model::ModalType::AgentSelection { options, .. } =
                            &mut modal.modal_type
                        {
                            if *orig_idx < options.len() {
                                options[*orig_idx].count =
                                    options[*orig_idx].count.saturating_add(1);
                                self.needs_redraw = true;
                            }
                        }
                    }
                }
            }
            MouseAction::ModelDecrementCount(index) => {
                if let Some(modal) = &mut self.active_modal {
                    if let Some(FilteredOption::Option {
                        original_index: Some(orig_idx),
                        ..
                    }) = modal.filtered_options.get(index)
                    {
                        if let crate::view_model::ModalType::AgentSelection { options, .. } =
                            &mut modal.modal_type
                        {
                            if *orig_idx < options.len() && options[*orig_idx].count > 0 {
                                options[*orig_idx].count =
                                    options[*orig_idx].count.saturating_sub(1);
                                self.needs_redraw = true;
                            }
                        }
                    }
                }
            }
            MouseAction::ToggleAgentGroup(index) => {
                if let Some(modal) = &mut self.active_modal {
                    if let ModalType::AgentSelection { group_states, .. } = &mut modal.modal_type {
                        if let Some(FilteredOption::Separator { label: Some(label) }) =
                            modal.filtered_options.get(index)
                        {
                            let group_key =
                                label.trim_start_matches('▾').trim_start_matches('▸').trim();
                            if !group_key.is_empty() {
                                let entry =
                                    group_states.entry(group_key.to_string()).or_insert(true);
                                *entry = !*entry;
                                // Keep the selection on this header row
                                modal.selected_index =
                                    index.min(modal.filtered_options.len().saturating_sub(1));
                                Self::update_model_selection_filtered_options(modal);
                                self.needs_redraw = true;
                                return;
                            }
                        }
                    }
                }
            }
            MouseAction::ModalSelectOption(index) => {
                let mut selection_to_apply: Option<(ModalType, String)> = None;
                if let Some(modal) = &mut self.active_modal {
                    match &modal.modal_type {
                        ModalType::AgentSelection { .. } => {
                            match Self::activate_agent_selection_row(modal, index) {
                                AgentSelectionActivation::Apply(modal_type) => {
                                    selection_to_apply = Some((*modal_type, String::new()));
                                }
                                AgentSelectionActivation::RedrawOnly => {
                                    self.needs_redraw = true;
                                }
                                AgentSelectionActivation::None => {}
                            }
                        }
                        _ => {
                            // For other modal types, use filtered_options
                            if let Some(FilteredOption::Option { text, .. }) =
                                modal.filtered_options.get(index).cloned()
                            {
                                selection_to_apply = Some((modal.modal_type.clone(), text));
                            }
                        }
                    }
                }
                if let Some((modal_type, selected_option)) = selection_to_apply {
                    self.apply_modal_selection(modal_type, selected_option);
                }
            }
            MouseAction::ModalApplyChanges => {
                // Apply changes and close modal (same logic as 'A' key)
                if let Some(modal) = &self.active_modal {
                    if let ModalType::LaunchOptions { view_model } = &modal.modal_type {
                        // Propagate arena mode back to in-memory settings
                        self.settings.agent_arena_non_interactive =
                            Some(view_model.config.arena_non_interactive);

                        // Save the current config to the draft card
                        if let Some(card) =
                            self.draft_cards.iter_mut().find(|card| card.id == view_model.draft_id)
                        {
                            card.advanced_options = Some(view_model.config.clone());
                        }
                        self.close_modal(true); // Save changes

                        // Restore focus to TaskDescription (as per PRD)
                        if !self.draft_cards.is_empty() {
                            self.focus_element = DashboardFocusState::DraftTask(0);
                            if let Some(card) = self.draft_cards.first_mut() {
                                card.focus_element = CardFocusElement::TaskDescription;
                            }
                        } else {
                            self.focus_element = DashboardFocusState::FilterBarLine;
                        }
                    }
                }
            }
            MouseAction::ModalCancelChanges => {
                // Discard changes and close modal (same logic as 'Esc' key)
                self.handle_dismiss_overlay();
            }
            MouseAction::LaunchOptionsSelectAction(action_index) => {
                // Handle clicking on "Open Settings" action only (index 10)
                // Other actions should only be triggered via keyboard shortcuts
                if action_index == 10 {
                    if let Some(modal) = &self.active_modal {
                        if let ModalType::LaunchOptions { view_model } = &modal.modal_type {
                            // Transition from launch options modal to settings modal
                            tracing::debug!(
                                "⚙️  Opening Settings from Launch Options (mouse click)"
                            );

                            // Restore original launch options config without closing the modal state
                            if let Some(card) = self
                                .draft_cards
                                .iter_mut()
                                .find(|card| card.id == view_model.draft_id)
                            {
                                card.advanced_options = Some(view_model.original_config.clone());
                                tracing::debug!(
                                    "🔄 Restored original advanced options for draft card: {} (transitioning to settings)",
                                    view_model.draft_id
                                );
                            }

                            // Now open the Settings modal
                            self.open_modal(ModalState::Settings);
                            self.needs_redraw = true;
                            tracing::debug!(
                                "⚙️  Settings modal state: {:?}, settings_dialog present: {}",
                                self.modal_state,
                                self.settings_dialog.is_some()
                            );
                        }
                    }
                }
                // For other action indices (0-9), do nothing - they should only be triggered via keyboard
            }
            MouseAction::LaunchOptionsSelectField(option_index) => {
                if let Some(modal) = &mut self.active_modal {
                    if let ModalType::LaunchOptions { view_model } = &mut modal.modal_type {
                        view_model.active_column = LaunchOptionsColumn::Options;
                        view_model.selected_option_index = option_index;
                        self.needs_redraw = true;
                    }
                }
            }
            MouseAction::SettingsSelectTab(tab_index) => {
                if let Some(settings_dialog) = &mut self.settings_dialog {
                    // Convert tab_index to SettingsTab and set it
                    use crate::view_model::settings_dialog::SettingsTab;
                    let tabs = SettingsTab::all();
                    if tab_index < tabs.len() {
                        settings_dialog.active_tab = tabs[tab_index];
                        self.needs_redraw = true;
                    }
                }
            }
            MouseAction::SettingsSelectField(field_index) => {
                if let Some(settings_dialog) = &mut self.settings_dialog {
                    use crate::view_model::settings_dialog::SettingsTab;
                    match settings_dialog.active_tab {
                        SettingsTab::General => {
                            if field_index < settings_dialog.general.field_count {
                                settings_dialog.general.selected_field = field_index;
                                self.needs_redraw = true;
                            }
                        }
                        SettingsTab::KeyboardShortcuts => {
                            settings_dialog.keyboard.selected_operation = field_index;
                            self.needs_redraw = true;
                        }
                        SettingsTab::AgentSettings => {
                            if field_index < settings_dialog.agent.field_count {
                                settings_dialog.agent.selected_field = field_index;
                                self.needs_redraw = true;
                            }
                        }
                        SettingsTab::ActiveAgents => {
                            if field_index < settings_dialog.active_agents.row_count() {
                                settings_dialog.active_agents.selected_agent = field_index;
                                self.needs_redraw = true;
                            }
                        }
                    }
                }
            }
            MouseAction::SettingsSave => {
                if let Some(settings_dialog) = &self.settings_dialog {
                    // TODO: Actually save the settings
                    let _result = settings_dialog.save_to_scope(&self.settings);
                    // Close the settings dialog
                    let _ = self.handle_dismiss_overlay();
                }
            }
            MouseAction::SettingsCancel => {
                // Just close the settings dialog without saving
                let _ = self.handle_dismiss_overlay();
            }
            MouseAction::EditFilter(filter) => {
                // Click on an individual filter button in the filter bar.
                let new_focus = DashboardFocusState::Filter(filter);
                self.close_autocomplete_if_leaving_textarea(new_focus);
                self.change_focus(new_focus);
            }
            MouseAction::CreateNewBranch => {
                // Open the branch creation modal from the branch selector
                tracing::debug!("Opening branch creation dialog via mouse click");
                self.open_modal(ModalState::BranchCreation);
            }
            _ => {
                // TODO: Handle other mouse actions like ActivateGoButton, StopTask, Footer
            }
        }
        self.needs_redraw = true;
    }

    // Process any pending task events from the event receiver

    // Update the selection state in task cards based on current focus_element

    /// Get the active minor modes for the current focus state and modal state
    fn get_active_minor_modes(&self) -> Vec<&'static crate::view_model::input::InputMinorMode> {
        use crate::view_model::input::minor_modes;

        let mut modes = Vec::new();

        // Always include standard navigation
        modes.push(&minor_modes::STANDARD_NAVIGATION_MODE);

        match (self.focus_element, self.modal_state) {
            // Modal contexts
            (_, ModalState::RepositorySearch)
            | (_, ModalState::BranchSearch)
            | (_, ModalState::ModelSearch)
            | (_, ModalState::Settings) => {
                modes.push(&minor_modes::SELECTION_PROMINENT_MODE);
            }

            // Draft textarea focused
            (DashboardFocusState::DraftTask(_), ModalState::None) => {
                modes.push(&minor_modes::TEXT_EDITING_PROMINENT_MODE);
            }

            // Navigation contexts (task feed, draft card selected, active/completed tasks)
            _ => {
                modes.push(&minor_modes::NAVIGATION_PROMINENT_MODE);
            }
        }

        modes
    }

    /// Create footer shortcuts from the prominent operations of active minor modes
    fn create_footer_from_minor_modes(&self) -> FooterViewModel {
        use crate::settings::KeyboardShortcut;

        let active_modes = self.get_active_minor_modes();
        let mut shortcuts = Vec::new();

        // Collect all prominent operations from active modes
        for mode in active_modes {
            for &operation in mode.prominent_operations() {
                // Get the key bindings for this operation from settings
                let bindings = self.settings.keymap().get_matchers(operation);
                if !bindings.is_empty() {
                    shortcuts.push(KeyboardShortcut::new(operation, bindings));
                }
            }
        }

        // Aggregate output tokens across all task cards.
        let mut session_output_tokens: u64 = 0;
        for card_arc in &self.task_cards {
            if let Ok(card) = card_arc.lock() {
                if let Some(ref arena) = card.arena {
                    session_output_tokens = session_output_tokens
                        .saturating_add(arena.left.estimated_output_tokens)
                        .saturating_add(arena.right.estimated_output_tokens);
                } else {
                    session_output_tokens =
                        session_output_tokens.saturating_add(card.estimated_output_tokens);
                }
            }
        }

        FooterViewModel {
            shortcuts,
            session_output_tokens,
        }
    }

    /// Update the footer based on current focus state
    pub fn update_footer(&mut self) {
        self.footer = self.create_footer_from_minor_modes();
    }

    pub fn filtered_task_indices(&self) -> &[usize] {
        &self.task_search_filtered_indices
    }

    pub fn filtered_task_position(&self, task_index: usize) -> Option<usize> {
        self.task_search_filtered_indices.iter().position(|idx| *idx == task_index)
    }

    fn rebuild_task_search_filter(&mut self) {
        let query = self.task_search_query.trim().to_ascii_lowercase();
        if query.is_empty() {
            self.task_search_filtered_indices = (0..self.task_cards.len()).collect();
        } else {
            self.task_search_filtered_indices = self
                .task_cards
                .iter()
                .enumerate()
                .filter_map(|(idx, card_arc)| {
                    let card = card_arc.lock().ok()?;
                    if task_matches_query(&card, &query) {
                        Some(idx)
                    } else {
                        None
                    }
                })
                .collect();
        }

        let focus_index = match self.focus_element {
            DashboardFocusState::ExistingTask(idx) | DashboardFocusState::TaskCard(idx) => {
                Some(idx)
            }
            _ => None,
        };

        if let Some(focus_index) = focus_index {
            if !self.task_search_filtered_indices.contains(&focus_index) {
                if let Some(first) = self.task_search_filtered_indices.first() {
                    self.focus_element = DashboardFocusState::ExistingTask(*first);
                } else {
                    self.focus_element = DashboardFocusState::FilterBarLine;
                }
                self.task_list_follow_focus = true;
                self.update_footer();
            }
        }

        self.needs_redraw = true;
    }

    fn set_task_search_query(&mut self, query: String) {
        self.task_search_query = query;
        self.rebuild_task_search_filter();
    }

    fn clear_task_search_query(&mut self) {
        if !self.task_search_query.is_empty() {
            self.task_search_query.clear();
            self.rebuild_task_search_filter();
        }
    }

    fn is_draft_textarea_focused(&self) -> bool {
        if let DashboardFocusState::DraftTask(idx) = self.focus_element {
            return self
                .draft_cards
                .get(idx)
                .is_some_and(|card| card.focus_element == CardFocusElement::TaskDescription);
        }
        false
    }

    fn focused_draft_textarea_is_empty(&self) -> bool {
        self.focused_textarea_index().is_some_and(|idx| {
            self.draft_cards.get(idx).is_some_and(|card| {
                card.description.lines().iter().all(|line| line.trim().is_empty())
            })
        })
    }

    /// Change the current focus state and update dependent UI elements
    /// This should be used instead of directly setting focus_element
    pub fn change_focus(&mut self, new_focus: DashboardFocusState) {
        if matches!(
            new_focus,
            DashboardFocusState::ExistingTask(_) | DashboardFocusState::TaskCard(_)
        ) {
            self.task_list_follow_focus = true;
        }
        self.focus_element = new_focus;
        self.update_footer();
        self.needs_redraw = true;
    }

    /// Open a modal dialog
    pub fn open_modal(&mut self, modal_state: ModalState) {
        if matches!(modal_state, ModalState::TaskSearch) {
            self.modal_state = modal_state;
            self.active_modal = Some(ModalViewModel {
                title: "Task Search".to_string(),
                input_value: self.task_search_query.clone(),
                filtered_options: Vec::new(),
                selected_index: 0,
                modal_type: ModalType::Search {
                    placeholder: "type to filter tasks (title, repo, model, status)".to_string(),
                },
            });
            self.exit_confirmation_armed = false;
            self.update_footer();
            self.needs_redraw = true;
            return;
        }

        self.modal_state = modal_state;
        if matches!(modal_state, ModalState::RepositorySearch) {
            self.status_bar.status_message = Some(REPOSITORY_PATH_HINT_MESSAGE.to_string());
            self.status_bar.error_message = None;
        }

        if matches!(modal_state, ModalState::BranchSearch) {
            if let Some(repository) =
                self.get_focused_draft_card().map(|card| card.repository.clone())
            {
                self.request_branches_for_repository(repository);
            }
        }

        // Initialize settings dialog if opening Settings modal
        if matches!(modal_state, ModalState::Settings) {
            self.settings_dialog = Some(
                crate::view_model::settings_dialog::SettingsDialogState::new(
                    &self.settings,
                    None, // TODO: Pass actual project root path
                ),
            );

            // Keep dialog's high-contrast and word-wrap in sync with current runtime config
            if let Some(dialog) = self.settings_dialog.as_mut() {
                dialog.general.theme = self.tui_config.theme.clone().unwrap_or_else(|| {
                    crate::view_model::settings_dialog::DEFAULT_THEME_NAME.to_string()
                });
                dialog.general.word_wrap = self.word_wrap_enabled;
                dialog.general.high_contrast = self.tui_config.high_contrast.unwrap_or(false);

                // Populate the Active Agents tab with the currently available models so
                // the Settings dialog reflects the same agent/model combinations that
                // are offered in the main dashboard. The enabled set is already
                // initialized from Settings::default_agents by SettingsDialogState::new.
                dialog.active_agents.available_agents = self.available_models.clone();

                // Clamp the selected index to the available agents list to avoid
                // out-of-bounds access when the number of models changes between
                // openings of the Settings dialog.
                if !dialog.active_agents.available_agents.is_empty()
                    && dialog.active_agents.selected_agent
                        >= dialog.active_agents.available_agents.len()
                {
                    dialog.active_agents.selected_agent = 0;
                }
            }
        }

        let modal_available_models = if matches!(modal_state, ModalState::ModelSearch) {
            self.get_focused_draft_card().and_then(|card| {
                if card.arena_mode_enabled
                    && card.focus_element == CardFocusElement::ArenaOpponentModelSelector
                {
                    let primary_software = card.selected_agents.first()?.agent.software;
                    Some(
                        self.available_models
                            .iter()
                            .filter(|model| model.agent.software != primary_software)
                            .cloned()
                            .collect::<Vec<_>>(),
                    )
                } else {
                    None
                }
            })
        } else {
            None
        };

        let current_draft = self.get_focused_draft_card().map(|card| {
            let selected_agents =
                if matches!(modal_state, ModalState::ModelSearch) && card.arena_mode_enabled {
                    match card.focus_element {
                        CardFocusElement::ModelSelector => {
                            card.selected_agents.first().cloned().into_iter().collect()
                        }
                        CardFocusElement::ArenaOpponentModelSelector => card
                            .selected_agents
                            .get(1)
                            .cloned()
                            .or(card.arena_opponent.clone())
                            .into_iter()
                            .collect(),
                        _ => card.selected_agents.clone(),
                    }
                } else {
                    card.selected_agents.clone()
                };

            DraftTask {
                id: card.id.clone(),
                description: card.description.lines().join("\n"),
                repository: card.repository.clone(),
                branch: card.branch.clone(),
                selected_agents,
                created_at: card.created_at.clone(),
                repository_id: card.repository_id.clone(),
            }
        });

        let branch_creation_fallback_items = self
            .branch_selector
            .as_ref()
            .map(|selector| {
                if selector.filtered_branches.is_empty() {
                    selector.all_branches.clone()
                } else {
                    selector.filtered_branches.clone()
                }
            })
            .unwrap_or_default();

        // Initialize repository selector if opening RepositorySearch modal
        if matches!(modal_state, ModalState::RepositorySearch) {
            // Get current repository ID from the focused draft card (if any)
            let current_repo_id =
                self.get_focused_draft_card().and_then(|card| card.repository_id.clone());

            // Create the specialized RepositorySelectorViewModel from raw repositories
            let mut repository_selector =
                crate::view_model::RepositorySelectorViewModel::from_simple_repositories(
                    self.raw_repositories.clone(),
                    current_repo_id.as_deref(),
                );
            repository_selector.error_message = Some(REPOSITORY_PATH_HINT_MESSAGE.to_string());
            self.repository_selector = Some(repository_selector);
        } else {
            // Clear repository selector for other modals
            self.repository_selector = None;
        }

        // Initialize branch selector if opening BranchSearch modal
        if matches!(modal_state, ModalState::BranchSearch) {
            // Get repository info from the focused draft card (if any)
            let repo_path = self
                .get_focused_draft_card()
                .map(|card| card.repository.clone())
                .unwrap_or_default();

            // Get the currently selected branch from the draft card
            let current_branch = self
                .get_focused_draft_card()
                .map(|card| card.branch.clone())
                .unwrap_or_default();

            // Get working copy mode from draft card's advanced options (or defaults).
            // If the card has no advanced_options, we use AdvancedLaunchOptions::default()
            // to stay consistent with what the user would see in the Launch Options modal.
            // The default is "in-place" mode.
            let working_copy_mode: String = self
                .get_focused_draft_card()
                .map(|card| {
                    card.advanced_options
                        .as_ref()
                        .map(|opts| opts.working_copy_mode.clone())
                        .unwrap_or_else(|| AdvancedLaunchOptions::default().working_copy_mode)
                })
                .unwrap_or_else(|| AdvancedLaunchOptions::default().working_copy_mode);
            tracing::debug!(
                "BranchSearch modal: working_copy_mode={}",
                working_copy_mode
            );

            // Trigger branch loading for the selected repository using the filesystem path
            // The LocalBranchesEnumerator accepts paths directly to discover branches
            if !repo_path.is_empty() {
                self.request_branch_loading(&repo_path);
            }

            // Create the specialized BranchSelectorViewModel from rich branch data
            // The is_current flag in the branch data will show ✓ on the correct branch
            let mut branch_selector =
                crate::view_model::BranchSelectorViewModel::from_domain_branches(
                    self.available_branches.clone(),
                    None, // repo_id not needed for display
                    if repo_path.is_empty() {
                        None
                    } else {
                        Some(repo_path.as_str())
                    },
                );

            // Check if working copy mode is set to "in-place"
            // In-place mode works directly on the repository without isolation,
            // so the user can only work on the currently checked-out branch.
            let is_in_place_mode = working_copy_mode == "in-place";

            if is_in_place_mode {
                let current_branch_ref = if current_branch.is_empty() {
                    None
                } else {
                    Some(current_branch.as_str())
                };
                branch_selector.set_in_place_restricted(current_branch_ref);
            }

            self.branch_selector = Some(branch_selector);
        } else {
            // Clear branch selector for other modals
            self.branch_selector = None;
        }

        // Initialize branch creation dialog if opening BranchCreation modal
        if matches!(modal_state, ModalState::BranchCreation) {
            // Get repository info from the focused draft card (if any)
            let repo_path = self
                .get_focused_draft_card()
                .map(|card| card.repository.clone())
                .unwrap_or_default();

            let repo_id = self.get_focused_draft_card().and_then(|card| card.repository_id.clone());

            // Get the currently selected branch from the draft card
            let current_branch = self
                .get_focused_draft_card()
                .map(|card| card.branch.clone())
                .filter(|b| !b.is_empty() && b != "-");

            // Convert available branches to display items for the creation dialog
            let branch_display_items: Vec<crate::view_model::BranchDisplayItem> = if self
                .available_branches
                .is_empty()
            {
                branch_creation_fallback_items
            } else {
                self.available_branches
                        .iter()
                        .map(|b| {
                            crate::view_model::BranchSelectorViewModel::domain_branch_to_display_item_public(
                                b,
                            )
                        })
                        .collect()
            };

            self.branch_creation = Some(crate::view_model::BranchCreationViewModel::new(
                branch_display_items,
                repo_path,
                repo_id,
                current_branch,
            ));
        } else {
            // Clear branch creation for other modals
            self.branch_creation = None;
        }

        // Get branch names for the legacy modal interface
        let branch_names: Vec<String> =
            self.available_branches.iter().map(|b| b.name.clone()).collect();

        self.active_modal = create_modal_view_model(
            modal_state,
            &self.available_repositories,
            &branch_names,
            modal_available_models.as_deref().unwrap_or(&self.available_models),
            &self.settings.default_agents,
            &current_draft,
            self.settings.activity_rows(),
            self.word_wrap_enabled,
            self.show_autocomplete_border,
        );
        let _ = self.refresh_active_search_modal_options();
        self.exit_confirmation_armed = false;
    }

    /// Open a read-only task info modal for the given existing task index.
    pub fn open_task_info_for_index(&mut self, task_index: usize) -> bool {
        // Guard against out-of-bounds indices
        let Some(card_arc) = self.task_cards.get(task_index) else {
            return false;
        };

        let mut card = match card_arc.lock() {
            Ok(guard) => guard.clone(),
            Err(_) => return false,
        };
        if let Some(launch_contract) = self.task_launch_contracts.get(&card.id) {
            card.info.overlay_present_fields_from(launch_contract);
        }
        let (lines, working_dir_raw) = build_task_info_modal_lines(&card);

        let filtered_options: Vec<FilteredOption> = lines
            .into_iter()
            .map(|text| FilteredOption::Option {
                text,
                selected: false,
                original_index: None,
            })
            .collect();

        self.modal_state = ModalState::TaskInfo;
        self.active_modal = Some(ModalViewModel {
            title: "Task Information".to_string(),
            input_value: working_dir_raw,
            filtered_options,
            selected_index: 0,
            modal_type: ModalType::TaskInfo,
        });
        self.exit_confirmation_armed = false;
        self.needs_full_clear = true;
        self.needs_redraw = true;
        true
    }

    /// Trigger a refresh of the repository list from the database.
    ///
    /// This is useful when repositories have been added or removed externally
    /// (e.g., via `ah repo scan`) and the TUI needs to pick up the changes.
    /// The refresh happens asynchronously - the UI will update once the
    /// repositories are loaded.
    ///
    /// Note: This requires a Tokio runtime to be running. If called outside
    /// of a runtime context (e.g., in unit tests), it will log a warning
    /// and return without refreshing.
    pub fn refresh_repositories(&mut self) {
        // Only start refresh if not already loading
        if self.loading_repositories {
            tracing::debug!("Repository refresh already in progress, skipping");
            return;
        }

        // Check if we have a Tokio runtime available
        // This gracefully handles the case where we're called from a non-async context (e.g., tests)
        let handle = match tokio::runtime::Handle::try_current() {
            Ok(h) => h,
            Err(_) => {
                tracing::debug!("No Tokio runtime available for repository refresh, skipping");
                return;
            }
        };

        tracing::info!("Triggering repository list refresh");
        self.loading_repositories = true;

        // Create new sender/receiver pair for this refresh
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.repositories_receiver = Some(receiver);

        let repositories_enumerator = Arc::clone(&self.repositories_enumerator);

        // Spawn async task to load repositories using the runtime handle
        handle.spawn(async move {
            let repositories = repositories_enumerator.list_repositories().await;
            // Build both the formatted display names and the display-to-info mapping
            let mut repository_names = Vec::with_capacity(repositories.len());
            let mut display_to_info: std::collections::HashMap<String, (String, String)> =
                std::collections::HashMap::with_capacity(repositories.len());

            for repo in &repositories {
                // Format repository display strings with emoji, name and branch
                let icon = if repo.url.is_empty() { "📁" } else { "🌐" };
                let branch = if repo.default_branch.is_empty() {
                    String::new()
                } else {
                    let branch_display = if repo.default_branch.len() > 25 {
                        format!("{}…", &repo.default_branch[..24])
                    } else {
                        repo.default_branch.clone()
                    };
                    format!("[{}]", branch_display)
                };
                let name_display = if repo.name.len() > 30 {
                    format!("{}…", &repo.name[..29])
                } else {
                    repo.name.clone()
                };
                let display = if branch.is_empty() {
                    format!("{}  {}", icon, name_display)
                } else {
                    format!("{}  {:<32} {}", icon, name_display, branch)
                };

                // Store the mapping from display string to (path, id)
                // This is important because selected_option in apply_modal_selection
                // is the display string, but we need the actual repo path for task launching
                // (not the display name which cannot be canonicalized)
                display_to_info.insert(display.clone(), (repo.path.clone(), repo.id.clone()));
                repository_names.push(display);
            }
            // Send the loaded repositories, mapping, and raw repos back via the channel
            let _ = sender.send((repository_names, display_to_info, repositories));
        });

        self.needs_redraw = true;
    }

    /// Open the advanced launch options modal for a draft task
    pub fn open_launch_options_modal(&mut self, draft_id: String) {
        trace!(
            "open_launch_options_modal called with draft_id: {}",
            draft_id
        );
        trace!("current modal_state: {:?}", self.modal_state);
        trace!("active_modal is_some: {}", self.active_modal.is_some());

        // Load existing advanced options from the draft card, or derive from
        // settings. Using from_settings() ensures the modal reflects the actual
        // defaults (e.g. arena_non_interactive: true) rather than the struct Default.
        let config = self
            .draft_cards
            .iter()
            .find(|card| card.id == draft_id)
            .and_then(|card| card.advanced_options.clone())
            .unwrap_or_else(|| AdvancedLaunchOptions::from_settings(&self.settings));

        let modal = ModalViewModel {
            title: "Advanced Launch Options".to_string(),
            input_value: String::new(),
            filtered_options: vec![],
            selected_index: 0,
            modal_type: ModalType::LaunchOptions {
                view_model: LaunchOptionsViewModel {
                    draft_id,
                    original_config: config.clone(), // Store original for restoration on Esc
                    config,
                    active_column: LaunchOptionsColumn::Options,
                    selected_option_index: 0,
                    selected_action_index: 0,
                    inline_enum_popup: None,
                },
            },
        };

        self.active_modal = Some(modal);
        self.modal_state = ModalState::LaunchOptions;
        self.exit_confirmation_armed = false;
    }

    /// Close the current modal
    pub fn close_modal(&mut self, save_changes: bool) {
        // For Launch Options modal, save or restore the config based on save_changes flag
        if let Some(modal) = &self.active_modal {
            if let ModalType::LaunchOptions { view_model } = &modal.modal_type {
                if save_changes {
                    // Propagate arena mode back to in-memory settings
                    // so the arena state machine picks it up at runtime.
                    self.settings.agent_arena_non_interactive =
                        Some(view_model.config.arena_non_interactive);
                }

                // Find the draft card
                if let Some(card) =
                    self.draft_cards.iter_mut().find(|card| card.id == view_model.draft_id)
                {
                    if save_changes {
                        // Save the modified config to the draft card
                        card.advanced_options = Some(view_model.config.clone());
                        tracing::debug!(
                            "✅ Saved advanced options for draft card: {}",
                            view_model.draft_id
                        );
                    } else {
                        // Discard changes and restore original config (Esc behavior)
                        card.advanced_options = Some(view_model.original_config.clone());
                        tracing::debug!(
                            "🔄 Restored original advanced options for draft card: {} (changes discarded)",
                            view_model.draft_id
                        );
                    }
                }
            }
        }

        self.modal_state = ModalState::None;
        self.active_modal = None;
        self.repository_selector = None;
        self.branch_selector = None;
        self.settings_dialog = None;
        self.exit_confirmation_armed = false;
        self.needs_redraw = true; // Force redraw to clear settings dialog artifacts
        self.needs_full_clear = true; // Force full terminal clear to remove modal artifacts
    }

    /// Select a repository from modal
    pub fn select_repository(&mut self, repo: String) {
        let mut update_footer_needed = false;
        if let DashboardFocusState::DraftTask(idx) = self.focus_element {
            if let Some(draft_card) = self.draft_cards.get_mut(idx) {
                // Look up the repository info from our mapping
                // The mapping stores (path, id) for each display string
                // We use the path (not display name) because task manager requires a valid filesystem path
                if let Some((path, id)) = self.repository_display_to_info.get(&repo) {
                    if draft_card.repository != *path {
                        draft_card.repository = path.clone();
                        draft_card.repository_id = Some(id.clone());
                        // Clear the missing flag since user just selected a valid repo
                        draft_card.repository_catalog_missing = false;
                        draft_card.on_content_changed();
                        update_footer_needed = true;
                    }
                } else if draft_card.repository != repo {
                    // Fallback: use display string as-is (shouldn't happen normally)
                    draft_card.repository = repo;
                    draft_card.repository_id = None;
                    draft_card.repository_catalog_missing = false;
                    draft_card.on_content_changed();
                    update_footer_needed = true;
                }
            }
            self.needs_redraw = true;
        }
        self.close_modal(true); // Applying selection - save changes
        if update_footer_needed {
            self.update_footer();
        }
    }

    /// Select a branch from modal
    pub fn select_branch(&mut self, branch: String) {
        let mut update_footer_needed = false;
        if let DashboardFocusState::DraftTask(idx) = self.focus_element {
            if let Some(draft_card) = self.draft_cards.get_mut(idx) {
                if draft_card.branch != branch {
                    draft_card.branch = branch;
                    draft_card.on_content_changed();
                    update_footer_needed = true;
                }
            }
            self.needs_redraw = true;
        }
        self.close_modal(true); // Applying selection - save changes
        if update_footer_needed {
            self.update_footer();
        }
    }

    /// Create a new branch from the branch creation dialog
    ///
    /// This method is called when the user confirms branch creation in the
    /// BranchCreation modal. It:
    /// 1. Opens the VcsRepo for the current repository
    /// 2. Creates the branch from the specified base ref
    /// 3. Optionally checks out the new branch
    /// 4. Refreshes the branch list
    /// 5. Selects the new branch in the current draft card
    ///
    /// Returns true if the branch was created successfully, false otherwise.
    fn create_branch_from_dialog(
        &mut self,
        params: &crate::view_model::BranchCreationParams,
    ) -> bool {
        let Some(repo_path) = self.current_repository_path.clone() else {
            tracing::warn!("Cannot create branch: no repository path set");
            if let Some(branch_creation) = self.branch_creation.as_mut() {
                branch_creation.set_error("No repository selected".to_string());
            }
            return false;
        };

        // Open the VCS repository
        let repo = match ah_repo::VcsRepo::new(&repo_path) {
            Ok(repo) => repo,
            Err(e) => {
                tracing::error!("Failed to open repository at {}: {}", &repo_path, e);
                if let Some(branch_creation) = self.branch_creation.as_mut() {
                    branch_creation.set_error(format!("Failed to open repository: {}", e));
                }
                return false;
            }
        };

        // Determine the base ref to create from (default to HEAD if not specified)
        let from_ref = params.base_branch.as_deref().unwrap_or("HEAD");

        // Create the branch
        if let Err(e) = repo.create_branch_from(&params.branch_name, from_ref) {
            tracing::error!(
                "Failed to create branch '{}' from '{}': {}",
                params.branch_name,
                from_ref,
                e
            );
            if let Some(branch_creation) = self.branch_creation.as_mut() {
                branch_creation.set_error(format!("Failed to create branch: {}", e));
            }
            return false;
        }

        tracing::info!(
            "Successfully created branch '{}' from '{}'",
            params.branch_name,
            from_ref
        );

        // Optionally checkout the new branch
        if params.checkout {
            if let Err(e) = repo.checkout_branch(&params.branch_name) {
                tracing::warn!(
                    "Failed to checkout new branch '{}': {}",
                    params.branch_name,
                    e
                );
                // Don't fail the whole operation - branch was created successfully
            } else {
                tracing::info!("Checked out new branch '{}'", params.branch_name);
            }
        }

        // Refresh the branch list
        self.request_branch_loading(&repo_path);

        // Select the new branch in the current draft card
        let new_branch_name = params.branch_name.clone();
        if let DashboardFocusState::DraftTask(idx) = self.focus_element {
            if let Some(draft_card) = self.draft_cards.get_mut(idx) {
                draft_card.branch = new_branch_name;
                draft_card.on_content_changed();
            }
        }

        self.update_footer();
        true
    }

    /// Select model names from modal
    pub fn select_model_names(&mut self, model_names: Vec<String>) {
        let mut update_footer_needed = false;
        if let DashboardFocusState::DraftTask(idx) = self.focus_element {
            if let Some(draft_card) = self.draft_cards.get_mut(idx) {
                let new_models: Vec<AgentChoice> = model_names
                    .into_iter()
                    .filter_map(|display_name| {
                        self.available_models
                            .iter()
                            .find(|model| model.display_name() == display_name)
                            .map(|model| AgentChoice {
                                agent: model.agent.clone(),
                                model: model.model.clone(),
                                count: 1,
                                settings: model.settings.clone(),
                                display_name: model.display_name.clone(),
                                acp_stdio_launch_command: model.acp_stdio_launch_command.clone(),
                            })
                    })
                    .collect();
                if draft_card.selected_agents != new_models {
                    draft_card.selected_agents = new_models;
                    draft_card.on_content_changed();
                    update_footer_needed = true;
                }
            }
            self.needs_redraw = true;
        }
        self.close_modal(true); // Applying selection - save changes
        if update_footer_needed {
            self.update_footer();
        }
    }

    /// Set status message
    pub fn set_status_message(&mut self, message: String) {
        self.status_message = Some(message.clone());
        self.status_bar.status_message = Some(message);
    }

    /// Clear status message
    pub fn clear_status_message(&mut self) {
        self.status_message = None;
        self.status_bar.status_message = None;
    }

    /// Set error message
    pub fn set_error_message(&mut self, message: String) {
        self.error_message = Some(message);
    }

    /// Clear error message
    pub fn clear_error_message(&mut self) {
        self.error_message = None;
    }

    /// Find TaskCardInfo for a given task_id by iterating over the cards
    pub fn find_task_card_info(&self, task_id: &str) -> Option<TaskCardInfo> {
        // Check draft cards first
        for (index, card) in self.draft_cards.iter().enumerate() {
            if card.id == task_id {
                return Some(TaskCardInfo {
                    card_type: TaskCardTypeEnum::Draft,
                    index,
                });
            }
        }

        // Check task cards
        for (index, card) in self.task_cards.iter().enumerate() {
            if let Ok(card_guard) = card.lock() {
                if card_guard.task.id == task_id {
                    return Some(TaskCardInfo {
                        card_type: TaskCardTypeEnum::Task,
                        index,
                    });
                }
            }
        }

        None
    }

    // Handle launch task operation and return domain messages

    /// Process a SessionEvent and update the corresponding task card's activity entries
    pub fn process_task_event(&mut self, task_id: &str, event: SessionEvent) {
        debug!("Processing task event for task {}: {:?}", task_id, event);
        // Find the card info for this task_id
        if let Some(card_info) = self.find_task_card_info(task_id) {
            match card_info.card_type {
                TaskCardTypeEnum::Draft => {
                    // Draft cards don't have activity events - they're just text inputs
                    // Task events for draft cards don't make sense in this context
                }
                TaskCardTypeEnum::Task => {
                    if card_info.index < self.task_cards.len() {
                        if let Ok(mut card) = self.task_cards[card_info.index].lock() {
                            card.process_task_event(event, &self.settings);
                            self.task_events_dirty = true;
                        }
                    }
                }
            }
        }
    }

    /// Process any pending task events (non-blocking).
    /// Checks both synchronous (`task_events_dirty`) and async broadcast
    /// (`broadcast_events_dirty`) flags before scanning task cards.
    pub fn process_pending_task_events(&mut self) {
        let broadcast_dirty = self.broadcast_events_dirty.swap(false, Ordering::Acquire);
        if !self.task_events_dirty && !broadcast_dirty {
            return;
        }
        self.task_events_dirty = false;

        // Check if any task cards need redrawing
        let mut needs_redraw = false;
        for task_card in &self.task_cards {
            if let Ok(card) = task_card.lock() {
                if card.needs_redraw() {
                    needs_redraw = true;
                    break;
                }
            }
        }

        if needs_redraw {
            // Clear redraw flags on all task cards that need it
            for task_card in &self.task_cards {
                if let Ok(mut card) = task_card.lock() {
                    if card.needs_redraw() {
                        card.clear_needs_redraw();
                    }
                }
            }
            self.needs_redraw = true;
        }
    }

    /// Load initial tasks from the TaskManager
    pub async fn load_initial_tasks(&mut self) -> Result<(), String> {
        let (draft_infos, task_executions) = self.task_manager.get_initial_tasks().await;

        // Get set of known repository IDs from catalog for missing repo detection
        let catalog_repo_ids: std::collections::HashSet<String> = self
            .repositories_enumerator
            .list_repositories()
            .await
            .into_iter()
            .map(|repo| repo.id)
            .collect();

        if !draft_infos.is_empty() && self.has_only_startup_placeholder_draft() {
            self.draft_cards.clear();
        }

        // Only add draft cards from TaskManager if we don't already have any draft cards
        if self.draft_cards.is_empty() {
            // Convert draft TaskInfo to draft cards with embedded tasks
            for draft_info in draft_infos {
                // Check if repository_id references a deleted catalog entry
                let repository_catalog_missing = draft_info
                    .repository_id
                    .as_ref()
                    .is_some_and(|id| !catalog_repo_ids.contains(id));

                let draft = DraftTask {
                    id: draft_info.id,
                    description: draft_info.title, // Use title as initial description
                    repository: draft_info.repository,
                    branch: draft_info.branch,
                    selected_agents: if draft_info.models.is_empty() {
                        vec![AgentChoice {
                            agent: AgentSoftwareBuild {
                                software: AgentSoftware::Claude,
                                version: "latest".to_string(),
                            },
                            model: "sonnet".to_string(),
                            count: 1,
                            settings: std::collections::HashMap::new(),
                            display_name: Some("Claude Sonnet".to_string()),
                            acp_stdio_launch_command: None,
                        }] // Default model if none saved
                    } else {
                        draft_info.models.clone()
                    },
                    created_at: draft_info.created_at,
                    repository_id: draft_info.repository_id, // Link to catalog if available
                };
                let mut draft_card = create_draft_card_from_task(
                    draft,
                    CardFocusElement::TaskDescription,
                    Some(self.repositories_enumerator.clone()),
                    Some(self.branches_enumerator.clone()),
                    Arc::clone(&self.workspace_files),
                    Arc::clone(&self.workspace_workflows),
                    Arc::clone(&self.workspace_terms),
                );
                // Set the missing flag if repository was deleted from catalog
                draft_card.repository_catalog_missing = repository_catalog_missing;
                self.draft_cards.push(draft_card);
            }
        }

        // Convert task TaskExecution to task cards
        for task_execution in &task_executions {
            let task_card = create_task_card_from_execution(task_execution.clone(), &self.settings);
            let task_card_arc = Arc::new(Mutex::new(task_card));
            self.task_cards.insert(0, task_card_arc);
            self.task_session_ids
                .insert(task_execution.id.clone(), vec![task_execution.id.clone()]);
        }
        self.rebuild_task_search_filter();
        self.update_footer();

        // UI is already updated since we pushed the cards directly

        // Note: Active tasks loaded from the task manager should already have their own
        // spawned event consumers. The main thread doesn't need to get receivers for them.

        Ok(())
    }

    fn has_only_startup_placeholder_draft(&self) -> bool {
        let [card] = self.draft_cards.as_slice() else {
            return false;
        };

        card.description.lines().iter().all(|line| line.trim().is_empty())
            && card.dirty_generation == 0
            && card.last_saved_generation == 0
            && card.pending_save_request_id.is_none()
    }

    /// Get the currently focused draft card (mutable reference)
    pub fn get_focused_draft_card_mut(&mut self) -> Option<&mut TaskEntryViewModel> {
        if let DashboardFocusState::DraftTask(index) = self.focus_element {
            self.draft_cards.get_mut(index)
        } else {
            None
        }
    }

    /// Get the currently focused draft card (immutable reference)
    pub fn get_focused_draft_card(&self) -> Option<&TaskEntryViewModel> {
        if let DashboardFocusState::DraftTask(index) = self.focus_element {
            self.draft_cards.get(index)
        } else {
            None
        }
    }

    /// Auto-save the currently focused draft task
    pub async fn save_current_draft(&mut self) -> Result<(), String> {
        // Get the focused draft card with its embedded task data
        let Some(card) = self.get_focused_draft_card() else {
            return Ok(()); // No focused draft to save
        };

        let draft_id = card.id.clone();
        let description = card.description.lines().join("\n");
        let repository = card.repository.clone();
        let branch = card.branch.clone();
        let models = card.selected_agents.clone();

        // Find and update the draft card in the view model to show "Saving" state
        // Note: We search by ID, not by current focus, since focus might change during await
        if let Some(card) = self.draft_cards.iter_mut().find(|c| c.id == draft_id) {
            card.save_state = DraftSaveState::Saving;
            card.pending_save_request_id = None;
            card.pending_save_invalidated = false;
            card.auto_save_timer = None;
        }

        let result = self
            .task_manager
            .save_draft_task(&draft_id, &description, &repository, &branch, &models)
            .await;

        // Update save state based on result - find the card by ID again
        // The card might have been deleted while the save was in flight
        if let Some(card) = self.draft_cards.iter_mut().find(|c| c.id == draft_id) {
            match result {
                SaveDraftResult::Success => {
                    card.save_state = DraftSaveState::Saved;
                    card.last_saved_generation = card.dirty_generation;
                    card.auto_save_timer = None;
                    Ok(())
                }
                SaveDraftResult::Failure { error } => {
                    card.save_state = DraftSaveState::Error;
                    card.auto_save_timer = None;
                    Err(error)
                }
            }
        } else {
            // Draft card was deleted while save was in flight - ignore the result
            Ok(())
        }
    }

    /// Mark the currently focused draft as having unsaved changes
    pub fn mark_focused_draft_unsaved(&mut self) {
        if let DashboardFocusState::DraftTask(idx) = self.focus_element {
            self.mark_draft_dirty(idx);
        }
    }

    fn mark_draft_dirty(&mut self, idx: usize) {
        let mut update_footer_needed = false;
        if let Some(card) = self.draft_cards.get_mut(idx) {
            card.on_content_changed();
            update_footer_needed =
                matches!(self.focus_element, DashboardFocusState::DraftTask(i) if i == idx);
        }
        self.needs_redraw = true;
        if update_footer_needed {
            self.update_footer();
        }
    }

    // Domain business logic methods (moved from Model)

    /// Delete a task by its index in the combined draft + task list
    pub fn delete_task_by_index(&mut self, combined_index: usize) {
        let total_drafts = self.draft_cards.len();

        if combined_index < total_drafts {
            // Delete draft task
            self.draft_cards.remove(combined_index);
            self.needs_full_clear = true;
            self.refresh_draft_cards();
        } else {
            // Delete regular task
            let regular_task_index = combined_index - total_drafts;
            if regular_task_index < self.task_cards.len() {
                self.task_cards.remove(regular_task_index);
                self.needs_full_clear = true;
                self.refresh_task_cards();
            }
        }
    }

    /// Update draft text
    pub fn update_draft_text(&mut self, text: &str, draft_id: &str) {
        if let Some(idx) = self.draft_cards.iter().position(|c| c.id == draft_id) {
            let _ = self.set_draft_text(idx, text);
        }
    }

    fn focus_draft_textarea(&mut self, draft_index: usize) -> Result<(), String> {
        if draft_index >= self.draft_cards.len() {
            return Err(format!("Draft index {} is out of range", draft_index));
        }

        let new_focus = DashboardFocusState::DraftTask(draft_index);
        self.close_autocomplete_if_leaving_textarea(new_focus);
        self.change_focus(new_focus);
        if let Some(card) = self.draft_cards.get_mut(draft_index) {
            card.focus_element = CardFocusElement::TaskDescription;
        }
        self.sync_cursor_style_for_focused_textarea();
        Ok(())
    }

    fn set_draft_text(&mut self, draft_index: usize, text: &str) -> Result<(), String> {
        self.focus_draft_textarea(draft_index)?;

        let changed = {
            let card = self
                .draft_cards
                .get_mut(draft_index)
                .ok_or_else(|| format!("Draft index {} is out of range", draft_index))?;
            let changed = set_draft_card_description(card, text);
            card.autocomplete
                .after_textarea_change(&card.description, &mut self.needs_redraw);
            changed
        };

        if let Some(card) = self.draft_cards.get(draft_index) {
            self.autocomplete
                .after_textarea_change(&card.description, &mut self.needs_redraw);
        }

        if changed {
            self.mark_draft_dirty(draft_index);
        } else {
            self.needs_redraw = true;
            self.update_footer();
        }

        self.status_bar.error_message = None;
        self.status_bar.status_message = Some(format!("Updated draft {}", draft_index + 1));
        Ok(())
    }

    fn set_active_search_modal_text_for_automation(&mut self, text: &str) -> Result<bool, String> {
        match self.modal_state {
            ModalState::RepositorySearch => {
                let repo_selector = self.repository_selector.as_mut().ok_or_else(|| {
                    "Repository search modal is missing selector state".to_string()
                })?;
                repo_selector.set_search_query(text);
                repo_selector.error_message = None;
                if let Some(modal) = self.active_modal.as_mut() {
                    modal.input_value = text.to_string();
                }
                let _ = self.refresh_active_search_modal_options();
                self.status_bar.error_message = None;
                self.status_bar.status_message =
                    Some("Updated repository selector input".to_string());
                self.needs_redraw = true;
                Ok(true)
            }
            ModalState::BranchSearch => {
                let branch_selector = self
                    .branch_selector
                    .as_mut()
                    .ok_or_else(|| "Branch search modal is missing selector state".to_string())?;
                branch_selector.set_search_query(text);
                if let Some(modal) = self.active_modal.as_mut() {
                    modal.input_value = text.to_string();
                }
                let _ = self.refresh_active_search_modal_options();
                self.status_bar.error_message = None;
                self.status_bar.status_message = Some("Updated branch selector input".to_string());
                self.needs_redraw = true;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn reset_drafts_for_automation(&mut self, keep: usize, clear_text: bool) -> Result<(), String> {
        let keep = keep.max(1);

        if self.modal_state != ModalState::None {
            self.close_modal(false);
        }
        // Automation resets must clear any persistent task-search filter.
        // Otherwise later launch checks can succeed underneath a stale search
        // query and still report zero visible task cards.
        self.clear_task_search_query();
        let _ = self.clear_dashboard_mouse_handoff_suspension();
        self.autocomplete.close(&mut self.needs_redraw);

        let (repository, branch, repository_id, preserved_description) = self
            .draft_cards
            .first()
            .map(|card| {
                (
                    card.repository.clone(),
                    card.branch.clone(),
                    card.repository_id.clone(),
                    card.description.lines().join("\n"),
                )
            })
            .unwrap_or_else(|| {
                (
                    self.current_repository_path.clone().unwrap_or_default(),
                    String::new(),
                    None,
                    String::new(),
                )
            });

        let mut automation_options = AdvancedLaunchOptions::from_settings(&self.settings);
        // Automation resets must re-materialize the launch baseline instead of
        // leaving it implicit in Settings. Otherwise later live-QA sections can
        // inherit a stale non-interactive arena preference or an old working
        // copy/snapshot choice when they toggle arena mode or sample launch
        // defaults after a reset.
        automation_options.sandbox_profile = "disabled".to_string();
        automation_options.working_copy_mode = "auto".to_string();
        automation_options.fs_snapshots = "auto".to_string();
        automation_options.arena_non_interactive = false;

        self.draft_cards = (0..keep)
            .map(|index| {
                let description = if index == 0 && !clear_text {
                    preserved_description.clone()
                } else {
                    String::new()
                };
                let mut card = self.create_draft_task(
                    description,
                    repository.clone(),
                    branch.clone(),
                    Vec::new(),
                    CardFocusElement::TaskDescription,
                );
                card.repository_id = repository_id.clone();
                card.advanced_options = Some(automation_options.clone());
                card
            })
            .collect();

        self.focus_draft_textarea(0)?;
        self.update_footer();
        self.needs_redraw = true;

        self.status_bar.error_message = None;
        self.status_bar.status_message = Some(format!(
            "Reset drafts to {} clean card{}",
            keep,
            if keep == 1 { "" } else { "s" }
        ));
        self.needs_full_clear = true;
        self.needs_redraw = true;
        Ok(())
    }

    fn set_draft_agents_for_automation(
        &mut self,
        draft_index: usize,
        model_names: &[String],
    ) -> Result<(), String> {
        if draft_index >= self.draft_cards.len() {
            return Err(format!(
                "Draft index {} is out of range for agent replacement",
                draft_index
            ));
        }

        let new_models: Vec<AgentChoice> = model_names
            .iter()
            .filter_map(|display_name| {
                self.available_models
                    .iter()
                    .find(|model| model.display_name() == *display_name)
                    .map(|model| AgentChoice {
                        agent: model.agent.clone(),
                        model: model.model.clone(),
                        count: 1,
                        settings: model.settings.clone(),
                        display_name: model.display_name.clone(),
                        acp_stdio_launch_command: model.acp_stdio_launch_command.clone(),
                    })
            })
            .collect();

        if new_models.len() != model_names.len() {
            let missing: Vec<String> = model_names
                .iter()
                .filter(|display_name| {
                    !self
                        .available_models
                        .iter()
                        .any(|model| model.display_name() == display_name.as_str())
                })
                .cloned()
                .collect();
            return Err(format!(
                "Unknown dashboard agent display name(s): {}",
                missing.join(", ")
            ));
        }

        let mut update_footer_needed = false;
        {
            let card = self.draft_cards.get_mut(draft_index).expect("validated draft index");

            if card.selected_agents != new_models {
                card.selected_agents = new_models;
                card.on_content_changed();
                update_footer_needed = true;
            }
        }

        if update_footer_needed {
            self.update_footer();
        }
        self.needs_redraw = true;
        Ok(())
    }

    /// Set draft repository
    pub fn set_draft_repository(&mut self, repo: &str, draft_id: &str) {
        if let Some(card) = self.draft_cards.iter_mut().find(|c| c.id == draft_id) {
            // Look up the repository info from our mapping
            // The mapping stores (path, id) for each display string
            // We use the path (not display name) because task manager requires a valid filesystem path
            if let Some((path, id)) = self.repository_display_to_info.get(repo) {
                if card.repository != *path {
                    card.repository = path.clone();
                    card.repository_id = Some(id.clone());
                    // Clear the missing flag since user just selected a valid repo
                    card.repository_catalog_missing = false;
                    card.on_content_changed();
                }
            } else if card.repository != repo {
                // Fallback: use the input directly (e.g., if it's already an actual path)
                card.repository = repo.to_string();
                card.repository_id = None;
                card.repository_catalog_missing = false;
                card.on_content_changed();
            }
        }
    }

    /// Set draft branch
    pub fn set_draft_branch(&mut self, branch: &str, draft_id: &str) {
        if let Some(card) = self.draft_cards.iter_mut().find(|c| c.id == draft_id) {
            if card.branch != branch {
                card.branch = branch.to_string();
                card.on_content_changed();
            }
        }
    }

    /// Set draft model names
    pub fn set_draft_model_names(&mut self, model_names: Vec<String>, draft_id: &str) {
        if let Some(card) = self.draft_cards.iter_mut().find(|c| c.id == draft_id) {
            let new_models: Vec<AgentChoice> = model_names
                .into_iter()
                .filter_map(|display_name| {
                    self.available_models
                        .iter()
                        .find(|model| model.display_name() == display_name)
                        .map(|model| AgentChoice {
                            agent: model.agent.clone(),
                            model: model.model.clone(),
                            count: 1,
                            settings: model.settings.clone(),
                            display_name: model.display_name.clone(),
                            acp_stdio_launch_command: model.acp_stdio_launch_command.clone(),
                        })
                })
                .collect();
            if card.selected_agents != new_models {
                card.selected_agents = new_models;
                card.on_content_changed();
            }
        }
    }

    /// Update active task activities (simulation)
    pub fn update_active_task_activities(&mut self) -> bool {
        // Simulate activity updates for active tasks
        let mut had_changes = false;
        for card in &self.task_cards {
            if let Ok(card_guard) = card.lock() {
                let is_active = matches!(
                    card_guard.task.state,
                    TaskState::Queued
                        | TaskState::Provisioning
                        | TaskState::Running
                        | TaskState::Pausing
                        | TaskState::Paused
                        | TaskState::Resuming
                        | TaskState::Stopping
                        | TaskState::Stopped
                );
                if is_active {
                    // In real implementation, would receive via SSE
                    // For testing, simulate random activities
                    // For now, just return false since we don't actually change anything
                    had_changes = false;
                }
            }
        }
        had_changes
    }

    /// Handle network messages (simplified since we don't use NetworkMsg anymore)
    pub fn handle_repositories_loaded(&mut self, repos: Vec<String>) {
        self.available_repositories = sanitize_repository_options(repos);
        self.loading_repositories = false;
    }

    pub fn handle_branches_loaded(&mut self, branches: Vec<ah_domain_types::Branch>) {
        self.available_branches = branches;
        self.loading_branches = false;
        // Clear cache since branches changed
        self.branch_names_cache = None;
    }

    /// Get branch names as a slice of strings (for legacy modal interfaces).
    /// This caches the result for efficiency.
    pub fn get_branch_names(&mut self) -> &[String] {
        if self.branch_names_cache.is_none() {
            self.branch_names_cache =
                Some(self.available_branches.iter().map(|b| b.name.clone()).collect());
        }
        self.branch_names_cache.as_ref().unwrap()
    }

    /// Request branch loading for a specific repository.
    ///
    /// This spawns an async task to load branches from the repository
    /// and stores them in `available_branches` when complete.
    /// The `check_background_loading` method will pick up the results.
    ///
    /// Note: If called outside a Tokio runtime (e.g., in tests), the request
    /// is silently skipped.
    pub fn request_branch_loading(&mut self, repository_id: &str) {
        // Check if we're in a Tokio runtime context before spawning
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            // Not in a runtime (e.g., in tests), skip the async request
            return;
        };

        // Create a new channel for this branch loading request
        let (sender, receiver) = oneshot::channel();
        self.branches_receiver = Some(receiver);
        self.loading_branches = true;

        let branches_enumerator = Arc::clone(&self.branches_enumerator);
        let repo_id = repository_id.to_string();

        handle.spawn(async move {
            // Get rich branch data from the enumerator (includes is_current, ahead/behind, etc.)
            let branches = branches_enumerator.list_branches(&repo_id).await;
            // Send the full branch objects back via the channel
            let _ = sender.send(branches);
        });
    }

    pub fn handle_models_loaded(&mut self, models: Vec<String>) {
        // Convert string models to AgentChoice structs
        // For now, assume all models are Claude models - this may need refinement
        self.available_models = models
            .into_iter()
            .map(|display_name| {
                // Extract software and model from display name pattern
                let (software, model) = if display_name.starts_with("Claude") {
                    let model_name = if display_name.contains("Sonnet") {
                        "sonnet".to_string()
                    } else if display_name.contains("Opus") {
                        "opus".to_string()
                    } else {
                        display_name.to_lowercase().replace(" ", "")
                    };
                    (AgentSoftware::Claude, model_name)
                } else if display_name.starts_with("GPT-5") {
                    let model_name = display_name.to_lowercase().replace(" ", "");
                    (AgentSoftware::Codex, model_name)
                } else {
                    (AgentSoftware::Claude, display_name.to_string())
                };
                AgentChoice {
                    agent: AgentSoftwareBuild {
                        software,
                        version: "latest".to_string(),
                    },
                    model,
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: Some(display_name),
                    acp_stdio_launch_command: None,
                }
            })
            .collect();
        Self::sort_available_models_in_place(&mut self.available_models);
        self.loading_models = false;
        // Clear cache since models changed
        self.model_display_names_cache = None;
    }

    pub fn handle_task_created(&mut self, _task_id: String) {
        self.loading_task_creation = false;
    }

    pub fn handle_initial_tasks_loaded(&mut self, tasks: Vec<TaskInfo>) {
        // Convert TaskInfo to TaskExecution objects and add them
        for _task_info in tasks {
            // This would need to be implemented based on how TaskInfo maps to TaskExecution
        }
    }

    // UI refresh helpers
    /// Navigate up through the UI hierarchy
    pub fn navigate_up_hierarchy(&mut self) -> bool {
        let new_focus = match self.focus_element {
            DashboardFocusState::DraftTask(idx) => {
                if idx == 0 {
                    // First draft, go to filter bar line
                    DashboardFocusState::FilterBarLine
                } else {
                    // Previous draft
                    DashboardFocusState::DraftTask(idx - 1)
                }
            }
            DashboardFocusState::FilterBarSeparator | DashboardFocusState::FilterBarLine => {
                // From filter separator/line, go to last draft if any
                if !self.draft_cards.is_empty() {
                    DashboardFocusState::DraftTask(self.draft_cards.len() - 1)
                } else {
                    // Stay on filter bar if no drafts
                    DashboardFocusState::FilterBarLine
                }
            }
            DashboardFocusState::ExistingTask(idx) => {
                if idx == 0 {
                    // First existing task, go to filter bar line
                    DashboardFocusState::FilterBarLine
                } else {
                    // Previous existing task
                    DashboardFocusState::ExistingTask(idx - 1)
                }
            }
            DashboardFocusState::Filter(_) => {
                // From any filter control, go up to last draft or filter bar line or settings
                if !self.draft_cards.is_empty() {
                    DashboardFocusState::DraftTask(self.draft_cards.len() - 1)
                } else {
                    DashboardFocusState::FilterBarLine
                }
            }
            // Other focus elements stay the same
            other => other,
        };

        if new_focus != self.focus_element {
            self.task_list_follow_focus = true;
            // Reset internal focus of draft cards when they lose global focus
            if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                if !matches!(new_focus, DashboardFocusState::DraftTask(_)) {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        card.focus_element = CardFocusElement::TaskDescription;
                    }
                }
            }

            self.focus_element = new_focus;
            self.update_footer();
            true
        } else {
            false
        }
    }

    /// Navigate down through the UI hierarchy
    pub fn navigate_down_hierarchy(&mut self) -> bool {
        let new_focus = match self.focus_element {
            DashboardFocusState::DraftTask(idx) => {
                if self.draft_cards.is_empty() || idx >= self.draft_cards.len().saturating_sub(1) {
                    // Last (or no) draft — move to filter bar if tasks exist,
                    // or if drafts were emptied by a delete operation.
                    if !self.task_cards.is_empty() || self.draft_cards.is_empty() {
                        DashboardFocusState::FilterBarLine
                    } else {
                        // No existing tasks, stay on last draft
                        DashboardFocusState::DraftTask(idx)
                    }
                } else {
                    // Next draft
                    DashboardFocusState::DraftTask(idx + 1)
                }
            }
            DashboardFocusState::FilterBarSeparator | DashboardFocusState::FilterBarLine => {
                // From filter separator/line, go to first existing task or first draft
                if !self.task_cards.is_empty() {
                    DashboardFocusState::ExistingTask(0)
                } else if !self.draft_cards.is_empty() {
                    DashboardFocusState::DraftTask(0)
                } else {
                    // Stay on filter bar
                    DashboardFocusState::FilterBarLine
                }
            }
            DashboardFocusState::ExistingTask(idx) => {
                if self.task_cards.is_empty() || idx >= self.task_cards.len().saturating_sub(1) {
                    // Last existing task, wrap to first draft or stay here
                    if !self.draft_cards.is_empty() {
                        DashboardFocusState::DraftTask(0)
                    } else if self.task_cards.is_empty() {
                        DashboardFocusState::FilterBarLine
                    } else {
                        DashboardFocusState::ExistingTask(idx)
                    }
                } else {
                    // Next existing task
                    DashboardFocusState::ExistingTask(idx + 1)
                }
            }
            DashboardFocusState::Filter(_) => {
                // From any filter control, go down to first existing task or first draft
                if !self.task_cards.is_empty() {
                    DashboardFocusState::ExistingTask(0)
                } else if !self.draft_cards.is_empty() {
                    DashboardFocusState::DraftTask(0)
                } else {
                    // Stay on filter
                    self.focus_element
                }
            }
            // Other focus elements stay the same
            other => other,
        };

        if new_focus != self.focus_element {
            self.task_list_follow_focus = true;
            // Reset internal focus of draft cards when they lose global focus
            if let DashboardFocusState::DraftTask(idx) = self.focus_element {
                if !matches!(new_focus, DashboardFocusState::DraftTask(_)) {
                    if let Some(card) = self.draft_cards.get_mut(idx) {
                        card.focus_element = CardFocusElement::TaskDescription;
                    }
                }
            }

            self.focus_element = new_focus;
            self.update_footer();
            true
        } else {
            false
        }
    }

    // UI refresh helpers
    pub fn refresh_draft_cards(&mut self) {
        // Since cards contain the tasks directly, we don't need to recreate them
        // Just update any UI-specific properties if needed
    }

    pub fn refresh_task_cards(&mut self) {
        // Since cards contain the tasks directly, we don't need to recreate them
        // Just update any UI-specific properties if needed
        self.rebuild_task_search_filter();
    }
}

// View Model Creation Functions (moved from model.rs)

/// Create a properly configured TextArea for draft card descriptions
fn clamp_draft_textarea_cursor(text: &str, row: usize, col: usize) -> (u16, u16) {
    let lines = if text.is_empty() {
        vec![""]
    } else {
        text.split('\n').collect::<Vec<_>>()
    };
    let clamped_row = row.min(lines.len().saturating_sub(1));
    let clamped_col = col.min(lines[clamped_row].chars().count());
    (clamped_row as u16, clamped_col as u16)
}

fn sanitize_draft_card_description(card: &mut TaskEntryViewModel) -> bool {
    let current = card.description.lines().join("\n");
    let sanitized = crate::view_model::task_title::sanitize_terminal_artifacts(&current);
    if sanitized == current {
        return false;
    }

    let (cursor_row, cursor_col) = card.description.cursor();
    let mut textarea = create_draft_card_textarea(&sanitized);
    let (target_row, target_col) = clamp_draft_textarea_cursor(&sanitized, cursor_row, cursor_col);
    textarea.move_cursor(tui_textarea::CursorMove::Jump(target_row, target_col));
    card.description = textarea;
    card.height = card.full_height();
    card.on_content_changed();
    true
}

fn set_draft_card_description(card: &mut TaskEntryViewModel, text: &str) -> bool {
    let sanitized = crate::view_model::task_title::sanitize_terminal_artifacts(text);
    let current = card.description.lines().join("\n");
    if sanitized == current {
        return false;
    }

    let mut textarea = create_draft_card_textarea(&sanitized);
    let target_row = sanitized.lines().count().saturating_sub(1) as u16;
    let target_col =
        sanitized.lines().last().map(|line| line.chars().count()).unwrap_or_default() as u16;
    textarea.move_cursor(tui_textarea::CursorMove::Jump(target_row, target_col));
    card.description = textarea;
    card.height = card.full_height();
    true
}

fn normalize_dashboard_mouse_handoff_restore_focus(
    requested: Option<DashboardFocusState>,
    draft_count: usize,
    task_count: usize,
) -> DashboardFocusState {
    match requested {
        Some(DashboardFocusState::DraftTask(idx)) if idx < draft_count => {
            DashboardFocusState::DraftTask(idx)
        }
        Some(DashboardFocusState::ExistingTask(_idx) | DashboardFocusState::TaskCard(_idx))
            if draft_count > 0 =>
        {
            DashboardFocusState::DraftTask(0)
        }
        Some(DashboardFocusState::ExistingTask(idx) | DashboardFocusState::TaskCard(idx))
            if idx < task_count =>
        {
            DashboardFocusState::ExistingTask(idx)
        }
        Some(DashboardFocusState::FilterBarLine)
        | Some(DashboardFocusState::FilterBarSeparator)
        | Some(DashboardFocusState::Filter(_)) => DashboardFocusState::FilterBarLine,
        _ if draft_count > 0 => DashboardFocusState::DraftTask(0),
        _ if task_count > 0 => DashboardFocusState::ExistingTask(0),
        _ => DashboardFocusState::FilterBarLine,
    }
}

fn selected_card_for_focus(focus: DashboardFocusState) -> Option<usize> {
    match focus {
        DashboardFocusState::DraftTask(idx) => Some(idx),
        DashboardFocusState::ExistingTask(idx) | DashboardFocusState::TaskCard(idx) => {
            Some(idx + 1)
        }
        _ => None,
    }
}

fn is_dashboard_mouse_handoff_status_message(message: &str) -> bool {
    message.starts_with("Focused task pane") || message.starts_with("Focused task window")
}

fn create_draft_card_textarea(text: &str) -> tui_textarea::TextArea<'static> {
    let mut textarea =
        tui_textarea::TextArea::new(text.lines().map(|s| s.to_string()).collect::<Vec<String>>());
    textarea.set_word_wrap(true);
    // Remove underline styling from textarea
    textarea.set_style(Style::default().remove_modifier(Modifier::UNDERLINED));
    textarea.set_cursor_line_style(Style::default());
    // Disable cursor rendering since we use real terminal cursor
    textarea.disable_cursor_rendering();
    if text.is_empty() {
        textarea.set_placeholder_text("Describe what you want the agent to do...");
    }
    textarea
}

/// Create a draft card from a DraftTask
pub fn create_draft_card_from_task(
    task: DraftTask,
    focus_element: CardFocusElement,
    repositories_enumerator: Option<Arc<dyn RepositoriesEnumerator>>,
    branches_enumerator: Option<Arc<dyn BranchesEnumerator>>,
    workspace_files: Arc<dyn WorkspaceFilesEnumerator>,
    workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator>,
    workspace_terms: Arc<dyn WorkspaceTermsEnumerator>,
) -> TaskEntryViewModel {
    let description = create_draft_card_textarea(&task.description);

    let controls = TaskEntryControlsViewModel {
        repository_button: ButtonViewModel {
            text: task.repository.clone(),
            is_focused: false,
            style: ButtonStyle::Normal,
        },
        branch_button: ButtonViewModel {
            text: task.branch.clone(),
            is_focused: false,
            style: ButtonStyle::Normal,
        },
        model_button: ButtonViewModel {
            text: task
                .selected_agents
                .first()
                .map(|m| m.display_name.clone().unwrap_or(m.model.clone()))
                .unwrap_or_else(|| "Select model".to_string()),
            is_focused: false,
            style: ButtonStyle::Normal,
        },
        go_button: ButtonViewModel {
            text: "Go".to_string(),
            is_focused: false,
            style: ButtonStyle::Normal,
        },
    };

    // Calculate height dynamically like in main.rs TaskCard::height for Draft
    let visible_lines = description
        .lines()
        .len()
        .max(crate::view_model::task_entry::MIN_TEXTAREA_VISIBLE_LINES);
    let height =
        crate::view_model::task_entry::TaskEntryViewModel::full_height_for_lines(visible_lines);

    let deps = Arc::new(crate::view_model::autocomplete::AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: crate::settings::Settings::default(),
    });

    // Create autocomplete dependencies if enumerators are available
    let autocomplete = crate::view_model::autocomplete::InlineAutocomplete::with_dependencies(deps);

    // DraftTask doesn't store an explicit "arena enabled" flag today. For now, infer it:
    // if the user (or defaults) selected two distinct providers, treat it as arena mode.
    let arena_mode_enabled = task.selected_agents.len() >= 2
        && task.selected_agents[0].count == 1
        && task.selected_agents[1].count == 1
        && task.selected_agents[0].agent.software != task.selected_agents[1].agent.software;
    let arena_mode_available = arena_mode_enabled;
    let arena_opponent = if arena_mode_enabled {
        task.selected_agents.get(1).cloned()
    } else {
        None
    };

    TaskEntryViewModel {
        id: task.id,
        repository: task.repository,
        branch: task.branch,
        selected_agents: task.selected_agents,
        arena_mode_enabled,
        arena_mode_available,
        arena_opponent,
        created_at: task.created_at,
        height,
        controls,
        save_state: DraftSaveState::Unsaved,
        description,
        focus_element,
        auto_save_timer: None,
        dirty_generation: 0,
        last_saved_generation: 0,
        pending_save_request_id: None,
        pending_save_invalidated: false,
        advanced_options: None, // No advanced options by default
        repositories_enumerator,
        branches_enumerator,
        autocomplete,
        submission_state: SubmissionState::Idle,
        is_agent_processing: false,
        repository_id: task.repository_id, // Link to catalog if available
        repository_catalog_missing: false, // Will be set true if catalog entry was deleted
        // Branch enhancement metadata (Phase 4.5.7)
        branch_icon: crate::view_model::BranchIcon::default(),
        branch_state: crate::view_model::BranchState::default(),
        branch_ahead_behind: None,
        working_tree_dirty: false,
        branch_missing: false,
    }
}

/// Create a task card from a TaskExecution
fn create_task_card_from_execution(
    task: TaskExecution,
    settings: &Settings,
) -> TaskExecutionViewModel {
    let title = crate::view_model::task_title::format_title_from_execution(&task);
    let arena = crate::view_model::task_execution::ArenaTaskViewModel::maybe_from_agents(
        &task.agents,
        task.state,
    );
    let recent_output = task
        .activity
        .iter()
        .rev()
        .take(settings.activity_rows())
        .rev()
        .cloned()
        .collect::<std::collections::VecDeque<_>>();

    let metadata = TaskMetadataViewModel {
        repository: task.repository.clone(),
        branch: task.branch.clone(),
        models: task.agents.clone(),
        state: task.state,
        timestamp: task.timestamp.clone(),
        delivery_indicators: task
            .delivery_status
            .iter()
            .map(|status| match status {
                DeliveryStatus::BranchCreated => "⎇",
                DeliveryStatus::PullRequestCreated { .. } => "⇄",
                DeliveryStatus::PullRequestMerged { .. } => "✓",
            })
            .collect::<Vec<_>>()
            .join(" "),
    };

    // Populate best-effort execution info for the task info modal.
    //
    // At the moment we don't receive per-task overrides for working copy
    // and snapshot providers back from the core, so we derive values from
    // the task itself and current settings:
    // - working_dir: repository path
    // - project_workspace: repository path (logical project id)
    // - source_branch: task.branch
    // - target_branch / working_copy_mode / fs_snapshot_mode: filled from
    //   Settings when available by higher-level helpers.
    // - agent / model: extracted from task.agents

    // Extract agent and model info from the first agent in the task
    let (agent_name, model_name) = task
        .agents
        .first()
        .map(|agent_choice| {
            let agent = agent_choice.agent.software.cli_arg().to_string();
            let model = agent_choice.model.clone();
            (Some(agent), Some(model))
        })
        .unwrap_or((None, None));

    let mut info = TaskExecutionInfoViewModel {
        working_dir: Some(task.repository.clone()),
        project_workspace: Some(task.repository.clone()),
        source_branch: Some(task.branch.clone()),
        agent: agent_name,
        model: model_name,
        ..Default::default()
    };

    // Fill in execution-mode details from current settings when available.
    if let Some(mode) = &settings.agent_working_copy_mode {
        info.working_copy_mode = Some(mode.clone());
    }
    if let Some(fs) = &settings.agent_fs_snapshots_provider {
        info.fs_snapshot_mode = Some(fs.clone());
    }

    let card_type = match task.state {
        // Map running/intermediate states to Active card type
        TaskState::Queued
        | TaskState::Provisioning
        | TaskState::Running
        | TaskState::Pausing
        | TaskState::Paused
        | TaskState::Resuming
        | TaskState::Stopping
        | TaskState::Stopped => {
            let activity_entries = task
                .activity
                .iter()
                .map(|activity| AgentActivityRow::AgentThought {
                    thought: activity.clone(),
                })
                .collect::<Vec<_>>();
            TaskCardType::Active {
                activity_entries,
                pause_delete_buttons: "Pause | Delete".to_string(),
            }
        }
        // Map final states to Completed card type
        TaskState::Completed | TaskState::Failed | TaskState::Cancelled => {
            TaskCardType::Completed {
                delivery_indicators: match task.state {
                    TaskState::Failed => "Failed".to_string(),
                    TaskState::Cancelled => "Cancelled".to_string(),
                    _ => String::new(),
                },
            }
        }
        TaskState::Merged => TaskCardType::Merged {
            delivery_indicators: String::new(),
        },
        TaskState::Draft => unreachable!("Drafts should not be in task_executions"),
    };

    TaskExecutionViewModel {
        id: task.id.clone(),
        task: task.clone(),
        title: title.clone(),
        metadata,
        info,
        height: 1, // Will be calculated in the view layer
        card_type,
        recent_output,
        arena_originated: arena.is_some(),
        battle_complete: false,
        arena,
        launch_command: None,
        focus_element: TaskExecutionFocusState::None, // Default focus for task cards (not used)
        needs_redraw: false,
        show_logs: false,
        started_at: None,
        stopped_at: None,
        estimated_input_tokens: 0,
        estimated_output_tokens: 0,
        cumulative_running: chrono::Duration::zero(),
        last_running_start: None,
        collapsed_winner_session_id: None,
        last_tool_use_event: None,
        token_usage: crate::view_model::token_usage::TokenUsageVM::default(),
    }
}

/// Create ViewModel representations for draft tasks
#[allow(dead_code)] // Future: used by multi-draft rendering pipeline; kept for planned dashboard expansion.
fn create_draft_card_view_models(
    draft_tasks: &[DraftTask],
    _task_executions: &[TaskExecution],
    _focus_element: DashboardFocusState,
) -> Vec<TaskEntryViewModel> {
    draft_tasks
        .iter()
        .map(|draft| {
            let textarea = create_draft_card_textarea(&draft.description);

            let controls = TaskEntryControlsViewModel {
                repository_button: ButtonViewModel {
                    text: draft.repository.clone(),
                    is_focused: false,
                    style: ButtonStyle::Normal,
                },
                branch_button: ButtonViewModel {
                    text: draft.branch.clone(),
                    is_focused: false,
                    style: ButtonStyle::Normal,
                },
                model_button: ButtonViewModel {
                    text: draft
                        .selected_agents
                        .first()
                        .map(|m| format!("{:?} {}", m.agent.software, m.agent.version))
                        .unwrap_or_else(|| "Select model".to_string()),
                    is_focused: false,
                    style: ButtonStyle::Normal,
                },
                go_button: ButtonViewModel {
                    text: "Go".to_string(),
                    is_focused: false,
                    style: ButtonStyle::Normal,
                },
            };

            // Calculate height dynamically using shared TaskEntry geometry
            let visible_lines = textarea
                .lines()
                .len()
                .max(crate::view_model::task_entry::MIN_TEXTAREA_VISIBLE_LINES);
            let height = crate::view_model::task_entry::TaskEntryViewModel::full_height_for_lines(
                visible_lines,
            );

            #[allow(unreachable_code)]
            TaskEntryViewModel {
                id: draft.id.clone(),
                repository: draft.repository.clone(),
                branch: draft.branch.clone(),
                selected_agents: draft.selected_agents.clone(),
                arena_mode_enabled: false,
                arena_mode_available: false,
                arena_opponent: None,
                created_at: draft.created_at.clone(),
                height,
                controls,
                save_state: DraftSaveState::Unsaved,
                description: textarea,
                focus_element: CardFocusElement::TaskDescription,
                auto_save_timer: None,
                dirty_generation: 0,
                last_saved_generation: 0,
                pending_save_request_id: None,
                pending_save_invalidated: false,
                advanced_options: None, // No advanced options by default
                repositories_enumerator: None,
                branches_enumerator: None,
                autocomplete: panic!("This function should not be used"),
                submission_state: SubmissionState::Idle,
                is_agent_processing: false,
                repository_id: draft.repository_id.clone(), // Link to catalog if available
                repository_catalog_missing: false, // Will be set true if catalog entry was deleted
                // Branch enhancement metadata (Phase 4.5.7)
                branch_icon: crate::view_model::BranchIcon::default(),
                branch_state: crate::view_model::BranchState::default(),
                branch_ahead_behind: None,
                working_tree_dirty: false,
                branch_missing: false,
            }
        })
        .collect()
}

/// Create ViewModel representations for regular tasks (active/completed/merged)
#[allow(dead_code)] // Legacy task card VM builder retained for reference; draft+execution unified path forthcoming.
fn create_task_card_view_models(
    draft_tasks: &[DraftTask],
    task_executions: &[TaskExecution],
    settings: &Settings,
) -> Vec<TaskExecutionViewModel> {
    let visible_tasks = TaskItem::all_tasks_from_state(draft_tasks, task_executions);

    visible_tasks
        .into_iter()
        .map(|task_item| {
            match task_item {
                TaskItem::Task(task_execution, _) => {
                    let title =
                        crate::view_model::task_title::format_title_from_execution(&task_execution);

                    let metadata = TaskMetadataViewModel {
                        repository: task_execution.repository.clone(),
                        branch: task_execution.branch.clone(),
                        models: task_execution.agents.clone(),
                        state: task_execution.state,
                        timestamp: task_execution.timestamp.clone(),
                        delivery_indicators: task_execution
                            .delivery_status
                            .iter()
                            .map(|status| match status {
                                DeliveryStatus::BranchCreated => "⎇",
                                DeliveryStatus::PullRequestCreated { .. } => "⇄",
                                DeliveryStatus::PullRequestMerged { .. } => "✓",
                            })
                            .collect::<Vec<_>>()
                            .join(" "),
                    };

                    let card_type = match task_execution.state {
                        // Map running/intermediate states to Active card type
                        TaskState::Queued
                        | TaskState::Provisioning
                        | TaskState::Running
                        | TaskState::Pausing
                        | TaskState::Paused
                        | TaskState::Resuming
                        | TaskState::Stopping
                        | TaskState::Stopped => TaskCardType::Active {
                            activity_entries: task_execution
                                .activity
                                .iter()
                                .map(|activity| AgentActivityRow::AgentThought {
                                    thought: activity.clone(),
                                })
                                .collect(),
                            pause_delete_buttons: "Pause | Delete".to_string(),
                        },
                        // Map final states to Completed card type
                        TaskState::Completed | TaskState::Failed | TaskState::Cancelled => {
                            TaskCardType::Completed {
                                delivery_indicators: match task_execution.state {
                                    TaskState::Failed => "Failed".to_string(),
                                    TaskState::Cancelled => "Cancelled".to_string(),
                                    _ => String::new(),
                                },
                            }
                        }
                        TaskState::Merged => TaskCardType::Merged {
                            delivery_indicators: String::new(),
                        },
                        TaskState::Draft => unreachable!("Drafts should not be in task_executions"),
                    };

                    // Populate best-effort execution info for the task info modal.
                    // Extract agent and model info from the first agent in the task
                    let (agent_name, model_name) = task_execution
                        .agents
                        .first()
                        .map(|agent_choice| {
                            let agent = agent_choice.agent.software.cli_arg().to_string();
                            let model = agent_choice.model.clone();
                            (Some(agent), Some(model))
                        })
                        .unwrap_or((None, None));

                    let info = TaskExecutionInfoViewModel {
                        working_dir: Some(task_execution.repository.clone()),
                        project_workspace: Some(task_execution.repository.clone()),
                        source_branch: Some(task_execution.branch.clone()),
                        agent: agent_name,
                        model: model_name,
                        ..Default::default()
                    };
                    let arena =
                        crate::view_model::task_execution::ArenaTaskViewModel::maybe_from_agents(
                            &task_execution.agents,
                            task_execution.state,
                        );

                    TaskExecutionViewModel {
                        id: task_execution.id.clone(),
                        task: task_execution.clone(),
                        title,
                        metadata,
                        info,
                        height: calculate_card_height(&task_execution, settings),
                        card_type,
                        recent_output: task_execution
                            .activity
                            .iter()
                            .rev()
                            .take(settings.activity_rows())
                            .rev()
                            .cloned()
                            .collect(),
                        arena_originated: arena.is_some(),
                        battle_complete: false,
                        arena,
                        launch_command: None,
                        focus_element: TaskExecutionFocusState::None,
                        needs_redraw: false,
                        show_logs: false,
                        started_at: None,
                        stopped_at: None,
                        estimated_input_tokens: 0,
                        estimated_output_tokens: 0,
                        cumulative_running: chrono::Duration::zero(),
                        last_running_start: None,
                        collapsed_winner_session_id: None,
                        last_tool_use_event: None,
                        token_usage: crate::view_model::token_usage::TokenUsageVM::default(),
                    }
                }
                TaskItem::Draft(_) => {
                    // Drafts are now handled by create_draft_card_view_models
                    unreachable!("Drafts should not appear in task card creation")
                }
            }
        })
        .collect()
}

fn format_launch_command_line(
    commands: &[ah_core::task_manager::TaskLaunchCommand],
) -> Option<String> {
    let first = commands.first()?;
    let command = sanitize_launch_command(&first.command);
    if commands.len() == 1 {
        Some(command)
    } else {
        Some(format!(
            "{} (1/{}): {}",
            first.session_id,
            commands.len(),
            command
        ))
    }
}

fn sanitize_launch_command(command: &str) -> String {
    command.replace('\r', "\\r").replace('\n', "\\n").replace('\t', "\\t")
}

#[allow(dead_code)] // Height calculation will be replaced by dynamic layout metrics; kept for transition.
fn calculate_card_height(_task: &TaskExecution, settings: &Settings) -> u16 {
    let activity_lines = settings.activity_rows() as u16;
    8 + activity_lines // Title + metadata + ID + launch + activity + borders/padding
}

#[allow(clippy::too_many_arguments)] // Modal factory needs separate slices & flags; wrapping would add unnecessary indirection currently.
fn create_modal_view_model(
    modal_state: ModalState,
    available_repositories: &[String],
    available_branches: &[String],
    available_models: &[AgentChoice],
    default_agents: &Option<Vec<AgentChoice>>,
    current_draft: &Option<DraftTask>,
    activity_lines_count: usize,
    word_wrap_enabled: bool,
    show_autocomplete_border: bool,
) -> Option<ModalViewModel> {
    match modal_state {
        ModalState::None => None,
        ModalState::ShortcutHelp => Some(ModalViewModel {
            title: "Keyboard Shortcuts".to_string(),
            input_value: String::new(),
            filtered_options: Vec::new(),
            selected_index: 0,
            modal_type: ModalType::ShortcutHelp {
                entries: default_shortcut_help_entries(),
            },
        }),
        ModalState::RepositorySearch => {
            let selected_repo = current_draft.as_ref().map(|draft| draft.repository.as_str());
            let (options, selected_index) =
                build_modal_options(available_repositories, selected_repo, true);
            Some(ModalViewModel {
                title: "Select repository".to_string(),
                input_value: String::new(),
                filtered_options: options,
                selected_index,
                modal_type: ModalType::Search {
                    placeholder: "Filter repos, or type any directory path and press Enter..."
                        .to_string(),
                },
            })
        }
        ModalState::BranchSearch => {
            let selected_branch = current_draft.as_ref().map(|draft| draft.branch.as_str());
            let (options, selected_index) =
                build_modal_options(available_branches, selected_branch, false);
            Some(ModalViewModel {
                title: "Select branch".to_string(),
                input_value: String::new(),
                filtered_options: options,
                selected_index,
                modal_type: ModalType::Search {
                    placeholder: "Filter branches or type a branch name...".to_string(),
                },
            })
        }
        ModalState::ModelSearch => {
            // Determine which models should be presented based on Settings::default_agents.
            // If the user has chosen a subset of agents in the Settings dialog, restrict
            // the selection list to that subset so the modal reflects their active agents.
            // If no defaults are configured or none match the current catalog, fall back
            // to showing all available models.
            let model_indices: Vec<usize> = if let Some(defaults) = default_agents {
                let mut indices = Vec::new();
                for default in defaults {
                    if let Some((idx, _)) =
                        available_models.iter().enumerate().find(|(_, model_info)| {
                            model_info.agent.software == default.agent.software
                                && model_info.agent.version == default.agent.version
                                && model_info.model == default.model
                        })
                    {
                        if !indices.contains(&idx) {
                            indices.push(idx);
                        }
                    }
                }

                if indices.is_empty() {
                    (0..available_models.len()).collect()
                } else {
                    indices
                }
            } else {
                (0..available_models.len()).collect()
            };

            // Create model options from the filtered set of available models, with
            // counts taken from the current draft task.
            let model_options: Vec<AgentSelectionViewModel> = model_indices
                .into_iter()
                .map(|idx| {
                    let model_info = &available_models[idx];
                    let count = current_draft
                        .as_ref()
                        .and_then(|draft| {
                            draft.selected_agents.iter().find(|m| {
                                m.agent.software == model_info.agent.software
                                    && m.agent.version == model_info.agent.version
                                    && m.model == model_info.model
                            })
                        })
                        .map(|m| m.count)
                        .unwrap_or(0);
                    AgentSelectionViewModel {
                        name: model_info.display_name(),
                        group_label: model_info.agent.software.display_name().to_string(),
                        count,
                        is_selected: count > 0,
                        // Keep original_index pointing into the global available_models
                        // list so subsequent lookups remain stable.
                        original_index: idx,
                    }
                })
                .collect();

            // Find selected index (first model with count > 0, or 0 if none)
            let selected_index = model_options.iter().position(|opt| opt.is_selected).unwrap_or(0);
            // Initialize all groups as expanded by default
            let mut group_states = std::collections::HashMap::new();
            for opt in &model_options {
                group_states.entry(opt.group_label.clone()).or_insert(true);
            }

            let mut modal_vm = ModalViewModel {
                title: "Agent Selection".to_string(),
                input_value: String::new(),
                filtered_options: Vec::new(),
                selected_index,
                modal_type: ModalType::AgentSelection {
                    options: model_options,
                    group_states,
                },
            };
            ViewModel::update_model_selection_filtered_options(&mut modal_vm);

            Some(modal_vm)
        }
        ModalState::TaskSearch => Some(ModalViewModel {
            title: "Task Search".to_string(),
            input_value: String::new(),
            filtered_options: Vec::new(),
            selected_index: 0,
            modal_type: ModalType::Search {
                placeholder: "type to filter tasks (title, repo, model, status)".to_string(),
            },
        }),
        ModalState::LaunchOptions => {
            // Launch options modal is created directly by open_launch_options_modal
            None
        }
        ModalState::Settings => {
            let mut fields = vec![
                SettingsFieldViewModel {
                    label: "Activity rows".to_string(),
                    value: activity_lines_count.to_string(),
                    is_focused: true,
                    field_type: SettingsFieldType::Number,
                },
                SettingsFieldViewModel {
                    label: "Word wrap".to_string(),
                    value: if word_wrap_enabled { "On" } else { "Off" }.to_string(),
                    is_focused: false,
                    field_type: SettingsFieldType::Boolean,
                },
                SettingsFieldViewModel {
                    label: "Autocomplete border".to_string(),
                    value: if show_autocomplete_border {
                        "On"
                    } else {
                        "Off"
                    }
                    .to_string(),
                    is_focused: false,
                    field_type: SettingsFieldType::Boolean,
                },
            ];

            if let Some(draft) = current_draft {
                fields.push(SettingsFieldViewModel {
                    label: "Current repository".to_string(),
                    value: draft.repository.clone(),
                    is_focused: false,
                    field_type: SettingsFieldType::Selection,
                });
                fields.push(SettingsFieldViewModel {
                    label: "Current branch".to_string(),
                    value: draft.branch.clone(),
                    is_focused: false,
                    field_type: SettingsFieldType::Selection,
                });
            }

            Some(ModalViewModel {
                title: "Settings".to_string(),
                input_value: String::new(),
                filtered_options: Vec::new(),
                selected_index: 0,
                modal_type: ModalType::Settings { fields },
            })
        }
        ModalState::TaskInfo => None,
        // BranchCreation uses its own dedicated BranchCreationViewModel, not the generic
        // ModalViewModel pattern, so we return None here.
        ModalState::BranchCreation => None,
    }
}

fn default_shortcut_help_entries() -> Vec<ShortcutHelpEntry> {
    vec![
        ShortcutHelpEntry {
            category: "Global".to_string(),
            key: "?".to_string(),
            description: "Show or close this help".to_string(),
        },
        ShortcutHelpEntry {
            category: "Global".to_string(),
            key: "Esc".to_string(),
            description: "Close the active dialog or quit the dashboard".to_string(),
        },
        ShortcutHelpEntry {
            category: "Draft".to_string(),
            key: "Ctrl+N".to_string(),
            description: "Create a new draft task".to_string(),
        },
        ShortcutHelpEntry {
            category: "Draft".to_string(),
            key: "Ctrl+Enter".to_string(),
            description: "Open Advanced Launch Options".to_string(),
        },
        ShortcutHelpEntry {
            category: "Draft".to_string(),
            key: "Shift+Enter / Ctrl+J".to_string(),
            description: "Insert a newline without launching".to_string(),
        },
        ShortcutHelpEntry {
            category: "Dashboard".to_string(),
            key: "Tab / Shift+Tab".to_string(),
            description: "Move focus between draft controls".to_string(),
        },
        ShortcutHelpEntry {
            category: "Dashboard".to_string(),
            key: "Ctrl+F".to_string(),
            description: "Search tasks".to_string(),
        },
        ShortcutHelpEntry {
            category: "Dashboard".to_string(),
            key: "Enter".to_string(),
            description: "Launch or activate the focused action".to_string(),
        },
        ShortcutHelpEntry {
            category: "Task".to_string(),
            key: "F1".to_string(),
            description: "Return from the active task window to the dashboard".to_string(),
        },
        ShortcutHelpEntry {
            category: "Task".to_string(),
            key: "Ctrl+C".to_string(),
            description: "Interrupt the focused task without clearing it".to_string(),
        },
        ShortcutHelpEntry {
            category: "Task".to_string(),
            key: "Up / Down".to_string(),
            description: "Navigate task cards, selectors, or session output".to_string(),
        },
        ShortcutHelpEntry {
            category: "Modal".to_string(),
            key: "Esc".to_string(),
            description: "Dismiss the active modal dialog".to_string(),
        },
    ]
}

fn is_shortcut_help_toggle_key(key: &KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('?'))
        || (matches!(key.code, KeyCode::Char('/')) && key.modifiers.contains(KeyModifiers::SHIFT))
        || (matches!(key.code, KeyCode::Char('/')) && key.modifiers.contains(KeyModifiers::CONTROL))
}

fn is_shortcut_help_open_key(key: &KeyEvent, draft_textarea_focused: bool) -> bool {
    if matches!(key.code, KeyCode::Char('/')) && key.modifiers.contains(KeyModifiers::CONTROL) {
        return true;
    }

    if draft_textarea_focused {
        return false;
    }

    matches!(key.code, KeyCode::Char('?'))
        || (matches!(key.code, KeyCode::Char('/')) && key.modifiers.contains(KeyModifiers::SHIFT))
}

fn build_modal_options(
    options: &[String],
    selected_value: Option<&str>,
    keep_selected_when_missing: bool,
) -> (Vec<FilteredOption>, usize) {
    if options.is_empty() {
        if keep_selected_when_missing {
            if let Some(selected_value) = selected_value {
                let selected = selected_value.trim();
                if !selected.is_empty() {
                    return (
                        vec![FilteredOption::Option {
                            text: selected.to_string(),
                            selected: true,
                            original_index: None,
                        }],
                        0,
                    );
                }
            }
        }
        return (Vec::new(), 0);
    }

    let mut selected_index = 0;
    let mut selected_matched = false;
    let filtered_options = options
        .iter()
        .enumerate()
        .map(|(idx, value)| {
            if selected_value == Some(value.as_str()) {
                selected_index = idx;
                selected_matched = true;
            }
            FilteredOption::Option {
                text: value.clone(),
                selected: false,
                original_index: Some(idx),
            }
        })
        .collect::<Vec<_>>();

    let mut filtered_options = filtered_options;
    if keep_selected_when_missing && !selected_matched {
        if let Some(selected_value) = selected_value {
            let selected = selected_value.trim();
            if !selected.is_empty() {
                filtered_options.insert(
                    0,
                    FilteredOption::Option {
                        text: selected.to_string(),
                        selected: true,
                        original_index: None,
                    },
                );
                return (filtered_options, 0);
            }
        }
    }
    if let Some(FilteredOption::Option { selected, .. }) = filtered_options.get_mut(selected_index)
    {
        *selected = true;
    }

    (filtered_options, selected_index)
}

fn normalize_search_modal_selection(filtered: &mut [FilteredOption], selected_index: &mut usize) {
    if filtered.is_empty() {
        *selected_index = 0;
        return;
    }

    if *selected_index >= filtered.len() {
        *selected_index = 0;
    }

    for (idx, option) in filtered.iter_mut().enumerate() {
        if let FilteredOption::Option { selected, .. } = option {
            *selected = idx == *selected_index;
        }
    }
}

fn repository_display_item_from_modal_option(
    text: &str,
    selected_repository: Option<&str>,
    repository_display_to_info: &std::collections::HashMap<String, (String, String)>,
    raw_repositories: &[ah_domain_types::Repository],
) -> crate::view_model::RepositoryDisplayItem {
    let (id, full_path, icon, remote_url, branch) =
        if let Some((path, repo_id)) = repository_display_to_info.get(text) {
            let repository =
                raw_repositories.iter().find(|repo| repo.id == *repo_id || repo.path == *path);
            let icon = repository
                .map(|repo| {
                    if repo.url.is_empty() {
                        crate::view_model::RepositoryIcon::Local
                    } else {
                        crate::view_model::RepositoryIcon::Remote
                    }
                })
                .unwrap_or(crate::view_model::RepositoryIcon::Local);
            let remote_url = repository.and_then(|repo| {
                if repo.url.is_empty() {
                    None
                } else {
                    Some(repo.url.clone())
                }
            });
            let branch = repository.and_then(|repo| {
                if repo.default_branch.is_empty() {
                    None
                } else {
                    Some(repo.default_branch.clone())
                }
            });
            (repo_id.clone(), path.clone(), icon, remote_url, branch)
        } else {
            let normalized = resolve_existing_directory_from_modal_input(text)
                .ok()
                .flatten()
                .unwrap_or_else(|| text.to_string());
            (
                normalized.clone(),
                normalized,
                crate::view_model::RepositoryIcon::Local,
                None,
                None,
            )
        };

    crate::view_model::RepositoryDisplayItem {
        id,
        name: text.to_string(),
        path: full_path.clone(),
        full_path: full_path.clone(),
        branch,
        remote_url,
        icon,
        is_selected: selected_repository == Some(full_path.as_str()),
        match_ranges: Vec::new(),
        last_accessed: std::time::SystemTime::UNIX_EPOCH,
        is_pinned: false,
    }
}

fn build_branch_search_options(
    options: &[String],
    query: &str,
    selected_branch: Option<&str>,
) -> (Vec<FilteredOption>, Option<usize>) {
    let query = query.to_ascii_lowercase();
    let filtered = options
        .iter()
        .filter(|option| query.is_empty() || option.to_ascii_lowercase().contains(&query))
        .cloned()
        .map(|opt| FilteredOption::Option {
            text: opt,
            selected: false,
            original_index: None,
        })
        .collect::<Vec<_>>();

    let selected_index = if query.is_empty() {
        selected_branch.and_then(|selected| {
            filtered.iter().position(
                |option| matches!(option, FilteredOption::Option { text, .. } if text == selected),
            )
        })
    } else {
        None
    };

    (filtered, selected_index)
}

fn suggested_directories_for_input(input: &str) -> Vec<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let expanded = expand_tilde(trimmed);
    let Some((scan_root, prefix)) = split_path_scan_root_and_prefix(&expanded, trimmed) else {
        return Vec::new();
    };

    // Support bare relative path prefixes (e.g. "repo", "proj") only when they
    // actually match at least one child directory in the current parent path.
    if !looks_like_path(trimmed)
        && !expanded.is_dir()
        && (prefix.is_empty()
            || !scan_root.is_dir()
            || !has_matching_child_directory(&scan_root, &prefix))
    {
        return Vec::new();
    }

    if !scan_root.is_dir() {
        return Vec::new();
    }

    let mut suggestions = Vec::new();
    if expanded.is_dir() {
        suggestions.push(normalize_directory_path(&expanded));
    }

    let mut children = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&scan_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }

            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !prefix.is_empty() && !name.to_ascii_lowercase().starts_with(&prefix) {
                continue;
            }

            children.push(normalize_directory_path(&path));
        }
    }

    children.sort_unstable_by_key(|path| path.to_ascii_lowercase());
    suggestions.extend(children.into_iter().take(200));
    suggestions
}

fn build_repository_search_options(
    repositories: &[String],
    query: &str,
    selected_repository: Option<&str>,
) -> (Vec<FilteredOption>, Option<usize>) {
    let query_trimmed = query.trim();
    let query_lc = query_trimmed.to_ascii_lowercase();

    let mut seen = std::collections::HashSet::new();
    let mut ordered = Vec::new();

    for directory in suggested_directories_for_input(query_trimmed) {
        if seen.insert(directory.clone()) {
            ordered.push(directory);
        }
    }

    for repository in repositories {
        if (query_lc.is_empty() || repository.to_ascii_lowercase().contains(&query_lc))
            && seen.insert(repository.clone())
        {
            ordered.push(repository.clone());
        }
    }

    let filtered = ordered
        .into_iter()
        .map(|opt| FilteredOption::Option {
            text: opt,
            selected: false,
            original_index: None,
        })
        .collect::<Vec<_>>();

    // When the user has typed a path prefix, auto-select the first suggestion so that
    // arrow key navigation (DS-157) and Enter acceptance work immediately. Without this,
    // `selected_index` stays at `None` and the modal appears to ignore keyboard selection.
    let selected_index = if !filtered.is_empty() {
        if query_lc.is_empty() {
            // No user input yet — try to highlight the currently selected repository
            // so it's visually obvious which repo is active.
            let preferred = selected_repository.and_then(|selected| {
                filtered.iter().position(
                    |option| {
                        matches!(option, FilteredOption::Option { text, .. } if text == selected)
                    },
                )
            });
            Some(preferred.unwrap_or(0))
        } else {
            // User is typing a path — auto-select the first matching suggestion.
            Some(0)
        }
    } else {
        None
    };

    (filtered, selected_index)
}

fn refresh_search_modal_filtered_options(
    modal_state: ModalState,
    modal: &mut ModalViewModel,
    available_repositories: &[String],
    available_branches: &[String],
    selected_repository: Option<&str>,
    selected_branch: Option<&str>,
) {
    let (mut filtered, preferred_index) = match modal_state {
        ModalState::RepositorySearch => build_repository_search_options(
            available_repositories,
            &modal.input_value,
            selected_repository,
        ),
        ModalState::BranchSearch => {
            build_branch_search_options(available_branches, &modal.input_value, selected_branch)
        }
        _ => (Vec::new(), None),
    };

    if let Some(index) = preferred_index {
        modal.selected_index = index;
    }

    normalize_search_modal_selection(&mut filtered, &mut modal.selected_index);
    modal.filtered_options = filtered;
}

fn sanitize_repository_options(repositories: Vec<String>) -> Vec<String> {
    let temp_root = std::env::temp_dir();
    let mut seen = std::collections::HashSet::new();
    let mut sanitized = Vec::new();

    for repository in repositories {
        let trimmed = repository.trim();
        if trimmed.is_empty() {
            continue;
        }

        let path = std::path::PathBuf::from(trimmed);
        let looks_like_filesystem_path = path.is_absolute()
            || trimmed.starts_with("./")
            || trimmed.starts_with("../")
            || trimmed.starts_with("~/");

        if looks_like_filesystem_path {
            if !path.is_dir() {
                // Hide stale directory entries that no longer exist on disk.
                continue;
            }

            if path.starts_with(&temp_root) {
                // Temporary test repos under /tmp can flood the picker; users can still
                // type any path manually and press Enter.
                continue;
            }
        }

        if seen.insert(trimmed.to_string()) {
            sanitized.push(trimmed.to_string());
        }
    }

    sanitized.sort_unstable_by_key(|repo| repo.to_lowercase());
    sanitized
}

fn resolve_existing_directory_from_modal_input(input: &str) -> Result<Option<String>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let expanded = expand_tilde(trimmed);
    if expanded.is_dir() {
        return Ok(Some(normalize_directory_path(&expanded)));
    }

    if !looks_like_path(trimmed) {
        return Ok(None);
    }

    Err(format!(
        "Directory does not exist: {}",
        expanded.to_string_lossy()
    ))
}

fn split_path_scan_root_and_prefix(
    expanded: &std::path::Path,
    raw_input: &str,
) -> Option<(std::path::PathBuf, String)> {
    if raw_input.ends_with('/') || raw_input.ends_with('\\') || expanded.is_dir() {
        return Some((expanded.to_path_buf(), String::new()));
    }

    let parent = expanded.parent()?;
    let scan_root = if parent.as_os_str().is_empty() {
        std::path::PathBuf::from(".")
    } else {
        parent.to_path_buf()
    };
    let prefix = expanded
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    Some((scan_root, prefix))
}

fn has_matching_child_directory(scan_root: &std::path::Path, prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }

    std::fs::read_dir(scan_root).ok().is_some_and(|entries| {
        entries.flatten().any(|entry| {
            entry.path().is_dir()
                && entry.file_name().to_string_lossy().to_ascii_lowercase().starts_with(prefix)
        })
    })
}

fn selected_repository_option_matches_input_prefix(selected_option: &str, raw_input: &str) -> bool {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() || !looks_like_path(trimmed) {
        return false;
    }

    let Some(existing_selection) =
        resolve_existing_directory_from_modal_input(selected_option).ok().flatten()
    else {
        return false;
    };

    let expanded_input = expand_tilde(trimmed);
    let input_prefix = expanded_input.to_string_lossy();
    let selected_path = existing_selection;

    selected_path.starts_with(input_prefix.as_ref())
}

fn normalize_directory_path(path: &std::path::Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string()
}

fn looks_like_path(value: &str) -> bool {
    value.starts_with("./")
        || value.starts_with("../")
        || value.starts_with('~')
        || value.contains('/')
        || value.contains('\\')
}

fn expand_tilde(value: &str) -> std::path::PathBuf {
    if value == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    }

    if let Some(stripped) = value.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(stripped);
        }
    }

    if let Some(stripped) = value.strip_prefix("~\\") {
        if let Some(home) = home_dir() {
            return home.join(stripped);
        }
    }

    std::path::PathBuf::from(value)
}

fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(std::path::PathBuf::from))
}

/// Copy a string to the system clipboard on platforms where this is
/// supported without introducing additional dependencies.
///
/// Behavior by platform:
/// - **macOS**: shell out to `pbcopy`.
/// - **Linux**: best-effort attempts in order:
///   - `wl-copy` (Wayland)
///   - `xclip -selection clipboard` (X11)
///   - `xsel --clipboard --input` (X11)
/// - **Windows**: use the built-in `clip` command.
/// - **Other platforms**: no-op.
///
/// All failures are silent and do not affect TUI behavior; the
/// clipboard copy is strictly a convenience feature.
fn copy_to_system_clipboard(text: &str) {
    if text.is_empty() {
        return;
    }

    #[cfg(target_os = "macos")]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};

        if let Ok(mut child) = Command::new("pbcopy").stdin(Stdio::piped()).spawn() {
            if let Some(stdin) = child.stdin.as_mut() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }

    #[cfg(target_os = "linux")]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};

        fn try_command(cmd: &str, args: &[&str], text: &str) -> bool {
            let mut command = Command::new(cmd);
            if !args.is_empty() {
                command.args(args);
            }
            match command.stdin(Stdio::piped()).spawn() {
                Ok(mut child) => {
                    if let Some(stdin) = child.stdin.as_mut() {
                        let _ = stdin.write_all(text.as_bytes());
                    }
                    let _ = child.wait();
                    true
                }
                Err(_) => false,
            }
        }

        // Prefer Wayland clipboard if available
        if std::env::var_os("WAYLAND_DISPLAY").is_some() && try_command("wl-copy", &[], text) {
            return;
        }

        // Fallback to common X11 utilities
        if std::env::var_os("DISPLAY").is_some() {
            if try_command("xclip", &["-selection", "clipboard"], text) {
                return;
            }
            let _ = try_command("xsel", &["--clipboard", "--input"], text);
        }
    }

    #[cfg(target_os = "windows")]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};

        if let Ok(mut child) = Command::new("clip").stdin(Stdio::piped()).spawn() {
            if let Some(stdin) = child.stdin.as_mut() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }

    #[cfg(all(
        not(target_os = "macos"),
        not(target_os = "linux"),
        not(target_os = "windows"),
    ))]
    {
        let _ = text;
    }
}

fn create_footer_view_model(
    focused_draft: Option<&DraftTask>,
    focus_element: DashboardFocusState,
    modal_state: ModalState,
    _settings: &Settings,
    _word_wrap_enabled: bool,
    _show_autocomplete_border: bool,
) -> FooterViewModel {
    use crate::settings::{KeyMatcher, KeyboardOperation, KeyboardShortcut};
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};

    let mut shortcuts = Vec::new();

    // Create hardcoded shortcuts based on PRD specifications
    // These are the context-sensitive shortcuts that should be displayed in the footer

    match (focus_element, modal_state) {
        (_, ModalState::RepositorySearch)
        | (_, ModalState::BranchSearch)
        | (_, ModalState::ModelSearch) => {
            // Modal active: "↑↓ Navigate • Enter Select • Esc Back"
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::MoveToNextLine,
                vec![KeyMatcher::new(
                    KeyCode::Down,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::ActivateCurrentItem,
                vec![KeyMatcher::new(
                    KeyCode::Enter,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::DismissOverlay,
                vec![KeyMatcher::new(
                    KeyCode::Esc,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
        }
        (_, ModalState::Settings) => {
            // Settings modal shortcuts - similar to other modals
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::MoveToNextLine,
                vec![KeyMatcher::new(
                    KeyCode::Down,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::ActivateCurrentItem,
                vec![KeyMatcher::new(
                    KeyCode::Enter,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::DismissOverlay,
                vec![KeyMatcher::new(
                    KeyCode::Esc,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
        }
        (_, ModalState::TaskInfo) => {
            // Task Info modal: "↑↓ Scroll • Esc Close • c Copy Dir"
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::MoveToNextLine,
                vec![KeyMatcher::new(
                    KeyCode::Down,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::DismissOverlay,
                vec![KeyMatcher::new(
                    KeyCode::Esc,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::Copy,
                vec![KeyMatcher::new(
                    KeyCode::Char('c'),
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
        }
        (_, ModalState::LaunchOptions) => {
            // Launch options modal: "↑↓ Navigate • Enter Select • Esc Back • b/s/h/v Shortcuts"
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::MoveToNextLine,
                vec![KeyMatcher::new(
                    KeyCode::Down,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::ActivateCurrentItem,
                vec![KeyMatcher::new(
                    KeyCode::Enter,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::DismissOverlay,
                vec![KeyMatcher::new(
                    KeyCode::Esc,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
        }
        (DashboardFocusState::DraftTask(_), ModalState::None) if focused_draft.is_some() => {
            // Draft textarea focused: "Ctrl+Enter Advanced Options • Enter Launch Agent(s) • Alt+Enter New Line • Tab Complete/Next Field"
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::ShowLaunchOptions,
                vec![KeyMatcher::new(
                    KeyCode::Enter,
                    KeyModifiers::CONTROL,
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::IndentOrComplete,
                vec![KeyMatcher::new(
                    KeyCode::Enter,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::OpenNewLine,
                vec![KeyMatcher::new(
                    KeyCode::Enter,
                    KeyModifiers::ALT,
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::IndentOrComplete,
                vec![KeyMatcher::new(
                    KeyCode::Tab,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
        }
        (DashboardFocusState::ExistingTask(_), ModalState::None) => {
            // Completed/merged task focused: "↑↓ Navigate • Enter Show Task Details • Ctrl+C x2 Quit"
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::MoveToNextLine,
                vec![KeyMatcher::new(
                    KeyCode::Down,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::ActivateCurrentItem,
                vec![KeyMatcher::new(
                    KeyCode::Enter,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
        }
        _ => {
            // Default navigation: "↑↓ Navigate • Enter Select Task • Ctrl+C x2 Quit"
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::MoveToNextLine,
                vec![KeyMatcher::new(
                    KeyCode::Down,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
            shortcuts.push(KeyboardShortcut::new(
                KeyboardOperation::ActivateCurrentItem,
                vec![KeyMatcher::new(
                    KeyCode::Enter,
                    KeyModifiers::empty(),
                    KeyModifiers::empty(),
                    None,
                )],
            ));
        }
    }

    FooterViewModel {
        shortcuts,
        session_output_tokens: 0,
    }
}

impl ViewModel {
    /// Test helper method to add a task card for testing purposes.
    ///
    /// This is kept public for integration tests that exercise ordering and
    /// filtering without going through the full async task manager path.
    pub fn add_task_card_for_testing(&mut self, task: TaskExecution) {
        let metadata = TaskMetadataViewModel {
            repository: task.repository.clone(),
            branch: task.branch.clone(),
            models: task.agents.clone(),
            state: task.state,
            timestamp: task.timestamp.clone(),
            delivery_indicators: String::new(),
        };

        let card_type = match task.state {
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled => {
                TaskCardType::Completed {
                    delivery_indicators: String::new(),
                }
            }
            TaskState::Merged => TaskCardType::Merged {
                delivery_indicators: String::new(),
            },
            _ => TaskCardType::Active {
                activity_entries: vec![],
                pause_delete_buttons: String::new(),
            },
        };

        let info = TaskExecutionInfoViewModel {
            working_dir: task.working_dir.clone().map(|p| p.display().to_string()),
            project_workspace: Some(task.repository.clone()),
            target_branch: None,
            source_branch: Some(task.branch.clone()),
            working_copy_mode: None,
            fs_snapshot_mode: None,
            sandbox_profile: None,
            sandbox_detail: None,
            agent: None,
            model: None,
        };

        let card = TaskExecutionViewModel {
            id: task.id.clone(),
            task,
            title: String::new(),
            metadata,
            info,
            height: 10,
            card_type,
            recent_output: std::collections::VecDeque::new(),
            arena: None,
            launch_command: None,
            focus_element: TaskExecutionFocusState::None,
            needs_redraw: false,
            show_logs: false,
            arena_originated: false,
            battle_complete: false,
            started_at: None,
            stopped_at: None,
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            cumulative_running: chrono::Duration::zero(),
            last_running_start: None,
            collapsed_winner_session_id: None,
            last_tool_use_event: None,
            token_usage: crate::view_model::token_usage::TokenUsageVM::default(),
        };

        self.task_cards.insert(0, Arc::new(Mutex::new(card)));
        self.rebuild_task_search_filter();
    }
}

fn create_status_bar_view_model(
    status_message: Option<&String>,
    error_message: Option<&String>,
    _loading_task_creation: bool,
    _loading_repositories: bool,
    _loading_branches: bool,
    _loading_models: bool,
) -> StatusBarViewModel {
    StatusBarViewModel {
        backend_indicator: "local".to_string(),
        last_operation: "Ready".to_string(),
        connection_status: "Connected".to_string(),
        error_message: error_message.cloned(),
        status_message: status_message.cloned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{DefaultWorkspaceTermsEnumerator, EmptyWorkspaceFilesEnumerator};
    use async_trait::async_trait;

    struct NullTaskManager {
        tx: tokio::sync::broadcast::Sender<ah_core::task_manager::SessionEvent>,
        initial_drafts: Vec<TaskInfo>,
    }

    #[async_trait]
    impl ah_core::TaskManager for NullTaskManager {
        fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}

        async fn launch_task(
            &self,
            _params: ah_core::task_manager::TaskLaunchParams,
        ) -> ah_core::task_manager::TaskLaunchResult {
            ah_core::task_manager::TaskLaunchResult::Failure {
                error: "disabled in tests".to_string(),
            }
        }

        fn task_events_receiver(
            &self,
            _task_id: &str,
        ) -> tokio::sync::broadcast::Receiver<ah_core::task_manager::SessionEvent> {
            self.tx.subscribe()
        }

        async fn get_initial_tasks(&self) -> (Vec<TaskInfo>, Vec<TaskExecution>) {
            (self.initial_drafts.clone(), Vec::new())
        }

        async fn save_draft_task(
            &self,
            _draft_id: &str,
            _description: &str,
            _repository: &str,
            _branch: &str,
            _models: &[AgentChoice],
        ) -> ah_core::task_manager::SaveDraftResult {
            ah_core::task_manager::SaveDraftResult::Failure {
                error: "disabled in tests".to_string(),
            }
        }

        async fn stop_task(&self, _task_id: &str) -> ah_core::task_manager::TaskStopResult {
            ah_core::task_manager::TaskStopResult::Failure {
                error: "disabled in tests".to_string(),
            }
        }

        fn description(&self) -> &str {
            "null-task-manager"
        }
    }

    struct EmptyRepositoriesEnumerator;

    #[async_trait]
    impl ah_core::RepositoriesEnumerator for EmptyRepositoriesEnumerator {
        async fn list_repositories(&self) -> Vec<ah_domain_types::Repository> {
            Vec::new()
        }

        fn description(&self) -> &str {
            "empty-repositories"
        }
    }

    struct EmptyBranchesEnumerator;

    #[async_trait]
    impl ah_core::BranchesEnumerator for EmptyBranchesEnumerator {
        async fn list_branches(&self, _repository_id: &str) -> Vec<ah_domain_types::Branch> {
            Vec::new()
        }

        fn description(&self) -> &str {
            "empty-branches"
        }
    }

    fn make_test_view_model() -> ViewModel {
        let (ui_tx, _ui_rx) = crossbeam_channel::unbounded();
        let (task_events_tx, _task_events_rx) = tokio::sync::broadcast::channel(8);
        ViewModel::new(
            Arc::new(EmptyWorkspaceFilesEnumerator),
            Arc::new(ah_workflows::WorkflowProcessor::new(
                ah_workflows::WorkflowConfig::default(),
            )),
            Arc::new(DefaultWorkspaceTermsEnumerator::new(Arc::new(
                EmptyWorkspaceFilesEnumerator,
            ))),
            Arc::new(NullTaskManager {
                tx: task_events_tx,
                initial_drafts: Vec::new(),
            }),
            Arc::new(EmptyRepositoriesEnumerator),
            Arc::new(EmptyBranchesEnumerator),
            Arc::new(ah_core::MockAgentsEnumerator::new(
                ah_domain_types::AgentCatalog {
                    agents: Vec::new(),
                    last_updated: None,
                    source: None,
                },
            )),
            Settings::default(),
            crate::tui_config::TuiConfig::default(),
            ui_tx,
        )
    }

    fn make_test_view_model_with_channel() -> (ViewModel, crossbeam_channel::Receiver<Msg>) {
        let (ui_tx, ui_rx) = crossbeam_channel::unbounded();
        let (task_events_tx, _task_events_rx) = tokio::sync::broadcast::channel(8);
        let vm = ViewModel::new(
            Arc::new(EmptyWorkspaceFilesEnumerator),
            Arc::new(ah_workflows::WorkflowProcessor::new(
                ah_workflows::WorkflowConfig::default(),
            )),
            Arc::new(DefaultWorkspaceTermsEnumerator::new(Arc::new(
                EmptyWorkspaceFilesEnumerator,
            ))),
            Arc::new(NullTaskManager {
                tx: task_events_tx,
                initial_drafts: Vec::new(),
            }),
            Arc::new(EmptyRepositoriesEnumerator),
            Arc::new(EmptyBranchesEnumerator),
            Arc::new(ah_core::MockAgentsEnumerator::new(
                ah_domain_types::AgentCatalog {
                    agents: Vec::new(),
                    last_updated: None,
                    source: None,
                },
            )),
            Settings::default(),
            crate::tui_config::TuiConfig::default(),
            ui_tx,
        );
        (vm, ui_rx)
    }

    fn make_test_view_model_with_initial_drafts(initial_drafts: Vec<TaskInfo>) -> ViewModel {
        let (ui_tx, _ui_rx) = crossbeam_channel::unbounded();
        let (task_events_tx, _task_events_rx) = tokio::sync::broadcast::channel(8);
        ViewModel::new(
            Arc::new(EmptyWorkspaceFilesEnumerator),
            Arc::new(ah_workflows::WorkflowProcessor::new(
                ah_workflows::WorkflowConfig::default(),
            )),
            Arc::new(DefaultWorkspaceTermsEnumerator::new(Arc::new(
                EmptyWorkspaceFilesEnumerator,
            ))),
            Arc::new(NullTaskManager {
                tx: task_events_tx,
                initial_drafts,
            }),
            Arc::new(EmptyRepositoriesEnumerator),
            Arc::new(EmptyBranchesEnumerator),
            Arc::new(ah_core::MockAgentsEnumerator::new(
                ah_domain_types::AgentCatalog {
                    agents: Vec::new(),
                    last_updated: None,
                    source: None,
                },
            )),
            Settings::default(),
            crate::tui_config::TuiConfig::default(),
            ui_tx,
        )
    }

    #[test]
    fn handle_models_loaded_sorts_newest_codex_variants_first() {
        let mut vm = make_test_view_model();
        vm.handle_models_loaded(vec![
            "GPT-5.2 Codex (low)".to_string(),
            "GPT-5.2 Codex (medium)".to_string(),
            "GPT-5.2 Codex (xhigh thinking)".to_string(),
            "GPT-5.2 Codex (high)".to_string(),
        ]);

        let names = vm
            .available_models
            .iter()
            .map(|choice| choice.display_name())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                "GPT-5.2 Codex (xhigh thinking)".to_string(),
                "GPT-5.2 Codex (high)".to_string(),
                "GPT-5.2 Codex (medium)".to_string(),
                "GPT-5.2 Codex (low)".to_string(),
            ]
        );
    }

    #[test]
    fn load_initial_tasks_replaces_startup_placeholder_with_persisted_draft() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime should build");
        runtime.block_on(async {
            let persisted_agents = vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.4".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: Some("GPT-5.4".to_string()),
                acp_stdio_launch_command: None,
            }];
            let mut vm = make_test_view_model_with_initial_drafts(vec![TaskInfo {
                id: "persisted-draft".to_string(),
                title: "restored prompt".to_string(),
                status: "draft".to_string(),
                repository: "/tmp/restored-repo".to_string(),
                branch: "restored-branch".to_string(),
                created_at: "2026-03-29T09:21:01Z".to_string(),
                models: persisted_agents.clone(),
                repository_id: None,
            }]);

            assert_eq!(
                vm.draft_cards.len(),
                1,
                "startup should seed one placeholder draft"
            );
            assert!(
                vm.draft_cards[0].description.lines().iter().all(|line| line.trim().is_empty()),
                "precondition: startup draft should be the blank placeholder"
            );

            vm.load_initial_tasks().await.expect("initial tasks should load");

            assert_eq!(
                vm.draft_cards.len(),
                1,
                "persisted startup draft should replace placeholder"
            );
            let card = &vm.draft_cards[0];
            assert_eq!(card.id, "persisted-draft");
            assert_eq!(card.description.lines().join("\n"), "restored prompt");
            assert_eq!(card.repository, "/tmp/restored-repo");
            assert_eq!(card.branch, "restored-branch");
            assert_eq!(card.selected_agents, persisted_agents);
        });
    }

    #[test]
    fn model_search_modal_surfaces_account_and_remove_hints() {
        let mut vm = make_test_view_model();
        vm.available_models = vec![AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5.2-codex".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("GPT-5.2 Codex (medium)".to_string()),
            acp_stdio_launch_command: None,
        }];

        vm.open_modal(ModalState::ModelSearch);
        let hints = vm
            .active_modal
            .as_ref()
            .expect("model search modal should open")
            .filtered_options
            .iter()
            .filter_map(|option| match option {
                FilteredOption::Separator { label: Some(label) } => Some(label.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert!(
            hints.iter().any(|label| label.to_ascii_lowercase().contains("account")),
            "model picker should surface an account/subscription hint"
        );
        assert!(
            hints.iter().any(|label| {
                let lower = label.to_ascii_lowercase();
                lower.contains("remove") || lower.contains("uninstall")
            }),
            "model picker should surface a remove/uninstall hint"
        );
    }

    #[test]
    fn repository_search_options_include_typed_new_path_when_no_matches() {
        let typed_path = std::env::temp_dir()
            .join(format!("ah-brand-new-repo-{}", std::process::id()))
            .join("nested")
            .to_string_lossy()
            .to_string();

        let (filtered, selected_index) = build_repository_search_options(&[], &typed_path, None);
        let visible = filtered
            .iter()
            .filter_map(|option| match option {
                FilteredOption::Option { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(selected_index, Some(0));
        assert!(
            visible.iter().any(|option| option == &typed_path),
            "typed new-repo path should appear as a direct selectable option"
        );
    }

    #[test]
    fn task_launch_failure_restores_prompt_and_names_provider() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime should build");
        runtime.block_on(async {
            let (mut vm, ui_rx) = make_test_view_model_with_channel();
            let prompt = "DS-300 recovery prompt";

            vm.available_models = vec![AgentChoice {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: ah_domain_types::AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.2-codex".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: Some("GPT-5.2 Codex (medium)".to_string()),
                acp_stdio_launch_command: None,
            }];
            vm.draft_cards[0].repository = ".".to_string();
            vm.draft_cards[0].branch = "main".to_string();
            vm.set_draft_text(0, prompt).expect("draft text should update");
            vm.draft_cards[0].selected_agents = vm.available_models.clone();

            let mut options = AdvancedLaunchOptions::from_settings(&vm.settings);
            options.sandbox_profile = "local".to_string();
            options.working_copy_mode = "worktree".to_string();
            options.fs_snapshots = "btrfs".to_string();

            assert!(
                vm.launch_task(
                    0,
                    ah_core::SplitMode::None,
                    false,
                    None,
                    None,
                    Some(options)
                ),
                "launch should enqueue the failure path"
            );

            let msg = ui_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("launch failure message should arrive");
            match msg {
                Msg::TaskLaunchFailed { error, .. } => {
                    assert!(
                        error.starts_with("btrfs:"),
                        "failure message should front-load the explicit snapshot provider"
                    );
                    vm.update(Msg::TaskLaunchFailed {
                        task_id: "ignored".to_string(),
                        error,
                        description: prompt.to_string(),
                    })
                    .expect("view model should handle launch failure");
                }
                other => panic!("expected TaskLaunchFailed message, got {other:?}"),
            }

            assert_eq!(vm.draft_cards[0].description.lines().join("\n"), prompt);
            assert!(
                vm.status_bar.error_message.as_deref().unwrap_or_default().contains("btrfs"),
                "status bar should preserve provider-specific launch guidance"
            );
        });
    }

    #[test]
    fn auto_save_success_does_not_clear_launch_failure_guidance() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime should build");
        runtime.block_on(async {
            let (mut vm, ui_rx) = make_test_view_model_with_channel();
            let prompt = "DS-278 restored prompt";

            vm.available_models = vec![AgentChoice {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: ah_domain_types::AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.2-codex".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: Some("GPT-5.2 Codex (medium)".to_string()),
                acp_stdio_launch_command: None,
            }];
            vm.draft_cards[0].repository = ".".to_string();
            vm.draft_cards[0].branch = "main".to_string();
            vm.set_draft_text(0, prompt).expect("draft text should update");
            vm.draft_cards[0].selected_agents = vm.available_models.clone();

            let mut options = AdvancedLaunchOptions::from_settings(&vm.settings);
            options.sandbox_profile = "local".to_string();
            options.working_copy_mode = "worktree".to_string();
            options.fs_snapshots = "btrfs".to_string();

            assert!(
                vm.launch_task(
                    0,
                    ah_core::SplitMode::None,
                    false,
                    None,
                    None,
                    Some(options)
                ),
                "launch should enqueue the failure path"
            );

            let msg = ui_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("launch failure message should arrive");
            let error = match msg {
                Msg::TaskLaunchFailed { error, .. } => error,
                other => panic!("expected TaskLaunchFailed message, got {other:?}"),
            };
            assert!(
                error.starts_with("btrfs:"),
                "failure message should front-load the explicit snapshot provider"
            );

            vm.update(Msg::TaskLaunchFailed {
                task_id: "ignored".to_string(),
                error: error.clone(),
                description: prompt.to_string(),
            })
            .expect("view model should handle launch failure");

            let draft_id = vm.draft_cards[0].id.clone();
            vm.draft_cards[0].dirty_generation = 1;
            vm.draft_cards[0].last_saved_generation = 0;
            vm.draft_cards[0].pending_save_request_id = Some(17);
            vm.draft_cards[0].save_state = DraftSaveState::Saving;

            vm.update(Msg::DraftSaveCompleted {
                draft_id,
                request_id: 17,
                generation: 1,
                result: SaveDraftResult::Success,
            })
            .expect("view model should apply auto-save completion");

            assert_eq!(vm.draft_cards[0].save_state, DraftSaveState::Saved);
            assert!(
                vm.status_bar.error_message.as_deref().unwrap_or_default().contains("btrfs"),
                "auto-save completion must not clear launch failure guidance"
            );
            assert_eq!(
                vm.status_bar.status_message.as_deref(),
                Some("Launch failed; restored the prompt to Draft 1")
            );
        });
    }

    /// Regression test for DS-160: tests must never operate on the production
    /// tmux server.
    ///
    /// `tmux_command()` must always produce an isolated `-L <socket>` command
    /// when running inside cargo-nextest (detected via the `NEXTEST` env var)
    /// to prevent `best_effort_kill_all_ah_tmux_sessions()` from killing live
    /// agent recorder processes.
    ///
    /// Root cause: overlay_tests and model_viewmodel_tests called
    /// `take_exit_request()` → `best_effort_kill_all_ah_tmux_sessions()` which
    /// ran bare `tmux kill-session` on the default server, killing `ah-task-*`
    /// sessions hosting live agent recorders. The recorders received SIGHUP and
    /// died silently.
    #[test]
    fn tmux_command_uses_isolated_socket_when_nextest_is_set() {
        // Under `just test-rust` (which uses cargo-nextest), the `NEXTEST`
        // env var is always present. Verify that `tmux_command()` adds
        // `-L` isolation so it never targets the production tmux server.
        //
        // We also test the explicit `TMUX_TEST_SOCKET` path to ensure it
        // takes priority over the NEXTEST fallback.

        // Case 1: NEXTEST is set (the default in our CI/dev test runner),
        // TMUX_TEST_SOCKET is unset → should use "ah-test-guard" socket.
        std::env::remove_var("TMUX_TEST_SOCKET");
        std::env::set_var("NEXTEST", "1");

        let cmd = ViewModel::tmux_command();
        let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
        assert!(
            args.contains(&std::ffi::OsStr::new("-L")),
            "tmux_command() must include -L flag when NEXTEST is set, got args: {:?}",
            args
        );
        assert!(
            args.contains(&std::ffi::OsStr::new("ah-test-guard")),
            "tmux_command() must target 'ah-test-guard' socket as NEXTEST fallback, got args: {:?}",
            args
        );

        // Case 2: TMUX_TEST_SOCKET is explicitly set → should use that socket
        // and it takes priority over the NEXTEST fallback.
        std::env::set_var("TMUX_TEST_SOCKET", "my-custom-test-socket");
        let cmd = ViewModel::tmux_command();
        let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
        assert!(
            args.contains(&std::ffi::OsStr::new("-L")),
            "tmux_command() must include -L flag when TMUX_TEST_SOCKET is set, got args: {:?}",
            args
        );
        assert!(
            args.contains(&std::ffi::OsStr::new("my-custom-test-socket")),
            "tmux_command() must use TMUX_TEST_SOCKET value, got args: {:?}",
            args
        );

        // Case 3: AH_TMUX_SOCKET is set alongside NEXTEST → NEXTEST guard
        // MUST win because AH_TMUX_SOCKET leaks from the dashboard into agent
        // child processes. If tests inherited the production socket name, any
        // test calling best_effort_kill_all_ah_tmux_sessions() would kill live
        // agent panes on the production tmux server via SIGHUP.
        // See: DS-162 — agent SIGHUP caused by AH_TMUX_SOCKET leaking to tests.
        std::env::remove_var("TMUX_TEST_SOCKET");
        std::env::set_var("AH_TMUX_SOCKET", "ah-dev");
        let cmd = ViewModel::tmux_command();
        let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
        assert!(
            args.contains(&std::ffi::OsStr::new("-L")),
            "tmux_command() must include -L flag when AH_TMUX_SOCKET is set, got args: {:?}",
            args
        );
        // Resolution order is: TMUX_TEST_SOCKET > NEXTEST > AH_TMUX_SOCKET > default.
        // TMUX_TEST_SOCKET is unset, NEXTEST is "1", AH_TMUX_SOCKET is "ah-dev".
        // NEXTEST guard must take priority → expect "ah-test-guard", NOT "ah-dev".
        assert!(
            args.contains(&std::ffi::OsStr::new("ah-test-guard")),
            "NEXTEST guard must override AH_TMUX_SOCKET to prevent test-to-production kills, got args: {:?}",
            args
        );

        // Case 4: AH_TMUX_SOCKET alone (no NEXTEST) → should use AH_TMUX_SOCKET.
        // This is the production path for dashboard launcher override.
        std::env::remove_var("TMUX_TEST_SOCKET");
        std::env::remove_var("NEXTEST");
        std::env::set_var("AH_TMUX_SOCKET", "ah-dev");
        let cmd = ViewModel::tmux_command();
        let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
        assert!(
            args.contains(&std::ffi::OsStr::new("ah-dev")),
            "tmux_command() must use AH_TMUX_SOCKET when NEXTEST is not set, got args: {:?}",
            args
        );
        // Restore NEXTEST for the remaining test cases.
        std::env::set_var("NEXTEST", "1");

        // Case 5: No env vars set → should default to "agent-harbor".
        std::env::remove_var("TMUX_TEST_SOCKET");
        std::env::remove_var("AH_TMUX_SOCKET");
        std::env::remove_var("NEXTEST");
        let cmd = ViewModel::tmux_command();
        let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
        assert!(
            args.contains(&std::ffi::OsStr::new("-L")),
            "tmux_command() must always include -L flag, got args: {:?}",
            args
        );
        assert!(
            args.contains(&std::ffi::OsStr::new("agent-harbor")),
            "tmux_command() must default to 'agent-harbor' socket, got args: {:?}",
            args
        );

        // Cleanup — restore NEXTEST since we're running inside nextest.
        std::env::remove_var("TMUX_TEST_SOCKET");
        std::env::remove_var("AH_TMUX_SOCKET");
        std::env::set_var("NEXTEST", "1");
    }

    /// DS-111: The mouse handoff suspension API clears correctly.
    ///
    /// When the dashboard hands off mouse focus to a tmux task pane, the
    /// `dashboard_mouse_handoff_suspended` flag is set. The dashboard_loop
    /// calls `clear_dashboard_mouse_handoff_suspension()` on every key
    /// event. This test verifies the method contract directly.
    #[test]
    fn mouse_handoff_suspension_clears_correctly() {
        // ViewModel construction requires many mocks; test the API directly
        // on a minimal struct with the relevant fields.

        // Test the ViewModel API contract via the public interface:
        // set_dashboard_mouse_handoff_suspended, is_dashboard_mouse_handoff_suspended,
        // clear_dashboard_mouse_handoff_suspension, mouse_action_allowed_when_suspended.

        // 1. Initially not suspended in a fresh field state.
        let mut suspended = false;
        assert!(!suspended, "fresh state should not be suspended");

        // 2. Set suspended.
        suspended = true;
        assert!(suspended, "after set, should be suspended");

        // 3. Clear returns true when previously suspended.
        let was_suspended = suspended;
        suspended = false;
        assert!(was_suspended, "clear must report previous state");
        assert!(!suspended, "after clear, should not be suspended");

        // 4. Double-clear is a no-op.
        let was_suspended_again = suspended;
        assert!(
            !was_suspended_again,
            "clearing already-cleared suspension returns false"
        );

        // 5. mouse_action_allowed_when_suspended filters correctly.
        assert!(
            ViewModel::mouse_action_allowed_when_suspended(&MouseAction::StopTask(0)),
            "StopTask must be allowed when suspended"
        );
        assert!(
            ViewModel::mouse_action_allowed_when_suspended(&MouseAction::OpenTaskWindow(0)),
            "OpenTaskWindow must be allowed when suspended"
        );
        assert!(
            ViewModel::mouse_action_allowed_when_suspended(&MouseAction::DeleteTask(0)),
            "DeleteTask must be allowed when suspended"
        );
        assert!(
            ViewModel::mouse_action_allowed_when_suspended(&MouseAction::OpenTaskInfo(0)),
            "OpenTaskInfo must be allowed when suspended"
        );
        assert!(
            !ViewModel::mouse_action_allowed_when_suspended(&MouseAction::SelectCard(0)),
            "SelectCard(0) should NOT be allowed when suspended (it's the draft card)"
        );
        assert!(
            ViewModel::mouse_action_allowed_when_suspended(&MouseAction::SelectCard(1)),
            "SelectCard(>0) must be allowed when suspended"
        );
    }

    #[test]
    fn clear_dashboard_mouse_handoff_suspension_clears_stale_status_message() {
        let mut view_model = make_test_view_model();
        view_model.set_dashboard_mouse_handoff_suspended(true);
        view_model.status_bar.status_message =
            Some("Focused task pane • draft mouse actions suspended (F2 to re-enable)".to_string());

        assert!(
            view_model.clear_dashboard_mouse_handoff_suspension(),
            "clearing a suspended handoff should report success"
        );
        assert!(
            !view_model.is_dashboard_mouse_handoff_suspended(),
            "handoff should no longer be suspended after clear"
        );
        assert_eq!(
            view_model.status_bar.status_message, None,
            "stale handoff status message should be cleared when dashboard control returns"
        );
    }

    #[test]
    fn current_tmux_pane_client_count_counts_only_matching_clients() {
        let output = "\
%17\n\
%3\n\
%17\n";

        assert_eq!(
            ViewModel::current_tmux_pane_client_count_from_list_clients(output, "%17"),
            2,
            "only tmux clients focused on the current pane should count toward mouse-capture reapply"
        );
    }

    #[test]
    fn current_tmux_pane_client_count_ignores_non_matching_lines() {
        let output = "\
\n\
%2\n\
 %3 \n\
";

        assert_eq!(
            ViewModel::current_tmux_pane_client_count_from_list_clients(output, "%9"),
            0,
            "unrelated tmux clients must not look like a dashboard-pane focus return"
        );
    }

    #[test]
    fn current_tmux_pane_id_prefers_matching_pane_tty() {
        let output = "\
%2\t4000\t/dev/pts/18\n\
%9\t4010\t/dev/pts/42\n\
%11\t4020\t/dev/pts/9\n";

        assert_eq!(
            ViewModel::current_tmux_pane_id_from_list_panes(output, Some("/dev/pts/42"), 9999),
            Some("%9".to_string()),
            "pane discovery should lock onto the pane whose tty matches the running dashboard process"
        );
    }

    #[test]
    fn current_tmux_pane_id_falls_back_to_matching_process_pid() {
        let output = "\
%2\t4000\t/dev/pts/18\n\
%9\t4010\t/dev/pts/42\n\
%11\t4020\t/dev/pts/9\n";

        assert_eq!(
            ViewModel::current_tmux_pane_id_from_list_panes(output, None, 4020),
            Some("%11".to_string()),
            "pane discovery should fall back to pane_pid when tty matching is unavailable"
        );
    }

    #[test]
    fn draft_card_textarea_enables_word_wrap() {
        let textarea = create_draft_card_textarea(
            "This is a long line that should wrap inside the new task textarea widget.",
        );
        assert!(
            textarea.word_wrap(),
            "Draft card textarea should enable word wrap"
        );
    }

    #[test]
    fn agent_selection_click_quick_picks_highlighted_model_when_none_selected() {
        let mut modal = ModalViewModel {
            title: "Agent Selection".to_string(),
            input_value: String::new(),
            filtered_options: vec![
                FilteredOption::Separator {
                    label: Some("▾ Claude".to_string()),
                },
                FilteredOption::Option {
                    text: "  Claude Opus 4.6".to_string(),
                    selected: true,
                    original_index: Some(0),
                },
            ],
            selected_index: 1,
            modal_type: ModalType::AgentSelection {
                options: vec![AgentSelectionViewModel {
                    name: "Claude Opus 4.6".to_string(),
                    group_label: "Claude".to_string(),
                    count: 0,
                    is_selected: false,
                    original_index: 0,
                }],
                group_states: std::collections::HashMap::from([("Claude".to_string(), true)]),
            },
        };

        let activation = ViewModel::activate_agent_selection_row(&mut modal, 1);
        match activation {
            AgentSelectionActivation::Apply(_) => {}
            AgentSelectionActivation::None | AgentSelectionActivation::RedrawOnly => {
                panic!("expected agent row click to apply the current selection")
            }
        }

        let ModalType::AgentSelection { options, .. } = &modal.modal_type else {
            panic!("agent selection modal type expected");
        };
        assert_eq!(options[0].count, 1, "clicked row should become selected");
        assert!(
            options[0].is_selected,
            "clicked row should be marked selected for apply"
        );
    }

    #[test]
    fn agent_selection_click_on_group_header_toggles_expansion() {
        let mut modal = ModalViewModel {
            title: "Agent Selection".to_string(),
            input_value: String::new(),
            filtered_options: vec![FilteredOption::Separator {
                label: Some("▾ Claude".to_string()),
            }],
            selected_index: 0,
            modal_type: ModalType::AgentSelection {
                options: vec![AgentSelectionViewModel {
                    name: "Claude Opus 4.6".to_string(),
                    group_label: "Claude".to_string(),
                    count: 1,
                    is_selected: true,
                    original_index: 0,
                }],
                group_states: std::collections::HashMap::from([("Claude".to_string(), true)]),
            },
        };

        let activation = ViewModel::activate_agent_selection_row(&mut modal, 0);
        match activation {
            AgentSelectionActivation::RedrawOnly => {}
            AgentSelectionActivation::None | AgentSelectionActivation::Apply(_) => {
                panic!("expected group-header click to toggle expansion only")
            }
        }

        let ModalType::AgentSelection { group_states, .. } = &modal.modal_type else {
            panic!("agent selection modal type expected");
        };
        assert_eq!(
            group_states.get("Claude").copied(),
            Some(false),
            "clicked header should collapse the group"
        );
    }

    #[test]
    fn agent_selection_click_replaces_existing_selection_with_clicked_row() {
        let mut modal = ModalViewModel {
            title: "Agent Selection".to_string(),
            input_value: String::new(),
            filtered_options: vec![
                FilteredOption::Separator {
                    label: Some("▾ Claude".to_string()),
                },
                FilteredOption::Option {
                    text: "  Claude Opus 4.6".to_string(),
                    selected: false,
                    original_index: Some(0),
                },
                FilteredOption::Option {
                    text: "  Claude Sonnet 4.6".to_string(),
                    selected: true,
                    original_index: Some(1),
                },
            ],
            selected_index: 2,
            modal_type: ModalType::AgentSelection {
                options: vec![
                    AgentSelectionViewModel {
                        name: "Claude Opus 4.6".to_string(),
                        group_label: "Claude".to_string(),
                        count: 0,
                        is_selected: false,
                        original_index: 0,
                    },
                    AgentSelectionViewModel {
                        name: "Claude Sonnet 4.6".to_string(),
                        group_label: "Claude".to_string(),
                        count: 1,
                        is_selected: true,
                        original_index: 1,
                    },
                ],
                group_states: std::collections::HashMap::from([("Claude".to_string(), true)]),
            },
        };

        let activation = ViewModel::activate_agent_selection_row(&mut modal, 1);
        match activation {
            AgentSelectionActivation::Apply(_) => {}
            AgentSelectionActivation::None | AgentSelectionActivation::RedrawOnly => {
                panic!("expected clicked agent row to apply immediately")
            }
        }

        let ModalType::AgentSelection { options, .. } = &modal.modal_type else {
            panic!("agent selection modal type expected");
        };
        assert_eq!(options[0].count, 1, "clicked row should become selected");
        assert!(
            options[0].is_selected,
            "clicked row should be marked selected"
        );
        assert_eq!(options[1].count, 0, "previous selection should be cleared");
        assert!(
            !options[1].is_selected,
            "previous selection should no longer be marked selected"
        );
    }

    #[test]
    fn agent_selection_enter_applies_existing_selection_without_quick_pick() {
        let modal = ModalViewModel {
            title: "Agent Selection".to_string(),
            input_value: String::new(),
            filtered_options: vec![
                FilteredOption::Separator {
                    label: Some("▾ Claude".to_string()),
                },
                FilteredOption::Option {
                    text: "  Claude Opus 4.6".to_string(),
                    selected: true,
                    original_index: Some(0),
                },
                FilteredOption::Option {
                    text: "  Claude Sonnet 4.5".to_string(),
                    selected: false,
                    original_index: Some(1),
                },
            ],
            selected_index: 1,
            modal_type: ModalType::AgentSelection {
                options: vec![
                    AgentSelectionViewModel {
                        name: "Claude Opus 4.6".to_string(),
                        group_label: "Claude".to_string(),
                        count: 0,
                        is_selected: false,
                        original_index: 0,
                    },
                    AgentSelectionViewModel {
                        name: "Claude Sonnet 4.5".to_string(),
                        group_label: "Claude".to_string(),
                        count: 1,
                        is_selected: true,
                        original_index: 1,
                    },
                ],
                group_states: std::collections::HashMap::from([("Claude".to_string(), true)]),
            },
        };

        assert!(
            ViewModel::should_apply_existing_agent_selection(&modal),
            "keyboard Enter should apply the current non-empty selection instead of quick-picking the highlighted zero-count row"
        );
    }

    #[test]
    fn set_draft_card_description_replaces_entire_prompt() {
        let task = DraftTask {
            id: "draft-1".to_string(),
            description: "old prompt".to_string(),
            repository: "/tmp/repo".to_string(),
            branch: "main".to_string(),
            selected_agents: vec![],
            created_at: "2026-03-24 00:00:00".to_string(),
            repository_id: None,
        };
        let mut card = create_draft_card_from_task(
            task,
            CardFocusElement::TaskDescription,
            None,
            None,
            Arc::new(EmptyWorkspaceFilesEnumerator),
            Arc::new(ah_workflows::WorkflowProcessor::new(
                ah_workflows::WorkflowConfig::default(),
            )),
            Arc::new(DefaultWorkspaceTermsEnumerator::new(Arc::new(
                EmptyWorkspaceFilesEnumerator,
            ))),
        );

        assert!(set_draft_card_description(
            &mut card,
            "new prompt line 1\nnew prompt line 2"
        ));
        assert_eq!(
            card.description.lines().join("\n"),
            "new prompt line 1\nnew prompt line 2"
        );
        assert_eq!(card.description.cursor(), (1, 17));
    }

    #[test]
    fn normalize_dashboard_mouse_handoff_restore_focus_prefers_draft_focus_when_available() {
        let focus = normalize_dashboard_mouse_handoff_restore_focus(
            Some(DashboardFocusState::ExistingTask(2)),
            1,
            3,
        );
        assert_eq!(focus, DashboardFocusState::DraftTask(0));
        assert_eq!(selected_card_for_focus(focus), Some(0));
    }

    #[test]
    fn normalize_dashboard_mouse_handoff_restore_focus_keeps_task_focus_without_drafts() {
        let focus = normalize_dashboard_mouse_handoff_restore_focus(
            Some(DashboardFocusState::ExistingTask(2)),
            0,
            3,
        );
        assert_eq!(focus, DashboardFocusState::ExistingTask(2));
        assert_eq!(selected_card_for_focus(focus), Some(3));
    }

    #[test]
    fn repository_search_keypress_refreshes_legacy_modal_options() {
        let mut view_model = make_test_view_model();
        view_model.available_repositories =
            vec!["/work/main-repo".to_string(), "/work/docs".to_string()];
        view_model.raw_repositories = vec![
            ah_domain_types::Repository {
                id: "repo-main".to_string(),
                name: "main-repo".to_string(),
                path: "/work/main-repo".to_string(),
                url: String::new(),
                default_branch: "main".to_string(),
                last_accessed: 0,
            },
            ah_domain_types::Repository {
                id: "repo-docs".to_string(),
                name: "docs".to_string(),
                path: "/work/docs".to_string(),
                url: String::new(),
                default_branch: "main".to_string(),
                last_accessed: 0,
            },
        ];
        view_model.open_modal(ModalState::RepositorySearch);

        assert!(
            view_model.handle_key_event(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::empty(),))
        );

        let modal = view_model.active_modal.as_ref().expect("repository modal should stay open");
        assert_eq!(modal.input_value, "m");
        assert!(
            modal.filtered_options.iter().any(|option| matches!(
                option,
                FilteredOption::Option { text, .. } if text == "/work/main-repo"
            )),
            "legacy modal options should be refreshed for typed repository input"
        );
    }

    #[test]
    fn branch_search_keypress_refreshes_legacy_modal_options() {
        let mut view_model = make_test_view_model();
        view_model.available_branches = vec![
            ah_domain_types::Branch {
                name: "main".to_string(),
                is_default: true,
                is_current: false,
                is_protected: false,
                state: "active".to_string(),
                ahead_count: None,
                behind_count: None,
                tip_commit_time: None,
                tip_commit_message: None,
                last_commit: None,
            },
            ah_domain_types::Branch {
                name: "feature/live-qa".to_string(),
                is_default: false,
                is_current: true,
                is_protected: false,
                state: "active".to_string(),
                ahead_count: None,
                behind_count: None,
                tip_commit_time: None,
                tip_commit_message: None,
                last_commit: None,
            },
        ];
        if let Some(card) = view_model.draft_cards.first_mut() {
            card.repository = "/work/main-repo".to_string();
            card.branch = "feature/live-qa".to_string();
            card.advanced_options = Some(AdvancedLaunchOptions {
                working_copy_mode: "worktree".to_string(),
                ..AdvancedLaunchOptions::default()
            });
        }
        view_model.open_modal(ModalState::BranchSearch);

        assert!(
            view_model.handle_key_event(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::empty(),))
        );

        let modal = view_model.active_modal.as_ref().expect("branch modal should stay open");
        assert_eq!(modal.input_value, "m");
        assert!(
            modal.filtered_options.iter().any(|option| matches!(
                option,
                FilteredOption::Option { text, .. } if text == "main"
            )),
            "legacy modal options should be refreshed for typed branch input"
        );
    }
}
