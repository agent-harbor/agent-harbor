// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal User Interface for agent-harbor
//!
//! This crate provides a Ratatui-based TUI for creating, monitoring,
//! and managing agent coding sessions with seamless multiplexer integration.

pub mod account_limits;
pub mod acp_client;
pub(crate) mod activity_tree;
pub mod agent_session_loop;
pub mod attention;
pub mod checkpoint_schedule;
pub mod click_to_open;
pub mod clock;
pub mod compositor;
pub mod dashboard_loop;
pub mod error;
pub mod event;
pub mod external_focus;
pub mod follower_updates;
pub mod frame_pacer;
pub mod fusion_schedule;
pub mod golden;
pub mod injection_wake;
pub mod inline_prompt;
pub mod lineage;
pub mod live_keys;
pub mod live_mouse;
pub mod live_relay;
pub mod live_usage_feed;
pub mod llm_traffic;
pub mod local_context_source;
pub mod model_names;
pub mod msg;
pub mod native_tui_question_pipe;
pub mod notification_inject;
/// The headless passthrough recorder's control connection to the task
/// manager, fed from its own session socket.
pub mod passthrough_control_bridge;
pub mod record;
mod record_native_sessions;
pub mod recorder_control_link;
pub mod replay;
pub mod runner_adopt;
pub mod runner_handover;
pub mod runner_upgrade;
pub mod scheduled_tasks;
/// The recorded session's safety machinery: its removal policy, its
/// enforcement self-test, and the gate the question pipe asks before it
/// answers a destructive-command confirmation.
/// @spec specs/Agent-Safety-Prompts.md
pub mod session_safety;
pub mod session_viewer_deps;
pub mod settings;
pub mod shell_completion;
/// The investigating agent session a silence incident starts, its read-only
/// boundary, its per-session budget and the verdict it ends with.
/// @spec specs/Halt-Discovery.md
pub mod silence_investigation;
pub mod status_widgets;
pub mod switchable;
pub mod task;
pub mod terminal;
pub mod theme;
pub mod threading;
pub mod tui_config;
pub mod view;
pub mod view_model;
pub mod viewer;
pub mod workspace_tools;

// The unit tests' own `AH_HOME`, as every ah-tui test binary has: the
// Settings dialog's User scope must never resolve to the real user
// configuration in a test.
#[cfg(test)]
#[path = "../tests/support/user_config_home.rs"]
mod user_config_home;

// Re-export input types for testing and advanced usage
pub use view_model::input::{InputResult, InputState};

pub use error::*;
pub use golden::*;
pub use msg::*;
pub use session_viewer_deps::{AgentSessionDependencies, AgentSessionUiMode};
pub use settings::{
    FontStyle, KeyMatcher, KeyboardLocalization, KeyboardOperation, KeyboardShortcut, MetaKey,
    Platform, SelectionDialogStyle, Settings,
};
pub use task::{AgentSelection, ButtonFocus, ModalState, Task, TaskState};

// Re-export workspace files enumerator types from ah-core
pub use ah_core::{RepositoryFile, WorkspaceFilesEnumerator};
pub use view::{Theme, ViewCache};
pub use view_model::{
    AgentActivityRow,
    AgentSelectionViewModel,
    AutoSaveState,
    ButtonStyle,
    ButtonViewModel,
    DashboardFocusState,
    DeliveryIndicator,
    DraftSaveState,
    FilterOptions,
    FooterAction,
    ModalType,
    ModalViewModel,
    // Dashboard ViewModel types
    MouseAction,
    Msg,
    // Plan modal (IP-M11)
    PlanIterationPicker,
    PlanModalFocus,
    PlanModalViewModel,
    SearchMode,
    SettingsFieldType,
    SettingsFieldViewModel,
    StatusBarViewModel,
    TaskCardInfo,
    TaskCardType,
    TaskCardTypeEnum,
    TaskEntryControlsViewModel,
    TaskEntryViewModel,
    TaskExecutionViewModel,
    TaskItem,
    TaskMetadataViewModel,
    TaskStatusFilter,
    TimeRangeFilter,
    ViewModel,
    phase_to_status_text,
};
pub use viewer::{
    ReplayKeyOutcome, ReplayViewer, ViewerConfig, ViewerContextBreakdown, ViewerEventLoop,
};

use ratatui::{Terminal, backend::TestBackend};

/// Helpers for tests/runners to render with a deterministic backend
pub fn create_test_terminal(width: u16, height: u16) -> Terminal<TestBackend> {
    let backend = TestBackend::new(width, height);
    Terminal::new(backend).expect("test terminal")
}
