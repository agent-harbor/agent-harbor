// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: Apache-2.0

//! Modal rendering functions
//!
//! This module contains functions for rendering modal dialogs and overlays.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::prelude::Stylize;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph};

use super::Theme;
use super::branch_selector::render_branch_selector;
use super::dialogs::{
    FuzzySearchModal, render_fuzzy_modal, render_model_selection_modal_with_hit_regions,
    render_settings_dialog,
};
use super::repository_selector::render_repository_selector;
use crate::view_model::agents_selector_model::FilteredOption;
use crate::view_model::{ModalState, ViewModel};

// Icons for Task Info modal fields - referenced in formatted strings, not as constants
// Using #[allow(dead_code)] since they're embedded directly in format! macros
#[allow(dead_code)]
const ICON_WORKING_COPY_MODE: &str = "⚙️";
#[allow(dead_code)]
const ICON_FS_SNAPSHOT_MODE: &str = "💾";
#[allow(dead_code)]
const ICON_AGENT: &str = "🤖";
#[allow(dead_code)]
const ICON_MODEL: &str = "🧠";
#[allow(dead_code)]
const ICON_WORKING_DIR: &str = "[dir]";
#[allow(dead_code)]
const ICON_REPO: &str = "[repo]";
#[allow(dead_code)]
const ICON_WORKING_BRANCH: &str = "*";
#[allow(dead_code)]
const ICON_BASE_BRANCH: &str = "○";

/// Render active modal dialogs
pub fn render_modals(
    frame: &mut Frame,
    view_model: &ViewModel,
    area: Rect,
    theme: &Theme,
    hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    match view_model.modal_state {
        ModalState::None => {
            // No modal to render
        }
        ModalState::TaskSearch => {
            render_task_search_modal(frame, view_model, area, theme);
        }
        ModalState::RepositorySearch => {
            // Render repository selector using the specialized view that matches the spec design
            if let Some(repo_selector) = &view_model.repository_selector {
                render_repository_selector(frame, repo_selector, area, theme, hit_registry);
            } else if let Some(modal) = &view_model.active_modal {
                // Fallback to generic fuzzy modal if repository_selector is not initialized
                render_fuzzy_modal_with_mouse_support(
                    frame,
                    modal,
                    area,
                    theme,
                    hit_registry,
                    3,
                    "Select Repository",
                );
            }
        }
        ModalState::BranchSearch => {
            // Render branch selector using the specialized view that matches the spec design
            if let Some(branch_selector) = &view_model.branch_selector {
                render_branch_selector(frame, branch_selector, area, theme, hit_registry);
            } else if let Some(modal) = &view_model.active_modal {
                // Fallback to generic fuzzy modal if branch_selector is not initialized
                render_fuzzy_modal_with_mouse_support(
                    frame,
                    modal,
                    area,
                    theme,
                    hit_registry,
                    3,
                    "Select Branch",
                );
            }
        }
        ModalState::BranchCreation => {
            // Render branch creation dialog
            if let Some(branch_creation) = &view_model.branch_creation {
                super::branch_creation::render_branch_creation_dialog(
                    frame,
                    branch_creation,
                    area,
                    theme,
                    hit_registry,
                );
            }
        }
        ModalState::ModelSearch => {
            // Use the actual modal data from view_model
            if let Some(modal) = &view_model.active_modal {
                if let crate::view_model::ModalType::AgentSelection { options, .. } =
                    &modal.modal_type
                {
                    // For AgentSelection, render with +/- controls and register hit regions
                    render_model_selection_modal_with_hit_regions(
                        frame,
                        modal,
                        options,
                        area,
                        theme,
                        hit_registry,
                        view_model.loading_models,
                    );
                } else {
                    // For other modal types, use fuzzy search rendering
                    let fuzzy_modal = FuzzySearchModal {
                        input: modal.input_value.clone(),
                        options: modal
                            .filtered_options
                            .iter()
                            .filter_map(|opt| match opt {
                                FilteredOption::Option { text, .. } => Some(text.clone()),
                                FilteredOption::Separator { .. } => None,
                            })
                            .collect(),
                        selected_index: modal.selected_index,
                    };
                    render_fuzzy_modal(frame, &fuzzy_modal, area, theme, 3);
                }
            }
        }
        ModalState::Settings => {
            // Render settings dialog using the settings_dialog view model if available
            if let Some(settings_dialog_state) = &view_model.settings_dialog {
                render_settings_dialog(frame, area, settings_dialog_state, theme, hit_registry);
            } else {
                // Fallback to default state if settings_dialog is not initialized
                let default_state = crate::view_model::settings_dialog::SettingsDialogState::new(
                    &view_model.settings,
                    None,
                );
                render_settings_dialog(frame, area, &default_state, theme, hit_registry);
            }
        }
        ModalState::LaunchOptions => {
            // Render launch options modal
            if let Some(modal) = &view_model.active_modal {
                match &modal.modal_type {
                    crate::view_model::ModalType::LaunchOptions {
                        view_model: launch_vm,
                    } => {
                        super::launch_options_modal::render_advanced_launch_options_modal(
                            frame,
                            launch_vm,
                            area,
                            theme,
                            hit_registry,
                        );
                    }
                    crate::view_model::ModalType::EnumSelection {
                        title,
                        options,
                        selected_index,
                        ..
                    } => {
                        render_enum_selection_modal(
                            frame,
                            title,
                            options,
                            *selected_index,
                            area,
                            theme,
                        );
                    }
                    _ => {}
                }
            }
        }
        ModalState::TaskInfo => {
            if let Some(modal) = &view_model.active_modal {
                if let crate::view_model::ModalType::TaskInfo = modal.modal_type {
                    render_task_info_modal(frame, modal, area, theme, hit_registry);
                }
            }
        }
        ModalState::ScheduledTasks => {
            if let Some(modal) = &view_model.active_modal {
                if let crate::view_model::ModalType::ScheduledTasks {
                    rows,
                    selected_index,
                } = &modal.modal_type
                {
                    render_scheduled_tasks_modal(
                        frame,
                        rows,
                        *selected_index,
                        view_model.scheduled_tasks_notice.as_deref(),
                        area,
                        theme,
                    );
                }
            }
        }
    }
}

/// Render the Scheduled Tasks view as a near-fullscreen overlay
/// using the public render helpers exposed by
/// [`crate::scheduled_tasks`].
fn render_scheduled_tasks_modal(
    frame: &mut ratatui::Frame,
    rows: &[crate::scheduled_tasks::ScheduledTaskRow],
    selected_index: usize,
    notice: Option<&str>,
    area: Rect,
    _theme: &Theme,
) {
    // Centre a tall pane inside `area` with a help footer pinned to
    // the bottom three rows.
    let pane_width = area.width.saturating_sub(4);
    let pane_height = area.height.saturating_sub(4);
    if pane_width < 20 || pane_height < 6 {
        return;
    }
    let pane = Rect::new(area.x + 2, area.y + 2, pane_width, pane_height);
    frame.render_widget(Clear, pane);
    let layout = Layout::default()
        .direction(Direction::Vertical)
        // A refusal needs room to name the Extension and the option.
        .constraints([
            Constraint::Min(3),
            Constraint::Length(if notice.is_some() { 5 } else { 3 }),
        ])
        .split(pane);
    let buf = frame.buffer_mut();
    crate::scheduled_tasks::render_list(rows, selected_index, layout[0], buf);
    crate::scheduled_tasks::render_footer(notice, layout[1], buf);
}

fn render_task_search_modal(frame: &mut Frame, view_model: &ViewModel, area: Rect, theme: &Theme) {
    let modal_width = 64.min(area.width.saturating_sub(4));
    let modal_height = 6.min(area.height.saturating_sub(4));
    if modal_width == 0 || modal_height == 0 {
        return;
    }

    let modal_area = Rect {
        x: (area.width.saturating_sub(modal_width)) / 2,
        y: (area.height.saturating_sub(modal_height)) / 2,
        width: modal_width,
        height: modal_height,
    };

    let mut shadow_area = modal_area;
    shadow_area.x = shadow_area.x.saturating_add(1);
    shadow_area.y = shadow_area.y.saturating_add(1);
    let shadow = Block::default().style(Style::default().bg(theme.shadow));
    frame.render_widget(Clear, shadow_area);
    frame.render_widget(shadow, shadow_area);

    let modal_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border_focused))
        .padding(Padding::new(1, 1, 0, 0))
        .style(Style::default().bg(theme.surface));

    frame.render_widget(Clear, modal_area);
    let inner = modal_block.inner(modal_area);
    frame.render_widget(modal_block, modal_area);

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(3)].as_ref())
        .split(inner);

    let label = "TASK SEARCH";
    let count_text = format!(
        "{}/{}",
        view_model.filtered_task_indices().len(),
        view_model.task_cards.len()
    );
    let label_width = label.len();
    let count_width = count_text.len();
    let available = layout[0].width as usize;
    let spacing = available.saturating_sub(label_width + count_width);
    let line = Line::from(vec![
        Span::styled(label, Style::default().fg(theme.dim_text)),
        Span::raw(" ".repeat(spacing)),
        Span::styled(count_text, Style::default().fg(theme.dim_text)),
    ]);
    let header = Paragraph::new(line).alignment(Alignment::Left);
    frame.render_widget(header, layout[0]);

    let input_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border))
        .style(Style::default().bg(theme.surface));
    frame.render_widget(&input_block, layout[1]);

    let input_area = input_block.inner(layout[1]);
    let input_text = if view_model.task_search_query.is_empty() {
        Span::styled(
            "type to filter tasks (title, repo, model, status)",
            Style::default().fg(theme.muted),
        )
    } else {
        Span::styled(
            view_model.task_search_query.as_str(),
            Style::default().fg(theme.text),
        )
    };
    frame.render_widget(Paragraph::new(Line::from(vec![input_text])), input_area);
}

/// Render a read-only task info modal with structured field groups
fn render_task_info_modal(
    frame: &mut Frame,
    modal: &crate::view_model::ModalViewModel,
    area: Rect,
    theme: &Theme,
    hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    // Parse the filtered_options to extract field values
    let mut working_copy_mode = String::new();
    let mut fs_snapshot_mode = String::new();
    let mut agent = String::new();
    let mut model = String::new();
    let mut working_dir = String::new();
    let mut repo = String::new();
    let mut working_branch = String::new();
    let mut base_branch = String::new();

    let mut lines_iter = modal.filtered_options.iter();
    let mut has_agent_model = false;

    // Parse the structured lines
    while let Some(option) = lines_iter.next() {
        if let FilteredOption::Option { text, .. } = option {
            if text.starts_with("⚙️") {
                // Working Copy Mode label line
                if let Some(FilteredOption::Option {
                    text: value_text, ..
                }) = lines_iter.next()
                {
                    // Format: \tValue1<spaces>\tValue2
                    // Skip leading tab and split by remaining tabs
                    let trimmed = value_text.trim_start_matches('\t');
                    if let Some(second_tab_pos) = trimmed.find('\t') {
                        working_copy_mode = trimmed[..second_tab_pos].trim().to_string();
                        fs_snapshot_mode = trimmed[second_tab_pos + 1..].trim().to_string();
                    }
                }
            } else if text.starts_with('🤖') {
                has_agent_model = true;
                // Agent label line
                if let Some(FilteredOption::Option {
                    text: value_text, ..
                }) = lines_iter.next()
                {
                    // Format: \tValue1<spaces>\tValue2
                    let trimmed = value_text.trim_start_matches('\t');
                    if let Some(second_tab_pos) = trimmed.find('\t') {
                        agent = trimmed[..second_tab_pos].trim().to_string();
                        model = trimmed[second_tab_pos + 1..].trim().to_string();
                    }
                }
            } else if text.starts_with('📁') {
                // Working Directory label
                if let Some(FilteredOption::Option {
                    text: value_text, ..
                }) = lines_iter.next()
                {
                    working_dir = value_text.trim_start_matches('\t').to_string();
                }
            } else if text.starts_with('📦') {
                // Repo label
                if let Some(FilteredOption::Option {
                    text: value_text, ..
                }) = lines_iter.next()
                {
                    repo = value_text.trim_start_matches('\t').to_string();
                }
            } else if text.starts_with('🛠') {
                // Working Branch label
                if let Some(FilteredOption::Option {
                    text: value_text, ..
                }) = lines_iter.next()
                {
                    working_branch = value_text.trim_start_matches('\t').to_string();
                }
            } else if text.starts_with('*') && text.contains("Base Branch") {
                // Base Branch label
                if let Some(FilteredOption::Option {
                    text: value_text, ..
                }) = lines_iter.next()
                {
                    // Remove {ESC_HINT} placeholder if present
                    base_branch = value_text.trim_start_matches('\t').replace("{ESC_HINT}", "");
                }
            }
        }
    }

    // Modal dimensions - increased height to accommodate wrapping and spacing
    let modal_width = 78.min(area.width.saturating_sub(4));
    let modal_height = 26.min(area.height.saturating_sub(4));

    let modal_area = Rect {
        x: (area.width.saturating_sub(modal_width)) / 2,
        y: (area.height.saturating_sub(modal_height)) / 2,
        width: modal_width,
        height: modal_height,
    };

    // Shadow effect
    let mut shadow_area = modal_area;
    shadow_area.x = shadow_area.x.saturating_add(1);
    shadow_area.y = shadow_area.y.saturating_add(1);
    let shadow = Block::default().style(Style::default().bg(theme.shadow));
    frame.render_widget(Clear, shadow_area);
    frame.render_widget(shadow, shadow_area);

    // Main modal block with centered title
    let title_line = Line::from(vec![Span::styled(
        "Task Information",
        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
    )]);

    let modal_block = Block::default()
        .title(title_line)
        .title_alignment(Alignment::Center)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border_focused))
        .padding(Padding::new(3, 3, 1, 1))
        .style(Style::default().bg(theme.surface));

    frame.render_widget(Clear, modal_area);
    let inner_area = modal_block.inner(modal_area);
    frame.render_widget(modal_block, modal_area);

    let mut current_y = inner_area.y;

    // Helper closure for rendering a section with icon, label, and indented value
    // Supports line wrapping for long values
    let render_section = |frame: &mut Frame, y: &mut u16, icon: &str, label: &str, value: &str| {
        // Label line with icon
        let label_line = Line::from(vec![
            Span::styled(format!("{} ", icon), Style::default().fg(theme.muted)),
            Span::styled(label, Style::default().fg(theme.text)),
        ]);
        frame.render_widget(
            Paragraph::new(label_line),
            Rect {
                x: inner_area.x,
                y: *y,
                width: inner_area.width,
                height: 1,
            },
        );
        *y += 1;

        // Value line(s) (indented with 3 spaces) - wrap long values to multiple lines
        let indent = "   ";
        let available_width = inner_area.width.saturating_sub(indent.len() as u16) as usize;

        if available_width == 0 || value.is_empty() {
            // No space or empty value - render single line
            let value_line = Line::from(vec![Span::styled(
                format!("{}{}", indent, value),
                Style::default().fg(theme.muted),
            )]);
            frame.render_widget(
                Paragraph::new(value_line),
                Rect {
                    x: inner_area.x,
                    y: *y,
                    width: inner_area.width,
                    height: 1,
                },
            );
            *y += 2; // Add blank line after section
        } else {
            // Split value into chunks that fit the available width
            let mut remaining = value;
            while !remaining.is_empty() {
                let chunk_len = remaining.len().min(available_width);
                let chunk = &remaining[..chunk_len];
                remaining = &remaining[chunk_len..];

                let line_text = format!("{}{}", indent, chunk);

                let value_line = Line::from(vec![Span::styled(
                    line_text,
                    Style::default().fg(theme.muted),
                )]);
                frame.render_widget(
                    Paragraph::new(value_line),
                    Rect {
                        x: inner_area.x,
                        y: *y,
                        width: inner_area.width,
                        height: 1,
                    },
                );
                *y += 1;
            }
            *y += 1; // Add blank line after section
        }
    };

    // First line: Working Copy Mode and FS Snapshot Mode side by side
    let half_width = inner_area.width / 2;

    // Working Copy Mode (left side)
    let wcm_label = Line::from(vec![
        Span::styled("⚙️ ", Style::default().fg(theme.muted)),
        Span::styled("Working Copy Mode:", Style::default().fg(theme.text)),
    ]);
    frame.render_widget(
        Paragraph::new(wcm_label),
        Rect {
            x: inner_area.x,
            y: current_y,
            width: half_width,
            height: 1,
        },
    );

    // FS Snapshot Mode (right side)
    let fsm_label = Line::from(vec![
        Span::styled("💾 ", Style::default().fg(theme.muted)),
        Span::styled("FS Snapshot Mode:", Style::default().fg(theme.text)),
    ]);
    frame.render_widget(
        Paragraph::new(fsm_label),
        Rect {
            x: inner_area.x + half_width,
            y: current_y,
            width: half_width,
            height: 1,
        },
    );
    current_y += 1;

    // Values on second line side by side
    let wcm_value = Line::from(vec![Span::styled(
        format!("   {}", working_copy_mode),
        Style::default().fg(theme.muted),
    )]);
    frame.render_widget(
        Paragraph::new(wcm_value),
        Rect {
            x: inner_area.x,
            y: current_y,
            width: half_width,
            height: 1,
        },
    );

    let fsm_value = Line::from(vec![Span::styled(
        format!("   {}", fs_snapshot_mode),
        Style::default().fg(theme.muted),
    )]);
    frame.render_widget(
        Paragraph::new(fsm_value),
        Rect {
            x: inner_area.x + half_width,
            y: current_y,
            width: half_width,
            height: 1,
        },
    );
    current_y += 2; // Blank line after

    // Agent and Model (if available) side by side
    if has_agent_model {
        // Agent (left side)
        let agent_label = Line::from(vec![
            Span::styled("🤖 ", Style::default().fg(theme.muted)),
            Span::styled("Agent:", Style::default().fg(theme.text)),
        ]);
        frame.render_widget(
            Paragraph::new(agent_label),
            Rect {
                x: inner_area.x,
                y: current_y,
                width: half_width,
                height: 1,
            },
        );

        // Model (right side)
        let model_label = Line::from(vec![
            Span::styled("🧠 ", Style::default().fg(theme.muted)),
            Span::styled("Model:", Style::default().fg(theme.text)),
        ]);
        frame.render_widget(
            Paragraph::new(model_label),
            Rect {
                x: inner_area.x + half_width,
                y: current_y,
                width: half_width,
                height: 1,
            },
        );
        current_y += 1;

        // Values on next line side by side
        let agent_value = Line::from(vec![Span::styled(
            format!("   {}", agent),
            Style::default().fg(theme.muted),
        )]);
        frame.render_widget(
            Paragraph::new(agent_value),
            Rect {
                x: inner_area.x,
                y: current_y,
                width: half_width,
                height: 1,
            },
        );

        let model_value = Line::from(vec![Span::styled(
            format!("   {}", model),
            Style::default().fg(theme.muted),
        )]);
        frame.render_widget(
            Paragraph::new(model_value),
            Rect {
                x: inner_area.x + half_width,
                y: current_y,
                width: half_width,
                height: 1,
            },
        );
        current_y += 2; // Blank line after
    }

    // Working Directory
    render_section(
        frame,
        &mut current_y,
        "📁",
        "Working Directory:",
        &working_dir,
    );

    // Repo
    render_section(frame, &mut current_y, "📦", "Repo:", &repo);

    // Working Branch
    render_section(
        frame,
        &mut current_y,
        "🛠️",
        "Working Branch:",
        &working_branch,
    );

    // Base Branch
    render_section(frame, &mut current_y, "*", "Base Branch:", &base_branch);

    // Hint bar at the bottom (fixed position) - make "Esc" clickable
    let hint_y = inner_area.y + inner_area.height.saturating_sub(1);
    let hint_spans = vec![
        // Close modal
        Span::styled(
            "Esc",
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" close  ", Style::default().fg(theme.text)),
        // Copy working directory shortcut
        Span::styled(
            "c",
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" copy working dir", Style::default().fg(theme.text)),
    ];

    let hint_line = Line::from(hint_spans);
    let hint_rect = Rect {
        x: inner_area.x,
        y: hint_y,
        width: inner_area.width,
        height: 1,
    };
    frame.render_widget(
        Paragraph::new(hint_line).alignment(Alignment::Left),
        hint_rect,
    );

    // Register "Esc" button as clickable (first 3 characters)
    let esc_button_rect = Rect {
        x: inner_area.x,
        y: hint_y,
        width: 3, // "Esc" length
        height: 1,
    };
    hit_registry.register(
        esc_button_rect,
        crate::view_model::MouseAction::ModalCancelChanges,
    );
}

/// Render fuzzy search modal with mouse click support
fn render_fuzzy_modal_with_mouse_support(
    frame: &mut Frame,
    modal: &crate::view_model::ModalViewModel,
    area: Rect,
    theme: &Theme,
    hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
    input_height: u16,
    title: &str,
) {
    // Calculate modal dimensions - larger for better visibility
    // Width: 80% of screen, min 50, max 100 columns
    let modal_width = ((area.width as f32 * 0.8) as u16).clamp(50, 100).min(area.width - 4);
    // Height: 70% of screen, min 15, max 30 rows
    let modal_height = ((area.height as f32 * 0.7) as u16).clamp(15, 30).min(area.height - 4);

    // Position modal slightly below center to align with agent selection modal
    // The offset pushes it down by ~15% of screen height for visual consistency
    let vertical_offset = (area.height as f32 * 0.08) as u16;
    let modal_y = ((area.height - modal_height) / 2).saturating_add(vertical_offset);

    let modal_area = Rect {
        x: (area.width - modal_width) / 2,
        y: modal_y.min(area.height.saturating_sub(modal_height + 1)),
        width: modal_width,
        height: modal_height,
    };

    // Shadow effect (offset darker rectangle)
    let mut shadow_area = modal_area;
    shadow_area.x += 1;
    shadow_area.y += 1;
    let shadow = Block::default().style(Style::default().bg(theme.shadow));
    frame.render_widget(Clear, shadow_area);
    frame.render_widget(shadow, shadow_area);

    // Main modal with Charm styling - use provided title
    let title_with_spaces = format!(" {} ", title);
    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::raw(title_with_spaces)
            .style(Style::default().fg(theme.text).add_modifier(Modifier::BOLD)),
        Span::raw("├").fg(theme.primary),
    ]);

    let modal_block = Block::default()
        .title(title_line)
        .title_alignment(Alignment::Left)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border_focused))
        .padding(Padding::new(1, 1, 0, 0))
        .style(Style::default().bg(theme.surface));

    frame.render_widget(Clear, modal_area);
    let inner_area = modal_block.inner(modal_area);
    frame.render_widget(modal_block, modal_area);

    // Split into input and options areas
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(input_height), // Input area
            Constraint::Min(0),               // Options area
        ])
        .split(inner_area);

    // Input section
    let input_block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(theme.border));
    frame.render_widget(input_block, layout[0]);

    // Input area (inside the input block, leaving space for the bottom border)
    let input_area = Rect {
        x: layout[0].x,
        y: layout[0].y + 1,
        width: layout[0].width.saturating_sub(2),
        height: 1,
    };

    let input_paragraph =
        Paragraph::new(modal.input_value.as_str()).style(Style::default().fg(theme.text));
    frame.render_widget(input_paragraph, input_area);

    // Options section
    let options_area = layout[1];
    let start_index = modal.selected_index.saturating_sub(5);
    let visible_options = modal
        .filtered_options
        .iter()
        .enumerate()
        .skip(start_index)
        .take(options_area.height as usize)
        .collect::<Vec<_>>();

    for (i, (global_idx, option)) in visible_options.into_iter().enumerate() {
        let y = options_area.y + i as u16;

        // Render option text
        let style = if global_idx == modal.selected_index {
            Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text)
        };

        match option {
            FilteredOption::Option { text, .. } => {
                // Add padding for better alignment
                let padded_text = format!("  {}", text);
                let line = Line::from(vec![Span::styled(padded_text, style)]);
                let rect = Rect {
                    x: options_area.x,
                    y,
                    width: options_area.width,
                    height: 1,
                };
                frame.render_widget(Paragraph::new(line), rect);

                // Register hit region for mouse click
                hit_registry.register(
                    rect,
                    crate::view_model::MouseAction::ModalSelectOption(global_idx),
                );
            }
            FilteredOption::Separator { .. } => {
                // Skip separators for mouse clicks
            }
        }
    }
}

/// Render enum selection modal (simple submenu without search box)
fn render_enum_selection_modal(
    frame: &mut Frame,
    title: &str,
    options: &[String],
    selected_index: usize,
    area: Rect,
    theme: &Theme,
) {
    // Calculate modal dimensions
    let modal_width = 40.min(area.width - 4);
    let modal_height = 10.min(area.height - 4);

    let modal_area = Rect {
        x: (area.width - modal_width) / 2,
        y: (area.height - modal_height) / 2,
        width: modal_width,
        height: modal_height,
    };

    // Shadow
    let mut shadow_area = modal_area;
    shadow_area.x += 1;
    shadow_area.y += 1;
    let shadow = Block::default().style(Style::default().bg(theme.shadow));
    frame.render_widget(Clear, shadow_area);
    frame.render_widget(shadow, shadow_area);

    // Main modal
    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::raw(format!(" {} ", title))
            .style(Style::default().fg(theme.text).add_modifier(Modifier::BOLD)),
        Span::raw("├").fg(theme.primary),
    ]);

    let modal_block = Block::default()
        .title(title_line)
        .title_alignment(Alignment::Left)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border_focused))
        .padding(Padding::new(1, 1, 1, 1))
        .style(Style::default().bg(theme.surface));

    frame.render_widget(Clear, modal_area);
    let inner_area = modal_block.inner(modal_area);
    frame.render_widget(modal_block, modal_area);

    // Render options
    for (i, option) in options.iter().enumerate() {
        let is_selected = i == selected_index;

        let (bg, fg) = if is_selected {
            (theme.primary, theme.surface)
        } else {
            (theme.surface, theme.text)
        };
        let style = Style::default().bg(bg).fg(fg);

        let row_area = Rect {
            x: inner_area.x,
            y: inner_area.y + i as u16,
            width: inner_area.width,
            height: 1,
        };

        frame.render_widget(Paragraph::new(option.clone()).style(style), row_area);
    }
}
