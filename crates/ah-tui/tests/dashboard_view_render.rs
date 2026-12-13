// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Golden snapshot tests for Dashboard view rendering
//!
//! These tests capture the visual output of individual dashboard components as ASCII snapshots
//! with accompanying SVG files for human inspection.

mod common;
mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::theme::Theme;
use ah_tui::view::draft_card;
use ah_tui::view_model::agents_selector_model::{
    AdvancedLaunchOptions, LaunchOptionsColumn, LaunchOptionsViewModel,
};
use ah_tui::view_model::autocomplete::InlineAutocomplete;
use ah_tui::view_model::task_entry::{
    CardFocusElement, SubmissionState, TaskEntryControlsViewModel, TaskEntryViewModel,
};
use ah_tui::view_model::task_execution::{
    AgentActivityRow, ArenaOutcome, ArenaSideViewModel, ArenaTaskViewModel, TaskCardType,
    TaskExecutionInfoViewModel, TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{
    BranchDisplayItem, BranchRestriction, BranchSortOrder, ButtonStyle, ButtonViewModel,
    DashboardFocusState, DraftSaveState, ModalState, ModalType, ModalViewModel,
    SettingsDialogState, ViewModel, branch_picker,
};
use ratatui::buffer::Buffer;
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Clear};
use support::dashboard_render::{framed_ascii, render_dashboard_buffer};
use support::{STANDARD_THEMES, STANDARD_VIEWPORTS};

/// Configure insta for dashboard snapshots
fn make_settings() -> insta::Settings {
    let mut settings = insta::Settings::clone_current();
    settings.set_snapshot_suffix("");
    settings.set_snapshot_path("dashboard_view_render");
    settings
}

/// Helper to create a test draft card ViewModel
fn create_test_draft_card() -> TaskEntryViewModel {
    let mut textarea = tui_textarea::TextArea::default();
    textarea.insert_str("Implement user authentication with JWT tokens");

    TaskEntryViewModel {
        id: "draft-1".to_string(),
        repository: "agent-harbor".to_string(),
        branch: "feature/auth".to_string(),
        selected_agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        arena_mode_enabled: false,
        arena_mode_available: false,
        arena_opponent: None,
        created_at: "2025-01-15T14:00:00Z".to_string(),
        height: 10,
        controls: TaskEntryControlsViewModel {
            repository_button: ButtonViewModel {
                text: "agent-harbor".to_string(),
                is_focused: false,
                style: ButtonStyle::Normal,
            },
            branch_button: ButtonViewModel {
                text: "feature/auth".to_string(),
                is_focused: false,
                style: ButtonStyle::Normal,
            },
            model_button: ButtonViewModel {
                text: "Claude Sonnet".to_string(),
                is_focused: false,
                style: ButtonStyle::Normal,
            },
            go_button: ButtonViewModel {
                text: "GO".to_string(),
                is_focused: false,
                style: ButtonStyle::Active,
            },
        },
        save_state: DraftSaveState::Unsaved,
        description: textarea,
        focus_element: CardFocusElement::TaskDescription,
        auto_save_timer: None,
        dirty_generation: 0,
        last_saved_generation: 0,
        pending_save_request_id: None,
        pending_save_invalidated: false,
        advanced_options: None,
        repositories_enumerator: None,
        branches_enumerator: None,
        autocomplete: InlineAutocomplete::new_for_test(),
        submission_state: SubmissionState::Idle,
        is_agent_processing: false,
        repository_id: None,
        repository_catalog_missing: false,
        // Branch enhancement metadata (Phase 4.5.7)
        branch_icon: ah_tui::view_model::BranchIcon::default(),
        branch_state: ah_tui::view_model::BranchState::default(),
        branch_ahead_behind: None,
        working_tree_dirty: false,
        branch_missing: false,
    }
}

/// Helper to create a test active task card
fn create_test_active_card() -> TaskExecutionViewModel {
    let agent_choice = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let task = TaskExecution {
        id: "task-001".to_string(),
        repository: "agent-harbor".to_string(),
        branch: "main".to_string(),
        agents: vec![agent_choice.clone()],
        state: TaskState::Running,
        timestamp: "2025-01-15T14:22:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    let metadata = TaskMetadataViewModel {
        repository: "agent-harbor".to_string(),
        branch: "main".to_string(),
        models: vec![agent_choice],
        state: TaskState::Running,
        timestamp: "14:22".to_string(),
        delivery_indicators: "".to_string(),
    };

    let activity = vec![
        AgentActivityRow::AgentThought {
            thought: "Analyzing authentication flow".to_string(),
        },
        AgentActivityRow::ToolUse {
            command: None,
            tool_name: "search_codebase".to_string(),
            tool_execution_id: "tool-1".to_string(),
            last_line: Some("Found 12 matches in 5 files".to_string()),
            completed: false,
            status: ah_domain_types::task::ToolStatus::Started,
            pipeline: None,
            start_time: std::time::Instant::now(),
            end_time: None,
        },
        AgentActivityRow::AgentEdit {
            file_path: "src/auth/mod.rs".to_string(),
            lines_added: 15,
            lines_removed: 3,
            description: Some("Add JWT validation".to_string()),
        },
    ];

    TaskExecutionViewModel {
        id: "task-001".to_string(),
        task,
        title: "Implement JWT authentication".to_string(),
        metadata,
        info: TaskExecutionInfoViewModel::default(),
        height: 10,
        card_type: TaskCardType::Active {
            activity_entries: activity,
            pause_delete_buttons: "".to_string(),
        },
        recent_output: std::collections::VecDeque::new(),
        arena_originated: false,
        battle_complete: false,
        arena: None,
        launch_command: None,
        focus_element: ah_tui::view_model::TaskExecutionFocusState::None,
        needs_redraw: false,
        show_logs: false,
        started_at: None,
        stopped_at: None,
        estimated_input_tokens: 0,
        estimated_output_tokens: 0,
        cumulative_running: chrono::Duration::zero(),
        last_running_start: None,
        token_usage: ah_tui::view_model::token_usage::TokenUsageVM::default(),
        prepared_workspace: Default::default(),
        collapsed_winner_session_id: None,
        last_tool_use_event: None,
    }
}

/// Helper to create a test completed task card
fn create_test_completed_card() -> TaskExecutionViewModel {
    let agent_choice = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "opus".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Opus".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let task = TaskExecution {
        id: "task-002".to_string(),
        repository: "agent-harbor".to_string(),
        branch: "feature/payments".to_string(),
        agents: vec![agent_choice.clone()],
        state: TaskState::Completed,
        timestamp: "2025-01-15T12:15:00Z".to_string(),
        activity: vec!["edit1".to_string(), "edit2".to_string()],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    let metadata = TaskMetadataViewModel {
        repository: "agent-harbor".to_string(),
        branch: "feature/payments".to_string(),
        models: vec![agent_choice],
        state: TaskState::Completed,
        timestamp: "12:15".to_string(),
        delivery_indicators: "⎇ feature/payments".to_string(),
    };

    TaskExecutionViewModel {
        id: "task-002".to_string(),
        task,
        title: "Add payment processing".to_string(),
        metadata,
        info: TaskExecutionInfoViewModel::default(),
        height: 10,
        card_type: TaskCardType::Completed {
            delivery_indicators: "⎇ feature/payments".to_string(),
        },
        recent_output: std::collections::VecDeque::from(vec![
            "edit1".to_string(),
            "edit2".to_string(),
        ]),
        arena_originated: false,
        battle_complete: false,
        arena: None,
        launch_command: None,
        focus_element: ah_tui::view_model::TaskExecutionFocusState::None,
        needs_redraw: false,
        show_logs: false,
        started_at: None,
        stopped_at: None,
        estimated_input_tokens: 0,
        estimated_output_tokens: 0,
        cumulative_running: chrono::Duration::zero(),
        last_running_start: None,
        token_usage: ah_tui::view_model::token_usage::TokenUsageVM::default(),
        prepared_workspace: Default::default(),
        collapsed_winner_session_id: None,
        last_tool_use_event: None,
    }
}

/// Render a draft card to a buffer
fn render_draft_card(
    card: &TaskEntryViewModel,
    width: u16,
    height: u16,
    theme: &Theme,
    is_selected: bool,
) -> Buffer {
    let area = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };

    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();

    terminal
        .draw(|frame| {
            draft_card::render_draft_card(frame, area, card, theme, is_selected);
        })
        .unwrap();

    terminal.backend().buffer().clone()
}

/// Helper to draw a string at a specific position with color
fn draw_string_at(frame: &mut Frame, x: u16, y: u16, s: &str, color: ratatui::style::Color) {
    for (i, ch) in s.chars().enumerate() {
        if let Some(cell) = frame.buffer_mut().cell_mut((x + i as u16, y)) {
            cell.set_char(ch);
            cell.set_fg(color);
        }
    }
}

/// Render a task execution card to a buffer using single-pass three-line rendering
fn render_task_card(
    card: &TaskExecutionViewModel,
    width: u16,
    height: u16,
    theme: &Theme,
    is_selected: bool,
) -> Buffer {
    let area = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };

    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();

    terminal
        .draw(|frame| {
            // Clear and set background
            frame.render_widget(Clear, area);
            frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);

            let display_title = match card.card_type {
                TaskCardType::Active { .. } => {
                    if card.title.len() > 40 {
                        format!("{}...", &card.title[..37])
                    } else {
                        card.title.clone()
                    }
                }
                TaskCardType::Completed { .. } | TaskCardType::Merged { .. } => {
                    let title = if card.title.len() > 35 {
                        format!("{}...", &card.title[..32])
                    } else {
                        card.title.clone()
                    };
                    format!("✓ {}", title)
                }
            };

            let border_color = if is_selected {
                theme.primary
            } else {
                theme.dim_border
            };

            // Render top border with integrated title box in single pass (three lines)
            let top_y = area.y;
            let main_y = area.y + 1;
            let bottom_y = area.y + 2;

            let mut x = area.x;

            // 1) Leading corner fragment
            draw_string_at(frame, x, top_y, "  ", border_color);
            draw_string_at(frame, x, main_y, "╭─", border_color);
            draw_string_at(frame, x, bottom_y, "│ ", border_color);
            x += 2;

            // 2) Title box
            let title_width = ah_tui::view::title_box::render_title_box_three_lines(
                frame,
                x,
                top_y,
                &display_title,
                border_color,
                theme.text,
            );
            x += title_width;

            // 3) Rest of top border to the right edge
            let remaining =
                (area.width as usize).saturating_sub((x - area.x) as usize).saturating_sub(1);
            draw_string_at(frame, x, top_y, &" ".repeat(remaining), border_color);
            draw_string_at(frame, x, main_y, &"─".repeat(remaining), border_color);
            draw_string_at(frame, x, bottom_y, &" ".repeat(remaining), border_color);
            x += remaining as u16;

            // 4) Closing corner
            draw_string_at(frame, x, top_y, " ", border_color);
            draw_string_at(frame, x, main_y, "╮", border_color);
            draw_string_at(frame, x, bottom_y, "│", border_color);

            // Body area (just render left/right borders for simplicity in tests)
            let body_height = height.saturating_sub(4); // 3 for top, 1 for bottom
            let body_area = Rect {
                x: area.x,
                y: area.y + 3,
                width: area.width,
                height: body_height,
            };

            frame.render_widget(
                Block::default()
                    .borders(Borders::LEFT | Borders::RIGHT)
                    .border_style(Style::default().fg(border_color))
                    .style(Style::default().bg(theme.bg)),
                body_area,
            );

            // Bottom border
            let bottom_y = area.y + 3 + body_height;
            draw_string_at(frame, area.x, bottom_y, "╰", border_color);
            draw_string_at(
                frame,
                area.x + 1,
                bottom_y,
                &"─".repeat(area.width.saturating_sub(2) as usize),
                border_color,
            );
            draw_string_at(frame, area.x + area.width - 1, bottom_y, "╯", border_color);
        })
        .unwrap();

    terminal.backend().buffer().clone()
}

/// Generate both ASCII and SVG snapshots for a buffer
fn create_snapshot(name: &str, buffer: &Buffer) -> String {
    // Generate SVG sidecar for visual inspection
    let svg_name = format!("dashboard_view_render/{name}");
    support::write_svg_sidecar(&svg_name, buffer);

    // Return ASCII representation for snapshot comparison
    support::buffer_to_ascii(buffer)
}

/// Helper to assert snapshots across all standard sizes and themes
fn assert_snapshots_all_sizes_and_themes_draft(
    base: &str,
    card: &TaskEntryViewModel,
    is_selected: bool,
) {
    for &(theme_name, theme_fn) in STANDARD_THEMES {
        let theme = theme_fn();
        for &(w, h) in STANDARD_VIEWPORTS {
            let name = format!("{base}__{theme_name}__{w}x{h}");
            let buffer = render_draft_card(card, w, h, &theme, is_selected);
            let snapshot = create_snapshot(&name, &buffer);
            insta::assert_snapshot!(name, snapshot);
        }
    }
}

/// Helper to assert snapshots across all standard sizes and themes for task cards
fn assert_snapshots_all_sizes_and_themes_task(
    base: &str,
    card: &TaskExecutionViewModel,
    is_selected: bool,
) {
    for &(theme_name, theme_fn) in STANDARD_THEMES {
        let theme = theme_fn();
        for &(w, h) in STANDARD_VIEWPORTS {
            let name = format!("{base}__{theme_name}__{w}x{h}");
            let buffer = render_task_card(card, w, h, &theme, is_selected);
            let snapshot = create_snapshot(&name, &buffer);
            insta::assert_snapshot!(name, snapshot);
        }
    }
}

/// Verifies draft card renders correctly in unfocused state.
#[test]
fn renders_draft_card_basic() {
    let _guard = make_settings().bind_to_scope();
    let card = create_test_draft_card();
    assert_snapshots_all_sizes_and_themes_draft("draft_card_basic", &card, false);
}

/// Verifies draft card renders with focus styling when selected.
#[test]
fn renders_draft_card_focused() {
    let _guard = make_settings().bind_to_scope();
    let card = create_test_draft_card();
    assert_snapshots_all_sizes_and_themes_draft("draft_card_focused", &card, true);
}

/// Verifies draft card repository button shows focus styling.
#[test]
fn renders_draft_card_with_focused_repository_button() {
    let _guard = make_settings().bind_to_scope();
    let mut card = create_test_draft_card();
    card.focus_element = CardFocusElement::RepositorySelector;
    assert_snapshots_all_sizes_and_themes_draft("draft_card_repository_focused", &card, true);
}

/// Verifies draft card GO button shows focus styling.
#[test]
fn renders_draft_card_with_focused_go_button() {
    let _guard = make_settings().bind_to_scope();
    let mut card = create_test_draft_card();
    card.focus_element = CardFocusElement::GoButton;
    assert_snapshots_all_sizes_and_themes_draft("draft_card_go_button_focused", &card, true);
}

/// Verifies active task card renders with activity entries.
#[test]
fn renders_active_task_card() {
    let _guard = make_settings().bind_to_scope();
    let card = create_test_active_card();
    assert_snapshots_all_sizes_and_themes_task("active_task_card", &card, false);
}

/// Verifies completed task card renders with checkmark and indicators.
#[test]
fn renders_completed_task_card() {
    let _guard = make_settings().bind_to_scope();
    let card = create_test_completed_card();
    assert_snapshots_all_sizes_and_themes_task("completed_task_card", &card, false);
}

// ===================================================================
// Full-dashboard rendering helpers and tests
// ===================================================================
//
// The tests below render the complete dashboard view (including layout,
// footer bar, and modal overlays) via `render_dashboard_buffer()`.
// This exercises the real rendering pipeline rather than the simplified
// single-card renderers above.

/// Helper to create a test arena task card with configurable side states.
///
/// Creates a two-agent arena card (Claude Sonnet vs GPT-5.2 Codex) with
/// the specified task states, outcomes, and battle completion flag.
fn create_test_arena_card(
    left_state: TaskState,
    right_state: TaskState,
    left_outcome: ArenaOutcome,
    right_outcome: ArenaOutcome,
    battle_complete: bool,
) -> TaskExecutionViewModel {
    let left_agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let right_agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5.2-codex".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("GPT-5.2 Codex".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let arena = ArenaTaskViewModel {
        left: ArenaSideViewModel {
            agent: left_agent.clone(),
            session_id: Some("session-left-001".to_string()),
            state: left_state,
            outcome: left_outcome,
            recent_output: std::collections::VecDeque::from(vec![
                "Analyzing codebase structure...".to_string(),
                "Found 12 relevant files".to_string(),
            ]),
            started_at: None,
            stopped_at: None,
            estimated_input_tokens: 1500,
            estimated_output_tokens: 3200,
            cumulative_running: chrono::Duration::zero(),
            last_running_start: None,
            scroll_offset: 0,
        },
        right: ArenaSideViewModel {
            agent: right_agent.clone(),
            session_id: Some("session-right-001".to_string()),
            state: right_state,
            outcome: right_outcome,
            recent_output: std::collections::VecDeque::from(vec![
                "Reading project structure...".to_string(),
                "Identified 8 modules to modify".to_string(),
                "Starting implementation...".to_string(),
            ]),
            started_at: None,
            stopped_at: None,
            estimated_input_tokens: 2100,
            estimated_output_tokens: 4500,
            cumulative_running: chrono::Duration::zero(),
            last_running_start: None,
            scroll_offset: 0,
        },
    };

    // Use the dominant side state for the overall task state
    let overall_state = if battle_complete {
        TaskState::Completed
    } else {
        TaskState::Running
    };

    let task = TaskExecution {
        id: "arena-001".to_string(),
        repository: "agent-harbor".to_string(),
        branch: "feature/auth".to_string(),
        agents: vec![left_agent.clone(), right_agent.clone()],
        state: overall_state,
        timestamp: "2025-01-15T14:30:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    let metadata = TaskMetadataViewModel {
        repository: "agent-harbor".to_string(),
        branch: "feature/auth".to_string(),
        models: vec![left_agent, right_agent],
        state: overall_state,
        timestamp: "14:30".to_string(),
        delivery_indicators: String::new(),
    };

    TaskExecutionViewModel {
        id: "arena-001".to_string(),
        task,
        title: "Implement JWT auth".to_string(),
        metadata,
        info: TaskExecutionInfoViewModel::default(),
        height: 10,
        card_type: TaskCardType::Active {
            activity_entries: vec![],
            pause_delete_buttons: String::new(),
        },
        recent_output: std::collections::VecDeque::new(),
        arena_originated: true,
        battle_complete,
        arena: Some(arena),
        launch_command: None,
        focus_element: ah_tui::view_model::TaskExecutionFocusState::None,
        needs_redraw: false,
        show_logs: false,
        started_at: None,
        stopped_at: None,
        estimated_input_tokens: 3600,
        estimated_output_tokens: 7700,
        cumulative_running: chrono::Duration::zero(),
        last_running_start: None,
        token_usage: ah_tui::view_model::token_usage::TokenUsageVM::default(),
        prepared_workspace: Default::default(),
        collapsed_winner_session_id: None,
        last_tool_use_event: None,
    }
}

/// Render the full dashboard including modal overlays.
///
/// The real dashboard event loop calls both `view::render` (base layout) and
/// `modals::render_modals` (overlay) in sequence.  The standard
/// `render_dashboard_buffer()` helper only calls the former, so this function
/// adds the modal overlay pass to match production rendering.
fn render_dashboard_with_modals(
    vm: &mut ViewModel,
    width: u16,
    height: u16,
    theme: &Theme,
) -> Buffer {
    use ah_tui::view::{HitTestRegistry, ViewCache, modals, render};

    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
        .expect("terminal");
    let mut cache = ViewCache::default();
    let mut hits = HitTestRegistry::<ah_tui::view_model::MouseAction>::new();

    terminal
        .draw(|frame| {
            let size = frame.area();
            render(frame, vm, &mut cache, &mut hits, theme);
            modals::render_modals(frame, vm, size, theme, &mut hits);
        })
        .expect("render");

    terminal.backend().buffer().clone()
}

/// Generate a framed ASCII snapshot with SVG sidecar for full-dashboard rendering.
fn create_dashboard_snapshot(name: &str, buffer: &Buffer) -> String {
    let svg_name = format!("dashboard_view_render/{name}");
    support::write_svg_sidecar(&svg_name, buffer);
    framed_ascii(buffer)
}

/// Helper to assert full-dashboard snapshots across all standard sizes and themes.
///
/// Renders the complete dashboard (including footer, task cards, but NOT modals)
/// via the real rendering pipeline for each theme × viewport combination.
fn assert_dashboard_snapshots_all_sizes_and_themes(base: &str, vm: &mut ViewModel) {
    for &(theme_name, theme_fn) in STANDARD_THEMES {
        let theme = theme_fn();
        for &(w, h) in STANDARD_VIEWPORTS {
            let name = format!("{base}__{theme_name}__{w}x{h}");
            let buffer = render_dashboard_buffer(vm, w, h, &theme);
            let snapshot = create_dashboard_snapshot(&name, &buffer);
            insta::assert_snapshot!(name, snapshot);
        }
    }
}

/// Helper to assert full-dashboard snapshots including modal overlays.
///
/// Like [`assert_dashboard_snapshots_all_sizes_and_themes`] but also calls
/// `modals::render_modals` to render active modal overlays on top of the base
/// dashboard, matching the production rendering pipeline.
fn assert_dashboard_with_modals_all_sizes_and_themes(base: &str, vm: &mut ViewModel) {
    for &(theme_name, theme_fn) in STANDARD_THEMES {
        let theme = theme_fn();
        for &(w, h) in STANDARD_VIEWPORTS {
            let name = format!("{base}__{theme_name}__{w}x{h}");
            let buffer = render_dashboard_with_modals(vm, w, h, &theme);
            let snapshot = create_dashboard_snapshot(&name, &buffer);
            insta::assert_snapshot!(name, snapshot);
        }
    }
}

/// Helper to create a list of branch display items for branch selector tests.
fn create_test_branch_list() -> Vec<BranchDisplayItem> {
    vec![
        BranchDisplayItem {
            name: "main".to_string(),
            is_current: true,
            is_default: true,
            is_protected: true,
            icon: ah_tui::view_model::BranchIcon::Default,
            state: ah_tui::view_model::BranchState::Active,
            ahead_behind: Some("+0 -0".to_string()),
            ahead_count: Some(0),
            behind_count: Some(0),
            is_remote: false,
            remote: None,
            tip_commit_time: None,
            tip_commit_message: Some("Initial commit".to_string()),
        },
        BranchDisplayItem {
            name: "feature/auth".to_string(),
            is_current: false,
            is_default: false,
            is_protected: false,
            icon: ah_tui::view_model::BranchIcon::Active,
            state: ah_tui::view_model::BranchState::Active,
            ahead_behind: Some("+5 -0".to_string()),
            ahead_count: Some(5),
            behind_count: Some(0),
            is_remote: false,
            remote: None,
            tip_commit_time: None,
            tip_commit_message: Some("Add login endpoint".to_string()),
        },
        BranchDisplayItem {
            name: "feature/payments".to_string(),
            is_current: false,
            is_default: false,
            is_protected: false,
            icon: ah_tui::view_model::BranchIcon::Active,
            state: ah_tui::view_model::BranchState::Active,
            ahead_behind: Some("+3 -2".to_string()),
            ahead_count: Some(3),
            behind_count: Some(2),
            is_remote: false,
            remote: None,
            tip_commit_time: None,
            tip_commit_message: Some("Stripe integration WIP".to_string()),
        },
        BranchDisplayItem {
            name: "bugfix/login".to_string(),
            is_current: false,
            is_default: false,
            is_protected: false,
            icon: ah_tui::view_model::BranchIcon::Active,
            state: ah_tui::view_model::BranchState::Active,
            ahead_behind: Some("+1 -0".to_string()),
            ahead_count: Some(1),
            behind_count: Some(0),
            is_remote: false,
            remote: None,
            tip_commit_time: None,
            tip_commit_message: Some("Fix session timeout".to_string()),
        },
        BranchDisplayItem {
            name: "release/v2.0".to_string(),
            is_current: false,
            is_default: false,
            is_protected: true,
            icon: ah_tui::view_model::BranchIcon::Protected,
            state: ah_tui::view_model::BranchState::Active,
            ahead_behind: Some("+12 -0".to_string()),
            ahead_count: Some(12),
            behind_count: Some(0),
            is_remote: false,
            remote: None,
            tip_commit_time: None,
            tip_commit_message: Some("Bump version to 2.0".to_string()),
        },
    ]
}

// ===================================================================
// Test 1: Arena card — running state (both sides active)
// ===================================================================

/// Verifies arena card renders with both agents in Running state.
/// Shows split-pane layout with agent names, recent output, and token counts.
#[test]
fn renders_arena_card_running() {
    let _guard = make_settings().bind_to_scope();
    let card = create_test_arena_card(
        TaskState::Running,
        TaskState::Running,
        ArenaOutcome::Running,
        ArenaOutcome::Running,
        false,
    );
    let mut vm = common::build_view_model();
    vm.task_cards.push(Arc::new(Mutex::new(card)));
    vm.refresh_task_cards();
    vm.selected_card = 1; // Focus the arena card (index 0 is draft)
    vm.focus_element = DashboardFocusState::ExistingTask(0);
    vm.update_footer();
    assert_dashboard_snapshots_all_sizes_and_themes("arena_card_running", &mut vm);
}

// ===================================================================
// Test 2: Arena card — battle-complete state (both sides finished)
// ===================================================================

/// Verifies arena card renders when both sides have completed but no winner is picked.
/// The `battle_complete: true` flag triggers the distinct battle-complete visual state.
#[test]
fn renders_arena_card_battle_complete() {
    let _guard = make_settings().bind_to_scope();
    let card = create_test_arena_card(
        TaskState::Completed,
        TaskState::Completed,
        ArenaOutcome::Running,
        ArenaOutcome::Running,
        true,
    );
    let mut vm = common::build_view_model();
    vm.task_cards.push(Arc::new(Mutex::new(card)));
    vm.refresh_task_cards();
    vm.selected_card = 1;
    vm.focus_element = DashboardFocusState::ExistingTask(0);
    vm.update_footer();
    assert_dashboard_snapshots_all_sizes_and_themes("arena_card_battle_complete", &mut vm);
}

// ===================================================================
// Test 3: Arena card — winner selected
// ===================================================================

/// Verifies arena card renders with left side as Winner and right side as Loser.
/// The winner/loser visual distinction should be clearly visible.
#[test]
fn renders_arena_card_winner_selected() {
    let _guard = make_settings().bind_to_scope();
    let card = create_test_arena_card(
        TaskState::Completed,
        TaskState::Completed,
        ArenaOutcome::Winner,
        ArenaOutcome::Loser,
        true,
    );
    let mut vm = common::build_view_model();
    vm.task_cards.push(Arc::new(Mutex::new(card)));
    vm.refresh_task_cards();
    vm.selected_card = 1;
    vm.focus_element = DashboardFocusState::ExistingTask(0);
    vm.update_footer();
    assert_dashboard_snapshots_all_sizes_and_themes("arena_card_winner_selected", &mut vm);
}

// ===================================================================
// Test 4: Arena card — with substantial token metrics
// ===================================================================

/// Verifies arena card renders with large token counts that exercise the
/// metrics display formatting (e.g. "15K in / 42K out").
#[test]
fn renders_arena_card_with_metrics() {
    let _guard = make_settings().bind_to_scope();
    let mut card = create_test_arena_card(
        TaskState::Running,
        TaskState::Running,
        ArenaOutcome::Running,
        ArenaOutcome::Running,
        false,
    );
    // Set substantial token counts to exercise metrics formatting
    card.estimated_input_tokens = 15_000;
    card.estimated_output_tokens = 42_000;
    if let Some(ref mut arena) = card.arena {
        arena.left.estimated_input_tokens = 15_000;
        arena.left.estimated_output_tokens = 42_000;
        arena.right.estimated_input_tokens = 18_000;
        arena.right.estimated_output_tokens = 38_000;
    }
    let mut vm = common::build_view_model();
    vm.task_cards.push(Arc::new(Mutex::new(card)));
    vm.refresh_task_cards();
    vm.selected_card = 1;
    vm.focus_element = DashboardFocusState::ExistingTask(0);
    vm.update_footer();
    assert_dashboard_snapshots_all_sizes_and_themes("arena_card_with_metrics", &mut vm);
}

// ===================================================================
// Test 5: Settings dialog — open on General tab
// ===================================================================

/// Verifies the settings dialog renders as an overlay on top of the dashboard.
/// The General tab should be active with configuration fields visible.
#[test]
fn renders_settings_dialog_general_tab() {
    let _guard = make_settings().bind_to_scope();
    let mut vm = common::build_view_model();
    // Add background task cards for overlay context
    let background_cards = common::make_minimal_task_cards(2);
    vm.task_cards.extend(background_cards);
    // Open settings dialog on General tab (the default)
    let settings_clone = vm.settings.clone();
    vm.modal_state = ModalState::Settings;
    vm.settings_dialog = Some(SettingsDialogState::new(&settings_clone, None));
    vm.focus_element = DashboardFocusState::ModalElement;
    vm.update_footer();
    assert_dashboard_with_modals_all_sizes_and_themes("settings_dialog_general_tab", &mut vm);
}

// ===================================================================
// Test 6: Branch selector modal — with branches listed
// ===================================================================

/// Verifies the branch selector modal renders as an overlay with a populated
/// branch list showing icons, ahead/behind counts, and the current branch marker.
///
/// The branch dialog is an instance of the picker (TPK-AREQ1, M13), so the
/// fixture builds it with `branch_picker` instead of filling the old
/// `BranchSelectorViewModel` struct by hand. The snapshots of this test are
/// unchanged byte for byte: the picker draws the dialog the selector drew.
#[test]
fn renders_branch_selector_modal() {
    let _guard = make_settings().bind_to_scope();
    let mut vm = common::build_view_model();
    // Add background task cards
    let background_cards = common::make_minimal_task_cards(2);
    vm.task_cards.extend(background_cards);
    // Open branch selector with populated branch list
    vm.modal_state = ModalState::BranchSearch;
    let branches = create_test_branch_list();
    vm.branch_selector = Some(branch_picker(
        branches,
        BranchSortOrder::default(),
        Some("agent-harbor"),
        &BranchRestriction::None,
    ));
    vm.focus_element = DashboardFocusState::ModalElement;
    vm.update_footer();
    assert_dashboard_with_modals_all_sizes_and_themes("branch_selector_modal", &mut vm);
}

// ===================================================================
// Test 7: Launch options modal — with default configuration
// ===================================================================

/// Verifies the launch options modal renders as an overlay showing the
/// options column with sandbox, working copy, and agent configuration fields.
#[test]
fn renders_launch_options_modal() {
    let _guard = make_settings().bind_to_scope();
    let mut vm = common::build_view_model();
    // Add background task cards
    let background_cards = common::make_minimal_task_cards(2);
    vm.task_cards.extend(background_cards);
    // Open launch options modal with default configuration
    vm.modal_state = ModalState::LaunchOptions;
    let launch_vm = LaunchOptionsViewModel {
        draft_id: "draft-1".to_string(),
        config: AdvancedLaunchOptions::default(),
        original_config: AdvancedLaunchOptions::default(),
        active_column: LaunchOptionsColumn::Options,
        selected_option_index: 0,
        selected_action_index: 0,
        inline_enum_popup: None,
    };
    vm.active_modal = Some(ModalViewModel {
        title: "Launch Options".to_string(),
        input_value: String::new(),
        filtered_options: vec![],
        selected_index: 0,
        modal_type: ModalType::LaunchOptions {
            view_model: launch_vm,
        },
    });
    vm.focus_element = DashboardFocusState::ModalElement;
    vm.update_footer();
    assert_dashboard_with_modals_all_sizes_and_themes("launch_options_modal", &mut vm);
}

// ===================================================================
// Test 7.5: Task search modal — centered palette
// ===================================================================

/// Verifies the task search palette renders as an overlay with count + input.
#[test]
fn renders_task_search_modal() {
    let (mut log, log_path) = common::create_test_log("task_search_modal");
    let settings = make_settings();
    settings.bind(move || {
        let mut vm = common::build_view_model();
        let background_cards = common::make_minimal_task_cards(3);
        vm.task_cards.extend(background_cards);
        vm.task_search_filtered_indices = (0..vm.task_cards.len()).collect();
        vm.task_search_query = "task".to_string();
        vm.open_modal(ModalState::TaskSearch);
        vm.focus_element = DashboardFocusState::ModalElement;
        vm.update_footer();

        for &(theme_name, theme_fn) in STANDARD_THEMES {
            let theme = theme_fn();
            for &(w, h) in STANDARD_VIEWPORTS {
                let name = format!("task_search_modal__{theme_name}__{w}x{h}");
                let buffer = render_dashboard_with_modals(&mut vm, w, h, &theme);
                let snapshot = create_dashboard_snapshot(&name, &buffer);
                let _ = writeln!(log, "snapshot {name}:\n{snapshot}");
                let log_hint = common::format_log_hint(&log_path, &mut log);
                let result = std::panic::catch_unwind(|| {
                    insta::assert_snapshot!(name, snapshot);
                });
                if result.is_err() {
                    panic!("dashboard snapshot mismatch (log: {})", log_hint);
                }
            }
        }
    });
}

// ===================================================================
// Test 8: Dashboard footer bar — context-sensitive variants
// ===================================================================

/// Verifies footer bar shows draft-task shortcuts (Ctrl+Enter, Enter, Alt+Enter, Tab)
/// when a draft card is focused.
#[test]
fn renders_footer_bar_draft_focused() {
    let _guard = make_settings().bind_to_scope();
    let mut vm = common::build_view_model();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.update_footer();
    let theme = Theme::default();
    let name = "footer_bar_draft_focused";
    let buffer = render_dashboard_buffer(&mut vm, 80, 24, &theme);
    let snapshot = create_dashboard_snapshot(name, &buffer);
    insta::assert_snapshot!(name, snapshot);
}

/// Verifies footer bar shows task-focused shortcuts (Navigate, Enter, Ctrl+C)
/// when an existing task card is focused.
#[test]
fn renders_footer_bar_task_focused() {
    let _guard = make_settings().bind_to_scope();
    let mut vm = common::build_view_model();
    let task_cards = common::make_minimal_task_cards(1);
    vm.task_cards.extend(task_cards);
    vm.refresh_task_cards();
    vm.selected_card = 1;
    vm.focus_element = DashboardFocusState::ExistingTask(0);
    vm.update_footer();
    let theme = Theme::default();
    let name = "footer_bar_task_focused";
    let buffer = render_dashboard_buffer(&mut vm, 80, 24, &theme);
    let snapshot = create_dashboard_snapshot(name, &buffer);
    insta::assert_snapshot!(name, snapshot);
}

/// Verifies footer bar shows modal-context shortcuts (Navigate, Enter, Esc)
/// when the settings dialog is open.
#[test]
fn renders_footer_bar_settings_modal() {
    let _guard = make_settings().bind_to_scope();
    let mut vm = common::build_view_model();
    let settings_clone = vm.settings.clone();
    vm.modal_state = ModalState::Settings;
    vm.settings_dialog = Some(SettingsDialogState::new(&settings_clone, None));
    vm.focus_element = DashboardFocusState::ModalElement;
    vm.update_footer();
    let theme = Theme::default();
    let name = "footer_bar_settings_modal";
    let buffer = render_dashboard_with_modals(&mut vm, 80, 24, &theme);
    let snapshot = create_dashboard_snapshot(name, &buffer);
    insta::assert_snapshot!(name, snapshot);
}

// ===================================================================
// Test 9: Task card actions — bottom-aligned row on selection
// ===================================================================

/// Verifies the task card action buttons appear on the bottom border when selected.
#[test]
fn renders_task_card_actions_bottom_aligned_when_selected() {
    let (mut log, log_path) = common::create_test_log("task_card_actions_bottom");
    let settings = make_settings();
    settings.bind(move || {
        let mut vm = common::build_view_model();
        let cards = common::make_minimal_task_cards(1);
        if let Some(card) = cards.first() {
            if let Ok(mut card) = card.lock() {
                card.title = "Action row sanity".to_string();
                card.task.state = TaskState::Running;
                card.metadata.state = TaskState::Running;
            }
        }
        vm.task_cards.extend(cards);
        vm.task_search_filtered_indices = (0..vm.task_cards.len()).collect();
        vm.focus_element = DashboardFocusState::ExistingTask(0);
        vm.update_footer();

        for &(theme_name, theme_fn) in STANDARD_THEMES {
            let theme = theme_fn();
            for &(w, h) in STANDARD_VIEWPORTS {
                let name = format!("task_card_actions_bottom__{theme_name}__{w}x{h}");
                let buffer = render_dashboard_buffer(&mut vm, w, h, &theme);
                let snapshot = create_dashboard_snapshot(&name, &buffer);
                let _ = writeln!(log, "snapshot {name}:\n{snapshot}");
                let log_hint = common::format_log_hint(&log_path, &mut log);
                let result = std::panic::catch_unwind(|| {
                    insta::assert_snapshot!(name, snapshot);
                });
                if result.is_err() {
                    panic!("dashboard snapshot mismatch (log: {})", log_hint);
                }
            }
        }
    });
}

/// L10N.F1 (review follow-up on l10n-ah/tui): the footer shows each
/// shortcut's description through the TUI's localizer
/// (specs/Localization.md § TUI): the English text as before, and the en-XA
/// pseudo-locale's text on a thread whose localizer is en-XA.
#[test]
fn footer_descriptions_follow_the_interface_language() {
    let theme = Theme::default();
    let mut vm = common::build_view_model();
    vm.update_footer();
    let operation = vm.footer.shortcuts.first().expect("the footer lists shortcuts").operation;
    let screen = |vm: &mut ViewModel| -> String {
        let buffer = render_dashboard_with_modals(vm, 200, 40, &theme);
        buffer.content().iter().map(|cell| cell.symbol()).collect()
    };

    let english = screen(&mut vm);
    let description = operation.english_description();
    assert!(
        english.contains(&description),
        "{description:?} not on screen"
    );

    let pseudo = ah_tui::l10n::for_locale("en-XA");
    let (on_screen, expanded) = ah_tui::l10n::with_localizer(pseudo, || {
        (screen(&mut vm), ah_tui::l10n::tr(&operation.description()))
    });
    // The footer may cut a long text; its first word is always shown.
    let first_word = expanded.trim_start_matches('[').split(' ').next().unwrap_or_default();
    // Vacuity guard: the pseudo text differs from English.
    assert!(!description.contains(first_word), "{first_word:?}");
    assert!(
        on_screen.contains(first_word),
        "{first_word:?} not on the en-XA screen"
    );
    assert!(
        !on_screen.contains(&description),
        "the English text is still shown"
    );
}
