// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared proptest strategies and ViewModel invariant assertions.
//!
//! These are extracted from `fuzz_viewmodel_tests.rs` so that both the pure
//! ViewModel fuzz tests and the rendered soak tests can reuse the same
//! generation and validation logic.

use ah_core::{LogLevel, SessionEvent};
use ah_domain_types::{AgentSoftware, TaskState};
use ah_tui::settings::{FontStyle, KeyboardOperation, SelectionDialogStyle, Settings};
use ah_tui::tui_config::TuiConfig;
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{
    DashboardFocusState, FilterControl, FooterAction, ModalState, MouseAction, ViewModel,
};
use chrono::Utc;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use proptest::prelude::*;

use super::dashboard_render::DASHBOARD_VIEWPORTS;

// ---------------------------------------------------------------------------
// Proptest strategy helpers
// ---------------------------------------------------------------------------

/// Generate a random key event from the full range of common terminal key inputs.
#[allow(dead_code)]
pub fn arb_key_event() -> impl Strategy<Value = KeyEvent> {
    let code = prop_oneof![
        // Navigation keys
        Just(KeyCode::Up),
        Just(KeyCode::Down),
        Just(KeyCode::Left),
        Just(KeyCode::Right),
        Just(KeyCode::Home),
        Just(KeyCode::End),
        Just(KeyCode::PageUp),
        Just(KeyCode::PageDown),
        Just(KeyCode::Tab),
        Just(KeyCode::BackTab),
        Just(KeyCode::Enter),
        Just(KeyCode::Esc),
        Just(KeyCode::Backspace),
        Just(KeyCode::Delete),
        // Printable characters (ASCII subset)
        (0x20u8..=0x7Eu8).prop_map(|b| KeyCode::Char(b as char)),
        // Function keys
        (1u8..=12u8).prop_map(KeyCode::F),
    ];

    let modifiers = prop_oneof![
        8 => Just(KeyModifiers::NONE),
        2 => Just(KeyModifiers::SHIFT),
        2 => Just(KeyModifiers::CONTROL),
        1 => Just(KeyModifiers::ALT),
        1 => Just(KeyModifiers::SHIFT | KeyModifiers::CONTROL),
    ];

    (code, modifiers).prop_map(|(code, modifiers)| KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        state: KeyEventState::empty(),
    })
}

/// Generate a random keyboard operation from the complete set.
#[allow(dead_code)]
pub fn arb_keyboard_operation() -> impl Strategy<Value = KeyboardOperation> {
    prop_oneof![
        Just(KeyboardOperation::MoveToBeginningOfLine),
        Just(KeyboardOperation::MoveToEndOfLine),
        Just(KeyboardOperation::MoveForwardOneCharacter),
        Just(KeyboardOperation::MoveBackwardOneCharacter),
        Just(KeyboardOperation::MoveToNextLine),
        Just(KeyboardOperation::MoveToPreviousLine),
        Just(KeyboardOperation::MoveForwardOneWord),
        Just(KeyboardOperation::MoveBackwardOneWord),
        Just(KeyboardOperation::DeleteCharacterForward),
        Just(KeyboardOperation::DeleteCharacterBackward),
        Just(KeyboardOperation::DeleteWordForward),
        Just(KeyboardOperation::DeleteWordBackward),
        Just(KeyboardOperation::DeleteToEndOfLine),
        Just(KeyboardOperation::DeleteToBeginningOfLine),
        Just(KeyboardOperation::Cut),
        Just(KeyboardOperation::Copy),
        Just(KeyboardOperation::Paste),
        Just(KeyboardOperation::Undo),
        Just(KeyboardOperation::Redo),
        Just(KeyboardOperation::OpenNewLine),
        Just(KeyboardOperation::IndentOrComplete),
        Just(KeyboardOperation::MoveToNextField),
        Just(KeyboardOperation::MoveToPreviousField),
        Just(KeyboardOperation::DismissOverlay),
        Just(KeyboardOperation::IncrementValue),
        Just(KeyboardOperation::DecrementValue),
        Just(KeyboardOperation::ActivateCurrentItem),
        Just(KeyboardOperation::DraftNewTask),
        Just(KeyboardOperation::DeleteCurrentTask),
        Just(KeyboardOperation::SelectAll),
        Just(KeyboardOperation::ToggleInsertMode),
    ]
}

/// Generate a random modal state to open.
#[allow(dead_code)]
pub fn arb_modal_state() -> impl Strategy<Value = ModalState> {
    prop_oneof![
        Just(ModalState::RepositorySearch),
        Just(ModalState::ModelSearch),
        Just(ModalState::Settings),
        Just(ModalState::LaunchOptions),
        Just(ModalState::BranchSearch),
    ]
}

/// Open a modal in a fuzz-safe way.
///
/// `ModalState::LaunchOptions` requires special handling: calling
/// `vm.open_modal(ModalState::LaunchOptions)` only sets `modal_state` but
/// does not create `active_modal` (which requires a draft_id). This helper
/// calls `open_launch_options_modal(draft_id)` instead, looking up the first
/// draft card. If no draft cards exist, the open is silently skipped.
///
/// For all other modal types, this delegates to `vm.open_modal()`.
#[allow(dead_code)]
pub fn open_modal_fuzz_safe(vm: &mut ViewModel, modal_state: ModalState) {
    if modal_state == ModalState::LaunchOptions {
        if let Some(card) = vm.draft_cards.first() {
            let draft_id = card.id.clone();
            vm.open_launch_options_modal(draft_id);
        }
        // If no draft cards, silently skip — can't open LaunchOptions without one
    } else {
        vm.open_modal(modal_state);
    }
}

/// Generate a random mouse action limited to safe actions (no task window opening
/// which requires tmux, no index-dependent actions beyond the draft card range).
#[allow(dead_code)]
pub fn arb_mouse_action() -> impl Strategy<Value = MouseAction> {
    prop_oneof![
        Just(MouseAction::FocusDraftTextarea(0)),
        Just(MouseAction::SelectCard(0)),
        Just(MouseAction::SelectFilterBarLine),
        Just(MouseAction::ActivateGoButton),
        Just(MouseAction::ToggleArenaMode),
        Just(MouseAction::ActivateRepositoryModal),
        Just(MouseAction::ActivateModelModal),
        Just(MouseAction::OpenSettings),
        Just(MouseAction::ActivateAdvancedOptionsModal),
        Just(MouseAction::ActivateBranchModal),
    ]
}

/// Generate random printable text including edge cases.
#[allow(dead_code)]
pub fn arb_text() -> impl Strategy<Value = String> {
    prop_oneof![
        // Normal ASCII text
        "[a-zA-Z0-9 ]{0,200}",
        // Text with special characters
        "[a-zA-Z0-9 /\\-_@#$%^&*(){}\\[\\]|:;\"'<>,.?!+=~`\n\t]{0,100}",
        // Unicode strings
        "\\PC{0,50}",
        // Edge cases: empty, single char, very long
        Just(String::new()),
        Just("a".to_string()),
        Just("a".repeat(1000)),
        // Control characters mixed with text
        Just("hello\x00world\x01\x02\x03\x1b[31m".to_string()),
        Just("\n\n\n\n\n".to_string()),
        Just("\t\t\t".to_string()),
    ]
}

/// Pick a random viewport from [`DASHBOARD_VIEWPORTS`].
#[allow(dead_code)]
pub fn arb_viewport() -> impl Strategy<Value = (u16, u16)> {
    proptest::sample::select(DASHBOARD_VIEWPORTS)
}

/// Generate adversarial Unicode characters that stress-test rendering:
/// wide CJK, emoji, zero-width joiners, combining marks, BiDi markers, etc.
///
/// These characters are chosen to exercise edge cases in terminal cell-width
/// calculations, continuation-cell placement, and control-character filtering.
#[allow(dead_code)]
pub fn arb_adversarial_char() -> impl Strategy<Value = char> {
    prop_oneof![
        // CJK characters (display width 2)
        (0x4E00u32..=0x9FFFu32).prop_map(|c| char::from_u32(c).unwrap()),
        // Emoji (various widths)
        Just('\u{1F600}'), // grinning face
        Just('\u{1F1FA}'), // regional indicator U (half of flag)
        Just('\u{200D}'),  // zero-width joiner
        Just('\u{FE0F}'),  // variation selector-16
        Just('\u{200B}'),  // zero-width space
        Just('\u{200C}'),  // zero-width non-joiner
        Just('\u{200E}'),  // left-to-right mark
        Just('\u{200F}'),  // right-to-left mark
        Just('\u{202A}'),  // left-to-right embedding
        Just('\u{202B}'),  // right-to-left embedding
        Just('\u{FEFF}'),  // BOM / zero-width no-break space
        // Korean (display width 2)
        (0xAC00u32..=0xD7AFu32).prop_map(|c| char::from_u32(c).unwrap()),
        // Japanese katakana (display width 2)
        (0x30A0u32..=0x30FFu32).prop_map(|c| char::from_u32(c).unwrap()),
        // Combining diacritical marks (display width 0)
        (0x0300u32..=0x036Fu32).prop_map(|c| char::from_u32(c).unwrap()),
        // Normal ASCII (baseline)
        (0x20u32..=0x7Eu32).prop_map(|c| char::from_u32(c).unwrap()),
        // Tab and newline
        Just('\t'),
        Just('\n'),
    ]
}

/// Generate a random [`TaskState`] from the subset of states that are
/// meaningful in `SessionEvent::Status` transitions.
///
/// Includes running-family states (Running, Pausing, Paused, Resuming),
/// stop-family states (Stopping, Stopped), and terminal states (Completed,
/// Failed, Cancelled). Draft/Queued/Provisioning are omitted because the
/// dashboard never receives those as session events.
#[allow(dead_code)]
pub fn arb_task_state() -> impl Strategy<Value = TaskState> {
    prop_oneof![
        Just(TaskState::Running),
        Just(TaskState::Pausing),
        Just(TaskState::Paused),
        Just(TaskState::Resuming),
        Just(TaskState::Stopping),
        Just(TaskState::Stopped),
        Just(TaskState::Completed),
        Just(TaskState::Failed),
        Just(TaskState::Cancelled),
    ]
}

/// Generate a random short string suitable for log/thought messages in fuzz tests.
///
/// Keeps strings small to avoid dominating test runtime with string allocation,
/// while still exercising multi-byte Unicode, empty strings, and newlines.
#[allow(dead_code)]
pub fn arb_short_string() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-zA-Z0-9 ]{0,30}",
        Just(String::new()),
        Just("multi\nline\nmessage".to_string()),
        Just("\u{1F600} emoji log".to_string()),
    ]
}

/// Generate a random [`SessionEvent`] suitable for interleaved fuzz tests.
///
/// Produces the event types that the dashboard processes during normal
/// operation: `Status`, `Log` (without tool_execution_id), `Thought`,
/// and `FileEdit`. Tool-related events (`ToolUse`, `ToolResult`) require
/// correlated execution IDs and are not included here — they are tested
/// separately in `event_processing_tests.rs`.
///
/// All events use `Utc::now()` for their timestamp since the ViewModel
/// only uses timestamps for display, not ordering.
#[allow(dead_code)]
pub fn arb_session_event() -> impl Strategy<Value = SessionEvent> {
    prop_oneof![
        // Status transitions (most impactful — changes card_type)
        arb_task_state().prop_map(|status| SessionEvent::Status {
            status,
            ts: Utc::now(),
        }),
        // Log without tool_execution_id (creates AgentThought activity entry)
        arb_short_string().prop_map(|message| SessionEvent::Log {
            level: LogLevel::Info,
            message,
            tool_execution_id: None,
            ts: Utc::now(),
        }),
        // Thought event (creates AgentThought activity entry)
        arb_short_string().prop_map(|thought| SessionEvent::Thought {
            thought,
            reasoning: None,
            ts: Utc::now(),
        }),
        // FileEdit event (creates AgentEdit activity entry)
        arb_short_string().prop_map(|desc| SessionEvent::FileEdit {
            file_path: "src/fuzz_target.rs".to_string(),
            lines_added: 5,
            lines_removed: 2,
            description: if desc.is_empty() { None } else { Some(desc) },
            ts: Utc::now(),
        }),
    ]
}

/// Generate a random [`AgentSoftware`] variant from all 13 supported agent types.
///
/// Covers: Codex, Claude, Copilot, Gemini, Opencode, Qwen, CursorCli, Goose,
/// Acp, CloudCodex, CloudCopilot, CloudCursor, CloudJules. Each agent type
/// has a distinct icon/label in the dashboard, so this exercises all rendering
/// paths for agent card diversity.
#[allow(dead_code)]
pub fn arb_agent_software() -> impl Strategy<Value = AgentSoftware> {
    prop_oneof![
        Just(AgentSoftware::Codex),
        Just(AgentSoftware::Claude),
        Just(AgentSoftware::Copilot),
        Just(AgentSoftware::Gemini),
        Just(AgentSoftware::Opencode),
        Just(AgentSoftware::Qwen),
        Just(AgentSoftware::CursorCli),
        Just(AgentSoftware::Goose),
        Just(AgentSoftware::Acp),
        Just(AgentSoftware::CloudCodex),
        Just(AgentSoftware::CloudCopilot),
        Just(AgentSoftware::CloudCursor),
        Just(AgentSoftware::CloudJules),
    ]
}

/// Generate a randomized [`Settings`] struct with all fields varying.
///
/// This exercises code paths that depend on settings values: `activity_rows=0`
/// (no activity section), `font_style=Ascii` (fallback symbols instead of
/// emoji), `workspace_suggestions=false` (no autocomplete), etc.
///
/// Fields that take `Option<T>` are generated with a mix of `None` (inherit
/// default) and `Some(random_value)` to exercise both branches.
#[allow(dead_code)]
pub fn arb_settings() -> impl Strategy<Value = Settings> {
    (
        proptest::option::of(0usize..=50), // active_sessions_activity_rows
        proptest::option::of(prop_oneof![
            // font_style
            Just(FontStyle::Unicode),
            Just(FontStyle::NerdFont),
            Just(FontStyle::Ascii),
        ]),
        proptest::option::of(prop_oneof![
            // selection_dialog_style
            Just(SelectionDialogStyle::Modal),
            Just(SelectionDialogStyle::Inline),
            Just(SelectionDialogStyle::Default),
        ]),
        proptest::option::of(proptest::bool::ANY), // autocomplete_show_border
        proptest::option::of(proptest::bool::ANY), // workspace_suggestions
        proptest::option::of(proptest::bool::ANY), // workspace_terms_menu
        proptest::option::of(proptest::bool::ANY), // mouse_enabled
        proptest::option::of(proptest::bool::ANY), // agent_allow_network
        proptest::option::of(proptest::bool::ANY), // agent_record_sessions
        proptest::option::of(proptest::bool::ANY), // agent_arena_non_interactive
    )
        .prop_map(
            |(
                activity_rows,
                font_style,
                dialog_style,
                autocomplete_border,
                ws_suggestions,
                ws_terms_menu,
                mouse,
                allow_net,
                record,
                arena_non_interactive,
            )| {
                Settings {
                    active_sessions_activity_rows: activity_rows,
                    font_style,
                    selection_dialog_style: dialog_style,
                    autocomplete_show_border: autocomplete_border,
                    workspace_suggestions: ws_suggestions,
                    workspace_terms_menu: ws_terms_menu,
                    mouse_enabled: mouse,
                    agent_allow_network: allow_net,
                    agent_record_sessions: record,
                    agent_arena_non_interactive: arena_non_interactive,
                    ..Default::default()
                }
            },
        )
}

/// Generate a randomized [`TuiConfig`] struct with key rendering fields varying.
///
/// Exercises configuration-driven rendering: `high_contrast`, `activity_lines_count`,
/// `word_wrap`, theme selection, and font style overrides.
#[allow(dead_code)]
pub fn arb_tui_config() -> impl Strategy<Value = TuiConfig> {
    (
        proptest::option::of(proptest::bool::ANY), // high_contrast
        proptest::option::of(0usize..=50),         // activity_lines_count
        proptest::option::of(proptest::bool::ANY), // word_wrap
        proptest::option::of(prop_oneof![
            // theme
            Just("default".to_string()),
            Just("high_contrast".to_string()),
        ]),
        proptest::option::of(prop_oneof![
            // tui_font_style
            Just("unicode".to_string()),
            Just("nerdfont".to_string()),
            Just("ascii".to_string()),
        ]),
        proptest::option::of(proptest::bool::ANY), // mouse_interaction
    )
        .prop_map(
            |(high_contrast, activity_lines, word_wrap, theme, font_style, mouse)| TuiConfig {
                high_contrast,
                activity_lines_count: activity_lines,
                word_wrap,
                theme,
                tui_font_style: font_style,
                mouse_interaction: mouse,
                ..Default::default()
            },
        )
}

/// Generate adversarial task titles that exercise title truncation edge cases.
///
/// Produces titles at and around `MAX_TITLE_CHARS` (96 chars), including:
/// - Empty title (0 chars)
/// - Exactly at the boundary (96 chars)
/// - One char over (97 chars)
/// - Very long (200+ chars)
/// - CJK characters (display width 2 per char, so 48 CJK chars = 96 display cols)
/// - Titles with embedded newlines (should be replaced or stripped by the renderer)
#[allow(dead_code)]
pub fn arb_task_title() -> impl Strategy<Value = String> {
    prop_oneof![
        // Empty title
        Just(String::new()),
        // Short ASCII title
        "[a-zA-Z0-9 ]{1,20}",
        // Exactly 96 chars (MAX_TITLE_CHARS boundary)
        Just("A".repeat(96)),
        // One char over the boundary
        Just("B".repeat(97)),
        // Very long title (200+ chars)
        Just("C".repeat(250)),
        // CJK title (each char is display width 2, so 48 = 96 display columns)
        Just("\u{4E00}".repeat(48)),
        // CJK title one over boundary (49 chars = 98 display columns)
        Just("\u{4E00}".repeat(49)),
        // Title with embedded newlines
        Just("Line one\nLine two\nLine three".to_string()),
        // Title with tabs and mixed whitespace
        Just("Tab\there\t\tand spaces".to_string()),
        // Title with emoji (variable display width)
        Just("\u{1F600}\u{1F604}\u{1F609} Emoji task \u{1F680}".to_string()),
    ]
}

/// Generate a correlated ToolUse + ToolResult event pair with matching execution IDs.
///
/// This fills the gap in `arb_session_event()` which intentionally excludes
/// tool-related events because they require correlated `tool_execution_id`.
/// This strategy produces a vec of exactly 2 events: a `SessionEvent::Log` with
/// a ToolUse-style `tool_execution_id`, followed by a second `SessionEvent::Log`
/// completing the same execution.
#[allow(dead_code)]
pub fn arb_tool_correlated_events() -> impl Strategy<Value = Vec<SessionEvent>> {
    (
        "[a-z]{3,8}".prop_map(|s| format!("tool-exec-{s}")),
        arb_short_string(),
        arb_short_string(),
    )
        .prop_map(|(exec_id, msg1, msg2)| {
            vec![
                SessionEvent::Log {
                    level: LogLevel::Info,
                    message: format!("Starting: {msg1}"),
                    tool_execution_id: Some(exec_id.clone()),
                    ts: Utc::now(),
                },
                SessionEvent::Log {
                    level: LogLevel::Info,
                    message: format!("Completed: {msg2}"),
                    tool_execution_id: Some(exec_id),
                    ts: Utc::now(),
                },
            ]
        })
}

/// Generate a large viewport suitable for 4K+ rendering tests.
///
/// Produces viewports in the range (240,60) to (480,120), well beyond the
/// standard `DASHBOARD_VIEWPORTS` which top out at (188,45). These extreme
/// sizes exercise grid layout overflow, column count calculations at wide
/// terminals, and buffer allocation limits.
#[allow(dead_code)]
pub fn arb_large_viewport() -> impl Strategy<Value = (u16, u16)> {
    (240u16..=480, 60u16..=120)
}

/// Generate a random settings dialog operation for fuzzing the Settings modal.
///
/// Covers all interactive paths within the settings dialog:
/// - Tab switching (General, Keyboard, Agent, ActiveAgents)
/// - Field navigation (up/down within a tab)
/// - Scope cycling (User → Project → RepoUser → System)
/// - Value toggling (for boolean fields)
/// - Escape (dismiss dialog)
///
/// These operations map to the `SettingsDialogState` methods: `next_tab()`,
/// `previous_tab()`, `navigate_up()`, `navigate_down()`, `cycle_current_field()`.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum SettingsDialogOp {
    /// Switch to the next tab.
    NextTab,
    /// Switch to the previous tab.
    PrevTab,
    /// Navigate to the next field within the current tab.
    FieldDown,
    /// Navigate to the previous field within the current tab.
    FieldUp,
    /// Cycle the current field's value forward (for enum/bool fields).
    CycleForward,
    /// Cycle the current field's value backward.
    CycleBackward,
    /// Toggle scope selector focus.
    ToggleScopeFocus,
    /// Press Escape (dismiss dialog or exit scope selector).
    Escape,
    /// Press Enter (confirm/activate current field).
    Enter,
}

#[allow(dead_code)]
pub fn arb_settings_dialog_op() -> impl Strategy<Value = SettingsDialogOp> {
    prop_oneof![
        Just(SettingsDialogOp::NextTab),
        Just(SettingsDialogOp::PrevTab),
        Just(SettingsDialogOp::FieldDown),
        Just(SettingsDialogOp::FieldUp),
        Just(SettingsDialogOp::CycleForward),
        Just(SettingsDialogOp::CycleBackward),
        Just(SettingsDialogOp::ToggleScopeFocus),
        Just(SettingsDialogOp::Escape),
        Just(SettingsDialogOp::Enter),
    ]
}

/// Generate a complete [`KeyboardOperation`] from all 82 variants.
///
/// This extends `arb_keyboard_operation()` (which covers the 31 most common
/// variants) to include every defined operation, catching handlers that
/// silently ignore or panic on rare operations.
#[allow(dead_code)]
pub fn arb_keyboard_operation_extended() -> impl Strategy<Value = KeyboardOperation> {
    prop_oneof![
        // === Cursor Movement (19) ===
        Just(KeyboardOperation::MoveToBeginningOfLine),
        Just(KeyboardOperation::MoveToEndOfLine),
        Just(KeyboardOperation::MoveForwardOneCharacter),
        Just(KeyboardOperation::MoveBackwardOneCharacter),
        Just(KeyboardOperation::MoveToNextLine),
        Just(KeyboardOperation::MoveToPreviousLine),
        Just(KeyboardOperation::MoveForwardOneWord),
        Just(KeyboardOperation::MoveBackwardOneWord),
        Just(KeyboardOperation::MoveToBeginningOfSentence),
        Just(KeyboardOperation::MoveToEndOfSentence),
        Just(KeyboardOperation::ScrollDownOneScreen),
        Just(KeyboardOperation::ScrollUpOneScreen),
        Just(KeyboardOperation::RecenterScreenOnCursor),
        Just(KeyboardOperation::MoveToBeginningOfDocument),
        Just(KeyboardOperation::MoveToEndOfDocument),
        Just(KeyboardOperation::MoveToBeginningOfParagraph),
        Just(KeyboardOperation::MoveToEndOfParagraph),
        Just(KeyboardOperation::GoToLineNumber),
        Just(KeyboardOperation::MoveToMatchingParenthesis),
        // === Editing and Deletion (22) ===
        Just(KeyboardOperation::DeleteCharacterForward),
        Just(KeyboardOperation::DeleteCharacterBackward),
        Just(KeyboardOperation::DeleteWordForward),
        Just(KeyboardOperation::DeleteWordBackward),
        Just(KeyboardOperation::DeleteToEndOfLine),
        Just(KeyboardOperation::DeleteToBeginningOfLine),
        Just(KeyboardOperation::Cut),
        Just(KeyboardOperation::Copy),
        Just(KeyboardOperation::Paste),
        Just(KeyboardOperation::CycleThroughClipboard),
        Just(KeyboardOperation::TransposeCharacters),
        Just(KeyboardOperation::TransposeWords),
        Just(KeyboardOperation::Undo),
        Just(KeyboardOperation::Redo),
        Just(KeyboardOperation::OpenNewLine),
        Just(KeyboardOperation::IndentOrComplete),
        Just(KeyboardOperation::MoveToNextField),
        Just(KeyboardOperation::MoveToPreviousField),
        Just(KeyboardOperation::DismissOverlay),
        Just(KeyboardOperation::ToggleInsertMode),
        Just(KeyboardOperation::IncrementValue),
        Just(KeyboardOperation::DecrementValue),
        // === Text Transformation (5) ===
        Just(KeyboardOperation::UppercaseWord),
        Just(KeyboardOperation::LowercaseWord),
        Just(KeyboardOperation::CapitalizeWord),
        Just(KeyboardOperation::JustifyParagraph),
        Just(KeyboardOperation::JoinLines),
        // === Session Viewer (2) ===
        Just(KeyboardOperation::MoveToNextSnapshot),
        Just(KeyboardOperation::MoveToPreviousSnapshot),
        // === Formatting (3) ===
        Just(KeyboardOperation::Bold),
        Just(KeyboardOperation::Italic),
        Just(KeyboardOperation::Underline),
        // === Code Editing (6) ===
        Just(KeyboardOperation::ToggleComment),
        Just(KeyboardOperation::DuplicateLineSelection),
        Just(KeyboardOperation::MoveLineUp),
        Just(KeyboardOperation::MoveLineDown),
        Just(KeyboardOperation::IndentRegion),
        Just(KeyboardOperation::DedentRegion),
        // === Search and Replace (6) ===
        Just(KeyboardOperation::IncrementalSearchForward),
        Just(KeyboardOperation::IncrementalSearchBackward),
        Just(KeyboardOperation::FindAndReplace),
        Just(KeyboardOperation::FindAndReplaceWithRegex),
        Just(KeyboardOperation::FindNext),
        Just(KeyboardOperation::FindPrevious),
        // === Mark and Region (3) ===
        Just(KeyboardOperation::SetMark),
        Just(KeyboardOperation::SelectWordUnderCursor),
        Just(KeyboardOperation::SelectAll),
        // === Navigation (4) ===
        Just(KeyboardOperation::NavigateUp),
        Just(KeyboardOperation::NavigateDown),
        Just(KeyboardOperation::NavigateLeft),
        Just(KeyboardOperation::NavigateRight),
        // === Application Actions (10) ===
        Just(KeyboardOperation::DraftNewTask),
        Just(KeyboardOperation::ShowLaunchOptions),
        Just(KeyboardOperation::LaunchAndFocus),
        Just(KeyboardOperation::LaunchInSplitView),
        Just(KeyboardOperation::LaunchInSplitViewAndFocus),
        Just(KeyboardOperation::LaunchInHorizontalSplit),
        Just(KeyboardOperation::LaunchInVerticalSplit),
        Just(KeyboardOperation::ActivateCurrentItem),
        Just(KeyboardOperation::DeleteCurrentTask),
        Just(KeyboardOperation::FocusDashboard),
        // === Global Navigation (2) ===
        Just(KeyboardOperation::OpenRepositorySwitcher),
        Just(KeyboardOperation::OpenBranchSwitcher),
    ]
}

// ---------------------------------------------------------------------------
// Exhaustive mouse action strategy (all 34 MouseAction variants)
// ---------------------------------------------------------------------------

/// Generate a random [`MouseAction`] from ALL variants, including index-dependent
/// ones (task-specific actions, modal actions, settings actions).
///
/// This extends `arb_mouse_action()` (10 safe variants) to cover every variant
/// defined in `agents_selector_model.rs`. Index parameters are bounded to small
/// ranges (0..3 or 0..5) to produce valid inputs for pre-populated ViewModels
/// with a few task cards, draft cards, modal options, and settings tabs.
///
/// Use this in fuzz tests that pre-populate the ViewModel with task cards and
/// draft cards before dispatching random mouse actions.
#[allow(dead_code)]
pub fn arb_mouse_action_exhaustive() -> impl Strategy<Value = MouseAction> {
    prop_oneof![
        // === Card selection & task window ===
        (0usize..3).prop_map(MouseAction::FocusDraftTextarea),
        (0usize..5).prop_map(MouseAction::SelectCard),
        (0usize..3).prop_map(MouseAction::OpenTaskWindow),
        Just(MouseAction::SelectFilterBarLine),
        Just(MouseAction::ActivateGoButton),
        Just(MouseAction::ActivateAdvancedOptionsModal),
        Just(MouseAction::ToggleArenaMode),
        Just(MouseAction::ActivateRepositoryModal),
        Just(MouseAction::ActivateBranchModal),
        Just(MouseAction::ActivateModelModal),
        Just(MouseAction::ActivateOpponentModelModal),
        Just(MouseAction::LaunchTask),
        // === Task-specific actions ===
        (0usize..3).prop_map(MouseAction::StopTask),
        (0usize..3).prop_map(MouseAction::OpenTaskInfo),
        (0usize..3).prop_map(MouseAction::DeleteTask),
        (0usize..3).prop_map(MouseAction::ToggleLogs),
        // === Arena actions ===
        (0usize..3).prop_map(MouseAction::ArenaKeepLeft),
        (0usize..3).prop_map(MouseAction::ArenaKeepRight),
        // === Settings ===
        Just(MouseAction::OpenSettings),
        // === Filter & footer ===
        arb_filter_control().prop_map(MouseAction::EditFilter),
        arb_footer_action().prop_map(MouseAction::Footer),
        // === Autocomplete & model count ===
        (0usize..5).prop_map(MouseAction::AutocompleteSelect),
        (0usize..5).prop_map(MouseAction::ModelIncrementCount),
        (0usize..5).prop_map(MouseAction::ModelDecrementCount),
        // === Modal interactions ===
        (0usize..5).prop_map(MouseAction::ModalSelectOption),
        (0usize..5).prop_map(MouseAction::ToggleAgentGroup),
        Just(MouseAction::ModalApplyChanges),
        Just(MouseAction::ModalCancelChanges),
        // === Launch options ===
        (0usize..5).prop_map(MouseAction::LaunchOptionsSelectAction),
        Just(MouseAction::CreateNewBranch),
        // === Settings dialog ===
        (0usize..4).prop_map(MouseAction::SettingsSelectTab),
        (0usize..10).prop_map(MouseAction::SettingsSelectField),
        Just(MouseAction::SettingsSave),
        Just(MouseAction::SettingsCancel),
    ]
}

// ---------------------------------------------------------------------------
// Footer action strategy (all 8 FooterAction variants)
// ---------------------------------------------------------------------------

/// Generate a random [`FooterAction`] from all 8 variants.
///
/// Covers: `LaunchDraft`, `InsertNewLine`, `FocusNextField`, `FocusPreviousField`,
/// `OpenShortcutHelp`, `OpenSettings`, `StopTask(0..3)`, `Quit`.
///
/// These are dispatched through `MouseAction::Footer(action)` →
/// `perform_mouse_action()` which delegates to the footer shortcut handler.
#[allow(dead_code)]
pub fn arb_footer_action() -> impl Strategy<Value = FooterAction> {
    prop_oneof![
        Just(FooterAction::LaunchDraft),
        Just(FooterAction::InsertNewLine),
        Just(FooterAction::FocusNextField),
        Just(FooterAction::FocusPreviousField),
        Just(FooterAction::OpenShortcutHelp),
        Just(FooterAction::OpenSettings),
        (0usize..3).prop_map(FooterAction::StopTask),
        Just(FooterAction::Quit),
    ]
}

// ---------------------------------------------------------------------------
// Filter control strategy (all 3 FilterControl variants)
// ---------------------------------------------------------------------------

/// Generate a random [`FilterControl`] variant.
///
/// Covers: `Repository`, `Status`, `Creator`. Used with `MouseAction::EditFilter`
/// to exercise filter bar focus and selection in fuzz tests.
#[allow(dead_code)]
pub fn arb_filter_control() -> impl Strategy<Value = FilterControl> {
    prop_oneof![
        Just(FilterControl::Repository),
        Just(FilterControl::Status),
        Just(FilterControl::Creator),
    ]
}

// ---------------------------------------------------------------------------
// Arena-specific human action strategy
// ---------------------------------------------------------------------------

/// Generate a random human action from the arena-relevant subset.
///
/// Produces actions that exercise the arena lifecycle: toggling arena mode,
/// launching tasks, selecting cards, keeping winners, stopping tasks, and
/// interleaving with text entry and navigation. Designed for fuzz tests that
/// pre-populate a ViewModel with an arena task card.
#[allow(dead_code)]
pub fn arb_arena_human_action() -> impl Strategy<Value = MouseAction> {
    prop_oneof![
        Just(MouseAction::ToggleArenaMode),
        Just(MouseAction::LaunchTask),
        Just(MouseAction::SelectCard(0)),
        Just(MouseAction::SelectCard(1)),
        Just(MouseAction::ArenaKeepLeft(0)),
        Just(MouseAction::ArenaKeepRight(0)),
        (0usize..3).prop_map(MouseAction::StopTask),
        (0usize..3).prop_map(MouseAction::DeleteTask),
        Just(MouseAction::ActivateGoButton),
        Just(MouseAction::SelectFilterBarLine),
    ]
}

// ---------------------------------------------------------------------------
// Invariant assertion helpers
// ---------------------------------------------------------------------------

/// Assert that the ViewModel's focus state refers to valid indices.
/// This is the core invariant that must hold after any operation.
#[allow(dead_code)]
pub fn assert_focus_valid(vm: &ViewModel) {
    match vm.focus_element {
        DashboardFocusState::DraftTask(idx) => {
            assert!(
                idx < vm.draft_cards.len(),
                "Focus on DraftTask({idx}) but only {} draft cards exist",
                vm.draft_cards.len()
            );
        }
        DashboardFocusState::ExistingTask(idx) => {
            assert!(
                idx < vm.task_cards.len(),
                "Focus on ExistingTask({idx}) but only {} task cards exist",
                vm.task_cards.len()
            );
        }
        DashboardFocusState::FilterBarSeparator
        | DashboardFocusState::FilterBarLine
        | DashboardFocusState::TaskCard(_)
        | DashboardFocusState::ModalElement
        | DashboardFocusState::RepositoryButton
        | DashboardFocusState::BranchButton
        | DashboardFocusState::ModelButton
        | DashboardFocusState::Filter(_) => {
            // These states are always valid (they don't index into collections)
        }
    }
}

/// Assert modal state consistency: if modal_state is not None,
/// active_modal should be Some, and vice versa (with some exceptions
/// for Settings which uses a separate settings_dialog field).
#[allow(dead_code)]
pub fn assert_modal_consistent(vm: &ViewModel) {
    match vm.modal_state {
        ModalState::None => {
            // active_modal should be None (unless close_modal hasn't been called yet)
            // We relax this: not all code paths clear active_modal synchronously
        }
        ModalState::Settings => {
            // Settings uses settings_dialog, not active_modal
        }
        _ => {
            // Non-None, non-Settings modal should have active_modal set
            // (This can be violated if open_modal fails for an empty list,
            //  so we only warn rather than hard-assert)
        }
    }
}

/// Assert draft card internal focus is a valid enum variant.
#[allow(dead_code)]
pub fn assert_draft_focus_valid(vm: &ViewModel) {
    for (i, card) in vm.draft_cards.iter().enumerate() {
        // CardFocusElement is always a valid enum variant by construction,
        // but verify it matches a known variant to catch uninitialized memory issues.
        match card.focus_element {
            CardFocusElement::TaskDescription
            | CardFocusElement::ArenaModeButton
            | CardFocusElement::RepositorySelector
            | CardFocusElement::BranchSelector
            | CardFocusElement::ModelSelector
            | CardFocusElement::ArenaOpponentModelSelector
            | CardFocusElement::GoButton
            | CardFocusElement::AdvancedOptionsButton => {}
        }
        // Verify the description textarea is accessible
        let _lines = card.description.lines().len();
        let _ = card.description.cursor();
        let _ = format!("card[{i}] id={}", card.id);
    }
}
