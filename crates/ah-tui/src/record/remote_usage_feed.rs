// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorders' feed of the remote proxy's usage records through the hub
//! (`specs/LLM-Request-Capture.md` LRC-AREQ1): the hub feed's channel, the
//! headless passthrough recorder's live usage feed, and how long either
//! recorder drains the hub's last records once the agent exited. Split out of
//! the recorder, which it reaches through `super`.

use super::*;

/// How long the recorder keeps reading the hub's usage feed once the agent
/// exited, after the last record (LRC-AREQ1): the remote proxy posts a record
/// when its response completes, and the hub forwards it within a round trip.
pub(super) const REMOTE_USAGE_DRAIN_IDLE: Duration = Duration::from_millis(1500);
/// The longest that read lasts in all.
pub(super) const REMOTE_USAGE_DRAIN_MAX: Duration = Duration::from_secs(10);
/// [`REMOTE_USAGE_DRAIN_IDLE`] while the hub's feed has delivered nothing
/// yet and waits on the recorder's requests (LRC-AREQ1, "Reconnecting to the
/// hub's stream"): told of the ending, the feed connects only now, and a
/// hub that refuses it until the proxy's first post lands is asked again
/// 2 s later ([`crate::live_usage_feed::LocalRequests::ending`]). A short
/// session's records then still reach the recording.
pub(super) const REMOTE_USAGE_FIRST_DRAIN_IDLE: Duration = Duration::from_secs(5);

/// How long the recorder's drain waits for the hub's feed to be quiet:
/// longer while a feed that waits on the recorder's requests has delivered
/// nothing yet ([`REMOTE_USAGE_FIRST_DRAIN_IDLE`]).
pub(super) fn remote_usage_drain_idle(waits_on_requests: bool, delivered: bool) -> Duration {
    if waits_on_requests && !delivered {
        REMOTE_USAGE_FIRST_DRAIN_IDLE
    } else {
        REMOTE_USAGE_DRAIN_IDLE
    }
}

/// Read the hub's feed of the remote proxy's usage records for `session_id`
/// into a channel the recorder's loop takes them from (LRC-AREQ1); `None`
/// when the launcher gave no feed or the session has no id.
///
/// With `requests`, the recorder signals each request it sees itself (the
/// agent's transcript, the device's capture), and the feed asks a hub that
/// does not serve the session again only then, or after a long ceiling
/// (LRC-AREQ1, "Reconnecting to the hub's stream"). Without, it asks on a
/// growing backoff.
pub(super) fn spawn_remote_usage_feed(
    feed: Option<&crate::live_usage_feed::RemoteUsageFeed>,
    session_id: Option<&str>,
    requests: Option<crate::live_usage_feed::LocalRequests>,
) -> Option<mpsc::Receiver<ah_rest_api_contract::SessionLlmUsageEvent>> {
    let (feed, session_id) = (feed?, session_id?);
    let mut records = match requests {
        Some(requests) => feed.0.records_on_requests(session_id.to_string(), requests),
        None => feed.0.records(session_id.to_string()),
    };
    let (tx, rx) = mpsc::channel(1024);
    tokio::spawn(async move {
        use futures::StreamExt as _;
        while let Some(record) = records.next().await {
            if tx.send(record).await.is_err() {
                break;
            }
        }
    });
    Some(rx)
}

/// A usage record on its way to the passthrough recorder's live usage feed
/// ([`run_passthrough_usage_feed`], LRC-AREQ1).
#[derive(Debug)]
pub(super) enum PassthroughUsageInput {
    /// The device's own capture read the call (local MITM).
    Proxy(ah_rest_api_contract::SessionLlmUsageEvent),
    /// The agent's transcript recorded it (the fallback).
    Transcript(ah_rest_api_contract::SessionLlmUsageEvent),
}

/// The headless passthrough recorder's live usage feed (LRC-AREQ1): the same
/// [`crate::live_usage_feed::LiveUsageFeed`] the foreground recorder runs in
/// its loop, here in a task of its own, since the passthrough recorder's
/// producers are tasks. It takes the device's capture's records and the
/// transcript's from `inputs` and the remote proxy's from `remote` (the hub's
/// feed, [`spawn_remote_usage_feed`]), and writes what it passes on to the
/// recording (`feed`) and the session's event sink (`sink`: the daemon or
/// the REST task manager), each provider request once.
///
/// Once the recorder signals `stop` (the agent exited), it takes what the
/// producers still send until they close and, at the same time, the remote
/// proxy's last records until the hub's feed is quiet for
/// [`REMOTE_USAGE_DRAIN_IDLE`] (longer before its first record when it waits
/// on `local_requests`, which are told of the ending so that it asks the hub
/// now), within [`REMOTE_USAGE_DRAIN_MAX`] of the stop
/// in all, then passes on the
/// transcript records no proxy reported. The recorder waits for `feed` to
/// close for longer than that (its coordinated drain), so the last records
/// reach the recording before it is finalized.
pub(super) async fn run_passthrough_usage_feed(
    mut inputs: mpsc::UnboundedReceiver<PassthroughUsageInput>,
    mut remote: Option<mpsc::Receiver<ah_rest_api_contract::SessionLlmUsageEvent>>,
    feed: PassthroughFeed,
    sink: Option<mpsc::Sender<SessionEvent>>,
    stop: Arc<AtomicBool>,
    local_requests: Option<crate::live_usage_feed::LocalRequests>,
) {
    let mut usage = crate::live_usage_feed::LiveUsageFeed::new();
    let request_seen = || {
        if let Some(requests) = &local_requests {
            requests.seen();
        }
    };
    let pass_on = |event: SessionEvent| {
        let feed = feed.clone();
        let sink = sink.clone();
        async move {
            let tag = ah_recorder::format::session_event_kind_tag(&event);
            if let Err(error) =
                forward_passthrough_session_event(&feed, sink.as_ref(), event, tag).await
            {
                warn!(%error, "Failed to record a usage record");
            }
        }
    };
    let mut inputs_open = true;
    // Whether the hub's feed delivered a record (the drain's idle wait).
    let mut remote_delivered = false;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // While the session runs.
    while !stop.load(Ordering::SeqCst) && (inputs_open || remote.is_some()) {
        tokio::select! {
            input = inputs.recv(), if inputs_open => match input {
                Some(PassthroughUsageInput::Proxy(record)) => {
                    request_seen();
                    if let Some(event) = usage.offer_proxy(record) {
                        pass_on(event).await;
                    }
                }
                Some(PassthroughUsageInput::Transcript(record)) => {
                    request_seen();
                    usage.offer_transcript(record, std::time::Instant::now());
                }
                None => inputs_open = false,
            },
            record = async {
                match remote.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => future::pending().await,
                }
            } => match record {
                Some(record) => {
                    remote_delivered = true;
                    // LRC-AREQ1, "Record numbers": a hole in the remote
                    // proxy's numbers is passed on as a gap marker first.
                    for event in usage.offer_remote(record) {
                        pass_on(event).await;
                    }
                }
                None => remote = None,
            },
            _ = tick.tick() => {
                for event in usage.due(std::time::Instant::now()) {
                    pass_on(event).await;
                }
            }
        }
    }
    // The agent exited: the producers' last records and the hub's, read
    // together, until the producers closed and the hub's feed has been quiet
    // for `REMOTE_USAGE_DRAIN_IDLE` (`REMOTE_USAGE_FIRST_DRAIN_IDLE` while a
    // feed that waits on requests has delivered nothing), within
    // `REMOTE_USAGE_DRAIN_MAX`. A feed waiting on requests asks the hub now.
    if let Some(requests) = &local_requests {
        requests.ending();
    }
    let deadline = tokio::time::Instant::now() + REMOTE_USAGE_DRAIN_MAX;
    let mut remote_quiet_since = tokio::time::Instant::now();
    loop {
        let now = tokio::time::Instant::now();
        let remote_quiet_until = remote_quiet_since
            + remote_usage_drain_idle(local_requests.is_some(), remote_delivered);
        if now >= deadline || (!inputs_open && (remote.is_none() || now >= remote_quiet_until)) {
            break;
        }
        // While the producers are open the wait is theirs; then the hub's.
        let wake = if inputs_open {
            deadline
        } else {
            remote_quiet_until.min(deadline)
        };
        tokio::select! {
            input = inputs.recv(), if inputs_open => match input {
                Some(PassthroughUsageInput::Proxy(record)) => {
                    if let Some(event) = usage.offer_proxy(record) {
                        pass_on(event).await;
                    }
                }
                Some(PassthroughUsageInput::Transcript(record)) => {
                    usage.offer_transcript(record, std::time::Instant::now());
                }
                None => inputs_open = false,
            },
            record = async {
                match remote.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => future::pending().await,
                }
            } => match record {
                Some(record) => {
                    remote_quiet_since = tokio::time::Instant::now();
                    remote_delivered = true;
                    // LRC-AREQ1, "Record numbers", as above.
                    for event in usage.offer_remote(record) {
                        pass_on(event).await;
                    }
                }
                None => remote = None,
            },
            () = tokio::time::sleep_until(wake) => {}
        }
    }
    for event in usage.flush() {
        pass_on(event).await;
    }
}
