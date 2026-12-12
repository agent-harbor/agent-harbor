// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy host uploads the latest binding of each account to the hub
//! until the hub acknowledges it (milestone EWS10 of
//! `milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § "Push: every collection point to the
//! hub", "Bindings (EWS10 …)").
//!
//! The sender under test is the proxy's real one: the limit-observation
//! outbox of `serve-remote` (`LimitObservationOutbox`, LSM8-D14, with the
//! proxy host's credentials store as `LimitOutboxConfig::binding_store`, which
//! holds the `BindingOutbox`), reading the store file `account-bindings.json`
//! that the proxy writes with
//! `ah_credentials::account_bindings::record_account_binding`, the same
//! function `RemoteAccounts::record_binding` calls when it binds a capture
//! session. The outbox posts from its own task on a cadence (an early flush
//! within 2 s of a recorded binding or of a start with records, a regular one
//! every 15 s, a retry 1 s after a failed post, doubling), so each test runs
//! on tokio's paused clock and a "round" is a stretch of that clock: what
//! the hub received in it is what the outbox sent.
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
//!   server cannot be made to do for this member, and a hub that fails
//!   batches on demand (unreachable, a `5xx`, `429`, `408`, or a refusal for
//!   good), which a healthy server never does when asked; and it answers at
//!   once, so the paused clock measures the outbox's own cadence. The real route and its
//!   credential check are covered by
//!   `crates/ah-rest-server/tests/account_limits_bindings.rs`.
//! - Nothing else: the store file is written to a real temporary directory by
//!   the production writer, and the observations go through the production
//!   outbox's queue and batch builder.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
use llm_api_proxy::account_limits::{AccountLimitSink, IngestAnswer, IngestPoster};
use llm_api_proxy::remote::limit_outbox::{LimitObservationOutbox, LimitOutboxConfig};

const ACCOUNT_A: &str = "claude:account-A";
const ACCOUNT_B: &str = "codex:account-B";

/// More batches than any round of these tests needs.
const MAX_BATCHES_PER_ROUND: usize = 1_000;

/// Long enough for the flush a test is waiting for (an early one within 2 s,
/// a regular one within 15 s) and shorter than the next regular tick after
/// it, on the paused clock.
const ONE_FLUSH: Duration = Duration::from_secs(1);
const FLUSH_INTERVAL: Duration = Duration::from_secs(15);
/// Long enough for several regular ticks: what was settled stays settled.
const QUIET: Duration = Duration::from_secs(60);

/// The fake hub of the header comment.
#[derive(Debug, Default)]
struct RecordingHub {
    batches: Mutex<Vec<AccountLimitObservationsBatch>>,
    /// Play a hub older than EWS10: it ignores `bindings` and never names
    /// them in `accepted`.
    predates_bindings: Mutex<bool>,
    /// Answer the next batches with these instead of storing them, in order:
    /// `Ok(_)` an HTTP status, `Err(())` a transport failure.
    failures: Mutex<VecDeque<Result<u16, ()>>>,
}

impl RecordingHub {
    fn take(&self) -> Vec<AccountLimitObservationsBatch> {
        std::mem::take(&mut *self.batches.lock().expect("hub"))
    }

    fn set_predates_bindings(&self, predates: bool) {
        *self.predates_bindings.lock().expect("hub") = predates;
    }

    /// Fail the next batches, one failure each: `Ok(status)` answers that
    /// HTTP status, `Err(())` fails the transport.
    fn fail_next(&self, failures: impl IntoIterator<Item = Result<u16, ()>>) {
        self.failures.lock().expect("hub").extend(failures);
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
            match self.failures.lock().expect("hub").pop_front() {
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

/// The proxy host's limit outbox over `hub`, with the store `dir`, as
/// `serve-remote` starts it (no state directory: nothing is kept across
/// a restart but the store itself).
fn sender(hub: &Arc<RecordingHub>, dir: &Path) -> Arc<LimitObservationOutbox> {
    let mut config = LimitOutboxConfig::new();
    config.flush_interval = FLUSH_INTERVAL;
    config.binding_store = Some(dir.to_path_buf());
    LimitObservationOutbox::start(hub.clone(), config)
}

/// Every binding the batches carry, as (account, at_ms), in sending order.
fn sent(batches: &[AccountLimitObservationsBatch]) -> Vec<(String, i64)> {
    batches
        .iter()
        .flat_map(|batch| batch.bindings.iter())
        .map(|upload| (upload.account_id.clone(), upload.at_ms))
        .collect()
}

/// `sent`, sorted: the bindings of a round regardless of their order.
fn sent_sorted(batches: &[AccountLimitObservationsBatch]) -> Vec<(String, i64)> {
    let mut bindings = sent(batches);
    bindings.sort();
    bindings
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

/// What the hub received in the next `span` of the paused clock.
async fn round(hub: &RecordingHub, span: Duration) -> Vec<AccountLimitObservationsBatch> {
    tokio::time::sleep(span).await;
    hub.take()
}

/// The sender sends the bindings written since the last acknowledged batch,
/// at most one per account (the newest), none already acknowledged, and
/// nothing when none is new; new bindings with no new observation go in a
/// batch of their own.
#[tokio::test(start_paused = true)]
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
    // observation, once each, and the hub acknowledges them.
    sink.record(vec![observation(ACCOUNT_A, 1)]).await.expect("round 1");
    let round_1 = round(&hub, ONE_FLUSH).await;
    assert_well_formed(&round_1);
    assert_eq!(round_1.len(), 1, "one batch: {round_1:?}");
    assert_eq!(round_1[0].observations.len(), 1);
    assert_eq!(
        sent_sorted(&round_1),
        vec![
            (ACCOUNT_A.to_string(), 1_000),
            (ACCOUNT_B.to_string(), 1_100)
        ],
        "both unacknowledged records are sent, once each"
    );
    let upload = round_1[0].bindings.iter().find(|b| b.account_id == ACCOUNT_A).expect("A");
    assert_eq!(
        (upload.reason.as_str(), upload.reset_ordering_decided),
        ("policy", true),
        "the record is sent as written"
    );

    // Round 2: no binding is new; the observation goes alone.
    sink.record(vec![observation(ACCOUNT_A, 2)]).await.expect("round 2");
    let round_2 = round(&hub, FLUSH_INTERVAL + ONE_FLUSH).await;
    assert_eq!(round_2.len(), 1, "{round_2:?}");
    assert_eq!(round_2[0].observations.len(), 1);
    assert!(
        sent(&round_2).is_empty(),
        "acknowledged records are never resent: {round_2:?}"
    );

    // Nothing new at all: a nudge sends nothing, now or at a later tick.
    sink.bindings_recorded().await.expect("nudge with nothing new");
    assert!(
        round(&hub, QUIET).await.is_empty(),
        "nothing is posted when nothing is new"
    );

    // Two newer records of A after the acknowledged round: only the newest is
    // sent, B is not resent, and with no observation pending the bindings go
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
    let round_3 = round(&hub, ONE_FLUSH).await;
    assert_well_formed(&round_3);
    assert_eq!(round_3.len(), 1, "one binding-only batch: {round_3:?}");
    assert!(round_3[0].observations.is_empty(), "no observation was new");
    assert_eq!(sent(&round_3), vec![(ACCOUNT_A.to_string(), 2_100)]);
    assert_eq!(round_3[0].bindings[0].reason, "only_account");

    // Acknowledged: the next observation flush carries none.
    sink.record(vec![observation(ACCOUNT_B, 3)]).await.expect("round 4");
    let round_4 = round(&hub, FLUSH_INTERVAL + ONE_FLUSH).await;
    assert_eq!(round_4.len(), 1, "{round_4:?}");
    assert_eq!(round_4[0].observations.len(), 1);
    assert!(
        sent(&round_4).is_empty(),
        "the acknowledged record is not resent: {round_4:?}"
    );
}

/// A hub older than EWS10 does not name `bindings` in its acknowledgement,
/// so the proxy keeps the records and sends them again with the next batch,
/// once per flush, until a hub acknowledges them.
#[tokio::test(start_paused = true)]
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
    let round_1 = round(&hub, ONE_FLUSH).await;
    assert_eq!(
        round_1.len(),
        1,
        "sent once in the flush, not retried within it: {round_1:?}"
    );
    assert_eq!(sent(&round_1).len(), 2);
    assert_eq!(
        sink.snapshot().buffered,
        0,
        "the observation was acknowledged all the same"
    );

    // Every regular flush sends them again, once.
    for tick in 0..2 {
        let again = round(&hub, FLUSH_INTERVAL).await;
        assert_eq!(again.len(), 1, "tick {tick}: one post per flush: {again:?}");
        assert_eq!(
            sent_sorted(&again),
            sent_sorted(&round_1),
            "tick {tick}: unacknowledged, so sent again"
        );
    }

    // The hub is upgraded: it acknowledges them, and they stop.
    hub.set_predates_bindings(false);
    assert_eq!(sent(&round(&hub, FLUSH_INTERVAL).await).len(), 2);
    assert!(round(&hub, QUIET).await.is_empty(), "acknowledged at last");
}

/// More unacknowledged bindings than one batch may carry go over several
/// batches, each within the cap and none repeated.
#[tokio::test(start_paused = true)]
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
    let batches = round(&hub, ONE_FLUSH).await;
    assert_well_formed(&batches);
    assert_eq!(
        batches.len(),
        2,
        "500 and 7: {:?}",
        batches.iter().map(|b| b.bindings.len()).collect::<Vec<_>>()
    );
    let mut accounts: Vec<String> =
        sent(&batches).into_iter().map(|(account, _)| account).collect();
    accounts.sort();
    accounts.dedup();
    assert_eq!(accounts.len(), total, "every account once");
    assert_eq!(sent(&batches).len(), total, "none repeated");

    sink.bindings_recorded().await.expect("nothing new");
    assert!(round(&hub, QUIET).await.is_empty());
}

/// The same against a hub older than EWS10, which acknowledges none of
/// them: each flush still sends every account once over its batches and then
/// stops (an unacknowledged record is not offered twice in one flush), and
/// the next flush sends them all once more.
#[tokio::test(start_paused = true)]
async fn more_than_a_batch_for_an_older_hub_goes_once_per_flush() {
    let store = tempfile::tempdir().expect("store");
    let hub = Arc::new(RecordingHub::default());
    hub.set_predates_bindings(true);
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
    let _sink = sender(&hub, store.path());
    for flush in 0..2 {
        let span = if flush == 0 {
            ONE_FLUSH
        } else {
            FLUSH_INTERVAL
        };
        let batches = round(&hub, span).await;
        assert_well_formed(&batches);
        assert_eq!(
            batches.len(),
            2,
            "flush {flush}: 500 and 7: {:?}",
            batches.iter().map(|b| b.bindings.len()).collect::<Vec<_>>()
        );
        let mut accounts: Vec<String> =
            sent(&batches).into_iter().map(|(account, _)| account).collect();
        assert_eq!(accounts.len(), total, "flush {flush}: none repeated");
        accounts.sort();
        accounts.dedup();
        assert_eq!(accounts.len(), total, "flush {flush}: every account once");
    }
}

/// The acknowledged state is the process's own: a restarted proxy host sends
/// every record of its store once more, which the hub's newest-wins rule makes
/// a no-op, and then only new ones.
#[tokio::test(start_paused = true)]
async fn a_restarted_proxy_host_sends_its_records_once_more() {
    let store = tempfile::tempdir().expect("store");
    let hub = Arc::new(RecordingHub::default());
    record_account_binding(store.path(), ACCOUNT_A, binding("policy", true, 1_000))
        .await
        .expect("record A");
    let sink = sender(&hub, store.path());
    assert_eq!(
        sent(&round(&hub, ONE_FLUSH).await),
        vec![(ACCOUNT_A.to_string(), 1_000)],
        "the first process sends its store's record"
    );
    assert!(round(&hub, QUIET).await.is_empty(), "once");
    sink.shutdown(Duration::from_secs(5)).await;
    drop(sink);

    let restarted = sender(&hub, store.path());
    assert_eq!(
        sent(&round(&hub, ONE_FLUSH).await),
        vec![(ACCOUNT_A.to_string(), 1_000)],
        "the restarted process sends it once more"
    );
    restarted.bindings_recorded().await.expect("restarted, nothing new");
    assert!(round(&hub, QUIET).await.is_empty());
}

/// A batch that fails for a while (the hub unreachable, a `5xx`, `429`,
/// `408`) stores nothing, so its bindings are sent again with the next post;
/// only a batch the hub refuses for good settles them, as it drops the
/// observations beside them.
#[tokio::test(start_paused = true)]
async fn bindings_of_a_failed_batch_are_resent_and_a_refused_one_settles_them() {
    let store = tempfile::tempdir().expect("store");
    let hub = Arc::new(RecordingHub::default());
    let failures = [Err(()), Ok(503), Ok(500), Ok(429), Ok(408)];
    hub.fail_next(failures);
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

    // Each failure stored nothing, so each retry sends both once more, until
    // the hub answers and acknowledges them; then they stop.
    let posts = round(&hub, QUIET).await;
    assert_eq!(
        posts.len(),
        failures.len() + 1,
        "one post per failure, then the acknowledged one: {posts:?}"
    );
    for (index, post) in posts.iter().enumerate() {
        assert_eq!(
            sent_sorted(std::slice::from_ref(post)),
            both,
            "post {index}: both records are sent, kept through the failures"
        );
    }
    assert!(round(&hub, QUIET).await.is_empty(), "acknowledged");
    assert_eq!(sink.snapshot().rejected, 0);

    // A batch refused for good settles its bindings (and drops its
    // observation): retried, it would be refused again. The observation
    // waits after a failure that may pass, then goes with the new record of
    // A, which the proxy announces as `record_binding` does.
    hub.fail_next([Ok(503), Ok(403)]);
    sink.record(vec![observation(ACCOUNT_A, 1)]).await.expect("record");
    let failed = round(&hub, Duration::from_millis(500)).await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(sent(&failed).is_empty(), "nothing new to send yet");
    assert_eq!(sink.snapshot().buffered, 1, "the observation waits");
    record_account_binding(store.path(), ACCOUNT_A, binding("policy", false, 2_000))
        .await
        .expect("record A again");
    sink.bindings_recorded().await.expect("announce");
    let refused = round(&hub, ONE_FLUSH * 5).await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].observations.len(), 1);
    assert_eq!(sent(&refused), vec![(ACCOUNT_A.to_string(), 2_000)]);
    assert_eq!(
        sink.snapshot().buffered,
        0,
        "the refused observation is dropped"
    );
    assert_eq!(sink.snapshot().rejected, 1, "and counted");
    sink.bindings_recorded().await.expect("nothing to resend");
    assert!(
        round(&hub, QUIET).await.is_empty(),
        "a refused binding is not resent"
    );
}
