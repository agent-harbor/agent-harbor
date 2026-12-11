// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_domain_types::{
    AgentChoice, AgentSoftware, DEFAULT_AGENT_UI_STYLE_STR, DEFAULT_ALLOW_NETWORK,
    DEFAULT_OUTPUT_FORMAT_STR, DEFAULT_RECORD_OUTPUT,
};
use ah_mux_core::SplitMode;
use serde::{Deserialize, Serialize};

fn normalize_model_id_for_launch(model_id: &str) -> &str {
    let trimmed = model_id.trim();
    let normalized = trimmed.strip_prefix("openai/").unwrap_or(trimmed);

    let Some((base, suffix)) = normalized.split_once('/') else {
        return normalized;
    };

    // Codex ACP and other OpenAI clients may advertise reasoning-effort variants via
    // a slash suffix (e.g. `gpt-5.2-codex/xhigh`). Codex ChatGPT-account sessions
    // reject these model ids, so we normalize to the base id.
    if base.starts_with("gpt-")
        && matches!(
            suffix,
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh"
        )
    {
        return base;
    }

    normalized
}

/// Font style for displaying symbols and icons
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub enum FontStyle {
    #[default]
    Unicode,
    NerdFont,
    Ascii,
}

/// Dialog style for selection interfaces
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub enum SelectionDialogStyle {
    Modal,
    Inline,
    #[default]
    Default,
}

/// Meta key configuration
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub enum MetaKey {
    #[default]
    Alt,
    Option,
}

/// Platform-specific keyboard shortcut support
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Platform {
    Pc,
    Mac,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Pc
        }
    }
}

/// Keyboard operations that can be bound to shortcuts
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyboardOperation {
    // Cursor Movement
    MoveToBeginningOfLine,
    MoveToEndOfLine,
    MoveForwardOneCharacter,
    MoveBackwardOneCharacter,
    MoveToNextLine,
    MoveToPreviousLine,
    MoveForwardOneWord,
    MoveBackwardOneWord,
    MoveToBeginningOfSentence,
    MoveToEndOfSentence,
    ScrollDownOneScreen,
    ScrollUpOneScreen,
    RecenterScreenOnCursor,
    MoveToBeginningOfDocument,
    MoveToEndOfDocument,
    MoveToBeginningOfParagraph,
    MoveToEndOfParagraph,
    GoToLineNumber,
    MoveToMatchingParenthesis,

    // Editing and Deletion
    DeleteCharacterForward,
    DeleteCharacterBackward,
    DeleteWordForward,
    DeleteWordBackward,
    DeleteToEndOfLine,
    Cut,
    Copy,
    Paste,
    CycleThroughClipboard,
    TransposeCharacters,
    TransposeWords,
    Undo,
    Redo,
    OpenNewLine,
    IndentOrComplete,
    MoveToNextField,
    MoveToPreviousField,
    DeleteToBeginningOfLine,
    DismissOverlay,
    ToggleInsertMode,
    IncrementValue,
    DecrementValue,

    // Text Transformation
    UppercaseWord,
    LowercaseWord,
    CapitalizeWord,
    JustifyParagraph,
    JoinLines,

    // Session Viewer Task Entry
    MoveToNextSnapshot,
    MoveToPreviousSnapshot,

    // Formatting (Markdown Style)
    Bold,
    Italic,
    Underline,

    // Code Editing
    ToggleComment,
    DuplicateLineSelection,
    MoveLineUp,
    MoveLineDown,
    IndentRegion,
    DedentRegion,

    // Search and Replace
    IncrementalSearchForward,
    IncrementalSearchBackward,
    FindAndReplace,
    FindAndReplaceWithRegex,
    FindNext,
    FindPrevious,

    // Mark and Region
    SetMark,
    SelectWordUnderCursor,
    SelectAll,

    // Navigation
    NavigateUp,
    NavigateDown,
    NavigateLeft,
    NavigateRight,

    // Application Actions
    DraftNewTask,
    /// New conversation in the session viewer
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ14; operator decision Q3
    /// of 2026-11-21: "New conversation key in the TUI is `n` only"). Default
    /// `n`: bare in the post-record viewer when no text field has focus, after
    /// the leader in the live recorder. `Ctrl+N` stays the dashboard's
    /// [`Self::DraftNewTask`].
    NewConversation,
    ShowLaunchOptions,
    LaunchAndFocus,
    LaunchInSplitView,
    LaunchInSplitViewAndFocus,
    LaunchInHorizontalSplit,
    LaunchInVerticalSplit,
    ActivateCurrentItem,
    DeleteCurrentTask,
    FocusDashboard,
    /// Close the live recorder: stop the agent and return to the dashboard
    /// (`specs/ah-agent-record.md` § "Keys in the live recorder"). Esc is
    /// the agent's, so this action has a key of its own.
    CloseSessionToDashboard,
    /// Open the Share popup for the current session (Session-Sharing M12).
    ShareSession,
    /// Open the account limits page of the dashboard (milestone AL43;
    /// `specs/Account-Limits-Dashboard.md` § "TUI limits page").
    OpenAccountLimits,

    // Global Navigation
    /// Open the global repository switcher modal (Ctrl+R)
    OpenRepositorySwitcher,

    /// Open the global branch switcher modal (Ctrl+B)
    OpenBranchSwitcher,

    // Context Sidebar
    /// Toggle the Agent Activity view's context sidebar
    /// (`specs/Agent-Activity-TUI-PRD.md` § Context Sidebar). Default `F2`, a
    /// bare key of that view only: it is not a follower of the live
    /// recorder's leader, whose context follower is
    /// [`Self::ShowContextBreakdown`].
    ToggleContextSidebar,

    /// Cycle the Agent Activity view's verbosity: Summary, Default, Detailed,
    /// Everything (`specs/Activity-Feed-Presentation.md` AFP-AREQ4,
    /// `keys:cycle-verbosity`). Default `Alt+V`, a key of that view only.
    CycleVerbosity,

    /// Open the context breakdown popup (`specs/Session-Viewer-Status-Bar.md`
    /// SVSB-AREQ3) over either view of the live recorder. A follower of the
    /// leader only (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ3): default `c`.
    ShowContextBreakdown,

    /// Show the session cost popup (`specs/Session-Viewer-Status-Bar.md`
    /// § Cost popup, SVSB-AREQ6). A follower of the live recorder's leader
    /// only (LRK-AREQ3): default `$`; the cost and spending-rate segments'
    /// clicks and the command palette open it too.
    ShowCostBreakdown,

    /// Show the Agent Harbor versions popup (`specs/Session-Viewer-Status-Bar.md`
    /// § Version popup, SVSB-AREQ12): the local version, each connected hub's
    /// and the agentic software's. A follower of the live recorder's leader
    /// only (LRK-AREQ2): default `v`; a click on the leader-mode row's
    /// version item and the command palette open it too.
    ShowVersionPopup,

    /// Show the account popup (`specs/Session-Viewer-Status-Bar.md`
    /// § Account popup, SVSB-AREQ7): the session's account with its windows,
    /// their burn rate and runway, and the alternates. A follower of the live
    /// recorder's leader only (LRK-AREQ2): default `a`; a click on the runway
    /// segment and the command palette open it too.
    ShowAccountPopup,

    /// Toggle the cost popup's **Show real cost** checkbox: which figure the
    /// status row's cost and spending rate show, persisted as
    /// `tui.status-bar.cost` (SVSB-AREQ6). No default binding: offered in
    /// the command palette.
    ToggleRealCost,

    /// Toggle between the native session viewer TUI and the Agent Activity UI
    /// at run time (Session-Viewer-UI-Extensions M2). Bound by default to F4 and
    /// resolved through both the SessionViewer and Agent Activity minor-mode
    /// tables so either active view can flip to the other without tearing down
    /// the session.
    ToggleAgentActivityUi,

    /// Open the status-bar view switcher sub-menu popup listing every session
    /// view + opened file (Session-Viewer-UI-Extensions M3). Generalizes the M2
    /// Native ⇄ Activity toggle; default binding F6, resolved through both
    /// primary minor-mode tables.
    OpenViewSwitcher,

    /// Toggle the in-viewer tool-execution follower pane
    /// (`show-sandbox-execution`; Session-Viewer-UI-Extensions M3). Hosts the
    /// sandbox terminal as an `ah-mux-ah` pane on the shared compositor. Default
    /// binding Ctrl+Shift+T.
    ShowExecutionFollower,

    /// The leader key of the live recorder's native view
    /// (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ2). There every key is the
    /// agent's; Agent Harbor's commands are reached as this key followed by the
    /// command's own key. Default `Ctrl+^` (the control character 0x1E, typed
    /// as `Ctrl+6`, which crossterm reports as `Char('6')` + `CONTROL`).
    AhLeader,

    /// The leader's follower that opens the command palette (LRK-AREQ3,
    /// LRK-AREQ4), besides `?`. Resolved after the leader only; default `h`.
    OpenCommandPalette,

    /// The leader's mnemonic follower for `keys:toggle-agent-activity-ui`
    /// (LRK-AREQ3, LRK-AREQ6): it runs that command, as the leader followed
    /// by `F4` does. Resolved after the leader only; default `Tab` (the
    /// operator's assignment of 2026-11-17, which gave `t` to the workspace
    /// terminal, LRK-AREQ2).
    SwitchToAhTui,

    /// Open a terminal in the task's workspace, or focus the one already open
    /// for the session (`specs/TUI-PRD.md` § Task Window and Workspace Tools,
    /// TWT-AREQ2; `workspace-tools.terminal`). A mnemonic follower of the
    /// live recorder's leader only (LRK-AREQ2): default `t`.
    OpenWorkspaceTerminal,

    /// Open the configured VCS changes viewer on the task's branch, or focus
    /// it (TWT-AREQ2; `workspace-tools.changes`). A follower of the leader
    /// only: default `g`.
    OpenWorkspaceChanges,

    /// Open the configured editor on the task's workspace, or focus it
    /// (TWT-AREQ2; `workspace-tools.editor`). A follower of the leader only:
    /// default `e`.
    OpenWorkspaceEditor,

    /// Open another terminal in the task's workspace even when one is open
    /// (TWT-AREQ2, the command palette's "Open another terminal"). No default
    /// key.
    OpenNewWorkspaceTerminal,

    /// Open another changes viewer (the palette's "Open another changes
    /// viewer"). No default key.
    OpenNewWorkspaceChanges,

    /// Open another editor (the palette's "Open another editor"). No default
    /// key.
    OpenNewWorkspaceEditor,

    /// Show the next inbox item's session, in the server's inbox order
    /// (`specs/Agent-Activity-TUI-PRD.md` → "Inbox and Progress in the Status
    /// Line"). Default `Alt+]`. In the live recorder it needs no leader while
    /// an inbox source is attached (§6.0.5 LRK-AREQ7).
    InboxNext,

    /// Show the previous inbox item's session (visit history). Default `Alt+[`.
    InboxPrev,

    /// Open the session viewer's recorded-changes management modal
    /// (`specs/Agent-Activity-TUI-PRD.md`). Default `Ctrl+Shift+S`.
    ShowRecordedChanges,

    /// Scroll the session view up / down three lines. Default `Ctrl+Up` /
    /// `Ctrl+Down`, which tmux's `WheelUpPane`/`WheelDownPane` bindings send
    /// to alternate-screen panes. `Ctrl+Shift+Up/Down` stay snapshot
    /// navigation (`MoveToPreviousSnapshot` / `MoveToNextSnapshot`), which
    /// take precedence where both match (a cursor-key matcher also accepts
    /// Shift).
    ScrollUpThreeLines,
    ScrollDownThreeLines,

    // AH Multiplexer - Pane Operations
    MuxSplitHorizontal,
    MuxSplitVertical,
    MuxFocusLeft,
    MuxFocusRight,
    MuxFocusUp,
    MuxFocusDown,
    MuxCloseFocusedPane,
    MuxToggleZoom,

    // AH Multiplexer - Tab Operations
    MuxNewTab,
    MuxCloseTab,
    MuxNextTab,
    MuxPreviousTab,
    MuxSwitchToTab1,
    MuxSwitchToTab2,
    MuxSwitchToTab3,
    MuxSwitchToTab4,
    MuxSwitchToTab5,
    MuxSwitchToTab6,
    MuxSwitchToTab7,
    MuxSwitchToTab8,
    MuxSwitchToTab9,
}

impl KeyboardOperation {
    /// Get the localization key for this operation
    pub fn localization_key(&self) -> &'static str {
        match self {
            KeyboardOperation::MoveToBeginningOfLine => "shortcut-move-to-beginning-of-line",
            KeyboardOperation::MoveToEndOfLine => "shortcut-move-to-end-of-line",
            KeyboardOperation::MoveForwardOneCharacter => "shortcut-move-forward-one-character",
            KeyboardOperation::MoveBackwardOneCharacter => "shortcut-move-backward-one-character",
            KeyboardOperation::MoveToNextLine => "shortcut-move-to-next-line",
            KeyboardOperation::MoveToPreviousLine => "shortcut-move-to-previous-line",
            KeyboardOperation::MoveForwardOneWord => "shortcut-move-forward-one-word",
            KeyboardOperation::MoveBackwardOneWord => "shortcut-move-backward-one-word",
            KeyboardOperation::MoveToBeginningOfSentence => {
                "shortcut-move-to-beginning-of-sentence"
            }
            KeyboardOperation::MoveToEndOfSentence => "shortcut-move-to-end-of-sentence",
            KeyboardOperation::ScrollDownOneScreen => "shortcut-scroll-down-one-screen",
            KeyboardOperation::ScrollUpOneScreen => "shortcut-scroll-up-one-screen",
            KeyboardOperation::RecenterScreenOnCursor => "shortcut-recenter-screen-on-cursor",
            KeyboardOperation::MoveToBeginningOfDocument => {
                "shortcut-move-to-beginning-of-document"
            }
            KeyboardOperation::MoveToEndOfDocument => "shortcut-move-to-end-of-document",
            KeyboardOperation::MoveToBeginningOfParagraph => {
                "shortcut-move-to-beginning-of-paragraph"
            }
            KeyboardOperation::MoveToEndOfParagraph => "shortcut-move-to-end-of-paragraph",
            KeyboardOperation::GoToLineNumber => "shortcut-go-to-line-number",
            KeyboardOperation::MoveToMatchingParenthesis => "shortcut-move-to-matching-parenthesis",
            KeyboardOperation::DeleteCharacterForward => "shortcut-delete-character-forward",
            KeyboardOperation::DeleteCharacterBackward => "shortcut-delete-character-backward",
            KeyboardOperation::DeleteWordForward => "shortcut-delete-word-forward",
            KeyboardOperation::DeleteWordBackward => "shortcut-delete-word-backward",
            KeyboardOperation::DeleteToEndOfLine => "shortcut-delete-to-end-of-line",
            KeyboardOperation::Cut => "shortcut-cut",
            KeyboardOperation::Copy => "shortcut-copy",
            KeyboardOperation::Paste => "shortcut-paste",
            KeyboardOperation::CycleThroughClipboard => "shortcut-cycle-through-clipboard",
            KeyboardOperation::TransposeCharacters => "shortcut-transpose-characters",
            KeyboardOperation::TransposeWords => "shortcut-transpose-words",
            KeyboardOperation::Undo => "shortcut-undo",
            KeyboardOperation::Redo => "shortcut-redo",
            KeyboardOperation::OpenNewLine => "shortcut-open-new-line",
            KeyboardOperation::IndentOrComplete => "shortcut-indent-or-complete",
            KeyboardOperation::MoveToNextField => "shortcut-move-to-next-field",
            KeyboardOperation::MoveToPreviousField => "shortcut-move-to-previous-field",
            KeyboardOperation::DeleteToBeginningOfLine => "shortcut-delete-to-beginning-of-line",
            KeyboardOperation::DismissOverlay => "shortcut-dismiss-overlay",
            KeyboardOperation::ToggleInsertMode => "shortcut-toggle-insert-mode",
            KeyboardOperation::IncrementValue => "shortcut-increment-value",
            KeyboardOperation::DecrementValue => "shortcut-decrement-value",
            KeyboardOperation::UppercaseWord => "shortcut-uppercase-word",
            KeyboardOperation::LowercaseWord => "shortcut-lowercase-word",
            KeyboardOperation::CapitalizeWord => "shortcut-capitalize-word",
            KeyboardOperation::JustifyParagraph => "shortcut-justify-paragraph",
            KeyboardOperation::JoinLines => "shortcut-join-lines",
            KeyboardOperation::MoveToNextSnapshot => "shortcut-move-to-next-snapshot",
            KeyboardOperation::MoveToPreviousSnapshot => "shortcut-move-to-previous-snapshot",
            KeyboardOperation::Bold => "shortcut-bold",
            KeyboardOperation::Italic => "shortcut-italic",
            KeyboardOperation::Underline => "shortcut-underline",
            KeyboardOperation::ToggleComment => "shortcut-toggle-comment",
            KeyboardOperation::DuplicateLineSelection => "shortcut-duplicate-line-selection",
            KeyboardOperation::MoveLineUp => "shortcut-move-line-up",
            KeyboardOperation::MoveLineDown => "shortcut-move-line-down",
            KeyboardOperation::IndentRegion => "shortcut-indent-region",
            KeyboardOperation::DedentRegion => "shortcut-dedent-region",
            KeyboardOperation::IncrementalSearchForward => "shortcut-incremental-search-forward",
            KeyboardOperation::IncrementalSearchBackward => "shortcut-incremental-search-backward",
            KeyboardOperation::FindAndReplace => "shortcut-find-and-replace",
            KeyboardOperation::FindAndReplaceWithRegex => "shortcut-find-and-replace-with-regex",
            KeyboardOperation::FindNext => "shortcut-find-next",
            KeyboardOperation::FindPrevious => "shortcut-find-previous",
            KeyboardOperation::SetMark => "shortcut-set-mark",
            KeyboardOperation::SelectAll => "shortcut-select-all",
            KeyboardOperation::SelectWordUnderCursor => "shortcut-select-word-under-cursor",
            KeyboardOperation::NavigateUp => "shortcut-navigate-up",
            KeyboardOperation::NavigateDown => "shortcut-navigate-down",
            KeyboardOperation::NavigateLeft => "shortcut-navigate-left",
            KeyboardOperation::NavigateRight => "shortcut-navigate-right",
            KeyboardOperation::DraftNewTask => "shortcut-draft-new-task",
            KeyboardOperation::NewConversation => "shortcut-new-conversation",
            KeyboardOperation::ShowLaunchOptions => "shortcut-show-launch-options",
            KeyboardOperation::LaunchAndFocus => "shortcut-launch-and-focus",
            KeyboardOperation::LaunchInSplitView => "shortcut-launch-in-split-view",
            KeyboardOperation::LaunchInSplitViewAndFocus => {
                "shortcut-launch-in-split-view-and-focus"
            }
            KeyboardOperation::LaunchInHorizontalSplit => "shortcut-launch-in-horizontal-split",
            KeyboardOperation::LaunchInVerticalSplit => "shortcut-launch-in-vertical-split",
            KeyboardOperation::ActivateCurrentItem => "shortcut-activate-current-item",
            KeyboardOperation::DeleteCurrentTask => "shortcut-delete-current-task",
            KeyboardOperation::ShareSession => "shortcut-share-session",
            KeyboardOperation::OpenAccountLimits => "shortcut-open-account-limits",
            KeyboardOperation::FocusDashboard => "shortcut-focus-dashboard",
            KeyboardOperation::CloseSessionToDashboard => "shortcut-close-session-to-dashboard",
            KeyboardOperation::OpenRepositorySwitcher => "shortcut-open-repository-switcher",
            KeyboardOperation::OpenBranchSwitcher => "shortcut-open-branch-switcher",
            KeyboardOperation::ToggleContextSidebar => "shortcut-toggle-context-sidebar",
            KeyboardOperation::CycleVerbosity => "shortcut-cycle-verbosity",
            KeyboardOperation::ShowContextBreakdown => "shortcut-show-context-breakdown",
            KeyboardOperation::ShowCostBreakdown => "shortcut-show-cost-breakdown",
            KeyboardOperation::ShowVersionPopup => "shortcut-show-version-popup",
            KeyboardOperation::ShowAccountPopup => "shortcut-show-account-popup",
            KeyboardOperation::ToggleRealCost => "shortcut-toggle-real-cost",
            KeyboardOperation::ToggleAgentActivityUi => "shortcut-toggle-agent-activity-ui",
            KeyboardOperation::OpenViewSwitcher => "shortcut-open-view-switcher",
            KeyboardOperation::ShowExecutionFollower => "shortcut-show-execution-follower",
            KeyboardOperation::AhLeader => "shortcut-ah-leader",
            KeyboardOperation::OpenCommandPalette => "shortcut-open-command-palette",
            KeyboardOperation::SwitchToAhTui => "shortcut-switch-to-ah-tui",
            KeyboardOperation::OpenWorkspaceTerminal => "shortcut-open-workspace-terminal",
            KeyboardOperation::OpenWorkspaceChanges => "shortcut-open-workspace-changes",
            KeyboardOperation::OpenWorkspaceEditor => "shortcut-open-workspace-editor",
            KeyboardOperation::OpenNewWorkspaceTerminal => "shortcut-open-new-workspace-terminal",
            KeyboardOperation::OpenNewWorkspaceChanges => "shortcut-open-new-workspace-changes",
            KeyboardOperation::OpenNewWorkspaceEditor => "shortcut-open-new-workspace-editor",
            KeyboardOperation::InboxNext => "shortcut-inbox-next",
            KeyboardOperation::InboxPrev => "shortcut-inbox-prev",
            KeyboardOperation::ShowRecordedChanges => "shortcut-show-recorded-changes",
            KeyboardOperation::ScrollUpThreeLines => "shortcut-scroll-up-three-lines",
            KeyboardOperation::ScrollDownThreeLines => "shortcut-scroll-down-three-lines",
            // AH Multiplexer - Pane Operations
            KeyboardOperation::MuxSplitHorizontal => "shortcut-mux-split-horizontal",
            KeyboardOperation::MuxSplitVertical => "shortcut-mux-split-vertical",
            KeyboardOperation::MuxFocusLeft => "shortcut-mux-focus-left",
            KeyboardOperation::MuxFocusRight => "shortcut-mux-focus-right",
            KeyboardOperation::MuxFocusUp => "shortcut-mux-focus-up",
            KeyboardOperation::MuxFocusDown => "shortcut-mux-focus-down",
            KeyboardOperation::MuxCloseFocusedPane => "shortcut-mux-close-focused-pane",
            KeyboardOperation::MuxToggleZoom => "shortcut-mux-toggle-zoom",
            // AH Multiplexer - Tab Operations
            KeyboardOperation::MuxNewTab => "shortcut-mux-new-tab",
            KeyboardOperation::MuxCloseTab => "shortcut-mux-close-tab",
            KeyboardOperation::MuxNextTab => "shortcut-mux-next-tab",
            KeyboardOperation::MuxPreviousTab => "shortcut-mux-previous-tab",
            KeyboardOperation::MuxSwitchToTab1 => "shortcut-mux-switch-to-tab-1",
            KeyboardOperation::MuxSwitchToTab2 => "shortcut-mux-switch-to-tab-2",
            KeyboardOperation::MuxSwitchToTab3 => "shortcut-mux-switch-to-tab-3",
            KeyboardOperation::MuxSwitchToTab4 => "shortcut-mux-switch-to-tab-4",
            KeyboardOperation::MuxSwitchToTab5 => "shortcut-mux-switch-to-tab-5",
            KeyboardOperation::MuxSwitchToTab6 => "shortcut-mux-switch-to-tab-6",
            KeyboardOperation::MuxSwitchToTab7 => "shortcut-mux-switch-to-tab-7",
            KeyboardOperation::MuxSwitchToTab8 => "shortcut-mux-switch-to-tab-8",
            KeyboardOperation::MuxSwitchToTab9 => "shortcut-mux-switch-to-tab-9",
        }
    }

    /// Get the default English description for this operation
    /// The operation's description, as the TUI shows it in its shortcut help
    /// and hints: a `tui` message (specs/Localization.md § TUI).
    pub fn description(&self) -> ah_l10n::Msg {
        use crate::l10n::msg::tui;
        match self {
            KeyboardOperation::MoveToBeginningOfLine => tui::keyboard_move_to_beginning_of_line(),
            KeyboardOperation::MoveToEndOfLine => tui::keyboard_move_to_end_of_line(),
            KeyboardOperation::MoveForwardOneCharacter => {
                tui::keyboard_move_forward_one_character()
            }
            KeyboardOperation::MoveBackwardOneCharacter => {
                tui::keyboard_move_backward_one_character()
            }
            KeyboardOperation::MoveToNextLine => tui::keyboard_move_to_next_line(),
            KeyboardOperation::MoveToPreviousLine => tui::keyboard_move_to_previous_line(),
            KeyboardOperation::MoveForwardOneWord => tui::keyboard_move_forward_one_word(),
            KeyboardOperation::MoveBackwardOneWord => tui::keyboard_move_backward_one_word(),
            KeyboardOperation::MoveToBeginningOfSentence => {
                tui::keyboard_move_to_beginning_of_sentence()
            }
            KeyboardOperation::MoveToEndOfSentence => tui::keyboard_move_to_end_of_sentence(),
            KeyboardOperation::ScrollDownOneScreen => tui::keyboard_scroll_down_one_screen(),
            KeyboardOperation::ScrollUpOneScreen => tui::keyboard_scroll_up_one_screen(),
            KeyboardOperation::RecenterScreenOnCursor => tui::keyboard_recenter_screen_on_cursor(),
            KeyboardOperation::MoveToBeginningOfDocument => {
                tui::keyboard_move_to_beginning_of_document()
            }
            KeyboardOperation::MoveToEndOfDocument => tui::keyboard_move_to_end_of_document(),
            KeyboardOperation::MoveToBeginningOfParagraph => {
                tui::keyboard_move_to_beginning_of_paragraph()
            }
            KeyboardOperation::MoveToEndOfParagraph => tui::keyboard_move_to_end_of_paragraph(),
            KeyboardOperation::GoToLineNumber => tui::keyboard_go_to_line_number(),
            KeyboardOperation::MoveToMatchingParenthesis => {
                tui::keyboard_move_to_matching_parenthesis()
            }
            KeyboardOperation::DeleteCharacterForward => tui::keyboard_delete_character_forward(),
            KeyboardOperation::DeleteCharacterBackward => tui::keyboard_delete_character_backward(),
            KeyboardOperation::DeleteWordForward => tui::keyboard_delete_word_forward(),
            KeyboardOperation::DeleteWordBackward => tui::keyboard_delete_word_backward(),
            KeyboardOperation::DeleteToEndOfLine => tui::keyboard_delete_to_end_of_line(),
            KeyboardOperation::Cut => tui::keyboard_cut(),
            KeyboardOperation::Copy => tui::keyboard_copy(),
            KeyboardOperation::Paste => tui::keyboard_paste(),
            KeyboardOperation::CycleThroughClipboard => tui::keyboard_cycle_through_clipboard(),
            KeyboardOperation::TransposeCharacters => tui::keyboard_transpose_characters(),
            KeyboardOperation::TransposeWords => tui::keyboard_transpose_words(),
            KeyboardOperation::Undo => tui::keyboard_undo(),
            KeyboardOperation::Redo => tui::keyboard_redo(),
            KeyboardOperation::OpenNewLine => tui::keyboard_open_new_line(),
            KeyboardOperation::IndentOrComplete => tui::keyboard_indent_or_complete(),
            KeyboardOperation::MoveToNextField => tui::keyboard_move_to_next_field(),
            KeyboardOperation::MoveToPreviousField => tui::keyboard_move_to_previous_field(),
            KeyboardOperation::DeleteToBeginningOfLine => {
                tui::keyboard_delete_to_beginning_of_line()
            }
            KeyboardOperation::DismissOverlay => tui::keyboard_dismiss_overlay(),
            KeyboardOperation::ToggleInsertMode => tui::keyboard_toggle_insert_mode(),
            KeyboardOperation::IncrementValue => tui::keyboard_increment_value(),
            KeyboardOperation::DecrementValue => tui::keyboard_decrement_value(),
            KeyboardOperation::UppercaseWord => tui::keyboard_uppercase_word(),
            KeyboardOperation::LowercaseWord => tui::keyboard_lowercase_word(),
            KeyboardOperation::CapitalizeWord => tui::keyboard_capitalize_word(),
            KeyboardOperation::JustifyParagraph => tui::keyboard_justify_paragraph(),
            KeyboardOperation::JoinLines => tui::keyboard_join_lines(),
            KeyboardOperation::MoveToNextSnapshot => tui::keyboard_move_to_next_snapshot(),
            KeyboardOperation::MoveToPreviousSnapshot => tui::keyboard_move_to_previous_snapshot(),
            KeyboardOperation::Bold => tui::keyboard_bold(),
            KeyboardOperation::Italic => tui::keyboard_italic(),
            KeyboardOperation::Underline => tui::keyboard_underline(),
            KeyboardOperation::ToggleComment => tui::keyboard_toggle_comment(),
            KeyboardOperation::DuplicateLineSelection => tui::keyboard_duplicate_line_selection(),
            KeyboardOperation::MoveLineUp => tui::keyboard_move_line_up(),
            KeyboardOperation::MoveLineDown => tui::keyboard_move_line_down(),
            KeyboardOperation::IndentRegion => tui::keyboard_indent_region(),
            KeyboardOperation::DedentRegion => tui::keyboard_dedent_region(),
            KeyboardOperation::IncrementalSearchForward => {
                tui::keyboard_incremental_search_forward()
            }
            KeyboardOperation::IncrementalSearchBackward => {
                tui::keyboard_incremental_search_backward()
            }
            KeyboardOperation::FindAndReplace => tui::keyboard_find_and_replace(),
            KeyboardOperation::FindAndReplaceWithRegex => {
                tui::keyboard_find_and_replace_with_regex()
            }
            KeyboardOperation::FindNext => tui::keyboard_find_next(),
            KeyboardOperation::FindPrevious => tui::keyboard_find_previous(),
            KeyboardOperation::SetMark => tui::keyboard_set_mark(),
            KeyboardOperation::SelectAll => tui::keyboard_select_all(),
            KeyboardOperation::SelectWordUnderCursor => tui::keyboard_select_word_under_cursor(),
            KeyboardOperation::NavigateUp => tui::keyboard_navigate_up(),
            KeyboardOperation::NavigateDown => tui::keyboard_navigate_down(),
            KeyboardOperation::NavigateLeft => tui::keyboard_navigate_left(),
            KeyboardOperation::NavigateRight => tui::keyboard_navigate_right(),
            KeyboardOperation::DraftNewTask => tui::keyboard_draft_new_task(),
            KeyboardOperation::NewConversation => tui::keyboard_new_conversation(),
            KeyboardOperation::ShowLaunchOptions => tui::keyboard_show_launch_options(),
            KeyboardOperation::LaunchAndFocus => tui::keyboard_launch_and_focus(),
            KeyboardOperation::LaunchInSplitView => tui::keyboard_launch_in_split_view(),
            KeyboardOperation::LaunchInSplitViewAndFocus => {
                tui::keyboard_launch_in_split_view_and_focus()
            }
            KeyboardOperation::LaunchInHorizontalSplit => {
                tui::keyboard_launch_in_horizontal_split()
            }
            KeyboardOperation::LaunchInVerticalSplit => tui::keyboard_launch_in_vertical_split(),
            KeyboardOperation::ActivateCurrentItem => tui::keyboard_activate_current_item(),
            KeyboardOperation::DeleteCurrentTask => tui::keyboard_delete_current_task(),
            KeyboardOperation::ShareSession => tui::keyboard_share_session(),
            KeyboardOperation::OpenAccountLimits => tui::keyboard_open_account_limits(),
            KeyboardOperation::FocusDashboard => tui::keyboard_focus_dashboard(),
            KeyboardOperation::CloseSessionToDashboard => {
                tui::keyboard_close_session_to_dashboard()
            }
            KeyboardOperation::OpenRepositorySwitcher => tui::keyboard_open_repository_switcher(),
            KeyboardOperation::OpenBranchSwitcher => tui::keyboard_open_branch_switcher(),
            KeyboardOperation::ToggleContextSidebar => tui::keyboard_toggle_context_sidebar(),
            KeyboardOperation::CycleVerbosity => tui::keyboard_cycle_verbosity(),
            KeyboardOperation::ShowContextBreakdown => tui::keyboard_show_context_breakdown(),
            KeyboardOperation::ShowCostBreakdown => tui::keyboard_show_cost_breakdown(),
            KeyboardOperation::ShowVersionPopup => tui::keyboard_show_version_popup(),
            KeyboardOperation::ShowAccountPopup => tui::keyboard_show_account_popup(),
            KeyboardOperation::ToggleRealCost => tui::keyboard_toggle_real_cost(),
            KeyboardOperation::ToggleAgentActivityUi => tui::keyboard_toggle_agent_activity_ui(),
            KeyboardOperation::OpenViewSwitcher => tui::keyboard_open_view_switcher(),
            KeyboardOperation::ShowExecutionFollower => tui::keyboard_show_execution_follower(),
            KeyboardOperation::AhLeader => tui::keyboard_ah_leader(),
            KeyboardOperation::OpenCommandPalette => tui::keyboard_open_command_palette(),
            KeyboardOperation::SwitchToAhTui => tui::keyboard_switch_to_ah_tui(),
            KeyboardOperation::OpenWorkspaceTerminal => tui::keyboard_open_workspace_terminal(),
            KeyboardOperation::OpenWorkspaceChanges => tui::keyboard_open_workspace_changes(),
            KeyboardOperation::OpenWorkspaceEditor => tui::keyboard_open_workspace_editor(),
            KeyboardOperation::OpenNewWorkspaceTerminal => {
                tui::keyboard_open_new_workspace_terminal()
            }
            KeyboardOperation::OpenNewWorkspaceChanges => {
                tui::keyboard_open_new_workspace_changes()
            }
            KeyboardOperation::OpenNewWorkspaceEditor => tui::keyboard_open_new_workspace_editor(),
            KeyboardOperation::InboxNext => tui::keyboard_inbox_next(),
            KeyboardOperation::InboxPrev => tui::keyboard_inbox_prev(),
            KeyboardOperation::ShowRecordedChanges => tui::keyboard_show_recorded_changes(),
            KeyboardOperation::ScrollUpThreeLines => tui::keyboard_scroll_up_three_lines(),
            KeyboardOperation::ScrollDownThreeLines => tui::keyboard_scroll_down_three_lines(),
            KeyboardOperation::MuxSplitHorizontal => tui::keyboard_mux_split_horizontal(),
            KeyboardOperation::MuxSplitVertical => tui::keyboard_mux_split_vertical(),
            KeyboardOperation::MuxFocusLeft => tui::keyboard_mux_focus_left(),
            KeyboardOperation::MuxFocusRight => tui::keyboard_mux_focus_right(),
            KeyboardOperation::MuxFocusUp => tui::keyboard_mux_focus_up(),
            KeyboardOperation::MuxFocusDown => tui::keyboard_mux_focus_down(),
            KeyboardOperation::MuxCloseFocusedPane => tui::keyboard_mux_close_focused_pane(),
            KeyboardOperation::MuxToggleZoom => tui::keyboard_mux_toggle_zoom(),
            KeyboardOperation::MuxNewTab => tui::keyboard_mux_new_tab(),
            KeyboardOperation::MuxCloseTab => tui::keyboard_mux_close_tab(),
            KeyboardOperation::MuxNextTab => tui::keyboard_mux_next_tab(),
            KeyboardOperation::MuxPreviousTab => tui::keyboard_mux_previous_tab(),
            KeyboardOperation::MuxSwitchToTab1 => tui::keyboard_mux_switch_to_tab1(),
            KeyboardOperation::MuxSwitchToTab2 => tui::keyboard_mux_switch_to_tab2(),
            KeyboardOperation::MuxSwitchToTab3 => tui::keyboard_mux_switch_to_tab3(),
            KeyboardOperation::MuxSwitchToTab4 => tui::keyboard_mux_switch_to_tab4(),
            KeyboardOperation::MuxSwitchToTab5 => tui::keyboard_mux_switch_to_tab5(),
            KeyboardOperation::MuxSwitchToTab6 => tui::keyboard_mux_switch_to_tab6(),
            KeyboardOperation::MuxSwitchToTab7 => tui::keyboard_mux_switch_to_tab7(),
            KeyboardOperation::MuxSwitchToTab8 => tui::keyboard_mux_switch_to_tab8(),
            KeyboardOperation::MuxSwitchToTab9 => tui::keyboard_mux_switch_to_tab9(),
        }
    }

    /// The description in English, for surfaces that stay English (the
    /// CLIs, under D-L10N-2 A). The `tui` catalog's English text is the one
    /// source, so the two cannot drift.
    pub fn english_description(&self) -> String {
        crate::l10n::english().format(&self.description())
    }
}

/// The key code crossterm reports, with `CONTROL`, for the control character
/// 0x1E (`Ctrl+^`, typed as `Ctrl+6` on most keyboards). crossterm decodes the
/// C0 bytes 0x1C..=0x1F as `Ctrl+4`..`Ctrl+7`
/// (<https://github.com/crossterm-rs/crossterm/blob/0.28.1/src/event/sys/unix/parse.rs>).
/// A matcher for either spelling is stored with this code and displays as
/// `Ctrl+^` (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ2).
pub const CTRL_CARET_CODE: char = '6';

/// Enhanced key matcher with support for required/optional modifiers
#[derive(Debug, Clone, PartialEq)]
pub struct KeyMatcher {
    pub code: ratatui::crossterm::event::KeyCode,
    pub required: ratatui::crossterm::event::KeyModifiers,
    pub optional: ratatui::crossterm::event::KeyModifiers,
    pub char_lower: Option<char>,
}

impl KeyMatcher {
    /// Create a new key matcher
    pub fn new(
        code: ratatui::crossterm::event::KeyCode,
        required: ratatui::crossterm::event::KeyModifiers,
        optional: ratatui::crossterm::event::KeyModifiers,
        char_lower: Option<char>,
    ) -> Self {
        Self {
            code,
            required,
            optional,
            char_lower,
        }
    }

    // Display impl provided below

    /// Check if this matcher matches a crossterm KeyEvent
    pub fn matches(&self, event: &ratatui::crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};

        // Check key code first
        if !self.matches_code(&event.code) {
            return false;
        }

        // Special handling for cursor movement keys: allow SHIFT for text selection
        let is_cursor_key = matches!(
            event.code,
            KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::PageUp
                | KeyCode::PageDown
        );

        // Check modifiers
        for modifier in [
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SHIFT,
            KeyModifiers::SUPER,
        ] {
            let required = self.required.contains(modifier);
            let optional = self.optional.contains(modifier)
                || (modifier == KeyModifiers::SHIFT && is_cursor_key);
            let present = event.modifiers.contains(modifier);

            if required && !present {
                return false;
            }
            if !required && !optional && present {
                return false;
            }
        }

        true
    }

    /// Whether this matcher is `Ctrl+^` (0x1E), see [`CTRL_CARET_CODE`].
    pub fn is_ctrl_caret(&self) -> bool {
        self.code == ratatui::crossterm::event::KeyCode::Char(CTRL_CARET_CODE)
            && self.required.contains(ratatui::crossterm::event::KeyModifiers::CONTROL)
    }

    fn matches_code(&self, code: &ratatui::crossterm::event::KeyCode) -> bool {
        use crossterm::event::KeyCode;

        // Legacy terminals send 0x1E for Ctrl+^, which crossterm reports as
        // `Char('6')`; a terminal speaking the kitty keyboard protocol reports
        // the key as `Char('^')` instead. Both are the same key.
        if self.is_ctrl_caret() {
            return matches!(code, KeyCode::Char(CTRL_CARET_CODE) | KeyCode::Char('^'));
        }

        match (&self.code, code) {
            (KeyCode::Char(expected), KeyCode::Char(actual)) => {
                if let Some(lower) = self.char_lower {
                    actual.to_ascii_lowercase() == lower
                } else {
                    actual == expected
                }
            }
            // Special handling: Tab matches both Tab and BackTab
            (KeyCode::Tab, KeyCode::Tab | KeyCode::BackTab) => true,
            (KeyCode::BackTab, KeyCode::Tab | KeyCode::BackTab) => true,
            _ => self.code == *code,
        }
    }
}

/// Operation definition with platform-specific defaults
#[derive(Debug, Clone)]
pub struct KeyboardOperationDefinition {
    pub operation: KeyboardOperation,
    pub defaults: Vec<String>,
}

impl KeyboardOperationDefinition {
    pub fn new(operation: KeyboardOperation, defaults: Vec<String>) -> Self {
        Self {
            operation,
            defaults,
        }
    }

    pub fn get_defaults(&self, _platform: Platform) -> &[String] {
        &self.defaults
    }
}

/// Collection of parsed key bindings for an operation
#[derive(Debug, Clone, PartialEq)]
pub struct KeyboardShortcut {
    pub operation: KeyboardOperation,
    pub bindings: Vec<KeyMatcher>,
}

impl KeyboardShortcut {
    /// Create a new keyboard shortcut
    pub fn new(operation: KeyboardOperation, bindings: Vec<KeyMatcher>) -> Self {
        Self {
            operation,
            bindings,
        }
    }

    /// Check if any of the bindings match the given KeyEvent
    pub fn matches(&self, event: &ratatui::crossterm::event::KeyEvent) -> bool {
        self.bindings.iter().any(|matcher| matcher.matches(event))
    }

    /// Get display strings for all bindings
    pub fn display_strings(&self) -> Vec<String> {
        self.bindings.iter().map(|matcher| matcher.to_string()).collect()
    }
}

/// Enhanced error handling for keyboard shortcut parsing
#[derive(Debug, thiserror::Error)]
pub enum KeyboardShortcutError {
    #[error("shortcut must contain a key code, e.g. 'Enter' or 'Ctrl+Enter'")]
    MissingKey,
    #[error("unsupported modifier '{0}' - supported modifiers: Ctrl, Alt, Shift, Cmd, Option")]
    UnsupportedModifier(String),
    #[error("unsupported key token '{0}'")]
    UnsupportedKey(String),
    #[error("invalid key binding format: {0}")]
    InvalidFormat(String),
}

/// Enhanced keyboard shortcut configuration with matcher support
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyBinding {
    pub key: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool, // Cmd on Mac, Windows key on Windows
}

impl KeyBinding {
    /// Parse a key binding from string format like "C-a", "Home", "Cmd+Left", etc.
    /// Supports both Emacs-style (C-a) and GUI-style (Ctrl+A) notation
    pub fn from_string(s: &str) -> Result<Self, KeyboardShortcutError> {
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut super_key = false;

        // Parse modifiers - support multiple formats for better UX
        let lower = s.to_lowercase();
        ctrl |= lower.contains("c-") || lower.contains("ctrl+") || lower.contains("control+");
        alt |= lower.contains("m-")
            || lower.contains("alt+")
            || lower.contains("option+")
            || lower.contains("opt+");
        super_key |= lower.contains("cmd+")
            || lower.contains("super+")
            || lower.contains("meta+")
            || lower.contains("win+");
        shift |= lower.contains("shift+") || lower.contains("s-");

        // Extract the key part (everything after the last + or -)
        let key = if let Some(last_plus) = s.rfind('+') {
            s[last_plus + 1..].to_string()
        } else if let Some(last_dash) = s.rfind('-') {
            s[last_dash + 1..].to_string()
        } else {
            s.to_string()
        };

        if key.is_empty() {
            return Err(KeyboardShortcutError::MissingKey);
        }

        Ok(KeyBinding {
            key,
            ctrl,
            alt,
            shift,
            super_key,
        })
    }

    // Display impl provided below

    /// Convert to a KeyMatcher for advanced matching
    pub fn to_matcher(&self) -> Result<KeyMatcher, KeyboardShortcutError> {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};

        let (code, char_lower) = self.parse_key_token()?;
        // `Ctrl+^` and `Ctrl+6` name the same key: the control character 0x1E,
        // which crossterm reports as `Char('6')` + `CONTROL` (see
        // `CTRL_CARET_CODE`). Normalize to that form so either spelling matches
        // what the terminal sends.
        let code = if self.ctrl && code == KeyCode::Char('^') {
            KeyCode::Char(CTRL_CARET_CODE)
        } else {
            code
        };
        let mut required = KeyModifiers::empty();
        let mut optional = KeyModifiers::empty();

        // Set required modifiers
        if self.ctrl {
            required |= KeyModifiers::CONTROL;
        }
        if self.alt {
            required |= KeyModifiers::ALT;
        }
        if self.shift {
            required |= KeyModifiers::SHIFT;
        }
        if self.super_key {
            required |= KeyModifiers::SUPER;
        }

        // For character keys, shift is optional (allows case-insensitive matching)
        if matches!(code, KeyCode::Char(_)) && !self.shift {
            optional |= KeyModifiers::SHIFT;
        }

        Ok(KeyMatcher::new(code, required, optional, char_lower))
    }

    /// Parse the key token into KeyCode and optional lowercase character
    fn parse_key_token(
        &self,
    ) -> Result<(ratatui::crossterm::event::KeyCode, Option<char>), KeyboardShortcutError> {
        use crossterm::event::KeyCode;

        let token = &self.key;
        let lower = token.to_lowercase();

        let (code, char_lower) = match lower.as_str() {
            "enter" | "return" => (KeyCode::Enter, None),
            "tab" => (KeyCode::Tab, None),
            "esc" | "escape" => (KeyCode::Esc, None),
            "space" => (KeyCode::Char(' '), None),
            "backspace" => (KeyCode::Backspace, None),
            "delete" | "del" => (KeyCode::Delete, None),
            "up" => (KeyCode::Up, None),
            "down" => (KeyCode::Down, None),
            "left" => (KeyCode::Left, None),
            "right" => (KeyCode::Right, None),
            "home" => (KeyCode::Home, None),
            "end" => (KeyCode::End, None),
            "pageup" | "page-up" | "pgup" => (KeyCode::PageUp, None),
            "pagedown" | "page-down" | "pgdown" => (KeyCode::PageDown, None),
            // Function keys: f1..f24
            s if s.starts_with('f') && s[1..].parse::<u8>().is_ok() => {
                let n: u8 = s[1..].parse().unwrap();
                if (1..=24).contains(&n) {
                    (KeyCode::F(n), None)
                } else {
                    return Err(KeyboardShortcutError::UnsupportedKey(token.clone()));
                }
            }
            _ => {
                // Single character
                let mut chars = token.chars();
                let first = chars
                    .next()
                    .ok_or_else(|| KeyboardShortcutError::UnsupportedKey(token.clone()))?;
                if chars.next().is_some() {
                    return Err(KeyboardShortcutError::UnsupportedKey(token.clone()));
                }

                let lower_char = if first.is_ascii_alphabetic() {
                    Some(first.to_ascii_lowercase())
                } else {
                    None
                };

                (KeyCode::Char(first), lower_char)
            }
        };

        Ok((code, char_lower))
    }

    /// Check if this key binding matches a crossterm KeyEvent
    pub fn matches(&self, event: &ratatui::crossterm::event::KeyEvent) -> bool {
        match self.to_matcher() {
            Ok(matcher) => matcher.matches(event),
            Err(_) => false,
        }
    }
}

/// Keyboard shortcut configuration
///
/// Maps keyboard operations to their key bindings. All fields are optional
/// and will use default values when not specified in configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct KeymapConfig {
    pub meta_key: Option<MetaKey>,
    // Cursor Movement
    pub move_to_beginning_of_line: Option<Vec<KeyMatcher>>,
    pub move_to_end_of_line: Option<Vec<KeyMatcher>>,
    pub move_forward_one_character: Option<Vec<KeyMatcher>>,
    pub move_backward_one_character: Option<Vec<KeyMatcher>>,
    pub move_to_next_line: Option<Vec<KeyMatcher>>,
    pub move_to_next_field: Option<Vec<KeyMatcher>>,
    pub move_to_previous_field: Option<Vec<KeyMatcher>>,
    pub dismiss_overlay: Option<Vec<KeyMatcher>>,
    pub select_word_under_cursor: Option<Vec<KeyMatcher>>,
    pub move_to_previous_line: Option<Vec<KeyMatcher>>,
    pub move_forward_one_word: Option<Vec<KeyMatcher>>,
    pub move_backward_one_word: Option<Vec<KeyMatcher>>,
    pub move_to_beginning_of_sentence: Option<Vec<KeyMatcher>>,
    pub move_to_end_of_sentence: Option<Vec<KeyMatcher>>,
    pub scroll_down_one_screen: Option<Vec<KeyMatcher>>,
    pub scroll_up_one_screen: Option<Vec<KeyMatcher>>,
    pub recenter_screen_on_cursor: Option<Vec<KeyMatcher>>,
    pub move_to_beginning_of_document: Option<Vec<KeyMatcher>>,
    pub move_to_end_of_document: Option<Vec<KeyMatcher>>,
    pub move_to_beginning_of_paragraph: Option<Vec<KeyMatcher>>,
    pub move_to_end_of_paragraph: Option<Vec<KeyMatcher>>,
    pub go_to_line_number: Option<Vec<KeyMatcher>>,
    pub move_to_matching_parenthesis: Option<Vec<KeyMatcher>>,
    // Delete Operations
    pub delete_character_forward: Option<Vec<KeyMatcher>>,
    pub delete_character_backward: Option<Vec<KeyMatcher>>,
    pub delete_word_forward: Option<Vec<KeyMatcher>>,
    pub delete_word_backward: Option<Vec<KeyMatcher>>,
    pub delete_to_end_of_line: Option<Vec<KeyMatcher>>,
    pub delete_to_beginning_of_line: Option<Vec<KeyMatcher>>,
    // Clipboard Operations
    pub cut: Option<Vec<KeyMatcher>>,
    pub copy: Option<Vec<KeyMatcher>>,
    pub paste: Option<Vec<KeyMatcher>>,
    pub cycle_through_clipboard: Option<Vec<KeyMatcher>>,
    // Transpose Operations
    pub transpose_characters: Option<Vec<KeyMatcher>>,
    pub transpose_words: Option<Vec<KeyMatcher>>,
    // Undo/Redo
    pub undo: Option<Vec<KeyMatcher>>,
    pub redo: Option<Vec<KeyMatcher>>,
    // Editing
    pub open_new_line: Option<Vec<KeyMatcher>>,
    pub indent_or_complete: Option<Vec<KeyMatcher>>,
    pub toggle_insert_mode: Option<Vec<KeyMatcher>>,
    // Case Conversion
    pub uppercase_word: Option<Vec<KeyMatcher>>,
    pub lowercase_word: Option<Vec<KeyMatcher>>,
    pub capitalize_word: Option<Vec<KeyMatcher>>,
    // Paragraph Operations
    pub justify_paragraph: Option<Vec<KeyMatcher>>,
    pub join_lines: Option<Vec<KeyMatcher>>,
    // Snapshot Navigation
    pub move_to_next_snapshot: Option<Vec<KeyMatcher>>,
    pub move_to_previous_snapshot: Option<Vec<KeyMatcher>>,
    // Formatting
    pub bold: Option<Vec<KeyMatcher>>,
    pub italic: Option<Vec<KeyMatcher>>,
    pub underline: Option<Vec<KeyMatcher>>,
    // Line Operations
    pub toggle_comment: Option<Vec<KeyMatcher>>,
    pub duplicate_line_selection: Option<Vec<KeyMatcher>>,
    pub move_line_up: Option<Vec<KeyMatcher>>,
    pub move_line_down: Option<Vec<KeyMatcher>>,
    pub indent_region: Option<Vec<KeyMatcher>>,
    pub dedent_region: Option<Vec<KeyMatcher>>,
    // Search Operations
    pub incremental_search_forward: Option<Vec<KeyMatcher>>,
    pub incremental_search_backward: Option<Vec<KeyMatcher>>,
    pub find_and_replace: Option<Vec<KeyMatcher>>,
    pub find_and_replace_with_regex: Option<Vec<KeyMatcher>>,
    pub find_next: Option<Vec<KeyMatcher>>,
    pub find_previous: Option<Vec<KeyMatcher>>,
    // Selection
    pub set_mark: Option<Vec<KeyMatcher>>,
    pub select_all: Option<Vec<KeyMatcher>>,
    // Value Adjustment
    pub increment_value: Option<Vec<KeyMatcher>>,
    pub decrement_value: Option<Vec<KeyMatcher>>,
    // Navigation
    pub navigate_up: Option<Vec<KeyMatcher>>,
    pub navigate_down: Option<Vec<KeyMatcher>>,
    pub navigate_left: Option<Vec<KeyMatcher>>,
    pub navigate_right: Option<Vec<KeyMatcher>>,
    // Task Operations
    pub draft_new_task: Option<Vec<KeyMatcher>>,
    pub new_conversation: Option<Vec<KeyMatcher>>,
    pub show_launch_options: Option<Vec<KeyMatcher>>,
    pub launch_and_focus: Option<Vec<KeyMatcher>>,
    pub launch_in_split_view: Option<Vec<KeyMatcher>>,
    pub launch_in_split_view_and_focus: Option<Vec<KeyMatcher>>,
    pub launch_in_horizontal_split: Option<Vec<KeyMatcher>>,
    pub launch_in_vertical_split: Option<Vec<KeyMatcher>>,
    pub activate_current_item: Option<Vec<KeyMatcher>>,
    pub delete_current_task: Option<Vec<KeyMatcher>>,
    pub share_session: Option<Vec<KeyMatcher>>,
    pub open_account_limits: Option<Vec<KeyMatcher>>,
    pub focus_dashboard: Option<Vec<KeyMatcher>>,
    pub close_session_to_dashboard: Option<Vec<KeyMatcher>>,
    // Global Navigation
    /// Open the global repository switcher modal (Ctrl+R)
    pub open_repository_switcher: Option<Vec<KeyMatcher>>,
    /// Open the global branch switcher modal (Ctrl+Shift+B)
    pub open_branch_switcher: Option<Vec<KeyMatcher>>,
    // Context Sidebar
    pub toggle_context_sidebar: Option<Vec<KeyMatcher>>,
    // The Agent Activity view's verbosity (AFP-AREQ4)
    pub cycle_verbosity: Option<Vec<KeyMatcher>>,
    // The context breakdown popup's follower (SVSB-AREQ3)
    pub show_context_breakdown: Option<Vec<KeyMatcher>>,
    // The cost popup and its checkbox (SVSB-AREQ6)
    pub show_cost_breakdown: Option<Vec<KeyMatcher>>,
    // The version popup's follower (SVSB-AREQ12)
    pub show_version_popup: Option<Vec<KeyMatcher>>,
    // The account popup's follower (SVSB-AREQ7)
    pub show_account_popup: Option<Vec<KeyMatcher>>,
    pub toggle_real_cost: Option<Vec<KeyMatcher>>,
    // Runtime native <-> Agent Activity UI switch (Session-Viewer-UI-Extensions M2)
    pub toggle_agent_activity_ui: Option<Vec<KeyMatcher>>,
    // Status-bar view switcher sub-menu + tool-execution follower (M3)
    pub open_view_switcher: Option<Vec<KeyMatcher>>,
    pub show_execution_follower: Option<Vec<KeyMatcher>>,
    /// The live recorder's leader key (`keys:ah-leader`, §6.0.5 LRK-AREQ2).
    pub ah_leader: Option<Vec<KeyMatcher>>,
    /// The leader's palette and switch followers (§6.0.5 LRK-AREQ3).
    pub open_command_palette: Option<Vec<KeyMatcher>>,
    pub switch_to_ah_tui: Option<Vec<KeyMatcher>>,
    // The workspace tools' followers and open-new commands (TWT-AREQ2)
    pub open_workspace_terminal: Option<Vec<KeyMatcher>>,
    pub open_workspace_changes: Option<Vec<KeyMatcher>>,
    pub open_workspace_editor: Option<Vec<KeyMatcher>>,
    pub open_new_workspace_terminal: Option<Vec<KeyMatcher>>,
    pub open_new_workspace_changes: Option<Vec<KeyMatcher>>,
    pub open_new_workspace_editor: Option<Vec<KeyMatcher>>,
    // Inbox navigation (`keys:inbox-next` / `keys:inbox-prev`)
    pub inbox_next: Option<Vec<KeyMatcher>>,
    pub inbox_prev: Option<Vec<KeyMatcher>>,
    // Session viewer: recorded changes and three-line scrolling
    pub show_recorded_changes: Option<Vec<KeyMatcher>>,
    pub scroll_up_three_lines: Option<Vec<KeyMatcher>>,
    pub scroll_down_three_lines: Option<Vec<KeyMatcher>>,
    // AH Multiplexer - Pane Operations
    pub mux_split_horizontal: Option<Vec<KeyMatcher>>,
    pub mux_split_vertical: Option<Vec<KeyMatcher>>,
    pub mux_focus_left: Option<Vec<KeyMatcher>>,
    pub mux_focus_right: Option<Vec<KeyMatcher>>,
    pub mux_focus_up: Option<Vec<KeyMatcher>>,
    pub mux_focus_down: Option<Vec<KeyMatcher>>,
    pub mux_close_focused_pane: Option<Vec<KeyMatcher>>,
    pub mux_toggle_zoom: Option<Vec<KeyMatcher>>,
    // AH Multiplexer - Tab Operations
    pub mux_new_tab: Option<Vec<KeyMatcher>>,
    pub mux_close_tab: Option<Vec<KeyMatcher>>,
    pub mux_next_tab: Option<Vec<KeyMatcher>>,
    pub mux_previous_tab: Option<Vec<KeyMatcher>>,
    pub mux_switch_to_tab_1: Option<Vec<KeyMatcher>>,
    pub mux_switch_to_tab_2: Option<Vec<KeyMatcher>>,
    pub mux_switch_to_tab_3: Option<Vec<KeyMatcher>>,
    pub mux_switch_to_tab_4: Option<Vec<KeyMatcher>>,
    pub mux_switch_to_tab_5: Option<Vec<KeyMatcher>>,
    pub mux_switch_to_tab_6: Option<Vec<KeyMatcher>>,
    pub mux_switch_to_tab_7: Option<Vec<KeyMatcher>>,
    pub mux_switch_to_tab_8: Option<Vec<KeyMatcher>>,
    pub mux_switch_to_tab_9: Option<Vec<KeyMatcher>>,
}

impl KeymapConfig {
    /// Get the default operation definitions with platform-specific bindings
    pub fn get_operation_definitions() -> Vec<KeyboardOperationDefinition> {
        vec![
            // Cursor Movement
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToBeginningOfLine,
                vec![
                    "Home".to_string(),
                    "Ctrl+A".to_string(),
                    "Cmd+Left".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToEndOfLine,
                vec![
                    "End".to_string(),
                    "Ctrl+E".to_string(),
                    "Cmd+Right".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveForwardOneCharacter,
                vec!["Right".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveBackwardOneCharacter,
                vec!["Left".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToNextLine,
                vec!["Down".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToNextField,
                vec!["Tab".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToPreviousField,
                vec!["Shift+Tab".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::IndentOrComplete,
                vec!["Tab".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::DismissOverlay,
                vec!["Esc".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ToggleInsertMode,
                vec!["Insert".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::IncrementValue,
                vec!["Shift+=".to_string(), "Right".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::DecrementValue,
                vec!["-".to_string(), "Left".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToPreviousLine,
                vec!["Up".to_string(), "Ctrl+P".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveForwardOneWord,
                vec![
                    "Alt+F".to_string(),
                    "Ctrl+Right".to_string(),
                    "Option+Right".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveBackwardOneWord,
                vec![
                    "Alt+B".to_string(),
                    "Ctrl+Left".to_string(),
                    "Option+Left".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ScrollDownOneScreen,
                vec!["PageDown".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ScrollUpOneScreen,
                vec!["PageUp".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::RecenterScreenOnCursor,
                vec!["Ctrl+L".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToBeginningOfDocument,
                vec!["Ctrl+Home".to_string(), "Cmd+Up".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToEndOfDocument,
                vec!["Ctrl+End".to_string(), "Cmd+Down".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::GoToLineNumber,
                vec![
                    "Ctrl+G".to_string(),
                    "Cmd+L".to_string(),
                    "Alt+G+G".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToMatchingParenthesis,
                vec![
                    "Ctrl+Alt+F".to_string(),
                    "Ctrl+Option+F".to_string(),
                    "Ctrl+Alt+B".to_string(),
                    "Ctrl+Option+B".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToBeginningOfSentence,
                vec!["Alt+A".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToEndOfSentence,
                vec!["Alt+E".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToBeginningOfParagraph,
                vec!["Option+Up".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToEndOfParagraph,
                vec!["Option+Down".to_string()],
            ),
            // Editing and Deletion
            KeyboardOperationDefinition::new(
                KeyboardOperation::DeleteCharacterForward,
                vec!["Delete".to_string(), "Ctrl+D".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::DeleteCharacterBackward,
                vec!["Backspace".to_string(), "Ctrl+H".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::DeleteWordForward,
                vec![
                    "Ctrl+Delete".to_string(),
                    "Alt+D".to_string(),
                    "Option+Delete".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::DeleteWordBackward,
                vec![
                    "Ctrl+Backspace".to_string(),
                    "Alt+Backspace".to_string(),
                    "Option+Backspace".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::DeleteToEndOfLine,
                vec!["Ctrl+K".to_string()], // Emacs-style delete to end of line
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::DeleteToBeginningOfLine,
                vec!["Cmd+Backspace".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::Cut,
                vec![
                    "Ctrl+X".to_string(),
                    "Ctrl+W".to_string(),
                    "Cmd+X".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::Copy,
                vec![
                    "Ctrl+C".to_string(),
                    "Alt+W".to_string(),
                    "Cmd+C".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::Paste,
                vec![
                    "Ctrl+V".to_string(),
                    "Ctrl+Y".to_string(),
                    "Cmd+V".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::Undo,
                vec![
                    "Ctrl+Z".to_string(),
                    "Ctrl+_".to_string(),
                    "Ctrl+/".to_string(),
                    "Cmd+Z".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::Redo,
                vec![
                    "Ctrl+Shift+/".to_string(),
                    "Ctrl+Y".to_string(),
                    "Ctrl+Shift+Z".to_string(),
                    "Cmd+Shift+Z".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::OpenNewLine,
                vec![
                    "Ctrl+O".to_string(),
                    "Shift+Enter".to_string(),
                    "Alt+Enter".to_string(),
                    "Shift+Ctrl+J".to_string(),
                ],
            ),
            // Code Editing
            KeyboardOperationDefinition::new(
                KeyboardOperation::ToggleComment,
                vec![
                    "Ctrl+/".to_string(),
                    "Alt+;".to_string(),
                    "Cmd+/".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::DuplicateLineSelection,
                vec!["Ctrl+Shift+D".to_string(), "Cmd+Shift+D".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveLineUp,
                vec!["Alt+Up".to_string(), "Option+Up".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveLineDown,
                vec!["Alt+Down".to_string(), "Option+Down".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::IndentRegion,
                vec!["Ctrl+]".to_string(), "Cmd+]".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::DedentRegion,
                vec!["Ctrl+[".to_string(), "Cmd+[".to_string()],
            ),
            // Search and Replace
            KeyboardOperationDefinition::new(
                KeyboardOperation::IncrementalSearchForward,
                vec![
                    "Ctrl+F".to_string(),
                    "Ctrl+S".to_string(),
                    "Cmd+F".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::IncrementalSearchBackward,
                vec!["Ctrl+R".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::FindAndReplace,
                vec!["Ctrl+H".to_string(), "Cmd+Shift+H".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::FindAndReplaceWithRegex,
                vec!["Ctrl+Alt+%".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::FindNext,
                vec!["F3".to_string(), "Cmd+G".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::FindPrevious,
                vec!["Shift+F3".to_string(), "Cmd+Shift+G".to_string()],
            ),
            // Mark and Region
            KeyboardOperationDefinition::new(
                KeyboardOperation::SetMark,
                vec!["Ctrl+Space".to_string(), "Ctrl+@".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::SelectAll,
                vec!["Ctrl+A".to_string(), "Cmd+A".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::SelectWordUnderCursor,
                vec!["Alt+@".to_string()],
            ),
            // Additional operations from research document
            KeyboardOperationDefinition::new(
                KeyboardOperation::CycleThroughClipboard,
                vec!["Alt+Y".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::TransposeCharacters,
                vec!["Ctrl+T".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::TransposeWords,
                vec!["Alt+T".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::UppercaseWord,
                vec!["Alt+U".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::LowercaseWord,
                vec!["Alt+L".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::CapitalizeWord,
                vec!["Alt+C".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::JustifyParagraph,
                vec!["Alt+Q".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::JoinLines,
                vec!["Alt+^".to_string()],
            ),
            KeyboardOperationDefinition::new(KeyboardOperation::Bold, vec!["Ctrl+B".to_string()]),
            KeyboardOperationDefinition::new(KeyboardOperation::Italic, vec!["Ctrl+I".to_string()]),
            KeyboardOperationDefinition::new(
                KeyboardOperation::Underline,
                vec!["Ctrl+U".to_string()],
            ),
            // Navigation
            KeyboardOperationDefinition::new(KeyboardOperation::NavigateUp, vec!["Up".to_string()]),
            KeyboardOperationDefinition::new(
                KeyboardOperation::NavigateDown,
                vec!["Down".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::NavigateLeft,
                vec!["Left".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::NavigateRight,
                vec!["Right".to_string()],
            ),
            // Application Actions
            KeyboardOperationDefinition::new(
                KeyboardOperation::DraftNewTask,
                vec!["Ctrl+N".to_string(), "Cmd+N".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::NewConversation,
                vec!["n".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ShowLaunchOptions,
                vec!["Ctrl+Enter".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::LaunchAndFocus,
                vec![], // No default shortcut
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::LaunchInSplitView,
                vec![], // No default shortcut
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::LaunchInSplitViewAndFocus,
                vec![], // No default shortcut
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::LaunchInHorizontalSplit,
                vec![], // No default shortcut
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::LaunchInVerticalSplit,
                vec![], // No default shortcut
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ActivateCurrentItem,
                vec!["Enter".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::DeleteCurrentTask,
                vec![
                    "Ctrl+W".to_string(),
                    "Cmd+W".to_string(),
                    "Ctrl+X+K".to_string(),
                ],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ShareSession,
                vec!["Ctrl+Alt+S".to_string()],
            ),
            // F7: no draft text area consumes it (it types nothing), and no
            // dashboard or session-viewer action is bound to it (F1, F2, F4,
            // F5, F6 and F10 are), so it opens the page from any focus.
            KeyboardOperationDefinition::new(
                KeyboardOperation::OpenAccountLimits,
                vec!["F7".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::FocusDashboard,
                vec!["F1".to_string()],
            ),
            // F10: no agent Agent Harbor launches (Claude Code, Codex, agy,
            // OpenCode, Grok, Amp) binds it, and it is the conventional
            // "quit" key of terminal programs (htop, mc).
            KeyboardOperationDefinition::new(
                KeyboardOperation::CloseSessionToDashboard,
                vec!["F10".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ToggleContextSidebar,
                vec!["F2".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::CycleVerbosity,
                vec!["Alt+V".to_string()],
            ),
            // The live recorder leader's mnemonic followers
            // (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ3): `c` the context
            // breakdown, `$` the session cost, `h` the command palette and
            // `Tab` the switch to the AH TUI. They are resolved after the
            // leader only, so a bare `c` or `$` is still the agent's or the
            // view's.
            KeyboardOperationDefinition::new(
                KeyboardOperation::ShowContextBreakdown,
                vec!["c".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ShowCostBreakdown,
                vec!["$".to_string()],
            ),
            // `v` the Agent Harbor versions (SVSB-AREQ12).
            KeyboardOperationDefinition::new(
                KeyboardOperation::ShowVersionPopup,
                vec!["v".to_string()],
            ),
            // `a` the account popup (SVSB-AREQ7).
            KeyboardOperationDefinition::new(
                KeyboardOperation::ShowAccountPopup,
                vec!["a".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::OpenCommandPalette,
                vec!["h".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::SwitchToAhTui,
                vec!["Tab".to_string()],
            ),
            // `t`, `g` and `e` the workspace tools (`specs/TUI-PRD.md` § Task
            // Window and Workspace Tools, TWT-AREQ2); their open-new variants
            // are reached from the command palette only.
            KeyboardOperationDefinition::new(
                KeyboardOperation::OpenWorkspaceTerminal,
                vec!["t".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::OpenWorkspaceChanges,
                vec!["g".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::OpenWorkspaceEditor,
                vec!["e".to_string()],
            ),
            KeyboardOperationDefinition::new(KeyboardOperation::OpenNewWorkspaceTerminal, vec![]),
            KeyboardOperationDefinition::new(KeyboardOperation::OpenNewWorkspaceChanges, vec![]),
            KeyboardOperationDefinition::new(KeyboardOperation::OpenNewWorkspaceEditor, vec![]),
            // The cost popup's checkbox has no default key (SVSB-AREQ6 names
            // none): the popup and the command palette reach it.
            KeyboardOperationDefinition::new(KeyboardOperation::ToggleRealCost, vec![]),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ToggleAgentActivityUi,
                vec!["F4".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::OpenViewSwitcher,
                vec!["F6".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ShowExecutionFollower,
                vec!["Ctrl+Shift+T".to_string()],
            ),
            // Ctrl+^ (0x1E): bound by none of the agents or multiplexers Agent
            // Harbor runs under, while every Ctrl+<letter> is taken somewhere
            // (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ2 has the survey).
            KeyboardOperationDefinition::new(
                KeyboardOperation::AhLeader,
                vec!["Ctrl+^".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::InboxNext,
                vec!["Alt+]".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::InboxPrev,
                vec!["Alt+[".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ShowRecordedChanges,
                vec!["Ctrl+Shift+S".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ScrollUpThreeLines,
                vec!["Ctrl+Up".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::ScrollDownThreeLines,
                vec!["Ctrl+Down".to_string()],
            ),
            // Session Viewer Task Entry
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToNextSnapshot,
                vec!["Ctrl+Shift+Down".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MoveToPreviousSnapshot,
                vec!["Ctrl+Shift+Up".to_string()],
            ),
            // Global Navigation
            KeyboardOperationDefinition::new(
                KeyboardOperation::OpenRepositorySwitcher,
                vec!["Ctrl+R".to_string(), "Cmd+R".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::OpenBranchSwitcher,
                vec!["Ctrl+Shift+B".to_string(), "Cmd+Shift+B".to_string()],
            ),
            // AH Multiplexer - Pane Operations
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxSplitHorizontal,
                vec!["Ctrl+Shift+H".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxSplitVertical,
                vec!["Ctrl+Shift+V".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxFocusLeft,
                vec!["Ctrl+Shift+Left".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxFocusRight,
                vec!["Ctrl+Shift+Right".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxFocusUp,
                vec!["Alt+Shift+Up".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxFocusDown,
                vec!["Alt+Shift+Down".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxCloseFocusedPane,
                vec!["Ctrl+Shift+W".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxToggleZoom,
                vec!["Ctrl+Shift+Z".to_string()],
            ),
            // AH Multiplexer - Tab Operations
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxNewTab,
                vec!["Ctrl+Shift+T".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxCloseTab,
                vec!["Ctrl+Shift+Q".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxNextTab,
                vec!["Ctrl+Tab".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxPreviousTab,
                vec!["Ctrl+Shift+Tab".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxSwitchToTab1,
                vec!["Ctrl+1".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxSwitchToTab2,
                vec!["Ctrl+2".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxSwitchToTab3,
                vec!["Ctrl+3".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxSwitchToTab4,
                vec!["Ctrl+4".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxSwitchToTab5,
                vec!["Ctrl+5".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxSwitchToTab6,
                vec!["Ctrl+6".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxSwitchToTab7,
                vec!["Ctrl+7".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxSwitchToTab8,
                vec!["Ctrl+8".to_string()],
            ),
            KeyboardOperationDefinition::new(
                KeyboardOperation::MuxSwitchToTab9,
                vec!["Ctrl+9".to_string()],
            ),
        ]
    }

    /// Check if any key binding for the given operation matches the KeyEvent
    pub fn matches(
        &self,
        operation: KeyboardOperation,
        event: &crossterm::event::KeyEvent,
    ) -> bool {
        let bindings = match operation {
            KeyboardOperation::MoveToBeginningOfLine => &self.move_to_beginning_of_line,
            KeyboardOperation::MoveToEndOfLine => &self.move_to_end_of_line,
            KeyboardOperation::MoveForwardOneCharacter => &self.move_forward_one_character,
            KeyboardOperation::MoveBackwardOneCharacter => &self.move_backward_one_character,
            KeyboardOperation::MoveToNextLine => &self.move_to_next_line,
            KeyboardOperation::MoveToNextField => &self.move_to_next_field,
            KeyboardOperation::MoveToPreviousField => &self.move_to_previous_field,
            KeyboardOperation::DismissOverlay => &self.dismiss_overlay,
            KeyboardOperation::SelectWordUnderCursor => &self.select_word_under_cursor,
            KeyboardOperation::DraftNewTask => &self.draft_new_task,
            KeyboardOperation::NewConversation => &self.new_conversation,
            KeyboardOperation::ShowLaunchOptions => &self.show_launch_options,
            KeyboardOperation::LaunchAndFocus => &self.launch_and_focus,
            KeyboardOperation::LaunchInSplitView => &self.launch_in_split_view,
            KeyboardOperation::LaunchInSplitViewAndFocus => &self.launch_in_split_view_and_focus,
            KeyboardOperation::LaunchInHorizontalSplit => &self.launch_in_horizontal_split,
            KeyboardOperation::LaunchInVerticalSplit => &self.launch_in_vertical_split,
            KeyboardOperation::ActivateCurrentItem => &self.activate_current_item,
            KeyboardOperation::DeleteCurrentTask => &self.delete_current_task,
            KeyboardOperation::ShareSession => &self.share_session,
            KeyboardOperation::OpenAccountLimits => &self.open_account_limits,
            KeyboardOperation::FocusDashboard => &self.focus_dashboard,
            KeyboardOperation::CloseSessionToDashboard => &self.close_session_to_dashboard,
            KeyboardOperation::MoveToPreviousLine => &self.move_to_previous_line,
            KeyboardOperation::MoveForwardOneWord => &self.move_forward_one_word,
            KeyboardOperation::MoveBackwardOneWord => &self.move_backward_one_word,
            KeyboardOperation::MoveToBeginningOfSentence => &self.move_to_beginning_of_sentence,
            KeyboardOperation::MoveToEndOfSentence => &self.move_to_end_of_sentence,
            KeyboardOperation::ScrollDownOneScreen => &self.scroll_down_one_screen,
            KeyboardOperation::ScrollUpOneScreen => &self.scroll_up_one_screen,
            KeyboardOperation::RecenterScreenOnCursor => &self.recenter_screen_on_cursor,
            KeyboardOperation::MoveToBeginningOfDocument => &self.move_to_beginning_of_document,
            KeyboardOperation::MoveToEndOfDocument => &self.move_to_end_of_document,
            KeyboardOperation::MoveToBeginningOfParagraph => &self.move_to_beginning_of_paragraph,
            KeyboardOperation::MoveToEndOfParagraph => &self.move_to_end_of_paragraph,
            KeyboardOperation::GoToLineNumber => &self.go_to_line_number,
            KeyboardOperation::MoveToMatchingParenthesis => &self.move_to_matching_parenthesis,
            KeyboardOperation::DeleteCharacterForward => &self.delete_character_forward,
            KeyboardOperation::DeleteCharacterBackward => &self.delete_character_backward,
            KeyboardOperation::DeleteWordForward => &self.delete_word_forward,
            KeyboardOperation::DeleteWordBackward => &self.delete_word_backward,
            KeyboardOperation::DeleteToEndOfLine => &self.delete_to_end_of_line,
            KeyboardOperation::Cut => &self.cut,
            KeyboardOperation::Copy => &self.copy,
            KeyboardOperation::Paste => &self.paste,
            KeyboardOperation::CycleThroughClipboard => &self.cycle_through_clipboard,
            KeyboardOperation::TransposeCharacters => &self.transpose_characters,
            KeyboardOperation::TransposeWords => &self.transpose_words,
            KeyboardOperation::Undo => &self.undo,
            KeyboardOperation::Redo => &self.redo,
            KeyboardOperation::OpenNewLine => &self.open_new_line,
            KeyboardOperation::IndentOrComplete => &self.indent_or_complete,
            KeyboardOperation::DeleteToBeginningOfLine => &self.delete_to_beginning_of_line,
            KeyboardOperation::ToggleInsertMode => &self.toggle_insert_mode,
            KeyboardOperation::UppercaseWord => &self.uppercase_word,
            KeyboardOperation::LowercaseWord => &self.lowercase_word,
            KeyboardOperation::CapitalizeWord => &self.capitalize_word,
            KeyboardOperation::JustifyParagraph => &self.justify_paragraph,
            KeyboardOperation::JoinLines => &self.join_lines,
            KeyboardOperation::MoveToNextSnapshot => &self.move_to_next_snapshot,
            KeyboardOperation::MoveToPreviousSnapshot => &self.move_to_previous_snapshot,
            KeyboardOperation::Bold => &self.bold,
            KeyboardOperation::Italic => &self.italic,
            KeyboardOperation::Underline => &self.underline,
            KeyboardOperation::ToggleComment => &self.toggle_comment,
            KeyboardOperation::DuplicateLineSelection => &self.duplicate_line_selection,
            KeyboardOperation::MoveLineUp => &self.move_line_up,
            KeyboardOperation::MoveLineDown => &self.move_line_down,
            KeyboardOperation::IndentRegion => &self.indent_region,
            KeyboardOperation::DedentRegion => &self.dedent_region,
            KeyboardOperation::IncrementalSearchForward => &self.incremental_search_forward,
            KeyboardOperation::IncrementalSearchBackward => &self.incremental_search_backward,
            KeyboardOperation::FindAndReplace => &self.find_and_replace,
            KeyboardOperation::FindAndReplaceWithRegex => &self.find_and_replace_with_regex,
            KeyboardOperation::FindNext => &self.find_next,
            KeyboardOperation::FindPrevious => &self.find_previous,
            KeyboardOperation::SetMark => &self.set_mark,
            KeyboardOperation::SelectAll => &self.select_all,
            KeyboardOperation::IncrementValue => &self.increment_value,
            KeyboardOperation::DecrementValue => &self.decrement_value,
            KeyboardOperation::NavigateUp => &self.navigate_up,
            KeyboardOperation::NavigateDown => &self.navigate_down,
            KeyboardOperation::NavigateLeft => &self.navigate_left,
            KeyboardOperation::NavigateRight => &self.navigate_right,
            KeyboardOperation::OpenRepositorySwitcher => &self.open_repository_switcher,
            KeyboardOperation::OpenBranchSwitcher => &self.open_branch_switcher,
            KeyboardOperation::ToggleContextSidebar => &self.toggle_context_sidebar,
            KeyboardOperation::CycleVerbosity => &self.cycle_verbosity,
            KeyboardOperation::ShowContextBreakdown => &self.show_context_breakdown,
            KeyboardOperation::ShowCostBreakdown => &self.show_cost_breakdown,
            KeyboardOperation::ShowVersionPopup => &self.show_version_popup,
            KeyboardOperation::ShowAccountPopup => &self.show_account_popup,
            KeyboardOperation::ToggleRealCost => &self.toggle_real_cost,
            KeyboardOperation::ToggleAgentActivityUi => &self.toggle_agent_activity_ui,
            KeyboardOperation::OpenViewSwitcher => &self.open_view_switcher,
            KeyboardOperation::ShowExecutionFollower => &self.show_execution_follower,
            KeyboardOperation::AhLeader => &self.ah_leader,
            KeyboardOperation::OpenCommandPalette => &self.open_command_palette,
            KeyboardOperation::SwitchToAhTui => &self.switch_to_ah_tui,
            KeyboardOperation::OpenWorkspaceTerminal => &self.open_workspace_terminal,
            KeyboardOperation::OpenWorkspaceChanges => &self.open_workspace_changes,
            KeyboardOperation::OpenWorkspaceEditor => &self.open_workspace_editor,
            KeyboardOperation::OpenNewWorkspaceTerminal => &self.open_new_workspace_terminal,
            KeyboardOperation::OpenNewWorkspaceChanges => &self.open_new_workspace_changes,
            KeyboardOperation::OpenNewWorkspaceEditor => &self.open_new_workspace_editor,
            KeyboardOperation::InboxNext => &self.inbox_next,
            KeyboardOperation::InboxPrev => &self.inbox_prev,
            KeyboardOperation::ShowRecordedChanges => &self.show_recorded_changes,
            KeyboardOperation::ScrollUpThreeLines => &self.scroll_up_three_lines,
            KeyboardOperation::ScrollDownThreeLines => &self.scroll_down_three_lines,
            // AH Multiplexer - Pane Operations
            KeyboardOperation::MuxSplitHorizontal => &self.mux_split_horizontal,
            KeyboardOperation::MuxSplitVertical => &self.mux_split_vertical,
            KeyboardOperation::MuxFocusLeft => &self.mux_focus_left,
            KeyboardOperation::MuxFocusRight => &self.mux_focus_right,
            KeyboardOperation::MuxFocusUp => &self.mux_focus_up,
            KeyboardOperation::MuxFocusDown => &self.mux_focus_down,
            KeyboardOperation::MuxCloseFocusedPane => &self.mux_close_focused_pane,
            KeyboardOperation::MuxToggleZoom => &self.mux_toggle_zoom,
            // AH Multiplexer - Tab Operations
            KeyboardOperation::MuxNewTab => &self.mux_new_tab,
            KeyboardOperation::MuxCloseTab => &self.mux_close_tab,
            KeyboardOperation::MuxNextTab => &self.mux_next_tab,
            KeyboardOperation::MuxPreviousTab => &self.mux_previous_tab,
            KeyboardOperation::MuxSwitchToTab1 => &self.mux_switch_to_tab_1,
            KeyboardOperation::MuxSwitchToTab2 => &self.mux_switch_to_tab_2,
            KeyboardOperation::MuxSwitchToTab3 => &self.mux_switch_to_tab_3,
            KeyboardOperation::MuxSwitchToTab4 => &self.mux_switch_to_tab_4,
            KeyboardOperation::MuxSwitchToTab5 => &self.mux_switch_to_tab_5,
            KeyboardOperation::MuxSwitchToTab6 => &self.mux_switch_to_tab_6,
            KeyboardOperation::MuxSwitchToTab7 => &self.mux_switch_to_tab_7,
            KeyboardOperation::MuxSwitchToTab8 => &self.mux_switch_to_tab_8,
            KeyboardOperation::MuxSwitchToTab9 => &self.mux_switch_to_tab_9,
        };

        if let Some(bindings) = bindings {
            bindings.iter().any(|binding| binding.matches(event))
        } else {
            false
        }
    }

    /// Get all key bindings for a specific operation as display strings
    pub fn get_bindings_display(&self, operation: KeyboardOperation) -> Vec<String> {
        let shortcut = KeyboardShortcut::new(operation, self.get_matchers(operation));
        shortcut.display_strings()
    }

    /// Get matchers for a specific operation
    pub fn get_matchers(&self, operation: KeyboardOperation) -> Vec<KeyMatcher> {
        match operation {
            KeyboardOperation::MoveToBeginningOfLine => {
                self.move_to_beginning_of_line.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveToEndOfLine => {
                self.move_to_end_of_line.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveForwardOneCharacter => {
                self.move_forward_one_character.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveBackwardOneCharacter => {
                self.move_backward_one_character.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveToNextLine => self.move_to_next_line.clone().unwrap_or_default(),
            KeyboardOperation::MoveToNextField => {
                self.move_to_next_field.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveToPreviousField => {
                self.move_to_previous_field.clone().unwrap_or_default()
            }
            KeyboardOperation::DismissOverlay => self.dismiss_overlay.clone().unwrap_or_default(),
            KeyboardOperation::SelectWordUnderCursor => {
                self.select_word_under_cursor.clone().unwrap_or_default()
            }
            KeyboardOperation::DraftNewTask => self.draft_new_task.clone().unwrap_or_default(),
            KeyboardOperation::NewConversation => self.new_conversation.clone().unwrap_or_default(),
            KeyboardOperation::ShowLaunchOptions => {
                self.show_launch_options.clone().unwrap_or_default()
            }
            KeyboardOperation::LaunchAndFocus => self.launch_and_focus.clone().unwrap_or_default(),
            KeyboardOperation::LaunchInSplitView => {
                self.launch_in_split_view.clone().unwrap_or_default()
            }
            KeyboardOperation::LaunchInSplitViewAndFocus => {
                self.launch_in_split_view_and_focus.clone().unwrap_or_default()
            }
            KeyboardOperation::LaunchInHorizontalSplit => {
                self.launch_in_horizontal_split.clone().unwrap_or_default()
            }
            KeyboardOperation::LaunchInVerticalSplit => {
                self.launch_in_vertical_split.clone().unwrap_or_default()
            }
            KeyboardOperation::ActivateCurrentItem => {
                self.activate_current_item.clone().unwrap_or_default()
            }
            KeyboardOperation::DeleteCurrentTask => {
                self.delete_current_task.clone().unwrap_or_default()
            }
            KeyboardOperation::ShareSession => self.share_session.clone().unwrap_or_default(),
            KeyboardOperation::OpenAccountLimits => {
                self.open_account_limits.clone().unwrap_or_default()
            }
            KeyboardOperation::FocusDashboard => self.focus_dashboard.clone().unwrap_or_default(),
            KeyboardOperation::CloseSessionToDashboard => {
                self.close_session_to_dashboard.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveToPreviousLine => {
                self.move_to_previous_line.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveForwardOneWord => {
                self.move_forward_one_word.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveBackwardOneWord => {
                self.move_backward_one_word.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveToBeginningOfSentence => {
                self.move_to_beginning_of_sentence.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveToEndOfSentence => {
                self.move_to_end_of_sentence.clone().unwrap_or_default()
            }
            KeyboardOperation::ScrollDownOneScreen => {
                self.scroll_down_one_screen.clone().unwrap_or_default()
            }
            KeyboardOperation::ScrollUpOneScreen => {
                self.scroll_up_one_screen.clone().unwrap_or_default()
            }
            KeyboardOperation::RecenterScreenOnCursor => {
                self.recenter_screen_on_cursor.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveToBeginningOfDocument => {
                self.move_to_beginning_of_document.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveToEndOfDocument => {
                self.move_to_end_of_document.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveToBeginningOfParagraph => {
                self.move_to_beginning_of_paragraph.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveToEndOfParagraph => {
                self.move_to_end_of_paragraph.clone().unwrap_or_default()
            }
            KeyboardOperation::GoToLineNumber => self.go_to_line_number.clone().unwrap_or_default(),
            KeyboardOperation::MoveToMatchingParenthesis => {
                self.move_to_matching_parenthesis.clone().unwrap_or_default()
            }
            KeyboardOperation::DeleteCharacterForward => {
                self.delete_character_forward.clone().unwrap_or_default()
            }
            KeyboardOperation::DeleteCharacterBackward => {
                self.delete_character_backward.clone().unwrap_or_default()
            }
            KeyboardOperation::DeleteWordForward => {
                self.delete_word_forward.clone().unwrap_or_default()
            }
            KeyboardOperation::DeleteWordBackward => {
                self.delete_word_backward.clone().unwrap_or_default()
            }
            KeyboardOperation::DeleteToEndOfLine => {
                self.delete_to_end_of_line.clone().unwrap_or_default()
            }
            KeyboardOperation::Cut => self.cut.clone().unwrap_or_default(),
            KeyboardOperation::Copy => self.copy.clone().unwrap_or_default(),
            KeyboardOperation::Paste => self.paste.clone().unwrap_or_default(),
            KeyboardOperation::CycleThroughClipboard => {
                self.cycle_through_clipboard.clone().unwrap_or_default()
            }
            KeyboardOperation::TransposeCharacters => {
                self.transpose_characters.clone().unwrap_or_default()
            }
            KeyboardOperation::TransposeWords => self.transpose_words.clone().unwrap_or_default(),
            KeyboardOperation::Undo => self.undo.clone().unwrap_or_default(),
            KeyboardOperation::Redo => self.redo.clone().unwrap_or_default(),
            KeyboardOperation::OpenNewLine => self.open_new_line.clone().unwrap_or_default(),
            KeyboardOperation::IndentOrComplete => {
                self.indent_or_complete.clone().unwrap_or_default()
            }
            KeyboardOperation::DeleteToBeginningOfLine => {
                self.delete_to_beginning_of_line.clone().unwrap_or_default()
            }
            KeyboardOperation::ToggleInsertMode => {
                self.toggle_insert_mode.clone().unwrap_or_default()
            }
            KeyboardOperation::UppercaseWord => self.uppercase_word.clone().unwrap_or_default(),
            KeyboardOperation::LowercaseWord => self.lowercase_word.clone().unwrap_or_default(),
            KeyboardOperation::CapitalizeWord => self.capitalize_word.clone().unwrap_or_default(),
            KeyboardOperation::JustifyParagraph => {
                self.justify_paragraph.clone().unwrap_or_default()
            }
            KeyboardOperation::JoinLines => self.join_lines.clone().unwrap_or_default(),
            KeyboardOperation::MoveToNextSnapshot => {
                self.move_to_next_snapshot.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveToPreviousSnapshot => {
                self.move_to_previous_snapshot.clone().unwrap_or_default()
            }
            KeyboardOperation::Bold => self.bold.clone().unwrap_or_default(),
            KeyboardOperation::Italic => self.italic.clone().unwrap_or_default(),
            KeyboardOperation::Underline => self.underline.clone().unwrap_or_default(),
            KeyboardOperation::ToggleComment => self.toggle_comment.clone().unwrap_or_default(),
            KeyboardOperation::DuplicateLineSelection => {
                self.duplicate_line_selection.clone().unwrap_or_default()
            }
            KeyboardOperation::MoveLineUp => self.move_line_up.clone().unwrap_or_default(),
            KeyboardOperation::MoveLineDown => self.move_line_down.clone().unwrap_or_default(),
            KeyboardOperation::IndentRegion => self.indent_region.clone().unwrap_or_default(),
            KeyboardOperation::DedentRegion => self.dedent_region.clone().unwrap_or_default(),
            KeyboardOperation::IncrementalSearchForward => {
                self.incremental_search_forward.clone().unwrap_or_default()
            }
            KeyboardOperation::IncrementalSearchBackward => {
                self.incremental_search_backward.clone().unwrap_or_default()
            }
            KeyboardOperation::FindAndReplace => self.find_and_replace.clone().unwrap_or_default(),
            KeyboardOperation::FindAndReplaceWithRegex => {
                self.find_and_replace_with_regex.clone().unwrap_or_default()
            }
            KeyboardOperation::FindNext => self.find_next.clone().unwrap_or_default(),
            KeyboardOperation::FindPrevious => self.find_previous.clone().unwrap_or_default(),
            KeyboardOperation::SetMark => self.set_mark.clone().unwrap_or_default(),
            KeyboardOperation::SelectAll => self.select_all.clone().unwrap_or_default(),
            KeyboardOperation::IncrementValue => self.increment_value.clone().unwrap_or_default(),
            KeyboardOperation::DecrementValue => self.decrement_value.clone().unwrap_or_default(),
            KeyboardOperation::NavigateUp => self.navigate_up.clone().unwrap_or_default(),
            KeyboardOperation::NavigateDown => self.navigate_down.clone().unwrap_or_default(),
            KeyboardOperation::NavigateLeft => self.navigate_left.clone().unwrap_or_default(),
            KeyboardOperation::NavigateRight => self.navigate_right.clone().unwrap_or_default(),
            KeyboardOperation::OpenRepositorySwitcher => {
                self.open_repository_switcher.clone().unwrap_or_default()
            }
            KeyboardOperation::OpenBranchSwitcher => {
                self.open_branch_switcher.clone().unwrap_or_default()
            }
            KeyboardOperation::ToggleContextSidebar => {
                self.toggle_context_sidebar.clone().unwrap_or_default()
            }
            KeyboardOperation::CycleVerbosity => self.cycle_verbosity.clone().unwrap_or_default(),
            KeyboardOperation::ShowContextBreakdown => {
                self.show_context_breakdown.clone().unwrap_or_default()
            }
            KeyboardOperation::ShowCostBreakdown => {
                self.show_cost_breakdown.clone().unwrap_or_default()
            }
            KeyboardOperation::ShowVersionPopup => {
                self.show_version_popup.clone().unwrap_or_default()
            }
            KeyboardOperation::ShowAccountPopup => {
                self.show_account_popup.clone().unwrap_or_default()
            }
            KeyboardOperation::ToggleRealCost => self.toggle_real_cost.clone().unwrap_or_default(),
            KeyboardOperation::ToggleAgentActivityUi => {
                self.toggle_agent_activity_ui.clone().unwrap_or_default()
            }
            KeyboardOperation::OpenViewSwitcher => {
                self.open_view_switcher.clone().unwrap_or_default()
            }
            KeyboardOperation::ShowExecutionFollower => {
                self.show_execution_follower.clone().unwrap_or_default()
            }
            KeyboardOperation::AhLeader => self.ah_leader.clone().unwrap_or_default(),
            KeyboardOperation::OpenCommandPalette => {
                self.open_command_palette.clone().unwrap_or_default()
            }
            KeyboardOperation::SwitchToAhTui => self.switch_to_ah_tui.clone().unwrap_or_default(),
            KeyboardOperation::OpenWorkspaceTerminal => {
                self.open_workspace_terminal.clone().unwrap_or_default()
            }
            KeyboardOperation::OpenWorkspaceChanges => {
                self.open_workspace_changes.clone().unwrap_or_default()
            }
            KeyboardOperation::OpenWorkspaceEditor => {
                self.open_workspace_editor.clone().unwrap_or_default()
            }
            KeyboardOperation::OpenNewWorkspaceTerminal => {
                self.open_new_workspace_terminal.clone().unwrap_or_default()
            }
            KeyboardOperation::OpenNewWorkspaceChanges => {
                self.open_new_workspace_changes.clone().unwrap_or_default()
            }
            KeyboardOperation::OpenNewWorkspaceEditor => {
                self.open_new_workspace_editor.clone().unwrap_or_default()
            }
            KeyboardOperation::InboxNext => self.inbox_next.clone().unwrap_or_default(),
            KeyboardOperation::InboxPrev => self.inbox_prev.clone().unwrap_or_default(),
            KeyboardOperation::ShowRecordedChanges => {
                self.show_recorded_changes.clone().unwrap_or_default()
            }
            KeyboardOperation::ScrollUpThreeLines => {
                self.scroll_up_three_lines.clone().unwrap_or_default()
            }
            KeyboardOperation::ScrollDownThreeLines => {
                self.scroll_down_three_lines.clone().unwrap_or_default()
            }
            // AH Multiplexer - Pane Operations
            KeyboardOperation::MuxSplitHorizontal => {
                self.mux_split_horizontal.clone().unwrap_or_default()
            }
            KeyboardOperation::MuxSplitVertical => {
                self.mux_split_vertical.clone().unwrap_or_default()
            }
            KeyboardOperation::MuxFocusLeft => self.mux_focus_left.clone().unwrap_or_default(),
            KeyboardOperation::MuxFocusRight => self.mux_focus_right.clone().unwrap_or_default(),
            KeyboardOperation::MuxFocusUp => self.mux_focus_up.clone().unwrap_or_default(),
            KeyboardOperation::MuxFocusDown => self.mux_focus_down.clone().unwrap_or_default(),
            KeyboardOperation::MuxCloseFocusedPane => {
                self.mux_close_focused_pane.clone().unwrap_or_default()
            }
            KeyboardOperation::MuxToggleZoom => self.mux_toggle_zoom.clone().unwrap_or_default(),
            // AH Multiplexer - Tab Operations
            KeyboardOperation::MuxNewTab => self.mux_new_tab.clone().unwrap_or_default(),
            KeyboardOperation::MuxCloseTab => self.mux_close_tab.clone().unwrap_or_default(),
            KeyboardOperation::MuxNextTab => self.mux_next_tab.clone().unwrap_or_default(),
            KeyboardOperation::MuxPreviousTab => self.mux_previous_tab.clone().unwrap_or_default(),
            KeyboardOperation::MuxSwitchToTab1 => {
                self.mux_switch_to_tab_1.clone().unwrap_or_default()
            }
            KeyboardOperation::MuxSwitchToTab2 => {
                self.mux_switch_to_tab_2.clone().unwrap_or_default()
            }
            KeyboardOperation::MuxSwitchToTab3 => {
                self.mux_switch_to_tab_3.clone().unwrap_or_default()
            }
            KeyboardOperation::MuxSwitchToTab4 => {
                self.mux_switch_to_tab_4.clone().unwrap_or_default()
            }
            KeyboardOperation::MuxSwitchToTab5 => {
                self.mux_switch_to_tab_5.clone().unwrap_or_default()
            }
            KeyboardOperation::MuxSwitchToTab6 => {
                self.mux_switch_to_tab_6.clone().unwrap_or_default()
            }
            KeyboardOperation::MuxSwitchToTab7 => {
                self.mux_switch_to_tab_7.clone().unwrap_or_default()
            }
            KeyboardOperation::MuxSwitchToTab8 => {
                self.mux_switch_to_tab_8.clone().unwrap_or_default()
            }
            KeyboardOperation::MuxSwitchToTab9 => {
                self.mux_switch_to_tab_9.clone().unwrap_or_default()
            }
        }
    }
}

/// Default key bindings as specified in TUI-PRD.md
impl Default for KeyBinding {
    fn default() -> Self {
        KeyBinding {
            key: "".to_string(),
            ctrl: false,
            alt: false,
            shift: false,
            super_key: false,
        }
    }
}

/// Default implementation for KeymapConfig
impl Default for KeymapConfig {
    fn default() -> Self {
        let platform = Platform::current();
        let definitions = Self::get_operation_definitions();

        let mut config = KeymapConfig {
            meta_key: None,
            // Initialize all fields to None - they will be populated below
            move_to_beginning_of_line: None,
            move_to_end_of_line: None,
            move_forward_one_character: None,
            move_backward_one_character: None,
            move_to_next_line: None,
            move_to_next_field: None,
            move_to_previous_field: None,
            dismiss_overlay: None,
            select_word_under_cursor: None,
            move_to_previous_line: None,
            move_forward_one_word: None,
            move_backward_one_word: None,
            move_to_beginning_of_sentence: None,
            move_to_end_of_sentence: None,
            scroll_down_one_screen: None,
            scroll_up_one_screen: None,
            recenter_screen_on_cursor: None,
            move_to_beginning_of_document: None,
            move_to_end_of_document: None,
            move_to_beginning_of_paragraph: None,
            move_to_end_of_paragraph: None,
            go_to_line_number: None,
            move_to_matching_parenthesis: None,
            delete_character_forward: None,
            delete_character_backward: None,
            delete_word_forward: None,
            delete_word_backward: None,
            delete_to_end_of_line: None,
            cut: None,
            copy: None,
            paste: None,
            cycle_through_clipboard: None,
            transpose_characters: None,
            transpose_words: None,
            undo: None,
            redo: None,
            open_new_line: None,
            indent_or_complete: None,
            delete_to_beginning_of_line: None,
            toggle_insert_mode: None,
            uppercase_word: None,
            lowercase_word: None,
            capitalize_word: None,
            justify_paragraph: None,
            join_lines: None,
            move_to_next_snapshot: None,
            move_to_previous_snapshot: None,
            bold: None,
            italic: None,
            underline: None,
            toggle_comment: None,
            duplicate_line_selection: None,
            move_line_up: None,
            move_line_down: None,
            indent_region: None,
            dedent_region: None,
            incremental_search_forward: None,
            incremental_search_backward: None,
            find_and_replace: None,
            find_and_replace_with_regex: None,
            find_next: None,
            find_previous: None,
            set_mark: None,
            select_all: None,
            increment_value: None,
            decrement_value: None,
            navigate_up: None,
            navigate_down: None,
            navigate_left: None,
            navigate_right: None,
            draft_new_task: None,
            new_conversation: None,
            show_launch_options: None,
            launch_and_focus: None,
            launch_in_split_view: None,
            launch_in_split_view_and_focus: None,
            launch_in_horizontal_split: None,
            launch_in_vertical_split: None,
            activate_current_item: None,
            delete_current_task: None,
            share_session: None,
            open_account_limits: None,
            focus_dashboard: None,
            close_session_to_dashboard: None,
            open_repository_switcher: None,
            open_branch_switcher: None,
            toggle_context_sidebar: None,
            cycle_verbosity: None,
            show_context_breakdown: None,
            show_cost_breakdown: None,
            show_version_popup: None,
            show_account_popup: None,
            toggle_real_cost: None,
            toggle_agent_activity_ui: None,
            open_view_switcher: None,
            show_execution_follower: None,
            ah_leader: None,
            open_command_palette: None,
            switch_to_ah_tui: None,
            open_workspace_terminal: None,
            open_workspace_changes: None,
            open_workspace_editor: None,
            open_new_workspace_terminal: None,
            open_new_workspace_changes: None,
            open_new_workspace_editor: None,
            inbox_next: None,
            inbox_prev: None,
            show_recorded_changes: None,
            scroll_up_three_lines: None,
            scroll_down_three_lines: None,
            // AH Multiplexer - Pane Operations
            mux_split_horizontal: None,
            mux_split_vertical: None,
            mux_focus_left: None,
            mux_focus_right: None,
            mux_focus_up: None,
            mux_focus_down: None,
            mux_close_focused_pane: None,
            mux_toggle_zoom: None,
            // AH Multiplexer - Tab Operations
            mux_new_tab: None,
            mux_close_tab: None,
            mux_next_tab: None,
            mux_previous_tab: None,
            mux_switch_to_tab_1: None,
            mux_switch_to_tab_2: None,
            mux_switch_to_tab_3: None,
            mux_switch_to_tab_4: None,
            mux_switch_to_tab_5: None,
            mux_switch_to_tab_6: None,
            mux_switch_to_tab_7: None,
            mux_switch_to_tab_8: None,
            mux_switch_to_tab_9: None,
        };

        // Populate the config with parsed default bindings
        for def in definitions {
            let defaults = def.get_defaults(platform);
            let mut matchers = Vec::new();

            for binding_str in defaults {
                if let Ok(key_binding) = KeyBinding::from_string(binding_str) {
                    if let Ok(matcher) = key_binding.to_matcher() {
                        matchers.push(matcher);
                    }
                }
            }

            if !matchers.is_empty() {
                match def.operation {
                    KeyboardOperation::MoveToBeginningOfLine => {
                        config.move_to_beginning_of_line = Some(matchers)
                    }
                    KeyboardOperation::MoveToEndOfLine => {
                        config.move_to_end_of_line = Some(matchers)
                    }
                    KeyboardOperation::MoveForwardOneCharacter => {
                        config.move_forward_one_character = Some(matchers)
                    }
                    KeyboardOperation::MoveBackwardOneCharacter => {
                        config.move_backward_one_character = Some(matchers)
                    }
                    KeyboardOperation::MoveToNextLine => config.move_to_next_line = Some(matchers),
                    KeyboardOperation::MoveToNextField => {
                        config.move_to_next_field = Some(matchers)
                    }
                    KeyboardOperation::MoveToPreviousField => {
                        config.move_to_previous_field = Some(matchers)
                    }
                    KeyboardOperation::DismissOverlay => config.dismiss_overlay = Some(matchers),
                    KeyboardOperation::SelectWordUnderCursor => {
                        config.select_word_under_cursor = Some(matchers)
                    }
                    KeyboardOperation::DraftNewTask => config.draft_new_task = Some(matchers),
                    KeyboardOperation::NewConversation => config.new_conversation = Some(matchers),
                    KeyboardOperation::ShowLaunchOptions => {
                        config.show_launch_options = Some(matchers)
                    }
                    KeyboardOperation::LaunchAndFocus => config.launch_and_focus = Some(matchers),
                    KeyboardOperation::LaunchInSplitView => {
                        config.launch_in_split_view = Some(matchers)
                    }
                    KeyboardOperation::LaunchInSplitViewAndFocus => {
                        config.launch_in_split_view_and_focus = Some(matchers)
                    }
                    KeyboardOperation::LaunchInHorizontalSplit => {
                        config.launch_in_horizontal_split = Some(matchers)
                    }
                    KeyboardOperation::LaunchInVerticalSplit => {
                        config.launch_in_vertical_split = Some(matchers)
                    }
                    KeyboardOperation::ActivateCurrentItem => {
                        config.activate_current_item = Some(matchers)
                    }
                    KeyboardOperation::DeleteCurrentTask => {
                        config.delete_current_task = Some(matchers)
                    }
                    KeyboardOperation::ShareSession => config.share_session = Some(matchers),
                    KeyboardOperation::OpenAccountLimits => {
                        config.open_account_limits = Some(matchers)
                    }
                    KeyboardOperation::FocusDashboard => config.focus_dashboard = Some(matchers),
                    KeyboardOperation::CloseSessionToDashboard => {
                        config.close_session_to_dashboard = Some(matchers)
                    }
                    KeyboardOperation::MoveToPreviousLine => {
                        config.move_to_previous_line = Some(matchers)
                    }
                    KeyboardOperation::MoveForwardOneWord => {
                        config.move_forward_one_word = Some(matchers)
                    }
                    KeyboardOperation::MoveBackwardOneWord => {
                        config.move_backward_one_word = Some(matchers)
                    }
                    KeyboardOperation::MoveToBeginningOfSentence => {
                        config.move_to_beginning_of_sentence = Some(matchers)
                    }
                    KeyboardOperation::MoveToEndOfSentence => {
                        config.move_to_end_of_sentence = Some(matchers)
                    }
                    KeyboardOperation::ScrollDownOneScreen => {
                        config.scroll_down_one_screen = Some(matchers)
                    }
                    KeyboardOperation::ScrollUpOneScreen => {
                        config.scroll_up_one_screen = Some(matchers)
                    }
                    KeyboardOperation::RecenterScreenOnCursor => {
                        config.recenter_screen_on_cursor = Some(matchers)
                    }
                    KeyboardOperation::MoveToBeginningOfDocument => {
                        config.move_to_beginning_of_document = Some(matchers)
                    }
                    KeyboardOperation::MoveToEndOfDocument => {
                        config.move_to_end_of_document = Some(matchers)
                    }
                    KeyboardOperation::MoveToBeginningOfParagraph => {
                        config.move_to_beginning_of_paragraph = Some(matchers)
                    }
                    KeyboardOperation::MoveToEndOfParagraph => {
                        config.move_to_end_of_paragraph = Some(matchers)
                    }
                    KeyboardOperation::GoToLineNumber => config.go_to_line_number = Some(matchers),
                    KeyboardOperation::MoveToMatchingParenthesis => {
                        config.move_to_matching_parenthesis = Some(matchers)
                    }
                    KeyboardOperation::DeleteCharacterForward => {
                        config.delete_character_forward = Some(matchers)
                    }
                    KeyboardOperation::DeleteCharacterBackward => {
                        config.delete_character_backward = Some(matchers)
                    }
                    KeyboardOperation::DeleteWordForward => {
                        config.delete_word_forward = Some(matchers)
                    }
                    KeyboardOperation::DeleteWordBackward => {
                        config.delete_word_backward = Some(matchers)
                    }
                    KeyboardOperation::DeleteToEndOfLine => {
                        config.delete_to_end_of_line = Some(matchers)
                    }
                    KeyboardOperation::Cut => config.cut = Some(matchers),
                    KeyboardOperation::Copy => config.copy = Some(matchers),
                    KeyboardOperation::Paste => config.paste = Some(matchers),
                    KeyboardOperation::CycleThroughClipboard => {
                        config.cycle_through_clipboard = Some(matchers)
                    }
                    KeyboardOperation::TransposeCharacters => {
                        config.transpose_characters = Some(matchers)
                    }
                    KeyboardOperation::TransposeWords => config.transpose_words = Some(matchers),
                    KeyboardOperation::Undo => config.undo = Some(matchers),
                    KeyboardOperation::Redo => config.redo = Some(matchers),
                    KeyboardOperation::OpenNewLine => config.open_new_line = Some(matchers),
                    KeyboardOperation::IndentOrComplete => {
                        config.indent_or_complete = Some(matchers)
                    }
                    KeyboardOperation::DeleteToBeginningOfLine => {
                        config.delete_to_beginning_of_line = Some(matchers)
                    }
                    KeyboardOperation::ToggleInsertMode => {
                        config.toggle_insert_mode = Some(matchers)
                    }
                    KeyboardOperation::UppercaseWord => config.uppercase_word = Some(matchers),
                    KeyboardOperation::LowercaseWord => config.lowercase_word = Some(matchers),
                    KeyboardOperation::CapitalizeWord => config.capitalize_word = Some(matchers),
                    KeyboardOperation::JustifyParagraph => {
                        config.justify_paragraph = Some(matchers)
                    }
                    KeyboardOperation::JoinLines => config.join_lines = Some(matchers),
                    KeyboardOperation::MoveToNextSnapshot => {
                        config.move_to_next_snapshot = Some(matchers)
                    }
                    KeyboardOperation::MoveToPreviousSnapshot => {
                        config.move_to_previous_snapshot = Some(matchers)
                    }
                    KeyboardOperation::Bold => config.bold = Some(matchers),
                    KeyboardOperation::Italic => config.italic = Some(matchers),
                    KeyboardOperation::Underline => config.underline = Some(matchers),
                    KeyboardOperation::ToggleComment => config.toggle_comment = Some(matchers),
                    KeyboardOperation::DuplicateLineSelection => {
                        config.duplicate_line_selection = Some(matchers)
                    }
                    KeyboardOperation::MoveLineUp => config.move_line_up = Some(matchers),
                    KeyboardOperation::MoveLineDown => config.move_line_down = Some(matchers),
                    KeyboardOperation::IndentRegion => config.indent_region = Some(matchers),
                    KeyboardOperation::DedentRegion => config.dedent_region = Some(matchers),
                    KeyboardOperation::IncrementalSearchForward => {
                        config.incremental_search_forward = Some(matchers)
                    }
                    KeyboardOperation::IncrementalSearchBackward => {
                        config.incremental_search_backward = Some(matchers)
                    }
                    KeyboardOperation::FindAndReplace => config.find_and_replace = Some(matchers),
                    KeyboardOperation::FindAndReplaceWithRegex => {
                        config.find_and_replace_with_regex = Some(matchers)
                    }
                    KeyboardOperation::FindNext => config.find_next = Some(matchers),
                    KeyboardOperation::FindPrevious => config.find_previous = Some(matchers),
                    KeyboardOperation::SetMark => config.set_mark = Some(matchers),
                    KeyboardOperation::SelectAll => config.select_all = Some(matchers),
                    KeyboardOperation::IncrementValue => config.increment_value = Some(matchers),
                    KeyboardOperation::DecrementValue => config.decrement_value = Some(matchers),
                    KeyboardOperation::NavigateUp => config.navigate_up = Some(matchers),
                    KeyboardOperation::NavigateDown => config.navigate_down = Some(matchers),
                    KeyboardOperation::NavigateLeft => config.navigate_left = Some(matchers),
                    KeyboardOperation::NavigateRight => config.navigate_right = Some(matchers),
                    KeyboardOperation::OpenRepositorySwitcher => {
                        config.open_repository_switcher = Some(matchers)
                    }
                    KeyboardOperation::OpenBranchSwitcher => {
                        config.open_branch_switcher = Some(matchers)
                    }
                    KeyboardOperation::ToggleContextSidebar => {
                        config.toggle_context_sidebar = Some(matchers)
                    }
                    KeyboardOperation::CycleVerbosity => config.cycle_verbosity = Some(matchers),
                    KeyboardOperation::ShowContextBreakdown => {
                        config.show_context_breakdown = Some(matchers)
                    }
                    KeyboardOperation::ShowCostBreakdown => {
                        config.show_cost_breakdown = Some(matchers)
                    }
                    KeyboardOperation::ShowVersionPopup => {
                        config.show_version_popup = Some(matchers)
                    }
                    KeyboardOperation::ShowAccountPopup => {
                        config.show_account_popup = Some(matchers)
                    }
                    KeyboardOperation::ToggleRealCost => config.toggle_real_cost = Some(matchers),
                    KeyboardOperation::ToggleAgentActivityUi => {
                        config.toggle_agent_activity_ui = Some(matchers)
                    }
                    KeyboardOperation::OpenViewSwitcher => {
                        config.open_view_switcher = Some(matchers)
                    }
                    KeyboardOperation::ShowExecutionFollower => {
                        config.show_execution_follower = Some(matchers)
                    }
                    KeyboardOperation::AhLeader => config.ah_leader = Some(matchers),
                    KeyboardOperation::OpenCommandPalette => {
                        config.open_command_palette = Some(matchers)
                    }
                    KeyboardOperation::SwitchToAhTui => config.switch_to_ah_tui = Some(matchers),
                    KeyboardOperation::OpenWorkspaceTerminal => {
                        config.open_workspace_terminal = Some(matchers)
                    }
                    KeyboardOperation::OpenWorkspaceChanges => {
                        config.open_workspace_changes = Some(matchers)
                    }
                    KeyboardOperation::OpenWorkspaceEditor => {
                        config.open_workspace_editor = Some(matchers)
                    }
                    KeyboardOperation::OpenNewWorkspaceTerminal => {
                        config.open_new_workspace_terminal = Some(matchers)
                    }
                    KeyboardOperation::OpenNewWorkspaceChanges => {
                        config.open_new_workspace_changes = Some(matchers)
                    }
                    KeyboardOperation::OpenNewWorkspaceEditor => {
                        config.open_new_workspace_editor = Some(matchers)
                    }
                    KeyboardOperation::InboxNext => config.inbox_next = Some(matchers),
                    KeyboardOperation::InboxPrev => config.inbox_prev = Some(matchers),
                    KeyboardOperation::ShowRecordedChanges => {
                        config.show_recorded_changes = Some(matchers)
                    }
                    KeyboardOperation::ScrollUpThreeLines => {
                        config.scroll_up_three_lines = Some(matchers)
                    }
                    KeyboardOperation::ScrollDownThreeLines => {
                        config.scroll_down_three_lines = Some(matchers)
                    }
                    // AH Multiplexer - Pane Operations
                    KeyboardOperation::MuxSplitHorizontal => {
                        config.mux_split_horizontal = Some(matchers)
                    }
                    KeyboardOperation::MuxSplitVertical => {
                        config.mux_split_vertical = Some(matchers)
                    }
                    KeyboardOperation::MuxFocusLeft => config.mux_focus_left = Some(matchers),
                    KeyboardOperation::MuxFocusRight => config.mux_focus_right = Some(matchers),
                    KeyboardOperation::MuxFocusUp => config.mux_focus_up = Some(matchers),
                    KeyboardOperation::MuxFocusDown => config.mux_focus_down = Some(matchers),
                    KeyboardOperation::MuxCloseFocusedPane => {
                        config.mux_close_focused_pane = Some(matchers)
                    }
                    KeyboardOperation::MuxToggleZoom => config.mux_toggle_zoom = Some(matchers),
                    // AH Multiplexer - Tab Operations
                    KeyboardOperation::MuxNewTab => config.mux_new_tab = Some(matchers),
                    KeyboardOperation::MuxCloseTab => config.mux_close_tab = Some(matchers),
                    KeyboardOperation::MuxNextTab => config.mux_next_tab = Some(matchers),
                    KeyboardOperation::MuxPreviousTab => config.mux_previous_tab = Some(matchers),
                    KeyboardOperation::MuxSwitchToTab1 => {
                        config.mux_switch_to_tab_1 = Some(matchers)
                    }
                    KeyboardOperation::MuxSwitchToTab2 => {
                        config.mux_switch_to_tab_2 = Some(matchers)
                    }
                    KeyboardOperation::MuxSwitchToTab3 => {
                        config.mux_switch_to_tab_3 = Some(matchers)
                    }
                    KeyboardOperation::MuxSwitchToTab4 => {
                        config.mux_switch_to_tab_4 = Some(matchers)
                    }
                    KeyboardOperation::MuxSwitchToTab5 => {
                        config.mux_switch_to_tab_5 = Some(matchers)
                    }
                    KeyboardOperation::MuxSwitchToTab6 => {
                        config.mux_switch_to_tab_6 = Some(matchers)
                    }
                    KeyboardOperation::MuxSwitchToTab7 => {
                        config.mux_switch_to_tab_7 = Some(matchers)
                    }
                    KeyboardOperation::MuxSwitchToTab8 => {
                        config.mux_switch_to_tab_8 = Some(matchers)
                    }
                    KeyboardOperation::MuxSwitchToTab9 => {
                        config.mux_switch_to_tab_9 = Some(matchers)
                    }
                }
            }
        }

        config
    }
}

/// Parse an `on`/`off` (or boolean) config value into `Option<bool>`.
fn parse_on_off(value: &serde_json::Value) -> Option<bool> {
    match value {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "on" | "true" | "yes" | "enabled" => Some(true),
            "off" | "false" | "no" | "disabled" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Main settings configuration structure
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// Number of activity rows to display for active tasks (default: 3)
    pub active_sessions_activity_rows: Option<usize>,

    /// Font style for symbols and icons
    pub font_style: Option<FontStyle>,

    /// Selection dialog style preference
    pub selection_dialog_style: Option<SelectionDialogStyle>,

    /// Whether to show borders on autocomplete menus (default: true)
    pub autocomplete_show_border: Option<bool>,

    /// Whether workspace-driven autocomplete is enabled in the task description textarea.
    ///
    /// This controls suggestions sourced from the current repository (workspace terms, workflow
    /// names, and file paths). When disabled, the "create new task" textarea behaves like a plain
    /// editor with no workspace suggestions.
    pub workspace_suggestions: Option<bool>,

    /// Whether inline workspace term completions should also open the suggestions menu (default: true)
    pub workspace_terms_menu: Option<bool>,

    /// Keyboard shortcuts configuration
    pub keymap: Option<KeymapConfig>,

    /// Default agent selections for new tasks
    pub default_agents: Option<Vec<AgentChoice>>,

    /// Software-level agent filter from the `agents` config key (e.g.,
    /// `["claude-code", "copilot"]`).  This is a coarser preference than
    /// `default_agents` — it indicates which agent *software* the user wants,
    /// without specifying exact models or counts.
    ///
    /// When `default_agents` is `None`, this list is resolved into concrete
    /// `AgentChoice` objects once the available models are known (see
    /// `resolve_configured_agent_software`).
    pub configured_agent_software: Option<Vec<AgentSoftware>>,

    /// Default split mode for task launches
    ///
    /// This is loaded from the config file at TUI startup. During a TUI lifetime,
    /// when the user selects a different split mode (via keyboard shortcut or modal),
    /// this field is updated in-memory to remember the preference for subsequent
    /// direct launches within the same TUI lifetime. The preference is NOT persisted to disk,
    /// so each TUI restart will reload the original config value.
    pub default_split_mode: Option<SplitMode>,

    /// Whether mouse support is enabled (default: true)
    pub mouse_enabled: Option<bool>,

    /// Path to MCP configuration file
    pub mcp_config_path: Option<String>,

    /// Default sandbox profile for agent execution
    pub agent_sandbox_profile: Option<String>,

    /// Default working copy mode for agent execution
    pub agent_working_copy_mode: Option<String>,

    /// Default filesystem snapshots provider for agent execution
    pub agent_harbor_fs_snapshots_provider: Option<String>,

    /// Default TUI style for agent execution (e.g. "animated", "basic")
    pub agent_tui_style: Option<String>,

    /// Default output format for agent execution (e.g. "text", "json")
    pub agent_output_format: Option<String>,

    /// Whether agents are allowed network access by default
    pub agent_allow_network: Option<bool>,

    /// Whether to record agent sessions by default
    pub agent_record_sessions: Option<bool>,

    /// Whether arena mode should be non-interactive (default: `true`).
    ///
    /// When enabled (the default), arena agents get a single prompt and run to
    /// completion (no reprompting). After picking a winner, both sides persist
    /// visually — the loser is not killed and the arena is not collapsed to a
    /// single-agent view.
    ///
    /// When disabled, arena mode is interactive: agents can be reprompted,
    /// picking a winner kills the loser, and the arena collapses to a
    /// single-agent view once the loser terminates.
    pub agent_arena_non_interactive: Option<bool>,

    /// Output format for agent execution (text, basic-text, json, stream-json)
    pub output_format: Option<String>,

    /// Agent UI style for agent execution (native, ah)
    pub agent_ui_style: Option<String>,

    /// Allow network access in sandbox (default: false)
    pub allow_network: Option<bool>,

    /// Record agent session output (default: false)
    pub record_output: Option<bool>,

    // ── Click-to-open-file (Session-Viewer-UI-Extensions M5) ─────────────
    /// `session-viewer.click-to-open` — master toggle for click-to-open in the
    /// terminal viewer (default: `on`).
    pub click_to_open: Option<bool>,

    /// `session-viewer.file-open-split-mode` — in-viewer layout for opened files
    /// (`none` = full-screen, else split). When unset, inherits
    /// `default-split-mode`.
    pub file_open_split_mode: Option<SplitMode>,

    /// `session-viewer.side-split-direction` — the direction of the side
    /// split's subdivisions (`specs/Clickable-Identifiers.md` §
    /// Configuration), which a workspace tool with `placement = split` opens
    /// in (`specs/TUI-PRD.md` § Task Window and Workspace Tools). When unset,
    /// inherits `default-split-mode`.
    pub side_split_direction: Option<SplitMode>,

    /// `editor.open-command` — command template (`{file}`/`{line}`/`{col}`).
    pub editor_open_command: Option<String>,

    /// `editor.placement` — where the editor opens under an external mux.
    pub editor_placement: Option<String>,

    /// `editor` — the editor program name/path.
    pub editor: Option<String>,

    // ── The session viewer's status row (`specs/Session-Viewer-Status-Bar.md`
    // § Configuration) ──────────────────────────────────────────────────
    /// `tui.status-bar.cost`: which figure the cost and spending-rate
    /// segments show (default `"real"`; the cost popup's checkbox writes it).
    pub status_bar_cost: Option<ah_llm_cost::session_cost::CostChoice>,

    /// `tui.status-bar.cost-rate-window`: the spending rate's trailing window
    /// in minutes, 1 to 5 (default 5; `specs/LLM-Request-Capture.md`
    /// LRC-AREQ2 "Spending rate").
    pub status_bar_cost_rate_window_minutes: Option<u64>,

    /// `tui.status-bar.gutter`: the native views' status-row gutter, measured
    /// from the agent's screen (`"auto"`, the default) or set
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ5, § Configuration).
    pub status_bar_gutter: Option<crate::view::status_bar::GutterSetting>,

    /// `tui.status-bar.template` and the per-view templates, with the
    /// widgets' priorities (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ8,
    /// SVSB-AREQ15, § Configuration).
    pub status_bar_layout: crate::view::status_bar::StatusBarLayout,

    /// The user configuration file the cost popup's checkbox writes
    /// `tui.status-bar.cost` to: the resolved user file when the settings
    /// were loaded from configuration ([`Settings::from_config`]), `None`
    /// otherwise (the choice then lasts for the viewer's life only).
    pub status_bar_config_path: Option<std::path::PathBuf>,
}

/// The `tui.status-bar` keys of the cost segments, read from the **user**
/// configuration file alone (`specs/Session-Viewer-Status-Bar.md`
/// § Configuration: "a repo or a session cannot set them"). A value of the
/// wrong shape is ignored here; `ah config` reports it through the schema.
pub fn status_bar_cost_settings(
    user_config: &toml::Value,
) -> (Option<ah_llm_cost::session_cost::CostChoice>, Option<u64>) {
    let section = user_config.get("tui").and_then(|tui| tui.get("status-bar"));
    let cost = section
        .and_then(|section| section.get("cost"))
        .and_then(toml::Value::as_str)
        .and_then(ah_llm_cost::session_cost::CostChoice::parse);
    let window = section
        .and_then(|section| section.get("cost-rate-window"))
        .and_then(toml::Value::as_str)
        .and_then(parse_cost_rate_window);
    (cost, window)
}

/// `tui.status-bar.gutter`, read from the **user** configuration file alone,
/// like the other `tui.status-bar` keys ([`status_bar_cost_settings`]).
/// `None` when the key is absent or of the wrong shape (`ah config` reports
/// the latter through the schema), which leaves the default, `"auto"`.
pub fn status_bar_gutter_setting(
    user_config: &toml::Value,
) -> Option<crate::view::status_bar::GutterSetting> {
    user_config
        .get("tui")
        .and_then(|tui| tui.get("status-bar"))
        .and_then(|section| section.get("gutter"))
        .and_then(parse_status_bar_gutter)
}

/// The status row's templates, read from the **user** configuration file
/// alone like the other `tui.status-bar` keys ([`status_bar_cost_settings`]).
/// A value of the wrong type is left out (the schema reports it); a template
/// that does not parse is kept, so the viewer can show the view's default and
/// say the template was rejected (SVSB-AREQ8). The retired `tiers` and
/// `drop-order` are not read (SVSB-AREQ15; `ah config` reports them).
pub fn status_bar_layout(user_config: &toml::Value) -> crate::view::status_bar::StatusBarLayout {
    let section = user_config.get("tui").and_then(|tui| tui.get("status-bar"));
    let text = |key: &str| {
        section
            .and_then(|section| section.get(key))
            .and_then(toml::Value::as_str)
            .map(str::to_string)
    };
    crate::view::status_bar::StatusBarLayout {
        template: text("template"),
        template_native_live: text("template-native-live"),
        template_post_record: text("template-post-record"),
        template_activity: text("template-activity"),
    }
}

/// A `tui.status-bar.gutter` value: `"auto"`, a column count `<n>` for both
/// ends, or `[<left>, <right>]`, each count 0 to
/// [`crate::view::status_bar::MAX_GUTTER`], as the configuration schema
/// declares it ([`ah_config_types::status_bar_gutter::StatusBarGutter`]).
/// `None` for anything else.
pub fn parse_status_bar_gutter(
    value: &toml::Value,
) -> Option<crate::view::status_bar::GutterSetting> {
    use crate::view::status_bar::{Gutter, GutterSetting};
    use ah_config_types::status_bar_gutter::StatusBarGutter;
    let columns =
        |columns: ah_config_types::status_bar_gutter::GutterColumns| u16::from(columns.get());
    Some(match StatusBarGutter::deserialize(value.clone()).ok()? {
        StatusBarGutter::Auto(_) => GutterSetting::Auto,
        StatusBarGutter::Both(both) => GutterSetting::Fixed(Gutter::both(columns(both))),
        StatusBarGutter::Sides([left, right]) => GutterSetting::Fixed(Gutter {
            left: columns(left),
            right: columns(right),
        }),
    })
}

/// `"1m"` to `"5m"`: the spending-rate window's minutes.
pub fn parse_cost_rate_window(value: &str) -> Option<u64> {
    let minutes = value.trim().strip_suffix('m')?.parse::<u64>().ok()?;
    (ah_llm_cost::session_cost::MIN_RATE_WINDOW_MINUTES
        ..=ah_llm_cost::session_cost::MAX_RATE_WINDOW_MINUTES)
        .contains(&minutes)
        .then_some(minutes)
}

/// The dotted key the cost popup's **Show real cost** checkbox writes.
pub const STATUS_BAR_COST_KEY: &str = "tui.status-bar.cost";

/// Persist the cost popup's choice as `tui.status-bar.cost` in the user
/// configuration file (`specs/Session-Viewer-Status-Bar.md` § Cost popup),
/// through the one configuration writer, which keeps every other key and
/// comment of the file.
pub fn persist_status_bar_cost(
    user_config_path: &std::path::Path,
    choice: ah_llm_cost::session_cost::CostChoice,
) -> anyhow::Result<()> {
    config_core::writer::write_config_key(
        user_config_path,
        STATUS_BAR_COST_KEY,
        toml::Value::String(choice.as_str().to_string()),
    )
}

/// The user configuration file the status-row keys are read from and written
/// to (the resolved user scope, as every other writer resolves it).
pub fn user_config_path() -> std::path::PathBuf {
    config_core::paths::resolve_user_config_path(&config_core::paths::system_config_path())
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            active_sessions_activity_rows: Some(3),
            font_style: Some(FontStyle::Unicode),
            selection_dialog_style: Some(SelectionDialogStyle::Default),
            autocomplete_show_border: Some(true),
            workspace_suggestions: Some(false),
            workspace_terms_menu: Some(true),
            keymap: Some(KeymapConfig::default()),
            default_agents: None,
            configured_agent_software: None,
            // Default to split view so multiple task panes can be visible in a single window.
            // Users can override this in config via `default-split-mode`.
            default_split_mode: Some(SplitMode::Auto),
            mouse_enabled: Some(true),
            mcp_config_path: None,
            agent_sandbox_profile: None,
            agent_working_copy_mode: None,
            agent_harbor_fs_snapshots_provider: None,
            agent_tui_style: None,
            agent_output_format: None,
            agent_allow_network: None,
            agent_record_sessions: None,
            agent_arena_non_interactive: None,
            // Output settings default to native UI style with text format
            output_format: Some(DEFAULT_OUTPUT_FORMAT_STR.to_string()),
            agent_ui_style: Some(DEFAULT_AGENT_UI_STYLE_STR.to_string()),
            // Sandbox and recording settings default to false for safety
            allow_network: Some(DEFAULT_ALLOW_NETWORK),
            record_output: Some(DEFAULT_RECORD_OUTPUT),
            // Click-to-open defaults (M5): feature on; layout/editor derived.
            click_to_open: None,
            file_open_split_mode: None,
            side_split_direction: None,
            editor_open_command: None,
            editor_placement: None,
            editor: None,
            status_bar_cost: None,
            status_bar_cost_rate_window_minutes: None,
            status_bar_gutter: None,
            status_bar_layout: Default::default(),
            status_bar_config_path: None,
        }
    }
}

impl Settings {
    /// Load settings from configuration
    pub fn from_config() -> Result<Self, Box<dyn std::error::Error>> {
        let mut settings = Self::default();

        // Load configuration
        let paths = config_core::paths::discover_paths(None);
        let config = config_core::load_all(&paths, None)?;

        // Extract default agents if configured (full AgentChoice objects).
        if let Some(default_agents_config) = config.json.get("default-agents") {
            if let Ok(agents) =
                serde_json::from_value::<Vec<AgentChoice>>(default_agents_config.clone())
            {
                if !agents.is_empty() {
                    let mut normalized_agents = agents;
                    for agent in &mut normalized_agents {
                        let normalized = normalize_model_id_for_launch(&agent.model).to_string();
                        if normalized != agent.model {
                            agent.model = normalized;
                        }
                    }
                    settings.default_agents = Some(normalized_agents);
                }
            }
        }

        // When no explicit `default-agents` are configured, check for the
        // simpler `agents` key written by `ah onboard`.  This is a list of
        // agent software identifiers (e.g. ["claude-code", "copilot"]) that
        // acts as a software-level filter.  It will be resolved into concrete
        // `default_agents` once the available models are discovered.
        if settings.default_agents.is_none() {
            if let Some(agents_config) = config.json.get("agents") {
                if let Some(agents_arr) = agents_config.as_array() {
                    let software_ids: Vec<AgentSoftware> = agents_arr
                        .iter()
                        .filter_map(|v| v.as_str())
                        .filter_map(AgentSoftware::from_str_flexible)
                        .collect();
                    if !software_ids.is_empty() {
                        tracing::info!(
                            agents = ?software_ids,
                            "Loaded agent software filter from config"
                        );
                        settings.configured_agent_software = Some(software_ids);
                    }
                }
            }
        }

        // Extract default split mode if configured
        if let Some(default_split_mode_config) = config.json.get("default-split-mode") {
            if let Ok(split_mode) =
                serde_json::from_value::<SplitMode>(default_split_mode_config.clone())
            {
                settings.default_split_mode = Some(split_mode);
            }
        }

        // Click-to-open-file (Session-Viewer-UI-Extensions M5).
        // Autocomplete keys. `[general].*` is hoisted to the root at load time,
        // so both `workspace-suggestions = off` and `[general]
        // workspace-suggestions = off` arrive here as a root key.
        //
        // These were not read at all. `workspace-terms-menu` is documented in
        // Configuration.md and written by the settings dialog, and setting it
        // did nothing; `workspace-suggestions` had no key, so the feature could
        // not be turned off even deliberately. Reading them is what makes the
        // new `true` default a default rather than a hard-coded value.
        if let Some(v) = config.json.get("workspace-suggestions") {
            settings.workspace_suggestions = parse_on_off(v);
        }
        if let Some(v) = config.json.get("workspace-terms-menu") {
            settings.workspace_terms_menu = parse_on_off(v);
        }

        // `[session-viewer]` keys: click-to-open / file-open-split-mode.
        if let Some(sv) = config.json.get("session-viewer").and_then(|v| v.as_object()) {
            if let Some(v) = sv.get("click-to-open") {
                settings.click_to_open = parse_on_off(v);
            }
            if let Some(v) = sv.get("file-open-split-mode") {
                if let Ok(mode) = serde_json::from_value::<SplitMode>(v.clone()) {
                    settings.file_open_split_mode = Some(mode);
                }
            }
            if let Some(v) = sv.get("side-split-direction") {
                if let Ok(mode) = serde_json::from_value::<SplitMode>(v.clone()) {
                    settings.side_split_direction = Some(mode);
                }
            }
        }
        // `[editor]` keys: the `editor` value may be a plain program string or a
        // table carrying `open-command` / `placement`.
        match config.json.get("editor") {
            Some(serde_json::Value::String(prog)) => settings.editor = Some(prog.clone()),
            Some(serde_json::Value::Object(ed)) => {
                if let Some(v) = ed.get("program").and_then(|v| v.as_str()) {
                    settings.editor = Some(v.to_string());
                }
                if let Some(v) = ed.get("open-command").and_then(|v| v.as_str()) {
                    settings.editor_open_command = Some(v.to_string());
                }
                if let Some(v) = ed.get("placement").and_then(|v| v.as_str()) {
                    settings.editor_placement = Some(v.to_string());
                }
            }
            _ => {}
        }
        if let Some(v) = config.json.get("editor.open-command").and_then(|v| v.as_str()) {
            settings.editor_open_command = Some(v.to_string());
        }
        if let Some(v) = config.json.get("editor.placement").and_then(|v| v.as_str()) {
            settings.editor_placement = Some(v.to_string());
        }

        // Extract agent execution defaults from [agent] section if configured
        if let Some(agent_cfg) = config.json.get("agent") {
            if let Some(agent_obj) = agent_cfg.as_object() {
                if let Some(v) = agent_obj.get("sandbox-profile").and_then(|v| v.as_str()) {
                    settings.agent_sandbox_profile = Some(v.to_string());
                }
                if let Some(v) = agent_obj.get("working-copy-mode").and_then(|v| v.as_str()) {
                    settings.agent_working_copy_mode = Some(v.to_string());
                }
                if let Some(v) = agent_obj.get("fs-snapshots-provider").and_then(|v| v.as_str()) {
                    settings.agent_harbor_fs_snapshots_provider = Some(v.to_string());
                }
                if let Some(v) = agent_obj.get("tui-style").and_then(|v| v.as_str()) {
                    settings.agent_tui_style = Some(v.to_string());
                }
                if let Some(v) = agent_obj.get("output-format").and_then(|v| v.as_str()) {
                    settings.agent_output_format = Some(v.to_string());
                }
                if let Some(v) = agent_obj.get("allow-network").and_then(|v| v.as_bool()) {
                    settings.agent_allow_network = Some(v);
                }
                if let Some(v) = agent_obj.get("record-sessions").and_then(|v| v.as_bool()) {
                    settings.agent_record_sessions = Some(v);
                }
                if let Some(v) = agent_obj.get("arena-non-interactive").and_then(|v| v.as_bool()) {
                    settings.agent_arena_non_interactive = Some(v);
                }
            }
        }

        // Extract output format if configured
        if let Some(output_format_config) = config.json.get("output-format") {
            if let Some(output_format) = output_format_config.as_str() {
                settings.output_format = Some(output_format.to_string());
            }
        }

        // Extract agent UI style if configured (with backward compatibility alias)
        if let Some(ui_style_config) =
            config.json.get("agent-ui-style").or_else(|| config.json.get("output-flavor"))
        {
            if let Some(ui_style) = ui_style_config.as_str() {
                settings.agent_ui_style = Some(ui_style.to_string());
            }
        }

        // Extract allow-network from sandbox config if configured
        if let Some(sandbox_config) = config.json.get("sandbox") {
            if let Some(allow_network) = sandbox_config.get("allow-network") {
                if let Some(allow_network) = allow_network.as_bool() {
                    settings.allow_network = Some(allow_network);
                }
            }
        }

        // Extract record-output if configured
        if let Some(record_output_config) = config.json.get("record-output") {
            if let Some(record_output) = record_output_config.as_bool() {
                settings.record_output = Some(record_output);
            }
        }

        // Extract workspace terms menu toggle if configured.
        //
        // The Settings dialog currently persists General options under a `[general]` TOML
        // section, so we check there first. For forward/backward compatibility we also
        // accept the same key at the top level.
        if let Some(general_cfg) = config.json.get("general").and_then(|v| v.as_object()) {
            if let Some(v) = general_cfg.get("workspace-terms-menu").and_then(|v| v.as_bool()) {
                settings.workspace_terms_menu = Some(v);
            } else if let Some(v) =
                general_cfg.get("workspace_terms_menu").and_then(|v| v.as_bool())
            {
                settings.workspace_terms_menu = Some(v);
            }
        }

        if let Some(v) = config.json.get("workspace-terms-menu").and_then(|v| v.as_bool()) {
            settings.workspace_terms_menu = Some(v);
        } else if let Some(v) = config.json.get("workspace_terms_menu").and_then(|v| v.as_bool()) {
            settings.workspace_terms_menu = Some(v);
        }

        // `[tui.status-bar]` keys: the user file only.
        settings.status_bar_config_path = Some(paths.user.clone());
        if let Some(user) = std::fs::read_to_string(&paths.user)
            .ok()
            .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        {
            let (cost, window) = status_bar_cost_settings(&user);
            settings.status_bar_cost = cost;
            settings.status_bar_cost_rate_window_minutes = window;
            settings.status_bar_gutter = status_bar_gutter_setting(&user);
            settings.status_bar_layout = status_bar_layout(&user);
        }

        Ok(settings)
    }

    /// The figure the status row's cost segments show
    /// (`tui.status-bar.cost`, default real).
    pub fn status_bar_cost(&self) -> ah_llm_cost::session_cost::CostChoice {
        self.status_bar_cost.unwrap_or_default()
    }

    /// The spending rate's window in minutes (`tui.status-bar.cost-rate-window`,
    /// default 5).
    pub fn status_bar_cost_rate_window_minutes(&self) -> u64 {
        self.status_bar_cost_rate_window_minutes
            .unwrap_or(ah_llm_cost::session_cost::MAX_RATE_WINDOW_MINUTES)
    }

    /// The native views' status-row gutter setting (`tui.status-bar.gutter`,
    /// default `"auto"`).
    pub fn status_bar_gutter(&self) -> crate::view::status_bar::GutterSetting {
        self.status_bar_gutter.unwrap_or_default()
    }

    /// Get the number of activity rows, with default fallback
    pub fn activity_rows(&self) -> usize {
        self.active_sessions_activity_rows.unwrap_or(3)
    }

    /// Get the font style, with default fallback
    pub fn font_style(&self) -> FontStyle {
        self.font_style.clone().unwrap_or(FontStyle::Unicode)
    }

    /// Get the selection dialog style, with default fallback
    pub fn selection_dialog_style(&self) -> SelectionDialogStyle {
        self.selection_dialog_style.clone().unwrap_or(SelectionDialogStyle::Default)
    }

    /// Get whether to show borders on autocomplete menus, with default fallback
    pub fn autocomplete_show_border(&self) -> bool {
        self.autocomplete_show_border.unwrap_or(true)
    }

    /// Whether workspace-driven suggestions are enabled (default **false**,
    /// which contradicts the specification -- see below).
    ///
    /// `InlineAutocomplete::with_dependencies` starts
    /// `suspended: !workspace_suggestions`, and a suspended autocomplete
    /// returns from `after_textarea_change` before it looks at the text, so
    /// this `false` is what makes the dashboard's `@`, `/`, `~` and terms
    /// completion inert in every build a user can run. Every test of the
    /// feature sets `Some(true)` explicitly, which is why the suite never
    /// noticed. `Task-Entry-TUI-PRD.md` describes those triggers as present.
    ///
    /// It stays `false` because turning it on is not yet shippable, not
    /// because the specification is wrong. Flipping it to `true` and running
    /// `ah-tui` measures key-input echo in `ds011_draft_card_text_entry` at
    /// **20.49 s against a 20 s budget**, up from 4.38 s, and
    /// `shift_enter_multiline_pty` at 10.10 s, up from 4.01 s -- a live
    /// autocomplete floods `rx_ui`, which the dashboard loop's
    /// `select_biased!` prefers over the key-event arm. That test's own
    /// comment is explicit that a multi-second echo is a product defect and
    /// the budget must not simply be raised.
    ///
    /// The work is therefore: get the suggestion refresh off the input path,
    /// re-measure those two cases, and then flip this. Until then the feature
    /// is reachable deliberately -- `workspace-suggestions = on` is now read
    /// from the configuration, which it previously was not.
    pub fn workspace_suggestions(&self) -> bool {
        self.workspace_suggestions.unwrap_or(false)
    }

    /// Whether inline workspace terms show a popup menu (default true)
    pub fn workspace_terms_menu(&self) -> bool {
        self.workspace_terms_menu.unwrap_or(true)
    }

    /// Get whether mouse support is enabled (default true)
    pub fn mouse_enabled(&self) -> bool {
        self.mouse_enabled.unwrap_or(true)
    }

    /// Get the default split mode, with fallback to None
    pub fn default_split_mode(&self) -> SplitMode {
        self.default_split_mode.unwrap_or(SplitMode::None)
    }

    /// Whether click-to-open is enabled (`session-viewer.click-to-open`,
    /// default `on`).
    pub fn click_to_open(&self) -> bool {
        self.click_to_open.unwrap_or(true)
    }

    /// The in-viewer file-open split mode (`session-viewer.file-open-split-mode`),
    /// inheriting `default-split-mode` when unset.
    pub fn file_open_split_mode(&self) -> SplitMode {
        self.file_open_split_mode.unwrap_or_else(|| self.default_split_mode())
    }

    /// The side split's direction (`session-viewer.side-split-direction`),
    /// inheriting `default-split-mode` when unset.
    pub fn side_split_direction(&self) -> SplitMode {
        self.side_split_direction.unwrap_or_else(|| self.default_split_mode())
    }

    /// The editor program (`editor`), defaulting to `$EDITOR`/`$VISUAL` then
    /// `nvim`.
    pub fn editor_program(&self) -> String {
        self.editor
            .clone()
            .or_else(|| std::env::var("VISUAL").ok())
            .or_else(|| std::env::var("EDITOR").ok())
            .unwrap_or_else(|| "nvim".to_string())
    }

    /// The editor open-command template (`editor.open-command`); empty ⇒ derive
    /// from [`Self::editor_program`].
    pub fn editor_open_command(&self) -> String {
        self.editor_open_command.clone().unwrap_or_default()
    }

    /// The editor placement (`editor.placement`), defaulting to `new-pane`.
    pub fn editor_placement(&self) -> crate::click_to_open::EditorPlacement {
        self.editor_placement
            .as_deref()
            .and_then(crate::click_to_open::EditorPlacement::parse)
            .unwrap_or_default()
    }

    /// Get the keymap configuration, with default fallback
    pub fn keymap(&self) -> KeymapConfig {
        self.keymap.clone().unwrap_or_default()
    }

    /// Get the MCP config path
    pub fn mcp_config_path(&self) -> Option<String> {
        self.mcp_config_path.clone()
    }

    /// Get the output format (defaults to "text")
    pub fn output_format(&self) -> String {
        self.output_format
            .clone()
            .unwrap_or_else(|| DEFAULT_OUTPUT_FORMAT_STR.to_string())
    }

    /// Get the agent UI style (defaults to "native")
    pub fn agent_ui_style(&self) -> String {
        self.agent_ui_style
            .clone()
            .unwrap_or_else(|| DEFAULT_AGENT_UI_STYLE_STR.to_string())
    }

    /// Get the allow_network setting (defaults to false)
    pub fn allow_network(&self) -> bool {
        self.allow_network.unwrap_or(DEFAULT_ALLOW_NETWORK)
    }

    /// Get the record_output setting (defaults to false)
    pub fn record_output(&self) -> bool {
        self.record_output.unwrap_or(DEFAULT_RECORD_OUTPUT)
    }

    /// Whether arena mode is non-interactive (defaults to false — interactive).
    ///
    /// When true, arena agents run to completion without reprompting, and
    /// picking a winner does not kill the loser or collapse the arena.
    /// When false (the default), agents can be reprompted and picking a
    /// winner kills the loser and collapses the arena to a single card.
    pub fn arena_non_interactive(&self) -> bool {
        self.agent_arena_non_interactive.unwrap_or(false)
    }

    /// Resolve the software-level `configured_agent_software` filter into
    /// concrete `default_agents` entries using the freshly-discovered
    /// `available_models` from the agent catalog.
    ///
    /// This should be called once after the agent enumerator has provided the
    /// available models (and only when `default_agents` is still `None` — i.e.
    /// no explicit `default-agents` was set in the config).
    ///
    /// Every available model whose software matches one of the configured
    /// identifiers is cloned **unchanged** into `default_agents` so it
    /// appears as **enabled** in both the Agent Selector modal and the
    /// Settings → Active Agents tab.
    ///
    /// Important: the cloned entries preserve the original `count` (and all
    /// other fields) from the catalog so that `PartialEq` comparisons in the
    /// Settings dialog (`enabled_agents.contains(choice)`) succeed.
    /// Pre-selection of a single model for the draft card is handled
    /// separately by the caller.
    pub fn resolve_configured_agent_software(&mut self, available_models: &[AgentChoice]) {
        if self.default_agents.is_some() {
            return;
        }

        let software_filter = match &self.configured_agent_software {
            Some(filter) if !filter.is_empty() => filter,
            _ => return,
        };

        let resolved: Vec<AgentChoice> = available_models
            .iter()
            .filter(|m| software_filter.contains(&m.agent.software))
            .cloned()
            .collect();

        if resolved.is_empty() {
            tracing::warn!(
                filter = ?software_filter,
                "No available models matched the configured agent software filter"
            );
            return;
        }

        tracing::info!(
            count = resolved.len(),
            filter = ?software_filter,
            "Resolved configured agent software into default agents"
        );
        self.default_agents = Some(resolved);
    }
}

// Display implementations replacing inherent to_string methods
impl std::fmt::Display for KeyMatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};

        let mut parts = Vec::new();

        if self.required.contains(KeyModifiers::CONTROL) {
            parts.push("Ctrl");
        }
        if self.required.contains(KeyModifiers::ALT) {
            parts.push("Alt");
        }
        if self.required.contains(KeyModifiers::SHIFT) {
            parts.push("Shift");
        }
        if self.required.contains(KeyModifiers::SUPER) {
            parts.push("Cmd");
        }

        let key_str = match &self.code {
            // 0x1E is written `Ctrl+^` whichever spelling bound it.
            KeyCode::Char(_) if self.is_ctrl_caret() => "^".to_string(),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "Enter".to_string(),
            KeyCode::Tab => "Tab".to_string(),
            KeyCode::Esc => "Esc".to_string(),
            KeyCode::Backspace => "Backspace".to_string(),
            KeyCode::Delete => "Delete".to_string(),
            KeyCode::Up => "Up".to_string(),
            KeyCode::Down => "Down".to_string(),
            KeyCode::Left => "Left".to_string(),
            KeyCode::Right => "Right".to_string(),
            KeyCode::Home => "Home".to_string(),
            KeyCode::End => "End".to_string(),
            KeyCode::PageUp => "PageUp".to_string(),
            KeyCode::PageDown => "PageDown".to_string(),
            KeyCode::F(n) => format!("F{}", n),
            _ => "Unknown".to_string(),
        };

        if !parts.is_empty() {
            write!(f, "{}+{}", parts.join("+"), key_str)
        } else {
            write!(f, "{}", key_str)
        }
    }
}

impl std::fmt::Display for KeyBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.super_key {
            parts.push("Cmd");
        }

        if !parts.is_empty() {
            write!(f, "{}+{}", parts.join("+"), self.key)
        } else {
            write!(f, "{}", self.key)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    /// Test that OpenRepositorySwitcher operation has proper metadata configured
    #[test]
    fn test_open_repository_switcher_metadata() {
        let op = KeyboardOperation::OpenRepositorySwitcher;

        // Check localization key
        assert_eq!(
            op.localization_key(),
            "shortcut-open-repository-switcher",
            "OpenRepositorySwitcher should have correct localization key"
        );

        // Check description
        assert_eq!(
            op.english_description(),
            "Open repository switcher",
            "OpenRepositorySwitcher should have correct description"
        );
    }

    /// Test that default keybindings include Ctrl+R for OpenRepositorySwitcher
    #[test]
    fn test_open_repository_switcher_default_shortcut() {
        let keymap = KeymapConfig::default();

        // Check that the shortcut is configured
        assert!(
            keymap.open_repository_switcher.is_some(),
            "OpenRepositorySwitcher should have default shortcuts configured"
        );

        let matchers = keymap.open_repository_switcher.as_ref().unwrap();
        assert!(
            !matchers.is_empty(),
            "Should have at least one default shortcut"
        );

        // Verify Ctrl+R matches
        let ctrl_r = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);

        let matches = keymap.matches(KeyboardOperation::OpenRepositorySwitcher, &ctrl_r);
        assert!(
            matches,
            "Ctrl+R should match OpenRepositorySwitcher operation"
        );
    }

    /// Test that Ctrl+R is correctly resolved via get_matchers
    #[test]
    fn test_open_repository_switcher_get_matchers() {
        let keymap = KeymapConfig::default();
        let matchers = keymap.get_matchers(KeyboardOperation::OpenRepositorySwitcher);

        assert!(
            !matchers.is_empty(),
            "get_matchers should return shortcuts for OpenRepositorySwitcher"
        );
    }

    /// Test that OpenRepositorySwitcher is included in operation definitions
    #[test]
    fn test_open_repository_switcher_in_definitions() {
        let definitions = KeymapConfig::get_operation_definitions();

        let found = definitions
            .iter()
            .any(|def| def.operation == KeyboardOperation::OpenRepositorySwitcher);

        assert!(
            found,
            "OpenRepositorySwitcher should be included in operation definitions"
        );
    }

    /// Test that both lowercase 'r' and uppercase 'R' match for Ctrl+R
    #[test]
    fn test_open_repository_switcher_case_insensitive() {
        let keymap = KeymapConfig::default();

        // Test lowercase 'r' with Ctrl
        let ctrl_lowercase_r = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(
            keymap.matches(KeyboardOperation::OpenRepositorySwitcher, &ctrl_lowercase_r),
            "Ctrl+r (lowercase) should match OpenRepositorySwitcher"
        );

        // Test uppercase 'R' with Ctrl
        let ctrl_uppercase_r = KeyEvent::new(KeyCode::Char('R'), KeyModifiers::CONTROL);
        assert!(
            keymap.matches(KeyboardOperation::OpenRepositorySwitcher, &ctrl_uppercase_r),
            "Ctrl+R (uppercase) should match OpenRepositorySwitcher"
        );
    }

    // ── resolve_configured_agent_software tests ──────────────────────

    /// Helper: build a minimal `AgentChoice` for test assertions.
    fn make_agent(software: AgentSoftware, model: &str) -> AgentChoice {
        AgentChoice {
            agent: AgentSoftwareBuild {
                software,
                version: "latest".to_string(),
            },
            model: model.to_string(),
            count: 0,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }
    }

    #[test]
    fn test_resolve_configured_agent_software_populates_default_agents() {
        let mut settings = Settings {
            default_agents: None,
            configured_agent_software: Some(vec![AgentSoftware::Claude, AgentSoftware::Copilot]),
            ..Settings::default()
        };

        let available = vec![
            make_agent(AgentSoftware::Claude, "sonnet"),
            make_agent(AgentSoftware::Claude, "opus"),
            make_agent(AgentSoftware::Copilot, "gpt-4"),
            make_agent(AgentSoftware::Gemini, "pro"),
        ];

        settings.resolve_configured_agent_software(&available);

        let resolved = settings.default_agents.expect("should be Some after resolution");
        assert_eq!(
            resolved.len(),
            3,
            "Claude Sonnet, Claude Opus, Copilot GPT-4"
        );

        // Entries are cloned unchanged from the catalog so that PartialEq
        // comparisons in the Settings dialog succeed.
        assert_eq!(resolved[0], available[0], "first entry unchanged");
        assert_eq!(resolved[1], available[1], "second entry unchanged");
        assert_eq!(resolved[2], available[2], "third entry unchanged");

        // Gemini should NOT be included
        assert!(
            resolved.iter().all(|a| a.agent.software != AgentSoftware::Gemini),
            "Gemini should not be included"
        );
    }

    #[test]
    fn test_resolve_configured_agent_software_noop_when_default_agents_set() {
        let explicit = vec![make_agent(AgentSoftware::Gemini, "pro")];
        let mut settings = Settings {
            default_agents: Some(explicit.clone()),
            configured_agent_software: Some(vec![AgentSoftware::Claude]),
            ..Settings::default()
        };

        let available = vec![
            make_agent(AgentSoftware::Claude, "sonnet"),
            make_agent(AgentSoftware::Gemini, "pro"),
        ];

        settings.resolve_configured_agent_software(&available);

        // default_agents should be unchanged — explicit config takes precedence
        let resolved = settings.default_agents.unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].agent.software, AgentSoftware::Gemini);
    }

    #[test]
    fn test_resolve_configured_agent_software_noop_when_no_filter() {
        let mut settings = Settings {
            default_agents: None,
            configured_agent_software: None,
            ..Settings::default()
        };

        let available = vec![make_agent(AgentSoftware::Claude, "sonnet")];

        settings.resolve_configured_agent_software(&available);

        assert!(
            settings.default_agents.is_none(),
            "should remain None without a filter"
        );
    }

    #[test]
    fn test_resolve_configured_agent_software_no_matches() {
        let mut settings = Settings {
            default_agents: None,
            configured_agent_software: Some(vec![AgentSoftware::Copilot]),
            ..Settings::default()
        };

        // Only Claude models available — no Copilot match
        let available = vec![make_agent(AgentSoftware::Claude, "sonnet")];

        settings.resolve_configured_agent_software(&available);

        assert!(
            settings.default_agents.is_none(),
            "should stay None when nothing matches the filter"
        );
    }

    #[test]
    fn test_resolve_configured_agent_software_empty_available() {
        let mut settings = Settings {
            default_agents: None,
            configured_agent_software: Some(vec![AgentSoftware::Claude]),
            ..Settings::default()
        };

        settings.resolve_configured_agent_software(&[]);

        assert!(
            settings.default_agents.is_none(),
            "should stay None with empty catalog"
        );
    }
}
