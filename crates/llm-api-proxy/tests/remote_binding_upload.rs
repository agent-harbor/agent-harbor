// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy host uploads the latest binding of each account to the hub
//! until the hub acknowledges it (milestone EWS10 of
//! `milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § "Push: every collection point to the
//! hub", "Bindings (EWS10 …)").
//!
//! The sender under test is the proxy's real one: the limit reporter of
//! `serve-remote` (`IngestBufferSink` with the proxy host's credentials store,
//! `IngestBufferSink::with_binding_store`), reading the store file
//! `account-bindings.json` that the proxy writes with
//! `ah_credentials::account_bindings::record_account_binding`, the same
//! function `RemoteAccounts::record_binding` calls when it binds a capture
//! session.
//!
//! # Mocks
//!
//! - **A fake hub (`RecordingHub`)** stands in for the Agent Harbor server
//!   behind the `IngestPoster` seam that `ServerClient` implements in
//!   production. It records every batch the sender posts and answers the way
//!   the real ingest route does for a proxy service token: the acknowledgement
//!   names the optional members it stored (`accepted`), and a batch naming an
//!   account twice or carrying more than 500 bindings is refused `400`. It is
//!   justified because the property under test is the *sender's* choice of
//!   what to put in each batch across rounds (what it sends, what it keeps,
//!   what it never resends), which only a receiver that keeps every batch can
//!   observe; the real server stores the newest binding per account and would
//!   hide a resent or duplicated record. The fake also plays a hub older than
//!   EWS10, whose acknowledgement does not name `bindings`, which a current
//!   server cannot be made to do for this member, and a hub that fails a
//!   batch on demand (unreachable, a `5xx`, `429`, or a refusal for good),
//!   which a healthy server never does when asked. The real route and its
//!   credential check are covered by
//!   `crates/ah-rest-server/tests/account_limits_bindings.rs`.
//! - Nothing else: the store file is written to a real temporary directory by
//!   the production writer, and the observations go through the production
//!   buffer and batch builder.

use std::path::Path;
use std::sync::{Arc, Mutex};

use ah_account_limits::{
    LatestBinding, LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind,
    WindowObservation, WindowStatus, WindowValues,
};
use ah_credentials::account_bindings::record_account_binding;
use ah_rest_api_contract::{
    ACCOUNT_LIMIT_BINDINGS_MAX_BATCH, AccountLimitObservationsAck, AccountLimitObservationsBatch,
    batch_member,
};
use futures::future::BoxFuture;
use llm_api_proxy::account_limits::{
    AccountLimitSink, INGEST_BUFFER_CAPACITY, IngestAnswer, IngestBufferSink, IngestPoster,
};

const ACCOUNT_A: &str = "claude:account-A";
const ACCOUNT_B: &str = "codex:account-B";

/// More batches than any round of these tests needs.
const MAX_BATCHES_PER_ROUND: usize = 1_000;

/// The fake hub of the header comment.
#[derive(Debug, Default)]
struct RecordingHub {
    batches: Mutex<Vec<AccountLimitObservationsBatch>>,
    /// Play a hub older than EWS10: it ignores `bindings` and never names
    /// them in `accepted`.
    predates_bindings: Mutex<bool>,
    /// Answer the next batch with this instead of storing it: `Some(Ok(_))`
    /// an HTTP status, `Some(Err(()))` a transport failure.
    next_failure: Mutex<Option<Result<u16, ()>>>,
}

impl RecordingHub {
    fn take(&self) -> Vec<AccountLimitObservationsBatch> {
        std::mem::take(&mut *self.batches.lock().expect("hub"))
    }

    fn set_predates_bindings(&self, predates: bool) {
        *self.predates_bindings.lock().expect("hub") = predates;
    }

    /// Fail the next batch: `Ok(status)` answers that HTTP status,
    /// `Err(())` fails the transport.
    fn fail_next(&self, failure: Result<u16, ()>) {
        *self.next_failure.lock().expect("hub") = Some(failure);
    }
}

impl IngestPoster for RecordingHub {
    fn post<'a>(
        &'a self,
        batch: &'a AccountLimitObservationsBatch,
    ) -> BoxFuture<'a, anyhow::Result<IngestAnswer>> {
        Box::pin(async move {
            {
                let mut batches = self.batches.lock().expect("hub");
                // A sender that never stops posting fails here, not by
                // exhausting the host's memory.
                assert!(
                    batches.len() < MAX_BATCHES_PER_ROUND,
                    "the sender does not stop posting"
                );
                batches.push(batch.clone());
            }
            match self.next_failure.lock().expect("hub").take() {
                Some(Ok(status)) => return Ok(IngestAnswer::Status(status)),
                Some(Err(())) => anyhow::bail!("the hub is unreachable"),
                None => {}
            }
            let predates = *self.predates_bindings.lock().expect("hub");
            if !predates
                && (batch.repeated_binding_account().is_some()
                    || batch.bindings.len() > ACCOUNT_LIMIT_BINDINGS_MAX_BATCH)
            {
                return Ok(IngestAnswer::Status(400));
            }
            let accepted = batch
                .carried_members()
                .into_iter()
                .filter(|member| !(predates && *member == batch_member::BINDINGS))
                .map(str::to_string)
                .collect();
            Ok(IngestAnswer::Acked(AccountLimitObservationsAck {
                acked_through_seq: batch.observations.last().map_or(0, |upload| upload.local_seq),
                clock_skew_ms: 0,
                accepted,
            }))
        })
    }
}

fn binding(reason: &str, decided: bool, at_ms: i64) -> LatestBinding {
    LatestBinding {
        reason: reason.to_string(),
        reset_ordering_decided: decided,
        at_ms,
    }
}

/// One proxy-header window observation of `account_id`, numbered `n`.
fn observation(account_id: &str, n: i64) -> WindowObservation {
    let agent = account_id.split_once(':').map_or("claude", |(agent, _)| agent);
    WindowObservation {
        values: WindowValues {
            account_id: account_id.to_string(),
            agent: agent.to_string(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: WindowKind::Rolling5h,
            scope: String::new(),
            label: None,
            used_percent: Some(n as f64),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(1_000_000 + n),
            window_seconds: None,
            observed_at_ms: 1_000 + n,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: "proxy:token-fixture".into(),
            observation_id: ObservationId::derived(1_000 + n, &n.to_le_bytes()),
        },
        observed_at_raw_ms: 1_000 + n,
        reset_basis: ResetBasis::Absolute,
    }
}

/// The proxy host's limit reporter over `hub`, with the store `dir`.
fn sender(hub: &Arc<RecordingHub>, dir: &Path) -> IngestBufferSink {
    IngestBufferSink::with_poster(hub.clone(), INGEST_BUFFER_CAPACITY)
        .with_binding_store(dir.to_path_buf())
}

/// Every binding the batches carry, as (account, at_ms), in sending order.
fn sent(batches: &[AccountLimitObservationsBatch]) -> Vec<(String, i64)> {
    batches
        .iter()
        .flat_map(|batch| batch.bindings.iter())
        .map(|upload| (upload.account_id.clone(), upload.at_ms))
        .collect()
}

/// No batch names an account twice, and none carries more than the cap.
fn assert_well_formed(batches: &[AccountLimitObservationsBatch]) {
    for batch in batches {
        assert_eq!(
            batch.repeated_binding_account(),
            None,
            "a batch carries at most one binding per account: {:?}",
            batch.bindings
        );
        assert!(batch.bindings.len() <= ACCOUNT_LIMIT_BINDINGS_MAX_BATCH);
    }
}

/// The sender sends the bindings written since the last acknowledged batch,
/// at most one per account (the newest), none already acknowledged, and
/// nothing when none is new; new bindings with no new observation go in a
/// batch of their own.
#[tokio::test]
async fn test_proxy_sends_the_unacknowledged_bindings() {
    let store = tempfile::tempdir().expect("store");
    let hub = Arc::new(RecordingHub::default());
    record_account_binding(store.path(), ACCOUNT_A, binding("policy", true, 1_000))
        .await
        .expect("record A");
    record_account_binding(
        store.path(),
        ACCOUNT_B,
        binding("load_fallback", false, 1_100),
    )
    .await
    .expect("record B");
    let sink = sender(&hub, store.path());

    // Round 1: the first flush carries both accounts' records beside the
    // observation, and the hub acknowledges them.
    sink.record(vec![observation(ACCOUNT_A, 1)]).await.expect("round 1");
    let round = hub.take();
    assert_well_formed(&round);
    assert_eq!(round.len(), 1, "one batch: {round:?}");
    assert_eq!(round[0].observations.len(), 1);
    let mut first = sent(&round);
    first.sort();
    assert_eq!(
        first,
        vec![
            (ACCOUNT_A.to_string(), 1_000),
            (ACCOUNT_B.to_string(), 1_100)
        ],
        "both unacknowledged records are sent, once each"
    );
    let upload = round[0].bindings.iter().find(|b| b.account_id == ACCOUNT_A).expect("A");
    assert_eq!(
        (upload.reason.as_str(), upload.reset_ordering_decided),
        ("policy", true),
        "the record is sent as written"
    );

    // Round 2: no binding is new; the observation goes alone.
    sink.record(vec![observation(ACCOUNT_A, 2)]).await.expect("round 2");
    let round = hub.take();
    assert_eq!(round.len(), 1);
    assert_eq!(round[0].observations.len(), 1);
    assert!(
        sent(&round).is_empty(),
        "acknowledged records are never resent: {round:?}"
    );

    // Nothing new at all: a nudge sends nothing.
    sink.bindings_recorded().await.expect("nudge with nothing new");
    assert!(
        hub.take().is_empty(),
        "nothing is posted when nothing is new"
    );

    // Two newer records of A after the acknowledged round: only the newest is
    // sent, B is not resent, and with no observation buffered the bindings go
    // in a batch of their own.
    record_account_binding(store.path(), ACCOUNT_A, binding("policy", false, 2_000))
        .await
        .expect("record A again");
    record_account_binding(
        store.path(),
        ACCOUNT_A,
        binding("only_account", false, 2_100),
    )
    .await
    .expect("record A a third time");
    sink.bindings_recorded().await.expect("binding-only push");
    let round = hub.take();
    assert_well_formed(&round);
    assert_eq!(round.len(), 1, "one binding-only batch: {round:?}");
    assert!(round[0].observations.is_empty(), "no observation was new");
    assert_eq!(sent(&round), vec![(ACCOUNT_A.to_string(), 2_100)]);
    assert_eq!(round[0].bindings[0].reason, "only_account");

    // Acknowledged: the next observation flush carries none.
    sink.record(vec![observation(ACCOUNT_B, 3)]).await.expect("round 4");
    let round = hub.take();
    assert_eq!(round.len(), 1);
    assert!(
        sent(&round).is_empty(),
        "the acknowledged record is not resent: {round:?}"
    );
}

/// A hub older than EWS10 does not name `bindings` in its acknowledgement,
/// so the proxy keeps the records and sends them again with the next batch,
/// once per flush, until a hub acknowledges them.
#[tokio::test]
async fn an_older_hub_gets_the_bindings_again_until_one_acknowledges_them() {
    let store = tempfile::tempdir().expect("store");
    let hub = Arc::new(RecordingHub::default());
    hub.set_predates_bindings(true);
    record_account_binding(store.path(), ACCOUNT_A, binding("policy", true, 1_000))
        .await
        .expect("record A");
    record_account_binding(store.path(), ACCOUNT_B, binding("policy", false, 1_100))
        .await
        .expect("record B");
    let sink = sender(&hub, store.path());

    sink.record(vec![observation(ACCOUNT_A, 1)]).await.expect("old hub, round 1");
    let round = hub.take();
    assert_eq!(
        round.len(),
        1,
        "sent once in the flush, not retried within it"
    );
    assert_eq!(sent(&round).len(), 2);
    assert_eq!(
        sink.pending(),
        0,
        "the observation was acknowledged all the same"
    );

    sink.record(vec![observation(ACCOUNT_A, 2)]).await.expect("old hub, round 2");
    let round = hub.take();
    assert_eq!(round.len(), 1);
    assert_eq!(
        sent(&round).len(),
        2,
        "unacknowledged, so sent again: {round:?}"
    );

    // The hub is upgraded: it acknowledges them, and they stop.
    hub.set_predates_bindings(false);
    sink.record(vec![observation(ACCOUNT_A, 3)]).await.expect("new hub");
    assert_eq!(sent(&hub.take()).len(), 2);
    sink.record(vec![observation(ACCOUNT_A, 4)]).await.expect("new hub, again");
    assert!(sent(&hub.take()).is_empty(), "acknowledged at last");
}

/// More unacknowledged bindings than one batch may carry go over several
/// batches, each within the cap and none repeated.
#[tokio::test]
async fn more_than_a_batch_of_bindings_is_sent_over_several_batches() {
    let store = tempfile::tempdir().expect("store");
    let hub = Arc::new(RecordingHub::default());
    let total = ACCOUNT_LIMIT_BINDINGS_MAX_BATCH + 7;
    for n in 0..total {
        record_account_binding(
            store.path(),
            &format!("claude:acct-{n:03}"),
            binding("policy", false, 1_000 + n as i64),
        )
        .await
        .expect("record");
    }
    let sink = sender(&hub, store.path());
    sink.bindings_recorded().await.expect("push");
    let round = hub.take();
    assert_well_formed(&round);
    assert_eq!(
        round.len(),
        2,
        "500 and 7: {:?}",
        round.iter().map(|b| b.bindings.len())
    );
    let mut accounts: Vec<String> = sent(&round).into_iter().map(|(account, _)| account).collect();
    accounts.sort();
    accounts.dedup();
    assert_eq!(accounts.len(), total, "every account once");

    sink.bindings_recorded().await.expect("nothing new");
    assert!(hub.take().is_empty());
}

/// The acknowledged state is the process's own: a restarted proxy host sends
/// every record of its store once more, which the hub's newest-wins rule makes
/// a no-op, and then only new ones.
#[tokio::test]
async fn a_restarted_proxy_host_sends_its_records_once_more() {
    let store = tempfile::tempdir().expect("store");
    let hub = Arc::new(RecordingHub::default());
    record_account_binding(store.path(), ACCOUNT_A, binding("policy", true, 1_000))
        .await
        .expect("record A");
    let sink = sender(&hub, store.path());
    sink.bindings_recorded().await.expect("first process");
    assert_eq!(sent(&hub.take()), vec![(ACCOUNT_A.to_string(), 1_000)]);
    drop(sink);

    let restarted = sender(&hub, store.path());
    restarted.bindings_recorded().await.expect("restarted process");
    assert_eq!(sent(&hub.take()), vec![(ACCOUNT_A.to_string(), 1_000)]);
    restarted.bindings_recorded().await.expect("restarted, nothing new");
    assert!(hub.take().is_empty());
}

/// A batch that fails for a while (the hub unreachable, a `5xx`, `429`)
/// stores nothing, so its bindings are sent again with the next flush; only a
/// batch the hub refuses for good settles them, as it drops the observations
/// beside them.
#[tokio::test]
async fn bindings_of_a_failed_batch_are_resent_and_a_refused_one_settles_them() {
    let store = tempfile::tempdir().expect("store");
    let hub = Arc::new(RecordingHub::default());
    record_account_binding(store.path(), ACCOUNT_A, binding("policy", true, 1_000))
        .await
        .expect("record A");
    record_account_binding(store.path(), ACCOUNT_B, binding("policy", false, 1_100))
        .await
        .expect("record B");
    let sink = sender(&hub, store.path());
    let both = vec![
        (ACCOUNT_A.to_string(), 1_000),
        (ACCOUNT_B.to_string(), 1_100),
    ];

    for (round, failure) in [Err(()), Ok(503), Ok(500), Ok(429), Ok(408)].into_iter().enumerate() {
        hub.fail_next(failure);
        assert!(
            sink.bindings_recorded().await.is_err(),
            "round {round}: a failure that may pass is returned"
        );
        let batches = hub.take();
        assert_eq!(
            batches.len(),
            1,
            "round {round}: the flush stops at the failure"
        );
        assert_eq!(sent(&batches), both, "round {round}: both records are sent");
    }

    // The failures stored nothing, so the next flush sends both once more,
    // and the hub acknowledges them.
    sink.bindings_recorded().await.expect("the hub answers again");
    assert_eq!(sent(&hub.take()), both, "kept through the failures");
    sink.bindings_recorded().await.expect("nothing new");
    assert!(hub.take().is_empty(), "acknowledged");

    // A batch refused for good settles its bindings (and drops its
    // observation): retried, it would be refused again. The observation
    // waits in the buffer after a failure that may pass, then goes with the
    // new record of A, which the proxy announces as `record_binding` does.
    hub.fail_next(Ok(503));
    assert!(sink.record(vec![observation(ACCOUNT_A, 1)]).await.is_err());
    assert!(sent(&hub.take()).is_empty(), "nothing new to send yet");
    assert_eq!(sink.pending(), 1, "the observation waits");
    record_account_binding(store.path(), ACCOUNT_A, binding("policy", false, 2_000))
        .await
        .expect("record A again");
    hub.fail_next(Ok(403));
    assert!(
        sink.bindings_recorded().await.is_err(),
        "the refusal is returned"
    );
    let refused = hub.take();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].observations.len(), 1);
    assert_eq!(sent(&refused), vec![(ACCOUNT_A.to_string(), 2_000)]);
    assert_eq!(sink.pending(), 0, "the refused observation is dropped");
    sink.bindings_recorded().await.expect("nothing to resend");
    assert!(hub.take().is_empty(), "a refused binding is not resent");
}
