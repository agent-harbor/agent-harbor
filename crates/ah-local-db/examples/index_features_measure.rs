// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Measure the history index's features over the coding sessions a server
//! has imported (FSA13's re-run; `specs/Encrypted-Chat-History-Database.md`,
//! "Whether the substring table earns its size"). See
//! `ah_local_db::history::measure` for what is built and reported.
//!
//! It reads only the entries already in a server's `history.sqlite`, opened
//! read-only; it never reads a native agent transcript. It prints numbers
//! and query-class names only.
//!
//! ```text
//! # SQLite only:
//! cargo run --release -p ah-local-db --example index_features_measure -- \
//!     --history <server state dir>/history.sqlite \
//!     --key-file <server state dir>/chat-history.master.key \
//!     [--limit 500] [--repeats 5] [--fleet-sessions 200000] [--work-dir DIR]
//!
//! # SQLite and an ephemeral PostgreSQL (DATABASE_URL is set by the script):
//! scripts/with-ephemeral-postgres.sh -- cargo run --release -p ah-local-db \
//!     --example index_features_measure -- --history ... --key-file ... --postgres
//! ```
//!
//! The key file is the server's history master key: 32 raw bytes or 64 hex
//! characters, the format of `chat-history.master.key`. A server that keeps
//! its key in the OS credential store needs it exported to such a file
//! first.

use std::io::Write as _;
use std::path::PathBuf;

use ah_local_db::history::measure::{MeasureConfig, render, run};
use ah_vault_crypto::SymmetricKey;

/// Write `message` and a newline to standard error.
fn say(message: &str) {
    let _ = writeln!(std::io::stderr(), "{message}");
}

fn usage() -> ! {
    say(
        "usage: index_features_measure --history PATH --key-file PATH [--postgres] \
         [--limit N] [--repeats N] [--fleet-sessions N] [--work-dir DIR]",
    );
    std::process::exit(2);
}

fn read_key(path: &PathBuf) -> SymmetricKey {
    let bytes = std::fs::read(path).unwrap_or_else(|error| {
        say(&format!("cannot read the key file: {error}"));
        std::process::exit(1);
    });
    let mut key = [0u8; 32];
    if bytes.len() == 32 {
        key.copy_from_slice(&bytes);
        return SymmetricKey::from_bytes(key);
    }
    match std::str::from_utf8(&bytes).ok().and_then(|text| hex::decode(text.trim()).ok()) {
        Some(decoded) if decoded.len() == 32 => {
            key.copy_from_slice(&decoded);
            SymmetricKey::from_bytes(key)
        }
        _ => {
            say("the key file is not a 32-byte key");
            std::process::exit(1);
        }
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let mut history = None;
    let mut key_file = None;
    let mut postgres = false;
    let mut limit = None;
    let mut repeats = 5usize;
    let mut fleet_sessions = None;
    let mut work_dir = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| usage());
        match arg.as_str() {
            "--history" => history = Some(PathBuf::from(value())),
            "--key-file" => key_file = Some(PathBuf::from(value())),
            "--postgres" => postgres = true,
            "--limit" => limit = Some(value().parse().unwrap_or_else(|_| usage())),
            "--repeats" => repeats = value().parse().unwrap_or_else(|_| usage()),
            "--fleet-sessions" => {
                fleet_sessions = Some(value().parse().unwrap_or_else(|_| usage()))
            }
            "--work-dir" => work_dir = Some(PathBuf::from(value())),
            _ => usage(),
        }
    }
    let (Some(history), Some(key_file)) = (history, key_file) else {
        usage();
    };
    let postgres_url = if postgres {
        Some(std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            say("--postgres needs DATABASE_URL (run under scripts/with-ephemeral-postgres.sh)");
            std::process::exit(2);
        }))
    } else {
        None
    };
    let scratch = tempfile::tempdir().expect("a temporary directory");
    let config = MeasureConfig {
        source_history: history,
        master_key: read_key(&key_file),
        limit,
        postgres_url,
        repeats,
        fleet_sessions,
        work_dir: work_dir.unwrap_or_else(|| scratch.path().to_path_buf()),
    };
    match run(&config).await {
        Ok(reports) => {
            let _ = std::io::stdout().write_all(render(&reports, fleet_sessions).as_bytes());
        }
        Err(error) => {
            // Errors name a table or a step, never content.
            say(&format!("measurement failed: {error}"));
            std::process::exit(1);
        }
    }
}
