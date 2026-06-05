// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helper binary for passthrough recorder tests.
//! Listens on a cross-platform control socket (path from CONTROL_SOCKET env).
//! Commands (newline-delimited) supported:
//! - OUT <text>
//! - ERR <text>
//! - SLEEP <ms>
//! - ECHO_INPUT (reads one line from stdin, echoes to stdout as `ECHO:<line>`)
//! - PRINT_SIZE (PTY only: prints current winsize as `SIZE <cols> <rows>`)
//! - EXIT

use ah_ipc::IpcListener;
use std::{
    io::{BufRead, Write},
    time::Duration,
};
use tokio::io::AsyncReadExt;

fn trace(msg: &str) {
    // Write to a fixed diagnostic file so the test can read it back even
    // when stdio is wrapped in a ConPTY and the panic-on-stderr path is
    // swallowed by Windows.
    let path = std::env::temp_dir().join("passthrough_controlled.trace");
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(
            f,
            "pid={} {} {}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0),
            msg
        );
        let _ = f.flush();
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    trace("main: entered");
    let control_path = match std::env::var("CONTROL_SOCKET") {
        Ok(p) => {
            trace(&format!("main: CONTROL_SOCKET={}", p));
            p
        }
        Err(e) => {
            trace(&format!("main: CONTROL_SOCKET missing: {}", e));
            panic!("CONTROL_SOCKET must be set by the test harness: {}", e);
        }
    };

    trace("main: about to bind IpcListener");
    let mut listener = match IpcListener::bind(std::path::Path::new(&control_path)) {
        Ok(l) => {
            trace("main: IpcListener::bind OK");
            l
        }
        Err(e) => {
            trace(&format!("main: IpcListener::bind FAILED: {}", e));
            return Err(e);
        }
    };
    loop {
        trace("main: awaiting accept()");
        let mut ctrl = listener.accept().await?;
        trace("main: accepted");
        let mut line = String::new();
        ctrl.read_to_string(&mut line).await?;
        trace(&format!("main: got command batch: {:?}", line));
        for raw in line.split('\n') {
            if raw.is_empty() {
                continue;
            }
            let mut parts = raw.splitn(2, ' ');
            let cmd = parts.next().unwrap_or("");
            let rest = parts.next().unwrap_or("");
            match cmd {
                "OUT" => {
                    let _ = writeln!(std::io::stdout(), "{rest}");
                    let _ = writeln!(std::io::stdout(), "ACK {rest}");
                    std::io::stdout().flush().ok();
                }
                "ERR" => {
                    let _ = writeln!(std::io::stderr(), "{rest}");
                    std::io::stderr().flush().ok();
                }
                "SLEEP" => {
                    if let Ok(ms) = rest.trim().parse::<u64>() {
                        std::thread::sleep(Duration::from_millis(ms));
                    }
                }
                "ECHO_INPUT" => {
                    let stdin = std::io::stdin();
                    let mut locked = stdin.lock();
                    let mut buf = String::new();
                    if locked.read_line(&mut buf).is_ok() {
                        let buf = buf.trim_end_matches(&['\n', '\r'][..]);
                        let _ = writeln!(std::io::stdout(), "ECHO:{buf}");
                        std::io::stdout().flush().ok();
                    }
                }
                "PRINT_SIZE" => {
                    if let Some((cols, rows)) = current_winsize() {
                        let _ = writeln!(std::io::stdout(), "SIZE {cols} {rows}");
                        std::io::stdout().flush().ok();
                    }
                }
                "EXIT" => return Ok(()),
                _ => {}
            }
        }
    }
}

#[cfg(unix)]
fn current_winsize() -> Option<(u16, u16)> {
    use libc::{TIOCGWINSZ, ioctl, winsize};
    let mut ws = winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let fd = 0; // stdin
    let res = unsafe { ioctl(fd, TIOCGWINSZ, &mut ws) };
    if res == 0 {
        Some((ws.ws_col, ws.ws_row))
    } else {
        None
    }
}

#[cfg(not(unix))]
fn current_winsize() -> Option<(u16, u16)> {
    None
}
