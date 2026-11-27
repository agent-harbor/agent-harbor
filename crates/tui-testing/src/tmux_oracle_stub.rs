// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Non-Unix stubs for the real-terminal (`tmux`) oracle module.

use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use anyhow::{Result, bail};

pub const TEST_SOCKET_PREFIX: &str = "ahtt-";

pub fn test_socket_name(label: &str) -> String {
    format!("{TEST_SOCKET_PREFIX}{}-0-{label}", std::process::id())
}

pub fn owner_watchdog_args() -> [String; 4] {
    [String::new(), String::new(), String::new(), String::new()]
}

pub fn tmux_available() -> bool {
    false
}

pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

pub fn expand_tabs(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut col = 0usize;
    for ch in line.chars() {
        if ch == '\t' {
            let spaces = 8 - (col % 8);
            for _ in 0..spaces {
                out.push(' ');
            }
            col += spaces;
        } else {
            out.push(ch);
            col += 1;
        }
    }
    out
}

pub fn vt100_screen_rows(screen: &vt100::Screen, cols: u16) -> Vec<String> {
    screen
        .rows(0, cols)
        .map(|row| expand_tabs(&row).trim_end().to_string())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxScreenSnapshot {
    pub rows: Vec<String>,
    pub cursor: (u16, u16),
}

impl TmuxScreenSnapshot {
    pub fn text(&self) -> String {
        self.rows.join("\n")
    }
}

pub struct TmuxTerminal {
    cols: u16,
    rows: u16,
}

impl TmuxTerminal {
    pub fn start_script(
        _tmpdir: &Path,
        _label: &str,
        _script: &str,
        _cols: u16,
        _rows: u16,
    ) -> Result<Self> {
        bail!("tmux_oracle is supported only on Unix platforms")
    }

    pub fn start_script_temp(_label: &str, _script: &str, _cols: u16, _rows: u16) -> Result<Self> {
        bail!("tmux_oracle is supported only on Unix platforms")
    }

    pub fn start_command(
        _tmpdir: &Path,
        _label: &str,
        _pane_command: &[impl AsRef<OsStr>],
        _cols: u16,
        _rows: u16,
    ) -> Result<Self> {
        bail!("tmux_oracle is supported only on Unix platforms")
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    pub fn capture_screen(&self) -> Result<String> {
        bail!("tmux_oracle is supported only on Unix platforms")
    }

    pub fn capture_rows(&self) -> Result<Vec<String>> {
        bail!("tmux_oracle is supported only on Unix platforms")
    }

    pub fn cursor_position(&self) -> Result<(u16, u16)> {
        bail!("tmux_oracle is supported only on Unix platforms")
    }

    pub fn snapshot(&self) -> Result<TmuxScreenSnapshot> {
        bail!("tmux_oracle is supported only on Unix platforms")
    }

    pub fn send_keys(&self, _keys: &[&str]) -> Result<()> {
        bail!("tmux_oracle is supported only on Unix platforms")
    }

    pub fn type_text(&self, _text: &str) -> Result<()> {
        bail!("tmux_oracle is supported only on Unix platforms")
    }

    pub fn send_bracketed_paste(&self, _text: &str) -> Result<()> {
        bail!("tmux_oracle is supported only on Unix platforms")
    }

    pub fn wait_until(
        &self,
        _timeout: Duration,
        _seen: impl FnMut(&str),
        _done: impl Fn(&str) -> bool,
    ) -> std::result::Result<String, String> {
        Err("tmux_oracle is supported only on Unix platforms".to_string())
    }

    pub fn wait_until_settled(
        &self,
        _settle_window: Duration,
        _max_wait: Duration,
    ) -> Result<String> {
        bail!("tmux_oracle is supported only on Unix platforms")
    }
}

pub fn replay_bytes_in_tmux(_cols: u16, _rows: u16, _bytes: &[u8]) -> Result<TmuxScreenSnapshot> {
    bail!("tmux_oracle is supported only on Unix platforms")
}

pub fn diff_screen_rows(
    label_a: &str,
    rows_a: &[String],
    label_b: &str,
    rows_b: &[String],
) -> Option<String> {
    if rows_a == rows_b {
        return None;
    }
    let total = rows_a.len().max(rows_b.len());
    let mut diffs = Vec::new();
    for idx in 0..total {
        let a = rows_a.get(idx).map(String::as_str).unwrap_or("<missing>");
        let b = rows_b.get(idx).map(String::as_str).unwrap_or("<missing>");
        if a != b {
            diffs.push(format!(
                "  row {idx:02}:\n    {label_a}: {a:?}\n    {label_b}: {b:?}"
            ));
        }
    }
    Some(format!(
        "{} of {total} rows differed between {label_a} ({} rows) and {label_b} ({} rows):\n{}",
        diffs.len(),
        rows_a.len(),
        rows_b.len(),
        diffs.join("\n")
    ))
}

pub fn assert_screen_rows_match(
    label_a: &str,
    rows_a: &[String],
    label_b: &str,
    rows_b: &[String],
) -> Result<()> {
    if let Some(diff) = diff_screen_rows(label_a, rows_a, label_b, rows_b) {
        bail!("{diff}");
    }
    Ok(())
}

pub fn assert_vt100_matches_tmux(
    _cols: u16,
    _rows: u16,
    _bytes: &[u8],
) -> Result<TmuxScreenSnapshot> {
    bail!("tmux_oracle is supported only on Unix platforms")
}
