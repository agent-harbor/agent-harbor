// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task Entry ViewModel - for draft/editable task cards

use super::{BranchIcon, BranchState, ButtonViewModel, DraftSaveState};

/// Submission state for the instructions card.
///
/// This state machine tracks the lifecycle of a task submission:
/// 1. **Idle**: Normal input state - user can type instructions
/// 2. **Submitting**: Spinner shown, input disabled while waiting for server
/// 3. **Unconfirmed**: Optimistic UI - submission sent but not yet acknowledged
/// 4. **Confirmed**: Server has acknowledged the submission
///
/// The state transitions are:
/// - Idle -> Submitting (user presses Enter/GO)
/// - Submitting -> Unconfirmed (optimistic card created)
/// - Unconfirmed -> Confirmed (server sends UserInput event)
/// - Confirmed -> Idle (ready for next instruction)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubmissionState {
    /// Normal input state - user can type instructions
    #[default]
    Idle,
    /// Spinner shown, input disabled while waiting for server acknowledgment
    Submitting,
    /// Optimistic UI - submission sent but not yet acknowledged by server
    Unconfirmed,
    /// Server has acknowledged the submission
    Confirmed,
}

impl SubmissionState {
    /// Returns true if the input should be disabled in this state
    pub fn is_input_disabled(&self) -> bool {
        matches!(self, SubmissionState::Submitting)
    }

    /// Returns true if a spinner should be shown in this state
    pub fn should_show_spinner(&self) -> bool {
        matches!(
            self,
            SubmissionState::Submitting | SubmissionState::Unconfirmed
        )
    }
}

/// Result of handling a keyboard operation in TaskEntryViewModel
#[derive(Debug, PartialEq, Eq)]
pub enum KeyboardOperationResult {
    /// The operation was handled normally, continue processing
    Handled,
    /// The operation was not handled, pass to next handler
    NotHandled,
    /// The operation should bubble up to a parent input state
    Bubble {
        /// The keyboard operation that should be bubbled
        operation: KeyboardOperation,
    },
    /// A task was launched and the draft card should be cleaned up
    TaskLaunched {
        /// How to split the view
        split_mode: SplitMode,
        /// Whether to switch multiplexer focus to the new task
        focus: bool,
        /// Starting point for the task (defaults to RepositoryBranch if None)
        starting_point: Option<ah_core::task_manager::StartingPoint>,
        /// Working copy mode for the task (defaults to InPlace if None)
        working_copy_mode: Option<ah_core::WorkingCopyMode>,
    },
}
use crate::settings::KeyboardOperation;
use ah_core::SplitMode;
use ah_domain_types::AgentChoice;
use ratatui::crossterm::event::{KeyEvent, KeyModifiers};
use std::sync::Arc;

/// Minimum number of textarea lines shown for task entry cards.
pub const MIN_TEXTAREA_VISIBLE_LINES: usize = 5;
/// Height of the top border with floating title box in the task entry layout.
pub const TASK_ENTRY_TOP_BORDER_HEIGHT: u16 = 3;
/// Height of the three-line floating action bar stack.
pub const TASK_ENTRY_BOTTOM_STACK_HEIGHT: u16 = 3;

// Minor mode for draft task text area editing (full text editing capabilities)
// Note: OpenRepositorySwitcher and OpenBranchSwitcher are included here to allow Ctrl+R
// and Ctrl+Shift+B to work from text editing context.
pub static DRAFT_TEXT_EDITING_MODE: crate::view_model::input::InputMinorMode =
    crate::view_model::input::InputMinorMode::new(&[
        // Global shortcuts must be included to work from text editing context
        KeyboardOperation::OpenRepositorySwitcher,
        KeyboardOperation::OpenBranchSwitcher,
        KeyboardOperation::MoveToBeginningOfLine,
        KeyboardOperation::MoveToEndOfLine,
        KeyboardOperation::MoveForwardOneCharacter,
        KeyboardOperation::MoveBackwardOneCharacter,
        KeyboardOperation::MoveForwardOneWord,
        KeyboardOperation::MoveBackwardOneWord,
        KeyboardOperation::DeleteWordForward,
        KeyboardOperation::DeleteWordBackward,
        KeyboardOperation::MoveToPreviousLine,
        KeyboardOperation::MoveToNextLine,
        KeyboardOperation::DeleteCharacterBackward,
        KeyboardOperation::DuplicateLineSelection,
        KeyboardOperation::DeleteCharacterForward,
        KeyboardOperation::OpenNewLine,
        KeyboardOperation::Cut,
        KeyboardOperation::Copy,
        KeyboardOperation::Paste,
        KeyboardOperation::Undo,
        KeyboardOperation::Redo,
        KeyboardOperation::DeleteToEndOfLine,
        KeyboardOperation::DeleteToBeginningOfLine,
        KeyboardOperation::ToggleInsertMode,
        KeyboardOperation::SelectAll,
        KeyboardOperation::MoveToBeginningOfSentence,
        KeyboardOperation::MoveToEndOfSentence,
        KeyboardOperation::MoveToBeginningOfDocument,
        KeyboardOperation::MoveToEndOfDocument,
        KeyboardOperation::MoveToBeginningOfParagraph,
        KeyboardOperation::MoveToEndOfParagraph,
        KeyboardOperation::SelectWordUnderCursor,
        KeyboardOperation::SetMark,
        KeyboardOperation::ScrollDownOneScreen,
        KeyboardOperation::ScrollUpOneScreen,
        KeyboardOperation::RecenterScreenOnCursor,
        KeyboardOperation::ToggleComment,
        KeyboardOperation::MoveLineUp,
        KeyboardOperation::MoveLineDown,
        KeyboardOperation::IndentRegion,
        KeyboardOperation::DedentRegion,
        KeyboardOperation::UppercaseWord,
        KeyboardOperation::LowercaseWord,
        KeyboardOperation::CapitalizeWord,
        KeyboardOperation::JoinLines,
        KeyboardOperation::Bold,
        KeyboardOperation::Italic,
        KeyboardOperation::Underline,
        KeyboardOperation::CycleThroughClipboard,
        KeyboardOperation::TransposeCharacters,
        KeyboardOperation::TransposeWords,
        KeyboardOperation::IncrementalSearchForward,
        KeyboardOperation::IncrementalSearchBackward,
        KeyboardOperation::FindNext,
        KeyboardOperation::FindPrevious,
        KeyboardOperation::IndentOrComplete,
        KeyboardOperation::ShowLaunchOptions,
        KeyboardOperation::LaunchAndFocus,
        KeyboardOperation::LaunchInSplitView,
        KeyboardOperation::LaunchInSplitViewAndFocus,
        KeyboardOperation::LaunchInHorizontalSplit,
        KeyboardOperation::LaunchInVerticalSplit,
    ]);

/// Focus elements within a draft card
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardFocusElement {
    TaskDescription,
    ArenaModeButton,
    RepositorySelector,
    BranchSelector,
    ModelSelector,
    ArenaOpponentModelSelector,
    GoButton,
    AdvancedOptionsButton,
}

/// Trait for managing autocomplete functionality and card interactions in the task entry.
/// This allows the task entry to interact with autocomplete and the broader UI without
/// knowing the specific implementation details.
pub trait AutocompleteManager {
    /// Show autocomplete suggestions with the given prefix.
    fn show(&mut self, prefix: &str);

    /// Hide the autocomplete suggestions.
    fn hide(&mut self);

    /// Called after textarea content changes to update autocomplete state.
    fn after_textarea_change(&mut self, textarea: &tui_textarea::TextArea);

    /// Set the needs_redraw flag
    fn set_needs_redraw(&mut self);
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskEntryControlsViewModel {
    pub repository_button: ButtonViewModel,
    pub branch_button: ButtonViewModel,
    pub model_button: ButtonViewModel,
    pub go_button: ButtonViewModel,
}

/// ViewModel for draft/editable task entries
#[derive(Clone)] // Debug and PartialEq removed due to TextArea
pub struct TaskEntryViewModel {
    pub id: String,                        // Unique identifier for the task entry
    pub repository: String,                // Repository name/path (display text)
    pub branch: String,                    // Branch name
    pub selected_agents: Vec<AgentChoice>, // Selected agents
    /// When enabled, launching this draft runs in "arena mode" (two agents side-by-side).
    pub arena_mode_enabled: bool,
    /// Whether arena mode is currently available for this draft.
    /// This is computed by the ViewModel based on connected/available agents.
    pub arena_mode_available: bool,
    /// Auto-selected opponent agent for arena mode (different subscription/provider).
    pub arena_opponent: Option<AgentChoice>,
    pub created_at: String, // Creation timestamp
    pub height: u16,
    pub controls: TaskEntryControlsViewModel,
    pub save_state: DraftSaveState,
    pub description: tui_textarea::TextArea<'static>, // TextArea stores content, cursor, and placeholder
    pub focus_element: CardFocusElement,              // Current focus within this card
    pub auto_save_timer: Option<std::time::Instant>,  // Timer for auto-save functionality
    pub dirty_generation: u64,                        // Monotonically increasing edit generation
    pub last_saved_generation: u64,                   // Last generation that completed a save
    pub pending_save_request_id: Option<u64>,         // Request id for in-flight save, if any
    pub pending_save_invalidated: bool, // Indicates content changed since request started

    // Advanced launch options configured via the Advanced Options modal
    // When None, default options will be used when launching
    pub advanced_options: Option<crate::view_model::agents_selector_model::AdvancedLaunchOptions>,

    // Optional enumerators (None for agent record/replay scenarios)
    pub repositories_enumerator: Option<Arc<dyn ah_core::RepositoriesEnumerator>>,
    pub branches_enumerator: Option<Arc<dyn ah_core::BranchesEnumerator>>,

    // Autocomplete system
    pub autocomplete: crate::view_model::autocomplete::InlineAutocomplete,

    // Submission state for optimistic UI updates
    // Tracks the lifecycle: Idle -> Submitting -> Unconfirmed -> Confirmed -> Idle
    pub submission_state: SubmissionState,

    // Whether an agent is currently processing (running tools, generating response, etc.)
    // When true, the GO button should be replaced with STOP button
    pub is_agent_processing: bool,
    /// Repository ID linking to the repository catalog.
    /// This enables proper tracking of which cataloged repository a draft belongs to.
    /// If None, the draft was created before multi-repository support or the repository
    /// was removed from the catalog.
    pub repository_id: Option<String>,

    /// True if `repository_id` references a catalog entry that no longer exists.
    /// The UI should show a warning indicator when this is true to inform the user
    /// that the linked repository has been deleted from the catalog.
    pub repository_catalog_missing: bool,

    // Branch enhancement metadata for display (Phase 4.5.7)
    /// Icon indicating the state of the current branch (* current, ○ active, etc.)
    pub branch_icon: BranchIcon,

    /// Current lifecycle state of the branch (Active, Merged, Stale, Unknown)
    pub branch_state: BranchState,

    /// Ahead/behind counts relative to upstream (e.g., "+3 -2" or "+5" or "-1")
    /// None if no upstream is configured or tracking info unavailable
    pub branch_ahead_behind: Option<String>,

    /// True if the working tree has uncommitted changes
    pub working_tree_dirty: bool,

    /// True if the branch no longer exists in the repository
    /// (e.g., was deleted externally after being selected for this draft)
    pub branch_missing: bool,
}

impl TaskEntryViewModel {
    fn update_selection_for_motion(&mut self, shift_pressed: bool, needs_redraw: &mut bool) {
        if shift_pressed {
            if self.description.selection_range().is_none() {
                self.description.start_selection();
                *needs_redraw = true;
            }
        } else if self.description.selection_range().is_some() {
            self.description.cancel_selection();
            *needs_redraw = true;
        }
    }

    pub fn on_content_changed(&mut self) {
        self.dirty_generation = self.dirty_generation.wrapping_add(1);
        self.save_state = DraftSaveState::Unsaved;
        self.auto_save_timer = Some(std::time::Instant::now());
        self.pending_save_invalidated = self.pending_save_request_id.is_some();
    }

    /// Clear the task entry content, resetting it to an empty state.
    pub fn clear(&mut self) {
        self.description = tui_textarea::TextArea::default();
        self.on_content_changed();
    }

    /// Begin submitting the current instructions.
    ///
    /// Transitions from Idle to Submitting state, disabling input and showing spinner.
    pub fn begin_submission(&mut self) {
        self.submission_state = SubmissionState::Submitting;
    }

    /// Mark the submission as sent but not yet confirmed by server.
    ///
    /// Transitions from Submitting to Unconfirmed state.
    /// The spinner continues to show while waiting for server acknowledgment.
    pub fn mark_unconfirmed(&mut self) {
        self.submission_state = SubmissionState::Unconfirmed;
    }

    /// Mark the submission as confirmed by server.
    ///
    /// Transitions from Unconfirmed to Confirmed state.
    /// The spinner is removed and the card shows confirmed state.
    pub fn mark_confirmed(&mut self) {
        self.submission_state = SubmissionState::Confirmed;
    }

    /// Reset the submission state to idle, ready for next instruction.
    ///
    /// Called when the turn is complete and user can submit new instructions.
    pub fn reset_submission_state(&mut self) {
        self.submission_state = SubmissionState::Idle;
    }

    /// Set whether an agent is currently processing.
    ///
    /// When true, the GO button is replaced with STOP button.
    /// When false, the GO button is shown.
    pub fn set_agent_processing(&mut self, processing: bool) {
        self.is_agent_processing = processing;
    }

    /// Returns whether the GO button should be shown (vs STOP button).
    ///
    /// GO is shown when agent is not processing.
    /// STOP is shown when agent is processing.
    pub fn should_show_go_button(&self) -> bool {
        !self.is_agent_processing
    }

    /// Returns whether the STOP button should be shown (vs GO button).
    ///
    /// STOP is shown when agent is processing.
    /// GO is shown when agent is not processing.
    pub fn should_show_stop_button(&self) -> bool {
        self.is_agent_processing
    }

    /// Returns whether input should be disabled based on current submission state.
    pub fn is_input_disabled(&self) -> bool {
        self.submission_state.is_input_disabled()
    }

    /// Returns whether a spinner should be shown based on current submission state.
    pub fn should_show_spinner(&self) -> bool {
        self.submission_state.should_show_spinner()
    }

    /// Compute the height of the input textarea area
    pub fn input_height(&self) -> u16 {
        self.description.lines().len().max(MIN_TEXTAREA_VISIBLE_LINES) as u16
    }

    /// Compute the rendered height of this task entry card
    pub fn full_height(&self) -> u16 {
        Self::full_height_for_lines(self.description.lines().len())
    }

    /// Compute the rendered height given a number of textarea lines.
    pub fn full_height_for_lines(line_count: usize) -> u16 {
        let input_height = (line_count.max(MIN_TEXTAREA_VISIBLE_LINES)) as u16;
        TASK_ENTRY_TOP_BORDER_HEIGHT + input_height + TASK_ENTRY_BOTTOM_STACK_HEIGHT
    }

    /// Parse the working copy mode from advanced options
    fn parse_working_copy_mode(&self) -> Option<ah_core::WorkingCopyMode> {
        self.advanced_options.as_ref().and_then(|opts| {
            match opts.working_copy_mode.as_str() {
                "auto" => Some(ah_core::WorkingCopyMode::Auto),
                "cow-overlay" => Some(ah_core::WorkingCopyMode::CowOverlay),
                "worktree" => Some(ah_core::WorkingCopyMode::Worktree),
                "in-place" => Some(ah_core::WorkingCopyMode::InPlace),
                _ => None, // Default to None if unrecognized
            }
        })
    }

    /// Handle a keyboard operation on the task entry's description textarea
    pub fn handle_keyboard_operation(
        &mut self,
        operation: KeyboardOperation,
        key: &KeyEvent,
        needs_redraw: &mut bool,
    ) -> KeyboardOperationResult {
        // Handle button activation when buttons are focused
        if matches!(operation, KeyboardOperation::ActivateCurrentItem) {
            match self.focus_element {
                CardFocusElement::RepositorySelector => {
                    // This should be handled at the dashboard level by opening the repository modal
                    return KeyboardOperationResult::NotHandled;
                }
                CardFocusElement::BranchSelector => {
                    // This should be handled at the dashboard level by opening the branch modal
                    return KeyboardOperationResult::NotHandled;
                }
                CardFocusElement::ModelSelector => {
                    // This should be handled at the dashboard level by opening the model modal
                    return KeyboardOperationResult::NotHandled;
                }
                CardFocusElement::ArenaOpponentModelSelector => {
                    // This should be handled at the dashboard level by opening the model modal
                    return KeyboardOperationResult::NotHandled;
                }
                CardFocusElement::ArenaModeButton => {
                    // This should be handled at the dashboard level (requires access to available agents).
                    return KeyboardOperationResult::NotHandled;
                }
                CardFocusElement::GoButton => {
                    // Launch the task - this should bubble up to dashboard level
                    return KeyboardOperationResult::Bubble {
                        operation: KeyboardOperation::ActivateCurrentItem,
                    };
                }
                CardFocusElement::AdvancedOptionsButton => {
                    // Open advanced launch options - this should bubble up to dashboard level
                    return KeyboardOperationResult::Bubble {
                        operation: KeyboardOperation::ActivateCurrentItem,
                    };
                }
                CardFocusElement::TaskDescription => {
                    // Enter in textarea launches the task
                    return KeyboardOperationResult::Bubble {
                        operation: KeyboardOperation::ActivateCurrentItem,
                    };
                }
            }
        }

        // Only handle text editing operations when focused on the task description
        if self.focus_element != CardFocusElement::TaskDescription {
            return KeyboardOperationResult::NotHandled;
        }

        match operation {
            KeyboardOperation::MoveToBeginningOfLine => {
                // Home key: move cursor to beginning of line in text area
                use tui_textarea::CursorMove;
                let before = self.description.cursor();

                // Handle shift+home selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                if shift_pressed {
                    // Start selection if not already active
                    if self.description.selection_range().is_none() {
                        self.description.start_selection();
                    }
                } else {
                    // Clear any existing selection when moving without shift
                    if self.description.selection_range().is_some() {
                        self.description.cancel_selection();
                    }
                }

                self.description.move_cursor(CursorMove::Head);
                if self.description.cursor() != before {
                    self.autocomplete.suppress_ghost_until_input(needs_redraw);
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveToEndOfLine => {
                // End key: move cursor to end of line in text area
                use tui_textarea::CursorMove;
                let before = self.description.cursor();

                // Handle shift+end selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                if shift_pressed {
                    // Start selection if not already active
                    if self.description.selection_range().is_none() {
                        self.description.start_selection();
                    }
                } else {
                    // Clear any existing selection when moving without shift
                    if self.description.selection_range().is_some() {
                        self.description.cancel_selection();
                    }
                }

                self.description.move_cursor(CursorMove::End);
                if self.description.cursor() != before {
                    self.autocomplete.suppress_ghost_until_input(needs_redraw);
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveForwardOneCharacter => {
                // Right arrow: move cursor forward one character in text area
                use tui_textarea::CursorMove;
                let before = self.description.cursor();

                // Handle shift+arrow selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                self.update_selection_for_motion(shift_pressed, needs_redraw);

                self.description.move_cursor(CursorMove::Forward);

                if self.description.cursor() != before {
                    self.autocomplete.suppress_ghost_until_input(needs_redraw);
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                    *needs_redraw = true;
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveBackwardOneCharacter => {
                // Left arrow: move cursor backward one character in text area
                use tui_textarea::CursorMove;
                let before = self.description.cursor();

                // Handle shift+arrow selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                self.update_selection_for_motion(shift_pressed, needs_redraw);

                self.description.move_cursor(CursorMove::Back);

                if self.description.cursor() != before {
                    self.autocomplete.suppress_ghost_until_input(needs_redraw);
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                    *needs_redraw = true;
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveForwardOneWord => {
                // Ctrl+Right: move cursor forward one word in text area
                use tui_textarea::CursorMove;
                let before = self.description.cursor();

                // Handle shift+ctrl+arrow selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                self.update_selection_for_motion(shift_pressed, needs_redraw);

                self.description.move_cursor(CursorMove::WordForward);

                if self.description.cursor() != before {
                    self.autocomplete.suppress_ghost_until_input(needs_redraw);
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveBackwardOneWord => {
                // Ctrl+Left: move cursor backward one word in text area
                use tui_textarea::CursorMove;
                let before = self.description.cursor();

                // Handle shift+ctrl+arrow selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                self.update_selection_for_motion(shift_pressed, needs_redraw);

                self.description.move_cursor(CursorMove::WordBack);

                if self.description.cursor() != before {
                    self.autocomplete.suppress_ghost_until_input(needs_redraw);
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::DeleteWordForward => {
                // Ctrl+Delete: delete word forward
                let before_text = self.description.lines().join("\\n");
                self.description.delete_next_word();
                let after_text = self.description.lines().join("\\n");
                if before_text != after_text {
                    self.on_content_changed();
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::DeleteWordBackward => {
                // Ctrl+Backspace: delete word backward
                let before_text = self.description.lines().join("\\n");
                self.description.delete_word();
                let after_text = self.description.lines().join("\\n");
                if before_text != after_text {
                    self.on_content_changed();
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveToPreviousLine => {
                // Up arrow: move cursor up in the text area
                use tui_textarea::CursorMove;
                let old_cursor = self.description.cursor();

                // Handle shift+arrow selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                self.update_selection_for_motion(shift_pressed, needs_redraw);

                self.description.move_cursor(CursorMove::Up);
                let new_cursor = self.description.cursor();
                if new_cursor != old_cursor {
                    *needs_redraw = true;
                    KeyboardOperationResult::Handled
                } else if old_cursor.0 == 0 {
                    // Already at the first line; if not at column 0, move to start
                    if old_cursor.1 > 0 {
                        // Move to start of the first line
                        self.description.move_cursor(CursorMove::Head);
                        *needs_redraw = true;
                        KeyboardOperationResult::Handled
                    } else {
                        if shift_pressed {
                            return KeyboardOperationResult::Handled;
                        }
                        // Already at column 0 of first line – bubble up
                        KeyboardOperationResult::Bubble {
                            operation: KeyboardOperation::MoveToPreviousLine,
                        }
                    }
                } else {
                    // Fallback: treat as not handled (shouldn't happen)
                    KeyboardOperationResult::NotHandled
                }
            }
            KeyboardOperation::MoveToNextLine => {
                // Down arrow: move cursor down in the text area
                use tui_textarea::CursorMove;
                let old_cursor = self.description.cursor();

                // Handle shift+arrow selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                self.update_selection_for_motion(shift_pressed, needs_redraw);

                // Regression guard: empty draft textareas can expose many blank lines, which
                // traps Down navigation inside the textarea and prevents reaching existing tasks.
                // Treat "all blank" content as navigationally empty so Down can bubble.
                let is_effectively_empty = self
                    .description
                    .lines()
                    .iter()
                    .all(|line| line.trim().is_empty());
                if is_effectively_empty && !shift_pressed {
                    return KeyboardOperationResult::Bubble {
                        operation: KeyboardOperation::MoveToNextLine,
                    };
                }

                self.description.move_cursor(CursorMove::Down);
                let new_cursor = self.description.cursor();
                if new_cursor.0 > old_cursor.0 {
                    *needs_redraw = true;
                    KeyboardOperationResult::Handled
                } else {
                    // We're on the last line; if not at end, move to end
                    let last_line_len = self
                        .description
                        .lines()
                        .last()
                        .map(|line| line.chars().count())
                        .unwrap_or(0);

                    if old_cursor.1 < last_line_len {
                        self.description.move_cursor(CursorMove::End);
                        *needs_redraw = true;
                        KeyboardOperationResult::Handled
                    } else {
                        if shift_pressed {
                            return KeyboardOperationResult::Handled;
                        }
                        KeyboardOperationResult::Bubble {
                            operation: KeyboardOperation::MoveToNextLine,
                        }
                    }
                }
            }
            KeyboardOperation::DeleteCharacterBackward => {
                // Backspace
                let before_text = self.description.lines().join("\\n");
                use ratatui::crossterm::event::{KeyCode, KeyEvent};
                let key_event = KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty());
                self.description.input(key_event);
                let after_text = self.description.lines().join("\\n");
                if before_text != after_text {
                    self.on_content_changed();
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::DeleteCharacterForward => {
                // Delete key
                let before_text = self.description.lines().join("\\n");
                use ratatui::crossterm::event::{KeyCode, KeyEvent};
                let key_event = KeyEvent::new(KeyCode::Delete, KeyModifiers::empty());
                self.description.input(key_event);
                let after_text = self.description.lines().join("\\n");
                if before_text != after_text {
                    self.on_content_changed();
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::OpenNewLine => {
                // Shift+Enter: add newline to description
                use ratatui::crossterm::event::{KeyCode, KeyEvent};
                let key_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
                self.description.input(key_event);
                self.on_content_changed();
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::Cut => {
                // Cut selected text
                let before_text = self.description.lines().join("\\n");
                self.description.cut();
                let after_text = self.description.lines().join("\\n");
                if before_text != after_text {
                    self.on_content_changed();
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::Copy => {
                // Copy selected text
                self.description.copy();
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::Paste => {
                // Paste from clipboard
                let before_text = self.description.lines().join("\\n");
                self.description.paste();
                let after_text = self.description.lines().join("\\n");
                if before_text != after_text {
                    self.on_content_changed();
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::Undo => {
                // Undo last operation
                let before_text = self.description.lines().join("\\n");
                self.description.undo();
                let after_text = self.description.lines().join("\\n");
                if before_text != after_text {
                    self.on_content_changed();
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::Redo => {
                // Redo last operation
                let before_text = self.description.lines().join("\\n");
                self.description.redo();
                let after_text = self.description.lines().join("\\n");
                if before_text != after_text {
                    self.on_content_changed();
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::DeleteToEndOfLine => {
                // Delete from cursor to end of line
                let before_text = self.description.lines().join("\\n");
                self.description.delete_line_by_end();
                let after_text = self.description.lines().join("\\n");
                if before_text != after_text {
                    self.on_content_changed();
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::DeleteToBeginningOfLine => {
                // Delete from cursor to beginning of line
                let before_text = self.description.lines().join("\\n");
                self.description.delete_line_by_head();
                let after_text = self.description.lines().join("\\n");
                if before_text != after_text {
                    self.on_content_changed();
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::ToggleInsertMode => {
                // Toggle between insert and overwrite mode
                self.description.toggle_overwrite();
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::SelectAll => {
                // Select all text
                self.description.select_all();
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveToBeginningOfSentence => {
                // Move to beginning of sentence (approximated as beginning of line)
                use tui_textarea::CursorMove;
                let before = self.description.cursor();

                // Handle shift+sentence selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                if shift_pressed {
                    // Start selection if not already active
                    if self.description.selection_range().is_none() {
                        self.description.start_selection();
                    }
                } else {
                    // Clear any existing selection when moving without shift
                    if self.description.selection_range().is_some() {
                        self.description.cancel_selection();
                    }
                }

                self.description.move_cursor(CursorMove::Head);
                if self.description.cursor() != before {
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveToEndOfSentence => {
                // Move to end of sentence (approximated as end of line)
                use tui_textarea::CursorMove;
                let before = self.description.cursor();

                // Handle shift+sentence selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                if shift_pressed {
                    // Start selection if not already active
                    if self.description.selection_range().is_none() {
                        self.description.start_selection();
                    }
                } else {
                    // Clear any existing selection when moving without shift
                    if self.description.selection_range().is_some() {
                        self.description.cancel_selection();
                    }
                }

                self.description.move_cursor(CursorMove::End);
                if self.description.cursor() != before {
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveToBeginningOfDocument => {
                // Move to beginning of document (first line, first character)
                use tui_textarea::CursorMove;
                let before = self.description.cursor();

                // Handle shift+document selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                if shift_pressed {
                    // Start selection if not already active
                    if self.description.selection_range().is_none() {
                        self.description.start_selection();
                    }
                } else {
                    // Clear any existing selection when moving without shift
                    if self.description.selection_range().is_some() {
                        self.description.cancel_selection();
                    }
                }

                // Move to first line, then to beginning of that line
                let mut prev_cursor = self.description.cursor();
                loop {
                    self.description.move_cursor(CursorMove::Up);
                    let new_cursor = self.description.cursor();
                    if new_cursor == prev_cursor {
                        break; // Can't move further up
                    }
                    prev_cursor = new_cursor;
                }
                self.description.move_cursor(CursorMove::Head);

                if self.description.cursor() != before {
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveToEndOfDocument => {
                // Move to end of document (last line, last character)
                use tui_textarea::CursorMove;
                let before = self.description.cursor();

                // Handle shift+document selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                if shift_pressed {
                    // Start selection if not already active
                    if self.description.selection_range().is_none() {
                        self.description.start_selection();
                    }
                } else {
                    // Clear any existing selection when moving without shift
                    if self.description.selection_range().is_some() {
                        self.description.cancel_selection();
                    }
                }

                // Move to last line, then to end of that line
                let mut prev_cursor = self.description.cursor();
                loop {
                    self.description.move_cursor(CursorMove::Down);
                    let new_cursor = self.description.cursor();
                    if new_cursor == prev_cursor {
                        break; // Can't move further down
                    }
                    prev_cursor = new_cursor;
                }
                self.description.move_cursor(CursorMove::End);

                if self.description.cursor() != before {
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveToBeginningOfParagraph => {
                // Move to beginning of paragraph (approximated as beginning of current line)
                use tui_textarea::CursorMove;
                let before = self.description.cursor();

                // Handle shift+paragraph selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                if shift_pressed {
                    // Start selection if not already active
                    if self.description.selection_range().is_none() {
                        self.description.start_selection();
                    }
                } else {
                    // Clear any existing selection when moving without shift
                    if self.description.selection_range().is_some() {
                        self.description.cancel_selection();
                    }
                }

                self.description.move_cursor(CursorMove::Head);
                if self.description.cursor() != before {
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveToEndOfParagraph => {
                // Move to end of paragraph (approximated as end of current line)
                use tui_textarea::CursorMove;
                let before = self.description.cursor();

                // Handle shift+paragraph selection (CUA style)
                let shift_pressed = key.modifiers.contains(KeyModifiers::SHIFT);
                if shift_pressed {
                    // Start selection if not already active
                    if self.description.selection_range().is_none() {
                        self.description.start_selection();
                    }
                } else {
                    // Clear any existing selection when moving without shift
                    if self.description.selection_range().is_some() {
                        self.description.cancel_selection();
                    }
                }

                self.description.move_cursor(CursorMove::End);
                if self.description.cursor() != before {
                    self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                }
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::SelectWordUnderCursor => {
                // Select word under cursor
                // For now, just select all as a simple approximation
                // A more sophisticated implementation would find word boundaries
                self.description.select_all();
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::SetMark => {
                // Set mark for selection (CUA style selection start)
                self.description.start_selection();
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::ScrollDownOneScreen => {
                // Scroll viewport down one screen (PageDown)
                use tui_textarea::Scrolling;
                self.description.scroll(Scrolling::PageDown);
                *needs_redraw = true;
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::ScrollUpOneScreen => {
                // Scroll viewport up one screen (PageUp)
                use tui_textarea::Scrolling;
                self.description.scroll(Scrolling::PageUp);
                *needs_redraw = true;
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::RecenterScreenOnCursor => {
                // Recenter cursor in middle of screen (Ctrl+L)
                // Get current cursor line and viewport height
                let cursor = self.description.cursor();
                let _lines = self.description.lines();
                let viewport_height = self.description.viewport_origin().1 as usize; // Approximation

                // Calculate target top line to center cursor
                let target_top = cursor.0.saturating_sub(viewport_height / 2);

                // Scroll to center cursor
                self.description.scroll((target_top as i16, 0));
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::DuplicateLineSelection => {
                // Duplicate line/selection (Ctrl+Shift+D / Cmd+Shift+D) - copy and paste below
                let cursor_row = self.description.cursor().0;
                let lines = self.description.lines();

                if cursor_row < lines.len() {
                    let current_line = lines[cursor_row].clone();

                    // Move to end of current line and insert newline + duplicated content
                    self.description.move_cursor(tui_textarea::CursorMove::End);
                    self.description.insert_char('\n');
                    self.description.insert_str(&current_line);
                }

                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::ToggleComment => {
                // Toggle comment (Ctrl+/) - add/remove comment markers from lines
                let lines = self.description.lines();
                let cursor_row = self.description.cursor().0;
                let _cursor_col = self.description.cursor().1;

                // Determine lines to comment/uncomment
                let (_start_line, _end_line) =
                    if let Some(range) = self.description.selection_range() {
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
                            line.strip_prefix(comment_marker).unwrap_or(line).to_string()
                        } else {
                            line.clone()
                        };
                        lines_to_modify.push(modified_line);
                    }
                }

                // Replace the lines in textarea
                // This is a simplified approach - in practice you'd need to handle this more carefully
                // For now, we'll just implement a basic version
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled // Placeholder - full implementation would modify textarea content
            }
            KeyboardOperation::MoveLineUp => {
                // Move line up (Alt+↑) - cut and reinsert above previous line
                let cursor_row = self.description.cursor().0;
                let _lines = self.description.lines();

                // Can't move first line up
                if cursor_row == 0 {
                    return KeyboardOperationResult::NotHandled;
                }

                // Select current line (simplified - would need proper line selection)
                self.description.move_cursor(tui_textarea::CursorMove::Head);
                self.description.start_selection();
                self.description.move_cursor(tui_textarea::CursorMove::End);
                // Note: This doesn't include the newline - simplified implementation

                // Cut the line
                self.description.cut();

                // Move cursor up to previous line
                self.description.move_cursor(tui_textarea::CursorMove::Up);
                self.description.move_cursor(tui_textarea::CursorMove::Head);

                // Paste above the current line
                self.description.paste();

                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::MoveLineDown => {
                // Move line down (Alt+↓) - cut and reinsert below next line
                let cursor_row = self.description.cursor().0;
                let lines = self.description.lines();

                // Can't move last line down
                if cursor_row >= lines.len().saturating_sub(1) {
                    return KeyboardOperationResult::NotHandled;
                }

                // Select current line (simplified)
                self.description.move_cursor(tui_textarea::CursorMove::Head);
                self.description.start_selection();
                self.description.move_cursor(tui_textarea::CursorMove::End);

                // Cut the line
                self.description.cut();

                // Move cursor down to next line
                self.description.move_cursor(tui_textarea::CursorMove::Down);
                self.description.move_cursor(tui_textarea::CursorMove::End);

                // Insert newline and paste
                self.description.insert_newline();
                self.description.paste();

                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::IndentRegion => {
                // Indent region (Ctrl+]) - insert spaces at start of selected lines
                // Get selection range or current line
                let (_start_line, _end_line) =
                    if let Some(range) = self.description.selection_range() {
                        (range.0.0, range.1.0)
                    } else {
                        let cursor_row = self.description.cursor().0;
                        (cursor_row, cursor_row)
                    };

                // Insert 4 spaces (or tab) at start of each line
                // This is simplified - full implementation would need to modify textarea content directly
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled // Placeholder
            }
            KeyboardOperation::DedentRegion => {
                // Dedent region (Ctrl+[) - remove spaces from start of selected lines
                // Get selection range or current line
                let (_start_line, _end_line) =
                    if let Some(range) = self.description.selection_range() {
                        (range.0.0, range.1.0)
                    } else {
                        let cursor_row = self.description.cursor().0;
                        (cursor_row, cursor_row)
                    };

                // Remove up to 4 spaces from start of each line
                // This is simplified - full implementation would need to modify textarea content directly
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled // Placeholder
            }
            KeyboardOperation::UppercaseWord => {
                // Uppercase word (Alt+U) - transform word at/after cursor to uppercase
                // Get current line and cursor position
                let lines = self.description.lines();
                let (cursor_row, cursor_col) = self.description.cursor();

                if cursor_row < lines.len() {
                    let current_line = &lines[cursor_row];
                    let chars: Vec<char> = current_line.chars().collect();

                    if cursor_col < chars.len() {
                        // Find word boundaries around cursor
                        let mut word_start = cursor_col;
                        let mut word_end = cursor_col;

                        // Find start of word (move left until non-alphanumeric)
                        while word_start > 0 && chars[word_start - 1].is_alphanumeric() {
                            word_start -= 1;
                        }

                        // Find end of word (move right until non-alphanumeric)
                        while word_end < chars.len() && chars[word_end].is_alphanumeric() {
                            word_end += 1;
                        }

                        if word_start < word_end {
                            // Extract and uppercase the word
                            let word: String = chars[word_start..word_end].iter().collect();
                            let uppercased = word.to_uppercase();

                            // Replace the word in the line
                            let mut new_line = String::new();
                            new_line.extend(&chars[0..word_start]);
                            new_line.push_str(&uppercased);
                            new_line.extend(&chars[word_end..]);

                            // Replace the entire line
                            let mut all_lines: Vec<String> = lines.to_vec();
                            all_lines[cursor_row] = new_line;
                            self.description = tui_textarea::TextArea::new(all_lines);
                            self.description.disable_cursor_rendering();

                            // Restore cursor position (after the uppercased word)
                            let new_cursor_col = word_start + uppercased.chars().count();
                            self.description.move_cursor(tui_textarea::CursorMove::Jump(
                                cursor_row as u16,
                                new_cursor_col as u16,
                            ));
                        }
                    }
                }

                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::LowercaseWord => {
                // Lowercase word (Alt+L) - transform word at/after cursor to lowercase
                // Get current line and cursor position
                let lines = self.description.lines();
                let (cursor_row, cursor_col) = self.description.cursor();

                if cursor_row < lines.len() {
                    let current_line = &lines[cursor_row];
                    let chars: Vec<char> = current_line.chars().collect();

                    if cursor_col < chars.len() {
                        // Find word boundaries around cursor
                        let mut word_start = cursor_col;
                        let mut word_end = cursor_col;

                        // Find start of word (move left until non-alphanumeric)
                        while word_start > 0 && chars[word_start - 1].is_alphanumeric() {
                            word_start -= 1;
                        }

                        // Find end of word (move right until non-alphanumeric)
                        while word_end < chars.len() && chars[word_end].is_alphanumeric() {
                            word_end += 1;
                        }

                        if word_start < word_end {
                            // Extract and lowercase the word
                            let word: String = chars[word_start..word_end].iter().collect();
                            let lowercased = word.to_lowercase();

                            // Replace the word in the line
                            let mut new_line = String::new();
                            new_line.extend(&chars[0..word_start]);
                            new_line.push_str(&lowercased);
                            new_line.extend(&chars[word_end..]);

                            // Replace the entire line
                            let mut all_lines: Vec<String> = lines.to_vec();
                            all_lines[cursor_row] = new_line;
                            self.description = tui_textarea::TextArea::new(all_lines);
                            self.description.disable_cursor_rendering();

                            // Restore cursor position (after the lowercased word)
                            let new_cursor_col = word_start + lowercased.chars().count();
                            self.description.move_cursor(tui_textarea::CursorMove::Jump(
                                cursor_row as u16,
                                new_cursor_col as u16,
                            ));
                        }
                    }
                }

                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::CapitalizeWord => {
                // Capitalize word (Alt+C) - capitalize word at/after cursor
                if self.description.selection_range().is_some() {
                    // Select word at/after cursor
                    self.description.start_selection();
                    self.description.move_cursor(tui_textarea::CursorMove::WordForward);
                    self.description.copy();

                    // Get the copied word and capitalize it
                    let word = self.description.yank_text();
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
                        self.description.set_yank_text(capitalized);

                        // Replace the selection
                        self.description.paste();

                        self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                        KeyboardOperationResult::Handled
                    } else {
                        KeyboardOperationResult::NotHandled
                    }
                } else {
                    KeyboardOperationResult::NotHandled
                }
            }
            KeyboardOperation::JoinLines => {
                // Join lines (Alt+^) - delete newline between lines
                // Move cursor to end of line and delete newline
                self.description.move_cursor(tui_textarea::CursorMove::End);
                self.description.delete_next_char(); // This should delete the newline

                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::Bold => {
                // Bold (Ctrl+B) - wrap selection or next word with **
                if self.description.selection_range().is_some() {
                    // Copy selection to yank buffer
                    self.description.copy();
                    let selected_text = self.description.yank_text();
                    if !selected_text.is_empty() {
                        // Replace selection with wrapped text
                        self.description.insert_str(format!("**{}**", selected_text));
                    }
                } else {
                    // Insert ** and position cursor between them
                    self.description.insert_char('*');
                    self.description.insert_char('*');
                    self.description.insert_char('*');
                    self.description.insert_char('*');
                    self.description.move_cursor(tui_textarea::CursorMove::Back);
                    self.description.move_cursor(tui_textarea::CursorMove::Back);
                }

                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::Italic => {
                // Italic (Ctrl+I) - wrap selection or next word with *
                if self.description.selection_range().is_some() {
                    // Copy selection to yank buffer
                    self.description.copy();
                    let selected_text = self.description.yank_text();
                    if !selected_text.is_empty() {
                        // Replace selection with wrapped text
                        self.description.insert_str(format!("*{}*", selected_text));
                    }
                } else {
                    // Insert ** and position cursor between them
                    self.description.insert_str("**");
                    self.description.move_cursor(tui_textarea::CursorMove::Back);
                }

                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::Underline => {
                // Underline (Ctrl+U) - wrap selection with <u> tags
                if self.description.selection_range().is_some() {
                    // Copy selection to yank buffer
                    self.description.copy();
                    let selected_text = self.description.yank_text();
                    if !selected_text.is_empty() {
                        // Replace selection with wrapped text
                        self.description.insert_str(format!("<u>{}</u>", selected_text));
                    }
                } else {
                    // Insert tags and position cursor
                    self.description.insert_str("<u></u>");
                    self.description.move_cursor(tui_textarea::CursorMove::Back);
                    self.description.move_cursor(tui_textarea::CursorMove::Back);
                    self.description.move_cursor(tui_textarea::CursorMove::Back);
                    self.description.move_cursor(tui_textarea::CursorMove::Back);
                }

                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::CycleThroughClipboard => {
                // Cycle through clipboard (Alt+Y) - cycle through yank ring
                // This would require implementing a yank ring - simplified for now
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled // Placeholder
            }
            KeyboardOperation::TransposeCharacters => {
                // Transpose characters (Ctrl+T) - swap character before cursor with character after
                self.description.move_cursor(tui_textarea::CursorMove::Back);
                self.description.delete_next_char();
                self.description.move_cursor(tui_textarea::CursorMove::Forward);
                // Full implementation would need to save characters and swap them
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled // Placeholder
            }
            KeyboardOperation::TransposeWords => {
                // Transpose words (Alt+T) - swap word before cursor with word after
                // Simplified implementation - would need complex word boundary detection
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled // Placeholder
            }
            KeyboardOperation::IncrementalSearchForward => {
                // Incremental search forward (Ctrl+S) - start search mode
                // Set search pattern (would need search dialog/input in real implementation)
                let _ = self.description.set_search_pattern("search_term");
                let _ = self.description.search_forward(false);
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::IncrementalSearchBackward => {
                // Incremental search backward (Ctrl+R) - start reverse search mode
                // Set search pattern and search backward
                let _ = self.description.set_search_pattern("search_term");
                let _ = self.description.search_back(false);
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::FindNext => {
                // Find next (F3) - jump to next search match
                let _ = self.description.search_forward(false);
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::FindPrevious => {
                // Find previous (Shift+F3) - jump to previous search match
                let _ = self.description.search_back(false);
                self.autocomplete.after_textarea_change(&self.description, needs_redraw);
                KeyboardOperationResult::Handled
            }
            KeyboardOperation::IndentOrComplete => {
                // Enter: signal that task should be launched (handled by caller)
                KeyboardOperationResult::TaskLaunched {
                    split_mode: SplitMode::None,
                    focus: false,
                    starting_point: None,
                    working_copy_mode: self.parse_working_copy_mode(),
                }
            }
            KeyboardOperation::LaunchAndFocus => {
                // Alt+Enter: signal that task should be launched and focused (handled by caller)
                KeyboardOperationResult::TaskLaunched {
                    split_mode: SplitMode::None,
                    focus: true,
                    starting_point: None,
                    working_copy_mode: self.parse_working_copy_mode(),
                }
            }
            KeyboardOperation::LaunchInSplitView => {
                // Ctrl+Enter: signal that task should be launched in split view (handled by caller)
                KeyboardOperationResult::TaskLaunched {
                    split_mode: SplitMode::Auto,
                    focus: false,
                    starting_point: None,
                    working_copy_mode: self.parse_working_copy_mode(),
                }
            }
            KeyboardOperation::LaunchInSplitViewAndFocus => {
                // Ctrl+Alt+Enter: signal that task should be launched in split view and focused (handled by caller)
                KeyboardOperationResult::TaskLaunched {
                    split_mode: SplitMode::Auto,
                    focus: true,
                    starting_point: None,
                    working_copy_mode: self.parse_working_copy_mode(),
                }
            }
            KeyboardOperation::LaunchInHorizontalSplit => {
                // Ctrl+Shift+Enter: signal that task should be launched in horizontal split (handled by caller)
                KeyboardOperationResult::TaskLaunched {
                    split_mode: SplitMode::Horizontal,
                    focus: false,
                    starting_point: None,
                    working_copy_mode: self.parse_working_copy_mode(),
                }
            }
            KeyboardOperation::LaunchInVerticalSplit => {
                // Ctrl+Shift+Alt+Enter: signal that task should be launched in vertical split (handled by caller)
                KeyboardOperationResult::TaskLaunched {
                    split_mode: SplitMode::Vertical,
                    focus: false,
                    starting_point: None,
                    working_copy_mode: self.parse_working_copy_mode(),
                }
            }
            // Operations that don't apply to text editing
            _ => KeyboardOperationResult::NotHandled,
        }
    }
}
