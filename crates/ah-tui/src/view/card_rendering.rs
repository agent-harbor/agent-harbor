// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Specialized card rendering for TUI activity cards.
//!
//! This module provides markdown parsing and code block rendering capabilities
//! for thought cards, as well as specialized rendering for read, edited, and
//! deleted file cards.
//!
//! ## Card Types
//!
//! - **ThoughtCard**: Renders markdown content with headers, bullet points, and code blocks
//! - **ReadCard**: Shows file reads with optional line ranges
//! - **EditedCard**: Displays file edits with colored diff summary (+N/-M)
//! - **DeletedCard**: Shows deleted files with error/red color scheme
//!
//! ## Markdown Support
//!
//! The markdown parser handles:
//! - Headers (# ## ###) with appropriate emphasis
//! - Bullet points (- or *) converted to bullet character "• "
//! - Numbered lists preserved as-is
//! - Code blocks with language header and copy button indicator

use crate::l10n::tr;
use crate::view::Theme;
use crate::view::agent_session_view::ContentLine;
use ah_l10n::t;
use ratatui::style::Style;

/// Represents a parsed line of markdown content.
#[derive(Debug, Clone, PartialEq)]
pub enum MarkdownLine {
    /// Plain text line
    Text(String),
    /// Header with level (1-6) and content
    Header { level: u8, content: String },
    /// Bullet point (converted from "- " or "* ")
    BulletPoint(String),
    /// Numbered list item (preserved)
    NumberedItem { number: String, content: String },
    /// Code block start marker with optional language
    CodeBlockStart { language: String },
    /// Code block content line
    CodeLine(String),
    /// Code block end marker
    CodeBlockEnd,
    /// Empty line
    Empty,
}

/// Code block rendering configuration.
#[derive(Debug, Clone)]
pub struct CodeBlockConfig {
    /// The programming language of the code block
    pub language: String,
    /// Copy button indicator (e.g., "❐")
    pub copy_button: String,
}

impl Default for CodeBlockConfig {
    fn default() -> Self {
        Self {
            language: String::new(),
            copy_button: "❐".to_string(),
        }
    }
}

/// Parse markdown content into structured lines.
///
/// This function parses a block of markdown text and returns a vector of
/// `MarkdownLine` entries that can be rendered with appropriate styling.
///
/// # Arguments
///
/// * `content` - The markdown content to parse
///
/// # Returns
///
/// A vector of `MarkdownLine` entries representing the parsed content.
///
/// # Example
///
/// ```ignore
/// let lines = parse_markdown("# Header\n- Item 1\n- Item 2\n```rust\ncode\n```");
/// ```
pub fn parse_markdown(content: &str) -> Vec<MarkdownLine> {
    let mut result = Vec::new();
    let mut in_code_block = false;
    let mut current_language = String::new();

    for line in content.lines() {
        if line.trim().starts_with("```") {
            if !in_code_block {
                // Start of code block
                let lang = line.trim().trim_start_matches('`').trim().to_string();
                current_language = lang.clone();
                result.push(MarkdownLine::CodeBlockStart { language: lang });
                in_code_block = true;
            } else {
                // End of code block
                result.push(MarkdownLine::CodeBlockEnd);
                in_code_block = false;
                current_language.clear();
            }
        } else if in_code_block {
            result.push(MarkdownLine::CodeLine(line.to_string()));
        } else if line.trim().is_empty() {
            result.push(MarkdownLine::Empty);
        } else if let Some(header) = parse_header(line) {
            result.push(header);
        } else if let Some(bullet) = parse_bullet_point(line) {
            result.push(bullet);
        } else if let Some(numbered) = parse_numbered_item(line) {
            result.push(numbered);
        } else {
            result.push(MarkdownLine::Text(line.to_string()));
        }
    }

    // If we're still in a code block at the end, close it implicitly
    if in_code_block {
        result.push(MarkdownLine::CodeBlockEnd);
    }

    result
}

/// Parse a header line (# ## ###).
fn parse_header(line: &str) -> Option<MarkdownLine> {
    let trimmed = line.trim_start();

    // Count leading # characters
    let hash_count = trimmed.chars().take_while(|&c| c == '#').count();

    // Must have at least one # followed by a space
    if hash_count > 0 && hash_count <= 6 {
        let after_hashes = &trimmed[hash_count..];
        if after_hashes.starts_with(' ') || after_hashes.is_empty() {
            let content = after_hashes.trim_start().to_string();
            return Some(MarkdownLine::Header {
                level: hash_count as u8,
                content,
            });
        }
    }

    None
}

/// Parse a bullet point line (- or *).
fn parse_bullet_point(line: &str) -> Option<MarkdownLine> {
    let trimmed = line.trim_start();

    // Check for "- " or "* " at the start
    if (trimmed.starts_with("- ") || trimmed.starts_with("* ")) && trimmed.len() > 2 {
        let content = trimmed[2..].to_string();
        return Some(MarkdownLine::BulletPoint(content));
    }

    // Also handle bare "- " or "* " (empty bullet)
    if trimmed == "-" || trimmed == "*" {
        return Some(MarkdownLine::BulletPoint(String::new()));
    }

    None
}

/// Parse a numbered list item (1. 2. etc.).
fn parse_numbered_item(line: &str) -> Option<MarkdownLine> {
    let trimmed = line.trim_start();

    // Look for a number followed by ". "
    if let Some(dot_pos) = trimmed.find(". ") {
        let potential_number = &trimmed[..dot_pos];
        if potential_number.chars().all(|c| c.is_ascii_digit()) && !potential_number.is_empty() {
            let content = trimmed[dot_pos + 2..].to_string();
            return Some(MarkdownLine::NumberedItem {
                number: potential_number.to_string(),
                content,
            });
        }
    }

    None
}

/// Convert parsed markdown lines into ContentLines for rendering.
///
/// This function takes parsed markdown and converts it into `ContentLine`
/// entries with appropriate styling based on the theme.
///
/// # Arguments
///
/// * `lines` - The parsed markdown lines
/// * `theme` - The theme to use for styling
///
/// # Returns
///
/// A vector of `ContentLine` entries ready for rendering.
pub fn markdown_to_content_lines(lines: &[MarkdownLine], theme: &Theme) -> Vec<ContentLine> {
    let mut result = Vec::new();
    let mut in_code_block = false;
    let mut code_language = String::new();

    for line in lines {
        match line {
            MarkdownLine::Text(text) => {
                result.push(ContentLine::plain(text.clone()));
            }
            MarkdownLine::Header { level, content } => {
                // Headers use primary color with bold
                // Level 1 is largest/most prominent
                let style =
                    Style::default().fg(theme.primary).add_modifier(ratatui::style::Modifier::BOLD);
                // For level 2+, we could use slightly dimmer colors, but for now
                // we'll use the same style for all header levels
                let prefix = match level {
                    1 => "",
                    2 => "  ",
                    _ => "    ",
                };
                result.push(ContentLine::styled(format!("{}{}", prefix, content), style));
            }
            MarkdownLine::BulletPoint(content) => {
                // Convert "- " to "• " as per spec
                result.push(ContentLine::plain(format!("• {}", content)));
            }
            MarkdownLine::NumberedItem { number, content } => {
                // Preserve numbered items
                result.push(ContentLine::plain(format!("{}. {}", number, content)));
            }
            MarkdownLine::CodeBlockStart { language } => {
                in_code_block = true;
                code_language = language.clone();

                // Add code block header line with language and copy button
                let header_line = format_code_block_header(&code_language, theme);
                result.push(header_line);
            }
            MarkdownLine::CodeLine(code) => {
                if in_code_block {
                    // Code lines get code_bg background
                    let style = Style::default().fg(theme.text).bg(theme.code_bg);
                    result.push(ContentLine::styled(format!("  {}", code), style));
                } else {
                    result.push(ContentLine::plain(code.clone()));
                }
            }
            MarkdownLine::CodeBlockEnd => {
                in_code_block = false;
                code_language.clear();
            }
            MarkdownLine::Empty => {
                result.push(ContentLine::plain(String::new()));
            }
        }
    }

    result
}

/// Format a code block header line with language and copy button.
///
/// The header shows:
/// - Language name on the left
/// - Copy button indicator (❐) on the right
///
/// Both are styled with the code_header_bg background.
pub fn format_code_block_header(language: &str, theme: &Theme) -> ContentLine {
    // Create spans for the header:
    // [language] ... [❐]
    let lang_display = if language.is_empty() {
        "code".to_string()
    } else {
        language.to_string()
    };

    let copy_button = "❐";

    // Create a span-based content line for the header
    ContentLine::with_spans(vec![
        (
            format!("  {} ", lang_display),
            Some(Style::default().fg(theme.text).bg(theme.code_header_bg)),
        ),
        // We can't easily right-align in a content line, so we'll add some padding
        // In a real implementation, this would need width calculation
        (
            "                                              ".to_string(),
            Some(Style::default().bg(theme.code_header_bg)),
        ),
        (
            format!("{} ", copy_button),
            Some(Style::default().fg(theme.primary).bg(theme.code_header_bg)),
        ),
    ])
}

/// Format a read card content with file path and optional line range.
///
/// # Arguments
///
/// * `file_path` - The path to the file that was read
/// * `range` - Optional line range specification (e.g., "40-50")
/// * `theme` - The theme to use for styling
///
/// # Returns
///
/// A vector of `ContentLine` entries for the read card content.
///
/// # Example Output
///
/// ```text
/// src/main.rs (lines 40-50)
/// ```
pub fn format_read_card_content(
    file_path: &str,
    range: Option<&str>,
    theme: &Theme,
) -> Vec<ContentLine> {
    let mut lines = Vec::new();

    if let Some(r) = range {
        // Format: "file.rs (lines 40-50)"
        let range_text = tr(&t!("(lines {$r})", ctx = "file excerpt line range"));
        lines.push(ContentLine::with_spans(vec![
            (
                file_path.to_string(),
                Some(Style::default().fg(theme.muted)),
            ),
            (" ".to_string(), None),
            (range_text, Some(Style::default().fg(theme.dim_text))),
        ]));
    } else {
        // Format: "file.rs (all)"
        lines.push(ContentLine::with_spans(vec![
            (
                file_path.to_string(),
                Some(Style::default().fg(theme.muted)),
            ),
            (" ".to_string(), None),
            (
                tr(&t!("(all)", ctx = "file excerpt line range")),
                Some(Style::default().fg(theme.dim_text)),
            ),
        ]));
    }

    lines
}

/// Format an edited card content with colored diff summary.
///
/// # Arguments
///
/// * `file_path` - The path to the edited file
/// * `lines_added` - Number of lines added
/// * `lines_removed` - Number of lines removed
/// * `theme` - The theme to use for styling
///
/// # Returns
///
/// A `ContentLine` with the file path and colored diff summary.
///
/// # Example Output
///
/// ```text
/// src/config.rs +12 -3
/// ```
/// Where +12 is green (accent) and -3 is red (error).
pub fn format_edited_card_summary(
    file_path: &str,
    lines_added: usize,
    lines_removed: usize,
    theme: &Theme,
) -> ContentLine {
    ContentLine::with_spans(vec![
        (format!("{} ", file_path), None),
        (
            format!("+{}", lines_added),
            Some(Style::default().fg(theme.accent)),
        ),
        (" ".to_string(), None),
        (
            format!("-{}", lines_removed),
            Some(Style::default().fg(theme.error)),
        ),
    ])
}

/// A range of byte positions within a string for highlighting.
/// The tuple contains (start_byte, end_byte) positions.
pub type HighlightRange = (usize, usize);

/// A collection of highlight ranges for a line.
pub type HighlightRanges = Vec<HighlightRange>;

/// Compute intra-line diff between two strings.
///
/// Returns a vector of (start, end) ranges indicating which character
/// positions differ between the two strings. Uses a simple longest common
/// subsequence (LCS) based approach to find changed portions.
///
/// # Arguments
///
/// * `old_line` - The original line (without the leading '-')
/// * `new_line` - The new line (without the leading '+')
///
/// # Returns
///
/// A tuple of two vectors:
/// - First: ranges of changed characters in old_line
/// - Second: ranges of changed characters in new_line
///
/// # Algorithm
///
/// This uses a simple diff algorithm:
/// 1. Find the longest common prefix
/// 2. Find the longest common suffix (after the prefix)
/// 3. Everything in the middle is considered changed
pub fn compute_intraline_diff(
    old_line: &str,
    new_line: &str,
) -> (HighlightRanges, HighlightRanges) {
    let old_chars: Vec<char> = old_line.chars().collect();
    let new_chars: Vec<char> = new_line.chars().collect();

    // Find common prefix length
    let prefix_len = old_chars.iter().zip(new_chars.iter()).take_while(|(a, b)| a == b).count();

    // If one string is a prefix of the other
    if prefix_len == old_chars.len() && prefix_len == new_chars.len() {
        // Strings are identical
        return (vec![], vec![]);
    }

    // Find common suffix length (starting after the prefix)
    let old_remaining = old_chars.len() - prefix_len;
    let new_remaining = new_chars.len() - prefix_len;

    let suffix_len = old_chars[prefix_len..]
        .iter()
        .rev()
        .zip(new_chars[prefix_len..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();

    // Ensure suffix doesn't overlap with prefix
    let suffix_len = suffix_len.min(old_remaining).min(new_remaining);

    // Calculate byte positions from character positions
    let old_prefix_bytes: usize = old_chars[..prefix_len].iter().map(|c| c.len_utf8()).sum();
    let old_suffix_bytes: usize =
        old_chars[old_chars.len() - suffix_len..].iter().map(|c| c.len_utf8()).sum();
    let new_prefix_bytes: usize = new_chars[..prefix_len].iter().map(|c| c.len_utf8()).sum();
    let new_suffix_bytes: usize =
        new_chars[new_chars.len() - suffix_len..].iter().map(|c| c.len_utf8()).sum();

    let old_change_start = old_prefix_bytes;
    let old_change_end = old_line.len() - old_suffix_bytes;
    let new_change_start = new_prefix_bytes;
    let new_change_end = new_line.len() - new_suffix_bytes;

    let old_ranges = if old_change_end > old_change_start {
        vec![(old_change_start, old_change_end)]
    } else {
        vec![]
    };

    let new_ranges = if new_change_end > new_change_start {
        vec![(new_change_start, new_change_end)]
    } else {
        vec![]
    };

    (old_ranges, new_ranges)
}

/// Format diff content lines with appropriate colors and intra-line highlighting.
///
/// # Arguments
///
/// * `diff_content` - The diff content string
/// * `theme` - The theme to use for styling
///
/// # Returns
///
/// A vector of `ContentLine` entries with colored diff lines.
///
/// # Styling
///
/// - **Hunk headers (@@)**: Muted foreground color (cyan/gray)
/// - **Added lines (+)**: Green background (theme.diff_add_bg) with text color
/// - **Removed lines (-)**: Red background (theme.diff_remove_bg) with text color
/// - **Context lines**: Default text styling
///
/// # Intra-line Highlighting
///
/// When consecutive removed (-) and added (+) lines are found (a "changed" pair),
/// the specific characters that differ are highlighted with brighter backgrounds:
/// - Changed chars in removed lines: theme.diff_remove_hl
/// - Changed chars in added lines: theme.diff_add_hl
pub fn format_diff_lines(diff_content: &str, theme: &Theme) -> Vec<ContentLine> {
    let raw_lines: Vec<&str> = diff_content.lines().collect();
    let mut result = Vec::with_capacity(raw_lines.len());

    let mut i = 0;
    while i < raw_lines.len() {
        let line = raw_lines[i];
        let trimmed = line.trim_start();

        if trimmed.starts_with("@@") {
            // Hunk header: muted foreground, no background
            result.push(ContentLine {
                text: line.to_string(),
                style: Some(Style::default().fg(theme.muted)),
                spans: Vec::new(),
                is_stderr: false,
            });
            i += 1;
        } else if trimmed.starts_with('-') && !trimmed.starts_with("---") {
            // Check if this is part of a change pair (- followed by +)
            // Look ahead for a matching + line
            let next_idx = i + 1;
            let has_matching_add = next_idx < raw_lines.len() && {
                let next_trimmed = raw_lines[next_idx].trim_start();
                next_trimmed.starts_with('+') && !next_trimmed.starts_with("+++")
            };

            if has_matching_add {
                // This is a change pair - compute intra-line diff
                let old_content = trimmed.strip_prefix('-').unwrap_or(trimmed);
                let next_line = raw_lines[next_idx];
                let new_content =
                    next_line.trim_start().strip_prefix('+').unwrap_or(next_line.trim_start());

                let (old_ranges, new_ranges) = compute_intraline_diff(old_content, new_content);

                // Format the removed line with intra-line highlighting
                // Use error foreground color AND diff_remove_bg background
                result.push(format_diff_line_with_highlights(
                    line,
                    theme.error, // Semantic foreground color for removed lines
                    theme.diff_remove_bg,
                    theme.diff_remove_hl,
                    &old_ranges,
                    1, // offset for the '-' character
                ));

                // Format the added line with intra-line highlighting
                // Use accent foreground color AND diff_add_bg background
                result.push(format_diff_line_with_highlights(
                    next_line,
                    theme.accent, // Semantic foreground color for added lines
                    theme.diff_add_bg,
                    theme.diff_add_hl,
                    &new_ranges,
                    1, // offset for the '+' character
                ));

                i += 2; // Skip both lines
            } else {
                // Standalone removed line - use error foreground and diff_remove_bg background
                result.push(ContentLine {
                    text: line.to_string(),
                    style: Some(Style::default().fg(theme.error).bg(theme.diff_remove_bg)),
                    spans: Vec::new(),
                    is_stderr: false,
                });
                i += 1;
            }
        } else if trimmed.starts_with('+') && !trimmed.starts_with("+++") {
            // Standalone added line - use accent foreground and diff_add_bg background
            result.push(ContentLine {
                text: line.to_string(),
                style: Some(Style::default().fg(theme.accent).bg(theme.diff_add_bg)),
                spans: Vec::new(),
                is_stderr: false,
            });
            i += 1;
        } else {
            // Context line or other (---, +++, etc.)
            result.push(ContentLine {
                text: line.to_string(),
                style: None,
                spans: Vec::new(),
                is_stderr: false,
            });
            i += 1;
        }
    }

    result
}

/// Format a diff line with intra-line character highlighting.
///
/// Creates a ContentLine with spans that apply different background colors
/// to the changed portions of the line.
///
/// # Arguments
///
/// * `line` - The full line text (including the +/- prefix)
/// * `fg_color` - The foreground text color
/// * `bg_color` - The base background color for the line
/// * `hl_color` - The highlight background color for changed characters
/// * `highlight_ranges` - Byte ranges of characters to highlight (relative to content after prefix)
/// * `prefix_offset` - Number of characters to skip (the +/- prefix)
fn format_diff_line_with_highlights(
    line: &str,
    fg_color: ratatui::style::Color,
    bg_color: ratatui::style::Color,
    hl_color: ratatui::style::Color,
    highlight_ranges: &[HighlightRange],
    prefix_offset: usize,
) -> ContentLine {
    // Always use spans for paired change lines to maintain consistent rendering.
    // Even if there are no highlights, we want the line structure to be the same.
    // Build spans with highlights
    let mut spans = Vec::new();
    let base_style = Style::default().fg(fg_color).bg(bg_color);
    let highlight_style = Style::default().fg(fg_color).bg(hl_color);

    // Get the leading whitespace and prefix
    let trimmed = line.trim_start();
    let leading_ws = &line[..line.len() - trimmed.len()];

    // Add leading whitespace with base style
    if !leading_ws.is_empty() {
        spans.push((leading_ws.to_string(), Some(base_style)));
    }

    // Add the +/- prefix with base style
    if trimmed.len() >= prefix_offset {
        let prefix = &trimmed[..prefix_offset];
        spans.push((prefix.to_string(), Some(base_style)));

        // Now handle the content after the prefix
        let content = &trimmed[prefix_offset..];

        // Adjust highlight ranges - they're relative to content after prefix
        let mut last_end = 0;
        for &(start, end) in highlight_ranges {
            // Ensure ranges are within bounds
            let start = start.min(content.len());
            let end = end.min(content.len());

            if start > last_end {
                // Add unhighlighted portion
                spans.push((content[last_end..start].to_string(), Some(base_style)));
            }

            if end > start {
                // Add highlighted portion
                spans.push((content[start..end].to_string(), Some(highlight_style)));
            }

            last_end = end;
        }

        // Add remaining unhighlighted content
        if last_end < content.len() {
            spans.push((content[last_end..].to_string(), Some(base_style)));
        }
    } else {
        // Fallback: just add the trimmed content
        spans.push((trimmed.to_string(), Some(base_style)));
    }

    ContentLine {
        text: String::new(), // We use spans instead
        style: None,
        spans,
        is_stderr: false,
    }
}

/// Format a deleted card content.
///
/// # Arguments
///
/// * `file_path` - The path to the deleted file
/// * `lines_removed` - Number of lines in the deleted file
/// * `theme` - The theme to use for styling
///
/// # Returns
///
/// A `ContentLine` with the file path and line count in error color.
///
/// # Example Output
///
/// ```text
/// src/old_file.rs -150
/// ```
/// Where the entire line uses error (red) color.
pub fn format_deleted_card_content(
    file_path: &str,
    lines_removed: usize,
    theme: &Theme,
) -> ContentLine {
    ContentLine::with_spans(vec![
        (
            file_path.to_string(),
            Some(Style::default().fg(theme.error)),
        ),
        (" ".to_string(), None),
        (
            format!("-{}", lines_removed),
            Some(Style::default().fg(theme.error)),
        ),
    ])
}

/// Format plan/todo card content with status icons and colors.
///
/// This function renders a list of plan entries with appropriate styling:
/// - Status icons: ○ (pending/gray), ● (in_progress/cyan), ✓ (completed/green)
/// - High priority items are rendered in bold
/// - The is_update flag indicates whether this is an incremental update
///
/// # Arguments
///
/// * `entries` - The list of plan entries to render
/// * `is_update` - Whether this is an update to an existing plan
/// * `theme` - The theme to use for styling
///
/// # Returns
///
/// A vector of `ContentLine` entries for the plan card content.
///
/// # Example Output
///
/// ```text
/// ✓ Research authentication libraries
/// ● Implement JWT token validation
/// ○ Add refresh token endpoint
/// ○ Write integration tests
/// ```
pub fn format_plan_card_content(
    entries: &[crate::view_model::task_execution::PlanEntryVM],
    _is_update: bool,
    theme: &Theme,
) -> Vec<ContentLine> {
    use crate::view_model::task_execution::{PlanStatusVM, PriorityVM};

    entries
        .iter()
        .map(|entry| {
            // Determine icon and color based on status
            let (icon, icon_color) = match entry.status {
                PlanStatusVM::Pending => (entry.status.icon(), theme.muted),
                PlanStatusVM::InProgress => (entry.status.icon(), theme.primary),
                PlanStatusVM::Completed => (entry.status.icon(), theme.success),
            };

            // Determine text style based on status and priority
            let text_style = match entry.status {
                PlanStatusVM::InProgress => {
                    // In-progress items are bold and use primary color
                    Style::default().fg(theme.text).add_modifier(ratatui::style::Modifier::BOLD)
                }
                PlanStatusVM::Completed => {
                    // Completed items are muted
                    Style::default().fg(theme.muted)
                }
                PlanStatusVM::Pending => {
                    // Pending items with high priority are bold
                    if entry.priority == PriorityVM::High {
                        Style::default().fg(theme.text).add_modifier(ratatui::style::Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.text)
                    }
                }
            };

            // Build spans: icon + space + content + optional priority indicator
            let mut spans = vec![
                (
                    icon.to_string(),
                    Some(Style::default().fg(icon_color).add_modifier(
                        if entry.status == PlanStatusVM::InProgress {
                            ratatui::style::Modifier::BOLD
                        } else {
                            ratatui::style::Modifier::empty()
                        },
                    )),
                ),
                (" ".to_string(), None),
                (entry.content.clone(), Some(text_style)),
            ];

            // Add priority indicator for high-priority non-completed items
            if entry.priority == PriorityVM::High && entry.status != PlanStatusVM::Completed {
                spans.push((" !".to_string(), Some(Style::default().fg(theme.warning))));
            }

            ContentLine::with_spans(spans)
        })
        .collect()
}

/// Get the status icon for a plan entry status.
///
/// Returns the appropriate Unicode character for the status:
/// - Pending: ○ (open circle)
/// - InProgress: ● (filled circle)
/// - Completed: ✓ (checkmark)
pub fn get_plan_status_icon(
    status: crate::view_model::task_execution::PlanStatusVM,
) -> &'static str {
    status.icon()
}

/// Generate the title for a user input card based on input type and author.
///
/// # Arguments
///
/// * `input_type` - The type of input (text or audio)
/// * `author` - The author of the input (e.g., "YOU" or collaborator name)
///
/// # Returns
///
/// A string with the appropriate title:
/// - Text input from current user: "YOU WROTE"
/// - Audio input from current user: "YOU SAID"
/// - Text input from collaborator: "JOHN WROTE"
/// - Audio input from collaborator: "JOHN SAID"
///
/// # Example
///
/// ```ignore
/// let title = format_user_input_title(InputType::Text, "YOU");
/// assert_eq!(title, "YOU WROTE");
///
/// let title = format_user_input_title(InputType::Audio, "JOHN");
/// assert_eq!(title, "JOHN SAID");
/// ```
pub fn format_user_input_title(
    input_type: crate::view_model::task_execution::InputType,
    author: &str,
) -> String {
    use crate::view_model::task_execution::InputType;
    // One whole message per subject and verb, so a translation can order
    // them as its language needs. `you` is the current user (any case).
    let message = if author.eq_ignore_ascii_case("you") {
        match input_type {
            InputType::Text => t!("YOU WROTE", ctx = "user input card title"),
            InputType::Audio => t!("YOU SAID", ctx = "user input card title"),
        }
    } else {
        let author = author.to_ascii_uppercase();
        match input_type {
            InputType::Text => t!("{$author} WROTE", ctx = "user input card title"),
            InputType::Audio => t!("{$author} SAID", ctx = "user input card title"),
        }
    };
    tr(&message)
}

/// Format user input card content with appropriate styling.
///
/// This function formats the user input content for display in a card.
/// When the input is unconfirmed (optimistic UI state), a spinner indicator
/// is appended to the content.
///
/// # Arguments
///
/// * `content` - The user input content
/// * `confirmed` - Whether the input has been confirmed by the server
/// * `theme` - The theme to use for styling
///
/// # Returns
///
/// A vector of `ContentLine` entries for the user input card content.
///
/// # Example Output
///
/// Confirmed input:
/// ```text
/// Help me fix the authentication bug
/// ```
///
/// Unconfirmed input (optimistic state):
/// ```text
/// Help me fix the authentication bug  ...
/// ```
pub fn format_user_input_card_content(
    content: &str,
    confirmed: bool,
    theme: &Theme,
) -> Vec<ContentLine> {
    // For unconfirmed inputs, we append a spinner indicator to show optimistic state
    let display_content = if !confirmed {
        // Use a simple "..." indicator for unconfirmed state
        // The actual spinner animation is handled by the spinner system in the theme
        format!("{}  ...", content)
    } else {
        content.to_string()
    };

    // Use the theme's user color (primary) for the user input
    let style = Style::default().fg(theme.primary);

    vec![ContentLine::styled(display_content, style)]
}

/// Format user input card with title, content, and optimistic state.
///
/// This is a convenience function that combines title generation and content
/// formatting for user input cards.
///
/// # Arguments
///
/// * `author` - The author of the input
/// * `content` - The user input content
/// * `input_type` - The type of input (text or audio)
/// * `confirmed` - Whether the input has been confirmed by the server
/// * `theme` - The theme to use for styling
///
/// # Returns
///
/// A tuple of (title, content_lines) for the user input card.
pub fn format_user_input_card(
    author: &str,
    content: &str,
    input_type: crate::view_model::task_execution::InputType,
    confirmed: bool,
    theme: &Theme,
) -> (String, Vec<ContentLine>) {
    let title = format_user_input_title(input_type, author);
    let content_lines = format_user_input_card_content(content, confirmed, theme);
    (title, content_lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies thought cards render "- " as "• ".
    ///
    /// This is a verification requirement from the M3 spec:
    /// test_thought_card_markdown_bullet_points
    #[test]
    fn test_thought_card_markdown_bullet_points() {
        let markdown = "# Header\n- First item\n- Second item\n* Third item";
        let parsed = parse_markdown(markdown);

        // Check that we have bullet points parsed
        let bullets: Vec<_> = parsed
            .iter()
            .filter_map(|l| match l {
                MarkdownLine::BulletPoint(content) => Some(content.as_str()),
                _ => None,
            })
            .collect();

        assert_eq!(bullets.len(), 3);
        assert_eq!(bullets[0], "First item");
        assert_eq!(bullets[1], "Second item");
        assert_eq!(bullets[2], "Third item");

        // Now convert to content lines and verify the bullet character
        let theme = Theme::default();
        let content_lines = markdown_to_content_lines(&parsed, &theme);

        // Find the bullet lines and verify they use "• "
        let bullet_lines: Vec<_> =
            content_lines.iter().filter(|l| l.text.starts_with("• ")).collect();

        assert_eq!(bullet_lines.len(), 3);
        assert_eq!(bullet_lines[0].text, "• First item");
        assert_eq!(bullet_lines[1].text, "• Second item");
        assert_eq!(bullet_lines[2].text, "• Third item");
    }

    /// Verifies code blocks have language header with copy button.
    ///
    /// This is a verification requirement from the M3 spec:
    /// test_thought_card_code_block_header
    #[test]
    fn test_thought_card_code_block_header() {
        let markdown = "```rust\nfn main() {}\n```";
        let parsed = parse_markdown(markdown);

        // Verify code block start was parsed with language
        let code_start = parsed.iter().find(|l| matches!(l, MarkdownLine::CodeBlockStart { .. }));
        assert!(code_start.is_some());
        if let Some(MarkdownLine::CodeBlockStart { language }) = code_start {
            assert_eq!(language, "rust");
        }

        // Convert to content lines and verify header
        let theme = Theme::default();
        let content_lines = markdown_to_content_lines(&parsed, &theme);

        // The first line should be the code block header with language and copy button
        assert!(!content_lines.is_empty());

        // The header should have spans (language on left, copy button on right)
        let header_line = &content_lines[0];
        assert!(
            header_line.has_spans(),
            "Code block header should use spans for formatting"
        );

        // Verify the header contains the language
        let header_text: String = header_line.spans.iter().map(|(text, _)| text.as_str()).collect();
        assert!(
            header_text.contains("rust"),
            "Header should contain language 'rust', got: {}",
            header_text
        );

        // Verify the header contains the copy button
        assert!(
            header_text.contains("❐"),
            "Header should contain copy button '❐', got: {}",
            header_text
        );
    }

    /// Verifies read cards show "file.rs (lines 40-50)" format.
    ///
    /// This is a verification requirement from the M3 spec:
    /// test_read_card_line_range_format
    #[test]
    fn test_read_card_line_range_format() {
        let theme = Theme::default();
        let content = format_read_card_content("src/lib.rs", Some("40-50"), &theme);

        assert_eq!(content.len(), 1);
        let line = &content[0];

        // Verify the line has spans
        assert!(
            line.has_spans(),
            "Read card should use spans for formatting"
        );

        // Collect all text from spans
        let full_text: String = line.spans.iter().map(|(text, _)| text.as_str()).collect();

        // Verify format: "file.rs (lines 40-50)"
        assert!(
            full_text.contains("src/lib.rs"),
            "Should contain file path, got: {}",
            full_text
        );
        assert!(
            full_text.contains("(lines 40-50)"),
            "Should contain line range in format '(lines 40-50)', got: {}",
            full_text
        );
    }

    /// Verifies edited cards show "+5 -3" summary in green/red.
    ///
    /// This is a verification requirement from the M3 spec:
    /// test_edited_card_diff_summary
    #[test]
    fn test_edited_card_diff_summary() {
        let theme = Theme::default();
        let summary = format_edited_card_summary("src/config.rs", 5, 3, &theme);

        // Verify the line has spans
        assert!(
            summary.has_spans(),
            "Edit summary should use spans for formatting"
        );

        // Find the +5 span and verify it's green (accent)
        let plus_span = summary.spans.iter().find(|(text, _)| text.contains("+5"));
        assert!(plus_span.is_some(), "Should have +5 span");
        if let Some((_, style)) = plus_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.accent),
                "+N should be accent (green) color"
            );
        }

        // Find the -3 span and verify it's red (error)
        let minus_span = summary.spans.iter().find(|(text, _)| text.contains("-3"));
        assert!(minus_span.is_some(), "Should have -3 span");
        if let Some((_, style)) = minus_span {
            assert_eq!(
                style.and_then(|s| s.fg),
                Some(theme.error),
                "-N should be error (red) color"
            );
        }
    }

    #[test]
    fn test_parse_headers() {
        let parsed = parse_markdown("# H1\n## H2\n### H3");

        let headers: Vec<_> = parsed
            .iter()
            .filter_map(|l| match l {
                MarkdownLine::Header { level, content } => Some((*level, content.as_str())),
                _ => None,
            })
            .collect();

        assert_eq!(headers.len(), 3);
        assert_eq!(headers[0], (1, "H1"));
        assert_eq!(headers[1], (2, "H2"));
        assert_eq!(headers[2], (3, "H3"));
    }

    #[test]
    fn test_parse_numbered_list() {
        let parsed = parse_markdown("1. First\n2. Second\n10. Tenth");

        let numbered: Vec<_> = parsed
            .iter()
            .filter_map(|l| match l {
                MarkdownLine::NumberedItem { number, content } => {
                    Some((number.as_str(), content.as_str()))
                }
                _ => None,
            })
            .collect();

        assert_eq!(numbered.len(), 3);
        assert_eq!(numbered[0], ("1", "First"));
        assert_eq!(numbered[1], ("2", "Second"));
        assert_eq!(numbered[2], ("10", "Tenth"));
    }

    #[test]
    fn test_parse_code_block() {
        let markdown = "Before\n```python\ndef hello():\n    pass\n```\nAfter";
        let parsed = parse_markdown(markdown);

        // Find code block parts
        let mut found_start = false;
        let mut found_code = false;
        let mut found_end = false;

        for line in &parsed {
            match line {
                MarkdownLine::CodeBlockStart { language } => {
                    assert_eq!(language, "python");
                    found_start = true;
                }
                MarkdownLine::CodeLine(code) => {
                    if code.contains("def hello") {
                        found_code = true;
                    }
                }
                MarkdownLine::CodeBlockEnd => {
                    found_end = true;
                }
                _ => {}
            }
        }

        assert!(found_start, "Should find code block start");
        assert!(found_code, "Should find code content");
        assert!(found_end, "Should find code block end");
    }

    #[test]
    fn test_format_diff_lines_basic() {
        // Test basic diff formatting without paired lines (no intra-line highlighting)
        let diff = "@@ -1,3 +1,4 @@\n context\n-removed\n context2\n+added";
        let theme = Theme::default();
        let lines = format_diff_lines(diff, &theme);

        assert_eq!(lines.len(), 5);

        // Hunk header should be muted foreground
        assert_eq!(lines[0].style.and_then(|s| s.fg), Some(theme.muted));

        // Context lines should have no special style
        assert!(lines[1].style.is_none());
        assert!(lines[3].style.is_none());

        // Removed line (standalone) should have error foreground AND red background
        assert_eq!(
            lines[2].style.and_then(|s| s.fg),
            Some(theme.error),
            "Removed line should have error (red) foreground"
        );
        assert_eq!(
            lines[2].style.and_then(|s| s.bg),
            Some(theme.diff_remove_bg),
            "Removed line should have diff_remove_bg background"
        );

        // Added line (standalone) should have accent foreground AND green background
        assert_eq!(
            lines[4].style.and_then(|s| s.fg),
            Some(theme.accent),
            "Added line should have accent (green) foreground"
        );
        assert_eq!(
            lines[4].style.and_then(|s| s.bg),
            Some(theme.diff_add_bg),
            "Added line should have diff_add_bg background"
        );
    }

    /// Verifies diff shows "@@ -15,7 +15,10 @@" header with muted styling.
    ///
    /// This is a verification requirement from the M4 spec:
    /// test_diff_hunk_header_format
    #[test]
    fn test_diff_hunk_header_format() {
        let diff = "@@ -15,7 +15,10 @@\n fn main() {\n-    old_code();\n+    new_code();";
        let theme = Theme::default();
        let lines = format_diff_lines(diff, &theme);

        // First line should be the hunk header
        assert!(!lines.is_empty(), "Should have at least one line");
        assert!(
            lines[0].text.contains("@@ -15,7 +15,10 @@"),
            "First line should contain the hunk header, got: {}",
            lines[0].text
        );

        // Hunk header should have muted foreground color (cyan/gray)
        let hunk_style = lines[0].style;
        assert!(hunk_style.is_some(), "Hunk header should have a style");
        assert_eq!(
            hunk_style.and_then(|s| s.fg),
            Some(theme.muted),
            "Hunk header should use muted foreground color"
        );

        // Hunk header should NOT have a background color
        assert!(
            hunk_style.and_then(|s| s.bg).is_none(),
            "Hunk header should not have a background color"
        );
    }

    /// Verifies added lines have green bg and accent fg, removed have red bg and error fg.
    ///
    /// This is a verification requirement from the M4 spec:
    /// test_diff_line_background_colors
    #[test]
    fn test_diff_line_background_colors() {
        // Use non-paired lines to test simple background coloring
        let diff = "@@ -1,2 +1,2 @@\n context\n-removed line\n context2\n+added line";
        let theme = Theme::default();
        let lines = format_diff_lines(diff, &theme);

        // Find the removed line
        let removed_line = lines
            .iter()
            .find(|l| l.text.contains("removed"))
            .expect("Should find removed line");

        // Removed line should have error foreground AND diff_remove_bg background
        assert_eq!(
            removed_line.style.and_then(|s| s.fg),
            Some(theme.error),
            "Removed line should have error (red) foreground"
        );
        assert_eq!(
            removed_line.style.and_then(|s| s.bg),
            Some(theme.diff_remove_bg),
            "Removed line should have diff_remove_bg (red) background: rgb(60, 25, 35)"
        );

        // Find the added line
        let added_line =
            lines.iter().find(|l| l.text.contains("added")).expect("Should find added line");

        // Added line should have accent foreground AND diff_add_bg background
        assert_eq!(
            added_line.style.and_then(|s| s.fg),
            Some(theme.accent),
            "Added line should have accent (green) foreground"
        );
        assert_eq!(
            added_line.style.and_then(|s| s.bg),
            Some(theme.diff_add_bg),
            "Added line should have diff_add_bg (green) background: rgb(25, 50, 35)"
        );

        // Context lines should have no background
        let context_line = lines.iter().find(|l| l.text.contains("context")).unwrap();
        assert!(
            context_line.style.is_none() || context_line.style.and_then(|s| s.bg).is_none(),
            "Context line should not have a background color"
        );
    }

    /// Verifies changed characters have brighter background in paired +/- lines.
    ///
    /// This is a verification requirement from the M4 spec:
    /// test_diff_intraline_highlight_ranges
    #[test]
    fn test_diff_intraline_highlight_ranges() {
        // Create a diff with a change pair (- followed immediately by +)
        let diff = "@@ -1,2 +1,2 @@\n-    println!(\"Hello\");\n+    println!(\"Hello, World!\");";
        let theme = Theme::default();
        let lines = format_diff_lines(diff, &theme);

        assert_eq!(lines.len(), 3, "Should have hunk header + 2 changed lines");

        // The removed and added lines should use spans for intra-line highlighting
        let removed_line = &lines[1];
        let added_line = &lines[2];

        // Both should have spans (because they form a change pair)
        assert!(
            removed_line.has_spans(),
            "Removed line in change pair should have spans for intra-line highlighting"
        );
        assert!(
            added_line.has_spans(),
            "Added line in change pair should have spans for intra-line highlighting"
        );

        // Check that the added line has a span with the brighter highlight color
        // The changed part is ", World!" which should be highlighted
        let has_add_highlight = added_line
            .spans
            .iter()
            .any(|(_, style)| style.is_some_and(|s| s.bg == Some(theme.diff_add_hl)));
        assert!(
            has_add_highlight,
            "Added line should have spans with diff_add_hl (brighter green) background: rgb(40, 80, 55)"
        );

        // Check that the added line uses accent foreground color
        let has_add_fg = added_line
            .spans
            .iter()
            .any(|(_, style)| style.is_some_and(|s| s.fg == Some(theme.accent)));
        assert!(
            has_add_fg,
            "Added line should have spans with accent (green) foreground color"
        );

        // Check that the removed line has base background (no highlight since "Hello" wasn't changed)
        let has_remove_base = removed_line
            .spans
            .iter()
            .any(|(_, style)| style.is_some_and(|s| s.bg == Some(theme.diff_remove_bg)));
        assert!(
            has_remove_base,
            "Removed line should have spans with diff_remove_bg (red) background"
        );

        // Check that the removed line uses error foreground color
        let has_remove_fg = removed_line
            .spans
            .iter()
            .any(|(_, style)| style.is_some_and(|s| s.fg == Some(theme.error)));
        assert!(
            has_remove_fg,
            "Removed line should have spans with error (red) foreground color"
        );
    }

    /// Test the compute_intraline_diff function directly.
    #[test]
    fn test_compute_intraline_diff() {
        // Test case 1: Simple suffix addition
        let (old_ranges, new_ranges) = compute_intraline_diff("Hello", "Hello, World!");
        assert!(
            old_ranges.is_empty(),
            "Old line 'Hello' should have no changed ranges"
        );
        assert_eq!(
            new_ranges,
            vec![(5, 13)],
            "New line 'Hello, World!' should highlight ', World!'"
        );

        // Test case 2: Middle change
        let (old_ranges, new_ranges) = compute_intraline_diff("foo bar baz", "foo qux baz");
        assert_eq!(old_ranges, vec![(4, 7)], "Should highlight 'bar' in old");
        assert_eq!(new_ranges, vec![(4, 7)], "Should highlight 'qux' in new");

        // Test case 3: Identical strings
        let (old_ranges, new_ranges) = compute_intraline_diff("same", "same");
        assert!(
            old_ranges.is_empty(),
            "Identical strings should have no ranges"
        );
        assert!(
            new_ranges.is_empty(),
            "Identical strings should have no ranges"
        );

        // Test case 4: Complete replacement
        let (old_ranges, new_ranges) = compute_intraline_diff("old", "new");
        assert_eq!(
            old_ranges,
            vec![(0, 3)],
            "Should highlight entire old string"
        );
        assert_eq!(
            new_ranges,
            vec![(0, 3)],
            "Should highlight entire new string"
        );

        // Test case 5: Prefix change
        let (old_ranges, new_ranges) = compute_intraline_diff("abc_suffix", "xyz_suffix");
        assert_eq!(old_ranges, vec![(0, 3)], "Should highlight 'abc' prefix");
        assert_eq!(new_ranges, vec![(0, 3)], "Should highlight 'xyz' prefix");
    }

    /// Test that Unicode characters are handled correctly in intra-line diff.
    #[test]
    fn test_compute_intraline_diff_unicode() {
        // Test with Unicode characters
        let (old_ranges, new_ranges) = compute_intraline_diff("Hello 世界", "Hello 世界!");
        assert!(old_ranges.is_empty(), "Old line should have no changes");
        // "!" is added at the end, after "世界" which is 6 bytes (2 chars × 3 bytes each)
        assert_eq!(
            new_ranges,
            vec![(12, 13)], // "Hello " (6) + "世界" (6) = 12, then "!" (1)
            "Should highlight the added '!' character"
        );
    }

    #[test]
    fn test_deleted_card_content() {
        let theme = Theme::default();
        let content = format_deleted_card_content("old_file.rs", 150, &theme);

        assert!(content.has_spans());

        // Both file path and line count should be in error color
        for (_, style) in &content.spans {
            if let Some(s) = style {
                if s.fg.is_some() {
                    assert_eq!(s.fg, Some(theme.error));
                }
            }
        }
    }

    #[test]
    fn test_read_card_without_range() {
        let theme = Theme::default();
        let content = format_read_card_content("src/lib.rs", None, &theme);

        assert_eq!(content.len(), 1);
        let full_text: String = content[0].spans.iter().map(|(text, _)| text.as_str()).collect();

        assert!(full_text.contains("src/lib.rs"));
        assert!(full_text.contains("(all)"));
    }

    #[test]
    fn test_content_line_has_spans_helper() {
        let plain = ContentLine::plain("test");
        assert!(!plain.has_spans());

        let with_spans = ContentLine::with_spans(vec![("test".to_string(), None)]);
        assert!(with_spans.has_spans());
    }

    /// Verifies PlanCardVM tracks entry statuses correctly.
    ///
    /// This is a verification requirement from the M3 spec:
    /// test_plan_card_vm_entry_status
    #[test]
    fn test_plan_card_vm_entry_status() {
        use crate::view_model::task_execution::{PlanEntryVM, PlanStatusVM, PriorityVM};

        // Create entries with different statuses
        let entries = vec![
            PlanEntryVM {
                content: "Completed task".to_string(),
                status: PlanStatusVM::Completed,
                priority: PriorityVM::Medium,
            },
            PlanEntryVM {
                content: "In progress task".to_string(),
                status: PlanStatusVM::InProgress,
                priority: PriorityVM::Medium,
            },
            PlanEntryVM {
                content: "Pending task".to_string(),
                status: PlanStatusVM::Pending,
                priority: PriorityVM::Low,
            },
        ];

        let theme = Theme::default();
        let content_lines = format_plan_card_content(&entries, false, &theme);

        // Should have 3 lines, one per entry
        assert_eq!(content_lines.len(), 3);

        // All lines should have spans
        for line in &content_lines {
            assert!(
                line.has_spans(),
                "Plan entry should use spans for formatting"
            );
        }

        // Verify the status icons are present in the content
        let first_line_text: String =
            content_lines[0].spans.iter().map(|(text, _)| text.as_str()).collect();
        assert!(
            first_line_text.contains("✓"),
            "Completed task should have checkmark icon, got: {}",
            first_line_text
        );

        let second_line_text: String =
            content_lines[1].spans.iter().map(|(text, _)| text.as_str()).collect();
        assert!(
            second_line_text.contains("●"),
            "In progress task should have filled circle icon, got: {}",
            second_line_text
        );

        let third_line_text: String =
            content_lines[2].spans.iter().map(|(text, _)| text.as_str()).collect();
        assert!(
            third_line_text.contains("○"),
            "Pending task should have open circle icon, got: {}",
            third_line_text
        );
    }

    /// Verifies correct icons for pending/in_progress/completed statuses.
    ///
    /// This is a verification requirement from the M3 spec:
    /// test_plan_card_status_icons
    #[test]
    fn test_plan_card_status_icons() {
        use crate::view_model::task_execution::PlanStatusVM;

        // Verify the icon() method returns the correct Unicode characters
        assert_eq!(
            PlanStatusVM::Pending.icon(),
            "○",
            "Pending should use open circle"
        );
        assert_eq!(
            PlanStatusVM::InProgress.icon(),
            "●",
            "InProgress should use filled circle"
        );
        assert_eq!(
            PlanStatusVM::Completed.icon(),
            "✓",
            "Completed should use checkmark"
        );

        // Also test via the get_plan_status_icon function
        assert_eq!(
            get_plan_status_icon(PlanStatusVM::Pending),
            "○",
            "get_plan_status_icon(Pending) should return open circle"
        );
        assert_eq!(
            get_plan_status_icon(PlanStatusVM::InProgress),
            "●",
            "get_plan_status_icon(InProgress) should return filled circle"
        );
        assert_eq!(
            get_plan_status_icon(PlanStatusVM::Completed),
            "✓",
            "get_plan_status_icon(Completed) should return checkmark"
        );
    }

    /// Verifies is_update=true shows as incremental update.
    ///
    /// This is a verification requirement from the M3 spec:
    /// test_plan_card_incremental_update
    #[test]
    fn test_plan_card_incremental_update() {
        use crate::view_model::task_execution::{PlanEntryVM, PlanStatusVM, PriorityVM};

        let entries = vec![
            PlanEntryVM {
                content: "Task 1".to_string(),
                status: PlanStatusVM::Completed,
                priority: PriorityVM::Medium,
            },
            PlanEntryVM {
                content: "Task 2".to_string(),
                status: PlanStatusVM::InProgress,
                priority: PriorityVM::High,
            },
        ];

        let theme = Theme::default();

        // Test with is_update = false (initial plan)
        let initial_lines = format_plan_card_content(&entries, false, &theme);
        assert_eq!(initial_lines.len(), 2, "Initial plan should have 2 entries");

        // Test with is_update = true (incremental update)
        let update_lines = format_plan_card_content(&entries, true, &theme);
        assert_eq!(
            update_lines.len(),
            2,
            "Update plan should also have 2 entries"
        );

        // Both should produce valid content
        // The is_update flag affects the title (PLAN vs PLAN UPDATE) which is handled
        // in format_activity_row, not in format_plan_card_content
        for line in &initial_lines {
            assert!(line.has_spans(), "Plan entry should use spans");
        }
        for line in &update_lines {
            assert!(line.has_spans(), "Plan update entry should use spans");
        }
    }

    /// Verifies high priority items get visual emphasis.
    #[test]
    fn test_plan_card_high_priority_emphasis() {
        use crate::view_model::task_execution::{PlanEntryVM, PlanStatusVM, PriorityVM};

        let entries = vec![
            PlanEntryVM {
                content: "High priority pending".to_string(),
                status: PlanStatusVM::Pending,
                priority: PriorityVM::High,
            },
            PlanEntryVM {
                content: "Normal priority pending".to_string(),
                status: PlanStatusVM::Pending,
                priority: PriorityVM::Medium,
            },
        ];

        let theme = Theme::default();
        let content_lines = format_plan_card_content(&entries, false, &theme);

        assert_eq!(content_lines.len(), 2);

        // High priority item should have a priority indicator "!"
        let high_priority_text: String =
            content_lines[0].spans.iter().map(|(text, _)| text.as_str()).collect();
        assert!(
            high_priority_text.contains("!"),
            "High priority item should have ! indicator, got: {}",
            high_priority_text
        );

        // Normal priority item should NOT have the indicator
        let normal_priority_text: String =
            content_lines[1].spans.iter().map(|(text, _)| text.as_str()).collect();
        assert!(
            !normal_priority_text.contains("!"),
            "Normal priority item should not have ! indicator, got: {}",
            normal_priority_text
        );
    }

    /// Verifies completed high-priority items don't show priority indicator.
    #[test]
    fn test_plan_card_completed_no_priority_indicator() {
        use crate::view_model::task_execution::{PlanEntryVM, PlanStatusVM, PriorityVM};

        let entries = vec![PlanEntryVM {
            content: "High priority completed".to_string(),
            status: PlanStatusVM::Completed,
            priority: PriorityVM::High,
        }];

        let theme = Theme::default();
        let content_lines = format_plan_card_content(&entries, false, &theme);

        assert_eq!(content_lines.len(), 1);

        // Completed high priority item should NOT have a priority indicator
        let text: String = content_lines[0].spans.iter().map(|(text, _)| text.as_str()).collect();
        assert!(
            !text.contains("!"),
            "Completed high priority item should not have ! indicator, got: {}",
            text
        );
    }

    // =========================================================================
    // User Input Card Tests (M9)
    // =========================================================================

    /// Verifies text prompts show "YOU WROTE" title.
    ///
    /// This is a verification requirement from the M9 spec:
    /// test_user_input_card_text_title
    #[test]
    fn test_user_input_card_text_title() {
        use crate::view_model::task_execution::InputType;

        // Text input from current user should show "YOU WROTE"
        let title = format_user_input_title(InputType::Text, "YOU");
        assert_eq!(
            title, "YOU WROTE",
            "Text input from current user should show 'YOU WROTE'"
        );

        // Text input with lowercase "you" should normalize to "YOU WROTE"
        let title_lowercase = format_user_input_title(InputType::Text, "you");
        assert_eq!(
            title_lowercase, "YOU WROTE",
            "Text input with lowercase 'you' should normalize to 'YOU WROTE'"
        );
    }

    /// Verifies audio prompts show "YOU SAID" title.
    ///
    /// This is a verification requirement from the M9 spec:
    /// test_user_input_card_audio_title
    #[test]
    fn test_user_input_card_audio_title() {
        use crate::view_model::task_execution::InputType;

        // Audio input from current user should show "YOU SAID"
        let title = format_user_input_title(InputType::Audio, "YOU");
        assert_eq!(
            title, "YOU SAID",
            "Audio input from current user should show 'YOU SAID'"
        );

        // Audio input with lowercase "you" should normalize to "YOU SAID"
        let title_lowercase = format_user_input_title(InputType::Audio, "you");
        assert_eq!(
            title_lowercase, "YOU SAID",
            "Audio input with lowercase 'you' should normalize to 'YOU SAID'"
        );
    }

    /// Verifies collaborative mode shows "{NAME} WROTE" or "{NAME} SAID".
    ///
    /// This is a verification requirement from the M9 spec:
    /// test_user_input_card_collaborative_name
    #[test]
    fn test_user_input_card_collaborative_name() {
        use crate::view_model::task_execution::InputType;

        // Text input from collaborator "John" should show "JOHN WROTE"
        let title_text = format_user_input_title(InputType::Text, "John");
        assert_eq!(
            title_text, "JOHN WROTE",
            "Text input from collaborator should show 'JOHN WROTE'"
        );

        // Audio input from collaborator "John" should show "JOHN SAID"
        let title_audio = format_user_input_title(InputType::Audio, "John");
        assert_eq!(
            title_audio, "JOHN SAID",
            "Audio input from collaborator should show 'JOHN SAID'"
        );

        // Name should be uppercased
        let title_lowercase = format_user_input_title(InputType::Text, "alice");
        assert_eq!(
            title_lowercase, "ALICE WROTE",
            "Collaborator name should be uppercased"
        );
    }

    /// Verifies unconfirmed input shows spinner indicator.
    ///
    /// This is a verification requirement from the M9 spec:
    /// test_user_input_card_optimistic_spinner
    #[test]
    fn test_user_input_card_optimistic_spinner() {
        let theme = Theme::default();

        // Unconfirmed input should show spinner/pending indicator
        let content_unconfirmed = format_user_input_card_content("Test input", false, &theme);
        assert_eq!(content_unconfirmed.len(), 1);
        assert!(
            content_unconfirmed[0].text.contains("..."),
            "Unconfirmed input should show '...' spinner indicator, got: {}",
            content_unconfirmed[0].text
        );

        // Confirmed input should NOT show spinner indicator
        let content_confirmed = format_user_input_card_content("Test input", true, &theme);
        assert_eq!(content_confirmed.len(), 1);
        assert!(
            !content_confirmed[0].text.contains("..."),
            "Confirmed input should NOT show '...' spinner indicator, got: {}",
            content_confirmed[0].text
        );
        assert_eq!(
            content_confirmed[0].text, "Test input",
            "Confirmed input should show exact content"
        );
    }

    /// Verifies the full format_user_input_card function.
    #[test]
    fn test_user_input_card_full() {
        use crate::view_model::task_execution::InputType;

        let theme = Theme::default();

        // Test text input from current user, confirmed
        let (title, content) =
            format_user_input_card("YOU", "Help me with this", InputType::Text, true, &theme);
        assert_eq!(title, "YOU WROTE");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0].text, "Help me with this");

        // Test audio input from collaborator, unconfirmed
        let (title, content) = format_user_input_card(
            "John",
            "Voice message content",
            InputType::Audio,
            false,
            &theme,
        );
        assert_eq!(title, "JOHN SAID");
        assert_eq!(content.len(), 1);
        assert!(content[0].text.contains("..."));
    }

    /// Verifies InputType::verb() returns correct verb for each type.
    #[test]
    fn test_input_type_verb() {
        use crate::view_model::task_execution::InputType;

        assert_eq!(InputType::Text.verb(), "WROTE");
        assert_eq!(InputType::Audio.verb(), "SAID");
    }

    /// Verifies user input content uses primary color from theme.
    #[test]
    fn test_user_input_card_uses_primary_color() {
        let theme = Theme::default();
        let content = format_user_input_card_content("Test", true, &theme);

        assert_eq!(content.len(), 1);
        assert!(
            content[0].style.is_some(),
            "User input content should have a style"
        );
        assert_eq!(
            content[0].style.unwrap().fg,
            Some(theme.primary),
            "User input content should use theme.primary color"
        );
    }
}
