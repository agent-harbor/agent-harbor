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
