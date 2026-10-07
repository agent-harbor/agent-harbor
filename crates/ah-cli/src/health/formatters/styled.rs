// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Styled formatter using ratatui widget rendering for TUI-like card output

use super::guidance::{get_kitty_configuration_guidance, get_zellij_version_guidance};
use crate::health::types::{
    AgentHealthStatus, BrowserProfilesHealth, FsSnapshotHealthStatus, ShellInfo,
    TerminalEnvironmentInfo,
};
use ah_tui::theme::Theme;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use std::collections::HashMap;
use std::io::{self, Write};

/// Styled formatter that renders health sections as themed ratatui cards
pub struct StyledFormatter<'a> {
    theme: &'a Theme,
    width: u16,
}

impl<'a> StyledFormatter<'a> {
    pub fn new(theme: &'a Theme, width: u16) -> Self {
        Self { theme, width }
    }

    /// Render the full health check report as styled cards
    #[allow(clippy::too_many_arguments)]
    pub fn render_full_report(
        &self,
        shell: Option<&ShellInfo>,
        environments: &[TerminalEnvironmentInfo],
        multiplexers: &HashMap<String, String>,
        agents: &[AgentHealthStatus],
        browser_profiles: Option<&BrowserProfilesHealth>,
        fs_snapshot: Option<&FsSnapshotHealthStatus>,
        with_credentials: bool,
    ) -> io::Result<()> {
        // Shell card
        let (title, lines) = self.shell_card(shell);
        self.render_card(&title, lines)?;

        // Terminal environment card
        let (title, lines) = self.terminal_card(environments);
        self.render_card(&title, lines)?;

        // Multiplexer card
        let (title, lines) = self.multiplexer_card(environments, multiplexers);
        self.render_card(&title, lines)?;

        // Agents card
        let (title, lines) = self.agents_card(agents, with_credentials);
        self.render_card(&title, lines)?;

        // Browser profiles card
        if let Some(bp_health) = browser_profiles {
            let (title, lines) = self.browser_profiles_card(bp_health);
            self.render_card(&title, lines)?;
        }

        // FS snapshot card
        if let Some(fs_status) = fs_snapshot {
            let (title, lines) = self.fs_snapshot_card(fs_status);
            self.render_card(&title, lines)?;
        }

        Ok(())
    }

    fn shell_card(&self, shell: Option<&ShellInfo>) -> (String, Vec<Line<'a>>) {
        let title = "Shell".to_string();
        let mut lines = Vec::new();

        if let Some(shell_info) = shell {
            lines.push(Line::from(vec![
                Span::styled("[ok] ", self.theme.success_style()),
                Span::styled("Current shell: ", self.theme.text_style()),
                Span::styled(shell_info.display(), self.theme.primary_style()),
            ]));
            lines.push(Line::from(vec![
                Span::styled("     Detected via: ", self.theme.muted_style()),
                Span::styled(shell_info.detected_via.clone(), self.theme.muted_style()),
            ]));
        } else {
            lines.push(Line::from(vec![Span::styled(
                " ?   Could not determine current shell",
                self.theme.warning_style(),
            )]));
        }

        (title, lines)
    }

    fn terminal_card(&self, environments: &[TerminalEnvironmentInfo]) -> (String, Vec<Line<'a>>) {
        let title = "Terminal Environment".to_string();
        let mut lines = Vec::new();

        if environments.is_empty() {
            lines.push(Line::from(vec![Span::styled(
                "[!!] No terminal environment detected",
                self.theme.error_style(),
            )]));
        } else {
            lines.push(Line::from(vec![Span::styled(
                "[ok] Detected environments (outermost to innermost):",
                self.theme.success_style(),
            )]));
            for (i, env) in environments.iter().enumerate() {
                let indent = "  ".repeat(i);
                lines.push(Line::from(vec![Span::styled(
                    format!("{}{}", indent, env.display()),
                    self.theme.text_style(),
                )]));
            }

            // Kitty guidance
            if environments.iter().any(|env| env.name.contains("Kitty")) {
                lines.push(Line::from(""));
                for guidance_line in get_kitty_configuration_guidance().lines() {
                    lines.push(Line::from(vec![Span::styled(
                        guidance_line.to_string(),
                        self.theme.muted_style(),
                    )]));
                }
            }

            // Zellij guidance
            if let Some(zellij_env) = environments.iter().find(|env| env.name.contains("Zellij")) {
                lines.push(Line::from(""));
                for guidance_line in
                    get_zellij_version_guidance(zellij_env.version.as_deref()).lines()
                {
                    lines.push(Line::from(vec![Span::styled(
                        guidance_line.to_string(),
                        self.theme.muted_style(),
                    )]));
                }
            }
        }

        (title, lines)
    }

    fn multiplexer_card(
        &self,
        environments: &[TerminalEnvironmentInfo],
        multiplexers: &HashMap<String, String>,
    ) -> (String, Vec<Line<'a>>) {
        let title = "Terminal Multiplexer Availability".to_string();
        let mut lines = Vec::new();

        let mut zellij_version_for_guidance: Option<String> = None;

        for (name, status) in multiplexers {
            let (base_status, version) = if let Some(colon_pos) = status.find(':') {
                (&status[..colon_pos], Some(&status[colon_pos + 1..]))
            } else {
                (status.as_str(), None)
            };

            // Capture zellij version for guidance
            if name == "zellij"
                && version.is_some()
                && !environments.iter().any(|env| env.name.contains("Zellij"))
            {
                zellij_version_for_guidance = version.map(|v| v.to_string());
            }

            let (marker, desc, style) = match base_status {
                "available" => {
                    let desc = if let Some(ver) = version {
                        format!("Available (v{})", ver)
                    } else {
                        "Available".to_string()
                    };
                    ("[ok] ", desc, self.theme.success_style())
                }
                "not_available" => (
                    "[!!] ",
                    "Not available".to_string(),
                    self.theme.error_style(),
                ),
                "failed_to_initialize" => (
                    "[!!] ",
                    "Failed to initialize".to_string(),
                    self.theme.error_style(),
                ),
                _ => (
                    " ?   ",
                    "Unknown status".to_string(),
                    self.theme.warning_style(),
                ),
            };
            lines.push(Line::from(vec![
                Span::styled(marker, style),
                Span::styled(format!("{}: ", name), self.theme.text_style()),
                Span::styled(desc, style),
            ]));
        }

        // Zellij guidance for installed-but-not-running case
        if let Some(version) = zellij_version_for_guidance {
            lines.push(Line::from(""));
            for guidance_line in get_zellij_version_guidance(Some(&version)).lines() {
                lines.push(Line::from(vec![Span::styled(
                    guidance_line.to_string(),
                    self.theme.muted_style(),
                )]));
            }
        }

        (title, lines)
    }

    fn agents_card(
        &self,
        agents: &[AgentHealthStatus],
        with_credentials: bool,
    ) -> (String, Vec<Line<'a>>) {
        let title = "Agent Health".to_string();
        let mut lines = Vec::new();

        for (idx, agent) in agents.iter().enumerate() {
            if idx > 0 {
                lines.push(Line::from(""));
            }

            lines.push(Line::from(vec![Span::styled(
                format!("{}:", agent.name),
                self.theme.primary_style(),
            )]));

            // Availability and version
            if agent.available {
                if let Some(version) = &agent.version {
                    lines.push(Line::from(vec![
                        Span::styled("  [ok] ", self.theme.success_style()),
                        Span::styled(
                            format!("Available (v{})", version),
                            self.theme.success_style(),
                        ),
                    ]));
                } else {
                    lines.push(Line::from(vec![
                        Span::styled("  [ok] ", self.theme.success_style()),
                        Span::styled("Available", self.theme.success_style()),
                    ]));
                }
            } else {
                if let Some(error) = &agent.error {
                    lines.push(Line::from(vec![
                        Span::styled("  [!!] ", self.theme.error_style()),
                        Span::styled(error.clone(), self.theme.error_style()),
                    ]));
                } else {
                    lines.push(Line::from(vec![
                        Span::styled("  [!!] ", self.theme.error_style()),
                        Span::styled("Not available", self.theme.error_style()),
                    ]));
                }
                continue;
            }

            // Authentication status
            if agent.authenticated {
                if let Some(auth_method) = &agent.auth_method {
                    lines.push(Line::from(vec![
                        Span::styled("  [ok] ", self.theme.success_style()),
                        Span::styled(
                            format!("Authenticated via {}", auth_method),
                            self.theme.success_style(),
                        ),
                    ]));
                } else {
                    lines.push(Line::from(vec![
                        Span::styled("  [ok] ", self.theme.success_style()),
                        Span::styled("Authenticated", self.theme.success_style()),
                    ]));
                }

                if let Some(auth_source) = &agent.auth_source {
                    if with_credentials {
                        lines.push(Line::from(vec![
                            Span::styled("  [ok] ", self.theme.success_style()),
                            Span::styled(
                                format!("Authentication source: {}", auth_source),
                                self.theme.success_style(),
                            ),
                        ]));
                    } else {
                        lines.push(Line::from(vec![
                            Span::styled("  [ok] ", self.theme.success_style()),
                            Span::styled(
                                "Auth source found (use --with-credentials to show)",
                                self.theme.muted_style(),
                            ),
                        ]));
                    }
                }
            } else {
                let mut spans = vec![
                    Span::styled("  [!!] ", self.theme.warning_style()),
                    Span::styled("Not authenticated", self.theme.warning_style()),
                ];
                if let Some(error) = &agent.error {
                    spans.push(Span::styled(
                        format!(" - {}", error),
                        self.theme.warning_style(),
                    ));
                }
                lines.push(Line::from(spans));
            }

            // Notes
            for note in &agent.notes {
                lines.push(Line::from(vec![
                    Span::styled("   >  ", self.theme.muted_style()),
                    Span::styled(note.clone(), self.theme.muted_style()),
                ]));
            }

            // Timeout
            if agent.timed_out {
                lines.push(Line::from(vec![
                    Span::styled("  [!!] ", self.theme.error_style()),
                    Span::styled("Status check timed out", self.theme.error_style()),
                ]));
            }
        }

        (title, lines)
    }

    fn browser_profiles_card(&self, health: &BrowserProfilesHealth) -> (String, Vec<Line<'a>>) {
        let title = "Browser Profiles".to_string();
        let mut lines = Vec::new();

        if let Some(error) = &health.error {
            lines.push(Line::from(vec![
                Span::styled("[!!] ", self.theme.error_style()),
                Span::styled(error.clone(), self.theme.error_style()),
            ]));
            return (title, lines);
        }

        lines.push(Line::from(vec![
            Span::styled("Base directory: ", self.theme.muted_style()),
            Span::styled(
                health.base_dir.display().to_string(),
                self.theme.text_style(),
            ),
        ]));

        if health.profiles.is_empty() {
            lines.push(Line::from(vec![Span::styled(
                "[!!] No browser profiles found",
                self.theme.error_style(),
            )]));
            lines.push(Line::from(vec![
                Span::styled("   >  ", self.theme.muted_style()),
                Span::styled(
                    "Create one with: ah browser-profiles create default",
                    self.theme.muted_style(),
                ),
            ]));
            return (title, lines);
        }

        for profile in &health.profiles {
            lines.push(Line::from(""));
            lines.push(Line::from(vec![Span::styled(
                format!("Profile: {}", profile.name),
                self.theme.primary_style(),
            )]));

            if let Some(error) = &profile.error {
                lines.push(Line::from(vec![
                    Span::styled("  [!!] ", self.theme.error_style()),
                    Span::styled(format!("Error: {}", error), self.theme.error_style()),
                ]));
                continue;
            }

            if profile.services.is_empty() {
                lines.push(Line::from(vec![Span::styled(
                    "  (no login expectations configured)",
                    self.theme.muted_style(),
                )]));
                continue;
            }

            for svc in &profile.services {
                use crate::health::cookie_check::CookieVerification;

                let (icon, style, detail) = match &svc.cookie_status {
                    CookieVerification::Verified => {
                        let user_info =
                            svc.username.as_ref().map(|u| format!(" ({u})")).unwrap_or_default();
                        ("[ok]", self.theme.success_style(), user_info)
                    }
                    CookieVerification::NoSessionCookies => (
                        "[!!]",
                        self.theme.warning_style(),
                        " — no session cookies, login needed".to_string(),
                    ),
                    CookieVerification::NoCookieDb => (
                        "[!!]",
                        self.theme.warning_style(),
                        " — profile not yet used".to_string(),
                    ),
                    CookieVerification::CookieDbError(msg) => {
                        ("[!!]", self.theme.warning_style(), format!(" — {msg}"))
                    }
                };

                lines.push(Line::from(vec![
                    Span::styled(format!("  {icon} "), style),
                    Span::styled(format!("{}{}", svc.service, detail), style),
                ]));
            }
        }

        (title, lines)
    }

    fn fs_snapshot_card(&self, status: &FsSnapshotHealthStatus) -> (String, Vec<Line<'a>>) {
        let title = "Filesystem Snapshot Provider".to_string();
        let mut lines = Vec::new();

        // Path
        lines.push(Line::from(vec![
            Span::styled("Path: ", self.theme.muted_style()),
            Span::styled(status.path.clone(), self.theme.text_style()),
        ]));

        // Error
        if let Some(error) = &status.error {
            lines.push(Line::from(vec![
                Span::styled("[!!] ", self.theme.error_style()),
                Span::styled(
                    format!("Detection failed: {}", error),
                    self.theme.error_style(),
                ),
            ]));
            self.push_other_providers(status, &mut lines);
            return (title, lines);
        }

        // Provider status
        let (marker, style) = if status.healthy && status.score > 0 {
            ("[ok] ", self.theme.success_style())
        } else if status.healthy {
            ("[!!] ", self.theme.warning_style())
        } else {
            ("[!!] ", self.theme.error_style())
        };

        lines.push(Line::from(vec![
            Span::styled(marker, style),
            Span::styled(
                format!("Provider: {} (score: {})", status.provider, status.score),
                style,
            ),
        ]));

        // Filesystem type and mount point
        if let Some(fs_type) = &status.filesystem_type {
            lines.push(Line::from(vec![
                Span::styled("  Filesystem type: ", self.theme.muted_style()),
                Span::styled(fs_type.clone(), self.theme.text_style()),
            ]));
        }
        if let Some(mount_point) = &status.mount_point {
            lines.push(Line::from(vec![
                Span::styled("  Mount point: ", self.theme.muted_style()),
                Span::styled(mount_point.clone(), self.theme.text_style()),
            ]));
        }

        // CoW overlay support
        let (cow_marker, cow_style) = if status.supports_cow_overlay {
            ("[ok] ", self.theme.success_style())
        } else {
            ("[!!] ", self.theme.error_style())
        };
        lines.push(Line::from(vec![
            Span::styled("  ", self.theme.text_style()),
            Span::styled(cow_marker, cow_style),
            Span::styled(
                format!(
                    "CoW overlay support: {}",
                    if status.supports_cow_overlay {
                        "yes"
                    } else {
                        "no"
                    }
                ),
                cow_style,
            ),
        ]));

        // Detection notes
        if !status.detection_notes.is_empty() {
            lines.push(Line::from(vec![Span::styled(
                "  Notes:",
                self.theme.muted_style(),
            )]));
            for note in &status.detection_notes {
                lines.push(Line::from(vec![Span::styled(
                    format!("    - {}", note),
                    self.theme.muted_style(),
                )]));
            }
        }

        // Provider data
        if !status.provider_data.is_empty() {
            lines.push(Line::from(vec![Span::styled(
                "  Provider details:",
                self.theme.muted_style(),
            )]));
            let mut keys: Vec<&String> = status.provider_data.keys().collect();
            keys.sort();
            for key in keys {
                if let Some(value) = status.provider_data.get(key) {
                    let label = key.replace('_', " ");
                    lines.push(Line::from(vec![
                        Span::styled(format!("    {}: ", label), self.theme.muted_style()),
                        Span::styled(value.clone(), self.theme.text_style()),
                    ]));
                }
            }
        }

        self.push_other_providers(status, &mut lines);
        (title, lines)
    }

    /// Append the providers that were probed but not selected, with the notes
    /// that explain why (e.g. ZFS found but its snapshots daemon unreachable).
    fn push_other_providers(&self, status: &FsSnapshotHealthStatus, lines: &mut Vec<Line<'a>>) {
        if status.other_providers.is_empty() {
            return;
        }
        lines.push(Line::from(vec![Span::styled(
            "  Also probed:",
            self.theme.muted_style(),
        )]));
        for other in &status.other_providers {
            let style = if other.score > 0 {
                self.theme.text_style()
            } else {
                self.theme.warning_style()
            };
            lines.push(Line::from(vec![Span::styled(
                format!(
                    "    {} (score: {}, CoW overlay: {})",
                    other.provider,
                    other.score,
                    if other.supports_cow_overlay {
                        "yes"
                    } else {
                        "no"
                    }
                ),
                style,
            )]));
            for note in &other.notes {
                lines.push(Line::from(vec![Span::styled(
                    format!("      - {}", note),
                    self.theme.muted_style(),
                )]));
            }
        }
    }

    /// Render a single card: use ratatui widgets to lay out into a Buffer,
    /// then convert the buffer to ANSI-styled text output.
    fn render_card(&self, title: &str, lines: Vec<Line<'_>>) -> io::Result<()> {
        let content_height = lines.len() as u16;
        // 2 border rows + 2 padding rows = 4 extra rows
        let card_height = content_height + 4;

        // Use card_block but override border color: the theme's border color
        // (Rgb(42,42,42)) is designed for contrast against the theme's dark bg,
        // but for inline CLI output we skip bg, so use the brighter muted color.
        let block =
            self.theme.card_block(title).border_style(Style::default().fg(self.theme.muted));
        let paragraph = Paragraph::new(lines).block(block);

        let area = Rect::new(0, 0, self.width, card_height);
        let mut buf = Buffer::empty(area);
        paragraph.render(area, &mut buf);

        let mut stdout = io::stdout().lock();
        buffer_to_ansi(&buf, area, &mut stdout)?;

        // Gap between cards
        writeln!(stdout)?;
        stdout.flush()?;

        Ok(())
    }
}

/// Convert a ratatui Buffer to ANSI-styled text written to the given writer.
///
/// Background colors are intentionally skipped: in a full-screen TUI the theme bg
/// fills every cell, but for inline CLI output the terminal's native background
/// should show through uniformly (otherwise emoji width mismatches and line-end
/// resets create a patchy appearance).
fn buffer_to_ansi(buf: &Buffer, area: Rect, w: &mut impl Write) -> io::Result<()> {
    for y in area.y..area.y + area.height {
        let mut prev_fg = Color::Reset;
        let mut prev_mods = Modifier::empty();

        let mut x = area.x;
        while x < area.x + area.width {
            let cell = &buf[(x, y)];

            // Skip continuation cells (wide chars set following cells to "")
            let symbol = cell.symbol();
            if symbol.is_empty() {
                x += 1;
                continue;
            }

            // Emit style changes only when needed (fg + modifiers, no bg)
            if cell.fg != prev_fg || cell.modifier != prev_mods {
                write!(w, "\x1b[0m")?;

                if cell.fg != Color::Reset {
                    write!(w, "{}", ansi_fg(cell.fg))?;
                }
                if cell.modifier.contains(Modifier::BOLD) {
                    write!(w, "\x1b[1m")?;
                }
                if cell.modifier.contains(Modifier::DIM) {
                    write!(w, "\x1b[2m")?;
                }
                if cell.modifier.contains(Modifier::ITALIC) {
                    write!(w, "\x1b[3m")?;
                }
                if cell.modifier.contains(Modifier::UNDERLINED) {
                    write!(w, "\x1b[4m")?;
                }
                if cell.modifier.contains(Modifier::REVERSED) {
                    write!(w, "\x1b[7m")?;
                }
                if cell.modifier.contains(Modifier::CROSSED_OUT) {
                    write!(w, "\x1b[9m")?;
                }

                prev_fg = cell.fg;
                prev_mods = cell.modifier;
            }

            write!(w, "{}", symbol)?;
            x += 1;
        }

        // Reset at end of line
        writeln!(w, "\x1b[0m")?;
    }

    Ok(())
}

/// Convert a ratatui Color to an ANSI foreground escape sequence.
fn ansi_fg(color: Color) -> String {
    match color {
        Color::Reset => "\x1b[39m".into(),
        Color::Black => "\x1b[30m".into(),
        Color::Red => "\x1b[31m".into(),
        Color::Green => "\x1b[32m".into(),
        Color::Yellow => "\x1b[33m".into(),
        Color::Blue => "\x1b[34m".into(),
        Color::Magenta => "\x1b[35m".into(),
        Color::Cyan => "\x1b[36m".into(),
        Color::Gray => "\x1b[37m".into(),
        Color::DarkGray => "\x1b[90m".into(),
        Color::LightRed => "\x1b[91m".into(),
        Color::LightGreen => "\x1b[92m".into(),
        Color::LightYellow => "\x1b[93m".into(),
        Color::LightBlue => "\x1b[94m".into(),
        Color::LightMagenta => "\x1b[95m".into(),
        Color::LightCyan => "\x1b[96m".into(),
        Color::White => "\x1b[97m".into(),
        Color::Rgb(r, g, b) => format!("\x1b[38;2;{r};{g};{b}m"),
        Color::Indexed(i) => format!("\x1b[38;5;{i}m"),
    }
}
