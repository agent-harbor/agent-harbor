// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Overlay probe: `overlay_writer <file> <content>`.
//!
//! Writes `<content>` to `<file>` and reads it back. Exit 0 when the write
//! succeeded and reads back unchanged; exit 1 when the write is refused (for
//! example on a sealed read-only path) or reads back differently.

use tracing::{error, info};

fn main() {
    tracing_subscriber::fmt::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [file, content] = args.as_slice() else {
        error!("usage: overlay_writer <file> <content>");
        std::process::exit(64);
    };
    if let Err(e) = std::fs::write(file, content) {
        info!(%file, error = %e, "write refused");
        std::process::exit(1);
    }
    match std::fs::read_to_string(file) {
        Ok(read) if read == *content => info!(%file, "write visible to the writer"),
        other => {
            error!(%file, ?other, "write did not read back");
            std::process::exit(1);
        }
    }
}
