// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's call records (`specs/Voice-Channel.md` § Records;
//! `specs/REST-Service/API.md` `GET /api/v1/voice/call-records`).
//!
//! The rings and the calls live in memory ([`crate::voice_rings::RingStore`],
//! [`crate::voice_engine::VoiceEngine`]). The recorder, one task per hub
//! ([`spawn_recorder`]), keeps each call request's and urgent call's record:
//!
//! - when it starts ringing: its kind, title, origin and ring time;
//! - when the ring ends: the outcome and the surface that gave it, and, for an
//!   answer, the call it opened;
//! - while that call runs and after: its decisions, its end reason and time,
//!   and its verdicts' states, from the call's engine frames.
//!
//! It writes the whole record to the store (`ah_local_db::CallRecordStore`)
//! on each change, so a restart keeps it; the store keeps the newer of two
//! writes. On a hosted server each write and read runs in the organization's
//! signed tenant transaction (`CallRecordStore::for_database`), as the forced
//! row-level security on `voice_call_records` requires
//! (`specs/Hosted-Tenant-Isolation.md` § Call records).
//!
//! The recorder follows a call through a receiver of its frames only, never the
//! call itself, so it stops once the engine forgets the call. A verdict
//! answered after that, or after a restart, is not recorded here.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_local_db::{CallRecordStore, Database, StoredCallRecord};
use chrono::{DateTime, TimeZone as _, Utc};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::voice_engine::{CallFrame, VoiceCalls};
use crate::voice_rings::{CallOrigin, RingEvent, RingKind, RingOutcome};

/// The most spoken turns a record keeps; a longer call keeps its first ones.
const MAX_TURNS: usize = 2000;

/// How long the recorder waits for the engine to bind an answered call.
const BIND_WAIT: Duration = Duration::from_secs(10);

type Key = (String, String);

/// The records the recorder keeps in memory while it writes them.
#[derive(Default)]
struct Records {
    by_ring: Mutex<HashMap<Key, StoredCallRecord>>,
    /// The last `updated_at_ms` given, so each write is newer than the last.
    clock: Mutex<i64>,
}

impl Records {
    fn tick(&self) -> i64 {
        let mut last = self.clock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *last = Utc::now().timestamp_millis().max(*last + 1);
        *last
    }

    /// Changes the record `key` with `change`, and returns the copy to write,
    /// or `None` for a ring the recorder never saw start.
    fn change(
        &self,
        key: &Key,
        change: impl FnOnce(&mut StoredCallRecord),
    ) -> Option<StoredCallRecord> {
        let now = self.tick();
        let mut records = self.by_ring.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let record = records.get_mut(key)?;
        change(record);
        record.updated_at_ms = now;
        Some(record.clone())
    }
}

/// Starts the hub's recorder of call records.
pub fn spawn_recorder(
    database: Arc<Database>,
    calls: Arc<VoiceCalls>,
) -> tokio::task::JoinHandle<()> {
    let mut changes = calls.rings.changes();
    let records = Arc::new(Records::default());
    tokio::spawn(async move {
        loop {
            let change = match changes.recv().await {
                Ok(change) => change,
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "the call recorder missed ring changes");
                    continue;
                }
                Err(RecvError::Closed) => return,
            };
            let tenant = change.tenant;
            match change.event {
                RingEvent::RingStarted { ring } => {
                    let now = records.tick();
                    let origin = calls.rings.origin(&tenant, &ring.ring_id);
                    let brief = calls.rings.brief(&tenant, &ring.ring_id);
                    let record = StoredCallRecord {
                        org_id: tenant.clone(),
                        record_id: ring.ring_id.clone(),
                        kind: kind_name(ring.kind).to_string(),
                        call_id: None,
                        title: ring.title.clone(),
                        outcome: None,
                        answered_on: None,
                        end_reason: None,
                        origin_json: origin.as_ref().map(|origin| origin_json(origin).to_string()),
                        decisions_json: "[]".to_string(),
                        verdicts_json: "[]".to_string(),
                        details_json: details_json(&ring, brief.as_deref()).to_string(),
                        urgent_mark: None,
                        transcript_json: "[]".to_string(),
                        rang_at_ms: now,
                        answered_at_ms: None,
                        ended_at_ms: None,
                        updated_at_ms: now,
                    };
                    records
                        .by_ring
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert((tenant, ring.ring_id), record.clone());
                    write(&database, record).await;
                }
                RingEvent::RingUpdated { .. } | RingEvent::Display { .. } => {}
                RingEvent::RingEnded {
                    ring_id,
                    outcome,
                    by,
                } => {
                    let key = (tenant.clone(), ring_id.clone());
                    let answered = (outcome == RingOutcome::Answered)
                        .then(|| calls.rings.answered(&tenant, &ring_id))
                        .flatten();
                    let at = Utc::now().timestamp_millis();
                    let Some(record) = records.change(&key, |record| {
                        record.outcome = Some(outcome_name(outcome).to_string());
                        record.answered_on = by.as_ref().map(|surface| surface.label.clone());
                        match &answered {
                            Some(answered) => {
                                record.call_id = Some(answered.call_id.clone());
                                record.answered_at_ms = Some(at);
                            }
                            None => record.ended_at_ms = Some(at),
                        }
                    }) else {
                        continue;
                    };
                    write(&database, record).await;
                    if let Some(answered) = answered {
                        tokio::spawn(follow(
                            Arc::clone(&database),
                            Arc::clone(&calls),
                            Arc::clone(&records),
                            key,
                            answered.call_id,
                        ));
                    }
                }
            }
        }
    })
}

/// Follows the answered call `call_id`'s engine frames into its record.
async fn follow(
    database: Arc<Database>,
    calls: Arc<VoiceCalls>,
    records: Arc<Records>,
    key: Key,
    call_id: String,
) {
    // The engine binds the answered call just after the answer.
    let deadline = tokio::time::Instant::now() + BIND_WAIT;
    let (past, mut live) = loop {
        if let Some(call) = calls.engine.call(&key.0, &call_id) {
            // Only the receiver is kept: holding the call would keep it, and
            // this task, alive after the engine forgets it.
            break call.subscribe();
        }
        if tokio::time::Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    for frame in past {
        apply(&database, &records, &key, &frame).await;
    }
    loop {
        match live.recv().await {
            Ok(frame) => apply(&database, &records, &key, &frame).await,
            Err(RecvError::Lagged(missed)) => {
                tracing::warn!(missed, call = %call_id, "the call recorder missed call frames");
            }
            Err(RecvError::Closed) => return,
        }
    }
}

/// Records what `frame` changes: a decision, the end, a verdict's state.
async fn apply(database: &Database, records: &Records, key: &Key, frame: &CallFrame) {
    let at = Utc::now().timestamp_millis();
    let record = match frame.event.as_str() {
        "decision" => records.change(key, |record| {
            let mut decisions = json_array(&record.decisions_json);
            decisions.push(frame.data.clone());
            record.decisions_json = Value::Array(decisions).to_string();
        }),
        "transcript" => {
            let (Some(role), Some(turn)) =
                (frame.data["role"].as_str(), frame.data["turn"].as_u64())
            else {
                return;
            };
            let mut kept =
                json!({ "role": role, "turn": turn, "text": frame.data["text"].clone() });
            if let Some(kind) = frame.data["kind"].as_str() {
                kept["kind"] = json!(kind);
            }
            records.change(key, |record| {
                let mut turns = json_array(&record.transcript_json);
                // A turn the engine sends again (a correction) replaces the first.
                match turns.iter().position(|t| t["role"] == role && t["turn"] == turn) {
                    Some(at) => turns[at] = kept,
                    None if turns.len() < MAX_TURNS => turns.push(kept),
                    None => return,
                }
                record.transcript_json = Value::Array(turns).to_string();
            })
        }
        "ended" => records.change(key, |record| {
            record.end_reason = frame.data["reason"].as_str().map(str::to_string);
            record.ended_at_ms = Some(at);
        }),
        "verdict" => {
            let Some(n) = frame.data["n"].as_u64() else {
                return;
            };
            // Its number, state, text and confidence: what the call's page shows.
            let mut kept = serde_json::Map::new();
            for field in ["n", "state", "text", "confidence"] {
                if !frame.data[field].is_null() {
                    kept.insert(field.into(), frame.data[field].clone());
                }
            }
            let kept = Value::Object(kept);
            records.change(key, |record| {
                let mut verdicts = json_array(&record.verdicts_json);
                match verdicts.iter_mut().find(|verdict| verdict["n"] == n) {
                    Some(verdict) => *verdict = kept,
                    None => verdicts.push(kept),
                }
                verdicts.sort_by_key(|verdict| verdict["n"].as_u64());
                record.verdicts_json = Value::Array(verdicts).to_string();
            })
        }
        _ => return,
    };
    if let Some(record) = record {
        write(database, record).await;
    }
}

async fn write(database: &Database, record: StoredCallRecord) {
    if let Err(error) = CallRecordStore::for_database(database).upsert(&record).await {
        tracing::warn!(%error, record = %record.record_id, "the call record was not written");
    }
}

fn json_array(text: &str) -> Vec<Value> {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
}

fn kind_name(kind: RingKind) -> &'static str {
    match kind {
        RingKind::CallRequest => "call_request",
        RingKind::UrgentCall => "urgent_call",
    }
}

fn outcome_name(outcome: RingOutcome) -> &'static str {
    match outcome {
        RingOutcome::Answered => "answered",
        RingOutcome::Declined => "declined",
        RingOutcome::Later => "later",
        RingOutcome::TextMe => "text_me",
        RingOutcome::Unanswered => "unanswered",
    }
}

/// The ring's details the history and the call's page show: its situation,
/// its brief, and an urgent call's reason, urgency and Why now; absent ones are
/// left out.
fn details_json(ring: &crate::voice_rings::Ring, brief: Option<&str>) -> Value {
    let mut details = serde_json::Map::new();
    details.insert("situation".into(), json!(ring.situation));
    if let Some(brief) = brief {
        details.insert("brief".into(), json!(brief));
    }
    for (key, value) in [
        ("reason", &ring.reason),
        ("urgency", &ring.urgency),
        ("whyNow", &ring.why_now),
    ] {
        if let Some(value) = value {
            details.insert(key.into(), json!(value));
        }
    }
    Value::Object(details)
}

/// An origin as API.md's `origin` names it.
fn origin_json(origin: &CallOrigin) -> Value {
    match origin {
        CallOrigin::Conversation(id) => json!({ "conversation": id }),
        CallOrigin::Session(id) => json!({ "session": id }),
    }
}

fn time(ms: i64) -> Option<String> {
    Utc.timestamp_millis_opt(ms).single().map(|at: DateTime<Utc>| at.to_rfc3339())
}

/// A record as `GET /api/v1/voice/call-records` lists it.
pub fn record_json(record: &StoredCallRecord) -> Value {
    let parsed = |text: &Option<String>| {
        text.as_deref().and_then(|text| serde_json::from_str::<Value>(text).ok())
    };
    let details = serde_json::from_str::<Value>(&record.details_json).unwrap_or_else(|_| json!({}));
    json!({
        "recordId": record.record_id,
        "kind": record.kind,
        "title": record.title,
        "callId": record.call_id,
        "outcome": record.outcome,
        "answeredOn": record.answered_on,
        "endReason": record.end_reason,
        "origin": parsed(&record.origin_json),
        "decisions": json_array(&record.decisions_json),
        "verdicts": json_array(&record.verdicts_json),
        "transcript": json_array(&record.transcript_json),
        "brief": details.get("brief"),
        "rangAt": time(record.rang_at_ms),
        "answeredAt": record.answered_at_ms.and_then(time),
        "endedAt": record.ended_at_ms.and_then(time),
        "situation": details.get("situation"),
        "reason": details.get("reason"),
        "urgency": details.get("urgency"),
        "whyNow": details.get("whyNow"),
        "urgentMark": record.urgent_mark,
    })
}
