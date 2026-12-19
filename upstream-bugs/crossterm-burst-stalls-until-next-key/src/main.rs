// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Counts the key events crossterm delivers, and prints the count each time
//! input has been idle for 500 ms. Esc ends it; `drive.py` kills it instead,
//! since with the bug an Esc can sit unread behind the burst.
//!
//! Run it under `drive.py`, which writes a burst of keys to its terminal in
//! one write and then one more key, and reads the counts back.

use std::io::Write as _;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal;

fn main() -> std::io::Result<()> {
    terminal::enable_raw_mode()?;
    let mut out = std::io::stdout();
    write!(out, "ready\r\n")?;
    out.flush()?;
    let mut count: u64 = 0;
    let mut reported = u64::MAX;
    loop {
        if event::poll(Duration::from_millis(500))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if key.code == KeyCode::Esc {
                    break;
                }
                count += 1;
            }
        } else if count != reported {
            write!(out, "count={count}\r\n")?;
            out.flush()?;
            reported = count;
        }
    }
    terminal::disable_raw_mode()?;
    Ok(())
}
