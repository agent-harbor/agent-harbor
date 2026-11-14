// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account picker (ACCP-AREQ1, ACCP-AREQ2 of
//! `specs/Credentials-Management.md`; Task-Entry-TUI-PRD.md section 6.3.5): the
//! one place the dashboard chooses an account, an instance of the shared picker
//! ([`PickerViewModel`], TPK-AREQ1 to TPK-AREQ5 of `specs/TUI-PRD.md`).
//!
//! What lives here is what the instance supplies and nothing else:
//!
//! - **The data source** ([`AccountPickerApi`]): `GET /api/v1/account-picker`,
//!   read through the daemon (or the hub in remote mode). The picker lists what
//!   the server serves and shows its figures as stated; a client never
//!   computes a headroom or a reason of its own.
//! - **The items** ([`account_picker_items`]), in the order the endpoint
//!   answers: the **Auto** entries first (the default strategy, then the
//!   others), then every account with its plan, its headroom and its reset. A
//!   limited, policy-denied, current or unavailable account is a *disabled*
//!   item with the server's reason, so the picker shows it muted and Enter on
//!   it chooses nothing. The match fields are the account's name and plan.
//! - **The row of the launch options** ([`AgentAccountChoice`]): one per agent
//!   of the draft, showing the choice (`Auto . balanced`, `Auto . <strategy>`
//!   or the account's name) and carried into the launch as the entry's
//!   `settings` ([`ah_domain_types::AccountChoice`]).
//!
//! At launch there is no confirm step (ACCP-AREQ2); the instance leaves
//! [`PickerOptions::confirm`] off.

use std::sync::Arc;

use ah_domain_types::{AccountChoice, AccountStrategy, AgentChoice, AgentSoftware};
use ah_rest_api_contract::{AccountPickerAccount, AccountPickerItems};
use async_trait::async_trait;

use super::picker::{PickerItem, PickerOptions, PickerSegment, PickerViewModel};

/// The id prefix of an Auto (strategy) item.
const AUTO_PREFIX: &str = "auto:";
/// The id prefix of an account item.
const ACCOUNT_PREFIX: &str = "account:";
/// The text between the parts of a row ("Auto . balanced").
const SEPARATOR: &str = " \u{b7} ";

/// Where the account picker reads its items.
#[async_trait]
pub trait AccountPickerApi: Send + Sync {
    /// `GET /api/v1/account-picker?agent=<agent>[&sessionId=<id>][&repo=<url>]`.
    async fn items(
        &self,
        agent: &str,
        session_id: Option<&str>,
        repo: Option<&str>,
    ) -> Result<AccountPickerItems, String>;
}

#[async_trait]
impl AccountPickerApi for ah_rest_client::RestClient {
    async fn items(
        &self,
        agent: &str,
        session_id: Option<&str>,
        repo: Option<&str>,
    ) -> Result<AccountPickerItems, String> {
        self.get_account_picker(agent, session_id, repo)
            .await
            .map_err(|error| error.to_string())
    }
}

/// The dashboard's handle on an [`AccountPickerApi`].
pub type AccountPickerSource = Arc<dyn AccountPickerApi>;

/// The wall clock the picker states a reset against ("resets in 12m").
/// Separate from the dashboard's monotonic clock because a reset is a calendar
/// instant; injectable so a test states the same figures every run.
pub trait WallClock: Send + Sync {
    /// Now, in Unix milliseconds.
    fn now_ms(&self) -> i64;
}

/// The production wall clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemWallClock;

impl WallClock for SystemWallClock {
    fn now_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }
}

/// One Account row of the advanced launch options: an agent of the draft and
/// what its launch chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentAccountChoice {
    /// The agent the row is for.
    pub agent: AgentSoftware,
    /// The row's label (`Account (claude)`; a second entry of the same agent
    /// is numbered).
    pub label: String,
    /// What the launch chose; the default strategy until the operator picks.
    pub choice: AccountChoice,
}

impl AgentAccountChoice {
    /// The row's value text (`Auto . balanced`, `Auto . <strategy>`, an
    /// account's name).
    pub fn display(&self) -> String {
        self.choice.display()
    }
}

/// The rows for a draft's `agents`, keeping the choice of each row of
/// `previous` that is still for the same agent (the draft's agents may have
/// changed since the options were last opened).
pub fn account_rows_for(
    agents: &[AgentChoice],
    previous: &[AgentAccountChoice],
) -> Vec<AgentAccountChoice> {
    agents
        .iter()
        .enumerate()
        .map(|(index, agent)| {
            let software = agent.agent.software;
            let name = software.cli_arg();
            let same_before =
                agents[..index].iter().filter(|other| other.agent.software == software).count();
            let same_total = agents.iter().filter(|other| other.agent.software == software).count();
            let label = if same_total > 1 {
                format!("Account ({name} #{})", same_before + 1)
            } else {
                format!("Account ({name})")
            };
            let choice = previous
                .get(index)
                .filter(|row| row.agent == software)
                .map(|row| row.choice.clone())
                .unwrap_or_default();
            AgentAccountChoice {
                agent: software,
                label,
                choice,
            }
        })
        .collect()
}

/// `agents` with each entry's account choice written into its `settings`
/// (`account`, or `accountsStrategy` for a strategy other than the default,
/// nothing for the default): what the launch carries as `--account NAME` /
/// `--accounts-strategy NAME` locally and as `agents[].settings` over REST.
/// A row that is not for its entry's agent any more (the draft's agents
/// changed) is ignored, so a pin never lands on another agent.
pub fn apply_account_choices(
    mut agents: Vec<AgentChoice>,
    rows: &[AgentAccountChoice],
) -> Vec<AgentChoice> {
    for (agent, row) in agents.iter_mut().zip(rows) {
        if row.agent != agent.agent.software {
            continue;
        }
        agent.settings.remove(ah_domain_types::SETTING_ACCOUNT);
        agent.settings.remove(ah_domain_types::SETTING_ACCOUNTS_STRATEGY);
        agent.settings.extend(row.choice.to_settings());
    }
    agents
}

/// The picker's options: no confirm step at launch (ACCP-AREQ2), the user's
/// selection-dialog style (modal by default).
pub fn account_picker_options(agent: &str) -> PickerOptions {
    let mut options = PickerOptions::new(format!("Account \u{b7} {agent}"));
    options.placeholder = "Type to search accounts...".to_string();
    options.loading_text = "Loading accounts...".to_string();
    options.empty_text = "No accounts.".to_string();
    options.no_match_text = "No matching account.".to_string();
    options
}

/// The id of the Auto item for `strategy`.
pub fn strategy_item_id(strategy: AccountStrategy) -> String {
    format!("{AUTO_PREFIX}{}", strategy.name())
}

/// The id of the item for `account`.
pub fn account_item_id(account: &str) -> String {
    format!("{ACCOUNT_PREFIX}{account}")
}

/// The id of the item that stands for `choice`.
pub fn item_id_of_choice(choice: &AccountChoice) -> String {
    match choice {
        AccountChoice::Strategy(strategy) => strategy_item_id(*strategy),
        AccountChoice::Account(account) => account_item_id(account),
    }
}

/// What choosing the item `id` means for the launch.
pub fn choice_of_item_id(id: &str) -> Option<AccountChoice> {
    if let Some(name) = id.strip_prefix(AUTO_PREFIX) {
        return AccountStrategy::parse(name).ok().map(AccountChoice::Strategy);
    }
    id.strip_prefix(ACCOUNT_PREFIX)
        .filter(|name| !name.is_empty())
        .map(|name| AccountChoice::Account(name.to_string()))
}

/// `64% left`, as the endpoint's remaining share states it.
fn percent_left(remaining_fraction: f64) -> String {
    format!(
        "{}% left",
        (remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as i64
    )
}

/// `resets in 12m`, `resets in 1h 5m`, `resets in 2d 3h`.
pub fn reset_in(resets_at_ms: i64, now_ms: i64) -> String {
    format!(
        "resets in {}",
        ah_rest_api_contract::format_span_ms(resets_at_ms - now_ms)
    )
}

fn account_item(account: &AccountPickerAccount, now_ms: i64) -> PickerItem {
    let mut fields = vec![account.account.clone()];
    if let Some(plan) = &account.plan {
        fields.push(plan.clone());
    }
    let mut item = PickerItem::new(account_item_id(&account.account), account.account.clone())
        .with_match_fields(fields);
    if let Some(plan) = &account.plan {
        item = item.with_trailing(PickerSegment::muted(format!("{SEPARATOR}{plan}")));
    }
    match &account.headroom {
        Some(headroom) => {
            item = item.with_trailing(PickerSegment::muted(format!(
                "{SEPARATOR}{} {}",
                headroom.window,
                percent_left(headroom.remaining_fraction)
            )));
            // A limited account's reason already says when it resets.
            let limited = account.disabled.as_ref().is_some_and(|d| {
                d.reason == ah_rest_api_contract::AccountPickerDisabledReason::Limited
            });
            if let (Some(resets_at), false) = (account.resets_at_ms, limited) {
                item = item.with_trailing(PickerSegment::muted(format!(
                    "{SEPARATOR}{}",
                    reset_in(resets_at, now_ms)
                )));
            }
        }
        // Never a guess: an account with no reading says so.
        None => item = item.with_trailing(PickerSegment::muted(format!("{SEPARATOR}no reading"))),
    }
    if let Some(disabled) = &account.disabled {
        item = item.disabled(disabled.message.clone());
    }
    item
}

/// The picker's items from the endpoint's answer: the Auto entries the client
/// understands, in the order the server answers (the default first), then the
/// accounts in the order the server answers. `now_ms` states the resets.
pub fn account_picker_items(items: &AccountPickerItems, now_ms: i64) -> Vec<PickerItem> {
    let strategies = items.strategies.iter().filter_map(|served| {
        // A strategy this client does not know cannot be carried into a
        // launch (the server would refuse it), so it is not offered.
        let strategy = AccountStrategy::parse(&served.name).ok()?;
        Some(
            PickerItem::new(
                strategy_item_id(strategy),
                format!("Auto{SEPARATOR}{}", served.title),
            )
            .with_match_fields(["Auto", served.name.as_str(), served.title.as_str()])
            .with_trailing(PickerSegment::muted(format!(
                "{SEPARATOR}{}",
                served.description
            ))),
        )
    });
    strategies
        .chain(items.accounts.iter().map(|account| account_item(account, now_ms)))
        .collect()
}

/// The state of the open account picker: whose row it is for and the picker
/// itself, which shows the loading state until the endpoint answers.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountPickerState {
    /// The draft whose launch options opened it.
    pub draft_id: String,
    /// The Account row it chooses for (an index among the draft's agents).
    pub row: usize,
    /// The agent whose accounts it lists.
    pub agent: AgentSoftware,
    /// The picker dialog.
    pub picker: PickerViewModel,
    /// Which request the items are for: an answer to an earlier one (the
    /// picker was closed and reopened) is dropped.
    pub generation: u64,
}

impl AccountPickerState {
    /// A picker in the loading state, highlighting `current`'s item once the
    /// items arrive.
    pub fn loading(draft_id: String, row: usize, agent: AgentSoftware, generation: u64) -> Self {
        let mut picker = PickerViewModel::new(account_picker_options(agent.cli_arg()), Vec::new());
        picker.set_loading(true);
        Self {
            draft_id,
            row,
            agent,
            picker,
            generation,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_ids_round_trip_to_the_choice_they_stand_for() {
        for choice in [
            AccountChoice::default(),
            AccountChoice::Strategy(AccountStrategy::HighestLimit),
            AccountChoice::Strategy(AccountStrategy::RoundRobin),
            AccountChoice::Account("work".to_string()),
            AccountChoice::Account("a:b".to_string()),
        ] {
            assert_eq!(choice_of_item_id(&item_id_of_choice(&choice)), Some(choice));
        }
        assert_eq!(choice_of_item_id("auto:default"), None);
        assert_eq!(choice_of_item_id("account:"), None);
        assert_eq!(choice_of_item_id("other:x"), None);
    }

    #[test]
    fn resets_are_said_in_two_units() {
        assert_eq!(reset_in(1_000, 1_000), "resets in <1m");
        assert_eq!(reset_in(12 * 60_000, 0), "resets in 12m");
        assert_eq!(reset_in(65 * 60_000, 0), "resets in 1h 5m");
        assert_eq!(reset_in(26 * 60 * 60_000, 0), "resets in 1d 2h");
        assert_eq!(reset_in(-5, 0), "resets in <1m");
    }
}
