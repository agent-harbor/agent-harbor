// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production [`AccountLimitsApi`]: the hub-view reader
//! (`specs/Account-Limits-Dashboard.md` § "Pull: every display surface from
//! the hub"; milestone AL43).
//!
//! The page reads the hub `credentials.account-limits.sync-server` names,
//! directly, with the device's own catalog credential, through
//! [`HubViewReader`]; when the hub cannot be read the reader serves the
//! device's local copy marked `local_fallback`, and with no hub configured
//! the local copy marked `local_only`. The caller (`ah tui` in `ah-cli`)
//! builds the reader with the same hub resolution and local copy as
//! `ah account-limits`, so the two surfaces read the same view.
//!
//! The reader owns the transport, the timeouts and the reconnects: its stream
//! never ends, turns to the marked fallback on an outage, and re-probes the
//! hub with its backoff (1 s doubling to 30 s), sending a `view` and a fresh
//! `snapshot` on every change of origin.

use async_trait::async_trait;
use futures::StreamExt as _;
use futures::stream::BoxStream;

use ah_account_limits_hub::{HubViewReader, ReadError, ReadMode, StreamFrame};
use ah_rest_api_contract::{AccountLimits, AccountLimitsList, AccountLimitsQuery};

use super::{AccountLimitsApi, FeedEvent};

/// [`AccountLimitsApi`] over a [`HubViewReader`].
#[derive(Clone, Debug)]
pub struct HubAccountLimitsApi {
    reader: HubViewReader,
}

impl HubAccountLimitsApi {
    /// The page's source: `reader`'s hub, falling back to its local copy.
    pub fn new(reader: HubViewReader) -> Self {
        Self { reader }
    }
}

/// A read failure in words the page can show: the reader's fixed
/// vocabulary, never response text.
fn read_failure(error: ReadError) -> String {
    match error {
        ReadError::NotFound => crate::l10n::tr(&ah_l10n::t!("no such account")),
        ReadError::BadRequest(message) => message,
        ReadError::Unavailable => crate::l10n::tr(&ah_l10n::t!(
            "neither the hub nor this device's local copy could be read"
        )),
    }
}

#[async_trait]
impl AccountLimitsApi for HubAccountLimitsApi {
    async fn list(&self) -> Result<AccountLimitsList, String> {
        self.reader
            .list(&AccountLimitsQuery::default(), ReadMode::Hub)
            .await
            .map(|viewed| viewed.into_inner())
            .map_err(read_failure)
    }

    async fn account(&self, account_id: &str) -> Result<AccountLimits, String> {
        self.reader
            .account(account_id, ReadMode::Hub)
            .await
            .map(|viewed| viewed.into_inner())
            .map_err(read_failure)
    }

    fn events(&self) -> BoxStream<'static, FeedEvent> {
        self.reader
            .events(AccountLimitsQuery::default(), ReadMode::Hub)
            .map(|frame| match frame {
                StreamFrame::View(view) => FeedEvent::View(view),
                StreamFrame::Snapshot(list) => FeedEvent::Snapshot(list.into_inner()),
                StreamFrame::WindowUpdated(update) => FeedEvent::WindowUpdated(update),
                StreamFrame::CredentialsUpdated(update) => FeedEvent::CredentialsUpdated(update),
                StreamFrame::DeviceStatusUpdated(update) => FeedEvent::DeviceStatusUpdated(update),
            })
            .boxed()
    }
}
