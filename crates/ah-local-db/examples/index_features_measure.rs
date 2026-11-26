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
//!     [--limit 500] [--repeats 5] [--fleet-sessions 200000] [--work-dir DIR] \
//!     [--options a,c] [--page 80] [--shown 20]
//!
//! # An invented corpus instead (no --history or --key-file):
//! cargo run --release -p ah-local-db --example index_features_measure -- \
//!     --synthetic SESSIONS,TURNS,RESULT_BYTES[,SEED] [--options ...]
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

use ah_local_db::history::measure::{MeasureConfig, SyntheticCorpus, render, run_reporting};
use ah_vault_crypto::SymmetricKey;

/// Write `message` and a newline to standard error.
fn say(message: &str) {
    let _ = writeln!(std::io::stderr(), "{message}");
}

fn usage() -> ! {
    say(
        "usage: index_features_measure --history PATH --key-file PATH [--postgres] \
         [--limit N] [--repeats N] [--fleet-sessions N] [--work-dir DIR] \
         [--options a,b,c,d] [--page N] [--shown N] [--synthetic SESSIONS,TURNS,RESULT_BYTES[,SEED]]",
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
    let mut only_options = None;
    let mut synthetic = None;
    let mut page = ah_local_db::history::measure::DEFAULT_PAGE;
    let mut shown = ah_local_db::history::measure::DEFAULT_SHOWN;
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
            "--options" => {
                only_options = Some(value().split(',').map(str::to_string).collect::<Vec<_>>())
            }
            "--page" => page = value().parse().unwrap_or_else(|_| usage()),
            "--shown" => shown = value().parse().unwrap_or_else(|_| usage()),
            "--synthetic" => {
                let numbers: Vec<u64> =
                    value().split(',').map(|n| n.parse().unwrap_or_else(|_| usage())).collect();
                let [sessions, turns, result_bytes, rest @ ..] = numbers.as_slice() else {
                    usage();
                };
                let to_usize = |n: u64| usize::try_from(n).unwrap_or_else(|_| usage());
                synthetic = Some(SyntheticCorpus {
                    sessions: to_usize(*sessions),
                    turns: to_usize(*turns),
                    result_bytes: to_usize(*result_bytes),
                    seed: rest.first().copied().unwrap_or(0x00f5_a013),
                });
            }
            _ => usage(),
        }
    }
    let (history, master_key) = match (history, key_file, synthetic) {
        (Some(history), Some(key_file), None) => (history, read_key(&key_file)),
        (None, None, Some(_)) => (PathBuf::new(), SymmetricKey::generate()),
        _ => usage(),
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
        master_key,
        synthetic,
        limit,
        postgres_url,
        repeats,
        fleet_sessions,
        work_dir: work_dir.unwrap_or_else(|| scratch.path().to_path_buf()),
        only_options,
        page,
        shown,
    };
    // Each backend's numbers are printed as soon as it is measured.
    let printed = run_reporting(&config, |reports| {
        let mut out = std::io::stdout();
        let _ = out.write_all(render(reports, fleet_sessions).as_bytes());
        let _ = out.flush();
    })
    .await;
    match printed {
        Ok(_) => {}
        Err(error) => {
            // Errors name a table or a step, never content.
            say(&format!("measurement failed: {error}"));
            std::process::exit(1);
        }
    }
}
