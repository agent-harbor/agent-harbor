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
use unicode_width::UnicodeWidthStr;

use super::Theme;
use super::dialogs::{
    FuzzySearchModal, render_fuzzy_modal, render_model_selection_modal_with_hit_regions,
    render_settings_dialog,
};
use crate::view_model::agents_selector_model::FilteredOption;
use crate::view_model::{KeepConfirmationModalState, ModalState, ViewModel};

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
        ModalState::RepositorySearch => {
            // Render repository search modal with mouse click support
            if let Some(modal) = &view_model.active_modal {
                render_fuzzy_modal_with_mouse_support(frame, modal, area, theme, hit_registry, 3);
            }
        }
        ModalState::BranchSearch => {
            // Render branch search modal with mouse click support
            if let Some(modal) = &view_model.active_modal {
                render_fuzzy_modal_with_mouse_support(frame, modal, area, theme, hit_registry, 3);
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
        ModalState::KeepConfirmation => {
            // Render Keep Confirmation modal for PR creation
            if let Some(keep_modal) = &view_model.keep_confirmation_modal {
                render_keep_confirmation_modal(frame, keep_modal, area, theme, hit_registry);
            }
        }
    }
}

/// Render a read-only task info modal with styled sections similar to Keep Confirmation modal
fn render_task_info_modal(
    frame: &mut Frame,
    modal: &crate::view_model::ModalViewModel,
    area: Rect,
    theme: &Theme,
    _hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    // Parse the filtered_options to extract field values.
    // The data is stored as "Label             : Value" strings.
    let mut agent = String::new();
    let mut model = String::new();
    let mut working_dir = String::new();
    let mut repo = String::new();
    let mut target_branch = String::new();
    let mut source_branch = String::new();
    let mut working_copy_mode = String::new();
    let mut fs_snapshot_mode = String::new();

    for option in &modal.filtered_options {
        if let FilteredOption::Option { text, .. } = option {
            if let Some(idx) = text.find(':') {
                let label = text[..idx].trim();
                let value = text[idx + 1..].trim();
                match label {
                    "Agent" => agent = value.to_string(),
                    "Model" => model = value.to_string(),
                    "Working Dir" => working_dir = value.to_string(),
                    "Repo" => repo = value.to_string(),
                    "Working branch" => target_branch = value.to_string(),
                    "Base branch" => source_branch = value.to_string(),
                    "WorkingCopyMode" => working_copy_mode = value.to_string(),
                    "FS Snapshot mode" => fs_snapshot_mode = value.to_string(),
                    _ => {}
                }
            }
        }
    }

    // Replace home directory with ~ for display
    let working_dir_display = if let Some(home) = std::env::var_os("HOME") {
        let home_str = home.to_string_lossy();
        if working_dir.starts_with(home_str.as_ref()) {
            format!("~{}", &working_dir[home_str.len()..])
        } else {
            working_dir.clone()
        }
    } else {
        working_dir.clone()
    };

    // Calculate dynamic modal height based on content
    let modal_width = 70.min(area.width.saturating_sub(4));

    // Calculate inner width accounting for block borders and padding (3 left + 3 right + 2 borders)
    let inner_content_width = modal_width.saturating_sub(8) as usize;
    let indent_len = 3; // "   " indent for values
    let available_value_width = inner_content_width.saturating_sub(indent_len);

    // Helper to calculate lines needed for a wrapped value
    let calc_wrapped_lines = |value: &str| -> u16 {
        if available_value_width == 0 || value.is_empty() {
            1
        } else {
            value.len().div_ceil(available_value_width).max(1) as u16
        }
    };

    // Fixed height components:
    // - Top border: 1
    // - Top padding: 1
    // - Working Copy Mode / FS Snapshot Mode labels: 1
    // - Working Copy Mode / FS Snapshot Mode values: 1
    // - Blank line: 1
    // - Agent / Model labels: 1
    // - Agent / Model values: 1
    // - Blank line: 1
    // - Hint bar: 1
    // - Bottom padding: 1
    // - Bottom border: 1
    let fixed_lines: u16 = 11;

    // Variable height components (label + value lines + blank line after each section)
    let working_dir_lines = 1 + calc_wrapped_lines(&working_dir_display) + 1;
    let repo_lines = 1 + calc_wrapped_lines(&repo) + 1;
    let working_branch_lines = 1 + calc_wrapped_lines(&target_branch) + 1;
    let base_branch_lines = 1 + calc_wrapped_lines(&source_branch) + 1;

    let dynamic_height =
        fixed_lines + working_dir_lines + repo_lines + working_branch_lines + base_branch_lines;

    // Add some padding and cap at available screen height
    let modal_height = (dynamic_height + 2).min(area.height.saturating_sub(4));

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

    // Main modal with centered title similar to Keep Confirmation modal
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

    // Helper closure for rendering a section with icon, label, and indented value.
    // Long values are wrapped to multiple lines if they exceed the available width.
    let render_section = |frame: &mut Frame,
                          y: &mut u16,
                          icon: &str,
                          icon_color: ratatui::style::Color,
                          label: &str,
                          value: &str| {
        // Label line with icon
        let label_line = Line::from(vec![
            Span::styled(format!("{} ", icon), Style::default().fg(icon_color)),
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

        // Value line(s) (indented) - wrap long values to multiple lines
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

    // Agent and Model side by side
    // Agent (left side)
    let agent_label = Line::from(vec![
        Span::styled("🤖 ", Style::default().fg(theme.primary)),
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
        Span::styled("🧠 ", Style::default().fg(theme.primary)),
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
    let agent_value_line = Line::from(vec![Span::styled(
        format!("   {}", agent),
        Style::default().fg(theme.muted),
    )]);
    frame.render_widget(
        Paragraph::new(agent_value_line),
        Rect {
            x: inner_area.x,
            y: current_y,
            width: half_width,
            height: 1,
        },
    );

    let model_value_line = Line::from(vec![Span::styled(
        format!("   {}", model),
        Style::default().fg(theme.muted),
    )]);
    frame.render_widget(
        Paragraph::new(model_value_line),
        Rect {
            x: inner_area.x + half_width,
            y: current_y,
            width: half_width,
            height: 1,
        },
    );
    current_y += 2; // Blank line after

    // Working Directory
    render_section(
        frame,
        &mut current_y,
        "📁",
        theme.primary,
        "Working Directory:",
        &working_dir_display,
    );

    // Repo
    render_section(frame, &mut current_y, "📦", theme.primary, "Repo:", &repo);

    // Working Branch (renamed from Target Branch)
    render_section(
        frame,
        &mut current_y,
        "🎯",
        theme.warning,
        "Working Branch:",
        &target_branch,
    );

    // Base Branch (renamed from Source Branch)
    render_section(
        frame,
        &mut current_y,
        "🌿",
        theme.success,
        "Base Branch:",
        &source_branch,
    );

    // Hint bar at the bottom
    let hint_y = inner_area.y + inner_area.height.saturating_sub(1);
    let hint_spans = vec![
        Span::styled(
            "Esc",
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" close", Style::default().fg(theme.text)),
    ];

    let hint_line = Line::from(hint_spans);
    frame.render_widget(
        Paragraph::new(hint_line).alignment(Alignment::Left),
        Rect {
            x: inner_area.x,
            y: hint_y,
            width: inner_area.width,
            height: 1,
        },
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
) {
    // Calculate modal dimensions
    let modal_width = 60.min(area.width - 4);
    let modal_height = 15.min(area.height - 4);

    let modal_area = Rect {
        x: (area.width - modal_width) / 2,
        y: (area.height - modal_height) / 2,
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

    // Main modal with Charm styling
    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::raw(" Select ").style(Style::default().fg(theme.text).add_modifier(Modifier::BOLD)),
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
                let line = Line::from(vec![Span::styled(text.clone(), style)]);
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

/// Render Keep Confirmation modal for PR creation
///
/// This modal is shown when the user clicks the "Keep" button on a task card.
/// It displays the repository, working directory, branch name, and base branch,
/// and asks for confirmation before creating a PR.
fn render_keep_confirmation_modal(
    frame: &mut Frame,
    modal: &KeepConfirmationModalState,
    area: Rect,
    theme: &Theme,
    hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    // Extract just the project name from the repository path
    // e.g., "/home/user/code/repos/org/project" -> "org/project"
    let repo_display = {
        let repo = &modal.repository;
        let parts: Vec<&str> = repo.trim_end_matches('/').rsplit('/').take(2).collect();
        if parts.len() >= 2 {
            format!("{}/{}", parts[1], parts[0])
        } else if !parts.is_empty() {
            parts[0].to_string()
        } else {
            repo.clone()
        }
    };

    // Convert PathBuf to string for display, replacing home dir with ~
    let path_str = {
        let path = modal.working_dir.display().to_string();
        if let Some(home) = std::env::var_os("HOME") {
            let home_str = home.to_string_lossy();
            if path.starts_with(home_str.as_ref()) {
                format!("~{}", &path[home_str.len()..])
            } else {
                path
            }
        } else {
            path
        }
    };

    // Modal dimensions
    let modal_width = 65.min(area.width.saturating_sub(4));
    let modal_height = 21.min(area.height.saturating_sub(4));

    let modal_area = Rect {
        x: (area.width.saturating_sub(modal_width)) / 2,
        y: (area.height.saturating_sub(modal_height)) / 2,
        width: modal_width,
        height: modal_height,
    };

    // Shadow effect
    let mut shadow_area = modal_area;
    shadow_area.x += 1;
    shadow_area.y += 1;
    let shadow = Block::default().style(Style::default().bg(theme.shadow));
    frame.render_widget(Clear, shadow_area);
    frame.render_widget(shadow, shadow_area);

    // Main modal with centered title
    let title_line = Line::from(vec![Span::styled(
        "Keep Agent Session?",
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

    // Intro text
    let intro = Line::from(vec![Span::styled(
        "You are about to keep this agent session result.",
        Style::default().fg(theme.muted),
    )]);
    frame.render_widget(
        Paragraph::new(intro),
        Rect {
            x: inner_area.x,
            y: current_y,
            width: inner_area.width,
            height: 1,
        },
    );
    current_y += 2; // Blank line

    // Repo section
    let repo_label = Line::from(vec![
        Span::styled("📦 ", Style::default().fg(theme.primary)),
        Span::styled("Repo:", Style::default().fg(theme.text)),
    ]);
    frame.render_widget(
        Paragraph::new(repo_label),
        Rect {
            x: inner_area.x,
            y: current_y,
            width: inner_area.width,
            height: 1,
        },
    );
    current_y += 1;

    // Repo value (indented) - same muted color as directory path
    let repo_value = Line::from(vec![Span::styled(
        format!("   github:{}", repo_display),
        Style::default().fg(theme.muted),
    )]);
    frame.render_widget(
        Paragraph::new(repo_value),
        Rect {
            x: inner_area.x,
            y: current_y,
            width: inner_area.width,
            height: 1,
        },
    );
    current_y += 2; // Blank line

    // Working Directory section
    let dir_label = Line::from(vec![
        Span::styled("📁 ", Style::default().fg(theme.primary)),
        Span::styled("Working Directory:", Style::default().fg(theme.text)),
    ]);
    frame.render_widget(
        Paragraph::new(dir_label),
        Rect {
            x: inner_area.x,
            y: current_y,
            width: inner_area.width,
            height: 1,
        },
    );
    current_y += 1;

    // Directory path (indented) - wrap long paths to multiple lines
    let path_with_indent = format!("   {}", path_str);
    let available_width = inner_area.width.saturating_sub(0) as usize;
    let path_lines: Vec<Line> = if path_with_indent.len() > available_width {
        // Wrap long paths to multiple lines
        let mut lines = Vec::new();
        let mut remaining = path_with_indent.as_str();
        while !remaining.is_empty() {
            let take = remaining.len().min(available_width);
            lines.push(Line::from(vec![Span::styled(
                remaining[..take].to_string(),
                Style::default().fg(theme.muted),
            )]));
            remaining = &remaining[take..];
        }
        lines
    } else {
        vec![Line::from(vec![Span::styled(
            path_with_indent,
            Style::default().fg(theme.muted),
        )])]
    };
    let path_height = path_lines.len() as u16;
    frame.render_widget(
        Paragraph::new(path_lines),
        Rect {
            x: inner_area.x,
            y: current_y,
            width: inner_area.width,
            height: path_height,
        },
    );
    current_y += path_height + 1; // +1 for blank line

    // Branch section
    let branch_label = Line::from(vec![
        Span::styled("🌿 ", Style::default().fg(theme.success)),
        Span::styled("Branch:", Style::default().fg(theme.text)),
    ]);
    frame.render_widget(
        Paragraph::new(branch_label),
        Rect {
            x: inner_area.x,
            y: current_y,
            width: inner_area.width,
            height: 1,
        },
    );
    current_y += 1;

    // Branch name (indented)
    let branch_value = Line::from(vec![Span::styled(
        format!("   {}", modal.task_id),
        Style::default().fg(theme.muted),
    )]);
    frame.render_widget(
        Paragraph::new(branch_value),
        Rect {
            x: inner_area.x,
            y: current_y,
            width: inner_area.width,
            height: 1,
        },
    );
    current_y += 2; // Blank line

    // Base Branch section
    let base_label = Line::from(vec![
        Span::styled("📌 ", Style::default().fg(theme.warning)),
        Span::styled("Base Branch:", Style::default().fg(theme.text)),
    ]);
    frame.render_widget(
        Paragraph::new(base_label),
        Rect {
            x: inner_area.x,
            y: current_y,
            width: inner_area.width,
            height: 1,
        },
    );
    current_y += 1;

    // Base branch value (indented)
    let base_value = Line::from(vec![Span::styled(
        format!("   {}", modal.base_branch),
        Style::default().fg(theme.muted),
    )]);
    frame.render_widget(
        Paragraph::new(base_value),
        Rect {
            x: inner_area.x,
            y: current_y,
            width: inner_area.width,
            height: 1,
        },
    );
    current_y += 2; // Blank line

    // DEMO HACK: Removed "Pressing..." explanation
    // Buttons area
    let button_y = current_y;
    // Add padding around button text for better appearance
    let cancel_text = "  Cancel  ";
    let ship_it_text = "  🚀 Open PR  ";

    // Calculate button positions (centered with spacing)
    // Use Unicode width for proper emoji display width calculation
    let cancel_width = cancel_text.width();
    let ship_it_width = ship_it_text.width();
    let total_button_width = cancel_width + 6 + ship_it_width;
    let button_start_x =
        inner_area.x + (inner_area.width.saturating_sub(total_button_width as u16)) / 2;

    // Cancel button
    let cancel_style = if modal.is_cancel_focused() {
        Style::default().fg(theme.surface).bg(theme.muted).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted).bg(theme.surface)
    };
    let cancel_area = Rect {
        x: button_start_x,
        y: button_y,
        width: cancel_width as u16,
        height: 1,
    };
    frame.render_widget(Paragraph::new(cancel_text).style(cancel_style), cancel_area);
    hit_registry.register(
        cancel_area,
        crate::view_model::MouseAction::KeepConfirmationCancel,
    );

    // Open PR button with emoji
    let ship_it_style = if modal.is_ship_it_focused() {
        Style::default()
            .fg(theme.surface)
            .bg(theme.primary)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.primary).bg(theme.surface)
    };
    let ship_it_area = Rect {
        x: button_start_x + cancel_width as u16 + 6,
        y: button_y,
        width: ship_it_width as u16,
        height: 1,
    };
    frame.render_widget(
        Paragraph::new(ship_it_text).style(ship_it_style),
        ship_it_area,
    );
    hit_registry.register(
        ship_it_area,
        crate::view_model::MouseAction::KeepConfirmationShipIt,
    );
}
