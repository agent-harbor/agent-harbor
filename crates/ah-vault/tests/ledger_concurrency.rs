// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Two writers and a reader on one vault's sync-state ledger at once.
//!
//! On 2026-12-02 `ah credentials pull` on xps-nixos failed with "vault I/O
//! error at …/vault/sync-state.toml: No such file or directory" while the
//! daemon's vault sync wrote the same ledger. Both wrote through one
//! deterministic `sync-state.tmp`: the second writer removed the first's live
//! temporary, the first renamed the second's file into place, and the second's
//! rename found nothing. And with no lock between them, a writer could write
//! back a ledger read before the other's change, losing that change.
//!
//! Here two threads, each with a `Vault` of its own on one directory (as two
//! processes have), bump their own object's version 200 times, while a third
//! reads the ledger. Each must see every write succeed, the reader must always
//! parse a ledger, and at the end both versions must be 200: nothing lost.
//!
//! No mocks: the real vault on a real temporary directory. Threads stand in
//! for processes because the lock is per open file, not per process, so two
//! threads with separate opens contend exactly as two processes do.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const BUMPS: u64 = 200;

#[test]
fn two_ledger_writers_and_a_reader_lose_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let credentials = dir.path().join("credentials");
    let mut vault = ah_vault::Vault::open(&credentials);
    vault.create("ledger-concurrency-passphrase").expect("create the vault");

    let ids = [
        ah_vault::object_id("first", "claude"),
        ah_vault::object_id("second", "codex"),
    ];
    let done = Arc::new(AtomicBool::new(false));

    let writers: Vec<_> = ids
        .clone()
        .into_iter()
        .map(|id| {
            let credentials = credentials.clone();
            std::thread::spawn(move || {
                let mut vault = ah_vault::Vault::open(&credentials);
                for version in 1..=BUMPS {
                    vault
                        .set_object_version(&id, version)
                        .unwrap_or_else(|e| panic!("bump {version} of {id} failed: {e}"));
                }
            })
        })
        .collect();

    let reader = {
        let credentials = credentials.clone();
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            let vault = ah_vault::Vault::open(&credentials);
            let mut reads = 0u64;
            while !done.load(Ordering::SeqCst) {
                vault.read_sync_state().unwrap_or_else(|e| panic!("read {reads} failed: {e}"));
                reads += 1;
            }
            reads
        })
    };

    for writer in writers {
        writer.join().expect("a writer panicked");
    }
    done.store(true, Ordering::SeqCst);
    let reads = reader.join().expect("the reader panicked");
    assert!(reads > 0, "the reader ran");

    let ledger = vault.read_sync_state().expect("the final ledger");
    for id in &ids {
        assert_eq!(
            ledger.get(id).map(|state| state.version),
            Some(BUMPS),
            "every bump of {id} is in the ledger: no writer wrote back a stale one"
        );
    }

    // No temporary file is left beside the ledger.
    let leftovers: Vec<_> = std::fs::read_dir(credentials.join("vault"))
        .expect("read the vault dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "no temporary files remain: {leftovers:?}"
    );
}
