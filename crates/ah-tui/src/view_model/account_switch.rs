// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Switch Account in a running session: the account picker with its confirm
//! step (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ7 and § Account popup,
//! "The confirmation"; `specs/Credentials-Management.md` ACCP-AREQ3;
//! `specs/TUI-PRD.md` TPK-AREQ5).
//!
//! The account popup's **Switch Account** button opens an [`AccountSwitchFlow`]:
//! M13's account picker ([`super::account_picker`], an instance of the shared
//! [`PickerViewModel`]) over the items `GET /api/v1/account-picker?agent=…&sessionId=…`
//! served for the popup, with [`PickerOptions::confirm`] on, so choosing an
//! item shows its confirmation and nothing is sent before **Confirm**. The
//! confirmation has the target and the cost of the switch:
//!
//! - **The target** names an account (`Switch to <account>`) or, for an Auto
//!   entry, the strategy (`Switch to the account <strategy title> picks`),
//!   because the proxy host chooses when it receives the request.
//! - **The cost** is the context breakdown's cost if cold (LRC-AREQ4), which
//!   the viewer's [`ContextEndpoint`](super::context_endpoint::ContextEndpoint)
//!   already asks for: the API-equivalent figure marked `~`, `counting…` while
//!   the breakdown loads (the operator may confirm meanwhile), `cost not
//!   known` when it is unavailable, and `the cache has expired: no extra cost`
//!   when the cache has expired. The viewer holds no price or cache rule: it
//!   words what the endpoint served ([`SwitchCost`]).
//!
//! The flow redraws its confirm text from the endpoint every frame
//! ([`AccountSwitchFlow::sync`]), so a breakdown that arrives while the
//! confirmation shows replaces `counting…`; the picker keeps its filter,
//! highlight and confirm step across that.

use std::sync::Arc;

use ah_domain_types::AccountChoice;
use ah_rest_api_contract::{AccountPickerItems, AccountSwitchRequest};

use super::account_picker::{
    account_item_id, account_picker_items, account_picker_options, choice_of_item_id,
};
use super::account_popup::{AlternatesState, session_agent};
use super::context_breakdown::SessionUsage;
use super::context_endpoint::{EndpointView, format_cost};
use super::picker::{PickerInput, PickerItem, PickerOutcome, PickerViewModel};

/// What the cost line says before the figure or the reason: the next request
/// after a switch reads no cache the old account wrote.
pub const COST_STEM: &str = "The next request rewrites the cached prefix: ";

/// What the picker's list says while the hub has no such account to list.
const NO_SUCH_ACCOUNT: &str = "the hub lists no such account";

/// The cost of the switch as the confirmation states it: one of the four
/// forms of § Account popup, "The confirmation".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchCost {
    /// The breakdown is being counted: `counting…`.
    Counting,
    /// The breakdown is unavailable (no source, the session ended, a refusal,
    /// no request yet) or served no cost: `cost not known`.
    Unknown,
    /// The cache entry's lifetime has passed: `the cache has expired: no
    /// extra cost`.
    Expired,
    /// The cost if cold, in millionths of a dollar, API-equivalent.
    Warm {
        /// `cost_if_cold_micro_usd` of the breakdown.
        micro_usd: u64,
    },
}

impl SwitchCost {
    /// The cost from what the breakdown endpoint serves now. An answer that
    /// describes an earlier request than the latest (stale) still prices the
    /// cached prefix the holder keeps, so it is used as the breakdown rows use
    /// it. The expiry is counted down against the viewer's clock from the
    /// answer's receipt, as the breakdown's `Expires in` row does.
    pub fn from_endpoint(view: &EndpointView) -> Self {
        match view {
            EndpointView::Loading => Self::Counting,
            EndpointView::Unavailable | EndpointView::Ended | EndpointView::Failed(_) => {
                Self::Unknown
            }
            EndpointView::Ready { answer, age, .. } => {
                let cache = &answer.cache;
                let age_ms = u64::try_from(age.as_millis()).unwrap_or(u64::MAX);
                let counted_out =
                    cache.expires_in_ms.is_some_and(|left| left.saturating_sub(age_ms) == 0);
                if cache.expired || counted_out {
                    Self::Expired
                } else {
                    match answer.cost_if_cold_micro_usd {
                        Some(micro_usd) => Self::Warm { micro_usd },
                        None => Self::Unknown,
                    }
                }
            }
        }
    }

    /// The confirmation's cost line.
    pub fn text(&self) -> String {
        let tail = match self {
            Self::Counting => "counting\u{2026}".to_string(),
            Self::Unknown => "cost not known".to_string(),
            Self::Expired => "the cache has expired: no extra cost".to_string(),
            Self::Warm { micro_usd } => {
                format!("about ~{} if the cache is warm", format_cost(*micro_usd))
            }
        };
        format!("{COST_STEM}{tail}")
    }
}

/// The confirmation's target line for `choice`: `Switch to <account>`, or
/// `Switch to the account <strategy title> picks` for an Auto entry (`titles`
/// are the strategies the hub served).
pub fn target_text(choice: &AccountChoice, items: &AccountPickerItems) -> String {
    match choice {
        AccountChoice::Account(account) => format!("Switch to {account}"),
        AccountChoice::Strategy(strategy) => {
            let title = items
                .strategies
                .iter()
                .find(|served| {
                    ah_domain_types::AccountStrategy::parse(&served.name).ok() == Some(*strategy)
                })
                .map_or_else(|| strategy.title(), |served| served.title.as_str());
            format!("Switch to the account {title} picks")
        }
    }
}

/// The request choosing the picker item `id` sends: `target_account` for an
/// account, `strategy` (the strategy's name, `balanced` for the default) for
/// an Auto entry; never both.
pub fn request_for_item(id: &str) -> Option<AccountSwitchRequest> {
    Some(match choice_of_item_id(id)? {
        AccountChoice::Account(account) => AccountSwitchRequest {
            target_account: Some(account),
            strategy: None,
        },
        AccountChoice::Strategy(strategy) => AccountSwitchRequest {
            target_account: None,
            strategy: Some(strategy.name().to_string()),
        },
    })
}

/// What an input did to the flow, for the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowOutcome {
    /// The state changed (or the input was absorbed): redraw.
    Updated,
    /// Nothing for the flow.
    Ignored,
    /// The operator closed the picker without confirming: nothing was sent.
    Closed,
    /// The operator confirmed: send this request to the hub.
    Send(AccountSwitchRequest),
}

/// The open Switch Account picker. See the module documentation.
#[derive(Debug, Clone)]
pub struct AccountSwitchFlow {
    picker: PickerViewModel,
    /// The agent whose accounts it lists, as the hub names it.
    agent: String,
    /// What the picker's items were last built from: the served answer and
    /// the cost the confirmation states.
    shown: Option<(Arc<AccountPickerItems>, SwitchCost)>,
    /// The account a link or a viewer intent named, to highlight once the hub
    /// lists the accounts. Kept until it is applied.
    preselect: Option<String>,
}

impl AccountSwitchFlow {
    /// Open the picker for the session of `usage`, in its loading state until
    /// the hub's items arrive ([`Self::sync`]), and ask for the context
    /// breakdown whose cost the confirmation states. `None` when the
    /// session's account is not known to the hub yet (the picker needs its
    /// agent) or the session is pinned: the button is disabled then.
    pub fn open(usage: &SessionUsage) -> Option<Self> {
        Self::open_to(usage, None)
    }

    /// Open the picker with `to` highlighted once the hub's items arrive. An
    /// account the hub does not list leaves the first item highlighted.
    pub fn open_to(usage: &SessionUsage, to: Option<&str>) -> Option<Self> {
        let view = usage.account().view();
        let agent = session_agent(usage.current_account(), &view)?;
        if matches!(&view.alternates, AlternatesState::Ready(items) if items.pinned) {
            return None;
        }
        usage.open_context();
        let mut options = account_picker_options(&agent);
        options.confirm = true;
        let mut picker = PickerViewModel::new(options, Vec::new());
        picker.set_loading(true);
        let mut flow = Self {
            picker,
            agent,
            shown: None,
            preselect: to.map(str::to_string),
        };
        flow.sync(usage);
        Some(flow)
    }

    /// The agent whose accounts the picker lists.
    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// The picker, for drawing and for its hit zones.
    pub fn picker(&self) -> &PickerViewModel {
        &self.picker
    }

    /// Bring the picker up to date with what the hub and the breakdown
    /// endpoint served since the last call: the items once the hub answers, a
    /// failure in words, and the confirm text of every item with the cost as
    /// it stands. The filter, the highlight and the confirm step stay.
    pub fn sync(&mut self, usage: &SessionUsage) {
        let view = usage.account().view();
        match &view.alternates {
            AlternatesState::Ready(items) => {
                let cost = SwitchCost::from_endpoint(&usage.endpoint_view());
                let current = self.shown.as_ref().is_some_and(|(shown, shown_cost)| {
                    Arc::ptr_eq(shown, items) && *shown_cost == cost
                });
                if current {
                    return;
                }
                let now_ms = i64::try_from(usage.now_ms()).unwrap_or(i64::MAX);
                let confirm_items = account_picker_items(items, now_ms)
                    .into_iter()
                    .map(|item| with_confirmation(item, items, cost))
                    .collect();
                self.picker.set_items(confirm_items);
                self.shown = Some((Arc::clone(items), cost));
                if let Some(to) = self.preselect.take() {
                    // The named account opens at Switch Account's confirmation
                    // (`specs/Handling-AH-URL-Scheme.md` § Intent delivery to
                    // session viewers; SVSB-AREQ7: choosing an item opens the
                    // confirmation), which still needs Confirm before anything
                    // is sent. A miss, or an account that cannot be chosen,
                    // keeps the list with the first item highlighted; the name
                    // is not kept.
                    // Items are keyed by their item id, not the account name.
                    if self.picker.highlight_id(&account_item_id(&to)) {
                        let _ = self.picker.handle(PickerInput::Activate);
                    }
                }
            }
            AlternatesState::NotAsked => {
                if self.shown.is_none() {
                    self.picker.set_error(NO_SUCH_ACCOUNT);
                }
            }
            AlternatesState::Loading => {
                if self.shown.is_none() {
                    self.picker.set_loading(true);
                }
            }
            AlternatesState::Failed(error) => {
                if self.shown.is_none() {
                    self.picker.set_error(error.reason());
                }
            }
        }
    }

    /// Apply one input of the picker. The confirm step is the picker's:
    /// choosing an item shows the confirmation, `Esc` there is Back (the list
    /// as it was) and a second `Esc` closes; only Confirm yields
    /// [`FlowOutcome::Send`].
    pub fn handle(&mut self, input: PickerInput) -> FlowOutcome {
        match self.picker.handle(input) {
            PickerOutcome::Updated | PickerOutcome::Refused => FlowOutcome::Updated,
            PickerOutcome::Ignored | PickerOutcome::HeaderAction => FlowOutcome::Ignored,
            PickerOutcome::Closed => FlowOutcome::Closed,
            PickerOutcome::Chosen(id) => {
                request_for_item(&id).map_or(FlowOutcome::Ignored, FlowOutcome::Send)
            }
        }
    }
}

/// `item` with the confirmation text of the switch to it.
fn with_confirmation(item: PickerItem, items: &AccountPickerItems, cost: SwitchCost) -> PickerItem {
    match choice_of_item_id(&item.id) {
        Some(choice) => {
            let text = format!("{}\n{}", target_text(&choice, items), cost.text());
            item.with_confirm_text(text)
        }
        None => item,
    }
}

#[cfg(test)]
mod tests {
    //! The pure rules: the four forms of the cost line and the request an
    //! item sends.

    use super::*;

    #[test]
    fn the_four_cost_forms_are_the_specs_words() {
        assert_eq!(
            SwitchCost::Warm { micro_usd: 79_200 }.text(),
            "The next request rewrites the cached prefix: about ~$0.0792 if the cache is warm"
        );
        assert_eq!(
            SwitchCost::Counting.text(),
            "The next request rewrites the cached prefix: counting\u{2026}"
        );
        assert_eq!(
            SwitchCost::Unknown.text(),
            "The next request rewrites the cached prefix: cost not known"
        );
        assert_eq!(
            SwitchCost::Expired.text(),
            "The next request rewrites the cached prefix: the cache has expired: no extra cost"
        );
    }

    #[test]
    fn an_account_item_sends_its_target_and_an_auto_item_its_strategy_never_both() {
        assert_eq!(
            request_for_item("account:backup"),
            Some(AccountSwitchRequest {
                target_account: Some("backup".to_string()),
                strategy: None
            })
        );
        for (id, name) in [
            ("auto:balanced", "balanced"),
            ("auto:highest-limit", "highest-limit"),
            ("auto:round-robin", "round-robin"),
        ] {
            assert_eq!(
                request_for_item(id),
                Some(AccountSwitchRequest {
                    target_account: None,
                    strategy: Some(name.to_string())
                }),
                "{id}"
            );
        }
        assert_eq!(request_for_item("other:x"), None);
    }
}
