// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `ah tui` account limits page (`specs/Account-Limits-Dashboard.md`
//! § "TUI limits page"; milestones AL35 and AL43 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! A page of `ah tui dashboard`, opened from the dashboard's "Limits" header
//! button or `keys:open-account-limits` and closed with
//! `keys:dismiss-overlay`. It shows the WebUI dashboard's **dense table** of
//! the fleet view, read from the hub and kept live from the hub's stream, and
//! says in its header where the rows come from, marking the device's local
//! copy whenever the hub cannot be read.
//!
//! The page follows the TUI's MVVM layering (`specs/TUI-Testing-Architecture.md`):
//!
//! * [`AccountLimitsApi`] is the **data seam**: one list read, a one-account
//!   read and the event stream, in contract types. Production implements it
//!   over the hub-view reader ([`HubAccountLimitsApi`], the
//!   `credentials.account-limits.sync-server` hub with the device's local
//!   copy as the marked fallback); the page's rendering tests use the
//!   scenario-driven [`stubs::ScenarioAccountLimitsApi`].
//! * [`model`] is the **Model**: the list, the view, the order, the selection
//!   and the open row, changed only by [`model::PageMsg`] values (no I/O, no
//!   clock of its own).
//! * [`view_model`] is the **ViewModel**: the display projection of the model
//!   at one moment, every cell already in words, with no field that could
//!   hold a token, cookie or seed.
//! * [`view`] is the **View**: pure Ratatui drawing of a projection, fitted to
//!   the width in the WebUI's collapse order.
//! * [`page::AccountLimitsPage`] binds them for the dashboard: the feed task
//!   that reads the list once and follows the stream, the one-second clock,
//!   the keys and the persisted sort order ([`prefs`]).
//!
//! The dense table's rules (the order, the bar's reading of the ideal-burn
//! marker, the reset, bankable-reset and freshness cells) are
//! [`ah_account_limits_hub::dense`]'s, the ones `ah account-limits` prints
//! with, so the two terminal surfaces say the same thing about one account.

mod hub;
pub mod model;
pub mod page;
pub mod prefs;
pub mod view;
pub mod view_model;

use async_trait::async_trait;
use futures::stream::BoxStream;

use ah_rest_api_contract::{
    AccountCredentialsUpdated, AccountLimitWindowUpdated, AccountLimits,
    AccountLimitsDeviceStatusUpdated, AccountLimitsList, AccountLimitsView,
};

pub use hub::HubAccountLimitsApi;
pub use page::AccountLimitsPage;

// ---------------------------------------------------------------------
// The data seam
// ---------------------------------------------------------------------

/// One event of the page's stream, in contract types: what the hub-view
/// reader's stream yields (`ah_account_limits_hub::StreamFrame`), so a test
/// scenario can state it without a reader.
#[derive(Debug, Clone, PartialEq)]
pub enum FeedEvent {
    /// `view`: the origin changed; a snapshot follows.
    View(AccountLimitsView),
    /// `snapshot`: the whole list, with its view.
    Snapshot(AccountLimitsList),
    /// `window_updated`.
    WindowUpdated(AccountLimitWindowUpdated),
    /// `credentials_updated`.
    CredentialsUpdated(AccountCredentialsUpdated),
    /// `device_status_updated`: the page re-reads the named accounts.
    DeviceStatusUpdated(AccountLimitsDeviceStatusUpdated),
}

/// What the page reads. Production wires it to the hub-view reader
/// ([`HubAccountLimitsApi`]); tests use [`stubs`].
///
/// The page never asks for a refresh (spec § "TUI limits page", "Data"): it
/// reads and follows.
#[async_trait]
pub trait AccountLimitsApi: Send + Sync + 'static {
    /// The list, as `GET /api/v1/account-limits` serves it, its `view` set.
    async fn list(&self) -> Result<AccountLimitsList, String>;

    /// One account, as `GET /api/v1/account-limits/{account_id}` serves it
    /// (the re-read of a `device_status_updated`).
    async fn account(&self, account_id: &str) -> Result<AccountLimits, String>;

    /// The stream, as `GET /api/v1/account-limits/events` serves it. It may
    /// end; the page then keeps what it has.
    fn events(&self) -> BoxStream<'static, FeedEvent>;
}

// ---------------------------------------------------------------------
// Stubs (test-only, but pub for cross-crate test consumers).
// ---------------------------------------------------------------------

/// [`AccountLimitsApi`] implementations for tests.
///
/// * [`stubs::MockAccountLimitsApi`]: a list, a count of the reads, an
///   optional failure.
/// * [`stubs::ScenarioAccountLimitsApi`]: the scenario-driven client of
///   `specs/TUI-Testing-Architecture.md` § Scenario-Driven Mocking: a list
///   and a scripted event sequence in the contract types, read from a
///   scenario file. For rendering tests only; the data path is tested
///   against a real hub (`tests/account_limits_page_hub.rs`).
pub mod stubs {
    use super::*;
    use std::sync::Mutex;

    use ah_rest_api_contract::{
        ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT, ACCOUNT_LIMITS_DEVICE_STATUS_UPDATED_EVENT,
        ACCOUNT_LIMITS_SNAPSHOT_EVENT, ACCOUNT_LIMITS_VIEW_EVENT,
        ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT,
    };

    /// A list, its reads counted; every read fails while `failure` is set.
    pub struct MockAccountLimitsApi {
        pub list: Mutex<AccountLimitsList>,
        pub reads: Mutex<usize>,
        /// When set, every read fails with it, so a test can drive the
        /// unreadable-source path.
        pub failure: Mutex<Option<String>>,
    }

    impl MockAccountLimitsApi {
        pub fn new(list: AccountLimitsList) -> Self {
            Self {
                list: Mutex::new(list),
                reads: Mutex::new(0),
                failure: Mutex::new(None),
            }
        }

        /// A mock whose every read fails.
        pub fn failing(message: &str) -> Self {
            let mock = Self::new(AccountLimitsList {
                now_ms: 0,
                accounts: Vec::new(),
                sync_status: None,
                view: None,
            });
            *mock.failure.lock().expect("mu") = Some(message.to_string());
            mock
        }

        pub fn reads(&self) -> usize {
            *self.reads.lock().expect("mu")
        }

        fn read(&self) -> Result<AccountLimitsList, String> {
            *self.reads.lock().expect("mu") += 1;
            match self.failure.lock().expect("mu").clone() {
                Some(message) => Err(message),
                None => Ok(self.list.lock().expect("mu").clone()),
            }
        }
    }

    #[async_trait]
    impl AccountLimitsApi for MockAccountLimitsApi {
        async fn list(&self) -> Result<AccountLimitsList, String> {
            self.read()
        }

        async fn account(&self, account_id: &str) -> Result<AccountLimits, String> {
            self.read()?
                .accounts
                .into_iter()
                .find(|account| account.account_id == account_id)
                .ok_or_else(|| "no such account".to_string())
        }

        fn events(&self) -> BoxStream<'static, FeedEvent> {
            Box::pin(futures::stream::empty())
        }
    }

    /// One scripted event of a scenario: the SSE event name and its data, as
    /// the hub's stream sends them.
    #[derive(Debug, Clone, serde::Deserialize)]
    pub struct ScenarioEvent {
        pub event: String,
        pub data: serde_json::Value,
    }

    /// A scenario: the list the page reads, then the events its stream
    /// sends, in order.
    #[derive(Debug, Clone, serde::Deserialize)]
    pub struct Scenario {
        pub list: AccountLimitsList,
        #[serde(default)]
        pub events: Vec<ScenarioEvent>,
    }

    impl Scenario {
        /// The scenario `json` states; an event whose data is not its
        /// contract type is an error naming the event.
        pub fn from_json(json: &str) -> Result<Self, String> {
            let scenario: Scenario =
                serde_json::from_str(json).map_err(|error| format!("the scenario: {error}"))?;
            scenario.feed_events()?;
            Ok(scenario)
        }

        /// The scripted events in the contract types.
        pub fn feed_events(&self) -> Result<Vec<FeedEvent>, String> {
            self.events.iter().map(decode).collect()
        }
    }

    fn decode(event: &ScenarioEvent) -> Result<FeedEvent, String> {
        fn data<T: serde::de::DeserializeOwned>(event: &ScenarioEvent) -> Result<T, String> {
            serde_json::from_value(event.data.clone())
                .map_err(|error| format!("the scenario's {} event: {error}", event.event))
        }
        Ok(match event.event.as_str() {
            ACCOUNT_LIMITS_VIEW_EVENT => FeedEvent::View(data(event)?),
            ACCOUNT_LIMITS_SNAPSHOT_EVENT => FeedEvent::Snapshot(data(event)?),
            ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT => FeedEvent::WindowUpdated(data(event)?),
            ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT => FeedEvent::CredentialsUpdated(data(event)?),
            ACCOUNT_LIMITS_DEVICE_STATUS_UPDATED_EVENT => {
                FeedEvent::DeviceStatusUpdated(data(event)?)
            }
            other => return Err(format!("the scenario names an unknown event {other:?}")),
        })
    }

    /// The scenario-driven client: serves the scenario's list (and its
    /// accounts) and streams its events once, then ends.
    pub struct ScenarioAccountLimitsApi {
        list: AccountLimitsList,
        events: Vec<FeedEvent>,
        list_reads: Mutex<usize>,
    }

    impl ScenarioAccountLimitsApi {
        pub fn new(scenario: &Scenario) -> Result<Self, String> {
            Ok(Self {
                list: scenario.list.clone(),
                events: scenario.feed_events()?,
                list_reads: Mutex::new(0),
            })
        }

        /// How many times the list was read.
        pub fn list_reads(&self) -> usize {
            *self.list_reads.lock().expect("mu")
        }
    }

    #[async_trait]
    impl AccountLimitsApi for ScenarioAccountLimitsApi {
        async fn list(&self) -> Result<AccountLimitsList, String> {
            *self.list_reads.lock().expect("mu") += 1;
            Ok(self.list.clone())
        }

        async fn account(&self, account_id: &str) -> Result<AccountLimits, String> {
            self.list
                .accounts
                .iter()
                .find(|account| account.account_id == account_id)
                .cloned()
                .ok_or_else(|| "no such account".to_string())
        }

        fn events(&self) -> BoxStream<'static, FeedEvent> {
            Box::pin(futures::stream::iter(self.events.clone()))
        }
    }
}
