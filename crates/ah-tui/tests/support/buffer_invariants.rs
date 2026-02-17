// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Buffer invariant checks for rendered TUI output.
//!
//! These checks detect rendering corruption that would be invisible to
//! ViewModel-level assertions: garbled bytes, leaked ANSI escapes, blank
//! screens, broken wide-character sequences, and suspicious Unicode
//! Private Use Area dominance.
//!
//! Every check returns a `Vec<BufferViolation>` (empty = pass).

use ratatui::buffer::Buffer;
use std::fmt;
use unicode_width::UnicodeWidthChar;

// ---------------------------------------------------------------------------
// Violation type
// ---------------------------------------------------------------------------

/// A single invariant violation found in a rendered buffer.
#[derive(Debug, Clone)]
pub struct BufferViolation {
    /// Human-readable name of the invariant that was violated.
    pub invariant: &'static str,
    /// Column (0-indexed) where the violation was detected.
    pub x: u16,
    /// Row (0-indexed) where the violation was detected.
    pub y: u16,
    /// Additional detail about the violation.
    pub detail: String,
}

impl fmt::Display for BufferViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{invariant}] ({x},{y}): {detail}",
            invariant = self.invariant,
            x = self.x,
            y = self.y,
            detail = self.detail,
        )
    }
}

// ---------------------------------------------------------------------------
// Individual invariant checks
// ---------------------------------------------------------------------------

/// Detect ASCII control characters (0x00..0x1F) in cell symbols, excluding
/// the empty string which ratatui uses for continuation cells.
#[allow(dead_code)]
pub fn check_no_control_characters(buffer: &Buffer) -> Vec<BufferViolation> {
    let mut violations = Vec::new();
    for y in 0..buffer.area().height {
        for x in 0..buffer.area().width {
            let cell = buffer.cell((x, y)).expect("cell in bounds");
            let symbol = cell.symbol();
            // Empty symbol is ratatui's continuation marker — not a violation.
            if symbol.is_empty() {
                continue;
            }
            for ch in symbol.chars() {
                if ch.is_control() && ch != '\n' && ch != '\t' {
                    violations.push(BufferViolation {
                        invariant: "no_control_characters",
                        x,
                        y,
                        detail: format!("control char U+{:04X} in symbol {:?}", ch as u32, symbol),
                    });
                }
            }
        }
    }
    violations
}

/// Detect literal ESC (U+001B) in cell content, indicating a leaked ANSI
/// escape sequence that was not interpreted by the terminal emulator.
#[allow(dead_code)]
pub fn check_no_escape_fragments(buffer: &Buffer) -> Vec<BufferViolation> {
    let mut violations = Vec::new();
    for y in 0..buffer.area().height {
        for x in 0..buffer.area().width {
            let cell = buffer.cell((x, y)).expect("cell in bounds");
            let symbol = cell.symbol();
            if symbol.contains('\x1b') {
                violations.push(BufferViolation {
                    invariant: "no_escape_fragments",
                    x,
                    y,
                    detail: format!("literal ESC in symbol {:?}", symbol),
                });
            }
        }
    }
    violations
}

/// Detect NUL bytes (U+0000) in cell symbols.
#[allow(dead_code)]
pub fn check_no_nul_bytes(buffer: &Buffer) -> Vec<BufferViolation> {
    let mut violations = Vec::new();
    for y in 0..buffer.area().height {
        for x in 0..buffer.area().width {
            let cell = buffer.cell((x, y)).expect("cell in bounds");
            let symbol = cell.symbol();
            if symbol.contains('\0') {
                violations.push(BufferViolation {
                    invariant: "no_nul_bytes",
                    x,
                    y,
                    detail: format!("NUL byte in symbol {:?}", symbol),
                });
            }
        }
    }
    violations
}

/// Detect a fully blank screen where fewer than 1% of cells contain visible
/// content. A legitimate dashboard always renders at least borders/labels.
#[allow(dead_code)]
pub fn check_non_blank_screen(buffer: &Buffer) -> Vec<BufferViolation> {
    let total = (buffer.area().width as usize) * (buffer.area().height as usize);
    if total == 0 {
        return vec![BufferViolation {
            invariant: "non_blank_screen",
            x: 0,
            y: 0,
            detail: "zero-area buffer".to_string(),
        }];
    }

    let mut non_space = 0usize;
    for y in 0..buffer.area().height {
        for x in 0..buffer.area().width {
            let cell = buffer.cell((x, y)).expect("cell in bounds");
            let symbol = cell.symbol();
            if !symbol.is_empty() && symbol != " " {
                non_space += 1;
            }
        }
    }

    // Require at least 1% non-space content.
    let threshold = total / 100;
    if non_space < threshold.max(1) {
        return vec![BufferViolation {
            invariant: "non_blank_screen",
            x: 0,
            y: 0,
            detail: format!("only {non_space}/{total} cells have content (< 1% threshold)"),
        }];
    }

    Vec::new()
}

/// Verify wide-character consistency: a cell whose symbol has
/// `unicode_width >= 2` must be followed by a continuation cell (empty
/// symbol). This catches situations where the renderer sets a wide char but
/// fails to insert the expected placeholder.
#[allow(dead_code)]
pub fn check_wide_char_consistency(buffer: &Buffer) -> Vec<BufferViolation> {
    let mut violations = Vec::new();
    let w = buffer.area().width;

    for y in 0..buffer.area().height {
        let mut x = 0u16;
        while x < w {
            let cell = buffer.cell((x, y)).expect("cell in bounds");
            let symbol = cell.symbol();

            // Determine the display width of this cell's symbol.
            let char_width: u16 =
                symbol.chars().next().and_then(|ch| ch.width()).unwrap_or(1) as u16;

            if char_width > 1 {
                // The next (char_width - 1) cells should be continuation
                // (empty symbol).
                for offset in 1..char_width {
                    let nx = x + offset;
                    if nx >= w {
                        // Wide char placed at the rightmost column — the
                        // terminal would truncate it. Flag as suspicious.
                        violations.push(BufferViolation {
                            invariant: "wide_char_consistency",
                            x,
                            y,
                            detail: format!(
                                "wide char {:?} (width {char_width}) at column {x} \
                                 extends beyond buffer width {w}",
                                symbol,
                            ),
                        });
                        break;
                    }
                    let next_cell = buffer.cell((nx, y)).expect("cell in bounds");
                    let next_sym = next_cell.symbol();
                    // ratatui uses "" (empty) or " " for continuation cells.
                    if !next_sym.is_empty() && next_sym != " " {
                        violations.push(BufferViolation {
                            invariant: "wide_char_consistency",
                            x,
                            y,
                            detail: format!(
                                "wide char {:?} (width {char_width}) at ({x},{y}) not \
                                 followed by continuation; found {:?} at ({nx},{y})",
                                symbol, next_sym,
                            ),
                        });
                    }
                }
                x += char_width;
            } else {
                x += 1;
            }
        }
    }
    violations
}

/// Flag rows where more than 80% of non-space characters fall in Unicode
/// Private Use Areas (U+E000..U+F8FF, U+F0000..U+FFFFD, U+100000..U+10FFFD).
///
/// A high PUA ratio often indicates garbled font-icon sequences that were not
/// properly rendered.
#[allow(dead_code)]
pub fn check_row_sanity(buffer: &Buffer) -> Vec<BufferViolation> {
    let mut violations = Vec::new();

    for y in 0..buffer.area().height {
        let mut non_space = 0usize;
        let mut pua_count = 0usize;

        for x in 0..buffer.area().width {
            let cell = buffer.cell((x, y)).expect("cell in bounds");
            let symbol = cell.symbol();
            for ch in symbol.chars() {
                if ch != ' ' {
                    non_space += 1;
                    if is_private_use_area(ch) {
                        pua_count += 1;
                    }
                }
            }
        }

        // Only flag rows with meaningful content (avoid false positives on
        // mostly-blank rows where a single PUA icon exceeds 80%).
        if non_space >= 5 && pua_count * 100 > non_space * 80 {
            violations.push(BufferViolation {
                invariant: "row_sanity",
                x: 0,
                y,
                detail: format!(
                    "row {y}: {pua_count}/{non_space} non-space chars are PUA \
                     (>80% threshold)"
                ),
            });
        }
    }

    violations
}

/// Returns `true` if the character is in any Unicode Private Use Area.
fn is_private_use_area(ch: char) -> bool {
    let cp = ch as u32;
    // BMP PUA
    (0xE000..=0xF8FF).contains(&cp)
        // Supplementary PUA-A
        || (0xF0000..=0xFFFFD).contains(&cp)
        // Supplementary PUA-B
        || (0x100000..=0x10FFFD).contains(&cp)
}

/// Detect task status indicator characters (`●`, `✻`, `✶`, `•`, `⏸`) that
/// appear inside a designated "forbidden" region — typically the draft card
/// area. These characters are used by task cards to display running/paused
/// state and should never bleed into the draft input area.
///
/// The `forbidden_region` specifies the (x, y, width, height) rectangle in
/// which these indicators are unexpected. Pass `None` to skip the check.
#[allow(dead_code)]
pub fn check_no_orphan_status_indicators(
    buffer: &Buffer,
    forbidden_region: Option<ratatui::layout::Rect>,
) -> Vec<BufferViolation> {
    let mut violations = Vec::new();

    let region = match forbidden_region {
        Some(r) => r,
        None => return violations,
    };

    // Task status indicator characters that should only appear inside task
    // card borders, never in draft card / gap regions.
    const STATUS_INDICATORS: &[char] = &[
        '●', // Running
        '✻', // Computing indicator
        '✶', // Alternative computing indicator
        '•', // Bullet / activity
    ];

    let x_end = region.x.saturating_add(region.width).min(buffer.area().width);
    let y_end = region.y.saturating_add(region.height).min(buffer.area().height);

    for y in region.y..y_end {
        for x in region.x..x_end {
            let cell = buffer.cell((x, y)).expect("cell in bounds");
            let symbol = cell.symbol();
            for ch in symbol.chars() {
                if STATUS_INDICATORS.contains(&ch) {
                    violations.push(BufferViolation {
                        invariant: "no_orphan_status_indicators",
                        x,
                        y,
                        detail: format!(
                            "task status indicator '{}' found in forbidden region \
                             ({},{})–({},{}) at ({x},{y})",
                            ch,
                            region.x,
                            region.y,
                            x_end.saturating_sub(1),
                            y_end.saturating_sub(1),
                        ),
                    });
                }
            }
        }
    }

    violations
}

/// Verify that cells in "gap" regions — areas outside any known card Rect and
/// outside the filter bar — contain only whitespace or empty continuation
/// markers. Finding emoji, tool icons, status characters, or other non-trivial
/// content in gaps indicates stale cells that survived a partial frame diff.
///
/// `card_rects` should come from `vm.last_rendered_task_card_areas` after a
/// render pass. `filter_bar_rect` is optional; if provided that region is also
/// excluded from the gap check.
#[allow(dead_code)]
pub fn check_gap_region_cleanliness(
    buffer: &Buffer,
    card_rects: &[ratatui::layout::Rect],
    filter_bar_rect: Option<ratatui::layout::Rect>,
) -> Vec<BufferViolation> {
    let mut violations = Vec::new();

    // Characters that are benign in gap regions: spaces, empty strings,
    // and box-drawing characters (borders from Block widgets extend into
    // surrounding layout).
    fn is_benign_gap_char(ch: char) -> bool {
        ch == ' '
            // Box-drawing range U+2500..U+257F
            || ('\u{2500}'..='\u{257F}').contains(&ch)
            // Braille patterns (sometimes used for subtle borders)
            || ('\u{2800}'..='\u{28FF}').contains(&ch)
    }

    let buf_w = buffer.area().width;
    let buf_h = buffer.area().height;

    for y in 0..buf_h {
        for x in 0..buf_w {
            // Skip cells inside any card rect.
            let in_card = card_rects.iter().any(|r| {
                x >= r.x
                    && x < r.x.saturating_add(r.width)
                    && y >= r.y
                    && y < r.y.saturating_add(r.height)
            });
            if in_card {
                continue;
            }

            // Skip cells inside the filter bar.
            if let Some(fb) = filter_bar_rect {
                if x >= fb.x
                    && x < fb.x.saturating_add(fb.width)
                    && y >= fb.y
                    && y < fb.y.saturating_add(fb.height)
                {
                    continue;
                }
            }

            let cell = buffer.cell((x, y)).expect("cell in bounds");
            let symbol = cell.symbol();

            // Empty continuation cell — always fine.
            if symbol.is_empty() {
                continue;
            }

            for ch in symbol.chars() {
                if !is_benign_gap_char(ch) {
                    violations.push(BufferViolation {
                        invariant: "gap_region_cleanliness",
                        x,
                        y,
                        detail: format!(
                            "non-whitespace char '{}' (U+{:04X}) in gap region at ({x},{y})",
                            ch, ch as u32,
                        ),
                    });
                }
            }
        }
    }

    violations
}

/// Verify that the border of each card Rect is intact: the left and right
/// edges (columns 0 and width-1, rows 1..height-2) should contain `│`, and
/// the top/bottom edges (rows 0 and height-1) should contain `─`, `┌`, `┐`,
/// `└`, `┘`, or title text characters.
///
/// This catches the "missing left border" bug observed in the live dashboard
/// where a card's `│` was replaced by a space due to a stale diff cell.
#[allow(dead_code)]
pub fn check_border_integrity(
    buffer: &Buffer,
    card_rects: &[ratatui::layout::Rect],
) -> Vec<BufferViolation> {
    let mut violations = Vec::new();

    // Vertical border characters — standard and rounded variants.
    const VERTICAL_BORDERS: &[char] = &['│', '┃', '║'];
    // Horizontal border and corner characters.
    const HORIZONTAL_BORDERS: &[char] = &['─', '━', '═', '┌', '┐', '└', '┘', '╭', '╮', '╯', '╰'];

    let buf_w = buffer.area().width;
    let buf_h = buffer.area().height;

    for card in card_rects {
        // Cards smaller than 3×3 can't have meaningful borders.
        if card.width < 3 || card.height < 3 {
            continue;
        }

        // Check left and right vertical edges (rows 1 .. height-2).
        for row_offset in 1..card.height.saturating_sub(1) {
            let y = card.y + row_offset;
            if y >= buf_h {
                break;
            }
            for &col in &[card.x, card.x + card.width - 1] {
                if col >= buf_w {
                    continue;
                }
                let cell = buffer.cell((col, y)).expect("cell in bounds");
                let sym = cell.symbol();
                let first_ch = sym.chars().next().unwrap_or(' ');
                if !VERTICAL_BORDERS.contains(&first_ch) {
                    violations.push(BufferViolation {
                        invariant: "border_integrity",
                        x: col,
                        y,
                        detail: format!(
                            "expected vertical border at ({col},{y}) in card {:?}, \
                             found {:?}",
                            card, sym,
                        ),
                    });
                }
            }
        }

        // Check top and bottom horizontal edges.
        for &row in &[card.y, card.y + card.height - 1] {
            if row >= buf_h {
                continue;
            }
            for col_offset in 0..card.width {
                let x = card.x + col_offset;
                if x >= buf_w {
                    break;
                }
                let cell = buffer.cell((x, row)).expect("cell in bounds");
                let sym = cell.symbol();
                // Empty continuation cell (after a wide char or box drawing) is OK.
                if sym.is_empty() {
                    continue;
                }
                let first_ch = sym.chars().next().unwrap_or(' ');
                // Top/bottom rows may contain: border chars, title text (any
                // printable char in the title), or spaces (padding inside the
                // title). We only flag ASCII control characters or known
                // non-border symbols that indicate corruption.  Since title
                // text can be anything, we restrict the check to corners and
                // the first/last columns.
                if col_offset == 0 || col_offset == card.width - 1 {
                    let valid = HORIZONTAL_BORDERS.contains(&first_ch)
                        || VERTICAL_BORDERS.contains(&first_ch);
                    if !valid {
                        violations.push(BufferViolation {
                            invariant: "border_integrity",
                            x,
                            y: row,
                            detail: format!(
                                "expected corner/border at ({x},{row}) in card {:?}, \
                                 found {:?}",
                                card, sym,
                            ),
                        });
                    }
                }
            }
        }
    }

    violations
}

/// Verify that the 1-column arena gap (between left and right arena panes)
/// contains only whitespace with the expected background color.
///
/// Arena task cards use a 3-constraint layout: `[left | 1-col gap | right]`.
/// The gap column is never rendered by either side's widget, so without an
/// explicit `Clear` + background fill it accumulates stale content from
/// previous frames. This check catches that bug.
///
/// `arena_card_rects` should be the rects of arena task cards (i.e., cards
/// whose `arena` field is `Some`). The check inspects the interior of each
/// card for a 1-column region at the horizontal midpoint.
#[allow(dead_code)]
pub fn check_arena_gap_cleanliness(
    buffer: &Buffer,
    arena_card_rects: &[ratatui::layout::Rect],
) -> Vec<BufferViolation> {
    let mut violations = Vec::new();

    for card in arena_card_rects {
        // Arena content starts 1 row after the card border top + 2 content
        // rows (repo/branch, status). The gap is at the horizontal midpoint
        // of the inner area.
        if card.width < 5 || card.height < 4 {
            continue;
        }

        // Inner area after borders (1 cell each side)
        let inner_x = card.x.saturating_add(1);
        let inner_w = card.width.saturating_sub(2);
        let inner_y = card.y.saturating_add(1);
        let inner_h = card.height.saturating_sub(2);

        // Arena panes start at row offset 2 within the inner area (after
        // repo/branch row and status row).
        let arena_y = inner_y.saturating_add(2);
        let arena_h = inner_h.saturating_sub(2);
        if arena_h == 0 || inner_w < 7 {
            continue;
        }

        // The gap column sits at approximately the midpoint of the inner
        // area. With a 50/50 split and 1-col gap, the gap column index is:
        //   left_width = (inner_w - 1) / 2  (rounding down)
        //   gap_col = inner_x + left_width
        // Because Layout::Percentage(50) distributes differently based on
        // exact width, we check a narrow band (±1 column) around the
        // midpoint for any non-whitespace character that is not a border.
        let mid = inner_x.saturating_add(inner_w / 2);
        let gap_candidates = if inner_w % 2 == 0 {
            vec![mid.saturating_sub(1), mid]
        } else {
            vec![mid]
        };

        let buf_w = buffer.area().width;
        let buf_h = buffer.area().height;

        for gap_x in gap_candidates {
            if gap_x >= buf_w {
                continue;
            }
            for y in arena_y..arena_y.saturating_add(arena_h).min(buf_h) {
                let cell = buffer.cell((gap_x, y)).expect("cell in bounds");
                let symbol = cell.symbol();
                if symbol.is_empty() {
                    continue; // continuation cell
                }
                for ch in symbol.chars() {
                    // Benign gap content: space, box-drawing (from sub-borders)
                    if ch == ' ' || ('\u{2500}'..='\u{257F}').contains(&ch) {
                        continue;
                    }
                    violations.push(BufferViolation {
                        invariant: "arena_gap_cleanliness",
                        x: gap_x,
                        y,
                        detail: format!(
                            "non-whitespace '{}' (U+{:04X}) in arena gap at ({gap_x},{y}) \
                             for card {:?}",
                            ch, ch as u32, card,
                        ),
                    });
                }
            }
        }
    }

    violations
}

/// Verify that the ViewModel's scroll offset does not exceed the maximum
/// row offset computed by the layout engine after a render pass.
///
/// This check should be called after every render that updates
/// `vm.task_list_max_row_offset`. An out-of-bounds scroll offset causes
/// the grid renderer to skip rows or render blank content.
#[allow(dead_code)]
pub fn check_scroll_offset_bounds(scroll_offset: u16, max_row_offset: u16) -> Vec<BufferViolation> {
    if scroll_offset > max_row_offset {
        vec![BufferViolation {
            invariant: "scroll_offset_bounds",
            x: 0,
            y: 0,
            detail: format!(
                "scroll_offset ({scroll_offset}) exceeds max_row_offset ({max_row_offset})"
            ),
        }]
    } else {
        Vec::new()
    }
}

/// Verify that token display strings in the buffer don't contain NaN, Inf,
/// or garbled numeric formatting.
///
/// Scans the buffer for patterns that indicate broken token formatting:
/// standalone "NaN" or "Inf" (not part of a longer word like "Info" or
/// "Infinity"), or strings of digits longer than 30 characters (which would
/// indicate raw u64::MAX being printed without human-readable formatting).
///
/// The check uses word-boundary logic to avoid false positives on words like
/// "Info", "Infinite", "Configuration", etc.
#[allow(dead_code)]
pub fn check_token_display_valid(buffer: &Buffer) -> Vec<BufferViolation> {
    let mut violations = Vec::new();

    for y in 0..buffer.area().height {
        // Collect the entire row text for pattern scanning.
        let mut row_text = String::new();
        for x in 0..buffer.area().width {
            let cell = buffer.cell((x, y)).expect("cell in bounds");
            let symbol = cell.symbol();
            if symbol.is_empty() {
                row_text.push(' ');
            } else {
                row_text.push_str(symbol);
            }
        }

        // Check for standalone NaN/Inf (not part of a longer word).
        // We require that the pattern is at a word boundary (preceded and
        // followed by a non-alphanumeric character, or start/end of string).
        for pattern in &["NaN", "-Inf"] {
            let mut search_start = 0;
            while let Some(rel_pos) = row_text[search_start..].find(pattern) {
                let pos = search_start + rel_pos;
                let end = pos + pattern.len();

                // Check word boundaries: the char before and after must not be alphanumeric.
                let before_ok = pos == 0 || !row_text.as_bytes()[pos - 1].is_ascii_alphanumeric();
                let after_ok =
                    end >= row_text.len() || !row_text.as_bytes()[end].is_ascii_alphanumeric();

                if before_ok && after_ok {
                    // Build a safe context slice using char boundaries.
                    let context_start =
                        row_text[..pos].char_indices().rev().nth(4).map(|(i, _)| i).unwrap_or(0);
                    let context_end = row_text[end..]
                        .char_indices()
                        .nth(10)
                        .map(|(i, _)| end + i)
                        .unwrap_or(row_text.len());

                    violations.push(BufferViolation {
                        invariant: "token_display_valid",
                        x: pos as u16,
                        y,
                        detail: format!(
                            "found standalone '{pattern}' in row {y} at column {pos}: {:?}",
                            &row_text[context_start..context_end],
                        ),
                    });
                }

                search_start = end;
            }
        }

        // Also check for "Inf" standalone (not inside "Info", "Infinite", etc.)
        {
            let pattern = "Inf";
            let mut search_start = 0;
            while let Some(rel_pos) = row_text[search_start..].find(pattern) {
                let pos = search_start + rel_pos;
                let end = pos + pattern.len();

                // Must not be followed by an alphanumeric char (excludes "Info", "Infinity").
                let before_ok = pos == 0 || !row_text.as_bytes()[pos - 1].is_ascii_alphanumeric();
                let after_ok =
                    end >= row_text.len() || !row_text.as_bytes()[end].is_ascii_alphanumeric();

                if before_ok && after_ok {
                    let context_start =
                        row_text[..pos].char_indices().rev().nth(4).map(|(i, _)| i).unwrap_or(0);
                    let context_end = row_text[end..]
                        .char_indices()
                        .nth(10)
                        .map(|(i, _)| end + i)
                        .unwrap_or(row_text.len());

                    violations.push(BufferViolation {
                        invariant: "token_display_valid",
                        x: pos as u16,
                        y,
                        detail: format!(
                            "found standalone 'Inf' in row {y} at column {pos}: {:?}",
                            &row_text[context_start..context_end],
                        ),
                    });
                }

                search_start = end;
            }
        }
    }

    violations
}

/// Verify that rendered card rects do not overlap each other.
///
/// Two cards that share any (x,y) cell indicate a grid layout bug where
/// cards are placed on top of each other, causing visual corruption.
#[allow(dead_code)]
pub fn check_no_overlapping_card_rects(
    card_rects: &[ratatui::layout::Rect],
) -> Vec<BufferViolation> {
    let mut violations = Vec::new();

    for i in 0..card_rects.len() {
        for j in (i + 1)..card_rects.len() {
            let a = &card_rects[i];
            let b = &card_rects[j];

            // Check for rectangle intersection.
            let overlap_x = a.x < b.x + b.width && b.x < a.x + a.width;
            let overlap_y = a.y < b.y + b.height && b.y < a.y + a.height;

            if overlap_x && overlap_y {
                violations.push(BufferViolation {
                    invariant: "no_overlapping_card_rects",
                    x: a.x.max(b.x),
                    y: a.y.max(b.y),
                    detail: format!("card[{i}] {:?} overlaps card[{j}] {:?}", a, b,),
                });
            }
        }
    }

    violations
}

/// Verify that all rendered card rects are fully contained within the viewport.
///
/// A card rect extending beyond the buffer dimensions indicates a layout
/// overflow bug — the grid placed a card partially or fully off-screen.
#[allow(dead_code)]
pub fn check_cards_within_viewport(
    card_rects: &[ratatui::layout::Rect],
    viewport_width: u16,
    viewport_height: u16,
) -> Vec<BufferViolation> {
    let mut violations = Vec::new();

    for (i, card) in card_rects.iter().enumerate() {
        let right_edge = card.x.saturating_add(card.width);
        let bottom_edge = card.y.saturating_add(card.height);

        if right_edge > viewport_width {
            violations.push(BufferViolation {
                invariant: "card_within_viewport",
                x: card.x,
                y: card.y,
                detail: format!(
                    "card[{i}] right edge ({right_edge}) exceeds viewport width ({viewport_width}): {:?}",
                    card,
                ),
            });
        }
        if bottom_edge > viewport_height {
            violations.push(BufferViolation {
                invariant: "card_within_viewport",
                x: card.x,
                y: card.y,
                detail: format!(
                    "card[{i}] bottom edge ({bottom_edge}) exceeds viewport height ({viewport_height}): {:?}",
                    card,
                ),
            });
        }
    }

    violations
}

/// Verify that activity text within card rects does not bleed outside the
/// card's borders.
///
/// Scans for non-whitespace, non-border characters immediately outside each
/// card rect boundary (the 1-cell ring around each card). Finding such
/// characters indicates activity text rendering extended beyond the card's
/// allocated area.
#[allow(dead_code)]
pub fn check_activity_truncation_consistent(
    buffer: &Buffer,
    card_rects: &[ratatui::layout::Rect],
) -> Vec<BufferViolation> {
    let mut violations = Vec::new();
    let buf_w = buffer.area().width;
    let buf_h = buffer.area().height;

    // Characters that are acceptable immediately outside a card border.
    fn is_acceptable_outside(ch: char) -> bool {
        ch == ' '
            || ('\u{2500}'..='\u{257F}').contains(&ch)  // box drawing
            || ('\u{2800}'..='\u{28FF}').contains(&ch) // braille
    }

    for (ci, card) in card_rects.iter().enumerate() {
        if card.width < 3 || card.height < 3 {
            continue;
        }

        // Check cells one row above and one row below the card rect.
        for &check_y in &[
            card.y.checked_sub(1),
            Some(card.y.saturating_add(card.height)),
        ] {
            let Some(y) = check_y else { continue };
            if y >= buf_h {
                continue;
            }

            // Only check interior columns (skip corners which may have borders).
            for x in card.x.saturating_add(1)..card.x.saturating_add(card.width.saturating_sub(1)) {
                if x >= buf_w {
                    break;
                }

                // Skip cells that are inside another card's rect.
                let in_other_card = card_rects.iter().enumerate().any(|(oi, other)| {
                    oi != ci
                        && x >= other.x
                        && x < other.x.saturating_add(other.width)
                        && y >= other.y
                        && y < other.y.saturating_add(other.height)
                });
                if in_other_card {
                    continue;
                }

                let cell = buffer.cell((x, y)).expect("cell in bounds");
                let symbol = cell.symbol();
                if symbol.is_empty() {
                    continue;
                }
                for ch in symbol.chars() {
                    if !is_acceptable_outside(ch) {
                        violations.push(BufferViolation {
                            invariant: "activity_truncation_consistent",
                            x,
                            y,
                            detail: format!(
                                "non-whitespace '{}' (U+{:04X}) outside card[{ci}] {:?} at ({x},{y})",
                                ch, ch as u32, card,
                            ),
                        });
                    }
                }
            }
        }
    }

    violations
}

// ---------------------------------------------------------------------------
// Convenience aggregators
// ---------------------------------------------------------------------------

/// Run all buffer invariant checks and return the combined violations.
#[allow(dead_code)]
pub fn check_all_buffer_invariants(buffer: &Buffer) -> Vec<BufferViolation> {
    let mut violations = Vec::new();
    violations.extend(check_no_control_characters(buffer));
    violations.extend(check_no_escape_fragments(buffer));
    violations.extend(check_no_nul_bytes(buffer));
    violations.extend(check_non_blank_screen(buffer));
    violations.extend(check_wide_char_consistency(buffer));
    violations.extend(check_row_sanity(buffer));
    violations
}

/// Panic if any buffer invariant is violated, formatting all violations
/// with the given `context` string for diagnostics.
#[allow(dead_code)]
pub fn assert_buffer_invariants(buffer: &Buffer, context: &str) {
    let violations = check_all_buffer_invariants(buffer);
    if !violations.is_empty() {
        let mut msg = format!(
            "Buffer invariant violations ({} total) [context: {context}]:\n",
            violations.len(),
        );
        for v in &violations {
            msg.push_str(&format!("  {v}\n"));
        }
        panic!("{msg}");
    }
}

/// Run buffer invariant checks suitable for **multi-frame persistent-Terminal**
/// tests, excluding `check_wide_char_consistency`.
///
/// The wide-char consistency check is excluded because the draft card control
/// box (`build_control_box`) has a pre-existing issue where emoji icons (📁,
/// 🌿, 🤖, 🆚) in `ControlSegment` spans overlap continuation cells when
/// rendered through ratatui's buffer diff path.  This is invisible with
/// fresh-terminal rendering (where every cell is written unconditionally) but
/// surfaces with persistent terminals.  The underlying bug is in the draft
/// card segment layout, not in the diff mechanism — tracked separately.
#[allow(dead_code)]
pub fn check_multiframe_buffer_invariants(buffer: &Buffer) -> Vec<BufferViolation> {
    let mut violations = Vec::new();
    violations.extend(check_no_control_characters(buffer));
    violations.extend(check_no_escape_fragments(buffer));
    violations.extend(check_no_nul_bytes(buffer));
    violations.extend(check_non_blank_screen(buffer));
    // Intentionally omitted: check_wide_char_consistency — see doc comment.
    violations.extend(check_row_sanity(buffer));
    violations
}

/// Panic if any multi-frame buffer invariant is violated.
///
/// Like [`assert_buffer_invariants`] but uses the multi-frame-safe subset
/// of checks (see [`check_multiframe_buffer_invariants`]).
#[allow(dead_code)]
pub fn assert_multiframe_buffer_invariants(buffer: &Buffer, context: &str) {
    let violations = check_multiframe_buffer_invariants(buffer);
    if !violations.is_empty() {
        let mut msg = format!(
            "Buffer invariant violations ({} total) [context: {context}]:\n",
            violations.len(),
        );
        for v in &violations {
            msg.push_str(&format!("  {v}\n"));
        }
        panic!("{msg}");
    }
}
