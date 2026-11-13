// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! Task-Resource-Management **M11** — multi-process session-fence verification
//! (§8.2, closing M8's live-sink gap).
//!
//! `e2e_session_fence_rejects_partitioned_agent_writes_multiprocess`
//!
//! Two **genuinely separate OS processes** (spawned `ah-session-fence-probe`
//! binaries, not in-process threads) share the §8.2 fence through a single
//! on-disk SQLite database and the REAL authoritative-output sink
//! ([`SessionEventStore::append_session_fenced`] over the durable
//! [`SessionEpochStore`]). The scenario:
//!
//!   1. The original ("partitioned") instance writes at epoch 0 — admitted.
//!   2. A restart bumps the durable session epoch to 1 (a third process).
//!   3. The partitioned-but-live instance writes AGAIN at its stale epoch 0 —
//!      **rejected at the live sink** in a separate process from the one that
//!      bumped the epoch. Nothing lands.
//!   4. The replacement writes at the bumped epoch 1 — admitted.
//!
//! The durable log ends with exactly the two admitted events and none of the
//! zombie's. This runs on macOS: it is a pure DB + process-spawn test with no
//! cloud or Linux-only substrate.

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

use ah_local_db::{Database, PoolConfig, SessionEpoch, SessionEpochStore, SessionEventStore};

/// One probe process invocation. Returns `(exit_ok, stdout_trimmed)`.
fn run_probe(
    db_url: &str,
    session: &str,
    role: &str,
    epoch: Option<i64>,
    payload: Option<&str>,
) -> (bool, String) {
    let exe = env!("CARGO_BIN_EXE_ah-session-fence-probe");
    let mut cmd = Command::new(exe);
    cmd.env("AH_PROBE_DB", db_url)
        .env("AH_PROBE_SESSION", session)
        .env("AH_PROBE_ROLE", role);
    if let Some(e) = epoch {
        cmd.env("AH_PROBE_EPOCH", e.to_string());
    }
    if let Some(p) = payload {
        cmd.env("AH_PROBE_PAYLOAD", p);
    }
    let out = cmd.reliable_output().expect("spawn ah-session-fence-probe");
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !stderr.trim().is_empty() {
        eprintln!("[probe {role}] stderr: {stderr}");
    }
    (out.status.success(), stdout)
}

#[tokio::test]
async fn e2e_session_fence_rejects_partitioned_agent_writes_multiprocess() {
    // A shared on-disk SQLite DB the child processes all open.
    let tmp = std::env::temp_dir().join(format!(
        "ah-m11-fence-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&tmp);
    let db_url = format!("sqlite:{}", tmp.display());
    let session = "sess-multiproc-A";

    // Create the DB + run migrations up front (the parent controls the schema;
    // the children then open the same file).
    {
        let db = Database::open(&db_url, &PoolConfig::default()).await.expect("open shared db");
        // A fresh session starts at INITIAL.
        let epochs = SessionEpochStore::new(db.pool());
        assert_eq!(
            epochs.current(session).await.unwrap(),
            SessionEpoch::INITIAL
        );
    }

    // (1) The original instance (process A) writes at epoch 0 — admitted.
    let (ok, out) = run_probe(
        &db_url,
        session,
        "write",
        Some(0),
        Some(r#"{"who":"original","n":0}"#),
    );
    assert!(ok, "original-epoch write should succeed, got {out:?}");
    assert!(
        out.starts_with("ADMITTED"),
        "original write admitted, got {out:?}"
    );

    // (2) Restart bumps the durable session epoch to 1 (process B — the restart
    //     coordinator's fence step, running in its own process).
    let (ok, out) = run_probe(&db_url, session, "bump", None, None);
    assert!(ok, "bump should succeed, got {out:?}");
    assert_eq!(out, "EPOCH 1", "restart bumps the durable epoch to 1");

    // (3) The partitioned-but-LIVE original instance (process C, a distinct OS
    //     process from the one that bumped) tries to publish AGAIN at its stale
    //     epoch 0. It is fenced at the live sink — nothing lands.
    let (ok, out) = run_probe(
        &db_url,
        session,
        "write",
        Some(0),
        Some(r#"{"who":"ZOMBIE","n":99}"#),
    );
    assert!(
        !ok,
        "the stale-epoch (fenced) write must exit non-zero, got {out:?}"
    );
    assert_eq!(
        out, "REJECTED",
        "the partitioned instance's write is rejected, got {out:?}"
    );

    // (4) The replacement (process D) writes at the bumped epoch 1 — admitted.
    let (ok, out) = run_probe(
        &db_url,
        session,
        "write",
        Some(1),
        Some(r#"{"who":"replacement","n":1}"#),
    );
    assert!(ok, "replacement-epoch write should succeed, got {out:?}");
    assert!(
        out.starts_with("ADMITTED"),
        "replacement write admitted, got {out:?}"
    );

    // The durable authoritative log (read back in the parent process) contains
    // exactly the two admitted events and NONE of the zombie's — the split-brain
    // hazard the fence prevents, demonstrated across real processes.
    let db = Database::open(&db_url, &PoolConfig::default()).await.expect("reopen shared db");
    let events = SessionEventStore::new(db.pool());
    let all = events.read_after(session, 0).await.unwrap();
    assert_eq!(
        all.len(),
        2,
        "exactly two admitted authoritative writes landed; got {all:?}"
    );
    assert!(
        all.iter().all(|e| e.payload.as_deref() != Some(r#"{"who":"ZOMBIE","n":99}"#)),
        "the partitioned zombie's write must never appear in the durable log; got {all:?}"
    );
    assert!(
        all.iter().any(|e| e.payload.as_deref() == Some(r#"{"who":"original","n":0}"#)),
        "the original pre-restart write is present"
    );
    assert!(
        all.iter()
            .any(|e| e.payload.as_deref() == Some(r#"{"who":"replacement","n":1}"#)),
        "the replacement's post-restart write is present"
    );

    // Cleanup (best-effort).
    drop(db);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(Path::new(&format!("{}{}", tmp.display(), suffix)));
    }
}
