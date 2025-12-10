// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Header View Component
//!
//! Renders the application header including logo and settings button.
//! Also handles logo image initialization and processing.

use image::{DynamicImage, GenericImageView, ImageReader};
use ratatui::{prelude::*, widgets::*};
use ratatui_image::{StatefulImage, picker::Picker, protocol::StatefulProtocol};
use std::io::Cursor;
use tracing::warn;

/// Check if we're running in a multiplexer that doesn't support graphics well
fn is_in_non_graphics_multiplexer() -> bool {
    // Check for tmux, screen, zellij - multiplexers that don't support graphics
    // Also check for kitty, tilix, and ghostty - while they support graphics, stdio querying doesn't work in TUI mode
    std::env::var("TERM").is_ok_and(|term| {
        term.contains("tmux")
            || term.contains("screen")
            || term.contains("kitty")
            || term.contains("zelij")
            || term.contains("TILIX_ID")
    }) || std::env::var("TMUX").is_ok()
        || std::env::var("SCREEN").is_ok()
        || std::env::var("KITTY").is_ok()
        || std::env::var("TILIX_ID").is_ok()
        || std::env::var("ZELLIJ").is_ok()
        || std::env::var("TERM_PROGRAM").is_ok_and(|prog| prog == "ghostty")
}

/// Initialize logo rendering components (Picker and StatefulProtocol)
pub fn initialize_logo_rendering(
    bg_color: ratatui::style::Color,
) -> (Option<Picker>, Option<StatefulProtocol>) {
    // Force ASCII rendering for multiplexers that don't support graphics well
    if is_in_non_graphics_multiplexer() {
        return (None, None);
    }

    // Try to create a picker that detects terminal graphics capabilities
    let picker = match Picker::from_query_stdio() {
        Ok(picker) => Some(picker),
        Err(e) => {
            // Log the error for debugging
            warn!(
                "Failed to query terminal capabilities: {}, falling back to ASCII logo",
                e
            );
            // Fall back to ASCII instead
            return (None, None);
        }
    };

    // Try to load and encode the logo image from embedded data
    let logo_protocol = if let Some(ref picker) = picker {
        let cell_width = Some(picker.font_size().0);
        // Try to load the embedded PNG logo
        let png_data = include_bytes!("../../../../assets/agent-harbor-logo.png");
        match ImageReader::new(Cursor::new(png_data)).with_guessed_format() {
            Ok(reader) => match reader.decode() {
                Ok(img) => {
                    // Compose the transparent logo onto the themed background before encoding.
                    let composed = precompose_on_background(img, bg_color);
                    let prepared = pad_to_cell_width(composed, bg_color, cell_width);
                    Some(picker.new_resize_protocol(prepared) as StatefulProtocol)
                }
                Err(_) => None,
            },
            Err(_) => None,
        }
    } else {
        None
    };

    (picker, logo_protocol)
}

/// Convert a Ratatui color into raw RGB components (default to black for non-RGB variants).
fn color_to_rgb_components(color: ratatui::style::Color) -> (u8, u8, u8) {
    match color {
        ratatui::style::Color::Rgb(r, g, b) => (r, g, b),
        _ => (0, 0, 0),
    }
}

/// Compose a transparent image onto a solid background color.
fn precompose_on_background(image: DynamicImage, bg_color: ratatui::style::Color) -> DynamicImage {
    let (r, g, b) = color_to_rgb_components(bg_color);
    let rgba_logo = image.to_rgba8();
    let (width, height) = rgba_logo.dimensions();
    let mut background = image::RgbaImage::from_pixel(width, height, image::Rgba([r, g, b, 255]));
    image::imageops::overlay(&mut background, &rgba_logo, 0, 0);
    DynamicImage::ImageRgba8(background)
}

/// Pad the image width so it fills complete terminal cells, avoiding partially transparent columns.
fn pad_to_cell_width(
    image: DynamicImage,
    bg_color: ratatui::style::Color,
    cell_width: Option<u16>,
) -> DynamicImage {
    let cell_width = match cell_width {
        Some(width) if width > 0 => width as u32,
        _ => return image,
    };

    let (width, height) = image.dimensions();
    let remainder = width % cell_width;
    if remainder == 0 {
        return image;
    }

    let pad_width = cell_width - remainder;
    let (r, g, b) = color_to_rgb_components(bg_color);
    let mut canvas =
        image::RgbaImage::from_pixel(width + pad_width, height, image::Rgba([r, g, b, 255]));
    image::imageops::overlay(&mut canvas, &image.to_rgba8(), 0, 0);
    DynamicImage::ImageRgba8(canvas)
}

/// Render the header section with logo and settings button
pub fn render_header(
    frame: &mut Frame<'_>,
    area: Rect,
    view_model: &mut crate::view_model::ViewModel,
    view_cache: &mut crate::view::ViewCache,
    theme: &crate::theme::Theme,
) {
    // Create padded content area within the header
    let content_area = if area.width >= 6 && area.height >= 4 {
        // Add padding: 1 line top/bottom, 2 columns left/right
        let vertical_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1), // Top padding
                Constraint::Min(1),    // Content area
                Constraint::Length(1), // Bottom padding
            ])
            .split(area);

        let middle_area = vertical_chunks[1];

        let horizontal_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(2), // Left padding
                Constraint::Min(1),    // Content area
                Constraint::Length(2), // Right padding
            ])
            .split(middle_area);

        horizontal_chunks[1]
    } else {
        // If area is too small, use the full area (no padding)
        area
    };

    // Render settings button in upper right corner (before logo to ensure it's always visible)
    if area.width > 15 && area.height > 2 {
        let button_text = "⚙ Settings";
        let button_width = button_text.len() as u16 + 2; // +2 for padding
        let button_x = area.x.saturating_add(area.width.saturating_sub(button_width + 2));
        let button_area = Rect {
            x: button_x,   // 2 units from right edge
            y: area.y + 1, // Just below top padding
            width: button_width,
            height: 1,
        };

        let button_style = if matches!(
            view_model.focus_element,
            crate::view_model::DashboardFocusState::SettingsButton
        ) {
            Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(theme.primary)
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD)
        };

        let button_line = Line::from(vec![
            Span::styled(" ", button_style),
            Span::styled(button_text, button_style),
            Span::styled(" ", button_style),
        ]);

        let button_paragraph = Paragraph::new(button_line);
        frame.render_widget(button_paragraph, button_area);
    }

    // Try to render the logo as an image first using persisted protocol
    if let Some(protocol) = view_cache.logo_protocol.as_mut() {
        // Render the logo image using StatefulImage widget in the padded area
        let image_widget = StatefulImage::default();
        frame.render_stateful_widget(image_widget, content_area, protocol);

        // Check for encoding errors and log them (don't fail the whole UI)
        if let Some(Err(e)) = protocol.last_encoding_result() {
            // If image rendering fails, fall through to ASCII
            warn!("Image logo rendering failed: {}", e);
        } else {
            // Image rendered successfully, we're done
            return;
        }
    }

    // Fallback to ASCII logo
    render_ascii_logo(frame, content_area);
}

/// Render the ASCII logo as fallback
fn render_ascii_logo(frame: &mut Frame<'_>, area: Rect) {
    // Check if running in GNU Screen which may not support RGB colors
    let in_screen = std::env::var("TERM").is_ok_and(|term| term.contains("screen"));
    // Check if running in kitty which has different font rendering
    let in_kitty = std::env::var("TERM").is_ok_and(|term| term.contains("kitty"));
    // Use basic cyan/blue colors for Screen, RGB gradient for others
    let (c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12) = if in_screen {
        // Use 256-color palette indices that closely match the RGB gradient
        // These colors approximate the original blue gradient
        let c1 = Color::Indexed(117); // Light sky blue
        let c2 = Color::Indexed(123); // Light cyan
        let c3 = Color::Indexed(117); // Light sky blue
        let c4 = Color::Indexed(153); // Light steel blue
        let c5 = Color::Indexed(111); // Sky blue
        let c6 = Color::Indexed(117); // Light sky blue
        let c7 = Color::Indexed(153); // Light steel blue
        let c8 = Color::Indexed(189); // Pale blue
        let c9 = Color::Indexed(117); // Light sky blue
        let c10 = Color::Indexed(153); // Light steel blue
        let c11 = Color::Indexed(189); // Pale blue
        let c12 = Color::Indexed(189); // Pale blue
        (c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12)
    } else {
        // Use RGB gradient for terminals that support it
        let c1 = Color::Rgb(118, 198, 250);
        let c2 = Color::Rgb(117, 251, 246);
        let c3 = Color::Rgb(129, 201, 250);
        let c4 = Color::Rgb(148, 204, 249);
        let c5 = Color::Rgb(105, 194, 249);
        let c6 = Color::Rgb(121, 199, 249);
        let c7 = Color::Rgb(163, 207, 250);
        let c8 = Color::Rgb(187, 211, 250);
        let c9 = Color::Rgb(134, 202, 249);
        let c10 = Color::Rgb(153, 204, 249);
        let c11 = Color::Rgb(187, 211, 250);
        let c12 = Color::Rgb(187, 211, 250);
        (c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12)
    };

    // Create a colorful ASCII logo with circles and text
    // Use smaller circles for kitty, larger circles for other terminals
    let logo_lines = if in_kitty {
        vec![
            Line::from(""),
            Line::from(vec![
                Span::raw("    "),
                Span::styled("●", Style::default().fg(c1)),
            ]),
            Line::from(vec![
                Span::raw("  "),
                Span::styled("●", Style::default().fg(c2)),
                Span::raw(" "),
                Span::styled("●", Style::default().fg(c3)),
                Span::raw(" "),
                Span::styled("●", Style::default().fg(c4)),
                Span::raw("    "),
                Span::styled("agent", Style::default().fg(Color::Cyan).bold()),
            ]),
            Line::from(vec![
                Span::styled("●", Style::default().fg(c5)),
                Span::raw(" "),
                Span::styled("●", Style::default().fg(c6)),
                Span::raw("   "),
                Span::styled("●", Style::default().fg(c7)),
                Span::raw(" "),
                Span::styled("●", Style::default().fg(c8)),
                Span::raw("  "),
                Span::styled("harbor", Style::default().fg(Color::Cyan).bold()),
            ]),
            Line::from(vec![
                Span::raw("  "),
                Span::styled("●", Style::default().fg(c9)),
                Span::raw(" "),
                Span::styled("●", Style::default().fg(c10)),
                Span::raw(" "),
                Span::styled("●", Style::default().fg(c11)),
            ]),
            Line::from(vec![
                Span::raw("    "),
                Span::styled("●", Style::default().fg(c12)),
            ]),
        ]
    } else {
        vec![
            Line::from(""),
            Line::from(vec![
                Span::raw("    "),
                Span::styled("⬤", Style::default().fg(c1)),
            ]),
            Line::from(vec![
                Span::raw("  "),
                Span::styled("⬤", Style::default().fg(c2)),
                Span::raw(" "),
                Span::styled("⬤", Style::default().fg(c3)),
                Span::raw(" "),
                Span::styled("⬤", Style::default().fg(c4)),
                Span::raw("    "),
                Span::styled("agent", Style::default().fg(Color::Cyan).bold()),
            ]),
            Line::from(vec![
                Span::styled("⬤", Style::default().fg(c5)),
                Span::raw(" "),
                Span::styled("⬤", Style::default().fg(c6)),
                Span::raw("   "),
                Span::styled("⬤", Style::default().fg(c7)),
                Span::raw(" "),
                Span::styled("⬤", Style::default().fg(c8)),
                Span::raw("  "),
                Span::styled("harbor", Style::default().fg(Color::Cyan).bold()),
            ]),
            Line::from(vec![
                Span::raw("  "),
                Span::styled("⬤", Style::default().fg(c9)),
                Span::raw(" "),
                Span::styled("⬤", Style::default().fg(c10)),
                Span::raw(" "),
                Span::styled("⬤", Style::default().fg(c11)),
            ]),
            Line::from(vec![
                Span::raw("    "),
                Span::styled("⬤", Style::default().fg(c12)),
            ]),
        ]
    };

    let header = Paragraph::new(logo_lines).style(Style::default()).alignment(Alignment::Left);
    frame.render_widget(header, area);
}
