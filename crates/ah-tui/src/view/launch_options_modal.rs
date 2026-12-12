// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: Apache-2.0

use std::borrow::Cow;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Margin, Rect};
use ratatui::prelude::Stylize;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::Theme;
use crate::l10n::tr;
use crate::view::HitTestRegistry;
use crate::view_model::agents_selector_model::{
    AdvancedLaunchOptions, FilteredOption, LaunchOptionsColumn, LaunchOptionsViewModel, MouseAction,
};
use ah_l10n::{t, tn};

pub fn render_advanced_launch_options_modal(
    frame: &mut Frame,
    model: &LaunchOptionsViewModel,
    area: Rect,
    theme: &Theme,
    hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    // Calculate modal dimensions (large modal)
    let modal_width = 100.min(area.width.saturating_sub(4));
    let modal_height = 35.min(area.height.saturating_sub(4));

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

    // Main Block
    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::raw(tr(&t!(" Advanced Launch Options ")))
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

    // Split into two columns and hint at the bottom
    let main_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(0),    // Content area
            Constraint::Length(1), // Empty line for spacing
            Constraint::Length(1), // Hint line: SPACE Edit Value • ENTER Apply • Esc Cancel
        ])
        .split(inner_area);

    let content_area = main_chunks[0];
    let _spacing_area = main_chunks[1]; // Empty line for visual spacing
    let hint_area = main_chunks[2];

    // Split content into two columns
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(60), // Options (Left)
            Constraint::Length(1),      // Separator
            Constraint::Percentage(40), // Actions (Right)
        ])
        .split(content_area);

    let left_area = chunks[0];
    let _separator_area = chunks[1];
    let right_area = chunks[2];

    // Draw Vertical Separator manually
    // We draw it on the separator area
    // But since we have a gap, let's just ensure visual separation.
    // We can draw a line in the separator column.
    // Rendering this on right_area will draw a left border for it, acting as separator
    // But we need to be careful not to overwrite content or mess up padding.
    // Let's try rendering a vertical line widget if available, or just use border on right pane.

    let _options_height = render_options_column(frame, model, left_area, theme);

    // Draw separator line
    let separator_x = left_area.x + left_area.width;
    for y in content_area.y..content_area.y + content_area.height {
        let buf = frame.buffer_mut();
        if separator_x < buf.area.width {
            buf.cell_mut((separator_x, y))
                .map(|cell| cell.set_symbol("│").set_fg(theme.muted));
        }
    }

    render_actions_column(frame, model, right_area, theme, hit_registry);

    // Render all hints in a single line at the bottom with clickable areas
    // Format: ENTER Apply • Esc Cancel • SPACE Edit Value
    let mut spans: Vec<Span> = Vec::new();
    let separator = " • ";

    // ENTER Apply button (with emoji icon)
    let apply_key = "ENTER";
    let apply_label = tr(&t!(" Apply"));
    let apply_text_width = apply_key.width() + apply_label.width();

    spans.push(Span::styled(
        apply_key,
        Style::default().fg(theme.success).bg(theme.bg).add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(apply_label, Style::default().fg(theme.text)));

    // Separator
    spans.push(Span::styled(separator, Style::default().fg(theme.muted)));

    // Esc Cancel button
    let cancel_key = "Esc";
    let cancel_label = tr(&t!(" Cancel"));
    let cancel_text_width = cancel_key.width() + cancel_label.width();

    spans.push(Span::styled(
        cancel_key,
        Style::default().fg(theme.error).bg(theme.bg).add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(cancel_label, Style::default().fg(theme.text)));

    // Separator
    spans.push(Span::styled(separator, Style::default().fg(theme.muted)));

    // SPACE Edit Value button
    let space_key = "SPACE";
    let space_label = tr(&t!(" Edit Value"));
    let _space_text_width = space_key.width() + space_label.width();

    spans.push(Span::styled(
        space_key,
        Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(space_label, Style::default().fg(theme.text)));

    // Register clickable areas for ENTER Apply and Esc Cancel
    // Since we're using left alignment, start from hint_area.x
    let start_x = hint_area.x;

    let apply_area = Rect {
        x: start_x,
        y: hint_area.y,
        width: apply_text_width as u16,
        height: 1,
    };

    let cancel_area = Rect {
        x: start_x + apply_text_width as u16 + separator.width() as u16,
        y: hint_area.y,
        width: cancel_text_width as u16,
        height: 1,
    };

    hit_registry.register(apply_area, MouseAction::ModalApplyChanges);
    hit_registry.register(cancel_area, MouseAction::ModalCancelChanges);

    let hint_text = Line::from(spans);
    frame.render_widget(
        Paragraph::new(hint_text).alignment(Alignment::Left),
        hint_area,
    );

    // Render "Advanced Settings" button on the bottom right
    let settings_text = format!("⚙ {}", tr(&t!("Advanced Settings")));
    let settings_width = settings_text.width() as u16;
    let settings_area = Rect {
        x: hint_area.x + hint_area.width - settings_width,
        y: hint_area.y,
        width: settings_width,
        height: 1,
    };

    // Check if Settings column is focused for highlighting
    let is_settings_focused = model.active_column == LaunchOptionsColumn::Settings;
    let settings_style = if is_settings_focused {
        Style::default()
            .bg(theme.primary)
            .fg(theme.surface)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
    };

    let settings_span = Span::styled(settings_text, settings_style);
    frame.render_widget(Paragraph::new(Line::from(settings_span)), settings_area);

    // Register mouse action for Settings button (using action index 10 for consistency)
    hit_registry.register(settings_area, MouseAction::LaunchOptionsSelectAction(10));
}

struct RenderableOption<'a> {
    label: Cow<'a, str>,
    value: String,
    is_header: bool,
    indent: u16,
}

#[allow(clippy::vec_init_then_push)]
fn get_renderable_options(config: &AdvancedLaunchOptions) -> Vec<RenderableOption<'_>> {
    let mut options = Vec::new();

    // Sandbox & Environment
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Sandbox & Environment"))),
        value: "".to_string(),
        is_header: true,
        indent: 0,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Sandbox Profile"))),
        // An empty profile defers to the configured profile (audit #486).
        value: if config.sandbox_profile.is_empty() {
            "default".to_string()
        } else {
            config.sandbox_profile.clone()
        },
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Working Copy Mode"))),
        value: config.working_copy_mode.clone(),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("FS Snapshots"))),
        value: config.fs_snapshots.clone(),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Starting Point"))),
        value: config.starting_point.clone(),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Devcontainer Path/Tag"))),
        value: config.devcontainer_path.clone(),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Allow Egress"))),
        value: bool_to_yes_no(config.allow_egress),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Allow Containers"))),
        value: bool_to_yes_no(config.allow_containers),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Allow VMs"))),
        value: bool_to_yes_no(config.allow_vms),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Allow Web Search"))),
        value: bool_to_yes_no(config.allow_web_search),
        is_header: false,
        indent: 1,
    });

    // Agent Configuration
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Agent Configuration"))),
        value: "".to_string(),
        is_header: true,
        indent: 0,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Interactive Mode"))),
        value: bool_to_yes_no(config.interactive_mode),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Output Format"))),
        value: config.output_format.clone(),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Agent UI Style"))),
        // Display "Agent Harbor" for "ah" value, "Native" for "native"
        value: match config.agent_ui_style.as_str() {
            "ah" => "Agent Harbor".to_string(),
            "native" => tr(&t!("Native")),
            other => other.to_string(),
        },
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Task Executor"))),
        // Display the human-readable name for the task executor engine
        value: config.task_executor.display_name().to_string(),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Node.js Interpreter"))),
        // Display the interpreter setting; only relevant when task_executor is AgentHarbor
        value: format_nodejs_interpreter(&config.nodejs_interpreter),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Record Session"))),
        value: bool_to_yes_no(config.record_output),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Arena Mode"))),
        value: if config.arena_non_interactive {
            tr(&t!("Non-Interactive"))
        } else {
            tr(&t!("Interactive"))
        },
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Timeout"))),
        value: config.timeout.clone(),
        is_header: false,
        indent: 1,
    });
    // LLM Provider preset selection - show formatted display value
    let llm_display = if config.llm_provider.is_empty() {
        tr(&t!("None", ctx = "no LLM provider preset"))
    } else if config.llm_provider == "new" {
        tr(&t!("New..."))
    } else {
        config.llm_provider.clone()
    };
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("LLM Provider"))),
        value: llm_display,
        is_header: false,
        indent: 1,
    });
    // Show additional fields when "new" preset is selected
    if config.llm_provider == "new" {
        options.push(RenderableOption {
            label: Cow::Owned(tr(&t!("  URL"))),
            value: if config.llm_provider_custom_url.is_empty() {
                tr(&t!("(required)"))
            } else {
                config.llm_provider_custom_url.clone()
            },
            is_header: false,
            indent: 2,
        });
        options.push(RenderableOption {
            label: Cow::Owned(tr(&t!("  API Key File"))),
            value: if config.llm_provider_custom_api_key_file.is_empty() {
                tr(&t!("(optional)"))
            } else {
                config.llm_provider_custom_api_key_file.clone()
            },
            is_header: false,
            indent: 2,
        });
        options.push(RenderableOption {
            label: Cow::Owned(tr(&t!("  Save As"))),
            value: if config.llm_provider_save_as.is_empty() {
                tr(&t!("(optional - preset name)"))
            } else {
                config.llm_provider_save_as.clone()
            },
            is_header: false,
            indent: 2,
        });
    }
    // Environment Variables - simplified for display
    let env_count = config.environment_variables.len();
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Environment Variables"))),
        value: tr(&tn!("{$count} item", "{$count} items", count = env_count)),
        is_header: false,
        indent: 1,
    });
    // One Account row per agent of the draft, opening the account picker
    // (ACCP-AREQ2; Task-Entry-TUI-PRD.md section 6.3.5). They end the Agent
    // Configuration section, where
    // `launch_options_account_rows_start` says they are.
    for row in &config.account_choices {
        options.push(RenderableOption {
            label: Cow::Borrowed(row.label.as_str()),
            value: row.display(),
            is_header: false,
            indent: 1,
        });
    }

    // Task Management
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Task Management"))),
        value: "".to_string(),
        is_header: true,
        indent: 0,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Delivery Method"))),
        value: config.delivery_method.clone(),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Target Branch"))),
        value: config.target_branch.clone(),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Create Metadata Commits"))),
        value: bool_to_yes_no(config.create_metadata_commits),
        is_header: false,
        indent: 1,
    });
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Notifications"))),
        value: bool_to_yes_no(config.notifications),
        is_header: false,
        indent: 1,
    });
    let label_count = config.labels.len();
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Labels"))),
        value: tr(&tn!("{$count} item", "{$count} items", count = label_count)),
        is_header: false,
        indent: 1,
    });
    // Push to Remote (PLANNED - skip or show disabled?) PRD says "DON'T IMPLEMENT YET", but listed in menu.
    // The user prompt says "implement the new advanced task launch options dialog", based on "full contents of the last commit".
    // The commit lists "Push to Remote ... (PLANNED - DON'T IMPLEMENT YET)".
    // I will include it but maybe mark it or just skip to be safe. I'll skip it to follow "DON'T IMPLEMENT YET" strictly.
    options.push(RenderableOption {
        label: Cow::Owned(tr(&t!("Fleet"))),
        value: config.fleet.clone(),
        is_header: false,
        indent: 1,
    });

    options
}

fn bool_to_yes_no(v: bool) -> String {
    if v { tr(&t!("yes")) } else { tr(&t!("no")) }
}

/// Format the Node.js interpreter for display in the options list.
/// Returns "Auto", "Electron", or the path string for custom paths.
fn format_nodejs_interpreter(interpreter: &ah_domain_types::NodejsInterpreter) -> String {
    match interpreter {
        ah_domain_types::NodejsInterpreter::Auto => tr(&t!("Auto", ctx = "Node.js interpreter")),
        ah_domain_types::NodejsInterpreter::Electron => "Electron".to_string(),
        ah_domain_types::NodejsInterpreter::Path(path) => path.display().to_string(),
    }
}

fn render_options_column(
    frame: &mut Frame,
    model: &LaunchOptionsViewModel,
    area: Rect,
    theme: &Theme,
) -> u16 {
    let options = get_renderable_options(&model.config);

    // Calculate scroll offset to keep selected item visible
    // Simple logic: if selected index is far down, scroll down.
    // Since headers are in the list but not selectable (presumably), mapping selected_option_index to list index requires care.
    // Assuming selected_option_index refers to the index in `options` vector including headers?
    // Or `selected_option_index` skips headers? The ViewModel implementation would define this.
    // Usually easier if selected_index points to the actual index in the flattened list.
    // If headers are not selectable, the controller logic ensures selected_index doesn't land on them.
    // I'll assume selected_index is the index in `options`.

    let height = area.height as usize;
    let selected_idx = model.selected_option_index;

    // Basic scroll logic
    let scroll_offset = if selected_idx >= height {
        selected_idx - height + 1
    } else {
        0
    };

    let mut current_y = area.y;
    let mut processed_count = 0;
    let mut headers_rendered = 0;

    for (i, option) in options.iter().enumerate().skip(scroll_offset) {
        if processed_count >= height {
            break;
        }

        let is_selected = model.active_column == LaunchOptionsColumn::Options && i == selected_idx;

        // Add empty line before each header except the first one
        if option.is_header && headers_rendered > 0 {
            if processed_count + 1 >= height {
                break;
            }
            current_y += 1; // Empty line before section header
            processed_count += 1;
        }

        let row_area = Rect {
            x: area.x,
            y: current_y,
            width: area.width,
            height: 1,
        };

        if option.is_header {
            let style = Style::default().fg(theme.primary).add_modifier(Modifier::BOLD);
            frame.render_widget(Paragraph::new(option.label.as_ref()).style(style), row_area);
            current_y += 2; // Header + empty line
            processed_count += 2;
            headers_rendered += 1;
        } else {
            let (bg, fg) = if is_selected {
                (theme.primary, theme.surface)
            } else {
                (theme.surface, theme.text)
            };

            let style = Style::default().bg(bg).fg(fg);

            // Indent
            let label_padding = "  ".repeat(option.indent as usize);
            let label_width = 25; // Fixed width for labels

            // Split label and value
            // We can use layout or manual formatting

            let label_span = Span::styled(
                format!("{}{:<w$}", label_padding, option.label, w = label_width),
                style,
            );
            let value_span = Span::styled(format!(" : {}", option.value), style);

            let line = Line::from(vec![label_span, value_span]);
            frame.render_widget(Paragraph::new(line).style(style), row_area);
            current_y += 1;
            processed_count += 1;
        }
    }

    // Render inline enum popup if active
    if let Some(popup) = &model.inline_enum_popup {
        // Find the position of the option this popup is for
        let mut popup_y = area.y;
        let mut found = false;

        for (i, option) in options.iter().enumerate().skip(scroll_offset) {
            if i == popup.option_index {
                // This is the option the popup is for - position popup below it
                if option.is_header {
                    popup_y += 2; // Header takes 2 lines
                } else {
                    popup_y += 1; // Regular option takes 1 line
                }
                found = true;
                break;
            } else {
                // Count how much space this option takes
                if option.is_header {
                    popup_y += 2; // Header takes 2 lines
                } else {
                    popup_y += 1; // Regular option takes 1 line
                }
            }
        }

        if found && popup_y < area.y + area.height {
            // Render the popup as a bordered box
            let popup_height = popup.options.len() as u16 + 2; // +2 for borders
            let popup_width = 20; // Fixed width for enum popup

            let popup_area = Rect {
                x: area.x + 30, // Position to the right of the options
                y: popup_y,
                width: popup_width,
                height: popup_height.min(area.height - (popup_y - area.y)),
            };

            // Clear the popup area to prevent elements behind it from polluting it
            frame.render_widget(Clear, popup_area);

            let popup_block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .style(Style::default().fg(theme.primary));

            frame.render_widget(popup_block, popup_area);

            let inner_area = popup_area.inner(Margin {
                vertical: 1,
                horizontal: 1,
            });

            for (i, option) in popup.options.iter().enumerate() {
                if i >= inner_area.height as usize {
                    break;
                }

                let is_selected = i == popup.selected_index;
                let style = if is_selected {
                    Style::default().bg(theme.primary).fg(theme.surface)
                } else {
                    Style::default().fg(theme.text)
                };

                let option_area = Rect {
                    x: inner_area.x,
                    y: inner_area.y + i as u16,
                    width: inner_area.width,
                    height: 1,
                };

                frame.render_widget(
                    Paragraph::new(option.clone()).style(style).alignment(Alignment::Center),
                    option_area,
                );
            }
        }
    }

    processed_count as u16
}

fn render_actions_column(
    frame: &mut Frame,
    model: &LaunchOptionsViewModel,
    area: Rect,
    theme: &Theme,
    _hit_registry: &mut HitTestRegistry<MouseAction>,
) {
    // Render title
    let title_style = Style::default().fg(theme.primary).add_modifier(Modifier::BOLD);
    let title_area = Rect {
        x: area.x + 1, // One column padding
        y: area.y,
        width: area.width - 1,
        height: 1,
    };
    frame.render_widget(
        Paragraph::new(tr(&t!("Keyboard Shortcuts"))).style(title_style),
        title_area,
    );

    // Actions as FilteredOptions like the old implementation
    let actions = vec![
        FilteredOption::Option {
            text: tr(&t!("Launch in new tab (t)")),
            selected: false,
            original_index: None,
        },
        FilteredOption::Option {
            text: tr(&t!("Launch in split view (s)")),
            selected: false,
            original_index: None,
        },
        FilteredOption::Option {
            text: tr(&t!("Launch in horizontal split (h)")),
            selected: false,
            original_index: None,
        },
        FilteredOption::Option {
            text: tr(&t!("Launch in vertical split (v)")),
            selected: false,
            original_index: None,
        },
        FilteredOption::Separator {
            label: Some(tr(&t!("Focus variants"))),
        },
        FilteredOption::Option {
            text: tr(&t!("Launch in new tab and focus (T)")),
            selected: false,
            original_index: None,
        },
        FilteredOption::Option {
            text: tr(&t!("Launch in split view and focus (S)")),
            selected: false,
            original_index: None,
        },
        FilteredOption::Option {
            text: tr(&t!("Launch in horizontal split and focus (H)")),
            selected: false,
            original_index: None,
        },
        FilteredOption::Option {
            text: tr(&t!("Launch in vertical split and focus (V)")),
            selected: false,
            original_index: None,
        },
    ];

    // Content starts after title
    let content_area = Rect {
        x: area.x,
        y: area.y + 2, // Leave space for title + one line spacing
        width: area.width,
        height: area.height - 2,
    };

    // Calculate scroll offset to keep selected item visible
    let height = content_area.height as usize;
    let selected_idx = model.selected_action_index;
    let scroll_offset = if selected_idx >= height {
        selected_idx - height + 1
    } else {
        0
    };

    // Calculate how many actions we can show
    let available_height = height;
    let visible_actions = actions.iter().enumerate().skip(scroll_offset).take(available_height);

    for (i, (_, option)) in visible_actions.enumerate() {
        let is_selected = model.active_column == LaunchOptionsColumn::Actions
            && (i + scroll_offset) == selected_idx;

        let style = if is_selected {
            Style::default().bg(theme.primary).fg(theme.surface)
        } else {
            Style::default().fg(theme.text)
        };

        let row_area = Rect {
            x: content_area.x + 1, // One column padding
            y: content_area.y + i as u16,
            width: content_area.width - 1,
            height: 1,
        };

        match option {
            FilteredOption::Option { text, .. } => {
                // Parse the text to separate description from shortcut
                let (description, shortcut) = if let Some(paren_idx) = text.rfind(" (") {
                    if text.ends_with(')') {
                        let desc = &text[..paren_idx];
                        let short = &text[paren_idx + 2..text.len() - 1];
                        (desc, short)
                    } else {
                        (text.as_str(), "")
                    }
                } else {
                    (text.as_str(), "")
                };

                let line = if shortcut.is_empty() {
                    Line::from(description).style(style)
                } else {
                    // Put shortcut on the left with distinct styling
                    let shortcut_span = Span::styled(
                        format!("{} ", shortcut),
                        style.fg(theme.primary).add_modifier(Modifier::BOLD),
                    );
                    let desc_span = Span::styled(description, style);
                    Line::from(vec![shortcut_span, desc_span])
                };

                frame.render_widget(Paragraph::new(line), row_area);
            }
            FilteredOption::Separator { label } => {
                if let Some(label) = label {
                    let separator_style = Style::default().fg(theme.muted);
                    let line = Line::from(format!("─ {} ", label)).style(separator_style);
                    frame.render_widget(Paragraph::new(line), row_area);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view_model::account_picker::AgentAccountChoice;
    use crate::view_model::agents_selector_model::launch_options_account_rows_start;
    use ah_domain_types::{AccountChoice, AgentSoftware};

    /// The model dispatches the Account rows by the index
    /// `launch_options_account_rows_start` names; the list draws them there, with
    /// and without the extra rows of a "new" LLM provider.
    #[test]
    fn account_rows_are_drawn_where_the_model_dispatches_them() {
        for llm_provider in ["", "new"] {
            let config = AdvancedLaunchOptions {
                llm_provider: llm_provider.to_string(),
                account_choices: vec![
                    AgentAccountChoice {
                        agent: AgentSoftware::Claude,
                        label: "Account (claude)".to_string(),
                        choice: AccountChoice::default(),
                    },
                    AgentAccountChoice {
                        agent: AgentSoftware::Codex,
                        label: "Account (codex)".to_string(),
                        choice: AccountChoice::Account("work".to_string()),
                    },
                ],
                ..AdvancedLaunchOptions::default()
            };
            let options = get_renderable_options(&config);
            let start = launch_options_account_rows_start(&config);
            assert_eq!(
                options[start - 1].label,
                "Environment Variables",
                "{llm_provider:?}"
            );
            assert_eq!(options[start].label, "Account (claude)");
            assert_eq!(options[start].value, "Auto \u{b7} balanced");
            assert_eq!(options[start + 1].label, "Account (codex)");
            assert_eq!(options[start + 1].value, "work");
            assert!(
                options[start + 2].is_header,
                "Task Management follows the rows"
            );
        }
    }
}
