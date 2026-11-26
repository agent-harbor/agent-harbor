// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How long opening `history.sqlite` takes, as a server's session index opens
//! it at start (`ah_rest_server::session_index`, `open_index_store`): the
//! chat-history store over `daemon.sqlite`, then
//! [`ah_local_db::history::open_history_backend_with`] with the store's own
//! index features. Run it in a release build against a copy of a store, never
//! the live one: an open may migrate and rebuild.
//!
//! ```text
//! cargo run --release -p ah-local-db --example history_open_time -- \
//!     --dir <directory holding daemon.sqlite> --key-file <32-byte master key> [--repeats N]
//! ```
//!
//! An empty `--dir` measures a fresh store. Each open is timed separately, so
//! the first open of an older store (which migrates or rebuilds) and the opens
//! after it (a normal start) are both reported. Only durations are printed.

use std::io::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use ah_local_db::{Database, EncryptedChatHistoryStore, PoolConfig};
use ah_vault_crypto::SymmetricKey;

/// Write `message` and a newline to standard error.
fn say(message: &str) {
    let _ = writeln!(std::io::stderr(), "{message}");
}

fn usage() -> ! {
    say("usage: history_open_time --dir DIR --key-file PATH [--repeats N]");
    std::process::exit(2);
}

#[tokio::main]
async fn main() {
    let mut dir: Option<PathBuf> = None;
    let mut key_file: Option<PathBuf> = None;
    let mut repeats: usize = 3;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dir" => dir = args.next().map(PathBuf::from),
            "--key-file" => key_file = args.next().map(PathBuf::from),
            "--repeats" => {
                repeats = args.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| usage());
            }
            _ => usage(),
        }
    }
    let (Some(dir), Some(key_file)) = (dir, key_file) else {
        usage()
    };
    let key = std::fs::read(&key_file).unwrap_or_else(|error| {
        say(&format!("cannot read the key file: {error}"));
        std::process::exit(1);
    });
    let key: [u8; 32] = key.try_into().unwrap_or_else(|_| {
        say("the key file must hold exactly 32 bytes");
        std::process::exit(1);
    });
    std::fs::create_dir_all(&dir).expect("create the store directory");
    let daemon = dir.join("daemon.sqlite");
    for run in 1..=repeats {
        let started = Instant::now();
        let db = Database::open_sqlite_path(&daemon, &PoolConfig::default())
            .await
            .expect("open daemon.sqlite");
        let opened_db = started.elapsed();
        let sync = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(key),
        )
        .await
        .expect("open the chat-history store");
        let opened_sync = started.elapsed();
        let backend = Box::pin(ah_local_db::history::open_history_backend_with(sync, None))
            .await
            .expect("open history.sqlite");
        let total = started.elapsed();
        drop(backend);
        drop(db);
        let _ = writeln!(
            std::io::stdout(),
            "open {run}: daemon.sqlite {} ms, chat store {} ms, history.sqlite {} ms, total {} ms",
            opened_db.as_millis(),
            (opened_sync - opened_db).as_millis(),
            (total - opened_sync).as_millis(),
            total.as_millis()
        );
    }
}
