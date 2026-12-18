// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dialog/Modal rendering functions for the TUI
//!
//! This module contains all dialog and modal rendering functions
//! extracted from the main application for better organization.

use ratatui::{prelude::*, widgets::*};

use super::Theme;
use crate::l10n::msg::tui;
use crate::l10n::tr;
use crate::view_model::settings_dialog::{
    ConfigurationScope, SaveConfirmationSelection, SaveConfirmationState, SettingsDialogState,
    SettingsTab, ShortcutEditingState,
};
use ah_l10n::{t, tn};

/// Modal state enumeration
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalState {
    None,
    RepositorySearch,
    BranchSearch,
    ModelSearch,
    AgentSelection,
    Settings,
    GoToLine,
    FindReplace,
    ShortcutHelp,
}

/// Search mode enumeration
#[derive(Debug, Clone, PartialEq)]
pub enum SearchMode {
    None,
    IncrementalForward,
    IncrementalBackward,
}

/// Find/replace stage enumeration
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindReplaceStage {
    EnterSearch,
    EnterReplacement,
}

/// Shortcut help modal
#[derive(Debug, Clone)]
pub struct ShortcutHelpModal {
    pub entries: Vec<ShortcutDisplay>,
    pub scroll: usize,
}

/// Model selection modal
#[derive(Debug, Clone)]
pub struct AgentSelectionModal {
    pub available_models: Vec<String>,
    pub selected_models: Vec<ah_domain_types::AgentChoice>,
    pub selected_index: usize, // Index in available_models for adding new models
    pub editing_count: bool,   // Whether we're editing the count of a selected model
    pub editing_index: usize,  // Index in selected_models when editing count
}

/// Fuzzy search modal
#[derive(Debug, Clone)]
pub struct FuzzySearchModal {
    pub input: String,
    pub options: Vec<String>,
    pub selected_index: usize,
}

/// Go to line modal
#[derive(Debug, Clone)]
pub struct GoToLineModal {
    pub input: String,
    pub max_line: usize,
    pub error: Option<String>,
}

/// Find replace modal
#[derive(Debug, Clone)]
pub struct FindReplaceModal {
    pub search_input: String,
    pub replace_input: String,
    pub is_regex: bool,
    pub stage: FindReplaceStage,
    pub error: Option<String>,
}

/// Shortcut display structure
#[derive(Debug, Clone)]
pub struct ShortcutDisplay {
    pub key: String,
    pub description: String,
    pub category: String,
}

/// Render settings dialog with comprehensive tabbed interface
pub fn render_settings_dialog(
    frame: &mut Frame,
    modal_area: Rect,
    settings_state: &SettingsDialogState,
    theme: &Theme,
    hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    // Calculate modal dimensions (large dialog, nearly full-screen)
    let modal_width = (modal_area.width * 9 / 10).min(120);
    let modal_height = (modal_area.height * 9 / 10).min(40);

    let area = Rect {
        x: (modal_area.width - modal_width) / 2,
        y: (modal_area.height - modal_height) / 2,
        width: modal_width,
        height: modal_height,
    };

    // Shadow effect
    let mut shadow_area = area;
    shadow_area.x += 1;
    shadow_area.y += 1;
    let shadow = Block::default().style(Style::default().bg(theme.shadow));
    frame.render_widget(Clear, shadow_area);
    frame.render_widget(shadow, shadow_area);

    // Main modal with title showing unsaved changes indicator
    let title_text = if settings_state.has_unsaved_changes {
        format!(" {} * ", tr(&tui::label_settings()))
    } else {
        format!(" {} ", tr(&tui::label_settings()))
    };

    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::raw(title_text).style(Style::default().fg(theme.text).add_modifier(Modifier::BOLD)),
        Span::raw("├").fg(theme.primary),
    ]);

    let dialog_block = Block::default()
        .title(title_line)
        .title_alignment(Alignment::Left)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border_focused))
        .padding(Padding::new(1, 1, 1, 1))
        .style(Style::default().bg(theme.surface));

    frame.render_widget(Clear, area);
    let inner_area = dialog_block.inner(area);
    frame.render_widget(dialog_block, area);

    // Split into tabs, content, the admin-enforced notice (only after a save
    // that left pinned values out), and footer
    let notice = pinned_notice_lines(settings_state);
    let notice_height = if notice.is_empty() {
        0
    } else {
        pinned_notice_height(&notice, inner_area.width, inner_area.height / 2)
    };
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),             // Tab bar
            Constraint::Min(0),                // Content area
            Constraint::Length(notice_height), // Admin-enforced values not saved
            Constraint::Length(3),             // Footer (scope selector)
        ])
        .split(inner_area);

    // Render tab bar
    render_settings_tabs(frame, layout[0], settings_state, theme, hit_registry);

    // Render active tab content
    match settings_state.active_tab {
        SettingsTab::General => {
            render_general_tab(frame, layout[1], settings_state, theme, hit_registry)
        }
        SettingsTab::KeyboardShortcuts => {
            render_keyboard_shortcuts_tab(frame, layout[1], settings_state, theme, hit_registry)
        }
        SettingsTab::AgentSettings => {
            render_agent_settings_tab(frame, layout[1], settings_state, theme, hit_registry)
        }
        SettingsTab::ActiveAgents => {
            render_active_agents_tab(frame, layout[1], settings_state, theme, hit_registry)
        }
        SettingsTab::Extensions => {
            render_extras_tab(frame, layout[1], settings_state, theme, hit_registry)
        }
        SettingsTab::Teams => {
            render_teams_tab(frame, layout[1], settings_state, theme, hit_registry)
        }
    }

    if !notice.is_empty() {
        let text: Vec<Line> = notice
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let style = Style::default().fg(theme.warning);
                Line::from(Span::styled(
                    line.clone(),
                    if i == 0 {
                        style.add_modifier(Modifier::BOLD)
                    } else {
                        style
                    },
                ))
            })
            .collect();
        let paragraph = Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .style(Style::default().bg(theme.surface));
        frame.render_widget(paragraph, layout[2]);
    }

    // Render footer with scope selector
    render_settings_footer(frame, layout[3], settings_state, theme, hit_registry);

    // If a save confirmation popup is active, render it on top of the
    // settings dialog content so the user can choose whether to persist
    // the changes to the selected configuration scope.
    if let Some(confirm) = &settings_state.save_confirmation {
        if confirm.completed.is_none() {
            render_save_confirmation_popup(frame, area, confirm, theme);
        }
    }
}

/// The notice the settings dialog shows after a save that left values out
/// because an administrator pinned them below the selected scope
/// (`specs/Configuration.md` §"Admin-enforced values"): a heading, then one
/// line per value naming the key, the scope, the pinning scope and the pinned
/// path. Empty when the last save wrote every value.
pub(crate) fn pinned_notice_lines(settings_state: &SettingsDialogState) -> Vec<String> {
    if settings_state.unsaved_pinned.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![tr(&t!(
        "Saved, except these admin-enforced values (left as they are in the file):"
    ))];
    lines.extend(settings_state.unsaved_pinned.iter().map(|refusal| format!("• {refusal}")));
    lines
}

/// The value a settings field shows for a boolean option.
fn on_off(on: bool) -> String {
    if on {
        tr(&t!("On", ctx = "setting value"))
    } else {
        tr(&t!("Off", ctx = "setting value"))
    }
}

/// Rows the word-wrapped `notice` needs at `width`, at most `max`. A line that
/// wraps gets one spare row, since breaking at words can take one more row
/// than the character count alone.
fn pinned_notice_height(notice: &[String], width: u16, max: u16) -> u16 {
    let width = usize::from(width.max(1));
    let rows: usize = notice
        .iter()
        .map(|line| {
            let chars = line.chars().count().max(1);
            chars.div_ceil(width) + usize::from(chars > width)
        })
        .sum();
    u16::try_from(rows).unwrap_or(u16::MAX).min(max)
}

/// Render tab bar for settings dialog
fn render_settings_tabs(
    frame: &mut Frame,
    area: Rect,
    settings_state: &SettingsDialogState,
    theme: &Theme,
    hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    let tabs = SettingsTab::all();
    let tab_count = tabs.len();
    if tab_count == 0 {
        return;
    }

    for (i, tab) in tabs.iter().enumerate() {
        let is_active = *tab == settings_state.active_tab;
        // Derive both edges from the full width so integer-division remainder
        // columns are distributed across the tabs instead of left unused.
        let start = (u32::from(area.width) * i as u32 / tab_count as u32) as u16;
        let end = (u32::from(area.width) * (i + 1) as u32 / tab_count as u32) as u16;
        let tab_width = end.saturating_sub(start);
        let tab_area = Rect {
            x: area.x.saturating_add(start),
            y: area.y,
            width: tab_width,
            height: area.height,
        };

        let tab_style = if is_active {
            Style::default().fg(theme.text).bg(theme.surface).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.muted)
        };

        let border_style = if is_active {
            Style::default().fg(theme.primary)
        } else {
            Style::default().fg(theme.border)
        };

        let tab_block = Block::default().borders(Borders::BOTTOM).border_style(border_style);

        let tab_paragraph = Paragraph::new(tab.display_name_for_width(tab_width))
            .alignment(Alignment::Center)
            .style(tab_style)
            .block(tab_block);

        frame.render_widget(tab_paragraph, tab_area);

        // Register mouse hit region for tab click
        hit_registry.register(
            tab_area,
            crate::view_model::MouseAction::SettingsSelectTab(i),
        );
    }
}

/// Render general settings tab content
fn render_general_tab(
    frame: &mut Frame,
    area: Rect,
    settings_state: &SettingsDialogState,
    theme: &Theme,
    hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    // Create owned strings for numeric values to avoid borrow checker issues
    let activity_lines_str = settings_state.general.activity_lines.to_string();
    let card_height_str = settings_state.general.card_height.to_string();

    // Font style names (Unicode, Nerd Font, ASCII) are proper names and
    // the theme value is a configuration identifier: both stay verbatim.
    let fields: [(String, String, String); 8] = [
        (
            tr(&t!("Theme")),
            settings_state.general.theme.clone(),
            tr(&t!("Visual theme for the TUI")),
        ),
        (
            tr(&t!("Font Style")),
            match settings_state.general.font_style {
                crate::settings::FontStyle::Unicode => "Unicode",
                crate::settings::FontStyle::NerdFont => "Nerd Font",
                crate::settings::FontStyle::Ascii => "ASCII",
            }
            .to_string(),
            tr(&t!("Font rendering style")),
        ),
        (
            tr(&t!("High Contrast")),
            on_off(settings_state.general.high_contrast),
            tr(&t!("Enhanced contrast for accessibility")),
        ),
        (
            tr(&t!("Activity Lines")),
            activity_lines_str,
            tr(&t!("Number of activity lines per card")),
        ),
        (
            tr(&t!("Card Height")),
            card_height_str,
            tr(&t!("Default height for task cards")),
        ),
        (
            tr(&t!("Dialog Style")),
            match settings_state.general.dialog_style {
                crate::settings::SelectionDialogStyle::Modal => {
                    tr(&t!("Modal", ctx = "dialog style"))
                }
                crate::settings::SelectionDialogStyle::Inline => {
                    tr(&t!("Inline", ctx = "dialog style"))
                }
                crate::settings::SelectionDialogStyle::Default => {
                    tr(&t!("Default", ctx = "dialog style"))
                }
            },
            tr(&t!("Selection dialog display style")),
        ),
        (
            tr(&t!("Word Wrap")),
            on_off(settings_state.general.word_wrap),
            tr(&t!("Wrap long lines in text areas")),
        ),
        (
            tr(&t!("Workspace Terms")),
            if settings_state.general.workspace_terms_menu {
                tr(&t!("Menu", ctx = "workspace terms"))
            } else {
                tr(&t!("Inline only", ctx = "workspace terms"))
            },
            tr(&t!("Show suggestions menu for workspace term autocomplete")),
        ),
    ];

    let mut lines = Vec::new();
    lines.push(Line::from(
        Span::styled(
            tr(&t!("General Options")),
            Style::default().fg(theme.primary),
        )
        .add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::from(""));

    for (i, (label, value, description)) in fields.iter().enumerate() {
        let is_selected = i == settings_state.general.selected_field;

        let field_style = if is_selected {
            // Use high-contrast selection style consistent with other modals
            Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text)
        };

        let label_style = if is_selected {
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.muted)
        };

        lines.push(Line::from(vec![
            Span::styled(format!("  {:<20}", label), label_style),
            Span::styled(format!("{:<25}", value), field_style),
            Span::styled(
                description.as_str(),
                Style::default().fg(theme.muted).italic(),
            ),
        ]));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(vec![Span::styled(
        format!(
            "  {}",
            tr(&t!(
                "Use {$change} to change values, {$toggle} to toggle, {$navigate} to navigate",
                comment = "change, toggle and navigate are key names (← →, Space, ↑ ↓); keep them as placeholders",
                change = "← →",
                toggle = "Space",
                navigate = "↑ ↓"
            ))
        ),
        Style::default().fg(theme.muted).italic(),
    )]));

    let content = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(content, area);

    // Register hit regions for each field (starting at line 2, after title and blank line)
    for i in 0..fields.len() {
        let field_rect = Rect {
            x: area.x,
            y: area.y + 2 + i as u16, // 2 for title + blank, then one line per field
            width: area.width,
            height: 1,
        };
        hit_registry.register(
            field_rect,
            crate::view_model::MouseAction::SettingsSelectField(i),
        );
    }
}

/// Render keyboard shortcuts tab content
fn render_keyboard_shortcuts_tab(
    frame: &mut Frame,
    area: Rect,
    settings_state: &SettingsDialogState,
    theme: &Theme,
    _hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    let mut lines = Vec::new();
    lines.push(Line::from(
        Span::styled(
            tr(&tui::label_keyboard_shortcuts()),
            Style::default().fg(theme.primary),
        )
        .add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::from(""));

    // Check if we're in key capture mode
    if let ShortcutEditingState::CapturingKeys {
        operation,
        is_adding,
    } = &settings_state.keyboard.editing_state
    {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{} ", tr(&t!("Press key combination for"))),
                Style::default().fg(theme.accent),
            ),
            Span::styled(
                format!("{:?}", operation),
                Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::from(vec![Span::styled(
            if *is_adding {
                tr(&t!("(Adding additional binding)"))
            } else {
                tr(&t!("(Replacing current binding)"))
            },
            Style::default().fg(theme.muted).italic(),
        )]));
    } else {
        lines.push(Line::from(vec![Span::styled(
            tr(&t!(
                "Select an operation and press {$edit} to edit, {$add} to add binding",
                comment =
                    "edit and add are key names (Enter, Shift+Enter); keep them as placeholders",
                edit = "Enter",
                add = "Shift+Enter"
            )),
            Style::default().fg(theme.muted).italic(),
        )]));
    }

    lines.push(Line::from(""));

    // Display placeholder operations (will be populated with actual KeyboardOperation enum)
    let sample_operations = [
        (tr(&t!("Move to Beginning of Line")), "Ctrl+A, Home"),
        (tr(&t!("Move to End of Line")), "Ctrl+E, End"),
        (tr(&t!("Delete Character Forward")), "Delete, Ctrl+D"),
        (tr(&t!("Activate Current Item")), "Enter"),
        (tr(&t!("Create New Draft Task")), "Ctrl+N"),
    ];

    // Remember how many lines are used before we start listing operations so we
    // can compute a scroll offset that keeps the selected operation visible.
    let header_lines = lines.len();

    for (i, (operation, bindings)) in sample_operations.iter().enumerate() {
        let is_selected = i == settings_state.keyboard.selected_operation;

        let style = if is_selected {
            Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text)
        };

        lines.push(Line::from(vec![
            Span::styled(format!("  {:<40}", operation), style),
            Span::styled(
                bindings.to_string(),
                Style::default().fg(theme.accent).italic(),
            ),
        ]));
    }

    // Scroll vertically to keep the selected operation within the visible
    // viewport. Each operation contributes exactly one additional Line, so we
    // can map the selected index directly to a line index after header_lines.
    let selected_row = settings_state
        .keyboard
        .selected_operation
        .min(sample_operations.len().saturating_sub(1));
    let selected_line = header_lines.saturating_add(selected_row);
    let viewport_height = area.height as usize;

    let mut scroll_top: u16 = 0;
    if viewport_height > 0 && selected_line >= viewport_height {
        let offset = selected_line + 1 - viewport_height;
        scroll_top = offset as u16;
    }

    let content = Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((scroll_top, 0));
    frame.render_widget(content, area);
}

/// Render agent settings tab content
fn render_agent_settings_tab(
    frame: &mut Frame,
    area: Rect,
    settings_state: &SettingsDialogState,
    theme: &Theme,
    _hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    // The profile, mode, provider and format values are configuration
    // identifiers, and "Agent Harbor" is the product name: all stay verbatim.
    let fields: [(String, String, String); 8] = [
        (
            tr(&tui::label_sandbox_profile()),
            settings_state.agent.sandbox_profile.clone(),
            tr(&t!("Isolation level for agent execution")),
        ),
        (
            tr(&tui::label_working_copy_mode()),
            settings_state.agent.working_copy_mode.clone(),
            tr(&t!("Filesystem isolation strategy")),
        ),
        (
            tr(&t!("FS Snapshots Provider")),
            settings_state.agent.fs_snapshots_provider.clone(),
            tr(&t!("Snapshot backend selection")),
        ),
        (
            tr(&tui::label_output_format()),
            settings_state.agent.output_format.clone(),
            tr(&t!("text, basic-text, json, or stream-json")),
        ),
        (
            tr(&tui::label_agent_ui_style()),
            match settings_state.agent.agent_ui_style.as_str() {
                "ah" => "Agent Harbor".to_string(),
                "native" => tr(&tui::label_agent_ui_style_native()),
                other => other.to_string(),
            },
            tr(&t!("Native: agent TUI, Agent Harbor: unified TUI")),
        ),
        (
            tr(&t!("Network Permissions")),
            if settings_state.agent.allow_network {
                tr(&t!("Allowed", ctx = "network access"))
            } else {
                tr(&t!("Blocked", ctx = "network access"))
            },
            tr(&t!("Allow agent network access")),
        ),
        (
            tr(&t!("Record Sessions")),
            on_off(settings_state.agent.record_sessions),
            tr(&t!("Persist agent session recordings")),
        ),
        (
            tr(&tui::label_arena_mode()),
            if settings_state.agent.arena_non_interactive {
                tr(&tui::label_arena_mode_non_interactive())
            } else {
                tr(&tui::label_arena_mode_interactive())
            },
            tr(&t!(
                "Interactive: reprompt & collapse; Non-Interactive: one-shot"
            )),
        ),
    ];

    let mut lines = Vec::new();
    lines.push(Line::from(
        Span::styled(
            tr(&t!("Agent Execution Settings")),
            Style::default().fg(theme.primary),
        )
        .add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::from(""));

    for (i, (label, value, description)) in fields.iter().enumerate() {
        let is_selected = i == settings_state.agent.selected_field;

        let field_style = if is_selected {
            Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text)
        };

        let label_style = if is_selected {
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.muted)
        };

        lines.push(Line::from(vec![
            Span::styled(format!("  {:<25}", label), label_style),
            Span::styled(format!("{:<20}", value), field_style),
            Span::styled(
                description.as_str(),
                Style::default().fg(theme.muted).italic(),
            ),
        ]));
    }

    // Add blank line separator
    lines.push(Line::from(""));

    // Add MCP Tools section header
    lines.push(Line::from(
        Span::styled(tr(&t!("MCP Tools")), Style::default().fg(theme.primary))
            .add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::from(""));

    // Add MCP Config Path field (field index 8)
    let is_mcp_selected = 8 == settings_state.agent.selected_field;

    let mcp_label_style = if is_mcp_selected {
        Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted)
    };

    let mcp_value_display = if settings_state.agent.mcp_config_path_editing {
        // Show buffer with editing indicator
        tr(&t!(
            "{$buffer} (editing...)",
            buffer = settings_state.agent.mcp_config_path_buffer
        ))
    } else {
        // Show current value or "none"
        match &settings_state.agent.mcp_config_path {
            Some(path) => {
                // Truncate if too long
                if path.len() > 50 {
                    format!("{}...", &path[..47])
                } else {
                    path.clone()
                }
            }
            None => tr(&t!("none", ctx = "no MCP config path")),
        }
    };

    let mcp_field_style = if is_mcp_selected {
        Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text)
    };

    lines.push(Line::from(vec![
        Span::styled(format!("  {:<25}", tr(&t!("Config Path"))), mcp_label_style),
        Span::styled(format!("{:<20}", mcp_value_display), mcp_field_style),
        Span::styled(
            tr(&t!("Path to mcp-config.json file")),
            Style::default().fg(theme.muted).italic(),
        ),
    ]));

    let content = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(content, area);
}

/// Render active agents tab content
fn render_active_agents_tab(
    frame: &mut Frame,
    area: Rect,
    settings_state: &SettingsDialogState,
    theme: &Theme,
    _hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    let mut lines = vec![
        Line::from(
            Span::styled(tr(&t!("Active Agents")), Style::default().fg(theme.primary))
                .add_modifier(Modifier::BOLD),
        ),
        Line::from(""),
        Line::from(vec![Span::styled(
            tr(&t!(
                "Select which agent/model combinations are available in task creation"
            )),
            Style::default().fg(theme.muted).italic(),
        )]),
        Line::from(""),
    ];

    let available_agents = &settings_state.active_agents.available_agents;
    let rows = if available_agents.is_empty() {
        Vec::new()
    } else {
        settings_state.active_agents.rows()
    };

    if available_agents.is_empty() {
        lines.push(Line::from(vec![Span::styled(
            tr(&t!(
                "No agents available. Configure agents in your Agent Harbor installation."
            )),
            Style::default().fg(theme.muted).italic(),
        )]));
    } else {
        use crate::view_model::settings_dialog::ActiveAgentsRow;

        for (i, row) in rows.iter().enumerate() {
            let is_selected = i == settings_state.active_agents.selected_agent;

            match row {
                ActiveAgentsRow::AllAgentsToggle => {
                    let (all_enabled, any_enabled) = (
                        settings_state.active_agents.all_agents_enabled(),
                        settings_state.active_agents.any_agents_enabled(),
                    );

                    let checkbox = if all_enabled {
                        "[✓]"
                    } else if any_enabled {
                        "[-]"
                    } else {
                        "[ ]"
                    };

                    let style = if is_selected {
                        Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.text)
                    };

                    let checkbox_style = if all_enabled || any_enabled {
                        Style::default().fg(theme.success)
                    } else {
                        Style::default().fg(theme.muted)
                    };

                    lines.push(Line::from(vec![
                        Span::styled(format!("  {} ", checkbox), checkbox_style),
                        Span::styled(tr(&t!("All agents and models")), style),
                    ]));
                }
                ActiveAgentsRow::AgentGroup { software, version } => {
                    let (all_enabled, any_enabled) =
                        settings_state.active_agents.group_enabled_state(software, version);

                    let checkbox = if all_enabled {
                        "[✓]"
                    } else if any_enabled {
                        "[-]"
                    } else {
                        "[ ]"
                    };

                    let style = if is_selected {
                        Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.text)
                    };

                    let checkbox_style = if all_enabled || any_enabled {
                        Style::default().fg(theme.success)
                    } else {
                        Style::default().fg(theme.muted)
                    };

                    // Use the Debug-style variant name (e.g., "Claude") to
                    // display agent software with an initial capital letter.
                    let software_name = format!("{:?}", software);
                    let label = format!("{} ({})", software_name, version);

                    lines.push(Line::from(vec![
                        Span::styled(format!("  {} ", checkbox), checkbox_style),
                        Span::styled(label, style),
                    ]));
                }
                ActiveAgentsRow::AgentModel { index } => {
                    if let Some(choice) = available_agents.get(*index) {
                        let is_enabled =
                            settings_state.active_agents.enabled_agents.contains(choice);

                        let checkbox = if is_enabled { "[✓]" } else { "[ ]" };

                        let style = if is_selected {
                            Style::default()
                                .fg(theme.bg)
                                .bg(theme.primary)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(theme.text)
                        };

                        let checkbox_style = if is_enabled {
                            Style::default().fg(theme.success)
                        } else {
                            Style::default().fg(theme.muted)
                        };

                        // Prefer the human-friendly display name when available; fall back to
                        // the raw model identifier otherwise.
                        let label =
                            choice.display_name.clone().unwrap_or_else(|| choice.model.clone());

                        lines.push(Line::from(vec![
                            // Extension indentation to visually nest models under their agent
                            Span::styled(format!("    {} ", checkbox), checkbox_style),
                            Span::styled(label, style),
                        ]));
                    }
                }
            }
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(vec![Span::styled(
        format!(
            "  {}",
            tr(&t!(
                "Press {$toggle} to toggle: top row = all agents; agent rows = all models; model rows = single model",
                comment = "toggle is a key name (Space); keep it as a placeholder",
                toggle = "Space"
            ))
        ),
        Style::default().fg(theme.muted).italic(),
    )]));
    // Scroll the content based on the logical scroll offset for the
    // Active Agents tab. The list content starts after the initial header
    // lines; each logical row corresponds to exactly one Line pushed from
    // `rows` above, so we can map the scroll offset directly to a line
    // index. When there are no available agents we keep the default
    // scroll position.

    let header_lines = 4usize; // title, blank, description, blank
    let mut scroll_top: u16 = 0;

    if !available_agents.is_empty() {
        let row_count = rows.len();
        let clamped_offset =
            settings_state.active_agents.scroll_offset.min(row_count.saturating_sub(1));

        // Map the logical row offset to a line index in the full
        // `lines` buffer and clamp it so we never scroll past the
        // last visible content (which would show only blank space
        // below the footer hint when at the bottom).
        let raw_scroll: usize = header_lines.saturating_add(clamped_offset);
        let viewport_height = area.height as usize;
        let max_scroll_top = lines.len().saturating_sub(viewport_height);

        let clamped_scroll = raw_scroll.min(max_scroll_top);
        scroll_top = clamped_scroll.try_into().unwrap_or(0);
    }

    let content = Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((scroll_top, 0));
    frame.render_widget(content, area);
}

/// Render the Extensions default-set editor tab content (EX17).
///
/// Mirrors the WebUI per-scope Extensions default editors: a scope picker
/// (org|team|workspace|repo) over the selected scope's enabled set (with EX16
/// disabled badges surfaced, never silently dropped) and the computed effective
/// UNION shown read-only. Driven by the `extensions_defaults` view-model wrapped in
/// `ExtensionsTabState`.
fn render_extras_tab(
    frame: &mut Frame,
    area: Rect,
    settings_state: &SettingsDialogState,
    theme: &Theme,
    _hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    use crate::view_model::extensions_defaults::ExtensionDefaultsScope;

    let extras = &settings_state.extras;
    let selected_scope = extras.editor.scope.unwrap_or(ExtensionDefaultsScope::Org);

    let mut lines = vec![
        Line::from(
            Span::styled(
                tr(&t!("Extensions Defaults")),
                Style::default().fg(theme.primary),
            )
            .add_modifier(Modifier::BOLD),
        ),
        Line::from(""),
    ];

    // When the Extensions defaults surface is gated (no live server / org, or the
    // endpoint is unavailable) render the concise notice instead of the editor —
    // mirroring the Teams tab's gating.
    if let Some(notice) = &extras.notice {
        lines.push(Line::from(vec![Span::styled(
            format!("  {notice}"),
            Style::default().fg(theme.warning).italic(),
        )]));
        let content = Paragraph::new(lines).wrap(Wrap { trim: false });
        frame.render_widget(content, area);
        return;
    }

    // Scope picker row (org|team|workspace|repo), highlighting the selection.
    let mut scope_spans = vec![Span::styled(
        format!("  {} ", tr(&tui::label_scope())),
        Style::default().fg(theme.muted),
    )];
    for scope in ExtensionDefaultsScope::all() {
        let is_selected = scope == selected_scope;
        let style = if is_selected {
            Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text)
        };
        scope_spans.push(Span::styled(format!(" {} ", scope.label()), style));
        scope_spans.push(Span::raw(" "));
    }
    lines.push(Line::from(scope_spans));
    lines.push(Line::from(vec![Span::styled(
        format!(
            "  {}",
            key_hints(&[
                ("←/→", tr(&t!("change scope", ctx = "extensions key hint"))),
                ("↑/↓", tr(&tui::label_hint_select())),
                ("Space", tr(&t!("toggle", ctx = "extensions key hint"))),
            ])
        ),
        Style::default().fg(theme.muted).italic(),
    )]));
    lines.push(Line::from(""));

    // Enabled set for the scope, with the disabled (EX16) badges surfaced.
    if extras.editor.entries.is_empty() {
        lines.push(Line::from(vec![Span::styled(
            format!("  {}", tr(&t!("No Extensions enabled at this scope."))),
            Style::default().fg(theme.muted).italic(),
        )]));
    } else {
        for (i, entry) in extras.editor.entries.iter().enumerate() {
            let is_selected = i == extras.selected_row;
            let enabled = extras.is_row_enabled(&entry.name);

            let checkbox = if entry.is_disabled() {
                "[!]"
            } else if enabled {
                "[✓]"
            } else {
                "[ ]"
            };
            let checkbox_style = if entry.is_disabled() {
                Style::default().fg(theme.warning)
            } else if enabled {
                Style::default().fg(theme.success)
            } else {
                Style::default().fg(theme.muted)
            };
            let label_style = if is_selected {
                Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.text)
            };

            let mut row_spans = vec![
                Span::styled(format!("  {} ", checkbox), checkbox_style),
                Span::styled(entry.display_label().to_string(), label_style),
            ];
            if !entry.options.is_empty() {
                let opts: Vec<String> =
                    entry.options.iter().map(|(k, v)| format!("{k}={v}")).collect();
                row_spans.push(Span::styled(
                    format!("  ({})", opts.join(", ")),
                    Style::default().fg(theme.muted),
                ));
            }
            lines.push(Line::from(row_spans));

            // EX16: a removed-from-catalog Extension surfaces its remediation.
            if let crate::view_model::extensions_defaults::ExtensionEntryState::Disabled {
                reason,
                remediation,
            } = &entry.state
            {
                if let Some(reason) = reason {
                    lines.push(Line::from(vec![Span::styled(
                        format!("      {}", tr(&t!("disabled: {$reason}", reason = reason))),
                        Style::default().fg(theme.warning).italic(),
                    )]));
                }
                if let Some(remediation) = remediation {
                    lines.push(Line::from(vec![Span::styled(
                        format!("      {remediation}"),
                        Style::default().fg(theme.muted).italic(),
                    )]));
                }
            }
        }
    }

    // The computed effective UNION, read-only.
    if !extras.editor.effective.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![Span::styled(
            format!("  {}", tr(&t!("Effective set (all scopes):"))),
            Style::default().fg(theme.muted),
        )]));
        lines.push(Line::from(vec![Span::styled(
            format!("    {}", extras.editor.effective.join(", ")),
            Style::default().fg(theme.text),
        )]));
    }

    let content = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(content, area);
}

/// Render the commercial team-management tab (OT7): the team list (name / slug /
/// member count) with per-team roster expansion (name / email / role) and the
/// admin-action key hints. When the surface is gated (unavailable / non-admin)
/// a concise notice is rendered instead of erroring.
fn render_teams_tab(
    frame: &mut Frame,
    area: Rect,
    settings_state: &SettingsDialogState,
    theme: &Theme,
    _hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    let teams = &settings_state.teams;

    let mut lines = vec![
        Line::from(
            Span::styled(
                tr(&t!("Team Management")),
                Style::default().fg(theme.primary),
            )
            .add_modifier(Modifier::BOLD),
        ),
        Line::from(""),
    ];

    // Graceful gating: a concise notice mirroring the WebUI PlatformOnly fallback.
    if let Some(notice) = &teams.notice {
        lines.push(Line::from(vec![Span::styled(
            format!("  {notice}"),
            Style::default().fg(theme.warning).italic(),
        )]));
        let content = Paragraph::new(lines).wrap(Wrap { trim: false });
        frame.render_widget(content, area);
        return;
    }

    lines.push(Line::from(vec![Span::styled(
        {
            // The keys are the bindings; only the actions translate.
            let hints = [
                ("↑/↓", tr(&tui::label_hint_select())),
                ("Enter", tr(&t!("expand", ctx = "teams key hint"))),
                ("c", tr(&t!("create", ctx = "teams key hint"))),
                ("e", tr(&t!("rename", ctx = "teams key hint"))),
                ("x", tr(&t!("delete", ctx = "teams key hint"))),
                ("a", tr(&t!("add", ctx = "teams key hint"))),
                ("r", tr(&t!("role", ctx = "teams key hint"))),
                ("d", tr(&t!("remove", ctx = "teams key hint"))),
            ];
            format!("  {}", key_hints(&hints))
        },
        Style::default().fg(theme.muted).italic(),
    )]));
    lines.push(Line::from(""));

    if teams.teams.is_empty() {
        lines.push(Line::from(vec![Span::styled(
            format!(
                "  {}",
                tr(&t!(
                    "No teams yet — press '{$key}' to create one.",
                    comment = "key is the key that creates a team (c); keep it as a placeholder",
                    key = "c"
                ))
            ),
            Style::default().fg(theme.muted).italic(),
        )]));
    } else {
        for (i, team) in teams.teams.iter().enumerate() {
            let is_selected = i == teams.selected && !teams.roster_focused;
            let is_expanded = teams.expanded == Some(i);
            let marker = if is_expanded { "▼" } else { "▶" };
            let label_style = if is_selected {
                Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.text)
            };
            lines.push(Line::from(vec![
                Span::styled(format!("  {marker} "), Style::default().fg(theme.muted)),
                Span::styled(team.name.clone(), label_style),
                Span::styled(
                    format!(
                        "  ({})  {}",
                        team.slug,
                        tr(&tn!(
                            "{$count} member",
                            "{$count} members",
                            count = team.member_count
                        ))
                    ),
                    Style::default().fg(theme.muted),
                ),
            ]));

            // Expanded roster (name / email / role).
            if is_expanded {
                if teams.members.is_empty() {
                    lines.push(Line::from(vec![Span::styled(
                        format!("      {}", tr(&t!("(no members)"))),
                        Style::default().fg(theme.muted).italic(),
                    )]));
                } else {
                    for (mi, member) in teams.members.iter().enumerate() {
                        let member_selected = teams.roster_focused && mi == teams.member_selected;
                        let name = member.name.clone().unwrap_or_else(|| member.user_id.clone());
                        let row_style = if member_selected {
                            Style::default()
                                .fg(theme.bg)
                                .bg(theme.primary)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(theme.text)
                        };
                        lines.push(Line::from(vec![
                            Span::styled("      • ", Style::default().fg(theme.muted)),
                            Span::styled(name, row_style),
                            Span::styled(
                                format!("  <{}>  ", member.email),
                                Style::default().fg(theme.muted),
                            ),
                            Span::styled(member.role.clone(), Style::default().fg(theme.success)),
                        ]));
                    }
                }
            }
        }
    }

    // The active text prompt (create / rename / add-member), if any.
    if let Some(input) = &teams.input {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {} ", input.kind.prompt()),
                Style::default().fg(theme.primary),
            ),
            Span::styled(
                format!("{}_", input.buffer),
                Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
            ),
        ]));
    }

    // A transient status / action-feedback line.
    if let Some(status) = &teams.status {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![Span::styled(
            format!("  {status}"),
            Style::default().fg(theme.muted).italic(),
        )]));
    }

    let content = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(content, area);
}

/// Render settings footer with scope selector
fn render_settings_footer(
    frame: &mut Frame,
    area: Rect,
    settings_state: &SettingsDialogState,
    theme: &Theme,
    _hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
) {
    let scopes = [
        ConfigurationScope::User,
        ConfigurationScope::Project,
        ConfigurationScope::RepoUser,
        ConfigurationScope::System,
    ];

    let scope_texts: Vec<String> = scopes
        .iter()
        .map(|s| {
            let name = s.display_name();
            if *s == settings_state.config_scope {
                format!(" [{}] ", name)
            } else {
                format!("  {}  ", name)
            }
        })
        .collect();

    // Keep the overall footer background consistent, and use a
    // high-contrast highlight on the active scope span itself when the
    // footer is focused. This matches the selection style used for the
    // General Options rows.
    let footer_style = Style::default().bg(theme.surface);

    let mut spans = vec![Span::styled(
        format!("{} ", tr(&tui::label_scope())),
        Style::default().fg(theme.muted),
    )];

    for (i, (scope, text)) in scopes.iter().zip(scope_texts.iter()).enumerate() {
        let is_active = *scope == settings_state.config_scope;
        let is_writable = scope.is_writable();

        let span_style = if is_active {
            if settings_state.scope_selector_focused {
                // When the footer has keyboard focus, render the active
                // scope with the same inverted colors as the selected
                // row in the General tab.
                Style::default()
                    .fg(theme.bg)
                    .bg(if is_writable {
                        theme.primary
                    } else {
                        theme.warning
                    })
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(if is_writable {
                        theme.primary
                    } else {
                        theme.warning
                    })
                    .add_modifier(Modifier::BOLD)
            }
        } else {
            Style::default().fg(theme.muted)
        };

        spans.push(Span::styled(text.clone(), span_style));

        if i < scopes.len() - 1 {
            spans.push(Span::styled("|", Style::default().fg(theme.border)));
        }
    }

    spans.push(Span::styled(
        format!(
            "  {}",
            // The keys are the bindings; only the actions translate.
            [
                ("Tab", tr(&t!("Tabs", ctx = "settings footer hint"))),
                ("↓", tr(&t!("Scope Bar", ctx = "settings footer hint"))),
                (
                    "Enter",
                    tr(&t!("Save to Scope…", ctx = "settings footer hint"))
                ),
                ("Esc", tr(&t!("Cancel", ctx = "settings footer hint"))),
            ]
            .iter()
            .map(|(key, action)| format!("[{key}: {action}]"))
            .collect::<Vec<_>>()
            .join(" ")
        ),
        Style::default().fg(theme.muted).italic(),
    ));

    let footer_line = Line::from(spans);
    let footer = Paragraph::new(footer_line).style(footer_style).alignment(Alignment::Left);

    frame.render_widget(footer, area);
}

/// Render the confirmation popup used when saving settings to a
/// configuration scope from the footer.
fn render_save_confirmation_popup(
    frame: &mut Frame,
    parent_area: Rect,
    confirm: &SaveConfirmationState,
    theme: &Theme,
) {
    let popup_width = (parent_area.width * 3 / 4).min(80);
    let popup_height = 7u16;

    let popup_area = Rect {
        x: parent_area.x + (parent_area.width.saturating_sub(popup_width)) / 2,
        y: parent_area.y + (parent_area.height.saturating_sub(popup_height)) / 2,
        width: popup_width,
        height: popup_height,
    };

    frame.render_widget(Clear, popup_area);

    let scope = confirm.scope.display_name();
    let title = format!(" {} ", tr(&t!("Save to {$scope} scope?")));

    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        ))
        .title_alignment(Alignment::Center)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border_focused))
        .style(Style::default().bg(theme.surface));

    let inner = block.inner(popup_area);
    frame.render_widget(block, popup_area);

    let message = tr(&t!(
        "Settings will be saved to the {$scope} scope. Are you sure?"
    ));

    let yes_selected = matches!(confirm.selection, SaveConfirmationSelection::Yes);
    let yes_style = if yes_selected {
        Style::default()
            .fg(theme.surface)
            .bg(theme.primary)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.primary)
    };

    let no_selected = matches!(confirm.selection, SaveConfirmationSelection::No);
    let no_style = if no_selected {
        Style::default()
            .fg(theme.surface)
            .bg(theme.primary)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text)
    };

    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled(
        message,
        Style::default().fg(theme.text),
    )));
    lines.push(Line::from(Span::raw("")));

    let buttons = vec![
        Span::styled(
            format!(" [ {} ] ", tr(&t!("Yes", ctx = "button"))),
            yes_style,
        ),
        Span::raw("  "),
        Span::styled(format!(" [ {} ] ", tr(&t!("No", ctx = "button"))), no_style),
        Span::raw("  "),
        Span::styled(
            // The keys are the bindings; only the actions translate.
            format!(
                "({})",
                [
                    ("Enter", tr(&t!("Select", ctx = "save confirmation hint"))),
                    ("Tab/←/→", tr(&t!("Switch", ctx = "save confirmation hint"))),
                    ("Esc", tr(&t!("Cancel", ctx = "save confirmation hint"))),
                ]
                .iter()
                .map(|(key, action)| format!("{key}: {action}"))
                .collect::<Vec<_>>()
                .join(" • ")
            ),
            Style::default().fg(theme.muted).italic(),
        ),
    ];

    lines.push(Line::from(buttons));

    let content = Paragraph::new(lines).alignment(Alignment::Center).wrap(Wrap { trim: false });

    frame.render_widget(content, inner);
}

/// A key-hint line, `key action · key action`: the keys are the bindings and
/// stay as they are, the actions are already in the interface language.
fn key_hints(hints: &[(&str, String)]) -> String {
    hints
        .iter()
        .map(|(key, action)| format!("{key} {action}"))
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
}

/// Render fuzzy search modal
pub fn render_fuzzy_modal(
    frame: &mut Frame,
    modal: &FuzzySearchModal,
    area: Rect,
    theme: &Theme,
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
        Span::raw(format!(" {} ", tr(&t!("Select", ctx = "modal title"))))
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
        Paragraph::new(modal.input.as_str()).style(Style::default().fg(theme.text));
    frame.render_widget(input_paragraph, input_area);

    // Options section
    let options_area = layout[1];
    let start_index = modal.selected_index.saturating_sub(5);
    let visible_options = modal
        .options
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
        let line = Line::from(vec![Span::styled(option.clone(), style)]);
        let rect = Rect {
            x: options_area.x,
            y,
            width: options_area.width,
            height: 1,
        };
        frame.render_widget(Paragraph::new(line), rect);
    }
}

/// What the agent multi-selector's drawing needs besides its rows: whether the
/// agents are still loading, and where keyboard focus is (the picker's focus,
/// TPK-AREQ3).
#[derive(Debug, Clone, Copy, Default)]
pub struct ModelSelectionDrawState {
    /// Show the loading message in place of the list.
    pub is_loading: bool,
    /// The filter box or the list.
    pub focus: crate::view_model::PickerFocus,
}

/// Render model selection modal with hit regions for +/- controls
pub fn render_model_selection_modal_with_hit_regions(
    frame: &mut Frame,
    modal: &crate::view_model::ModalViewModel,
    options: &[crate::view_model::AgentSelectionViewModel],
    area: Rect,
    theme: &Theme,
    hit_registry: &mut crate::view::HitTestRegistry<crate::view_model::MouseAction>,
    state: ModelSelectionDrawState,
) {
    let ModelSelectionDrawState { is_loading, focus } = state;
    use crate::view_model::MouseAction;

    // Calculate modal dimensions - wider for +/- controls
    let modal_width = 70.min(area.width - 4);
    let modal_height = 20.min(area.height - 4); // Increased height to accommodate footer

    let modal_area = Rect {
        x: (area.width - modal_width) / 2,
        y: (area.height - modal_height) / 2,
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

    // Main modal
    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::raw(format!(" {} ", tr(&t!("Agent Selection"))))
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

    // Split into sections: input, separator, options, footer
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Input area with separator
            Constraint::Min(0),    // Options area
            Constraint::Length(2), // Footer for keyboard shortcuts
        ])
        .split(inner_area);

    // Input section with separator
    let input_block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(theme.border));
    frame.render_widget(input_block, layout[0]);

    let input_area = Rect {
        x: layout[0].x,
        y: layout[0].y + 1,
        width: layout[0].width.saturating_sub(2),
        height: 1,
    };

    // Render input with placeholder text when empty
    // The filter box is the picker's (TPK-AREQ2, TPK-AREQ3): out of the way
    // while focus is on the list, which is where the cursor is not.
    let input_text = if modal.input_value.is_empty() {
        Span::styled(
            tr(&t!("Type to search agents...")),
            Style::default().fg(theme.muted),
        )
    } else if focus == crate::view_model::PickerFocus::List {
        Span::styled(modal.input_value.as_str(), Style::default().fg(theme.muted))
    } else {
        Span::styled(modal.input_value.as_str(), Style::default().fg(theme.text))
    };
    let input_paragraph = Paragraph::new(input_text);
    frame.render_widget(input_paragraph, input_area);

    // Set cursor position at the end of the input text.
    // Use unicode display width instead of byte count to handle non-ASCII input
    // correctly (e.g. CJK characters, emoji, accented letters).
    if focus == crate::view_model::PickerFocus::Filter {
        let cursor_x =
            input_area.x + unicode_width::UnicodeWidthStr::width(modal.input_value.as_str()) as u16;
        let cursor_y = input_area.y;
        frame.set_cursor_position((cursor_x, cursor_y));
    }

    // Options section
    let options_area = layout[1];

    // Show loading message if agents are being loaded
    if is_loading {
        let loading_text = tr(&t!("Loading agents..."));
        let loading_paragraph = Paragraph::new(loading_text)
            .style(Style::default().fg(theme.muted))
            .alignment(Alignment::Center);
        let loading_rect = Rect {
            x: options_area.x,
            y: options_area.y + (options_area.height / 2),
            width: options_area.width,
            height: 1,
        };
        frame.render_widget(loading_paragraph, loading_rect);
    } else {
        // Calculate visible range - show all items if they fit, otherwise scroll to keep selected visible
        let total_items = modal.filtered_options.len();
        let available_height = options_area.height as usize;

        let (start_index, end_index) = if total_items <= available_height {
            // All items fit, show them all
            (0, total_items)
        } else {
            // Need to scroll - ensure selected item is visible
            let half_window = available_height / 2;
            let start = modal.selected_index.saturating_sub(half_window);
            let end = (start + available_height).min(total_items);

            // Adjust start if we're near the end
            let start = if end == total_items {
                end.saturating_sub(available_height)
            } else {
                start
            };

            (start, end)
        };

        let visible_options: Vec<(
            usize,
            &crate::view_model::agents_selector_model::FilteredOption,
        )> = modal
            .filtered_options
            .iter()
            .enumerate()
            .skip(start_index)
            .take(end_index - start_index)
            .collect();

        for (i, (global_idx, option_item)) in visible_options.into_iter().enumerate() {
            let y = options_area.y + i as u16;
            // Shared layout: [name column] [-] [count] [+]
            let model_name_width = options_area.width.saturating_sub(8); // Reserve space for count and buttons
            let minus_x = options_area.x + model_name_width;
            let count_x = minus_x + 2;
            let plus_x = count_x + 3;

            match option_item {
                crate::view_model::agents_selector_model::FilteredOption::Option {
                    text,
                    original_index: Some(orig_idx),
                    ..
                } => {
                    if let Some(option) = options.get(*orig_idx) {
                        // Model name (leaf row)
                        let style = if global_idx == modal.selected_index {
                            Style::default()
                                .fg(theme.bg)
                                .bg(theme.primary)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(theme.text)
                        };

                        // Use the preformatted text from the filtered option so
                        // indentation under the group header is preserved. The
                        // characters the filter matched are highlighted as in every
                        // picker (TPK-AREQ2): the matcher is the picker's, run on the
                        // name, whose offset in the text is the indentation.
                        let indent = text.len().saturating_sub(option.name.len());
                        let ranges: Vec<(usize, usize)> =
                            crate::view_model::fuzzy_match(&option.name, &modal.input_value)
                                .map(|m| {
                                    m.ranges
                                        .into_iter()
                                        .map(|(s, e)| (s + indent, e + indent))
                                        .collect()
                                })
                                .unwrap_or_default();
                        let mut name_spans = super::picker::label_spans(
                            text,
                            &ranges,
                            style,
                            global_idx == modal.selected_index,
                        );
                        let name_width: usize = name_spans
                            .iter()
                            .map(|span| {
                                unicode_width::UnicodeWidthStr::width(span.content.as_ref())
                            })
                            .sum();
                        if name_width < model_name_width as usize {
                            name_spans.push(Span::styled(
                                " ".repeat(model_name_width as usize - name_width),
                                style,
                            ));
                        }
                        let model_name_rect = Rect {
                            x: options_area.x,
                            y,
                            width: model_name_width,
                            height: 1,
                        };
                        frame
                            .render_widget(Paragraph::new(Line::from(name_spans)), model_name_rect);

                        // Register hit region for model name selection - use global_idx (from filtered list)
                        hit_registry
                            .register(model_name_rect, MouseAction::ModalSelectOption(global_idx));

                        // Count display (right-aligned)
                        let count_style = if option.count > 0 {
                            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(theme.muted)
                        };
                        let count_span = Span::styled(format!("{:2}", option.count), count_style);
                        frame.render_widget(
                            Paragraph::new(count_span),
                            Rect {
                                x: count_x,
                                y,
                                width: 2,
                                height: 1,
                            },
                        );

                        // [-] button
                        let minus_style = if option.count > 0 {
                            Style::default().fg(theme.error).add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(theme.muted)
                        };
                        let minus_rect = Rect {
                            x: minus_x,
                            y,
                            width: 1,
                            height: 1,
                        };
                        frame.render_widget(Paragraph::new("-").style(minus_style), minus_rect);
                        hit_registry
                            .register(minus_rect, MouseAction::ModelDecrementCount(global_idx));

                        // [+] button
                        let plus_style =
                            Style::default().fg(theme.success).add_modifier(Modifier::BOLD);
                        let plus_rect = Rect {
                            x: plus_x,
                            y,
                            width: 1,
                            height: 1,
                        };
                        frame.render_widget(Paragraph::new("+").style(plus_style), plus_rect);
                        hit_registry
                            .register(plus_rect, MouseAction::ModelIncrementCount(global_idx));
                    }
                }
                crate::view_model::agents_selector_model::FilteredOption::Separator { label } => {
                    // Render group header aligned with model names and make it clickable
                    let label_text = label.as_deref().unwrap_or("");
                    let is_selected = global_idx == modal.selected_index;
                    let header_style = if is_selected {
                        Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.muted)
                    };

                    let header_span = Span::styled(
                        format!("{:<width$}", label_text, width = model_name_width as usize),
                        header_style,
                    );
                    let header_rect = Rect {
                        x: options_area.x,
                        y,
                        width: model_name_width,
                        height: 1,
                    };
                    frame.render_widget(Paragraph::new(Line::from(header_span)), header_rect);

                    // Clicking the header toggles expand/collapse for that agent group
                    hit_registry.register(header_rect, MouseAction::ToggleAgentGroup(global_idx));
                }
                _ => {}
            }
        }
    } // End of else block for is_loading

    // Render keyboard shortcuts footer (non-scrollable)
    let footer_area = layout[2];
    let footer_text = Line::from(vec![
        Span::styled(
            "↑/↓",
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {}  ", tr(&t!("Navigate", ctx = "key hint"))),
            Style::default().fg(theme.text),
        ),
        Span::styled(
            "Enter",
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {}  ", tr(&t!("Select", ctx = "key hint"))),
            Style::default().fg(theme.text),
        ),
        Span::styled(
            "+/-",
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                " {}  ",
                tr(&t!("Count", ctx = "key hint: change the instance count"))
            ),
            Style::default().fg(theme.text),
        ),
        Span::styled(
            "Esc",
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {}", tr(&t!("Cancel", ctx = "key hint"))),
            Style::default().fg(theme.text),
        ),
    ]);
    let footer_paragraph = Paragraph::new(footer_text).alignment(Alignment::Center);
    let footer_rect = Rect {
        x: footer_area.x,
        y: footer_area.y + 1,
        width: footer_area.width,
        height: 1,
    };
    frame.render_widget(footer_paragraph, footer_rect);
}

/// Render model selection modal
pub fn render_model_selection_modal(
    frame: &mut Frame,
    modal: &AgentSelectionModal,
    area: Rect,
    theme: &Theme,
) {
    // This function is kept for backward compatibility but should not be used
    // The new render_model_selection_modal_with_hit_regions should be used instead
    let _ = (frame, modal, area, theme);
}

/// Render go to line modal
pub fn render_go_to_line_modal(
    frame: &mut Frame,
    modal: &GoToLineModal,
    area: Rect,
    theme: &Theme,
) {
    // Calculate modal dimensions
    let modal_width = 40.min(area.width - 4);
    let modal_height = 6.min(area.height - 4);

    let modal_area = Rect {
        x: (area.width - modal_width) / 2,
        y: (area.height - modal_height) / 2,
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

    // Main modal
    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::raw(format!(" {} ", tr(&t!("Go to Line"))))
            .style(Style::default().fg(theme.text).add_modifier(Modifier::BOLD)),
        Span::raw("├").fg(theme.primary),
    ]);

    let modal_block = Block::default()
        .title(title_line)
        .title_alignment(Alignment::Left)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border_focused))
        .padding(Padding::new(2, 2, 1, 1))
        .style(Style::default().bg(theme.surface));

    frame.render_widget(Clear, modal_area);
    let inner_area = modal_block.inner(modal_area);
    frame.render_widget(modal_block, modal_area);

    // Input content
    let mut content_lines = vec![Line::from(vec![
        Span::styled(
            format!("{} ", tr(&t!("Line number:"))),
            Style::default().fg(theme.muted),
        ),
        Span::styled(&modal.input, Style::default().fg(theme.text)),
    ])];

    if let Some(error) = &modal.error {
        content_lines.push(Line::from(vec![Span::styled(
            error,
            Style::default().fg(theme.error),
        )]));
    }

    let content = Paragraph::new(content_lines).wrap(Wrap { trim: true });
    frame.render_widget(content, inner_area);
}

/// Render find replace modal
pub fn render_find_replace_modal(
    frame: &mut Frame,
    modal: &FindReplaceModal,
    area: Rect,
    theme: &Theme,
) {
    // Calculate modal dimensions
    let modal_width = 60.min(area.width - 4);
    let modal_height = 10.min(area.height - 4);

    let modal_area = Rect {
        x: (area.width - modal_width) / 2,
        y: (area.height - modal_height) / 2,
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

    // Main modal
    let title_text = match modal.stage {
        FindReplaceStage::EnterSearch => tr(&t!("Find", ctx = "modal title")),
        FindReplaceStage::EnterReplacement => tr(&t!("Replace", ctx = "modal title")),
    };

    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::styled(
            format!(" {} ", title_text),
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        ),
        Span::raw("├").fg(theme.primary),
    ]);

    let modal_block = Block::default()
        .title(title_line)
        .title_alignment(Alignment::Left)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border_focused))
        .padding(Padding::new(2, 2, 1, 1))
        .style(Style::default().bg(theme.surface));

    frame.render_widget(Clear, modal_area);
    let inner_area = modal_block.inner(modal_area);
    frame.render_widget(modal_block, modal_area);

    // Content
    let mut content_lines = Vec::new();

    if modal.is_regex {
        content_lines.push(Line::from(vec![Span::styled(
            tr(&t!("Regex mode")),
            Style::default().fg(theme.accent),
        )]));
    }

    content_lines.push(Line::from(vec![
        Span::styled(
            format!("{} ", tr(&t!("Find:"))),
            Style::default().fg(theme.muted),
        ),
        Span::styled(&modal.search_input, Style::default().fg(theme.text)),
    ]));

    if modal.stage == FindReplaceStage::EnterReplacement {
        content_lines.push(Line::from(vec![
            Span::styled(
                format!("{} ", tr(&t!("Replace:"))),
                Style::default().fg(theme.muted),
            ),
            Span::styled(&modal.replace_input, Style::default().fg(theme.text)),
        ]));
    }

    if let Some(error) = &modal.error {
        content_lines.push(Line::from(vec![Span::styled(
            error,
            Style::default().fg(theme.error),
        )]));
    }

    let content = Paragraph::new(content_lines).wrap(Wrap { trim: true });
    frame.render_widget(content, inner_area);
}

/// Build the session-viewer keyboard-shortcut list for the `?` help modal.
///
/// These are the controls formerly rendered as inline chips in the Agent
/// Activity footer, plus the runtime view-switch controls. Key labels for
/// operations that have a keymap binding are sourced **live** from `settings`
/// (`keymap().get_matchers(op)`) so user overrides show correctly; the
/// card-selection / fork chords are handled by the host dashboard rather than a
/// single keymap operation, so they use their canonical labels.
pub fn build_session_viewer_shortcuts(
    settings: &crate::settings::Settings,
) -> Vec<ShortcutDisplay> {
    use crate::settings::KeyboardOperation as Op;

    let keymap = settings.keymap();
    let key_of = |op: Op| -> String {
        keymap.get_matchers(op).first().map(|m| m.to_string()).unwrap_or_default()
    };

    let mut entries: Vec<ShortcutDisplay> = Vec::new();
    let mut push = |key: String, description: &str, category: &str| {
        if !key.is_empty() {
            entries.push(ShortcutDisplay {
                key,
                description: description.to_string(),
                category: category.to_string(),
            });
        }
    };

    // The category names group the rows, so each is formatted once.
    let navigation = tr(&t!("Navigation", ctx = "shortcut category"));
    let view = tr(&t!("View", ctx = "shortcut category"));

    // Session-viewer navigation (moved out of the footer chips).
    push(
        key_of(Op::FocusDashboard),
        &tr(&t!("Dashboard", ctx = "shortcut")),
        &navigation,
    );
    push(
        key_of(Op::ToggleContextSidebar),
        &tr(&t!("Context breakdown and files")),
        &navigation,
    );
    push(
        key_of(Op::CycleVerbosity),
        &tr(&t!("Activity verbosity (cycle)")),
        &navigation,
    );
    push(
        "Alt+\u{2191}\u{2193}".to_string(),
        &tr(&t!("Select activity card")),
        &navigation,
    );
    push(
        "Ctrl+\u{2191}\u{2193}".to_string(),
        &tr(&t!("Fork from selected card")),
        &navigation,
    );

    // Runtime view-switch controls.
    push(
        key_of(Op::ToggleAgentActivityUi),
        &tr(&t!("Switch between the agent's TUI and the AH TUI")),
        &view,
    );
    push(
        key_of(Op::OpenViewSwitcher),
        &tr(&t!("Open the view switcher")),
        &view,
    );
    push(
        key_of(Op::ShowExecutionFollower),
        &tr(&t!("Show sandbox execution follower pane")),
        &view,
    );
    // In the live recorder's agent terminal the keys above are the agent's;
    // Agent Harbor's are reached after the leader, and leader `?` lists them
    // all in the command palette (`specs/ah-agent-record.md` §6.0.5).
    push(
        key_of(Op::AhLeader),
        &tr(&t!("Leader in the live recorder (then ? lists all)")),
        &view,
    );
    // The live recorder's switch to the AH TUI is the leader's `Tab`
    // follower (leader `F4` too; `specs/ah-agent-record.md` §6.0.5
    // LRK-AREQ2).
    let leader = key_of(Op::AhLeader);
    let switch_follower = key_of(Op::SwitchToAhTui);
    if !leader.is_empty() && !switch_follower.is_empty() {
        push(
            format!("{leader} {switch_follower}"),
            &tr(&t!("Switch to the AH TUI in the live recorder")),
            &view,
        );
    }

    entries
}

/// Render the `?` shortcut-help modal from a prebuilt entry list. The default
/// `[Op] — description` rows are grouped by category; a footer line explains how
/// to dismiss it.
pub fn render_shortcut_help_entries(
    frame: &mut Frame,
    area: Rect,
    entries: &[ShortcutDisplay],
    theme: &Theme,
) {
    let modal_width = 60.min(area.width.saturating_sub(4)).max(20);
    // 2 chrome rows (top/bottom border) + a trailing hint line + one row per
    // category header and entry.
    let mut category: Option<&str> = None;
    let mut body_rows = 0u16;
    for e in entries {
        if category != Some(e.category.as_str()) {
            category = Some(e.category.as_str());
            body_rows += 1;
        }
        body_rows += 1;
    }
    let modal_height = (body_rows + 4).min(area.height.saturating_sub(2)).max(6);

    let modal_area = Rect {
        x: area.x + (area.width.saturating_sub(modal_width)) / 2,
        y: area.y + (area.height.saturating_sub(modal_height)) / 2,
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

    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::raw(format!(" {} ", tr(&tui::label_keyboard_shortcuts())))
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

    // Build the content lines: category headers + `key — description` rows.
    let key_col = entries.iter().map(|e| e.key.chars().count()).max().unwrap_or(0);
    let mut lines: Vec<Line> = Vec::new();
    let mut category: Option<&str> = None;
    for e in entries {
        if category != Some(e.category.as_str()) {
            category = Some(e.category.as_str());
            lines.push(Line::from(vec![Span::styled(
                e.category.clone(),
                Style::default().fg(theme.muted).add_modifier(Modifier::BOLD),
            )]));
        }
        let pad = " ".repeat(key_col.saturating_sub(e.key.chars().count()));
        lines.push(Line::from(vec![
            Span::styled(
                format!("{}{}", e.key, pad),
                Style::default().fg(theme.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ", Style::default().fg(theme.text)),
            Span::styled(e.description.clone(), Style::default().fg(theme.text)),
        ]));
    }
    lines.push(Line::from(vec![Span::styled(
        tr(&t!(
            "Press {$help} or {$close} to close",
            comment = "help and close are key names (?, Esc); keep them as placeholders",
            help = "?",
            close = "Esc"
        )),
        Style::default().fg(theme.muted),
    )]));

    let content = Paragraph::new(lines).style(Style::default().fg(theme.text));
    frame.render_widget(content, inner_area);
}

/// Render shortcut help modal (legacy entry point; delegates to
/// [`render_shortcut_help_entries`] using the modal's stored entries).
pub fn render_shortcut_help_modal(
    frame: &mut Frame,
    modal: &ShortcutHelpModal,
    area: Rect,
    theme: &Theme,
) {
    render_shortcut_help_entries(frame, area, &modal.entries, theme);
}

/// Render modal input line helper.
/// Not yet integrated; planned for richer settings dialog input rendering.
#[allow(dead_code)]
fn render_modal_input_line<'a>(
    label: &'a str,
    value: &'a str,
    active: bool,
    theme: &'a Theme,
) -> Vec<Span<'a>> {
    let mut spans = Vec::new();

    spans.push(Span::styled(
        format!("{}: ", label),
        if active {
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.muted)
        },
    ));

    spans.push(Span::styled(
        value,
        if active {
            Style::default().fg(theme.text)
        } else {
            Style::default().fg(theme.muted)
        },
    ));

    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::HitTestRegistry;
    use crate::view_model::agents_selector_model::{FilteredOption, ModalType};
    use crate::view_model::{AgentSelectionViewModel, ModalViewModel};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn rendered_settings_buffer(state: &SettingsDialogState) -> ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(140, 45)).unwrap();
        let theme = Theme::default();
        let mut hit_registry = HitTestRegistry::new();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_settings_dialog(frame, area, state, &theme, &mut hit_registry);
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    /// The cell where `needle` starts on screen, if it is shown.
    fn find_in_buffer(buffer: &ratatui::buffer::Buffer, needle: &str) -> Option<(u16, u16)> {
        let width = usize::from(buffer.area.width);
        let needle: Vec<String> = needle.chars().map(String::from).collect();
        (0..buffer.area.height).find_map(|y| {
            (0..width.saturating_sub(needle.len()))
                .find(|&x| {
                    needle.iter().enumerate().all(|(i, symbol)| {
                        buffer[(u16::try_from(x + i).unwrap(), y)].symbol() == symbol
                    })
                })
                .map(|x| (u16::try_from(x).unwrap(), y))
        })
    }

    fn rendered_settings_dialog(state: &SettingsDialogState) -> String {
        let buffer = rendered_settings_buffer(state);
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }

    /// Plugin Framework X10 (`specs/Configuration.md` §"Admin-enforced
    /// values"): after a save that left a pinned value out, the settings
    /// dialog shows a notice naming the key, the scope, the pinning scope and
    /// the pinned path, and shows none when every value was written.
    #[test]
    fn the_settings_dialog_shows_each_pinned_value_a_save_left_out() {
        let mut state = SettingsDialogState::new(&crate::settings::Settings::default(), None);
        let clean = rendered_settings_dialog(&state);
        assert!(!clean.contains("admin-enforced"), "{clean}");

        state.unsaved_pinned.push(config_core::provenance::PinnedWrite {
            verb: "save",
            key: "theme".to_owned(),
            target: config_core::Scope::User,
            pinned: "general-pin".to_owned(),
            pin_scope: config_core::Scope::System,
        });
        assert_eq!(
            pinned_notice_lines(&state),
            [
                "Saved, except these admin-enforced values (left as they are in the file):",
                "• Cannot save 'theme' in user scope: it is enforced by the system scope's pin on \
                 'general-pin', which a user value cannot override",
            ]
        );
        let shown = rendered_settings_dialog(&state);
        for part in [
            "Saved, except these admin-enforced values",
            "Cannot save 'theme' in user scope",
            "system scope's pin on",
            "'general-pin'",
        ] {
            assert!(shown.contains(part), "missing {part:?} in\n{shown}");
        }
        // The footer (scope selector) is still shown below the notice.
        assert!(shown.contains("Scope:"), "{shown}");
    }

    /// The notice gets the rows its word-wrapped lines need: one per line that
    /// fits, and for a line that wraps its character rows plus one spare (word
    /// breaks can take one more); never more than `max`.
    #[test]
    fn the_pinned_notice_gets_the_rows_its_lines_need() {
        let line = |n: usize| "x".repeat(n);
        assert_eq!(pinned_notice_height(&[line(10)], 10, 20), 1);
        assert_eq!(pinned_notice_height(&[line(9), line(10)], 10, 20), 2);
        assert_eq!(pinned_notice_height(&[line(11)], 10, 20), 3);
        assert_eq!(pinned_notice_height(&[line(21)], 10, 20), 4);
        assert_eq!(pinned_notice_height(&[line(10), line(21)], 10, 20), 5);
        assert_eq!(pinned_notice_height(&[line(21)], 10, 3), 3);
        assert_eq!(pinned_notice_height(&[String::new()], 10, 20), 1);
    }

    /// The notice's heading is bold and its value lines are not; and however
    /// many values a save left out, the notice takes at most half of the
    /// dialog, so the active tab's fields and the footer stay visible.
    #[test]
    fn the_pinned_notice_has_a_bold_heading_and_leaves_the_tab_visible() {
        let mut state = SettingsDialogState::new(&crate::settings::Settings::default(), None);
        for i in 0..40 {
            state.unsaved_pinned.push(config_core::provenance::PinnedWrite {
                verb: "save",
                key: format!("key-{i}"),
                target: config_core::Scope::User,
                pinned: format!("key-{i}"),
                pin_scope: config_core::Scope::System,
            });
        }
        let buffer = rendered_settings_buffer(&state);
        let shown = rendered_settings_dialog(&state);

        let heading = find_in_buffer(&buffer, "Saved, except these admin-enforced values")
            .unwrap_or_else(|| panic!("the heading is shown in\n{shown}"));
        assert!(
            buffer[heading].modifier.contains(Modifier::BOLD),
            "the heading is bold"
        );
        let value = find_in_buffer(&buffer, "• Cannot save 'key-0'")
            .unwrap_or_else(|| panic!("the first value is shown in\n{shown}"));
        assert!(
            !buffer[value].modifier.contains(Modifier::BOLD),
            "a value line is not bold"
        );

        // The General tab's first field and the footer survive a long notice.
        assert!(find_in_buffer(&buffer, "Theme").is_some(), "{shown}");
        assert!(shown.contains("Scope:"), "{shown}");
    }

    /// Test that cursor is present and correctly positioned when Agent Selection modal
    /// is first opened with empty input. This ensures users see a visible cursor
    /// immediately upon opening the modal, making it clear where to type.
    #[test]
    fn test_agent_selection_modal_cursor_on_open() {
        // Test that cursor is present when Agent Selection modal is first opened (empty input)
        let backend = TestBackend::new(80, 25);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = Theme::default();
        let mut hit_registry = HitTestRegistry::new();

        // Create options for the modal
        let options = vec![AgentSelectionViewModel {
            name: "test-model".to_string(),
            group_label: "Test".to_string(),
            count: 0,
            is_selected: false,
            original_index: 0,
        }];

        // Create modal with empty input
        let modal = ModalViewModel {
            title: "Agent Selection".to_string(),
            input_value: String::new(),
            filtered_options: vec![FilteredOption::Option {
                text: "test-model".to_string(),
                selected: false,
                original_index: Some(0),
            }],
            selected_index: 0,
            modal_type: ModalType::AgentSelection {
                options: options.clone(),
                // In tests, keep all groups expanded by default. Group key
                // matches the production logic: provider/group label.
                group_states: {
                    let mut m = std::collections::HashMap::new();
                    for opt in &options {
                        m.entry(opt.group_label.clone()).or_insert(true);
                    }
                    m
                },
            },
        };

        terminal
            .draw(|frame| {
                let area = frame.area();
                render_model_selection_modal_with_hit_regions(
                    frame,
                    &modal,
                    &options,
                    area,
                    &theme,
                    &mut hit_registry,
                    ModelSelectionDrawState::default(),
                );
            })
            .unwrap();

        // Verify cursor is set
        let backend = terminal.backend_mut();
        let cursor_result = backend.get_cursor_position();
        assert!(
            cursor_result.is_ok(),
            "Cursor should be present when modal is opened"
        );

        if let Ok(cursor_pos) = cursor_result {
            let cursor_x = cursor_pos.x;
            let cursor_y = cursor_pos.y;
            // The cursor should be in the input area
            // With empty input, it should be at the start of the input field
            // Input area starts at x offset (approximately centered modal)
            assert!(
                (5..75).contains(&cursor_x),
                "Cursor X position should be within modal bounds, got: {}",
                cursor_x
            );
            assert!(
                (2..8).contains(&cursor_y),
                "Cursor Y position should be in the input area, got: {}",
                cursor_y
            );
        }
    }

    /// Test that cursor is present and correctly positioned after the input text
    /// when the user types in the Agent Selection modal. This ensures the cursor
    /// moves with the text input and remains visible at the correct position.
    #[test]
    fn test_agent_selection_modal_cursor_with_input() {
        // Test that cursor is present and positioned correctly when text is entered
        let backend = TestBackend::new(80, 25);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = Theme::default();
        let mut hit_registry = HitTestRegistry::new();

        let input_text = "claude";

        // Create options for the modal
        let options = vec![AgentSelectionViewModel {
            name: "claude-model".to_string(),
            group_label: "Claude Code".to_string(),
            count: 0,
            is_selected: false,
            original_index: 0,
        }];

        // Create modal with input text
        let modal = ModalViewModel {
            title: "Agent Selection".to_string(),
            input_value: input_text.to_string(),
            filtered_options: vec![FilteredOption::Option {
                text: "claude-model".to_string(),
                selected: false,
                original_index: Some(0),
            }],
            selected_index: 0,
            modal_type: ModalType::AgentSelection {
                options: options.clone(),
                group_states: {
                    let mut m = std::collections::HashMap::new();
                    for opt in &options {
                        m.entry(opt.group_label.clone()).or_insert(true);
                    }
                    m
                },
            },
        };

        terminal
            .draw(|frame| {
                let area = frame.area();
                render_model_selection_modal_with_hit_regions(
                    frame,
                    &modal,
                    &options,
                    area,
                    &theme,
                    &mut hit_registry,
                    ModelSelectionDrawState::default(),
                );
            })
            .unwrap();

        // Verify cursor is set
        let backend = terminal.backend_mut();
        let cursor_result = backend.get_cursor_position();
        assert!(
            cursor_result.is_ok(),
            "Cursor should be present when text is entered"
        );

        if let Ok(cursor_pos) = cursor_result {
            let cursor_x = cursor_pos.x;
            let cursor_y = cursor_pos.y;
            // The cursor should be positioned after the input text
            // Input area is centered in the modal, and cursor should be offset by input length
            assert!(
                (5..75).contains(&cursor_x),
                "Cursor X position should be within modal bounds, got: {}",
                cursor_x
            );
            assert!(
                (2..8).contains(&cursor_y),
                "Cursor Y position should be in the input area, got: {}",
                cursor_y
            );

            // The cursor should be offset from the base position by the length of input text
            // We can't know the exact X coordinate without knowing the modal position,
            // but we can verify the cursor moved based on input length
            let expected_min_x = 5 + input_text.len() as u16;
            assert!(
                cursor_x >= expected_min_x,
                "Cursor should be positioned after input text (at least at x={}), got: {}",
                expected_min_x,
                cursor_x
            );
        }
    }

    /// The rebuilt key-hint lines (L10N.F1): the keys stay as they are, the
    /// actions follow the interface language, and the English line is the
    /// one the dialogs showed before the actions became messages.
    #[test]
    fn key_hint_lines_keep_their_keys_and_follow_the_language() {
        let extensions = || {
            key_hints(&[
                ("←/→", tr(&t!("change scope", ctx = "extensions key hint"))),
                ("↑/↓", tr(&crate::l10n::msg::tui::label_hint_select())),
                ("Space", tr(&t!("toggle", ctx = "extensions key hint"))),
            ])
        };
        let english = crate::l10n::with_localizer(crate::l10n::for_locale("en"), extensions);
        assert_eq!(english, "←/→ change scope · ↑/↓ select · Space toggle");

        let mirrored = crate::l10n::with_localizer(crate::l10n::for_locale("ar-XB"), extensions);
        assert_eq!(
            mirrored,
            "←/→ \u{202E}change scope\u{202C} · ↑/↓ \u{202E}select\u{202C} · Space \u{202E}toggle\u{202C}"
        );

        assert_eq!(key_hints(&[]), "");
        assert_eq!(key_hints(&[("c", "create".to_string())]), "c create");
    }
}
