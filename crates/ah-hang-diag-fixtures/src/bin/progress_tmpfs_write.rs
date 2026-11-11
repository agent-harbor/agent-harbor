// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: a command writing steadily into one file it holds open.
//!
//! `progress_tmpfs_write [<dir>]` creates a file in `<dir>` (default
//! `/dev/shm` where it exists, else the temp directory) and writes a 4 KiB
//! chunk to it every 50 ms through the one descriptor, without `fsync`.
//!
//! On Linux with `<dir>` on tmpfs this is the command `/proc/<pid>/io`
//! cannot see: the kernel never charges `write_bytes` for a tmpfs page, so
//! only the descriptor's advancing file position shows the work
//! (`specs/Agent-Anti-Halting.md` § "Implementation: `HangDiagnosticEngine`",
//! "Progress"). It must be judged progressing.
//!
//! `progress_tmpfs_write --pipe` writes the same chunks into a pipe that a
//! second thread drains instead. That is not file I/O — the spec keeps pipe,
//! terminal and socket traffic out of that signal — and it must show none.
//!
//! Either way it stops by itself after `RUN_FOR`, so a leaked fixture does
//! not write forever.

use ah_hang_diag_fixtures::signal_ready;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

const CHUNK: [u8; 4096] = [b'x'; 4096];
const INTERVAL: Duration = Duration::from_millis(50);
const RUN_FOR: Duration = Duration::from_secs(120);

fn fail(msg: &str) -> ! {
    let _ = std::io::stderr().write_all(format!("{msg}\n").as_bytes());
    std::process::exit(1);
}

fn write_steadily(sink: &mut dyn Write) {
    signal_ready();
    let deadline = Instant::now() + RUN_FOR;
    while Instant::now() < deadline {
        if let Err(e) = sink.write_all(&CHUNK) {
            fail(&format!("write: {e}"));
        }
        thread::sleep(INTERVAL);
    }
}

fn main() {
    let arg = std::env::args().nth(1);
    if arg.as_deref() == Some("--pipe") {
        let (mut reader, mut writer) =
            std::io::pipe().unwrap_or_else(|e| fail(&format!("pipe: {e}")));
        thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while matches!(reader.read(&mut buffer), Ok(n) if n > 0) {}
        });
        write_steadily(&mut writer);
        return;
    }

    let dir = arg.map(PathBuf::from).unwrap_or_else(|| {
        let shm = PathBuf::from("/dev/shm");
        if shm.is_dir() {
            shm
        } else {
            std::env::temp_dir()
        }
    });
    let path = dir.join(format!("progress_tmpfs_write_{}", std::process::id()));
    let mut file =
        std::fs::File::create(&path).unwrap_or_else(|e| fail(&format!("create {path:?}: {e}")));
    // Unlinked at once: the descriptor keeps the file, and nothing is left
    // behind when the harness kills the fixture.
    let _ = std::fs::remove_file(&path);
    write_steadily(&mut file);
}
