// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The limits page's **Model** (`specs/TUI-Testing-Architecture.md` § MVVM
//! Layering): the fleet view the page shows and the operator's choices on it,
//! changed only by [`PageMsg`] values. No I/O and no clock of its own: every
//! time-dependent answer takes `now_ms`.
//!
//! The stream's events are applied **in place**, as the WebUI view model
//! applies them (`webui/shared/src/viewmodel/account-limits-vm.ts`:
//! `applyWindowUpdated`, `applyCredentialsUpdated`, `applyDeviceStatus`,
//! `applyView`): a `window_updated` replaces one window, a
//! `credentials_updated` the account's facts, a `device_status_updated` (with
//! the accounts the page re-read) the collectors and refresh marks; a `view`
//! changes the header at once and the `snapshot` after it replaces the rows.
//! An event naming an account the list does not hold is not applied, and the
//! page re-reads the list instead.

use ah_account_limits_hub::dense::{self, DenseOrder};
use ah_rest_api_contract::{
    AccountCredentialsUpdated, AccountLimitWindowUpdated, AccountLimits,
    AccountLimitsDeviceStatusUpdated, AccountLimitsList, AccountLimitsView,
};

/// One change of the page's model.
#[derive(Debug, Clone, PartialEq)]
pub enum PageMsg {
    /// A list read, or the stream's `snapshot`: the rows and their view.
    Snapshot(AccountLimitsList),
    /// The stream's `view`: where the rows come from now.
    View(AccountLimitsView),
    /// The stream's `window_updated`.
    WindowUpdated(AccountLimitWindowUpdated),
    /// The stream's `credentials_updated`.
    CredentialsUpdated(AccountCredentialsUpdated),
    /// The stream's `device_status_updated`, with the named accounts as the
    /// page re-read them.
    DeviceStatus {
        event: AccountLimitsDeviceStatusUpdated,
        reread: Vec<AccountLimits>,
    },
    /// The stream is open: the page is live.
    Live,
    /// A read failed; the words say why (the reader's fixed vocabulary).
    ReadFailed(String),
}

/// The page's state.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountLimitsPageModel {
    /// The rows, once read.
    list: Option<AccountLimitsList>,
    /// Where the rows come from: the newest `view` event or snapshot view.
    view: Option<AccountLimitsView>,
    /// Whether the stream is open.
    live: bool,
    /// The last read failure, until a snapshot arrives.
    failure: Option<String>,
    /// The order the rows are shown in.
    order: DenseOrder,
    /// The selected account, by id, so the selection follows the account as
    /// the order changes.
    selected: Option<String>,
    /// The account whose detail is open (one at a time, as the accordion).
    open: Option<String>,
    /// The source's clock minus the local one at the last event, so the page
    /// evaluates the rules at the source's time (the WebUI's `clockOffsetMs`).
    clock_offset_ms: i64,
}

impl AccountLimitsPageModel {
    /// An empty page showing rows in `order`.
    pub fn new(order: DenseOrder) -> Self {
        Self {
            list: None,
            view: None,
            live: false,
            failure: None,
            order,
            selected: None,
            open: None,
            clock_offset_ms: 0,
        }
    }

    /// Apply `msg`, received at the local time `received_at_ms`. `false`
    /// when it names an account the list does not hold (or no list was read
    /// yet): the caller re-reads the list.
    pub fn apply(&mut self, msg: PageMsg, received_at_ms: i64) -> bool {
        match msg {
            PageMsg::Snapshot(list) => {
                if list.view.is_some() {
                    self.view = list.view.clone();
                }
                self.clock_offset_ms = list.now_ms.saturating_sub(received_at_ms);
                self.list = Some(list);
                self.failure = None;
                true
            }
            PageMsg::View(view) => {
                self.view = Some(view);
                true
            }
            PageMsg::Live => {
                self.live = true;
                true
            }
            PageMsg::ReadFailed(words) => {
                self.failure = Some(words);
                true
            }
            PageMsg::WindowUpdated(update) => {
                let applied = self.with_account(&update.account_id, |account| {
                    account.availability = update.availability.clone();
                    // Milestone AL48: the 5-hour limit after the change; an
                    // event from a server that predates it keeps the account's.
                    if let Some(limit) = &update.five_hour_limit {
                        account.five_hour_limit = Some(limit.clone());
                    }
                    match account.windows.iter_mut().find(|window| {
                        window.window_kind == update.window.window_kind
                            && window.scope == update.window.scope
                    }) {
                        Some(window) => *window = update.window.clone(),
                        None => account.windows.push(update.window.clone()),
                    }
                });
                if applied {
                    self.clock_offset_ms = update.now_ms.saturating_sub(received_at_ms);
                }
                applied
            }
            PageMsg::CredentialsUpdated(update) => {
                let applied = self.with_account(&update.account_id, |account| {
                    account.signed_in = update.signed_in.clone();
                    account.plan_tier = update.plan_tier.clone();
                    account.availability = update.availability.clone();
                    account.credentials = update.credentials.clone();
                    // An event without the summary or the subscription (a
                    // server that predates them) drops the stale one.
                    account.credential_summary = update.credential_summary.clone();
                    account.subscription = update.subscription.clone();
                    // Milestone AL48: the renamed plan tier, replaced with
                    // the event's like `plan_tier` (none from another
                    // provider or a server that predates AL48).
                    account.plan = update.plan.clone();
                });
                if applied {
                    self.clock_offset_ms = update.now_ms.saturating_sub(received_at_ms);
                }
                applied
            }
            PageMsg::DeviceStatus { event, reread } => {
                // Every named account must be held and re-read, or the list
                // is re-read instead (the WebUI's rule).
                let all_present = event.accounts.iter().all(|id| {
                    reread.iter().any(|account| &account.account_id == id) && self.holds(id)
                });
                if !all_present {
                    return false;
                }
                for fresh in
                    reread.iter().filter(|fresh| event.accounts.contains(&fresh.account_id))
                {
                    self.with_account(&fresh.account_id, |account| {
                        account.collectors = fresh.collectors.clone();
                        account.refreshing = fresh.refreshing.clone();
                        if fresh.last_refresh.is_some() {
                            account.last_refresh = fresh.last_refresh.clone();
                        }
                        if fresh.last_fallback.is_some() {
                            account.last_fallback = fresh.last_fallback.clone();
                        }
                    });
                }
                self.clock_offset_ms = event.now_ms.saturating_sub(received_at_ms);
                true
            }
        }
    }

    fn holds(&self, account_id: &str) -> bool {
        self.list.as_ref().is_some_and(|list| {
            list.accounts.iter().any(|account| account.account_id == account_id)
        })
    }

    /// Change the account `account_id` with `change`; `false` when the list
    /// does not hold it.
    fn with_account(&mut self, account_id: &str, change: impl FnOnce(&mut AccountLimits)) -> bool {
        let Some(account) = self.list.as_mut().and_then(|list| {
            list.accounts.iter_mut().find(|account| account.account_id == account_id)
        }) else {
            return false;
        };
        change(account);
        true
    }

    /// The source's time at the local time `local_now_ms`.
    pub fn source_now_ms(&self, local_now_ms: i64) -> i64 {
        local_now_ms.saturating_add(self.clock_offset_ms)
    }

    /// The rows in the page's order at `now_ms` (the source's time): the
    /// order is evaluated at every redraw, so it follows the clock.
    pub fn accounts_in_order(&self, now_ms: i64) -> Vec<AccountLimits> {
        let mut accounts = self.list.as_ref().map(|list| list.accounts.clone()).unwrap_or_default();
        dense::sort_accounts(&mut accounts, self.order, now_ms);
        accounts
    }

    /// Whether a list was read.
    pub fn has_list(&self) -> bool {
        self.list.is_some()
    }

    /// The view the rows come from, when one is known.
    pub fn view(&self) -> Option<&AccountLimitsView> {
        self.view.as_ref()
    }

    /// Whether the stream is open.
    pub fn is_live(&self) -> bool {
        self.live
    }

    /// The last read failure, when no snapshot replaced it.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// The order the rows are shown in.
    pub fn order(&self) -> DenseOrder {
        self.order
    }

    /// The selected account's id; the first row when nothing was selected.
    pub fn selected(&self, now_ms: i64) -> Option<String> {
        let ids = self.ids_in_order(now_ms);
        match &self.selected {
            Some(id) if ids.contains(id) => Some(id.clone()),
            _ => ids.into_iter().next(),
        }
    }

    /// The account whose detail is open, while the list holds it.
    pub fn open(&self) -> Option<&str> {
        self.open.as_deref().filter(|id| self.holds(id))
    }

    fn ids_in_order(&self, now_ms: i64) -> Vec<String> {
        self.accounts_in_order(now_ms)
            .into_iter()
            .map(|account| account.account_id)
            .collect()
    }

    /// Move the selection one row down (`step` 1) or up (`step` -1) in the
    /// current order, stopping at the ends.
    pub fn move_selection(&mut self, step: isize, now_ms: i64) {
        let ids = self.ids_in_order(now_ms);
        if ids.is_empty() {
            return;
        }
        let current = self
            .selected(now_ms)
            .and_then(|id| ids.iter().position(|candidate| *candidate == id))
            .unwrap_or(0);
        let next = current.saturating_add_signed(step).min(ids.len() - 1);
        self.selected = Some(ids[next].clone());
    }

    /// Open the selected row's detail, closing any other; close it when it is
    /// the open one.
    pub fn toggle_detail(&mut self, now_ms: i64) {
        let Some(selected) = self.selected(now_ms) else {
            return;
        };
        self.open = if self.open.as_deref() == Some(selected.as_str()) {
            None
        } else {
            Some(selected.clone())
        };
        self.selected = Some(selected);
    }

    /// The next order of the cycle; the selection stays on its account.
    pub fn cycle_order(&mut self, now_ms: i64) -> DenseOrder {
        self.selected = self.selected(now_ms);
        self.order = self.order.next();
        self.order
    }
}
