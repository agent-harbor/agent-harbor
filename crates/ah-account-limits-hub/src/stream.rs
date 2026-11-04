// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reader's event stream ([`crate::HubViewReader::events`]; spec § "Real-time
//! updates" and "The local fallback copy", "Recovery").
//!
//! While the hub answers, the stream is the hub's own
//! `GET /api/v1/account-limits/events`, decoded into the contract types: its
//! `snapshot` (marked with the hub's view), `window_updated`,
//! `credentials_updated` and `device_status_updated`. The hub's
//! `sync_status`, `refresh_*` and any event the contract does not know are
//! not passed on: they describe the hub's own device, and a relaying daemon
//! adds its own.
//!
//! When the hub fails (it cannot be reached, does not answer its snapshot
//! within `hub-timeout`, is silent for [`crate::STREAM_SILENCE_TIMEOUT`], or
//! ends the stream, or another read of the reader starts an outage), the
//! stream sends a `view` (`local_fallback`) and a
//! `snapshot` of the local copy, then a fresh `snapshot` after each burst of
//! writes to the copy that changed what it lists. When the reader's
//! background probe finds the hub answering again, the stream reconnects
//! and sends a `view` (`hub`) and the
//! hub's `snapshot`. A `view` event is sent whenever the origin, the reason,
//! the scope or the hub changes, and is always followed by a `snapshot`.

use std::time::Duration;

use ah_rest_api_contract::{
    ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT, ACCOUNT_LIMITS_DEVICE_STATUS_UPDATED_EVENT,
    ACCOUNT_LIMITS_HUB_ANSWER_MAX_BYTES, ACCOUNT_LIMITS_SNAPSHOT_EVENT, ACCOUNT_LIMITS_VIEW_EVENT,
    ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT, AccountCredentialsUpdated, AccountLimitWindowUpdated,
    AccountLimits, AccountLimitsDeviceStatusUpdated, AccountLimitsList, AccountLimitsQuery,
    AccountLimitsView,
};
use ah_rest_client::event_stream::{SseEvent, SseItem};
use futures::StreamExt as _;
use futures::stream::BoxStream;

use crate::{
    CarriesView as _, DEADLINE_GUARD, EVENTS_PATH, HubChoice, HubEventStream, HubFailure,
    HubTarget, HubViewReader, ReadMode, STREAM_SILENCE_TIMEOUT, Viewed, hub_view, with_query,
};

/// How long a burst of local writes is coalesced into one snapshot.
const LOCAL_DEBOUNCE: Duration = Duration::from_millis(250);

/// How often a stream serving the local copy asks the configuration again,
/// so that a hub configured (or removed) meanwhile is picked up.
const RESOLVE_PERIOD: Duration = Duration::from_secs(10);

/// One frame of the reader's stream.
#[derive(Clone, Debug)]
pub enum StreamFrame {
    /// `view`: the origin changed; a `snapshot` follows.
    View(AccountLimitsView),
    /// `snapshot`: the whole list, with its view.
    Snapshot(Viewed<AccountLimitsList>),
    /// `window_updated`, from the hub.
    WindowUpdated(AccountLimitWindowUpdated),
    /// `credentials_updated`, from the hub.
    CredentialsUpdated(AccountCredentialsUpdated),
    /// `device_status_updated`, from the hub.
    DeviceStatusUpdated(AccountLimitsDeviceStatusUpdated),
}

impl StreamFrame {
    /// The SSE event name.
    pub fn event_name(&self) -> &'static str {
        match self {
            StreamFrame::View(_) => ACCOUNT_LIMITS_VIEW_EVENT,
            StreamFrame::Snapshot(_) => ACCOUNT_LIMITS_SNAPSHOT_EVENT,
            StreamFrame::WindowUpdated(_) => ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT,
            StreamFrame::CredentialsUpdated(_) => ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT,
            StreamFrame::DeviceStatusUpdated(_) => ACCOUNT_LIMITS_DEVICE_STATUS_UPDATED_EVENT,
        }
    }

    /// The SSE data: the payload re-encoded from its contract type.
    pub fn to_json(&self) -> serde_json::Result<String> {
        match self {
            StreamFrame::View(view) => serde_json::to_string(view),
            StreamFrame::Snapshot(list) => serde_json::to_string(list.value()),
            StreamFrame::WindowUpdated(update) => serde_json::to_string(update),
            StreamFrame::CredentialsUpdated(update) => serde_json::to_string(update),
            StreamFrame::DeviceStatusUpdated(update) => serde_json::to_string(update),
        }
    }
}

/// What one event of the hub's stream is to the reader. One value lives
/// for one decoded event, so the size of its largest variant (a frame; an
/// AL48 `window_updated` carries the 5-hour limit) costs nothing worth a
/// box per event.
#[allow(clippy::large_enum_variant)]
enum HubEvent {
    Snapshot(AccountLimitsList),
    Frame(StreamFrame),
    /// The hub's own device's events, and events the contract does not know.
    Ignored,
    /// A snapshot that is not the contract.
    Invalid,
}

fn decode(event: &SseEvent) -> HubEvent {
    fn typed<T: serde::de::DeserializeOwned>(
        data: &str,
        frame: impl FnOnce(T) -> StreamFrame,
    ) -> HubEvent {
        match serde_json::from_str(data) {
            Ok(value) => HubEvent::Frame(frame(value)),
            Err(_) => {
                // An update this reader cannot read is skipped; the next
                // snapshot carries its content.
                tracing::debug!("account limits: skipped an undecodable event of the hub");
                HubEvent::Ignored
            }
        }
    }
    match event.event.as_deref() {
        Some(ACCOUNT_LIMITS_SNAPSHOT_EVENT) => match serde_json::from_str(&event.data) {
            Ok(list) => HubEvent::Snapshot(list),
            Err(_) => HubEvent::Invalid,
        },
        Some(ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT) => typed(&event.data, StreamFrame::WindowUpdated),
        Some(ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT) => {
            typed(&event.data, StreamFrame::CredentialsUpdated)
        }
        Some(ACCOUNT_LIMITS_DEVICE_STATUS_UPDATED_EVENT) => {
            typed(&event.data, StreamFrame::DeviceStatusUpdated)
        }
        _ => HubEvent::Ignored,
    }
}

/// The hub's snapshot, marked with its view.
fn hub_snapshot(
    mut list: AccountLimitsList,
    target: &HubTarget,
    now_ms: i64,
) -> Viewed<AccountLimitsList> {
    list.clear_hub_local_fields();
    let view = hub_view(&mut list, &target.name, now_ms);
    Viewed::new(list, view)
}

/// Open the hub's stream for `query` and read up to its first snapshot,
/// within `timeout`. The transport's address resolver connects up to the
/// response headers by the same deadline; the open stream itself has none
/// (the silence rule bounds it).
async fn open_hub(
    target: &HubTarget,
    query: &AccountLimitsQuery,
    timeout: Duration,
) -> Result<(HubEventStream, AccountLimitsList), HubFailure> {
    let path = with_query(EVENTS_PATH, query);
    let deadline = std::time::Instant::now() + timeout;
    let opened = async {
        let mut upstream = target
            .transport
            .stream(&path, ACCOUNT_LIMITS_HUB_ANSWER_MAX_BYTES, deadline)
            .await
            .map_err(HubFailure::of_transport)?;
        let first = async {
            loop {
                match upstream.next().await {
                    None => return Err(HubFailure::Unreachable),
                    Some(Err(error)) => return Err(HubFailure::of_transport(error)),
                    Some(Ok(SseItem::Comment(_))) => {}
                    Some(Ok(SseItem::Event(event))) => match decode(&event) {
                        HubEvent::Snapshot(list) => return Ok(list),
                        HubEvent::Invalid => return Err(HubFailure::Unsupported),
                        // Nothing comes before the snapshot; skip it if it does.
                        HubEvent::Frame(_) | HubEvent::Ignored => {}
                    },
                }
            }
        };
        // The snapshot is the reader's own wait, after an address answered:
        // a hub slow to send it is `timeout`, whatever its addresses.
        let list = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), first)
            .await
            .map_err(|_| HubFailure::Timeout)??;
        Ok((upstream, list))
    };
    match tokio::time::timeout(timeout + DEADLINE_GUARD, opened).await {
        Ok(result) => result,
        Err(_) => Err(HubFailure::Timeout),
    }
}

/// Whether `next` is a different view than `last` for a subscriber: another
/// origin, reason, scope or hub (a newer `as_of_ms` is not).
fn view_changed(last: Option<&AccountLimitsView>, next: &AccountLimitsView) -> bool {
    last.is_none_or(|last| {
        last.origin != next.origin
            || last.reason != next.reason
            || last.scope != next.scope
            || last.hub != next.hub
    })
}

/// The next notification of the local copy, or never without one.
async fn next_change(changes: &mut Option<BoxStream<'static, ()>>) {
    match changes.as_mut() {
        Some(stream) => {
            if stream.next().await.is_none() {
                // The copy stopped notifying; serve on without it.
                *changes = None;
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending::<()>().await,
    }
}

pub(crate) fn events(
    reader: HubViewReader,
    query: AccountLimitsQuery,
    mode: ReadMode,
) -> BoxStream<'static, StreamFrame> {
    // `changed_since` narrows a list only.
    let query = AccountLimitsQuery {
        changed_since: None,
        ..query
    };
    Box::pin(async_stream::stream! {
        let mut last_view: Option<AccountLimitsView> = None;
        let mut changes = reader.local().changes();
        let mut recovered = reader.recovered();
        // Whether the local copy changed since its last snapshot was sent.
        let mut local_dirty = true;
        // The accounts of the last snapshot of the local copy sent, so that
        // a write that changed nothing this stream shows (the sync worker's
        // own cursor, after every round) sends no snapshot.
        let mut last_local: Option<Vec<AccountLimits>> = None;
        loop {
            let resolution = reader.resolve();
            let target = match (mode, &resolution.choice) {
                (ReadMode::Hub, HubChoice::Hub(target)) => Some(target.clone()),
                _ => None,
            };
            if let Some(target) = target.filter(|target| reader.current_outage(&target.identity).is_none()) {
                // Mark what the recovery generation is now, so an outage that
                // ends while the hub is read is not taken for a new one.
                recovered.borrow_and_update();
                let mut outages = reader.outages();
                outages.borrow_and_update();
                match open_hub(&target, &query, resolution.settings.hub_timeout).await {
                    Ok((mut upstream, list)) => {
                        reader.note_success(&target.identity);
                        let snapshot = hub_snapshot(list, &target, (reader.inner.clock)());
                        if last_view.is_some() && view_changed(last_view.as_ref(), snapshot.view()) {
                            yield StreamFrame::View(snapshot.view().clone());
                        }
                        last_view = Some(snapshot.view().clone());
                        yield StreamFrame::Snapshot(snapshot);
                        // An outage another read notices (the hub's connection
                        // can stay open and silent after it went away) ends
                        // this upstream too; `None` is that, already noted.
                        let failure = loop {
                            let next = tokio::select! {
                                next = tokio::time::timeout(STREAM_SILENCE_TIMEOUT, upstream.next()) => next,
                                changed = outages.changed() => {
                                    if changed.is_ok() && reader.current_outage(&target.identity).is_none() {
                                        continue;
                                    }
                                    break None;
                                }
                            };
                            let item = match next {
                                Err(_) => break Some(HubFailure::Timeout),
                                Ok(None) => break Some(HubFailure::Unreachable),
                                Ok(Some(Err(error))) => break Some(HubFailure::of_transport(error)),
                                Ok(Some(Ok(item))) => item,
                            };
                            let SseItem::Event(event) = item else { continue };
                            match decode(&event) {
                                HubEvent::Frame(frame) => yield frame,
                                HubEvent::Snapshot(list) => {
                                    yield StreamFrame::Snapshot(hub_snapshot(list, &target, (reader.inner.clock)()));
                                }
                                HubEvent::Ignored => {}
                                HubEvent::Invalid => break Some(HubFailure::Unsupported),
                            }
                        };
                        if let Some(failure) = failure {
                            reader.note_failure(&target, failure);
                        }
                    }
                    Err(failure) => reader.note_failure(&target, failure),
                }
                // The local copy is served next, whatever it was before.
                local_dirty = true;
                last_local = None;
            }

            // The local copy: forced, without a hub, or during an outage.
            let (view, scope) = reader.local_view(mode, &resolution).await;
            let changed = view_changed(last_view.as_ref(), &view);
            if changed || local_dirty {
                match reader.local().list(&query, scope).await {
                    Ok(list) if !changed && last_local.as_ref() == Some(&list.accounts) => {
                        local_dirty = false;
                    }
                    Ok(list) => {
                        last_local = Some(list.accounts.clone());
                        let snapshot = Viewed::new(list, view.clone());
                        if changed && last_view.is_some() {
                            yield StreamFrame::View(view.clone());
                        }
                        last_view = Some(view);
                        local_dirty = false;
                        yield StreamFrame::Snapshot(snapshot);
                    }
                    // Neither the hub nor the copy answers: try again on the
                    // next wake-up.
                    Err(_) => tracing::warn!("account limits: the local copy cannot be read"),
                }
            }
            tokio::select! {
                // The hub answers again (the probe ended the outage).
                _ = recovered.changed() => {}
                _ = next_change(&mut changes) => {
                    tokio::time::sleep(LOCAL_DEBOUNCE).await;
                    // Coalesce what else arrived meanwhile.
                    if let Some(stream) = changes.as_mut() {
                        while let Some(Some(())) = futures::FutureExt::now_or_never(stream.next()) {}
                    }
                    local_dirty = true;
                }
                _ = tokio::time::sleep(RESOLVE_PERIOD) => {}
            }
        }
    })
}
