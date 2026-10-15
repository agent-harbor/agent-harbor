// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Compactions recorded as session events (Enabled Practices EP16).
//!
//! Every compaction the substrate observes — the ones it triggered and the
//! ones the agent started itself — is one event in the session's durable
//! event log (`session_events`, [`SessionEventStore`]) of kind
//! [`COMPACTION_SESSION_EVENT_KIND`], whose payload is the JSON of a
//! [`CompactionRecord`]: trigger, instructions, start, end, and the context
//! tokens before and after (`specs/Persistent-Agents.md` § "Bounding an
//! Accumulating Agent: Compaction"). Riding the existing log gives a
//! compaction the same per-session ordering, cursor resume and replica
//! independence as every other session event, with no schema of its own.

pub use ah_domain_types::compaction::{
    COMPACTION_SESSION_EVENT_KIND, CompactionRecord, CompactionTrigger,
};

use crate::session_events::{SessionEventError, SessionEventStore};

/// Errors recording or reading compactions.
#[derive(Debug, thiserror::Error)]
pub enum CompactionEventError {
    /// The event log failed.
    #[error(transparent)]
    Store(#[from] SessionEventError),
    /// A stored compaction payload is not a [`CompactionRecord`].
    #[error("session {session_id} event {seq}: malformed compaction payload: {source}")]
    Malformed {
        /// The session.
        session_id: String,
        /// The event's sequence number.
        seq: i64,
        /// Why it did not parse.
        source: serde_json::Error,
    },
    /// The record could not be serialised.
    #[error("serialise compaction record: {0}")]
    Serialise(serde_json::Error),
}

/// Append `record` to `session_id`'s event log; returns its sequence number.
pub async fn record_compaction(
    store: &SessionEventStore<'_>,
    session_id: &str,
    record: &CompactionRecord,
) -> Result<i64, CompactionEventError> {
    let payload = serde_json::to_string(record).map_err(CompactionEventError::Serialise)?;
    Ok(store.append(session_id, COMPACTION_SESSION_EVENT_KIND, Some(&payload)).await?)
}

/// Every compaction recorded for `session_id`, oldest first, with its sequence
/// number. A malformed payload is an error, not skipped: a compaction record
/// that cannot be read is a lost fact about the session's context.
pub async fn compactions(
    store: &SessionEventStore<'_>,
    session_id: &str,
) -> Result<Vec<(i64, CompactionRecord)>, CompactionEventError> {
    let mut out = Vec::new();
    for event in store.read_after(session_id, 0).await? {
        if event.kind != COMPACTION_SESSION_EVENT_KIND {
            continue;
        }
        let payload = event.payload.as_deref().unwrap_or("null");
        let record =
            serde_json::from_str(payload).map_err(|source| CompactionEventError::Malformed {
                session_id: session_id.to_string(),
                seq: event.seq,
                source,
            })?;
        out.push((event.seq, record));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;
    use chrono::{TimeZone, Utc};

    fn record(trigger: CompactionTrigger, instructions: Option<&str>) -> CompactionRecord {
        CompactionRecord {
            agent: "claude_code".to_string(),
            trigger,
            instructions: instructions.map(str::to_string),
            started_at: Utc.with_ymd_and_hms(2026, 10, 13, 1, 0, 0).unwrap(),
            ended_at: Utc.with_ymd_and_hms(2026, 10, 13, 1, 0, 2).unwrap(),
            context_tokens_before: Some(190_000),
            context_tokens_after: Some(4_200),
            remote: false,
        }
    }

    #[tokio::test]
    async fn compactions_round_trip_in_order_among_other_events() {
        let db = Database::open_in_memory().await.unwrap();
        let store = SessionEventStore::new(db.pool());
        store.append("s", "started", None).await.unwrap();
        let manual = record(CompactionTrigger::Manual, Some("keep file references"));
        let auto = record(CompactionTrigger::Auto, None);
        assert_eq!(record_compaction(&store, "s", &manual).await.unwrap(), 2);
        store.append("s", "progress", Some("{}")).await.unwrap();
        assert_eq!(record_compaction(&store, "s", &auto).await.unwrap(), 4);
        record_compaction(&store, "other", &auto).await.unwrap();

        let read = compactions(&store, "s").await.unwrap();
        assert_eq!(read, vec![(2, manual), (4, auto)]);
    }

    #[tokio::test]
    async fn a_malformed_compaction_payload_is_an_error() {
        let db = Database::open_in_memory().await.unwrap();
        let store = SessionEventStore::new(db.pool());
        store
            .append(
                "s",
                COMPACTION_SESSION_EVENT_KIND,
                Some(r#"{"trigger":"sideways"}"#),
            )
            .await
            .unwrap();
        let error = compactions(&store, "s").await.unwrap_err();
        assert!(
            matches!(error, CompactionEventError::Malformed { seq: 1, .. }),
            "{error}"
        );
    }
}
