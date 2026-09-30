// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Blacklist probe: `blacklist_tester <file> <secret>`.
//!
//! Exit 0 when `<file>` does NOT yield `<secret>` (hidden: missing, empty,
//! unreadable); exit 1 when the secret is readable. The orchestrator runs it
//! on the host as a control, where it must exit 1.

use tracing::{error, info};

fn main() {
    tracing_subscriber::fmt::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [file, secret] = args.as_slice() else {
        error!("usage: blacklist_tester <file> <secret>");
        std::process::exit(64);
    };
    match std::fs::read_to_string(file) {
        Ok(content) if content.contains(secret.as_str()) => {
            error!(%file, "blacklisted content is readable");
            std::process::exit(1);
        }
        Ok(_) => info!(%file, "blacklisted path hidden (content not visible)"),
        Err(e) => info!(%file, error = %e, "blacklisted path hidden"),
    }
}
