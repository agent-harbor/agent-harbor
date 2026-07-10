// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task-Resource-Management **M11** multi-process session-fence probe.
//!
//! A tiny real process that opens a **shared on-disk** AH database and drives the
//! REAL §8.2 authoritative-output sink
//! ([`ah_local_db::SessionEventStore::append_session_fenced`]) against the REAL
//! durable per-session execution-epoch store ([`ah_local_db::SessionEpochStore`]).
//! It exists so the `e2e_session_fence_rejects_partitioned_agent_writes_multiprocess`
//! verification can run **two genuinely separate OS processes** that share the
//! fence through the same DB file — the multi-process split-brain surface, not a
//! single-process fake.
//!
//! Roles (env `AH_PROBE_ROLE`):
//! - `bump` — bump the session's durable epoch; prints `EPOCH <n>`.
//! - `write` — attempt an authoritative append at `AH_PROBE_EPOCH`; prints
//!   `ADMITTED <seq>` if the effect's epoch is current, or `REJECTED` if it is
//!   fenced (stale).
//! - `current` — print the session's current durable epoch as `EPOCH <n>`.
//!
//! Env:
//! - `AH_PROBE_DB` — the shared `sqlite:<path>` URL (required).
//! - `AH_PROBE_SESSION` — the session id (required).
//! - `AH_PROBE_EPOCH` — the effect epoch for `write` (required for `write`).
//! - `AH_PROBE_PAYLOAD` — the durable payload for `write` (optional).

use std::io::Write;
use std::process::ExitCode;

use ah_local_db::{
    Database, EffectKind, PoolConfig, SessionEpoch, SessionEpochStore, SessionEventStore,
};

/// Write a line to stdout via a locked handle (the workspace bans the
/// `print!`/`println!` macros — see `specs/Public/Logging-Guidelines.md`).
fn say(msg: &str) {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = writeln!(lock, "{msg}");
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(e) => {
            let stderr = std::io::stderr();
            let mut lock = stderr.lock();
            let _ = writeln!(lock, "PROBE-ERROR: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> anyhow::Result<ExitCode> {
    let db_url = std::env::var("AH_PROBE_DB")
        .map_err(|_| anyhow::anyhow!("AH_PROBE_DB (sqlite:<path>) must be set"))?;
    let session = std::env::var("AH_PROBE_SESSION")
        .map_err(|_| anyhow::anyhow!("AH_PROBE_SESSION must be set"))?;
    let role = std::env::var("AH_PROBE_ROLE").unwrap_or_default();

    // Open the SAME on-disk database the sibling processes share. `Database::open`
    // runs migrations under a cross-process migration lock, so several probes
    // opening the same file concurrently is safe.
    let db = Database::open(&db_url, &PoolConfig::default()).await?;
    let epochs = SessionEpochStore::new(db.pool());

    match role.as_str() {
        "bump" => {
            let e = epochs.bump(&session).await?;
            say(&format!("EPOCH {}", e.value()));
            Ok(ExitCode::SUCCESS)
        }
        "current" => {
            let e = epochs.current(&session).await?;
            say(&format!("EPOCH {}", e.value()));
            Ok(ExitCode::SUCCESS)
        }
        "write" => {
            let epoch_raw: i64 = std::env::var("AH_PROBE_EPOCH")
                .map_err(|_| anyhow::anyhow!("AH_PROBE_EPOCH must be set for role=write"))?
                .parse()?;
            let payload = std::env::var("AH_PROBE_PAYLOAD").ok();
            let events = SessionEventStore::new(db.pool());
            let decision = events
                .append_session_fenced(
                    &epochs,
                    &session,
                    SessionEpoch::new(epoch_raw),
                    EffectKind::DurableSessionOutput,
                    "result",
                    payload.as_deref(),
                )
                .await?;
            match decision {
                Some(seq) => {
                    say(&format!("ADMITTED {seq}"));
                    Ok(ExitCode::SUCCESS)
                }
                None => {
                    say("REJECTED");
                    // A rejected (fenced) write is the expected outcome for a
                    // stale instance; exit non-zero so the parent can also branch
                    // on the process exit status if it prefers.
                    Ok(ExitCode::from(3))
                }
            }
        }
        other => Err(anyhow::anyhow!(
            "unknown AH_PROBE_ROLE {other:?}; expected bump | current | write"
        )),
    }
}
