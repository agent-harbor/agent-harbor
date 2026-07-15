// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mouse-echo test guest (Session-Viewer-UI-Extensions M5).
//!
//! Renders a deterministic anchor UI containing a `[OPEN-FILE]` label, then
//! reads mouse input from its PTY and echoes each decoded event
//! (`CLICK col row` / `MOVE col row` / `DRAG col row`, **0-based**) on its own
//! line. The `tui-testing` mouse-move / `find_text` / `click_text` primitives
//! are validated against this guest: locating the label by content, sending a
//! hover / click / drag at the located cell, and asserting the guest echoes the
//! same cell back.

use std::io::{self, Write};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, MouseButton, MouseEventKind};
use crossterm::terminal;

fn main() -> io::Result<()> {
    // Deterministic anchor UI: `OPEN-FILE` starts at column 11 on row 1.
    let mut out = io::stdout();
    write!(out, "HEADER\r\n")?;
    write!(out, "          [OPEN-FILE]\r\n")?;
    write!(out, "----------\r\n")?;
    write!(out, "events:\r\n")?;
    out.flush()?;

    terminal::enable_raw_mode()?;
    let result = run(&mut out);
    let _ = terminal::disable_raw_mode();
    result
}

fn run(out: &mut io::Stdout) -> io::Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if std::time::Instant::now() >= deadline {
            break;
        }
        if event::poll(Duration::from_millis(200))? {
            match event::read()? {
                Event::Mouse(m) => {
                    let label = match m.kind {
                        MouseEventKind::Down(MouseButton::Left) => Some("CLICK"),
                        MouseEventKind::Moved => Some("MOVE"),
                        MouseEventKind::Drag(MouseButton::Left) => Some("DRAG"),
                        _ => None,
                    };
                    if let Some(label) = label {
                        write!(out, "{label} {} {}\r\n", m.column, m.row)?;
                        out.flush()?;
                    }
                }
                Event::Key(k) if k.code == KeyCode::Char('q') => break,
                _ => {}
            }
        }
    }
    Ok(())
}
