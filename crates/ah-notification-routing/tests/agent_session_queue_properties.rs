// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Notification Channel M1 — properties of the per-session queue
//! under arbitrary append / read / coalesce / retract / replace sequences.
//!
//! The example-based tests pin the cases we thought of. This pins the one
//! we did not: the queue's contract is that **read-from-K is always a
//! contiguous suffix of the queue's current order, and no admitted event is
//! ever lost**, no matter how appends, coalescing updates and retractions
//! interleave. Coalescing re-keys an entry to the tail of the id sequence and
//! a retraction appends a second entry there, which is exactly the kind of
//! "clever" behaviour that can silently break resumption, so it is worth a
//! property rather than a handful of examples.
//!
//! M11 added the third kind of change, a **replacement**
//! (`AgentEventQueue::supersede`): a fresh entry at the tail that stands in for
//! a standing correlated one, which is then never handed to a reader again.
//! The suffix property must hold with replaced rows in the table too — for a
//! reader holding a replaced entry's id as well — and a coalescing append, a
//! retraction of the replacement and a retraction of the replaced entry must
//! each keep the queue what the model says. Every entry carrying `supersedes`
//! says which change it was (`supersession`): a retraction says `retraction`
//! and a replacement `replacement`, also once a coalescing append refreshed it
//! and in what `append` returns for that refresh.
//!
//! @tag notifications
//! @tag integration
//! @spec specs/Agent-Notification-Channel.md

#[path = "support/agent_queue_harness.rs"]
mod support;

use ah_notification_routing::{
    AdmissionAllowlist, AdmissionClass, AgentEventQueue, EventId, NO_EVENT_SEEN, NotificationEvent,
    QueueError, SupersessionKind,
};
use proptest::prelude::*;
use support::{QueueHarness, event, kind};

const ORG: &str = "org-1";
const SESSION: &str = "ses_prop";
/// The kinds the property test registers.  Three, so a correlation key can
/// collide on kind as well as on value.
const KINDS: [&str; 3] = ["session.finished", "session.slow", "workflow.landed"];

fn allowlist() -> AdmissionAllowlist {
    let mut allowlist = AdmissionAllowlist::new();
    for raw in KINDS {
        allowlist.register(kind(raw), AdmissionClass::SpawnedSessionProgress);
    }
    allowlist
}

#[derive(Debug, Clone)]
enum Op {
    /// Append `kinds[kind]`, optionally under a correlation key.
    Append {
        kind: usize,
        correlation: Option<u8>,
    },
    /// Retract the entry currently at position `nth % len`.  A no-op on an
    /// empty queue, which is itself worth exercising.
    Retract { nth: usize },
    /// Replace the `nth % len`-th standing correlated entry with a fresh one
    /// for the same condition (M11). With none standing, ask to replace the
    /// entry at `nth % len` anyway and expect a refusal that changes nothing.
    Supersede { nth: usize },
    /// Retract the `nth % len`-th entry that was replaced: it stays replaced,
    /// and no line is added.
    RetractReplaced { nth: usize },
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0usize..KINDS.len(), proptest::option::of(0u8..3))
            .prop_map(|(kind, correlation)| Op::Append { kind, correlation }),
        1 => (0usize..8).prop_map(|nth| Op::Retract { nth }),
        1 => (0usize..8).prop_map(|nth| Op::Supersede { nth }),
        1 => (0usize..8).prop_map(|nth| Op::RetractReplaced { nth }),
    ]
}

/// What the queue is supposed to contain, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ModelEntry {
    kind: usize,
    correlation: Option<u8>,
    summary: String,
    retracted: bool,
    /// `Some(k)` on a retraction event, naming the id it supersedes, and on a
    /// replacement, naming the entry it replaced.
    supersedes: Option<EventId>,
    /// Which of the two an entry carrying `supersedes` is.
    supersession: Option<SupersessionKind>,
}

/// Apply an append to the model, mirroring the documented semantics: a
/// correlated append **refreshes its predecessor where it already sits**,
/// keeping that entry's position (and therefore its id); an uncorrelated
/// append always adds at the tail.
///
/// The model used to move a refreshed entry to the tail, mirroring an
/// implementation that re-keyed it. That cost an attached reader one delivery
/// per refresh — seventeen for one condition in a real review — so refreshes
/// now stay put and only a retraction or a replacement appends.
///
/// A refresh keeps the entry's `supersedes`: on a replacement it is what tells
/// a reader of the replaced line that it no longer stands.
///
/// Only a **standing** entry is refreshed. A withdrawn entry that still holds
/// the correlation releases it and stays withdrawn, and the append is a new
/// entry at the tail: the condition returned. The model used to revive the
/// withdrawn entry where it sat, mirroring an implementation that did; that
/// hid the returning condition from every reader past it and let a second
/// retraction of the same id through (HMSG4).
fn model_append(model: &mut Vec<ModelEntry>, kind: usize, correlation: Option<u8>, step: usize) {
    let summary = format!("step-{step}");
    if let Some(correlation) = correlation {
        if let Some(existing) = model
            .iter_mut()
            .find(|entry| entry.kind == kind && entry.correlation == Some(correlation))
        {
            if !existing.retracted {
                existing.summary = summary;
                return;
            }
            existing.correlation = None;
        }
    }
    model.push(ModelEntry {
        kind,
        correlation,
        summary,
        retracted: false,
        supersedes: None,
        supersession: None,
    });
}

/// Apply a retraction to the model: the entry at `position` is marked, **and**
/// a substrate-composed retraction event naming its id joins the tail, because
/// marking alone never reaches a reader that has already drained the entry.
fn model_retract(model: &mut Vec<ModelEntry>, position: usize, target_id: EventId) {
    if model[position].retracted {
        // Idempotent: a second retraction of the same entry costs no line.
        return;
    }
    let kind = model[position].kind;
    model[position].retracted = true;
    model.push(ModelEntry {
        kind,
        correlation: None,
        summary: format!(
            "retraction: event {target_id} ({}) no longer applies",
            KINDS[kind]
        ),
        retracted: false,
        supersedes: Some(target_id),
        supersession: Some(SupersessionKind::Retraction),
    });
}

/// Apply a replacement to the model: the entry at `position` (id `prior_id`)
/// is never handed to a reader again, and a fresh entry for the same
/// condition, naming it, joins the tail.
fn model_supersede(model: &mut Vec<ModelEntry>, position: usize, prior_id: EventId, step: usize) {
    let replaced = model.remove(position);
    model.push(ModelEntry {
        kind: replaced.kind,
        correlation: replaced.correlation,
        summary: format!("step-{step}"),
        retracted: false,
        supersedes: Some(prior_id),
        supersession: Some(SupersessionKind::Replacement),
    });
}

fn to_model(stored: &NotificationEvent) -> ModelEntry {
    ModelEntry {
        kind: KINDS
            .iter()
            .position(|raw| *raw == stored.kind.as_str())
            .expect("stored kind is one of the registered kinds"),
        correlation: stored
            .correlation_id
            .as_deref()
            .map(|raw| raw.parse::<u8>().expect("correlation keys are the numbers we wrote")),
        summary: stored.summary.clone(),
        retracted: stored.retracted,
        supersedes: stored.supersedes,
        supersession: stored.supersession,
    }
}

async fn run_case(ops: Vec<Op>) -> Result<(), TestCaseError> {
    let harness = QueueHarness::with_allowlist(allowlist()).await;
    let queue: &AgentEventQueue = &harness.queue;
    let mut model: Vec<ModelEntry> = Vec::new();
    // Every id a reader could plausibly hold: the sentinel, plus every id
    // the queue has ever assigned (including ones coalescing has since
    // retired — a reader may well still be holding one of those).
    let mut observed_ids: Vec<EventId> = vec![NO_EVENT_SEEN];
    let mut appended = 0usize;
    let mut retractions = 0usize;
    // The ids of the entries a replacement took out of the reader's view.
    let mut replaced_ids: Vec<EventId> = Vec::new();

    for (step, op) in ops.iter().enumerate() {
        match op {
            Op::Append {
                kind: k,
                correlation,
            } => {
                let mut new_event = event(KINDS[*k], &format!("step-{step}"));
                if let Some(correlation) = correlation {
                    new_event = new_event.with_correlation_id(correlation.to_string());
                }
                let stored = queue
                    .append(ORG, SESSION, new_event)
                    .await
                    .map_err(|error| TestCaseError::fail(format!("append failed: {error}")))?;
                observed_ids.push(stored.id);
                appended += 1;
                model_append(&mut model, *k, *correlation, step);
                // What `append` returns is the stored entry, a refreshed
                // replacement's `supersedes` and `supersession` included.
                let summary = format!("step-{step}");
                let modelled = model
                    .iter()
                    .find(|entry| entry.summary == summary)
                    .expect("the model holds the append");
                prop_assert_eq!(
                    (stored.supersedes, stored.supersession),
                    (modelled.supersedes, modelled.supersession),
                    "append returned a different entry than it stored"
                );
            }
            Op::Retract { nth } => {
                let entries = queue
                    .read_from(ORG, SESSION, NO_EVENT_SEEN)
                    .await
                    .map_err(|error| TestCaseError::fail(format!("read failed: {error}")))?;
                if !entries.is_empty() {
                    let position = nth % entries.len();
                    let target = entries[position].id;
                    let retraction = queue
                        .retract(ORG, SESSION, target)
                        .await
                        .map_err(|error| TestCaseError::fail(format!("retract: {error}")))?;
                    // The retraction event is one more id a reader may be
                    // holding, and the one most likely to expose a resume bug.
                    observed_ids.push(retraction.retraction.id);
                    retractions += 1;
                    model_retract(&mut model, position, target);
                }
            }
            Op::Supersede { nth } => {
                let entries = queue
                    .read_from(ORG, SESSION, NO_EVENT_SEEN)
                    .await
                    .map_err(|error| TestCaseError::fail(format!("read failed: {error}")))?;
                let standing: Vec<usize> = entries
                    .iter()
                    .enumerate()
                    .filter(|(_, stored)| !stored.retracted && stored.correlation_id.is_some())
                    .map(|(position, _)| position)
                    .collect();
                if let Some(&position) = standing.get(nth % standing.len().max(1)) {
                    let prior = &entries[position];
                    let correlation = prior.correlation_id.clone().unwrap_or_default();
                    let replacement = event(prior.kind.as_str(), &format!("step-{step}"))
                        .with_correlation_id(correlation);
                    let done = queue
                        .supersede(ORG, SESSION, prior.id, replacement)
                        .await
                        .map_err(|error| TestCaseError::fail(format!("supersede: {error}")))?;
                    prop_assert_eq!(done.replaced.id, prior.id);
                    prop_assert_eq!(
                        done.replacement.superseded(),
                        Some((prior.id, SupersessionKind::Replacement))
                    );
                    observed_ids.push(done.replacement.id);
                    replaced_ids.push(prior.id);
                    model_supersede(&mut model, position, prior.id, step);
                } else if !entries.is_empty() {
                    // Nothing stands that could be replaced: a retracted entry
                    // or one without a correlation is refused, changing nothing.
                    let target = &entries[nth % entries.len()];
                    let replacement = event(target.kind.as_str(), &format!("step-{step}"))
                        .with_correlation_id(target.correlation_id.clone().unwrap_or_default());
                    let refused = queue.supersede(ORG, SESSION, target.id, replacement).await;
                    prop_assert!(
                        matches!(refused, Err(QueueError::CannotSupersede { .. })),
                        "replacing a non-standing entry was not refused: {:?}",
                        refused
                    );
                }
            }
            Op::RetractReplaced { nth } => {
                if !replaced_ids.is_empty() {
                    let target = replaced_ids[nth % replaced_ids.len()];
                    let again = queue
                        .retract(ORG, SESSION, target)
                        .await
                        .map_err(|error| TestCaseError::fail(format!("retract: {error}")))?;
                    // No new line: the replacement already told every reader.
                    prop_assert_eq!(again.retraction.supersedes, Some(target));
                    prop_assert!(again.superseded.retracted);
                }
            }
        }

        let entries = queue
            .read_from(ORG, SESSION, NO_EVENT_SEEN)
            .await
            .map_err(|error| TestCaseError::fail(format!("read failed: {error}")))?;

        // 1. No admitted event is ever lost: the queue holds exactly the
        //    entries the documented semantics say it should, in order, with
        //    the later payload winning every coalesce.
        let actual: Vec<ModelEntry> = entries.iter().map(to_model).collect();
        prop_assert_eq!(
            &actual,
            &model,
            "queue diverged from the model at step {}",
            step
        );

        // 2. Ids are strictly increasing in the order the reader sees them.
        prop_assert!(
            entries.windows(2).all(|pair| pair[1].id > pair[0].id),
            "ids not increasing: {:?}",
            entries.iter().map(|stored| stored.id).collect::<Vec<_>>()
        );
        prop_assert!(
            entries.iter().all(|stored| stored.id != NO_EVENT_SEEN),
            "the sentinel id was assigned to an event",
        );

        // 2b. No entry is withdrawn twice: whatever appends and retractions
        //     interleave, at most one retraction event names any id (§ "The
        //     sink"; a returning condition is a new entry, HMSG4).
        let mut withdrawn: Vec<EventId> = entries
            .iter()
            .filter(|stored| stored.supersession == Some(SupersessionKind::Retraction))
            .filter_map(|stored| stored.supersedes)
            .collect();
        let named = withdrawn.len();
        withdrawn.sort_unstable();
        withdrawn.dedup();
        prop_assert_eq!(
            withdrawn.len(),
            named,
            "an entry was withdrawn more than once at step {}",
            step
        );

        // 3. For every id a reader could hold, read-from-K is exactly the
        //    contiguous suffix of the current order after K.
        for &resume_from in &observed_ids {
            let tail = queue
                .read_from(ORG, SESSION, resume_from)
                .await
                .map_err(|error| TestCaseError::fail(format!("resume: {error}")))?;
            let expected: Vec<&NotificationEvent> =
                entries.iter().filter(|stored| stored.id > resume_from).collect();
            prop_assert_eq!(
                tail.len(),
                expected.len(),
                "resume from {} returned {} entries, expected {}",
                resume_from,
                tail.len(),
                expected.len()
            );
            for (returned, want) in tail.iter().zip(expected) {
                prop_assert_eq!(
                    returned,
                    want,
                    "resume from {} is not a suffix",
                    resume_from
                );
            }
        }
    }

    // A final sanity check on the model itself, so a model that silently
    // agreed with a broken queue would still be caught: the queue can never
    // hold more entries than there were appends.
    prop_assert!(
        model.len() <= appended + retractions,
        "model grew beyond the number of appends plus retractions: {} > {} + {}",
        model.len(),
        appended,
        retractions
    );
    Ok(())
}

/// Each case opens a real SQLite file, migrates it and runs up to 12
/// statements against it, so the case count is tuned for a couple of seconds
/// of wall time rather than for the default 256. Raise it locally with
/// `PROPTEST_CASES=256`.
///
/// `WithSource` rather than the default `SourceParallel`, because the latter
/// walks for a `lib.rs` / `main.rs` that an integration-test target does not
/// have and warns on every run.
fn proptest_config() -> ProptestConfig {
    ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|raw| raw.parse().ok())
            .unwrap_or(24),
        failure_persistence: Some(Box::new(
            proptest::test_runner::FileFailurePersistence::WithSource("proptest-regressions"),
        )),
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(proptest_config())]

    /// For every id K ever observed, read-from-K returns a contiguous suffix
    /// of the appended order, and no admitted event is ever lost — but for
    /// the entries a replacement stands in for, which no reader is handed
    /// again.
    ///
    /// @tag notifications
    /// @spec specs/Agent-Notification-Channel.md
    #[test]
    fn proptest_queue_read_from_any_id_is_a_suffix(
        ops in proptest::collection::vec(op_strategy(), 1..12)
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");
        runtime.block_on(run_case(ops))?;
    }
}
