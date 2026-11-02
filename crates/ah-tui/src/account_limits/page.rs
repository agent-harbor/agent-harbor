// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The open limits page, as the dashboard holds it
//! (`specs/Account-Limits-Dashboard.md` § "TUI limits page": "Data",
//! "Clock"; milestone AL43).
//!
//! [`AccountLimitsPage::open`] starts the page's **feed**: a task that reads
//! the list once through the [`AccountLimitsApi`] and then follows its
//! stream, turning each event into a [`PageMsg`]; a `device_status_updated`
//! is answered by re-reading the accounts it names (more than eight, or a
//! failed re-read, re-reads the list), as the WebUI does. The task never
//! asks for a refresh. Reconnects are the reader's: its stream turns to the
//! marked fallback on an outage and back to the hub when it answers.
//!
//! The dashboard **pumps** the page from its tick ([`AccountLimitsPage::pump`]):
//! the feed's messages are applied to the model, and the projection is
//! redrawn when they changed it or when the clock moved to another second, so
//! the countdowns and the pacing order follow the time without re-reading the
//! hub. The view draws the last projection ([`AccountLimitsPage::view`]).

use std::sync::Arc;

use futures::StreamExt as _;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::{Notify, mpsc};

use ah_account_limits_hub::dense::DenseOrder;

use super::model::{AccountLimitsPageModel, PageMsg};
use super::prefs::OrderPreference;
use super::view_model::{ClockZone, PageView, project};
use super::{AccountLimitsApi, FeedEvent};
use crate::settings::{KeyboardOperation, Settings};

/// More accounts than this in one `device_status_updated` re-read the list
/// instead (the WebUI's bound).
pub const MAX_ACCOUNT_REREADS: usize = 8;

/// The clock the page reads (Unix milliseconds): the system's in the
/// dashboard, a fake one in tests.
pub type PageClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// What a key did to the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageKey {
    /// `keys:dismiss-overlay` (or `q`): the dashboard closes the page.
    Close,
    /// The page used the key.
    Handled,
}

/// The page's own action of a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageAction {
    Close,
    SelectNext,
    SelectPrevious,
    ToggleDetail,
    CycleOrder,
    /// Not the page's key; the page swallows it while it is open.
    None,
}

/// The page's action of `key`: the configured `dismiss-overlay`,
/// `move-to-next-line` / `navigate-down`, `move-to-previous-line` /
/// `navigate-up` and `activate-current-item` bindings, and the page's own
/// letters (`j`, `k`, `s`, `q`).
pub fn key_to_action(key: &KeyEvent, settings: &Settings) -> PageAction {
    let keymap = settings.keymap();
    let bound = |operation| keymap.matches(operation, key);
    if bound(KeyboardOperation::DismissOverlay) {
        return PageAction::Close;
    }
    if bound(KeyboardOperation::MoveToNextLine) || bound(KeyboardOperation::NavigateDown) {
        return PageAction::SelectNext;
    }
    if bound(KeyboardOperation::MoveToPreviousLine) || bound(KeyboardOperation::NavigateUp) {
        return PageAction::SelectPrevious;
    }
    if bound(KeyboardOperation::ActivateCurrentItem) {
        return PageAction::ToggleDetail;
    }
    if !key.modifiers.difference(KeyModifiers::SHIFT).is_empty() {
        return PageAction::None;
    }
    match key.code {
        KeyCode::Char('j') => PageAction::SelectNext,
        KeyCode::Char('k') => PageAction::SelectPrevious,
        KeyCode::Char('s') => PageAction::CycleOrder,
        KeyCode::Char('q') => PageAction::Close,
        _ => PageAction::None,
    }
}

/// What the dashboard opens the page over: the data source, the stored sort
/// order, the time zone and the clock.
#[derive(Clone)]
pub struct AccountLimitsSource {
    pub api: Arc<dyn AccountLimitsApi>,
    pub prefs: Arc<dyn OrderPreference>,
    pub zone: ClockZone,
    pub clock: PageClock,
}

impl std::fmt::Debug for AccountLimitsSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountLimitsSource")
            .field("zone", &self.zone)
            .finish_non_exhaustive()
    }
}

impl AccountLimitsSource {
    /// The terminal's source: `api`, the order in `prefs`, the local time
    /// zone and the system clock.
    pub fn new(api: Arc<dyn AccountLimitsApi>, prefs: Arc<dyn OrderPreference>) -> Self {
        Self {
            api,
            prefs,
            zone: ClockZone::Local,
            clock: Arc::new(|| chrono::Utc::now().timestamp_millis()),
        }
    }

    /// Open the page over this source.
    pub fn open(&self) -> AccountLimitsPage {
        AccountLimitsPage::open(
            Arc::clone(&self.api),
            Arc::clone(&self.prefs),
            self.zone,
            Arc::clone(&self.clock),
        )
    }
}

/// The open page: its model, its feed and its last projection.
pub struct AccountLimitsPage {
    model: AccountLimitsPageModel,
    updates: mpsc::UnboundedReceiver<PageMsg>,
    relist: Arc<Notify>,
    feed: tokio::task::JoinHandle<()>,
    prefs: Arc<dyn OrderPreference>,
    zone: ClockZone,
    clock: PageClock,
    projection: PageView,
    projected_second: i64,
}

impl std::fmt::Debug for AccountLimitsPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountLimitsPage")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

impl AccountLimitsPage {
    /// Open the page over `api`, in the order `prefs` holds (the default
    /// when none), times in `zone`, on `clock`. Starts the feed on the
    /// current Tokio runtime.
    pub fn open(
        api: Arc<dyn AccountLimitsApi>,
        prefs: Arc<dyn OrderPreference>,
        zone: ClockZone,
        clock: PageClock,
    ) -> Self {
        let (sender, updates) = mpsc::unbounded_channel();
        let relist = Arc::new(Notify::new());
        let feed = tokio::spawn(feed(api, sender, Arc::clone(&relist)));
        let model = AccountLimitsPageModel::new(prefs.load().unwrap_or_default());
        let now = clock();
        let projection = project(&model, model.source_now_ms(now), zone);
        Self {
            model,
            updates,
            relist,
            feed,
            prefs,
            zone,
            clock,
            projection,
            projected_second: now.div_euclid(1000),
        }
    }

    /// Apply what the feed sent and follow the clock. `true` when the page
    /// must be redrawn: a message changed it, or another second began.
    pub fn pump(&mut self) -> bool {
        let now = (self.clock)();
        let mut changed = false;
        while let Ok(msg) = self.updates.try_recv() {
            if !self.model.apply(msg, now) {
                // An event for an account the list does not hold: re-read.
                self.relist.notify_one();
            }
            changed = true;
        }
        let second = now.div_euclid(1000);
        if changed || second != self.projected_second {
            self.reproject(now);
            return true;
        }
        false
    }

    fn reproject(&mut self, now: i64) {
        self.projected_second = now.div_euclid(1000);
        self.projection = project(&self.model, self.model.source_now_ms(now), self.zone);
    }

    /// Handle `key`; [`PageKey::Close`] asks the dashboard to close the page.
    pub fn handle_key(&mut self, key: &KeyEvent, settings: &Settings) -> PageKey {
        let now = (self.clock)();
        let source_now = self.model.source_now_ms(now);
        match key_to_action(key, settings) {
            PageAction::Close => return PageKey::Close,
            PageAction::SelectNext => self.model.move_selection(1, source_now),
            PageAction::SelectPrevious => self.model.move_selection(-1, source_now),
            PageAction::ToggleDetail => self.model.toggle_detail(source_now),
            PageAction::CycleOrder => {
                let order = self.model.cycle_order(source_now);
                if let Err(error) = self.prefs.save(order) {
                    tracing::warn!(%error, "account limits: the sort order was not saved");
                }
            }
            PageAction::None => {}
        }
        self.reproject(now);
        PageKey::Handled
    }

    /// The last projection, for the view.
    pub fn view(&self) -> &PageView {
        &self.projection
    }

    /// The page's model.
    pub fn model(&self) -> &AccountLimitsPageModel {
        &self.model
    }

    /// The order the rows are shown in.
    pub fn order(&self) -> DenseOrder {
        self.model.order()
    }
}

impl Drop for AccountLimitsPage {
    fn drop(&mut self) {
        // The page is closed: stop reading the hub.
        self.feed.abort();
    }
}

/// The feed: the list once, then the stream, until the page is dropped.
async fn feed(
    api: Arc<dyn AccountLimitsApi>,
    sender: mpsc::UnboundedSender<PageMsg>,
    relist: Arc<Notify>,
) {
    let read_list = || async {
        match api.list().await {
            Ok(list) => PageMsg::Snapshot(list),
            Err(words) => PageMsg::ReadFailed(words),
        }
    };
    if sender.send(read_list().await).is_err() {
        return;
    }
    let mut events = Some(api.events());
    let mut live = false;
    loop {
        let msg = tokio::select! {
            event = async {
                match events.as_mut() {
                    Some(stream) => stream.next().await,
                    None => std::future::pending().await,
                }
            } => {
                let Some(event) = event else {
                    // The stream ended (a reader's never does): keep what the
                    // page has, and still answer re-read requests.
                    events = None;
                    continue;
                };
                if !live {
                    live = true;
                    if sender.send(PageMsg::Live).is_err() {
                        return;
                    }
                }
                match event {
                    FeedEvent::View(view) => PageMsg::View(view),
                    FeedEvent::Snapshot(list) => PageMsg::Snapshot(list),
                    FeedEvent::WindowUpdated(update) => PageMsg::WindowUpdated(update),
                    FeedEvent::CredentialsUpdated(update) => PageMsg::CredentialsUpdated(update),
                    FeedEvent::DeviceStatusUpdated(event) => {
                        match reread(api.as_ref(), event).await {
                            Some(msg) => msg,
                            None => read_list().await,
                        }
                    }
                }
            }
            () = relist.notified() => read_list().await,
        };
        if sender.send(msg).is_err() {
            return;
        }
    }
}

/// The accounts a `device_status_updated` names, re-read; `None` when the
/// list must be re-read instead.
async fn reread(
    api: &dyn AccountLimitsApi,
    event: ah_rest_api_contract::AccountLimitsDeviceStatusUpdated,
) -> Option<PageMsg> {
    if event.accounts.len() > MAX_ACCOUNT_REREADS {
        return None;
    }
    let mut reread = Vec::with_capacity(event.accounts.len());
    for account_id in &event.accounts {
        reread.push(api.account(account_id).await.ok()?);
    }
    Some(PageMsg::DeviceStatus { event, reread })
}
