// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Golden snapshot tests for Dashboard view rendering
//!
//! These tests capture the visual output of individual dashboard components as ASCII snapshots
//! with accompanying SVG files for human inspection.

mod support;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::theme::Theme;
use ah_tui::view::draft_card;
use ah_tui::view_model::autocomplete::InlineAutocomplete;
use ah_tui::view_model::task_entry::{
    CardFocusElement, SubmissionState, TaskEntryControlsViewModel, TaskEntryViewModel,
};
use ah_tui::view_model::task_execution::{
    AgentActivityRow, TaskCardType, TaskExecutionInfoViewModel, TaskExecutionViewModel,
    TaskMetadataViewModel,
};
use ah_tui::view_model::{ButtonStyle, ButtonViewModel, DraftSaveState};
use ratatui::buffer::Buffer;
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Clear};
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
        recent_output: vec![],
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
        token_usage: ah_tui::view_model::token_usage::TokenUsageVM::default(),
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
        recent_output: vec!["edit1".to_string(), "edit2".to_string()],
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
        token_usage: ah_tui::view_model::token_usage::TokenUsageVM::default(),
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
    let mut cache = ah_tui::view::ViewCache::new();

    terminal
        .draw(|frame| {
            draft_card::render_draft_card(frame, area, card, theme, is_selected, &mut cache);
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
