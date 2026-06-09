// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Common helpers for integration tests

/// Terminal dimensions returned by our test binary
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

/// Measure the current terminal size (columns, rows).
///
/// Resolution order (POSIX convention):
///   1. `COLUMNS` and `LINES` env vars when both are set to valid positive
///      integers. Honoring these is standard practice (bash/zsh export them,
///      `tput cols/lines` reads them) and lets non-TTY callers (test harnesses,
///      CI runners, sandboxed agents) provide deterministic dimensions without
///      allocating a PTY.
///   2. `crossterm::terminal::size()` (ioctl TIOCGWINSZ on stdout/stdin/stderr).
///      Fails with EWOULDBLOCK when no fd is a TTY.
pub fn measure_terminal_size() -> Result<TerminalSize, Box<dyn std::error::Error>> {
    if let (Ok(cols_s), Ok(rows_s)) = (std::env::var("COLUMNS"), std::env::var("LINES")) {
        if let (Ok(cols), Ok(rows)) = (cols_s.parse::<u16>(), rows_s.parse::<u16>()) {
            if cols > 0 && rows > 0 {
                return Ok(TerminalSize { cols, rows });
            }
        }
    }
    let (cols, rows) = crossterm::terminal::size()?;
    Ok(TerminalSize { cols, rows })
}
