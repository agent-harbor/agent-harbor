// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Gmail settings-UI playbook, for Consumer Gmail and for Google
//! Workspace without domain-wide delegation
//! (`specs/Email-Login-Link-Forwarding.md` § 4, "Provider playbooks" and
//! "Reading the settings pages").
//!
//! Steps:
//!
//! 1. `pre-change-step-up-checkpoint` — Google often re-authenticates before
//!    settings changes;
//! 2. `register-forwarding-address` — "Forwarding and POP/IMAP"
//!    (`#settings/fwdandpop`): "Add a forwarding address", the inbound
//!    address, "Next", "Proceed" in the confirmation popup, "OK" (or "Re-send
//!    email" when the address is already listed and still pending); Gmail
//!    then mails the confirmation;
//! 3. `await-confirmation` — the `ForwardingSetupSession` takes it and the
//!    follower confirms the destination;
//! 4. `keep-global-forwarding-disabled` — "Disable forwarding" is kept (or,
//!    if forward-all targets the inbound address, selected and saved);
//! 5. `create-sender-filter` — "Filters and Blocked Addresses"
//!    (`#settings/filters`): "Create a new filter", From = the profile
//!    domains, "Create filter", "Forward it to" the inbound address, "Create
//!    filter";
//! 6. `verify-scope`.
//!
//! # Reading the state
//!
//! [`GmailUiPlaybook::observe`] reads what Gmail shows a person: accessible
//! roles, names and text, through [`GmailUiLocators`], the one table of every
//! locator the playbook uses. It never uses Gmail's element ids, class names
//! or generated attributes. The labels follow Gmail's settings pages as Google
//! documents them (<https://support.google.com/mail/answer/10957>); the M23
//! interactive live verification confirms them against the real pages and
//! corrects the table.
//!
//! The state feeds the scope gate, and a gate that misses a filter could
//! pass an unscoped rule. So the reader **fails closed** (`unexpected-page`)
//! instead of guessing whenever a filter row mentions the inbound address but
//! does not parse as "Matches: … Do this: …" (or parses without forwarding
//! to it), forward-all is on but its destination cannot be read, the
//! Forwarding region mentions
//! the inbound address but it is neither a confirmed nor a pending address, a
//! region it reads is missing, a locator that must match once matches several
//! elements, or a text it must read whole was truncated.
//!
//! Gmail's settings are a single-page app routed by URL fragment; the
//! hermetic mock, which renders without JavaScript, serves each settings tab
//! at a path instead (`/gmail/settings/fwdandpop`).

use std::time::Duration;

use super::PlaybookError;
use super::browser::{BrowserError, ElementInfo};
use super::html::Locator;
use super::provider::MailProvider;
use super::runner::{AppliedChange, Playbook, RunContext, StepKind, StepSpec};
use super::scope::{
    ForwardingAddress, ForwardingFilter, ForwardingState, GlobalForwarding, sender_criterion,
};

/// The production settings URLs.
const FWDANDPOP_URL: &str = "https://mail.google.com/mail/u/0/#settings/fwdandpop";
const FILTERS_URL: &str = "https://mail.google.com/mail/u/0/#settings/filters";

/// How long a settings page or a dialog may take to show the element a step
/// waits for.
const PAGE_WAIT: Duration = Duration::from_secs(30);
/// How long to wait for the optional notice after "Proceed".
const NOTICE_WAIT: Duration = Duration::from_secs(10);

/// The locators of the Gmail settings pages the playbook uses (module
/// documentation, "Reading the state"). One table, so a change in Gmail's
/// pages is fixed in one place.
pub struct GmailUiLocators;

impl GmailUiLocators {
    /// The "Forwarding" region of the Forwarding and POP/IMAP tab.
    pub fn forwarding_region() -> Locator {
        Locator::role("region", "Forwarding")
    }
    /// The rows of the Forwarding region (pending addresses are read from
    /// them).
    pub fn forwarding_rows() -> Locator {
        Locator::role_any("row").within(Self::forwarding_region())
    }
    /// "Add a forwarding address".
    pub fn add_address() -> Locator {
        Locator::role("button", "Add a forwarding address").within(Self::forwarding_region())
    }
    /// The dialog "Add a forwarding address" opens.
    pub fn add_dialog() -> Locator {
        Locator::role("dialog", "Add a forwarding address")
    }
    /// The address textbox of the add dialog.
    pub fn address_input() -> Locator {
        Locator::role_any("textbox").within(Self::add_dialog())
    }
    /// "Next" in the add dialog.
    pub fn next() -> Locator {
        Locator::role("button", "Next").within(Self::add_dialog())
    }
    /// "Proceed" in the confirmation popup.
    pub fn proceed() -> Locator {
        Locator::role("button", "Proceed")
    }
    /// "OK" on the notice that the confirmation was sent.
    pub fn ok() -> Locator {
        Locator::role("button", "OK")
    }
    /// "Re-send email" of the pending address (the region must have exactly
    /// one).
    pub fn resend() -> Locator {
        Locator::role("button", "Re-send email").within(Self::forwarding_region())
    }
    /// The "Disable forwarding" radio button.
    pub fn disable_forwarding() -> Locator {
        Locator::role("radio", "Disable forwarding")
    }
    /// The "Forward a copy of incoming mail to" radio button.
    pub fn forward_copy() -> Locator {
        Locator::role("radio", "Forward a copy of incoming mail to")
    }
    /// The combobox next to "Forward a copy of incoming mail to", which
    /// offers the confirmed addresses only.
    pub fn forward_copy_target() -> Locator {
        Locator::role("combobox", "Forward a copy of incoming mail to")
    }
    /// "Save Changes".
    pub fn save_changes() -> Locator {
        Locator::role("button", "Save Changes")
    }
    /// The "Filters" region of the Filters and Blocked Addresses tab.
    pub fn filters_region() -> Locator {
        Locator::role("region", "Filters")
    }
    /// The rows of the filter list.
    pub fn filter_rows() -> Locator {
        Locator::role_any("row").within(Self::filters_region())
    }
    /// "Create a new filter".
    pub fn create_new_filter() -> Locator {
        Locator::role("link", "Create a new filter")
    }
    /// The filter's "From" criterion.
    pub fn from_criterion() -> Locator {
        Locator::label("From")
    }
    /// "Create filter" (on the criteria and on the actions page).
    pub fn create_filter() -> Locator {
        Locator::role("button", "Create filter")
    }
    /// The "Forward it to" action checkbox.
    pub fn forward_it_to() -> Locator {
        Locator::role("checkbox", "Forward it to")
    }
    /// The forwarding destination beside "Forward it to".
    pub fn forward_it_to_address() -> Locator {
        Locator::role("combobox", "Forward it to")
    }
}

/// A locator's label for a recipe (every locator used here is named).
fn label(locator: Locator) -> String {
    locator.accessible_name().unwrap_or_default().to_string()
}

/// The manual forwarding recipe (§ 6 of the spec; [`super::manual`]) for
/// Gmail or Google Workspace, in the labels of [`GmailUiLocators`] and with
/// the sender criterion the playbook types ([`sender_criterion`]): a filter
/// `from:(mail.anthropic.com)` with "Forward it to" the login address, after
/// the address is registered and confirmed as a forwarding address.
pub fn manual_recipe(provider: MailProvider, domains: &[String]) -> super::manual::ManualRecipe {
    let criterion = sender_criterion(domains);
    let action = label(GmailUiLocators::forward_it_to());
    super::manual::ManualRecipe::new(
        provider.id(),
        domains,
        Some(FILTERS_URL.to_string()),
        vec![
            format!(
                "Open Settings → Forwarding and POP/IMAP ({FWDANDPOP_URL}), choose \"{}\", \
                 enter the forwarding address above and confirm it with the code Google mails \
                 to it (`ah credentials email-forwarding receive <ACCOUNT> --profile \
                 google-forwarding-confirmation --reveal` shows the code).",
                label(GmailUiLocators::add_address())
            ),
            format!(
                "Keep \"{}\" selected there: forwarding a copy of all incoming mail is never \
                 needed.",
                label(GmailUiLocators::disable_forwarding())
            ),
            format!(
                "Open Settings → Filters and Blocked Addresses ({FILTERS_URL}), choose \"{}\", \
                 enter {criterion} in \"{}\" and leave every other criterion empty.",
                label(GmailUiLocators::create_new_filter()),
                label(GmailUiLocators::from_criterion())
            ),
            format!(
                "Choose \"{}\", check \"{action}\", pick the forwarding address and choose \
                 \"{}\" again.",
                label(GmailUiLocators::create_filter()),
                label(GmailUiLocators::create_filter())
            ),
        ],
        format!("from:({criterion})"),
        action,
    )
}

/// One row of Gmail's filter list as the scope gate sees it, or `None` when
/// the row is not "Matches: <criteria> Do this: <actions>".
///
/// The sender criterion is the `from:` term with Gmail's parentheses removed
/// (`from:(mail.anthropic.com)` → `mail.anthropic.com`). A criteria line with
/// anything besides one `from:` term is kept whole as the sender criterion,
/// which the gate refuses as not sender-scoped; one with no `from:` term has
/// no sender criterion. The forwarding action is the `Forward to <address>`
/// item of the comma-separated actions. A "Forward to" without an address
/// does not parse.
pub fn parse_gmail_filter_row(text: &str) -> Option<ForwardingFilter> {
    let matches_at = text.find("Matches:")?;
    let actions_at = text.find("Do this:")?;
    if actions_at < matches_at {
        return None;
    }
    let criteria = text[matches_at + "Matches:".len()..actions_at].trim();
    let actions = text[actions_at + "Do this:".len()..].trim();
    if criteria.is_empty() || actions.is_empty() {
        return None;
    }
    let from = if let Some(rest) = criteria.strip_prefix("from:") {
        let (term, after) = match rest.strip_prefix('(') {
            Some(inner) => {
                let close = inner.find(')')?;
                (&inner[..close], inner[close + 1..].trim())
            }
            None => {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                (&rest[..end], rest[end..].trim())
            }
        };
        if term.trim().is_empty() {
            return None;
        }
        if after.is_empty() {
            Some(term.trim().to_string())
        } else {
            Some(criteria.to_string())
        }
    } else if criteria.contains("from:") {
        Some(criteria.to_string())
    } else {
        None
    };
    let mut forward_to = None;
    for action in actions.split(',') {
        let action = action.trim();
        if let Some(rest) = action.strip_prefix("Forward to") {
            let address = rest
                .split_whitespace()
                .next()
                .map(|a| a.trim_matches(|c: char| matches!(c, '<' | '>' | '(' | ')' | '.' | ';')))
                .filter(|a| a.contains('@'))?;
            forward_to = Some(address.to_ascii_lowercase());
        }
    }
    Some(ForwardingFilter::gmail(from, forward_to))
}

/// Every address-looking word of `text`, lowercased.
fn addresses_in(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| {
                !(c.is_alphanumeric() || matches!(c, '@' | '.' | '-' | '_' | '+'))
            })
        })
        .filter(|w| w.contains('@') && !w.starts_with('@') && !w.ends_with('@'))
        .map(str::to_ascii_lowercase)
        .collect()
}

fn mentions(text: &str, address: &str) -> bool {
    text.to_ascii_lowercase().contains(&address.to_ascii_lowercase())
}

/// The address an option of Gmail's forwarding combobox names (its value,
/// else the first address in its label, as in "x@example.org (in use)").
fn option_address(value: &str, label: &str) -> Option<String> {
    if value.contains('@') {
        return Some(value.trim().to_ascii_lowercase());
    }
    addresses_in(label).into_iter().next()
}

/// A text the reader must see whole.
fn whole(info: &ElementInfo, what: &str) -> Result<(), PlaybookError> {
    if info.text_truncated {
        return Err(PlaybookError::Page(format!(
            "{what} is too long to read safely"
        )));
    }
    Ok(())
}

/// At most one element; several are refused.
fn at_most_one(
    mut infos: Vec<ElementInfo>,
    what: &str,
) -> Result<Option<ElementInfo>, PlaybookError> {
    match infos.len() {
        0 => Ok(None),
        1 => Ok(infos.pop()),
        _ => Err(PlaybookError::Page(format!(
            "the settings page shows more than one {what}"
        ))),
    }
}

/// Exactly one element.
fn exactly_one(infos: Vec<ElementInfo>, what: &str) -> Result<ElementInfo, PlaybookError> {
    at_most_one(infos, what)?
        .ok_or_else(|| PlaybookError::Page(format!("the settings page shows no {what}")))
}

/// The Gmail settings-UI playbook (module documentation).
#[derive(Debug, Clone, Copy)]
pub struct GmailUiPlaybook {
    provider: MailProvider,
}

impl GmailUiPlaybook {
    /// The playbook for `provider`, which must be Consumer Gmail or Google
    /// Workspace.
    pub fn new(provider: MailProvider) -> Result<Self, PlaybookError> {
        match provider {
            MailProvider::ConsumerGmail | MailProvider::GoogleWorkspace => Ok(Self { provider }),
            other => Err(PlaybookError::Invalid(format!(
                "the Gmail settings playbook does not drive {other}"
            ))),
        }
    }

    /// The Forwarding and POP/IMAP URL under the run's target (the window
    /// opens here).
    pub fn fwdandpop_url(target: &super::PlaybookTarget) -> String {
        target.url(FWDANDPOP_URL, "/gmail/settings/fwdandpop")
    }

    fn filters_url(cx: &RunContext<'_>) -> String {
        cx.target().url(FILTERS_URL, "/gmail/settings/filters")
    }

    async fn open_fwdandpop(cx: &RunContext<'_>) -> Result<(), PlaybookError> {
        cx.goto(&Self::fwdandpop_url(cx.target())).await?;
        if !cx.wait_for(&GmailUiLocators::add_address(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "the Forwarding and POP/IMAP settings did not load".to_string(),
            ));
        }
        Ok(())
    }

    async fn open_filters(cx: &RunContext<'_>) -> Result<(), PlaybookError> {
        cx.goto(&Self::filters_url(cx)).await?;
        if !cx.wait_for(&GmailUiLocators::create_new_filter(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "the Filters and Blocked Addresses settings did not load".to_string(),
            ));
        }
        Ok(())
    }

    /// The forwarding addresses and global forwarding, from the Forwarding
    /// region of the loaded Forwarding and POP/IMAP page.
    async fn read_forwarding(
        cx: &RunContext<'_>,
    ) -> Result<(Vec<ForwardingAddress>, GlobalForwarding), PlaybookError> {
        let inbound = cx.inbound();
        let region = exactly_one(
            cx.query(&GmailUiLocators::forwarding_region()).await?,
            "Forwarding section",
        )?;
        whole(&region, "the Forwarding section")?;

        // Confirmed addresses: the combobox offers confirmed ones only.
        let target = at_most_one(
            cx.query(&GmailUiLocators::forward_copy_target()).await?,
            "forwarding destination list",
        )?;
        let mut addresses: Vec<ForwardingAddress> = Vec::new();
        let mut selected = None;
        if let Some(target) = &target {
            for option in &target.options {
                let Some(email) = option_address(&option.value, &option.label) else {
                    continue;
                };
                if option.selected {
                    selected = Some(email.clone());
                }
                if !addresses.iter().any(|a| a.email == email) {
                    addresses.push(ForwardingAddress {
                        email,
                        confirmed: true,
                    });
                }
            }
        }

        // Pending addresses: a row naming the address next to "Re-send email".
        for row in cx.query(&GmailUiLocators::forwarding_rows()).await? {
            whole(&row, "a row of the Forwarding section")?;
            if !row.text.contains("Re-send email") {
                continue;
            }
            for email in addresses_in(&row.text) {
                if !addresses.iter().any(|a| a.email == email) {
                    addresses.push(ForwardingAddress {
                        email,
                        confirmed: false,
                    });
                }
            }
        }
        if mentions(&region.text, inbound)
            && !addresses.iter().any(|a| a.email.eq_ignore_ascii_case(inbound))
        {
            return Err(PlaybookError::Page(
                "the Forwarding section mentions the login address but shows it neither as a \
                 confirmed nor as a pending forwarding address"
                    .to_string(),
            ));
        }

        // Global forwarding: the radio group (absent when no address exists).
        let disable = at_most_one(
            cx.query(&GmailUiLocators::disable_forwarding()).await?,
            "\"Disable forwarding\" option",
        )?;
        let copy = at_most_one(
            cx.query(&GmailUiLocators::forward_copy()).await?,
            "\"Forward a copy of incoming mail to\" option",
        )?;
        let global = match (disable, copy) {
            (None, None) => GlobalForwarding::Disabled,
            (Some(_), Some(copy)) => {
                if copy.checked == Some(true) {
                    // Forward-all is on: its destination must be read, or
                    // the gate could miss forward-all to the login address.
                    let to = selected.ok_or_else(|| {
                        PlaybookError::Page(
                            "forwarding of all incoming mail is on, but its destination could \
                             not be read"
                                .to_string(),
                        )
                    })?;
                    GlobalForwarding::Enabled { to }
                } else {
                    GlobalForwarding::Disabled
                }
            }
            _ => {
                return Err(PlaybookError::Page(
                    "the forwarding options are incomplete".to_string(),
                ));
            }
        };
        Ok((addresses, global))
    }

    /// The filters of the loaded Filters page (module documentation).
    async fn read_filters(cx: &RunContext<'_>) -> Result<Vec<ForwardingFilter>, PlaybookError> {
        let inbound = cx.inbound();
        let region = exactly_one(
            cx.query(&GmailUiLocators::filters_region()).await?,
            "Filters section",
        )?;
        whole(&region, "the Filters section")?;
        let mut filters = Vec::new();
        let mut a_row_mentions_inbound = false;
        for row in cx.query(&GmailUiLocators::filter_rows()).await? {
            whole(&row, "a filter")?;
            let row_mentions = mentions(&row.text, inbound);
            a_row_mentions_inbound |= row_mentions;
            match parse_gmail_filter_row(&row.text) {
                // A row that names the login address anywhere but as its
                // forwarding destination is not understood: refuse it rather
                // than read it as a filter that does not forward there.
                Some(filter)
                    if row_mentions
                        && !filter
                            .forward_to
                            .as_deref()
                            .is_some_and(|to| to.eq_ignore_ascii_case(inbound)) =>
                {
                    return Err(PlaybookError::Page(
                        "a filter mentions the login address but not as where it forwards"
                            .to_string(),
                    ));
                }
                Some(filter) => filters.push(filter),
                // A row that names the login address must be understood:
                // otherwise the gate could pass an unscoped rule.
                None if row_mentions => {
                    return Err(PlaybookError::Page(
                        "a filter mentions the login address but could not be read".to_string(),
                    ));
                }
                None => {}
            }
        }
        if mentions(&region.text, inbound) && !a_row_mentions_inbound {
            return Err(PlaybookError::Page(
                "the Filters section mentions the login address outside any filter".to_string(),
            ));
        }
        Ok(filters)
    }
}

const REGISTER: &str = "register-forwarding-address";
const KEEP_GLOBAL_OFF: &str = "keep-global-forwarding-disabled";
const CREATE_FILTER: &str = "create-sender-filter";

/// Locator errors of a step that must not leak into the report as a raw
/// locator failure: replaced by a page error that says what was missing.
fn page_error(error: PlaybookError, what: &str) -> PlaybookError {
    match error {
        PlaybookError::Browser(
            BrowserError::NotFound(_) | BrowserError::Ambiguous(_) | BrowserError::WrongElement(_),
        ) => PlaybookError::Page(what.to_string()),
        other => other,
    }
}

#[async_trait::async_trait]
impl Playbook for GmailUiPlaybook {
    fn provider(&self) -> MailProvider {
        self.provider
    }

    fn uses_browser(&self) -> bool {
        true
    }

    fn steps(&self) -> Vec<StepSpec> {
        vec![
            StepSpec::new(
                "pre-change-step-up-checkpoint",
                StepKind::StepUp,
                "pause if Google asks you to confirm it's you before settings changes",
            ),
            StepSpec::triggering(
                REGISTER,
                StepKind::Browser,
                "add the login address as a Gmail forwarding address",
            ),
            StepSpec::new(
                "await-confirmation",
                StepKind::AwaitConfirmation,
                "take Gmail's forwarding confirmation from the login mailbox and confirm it",
            ),
            StepSpec::new(
                KEEP_GLOBAL_OFF,
                StepKind::Browser,
                "keep forwarding of all incoming mail disabled",
            ),
            StepSpec::new(
                CREATE_FILTER,
                StepKind::Browser,
                "create a filter that forwards only the provider's login mail",
            ),
            StepSpec::new(
                "verify-scope",
                StepKind::Verify,
                "verify the rule is sender-scoped and global forwarding is off",
            ),
        ]
    }

    async fn observe(&self, cx: &RunContext<'_>) -> Result<ForwardingState, PlaybookError> {
        Self::open_fwdandpop(cx).await?;
        let (addresses, global) = Self::read_forwarding(cx).await?;
        Self::open_filters(cx).await?;
        let filters = Self::read_filters(cx).await?;
        Ok(ForwardingState {
            addresses,
            global,
            filters,
        })
    }

    fn satisfied(&self, step: &StepSpec, state: &ForwardingState, cx: &RunContext<'_>) -> bool {
        let inbound = cx.inbound();
        match step.id {
            REGISTER => {
                state.is_confirmed(inbound)
                    || (state.address(inbound).is_some() && cx.confirmation_requested())
            }
            KEEP_GLOBAL_OFF => !state.global_forwards_to(inbound),
            CREATE_FILTER => state.has_scoped_filter(inbound, cx.sender_domains()),
            _ => false,
        }
    }

    async fn run_step(
        &self,
        step: &StepSpec,
        state: &ForwardingState,
        cx: &RunContext<'_>,
    ) -> Result<Vec<AppliedChange>, PlaybookError> {
        let inbound = cx.inbound();
        match step.id {
            REGISTER => {
                Self::open_fwdandpop(cx).await?;
                if state.address(inbound).is_some() {
                    // Listed but pending from an earlier attempt: its mail
                    // was sent before this run's login opened. Ask again.
                    cx.click(&GmailUiLocators::resend()).await.map_err(|e| {
                        page_error(
                            e,
                            "Gmail offers no single \"Re-send email\" for the pending login address",
                        )
                    })?;
                    return Ok(Vec::new());
                }
                cx.click(&GmailUiLocators::add_address()).await?;
                if !cx.wait_for(&GmailUiLocators::address_input(), PAGE_WAIT).await? {
                    return Err(PlaybookError::Page(
                        "Gmail did not open the \"Add a forwarding address\" dialog".to_string(),
                    ));
                }
                cx.fill(&GmailUiLocators::address_input(), inbound).await?;
                // Gmail asks to confirm in a popup; the backend makes it the
                // active page.
                cx.click(&GmailUiLocators::next()).await?;
                if !cx.wait_for(&GmailUiLocators::proceed(), PAGE_WAIT).await? {
                    return Err(PlaybookError::Page(
                        "Gmail did not ask to proceed with the forwarding address".to_string(),
                    ));
                }
                cx.click(&GmailUiLocators::proceed()).await?;
                if cx.wait_for(&GmailUiLocators::ok(), NOTICE_WAIT).await? {
                    cx.click(&GmailUiLocators::ok()).await?;
                }
                Ok(vec![AppliedChange::ForwardingAddressRegistered])
            }
            KEEP_GLOBAL_OFF => {
                Self::open_fwdandpop(cx).await?;
                cx.check(&GmailUiLocators::disable_forwarding()).await?;
                cx.click(&GmailUiLocators::save_changes()).await?;
                Ok(vec![AppliedChange::GlobalForwardingDisabled])
            }
            CREATE_FILTER => {
                Self::open_filters(cx).await?;
                cx.click(&GmailUiLocators::create_new_filter()).await?;
                if !cx.wait_for(&GmailUiLocators::from_criterion(), PAGE_WAIT).await? {
                    return Err(PlaybookError::Page(
                        "Gmail did not open the filter criteria".to_string(),
                    ));
                }
                cx.fill(
                    &GmailUiLocators::from_criterion(),
                    &sender_criterion(cx.sender_domains()),
                )
                .await?;
                cx.click(&GmailUiLocators::create_filter()).await?;
                if !cx.wait_for(&GmailUiLocators::forward_it_to(), PAGE_WAIT).await? {
                    return Err(PlaybookError::Page(
                        "Gmail did not offer the \"Forward it to\" action (is the forwarding \
                         address confirmed?)"
                            .to_string(),
                    ));
                }
                cx.check(&GmailUiLocators::forward_it_to()).await?;
                cx.select(&GmailUiLocators::forward_it_to_address(), inbound).await?;
                cx.click(&GmailUiLocators::create_filter()).await?;
                Ok(vec![AppliedChange::SenderFilterCreated])
            }
            other => Err(PlaybookError::Invalid(format!("unknown step {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_rows_parse_like_gmail_shows_them() {
        let row = parse_gmail_filter_row(
            "Matches: from:(mail.anthropic.com) Do this: Forward to A@Example.org edit delete",
        )
        .unwrap();
        assert_eq!(
            row.sender_description().as_deref(),
            Some("mail.anthropic.com")
        );
        assert_eq!(row.forward_to.as_deref(), Some("a@example.org"));
        let multi = parse_gmail_filter_row(
            "Matches: from:(a.example OR b.example) Do this: Skip Inbox, Forward to x@example.org",
        )
        .unwrap();
        assert_eq!(
            multi.sender_description().as_deref(),
            Some("a.example OR b.example")
        );
        assert_eq!(multi.forward_to.as_deref(), Some("x@example.org"));
        // Extra criteria keep the whole line, which the gate refuses.
        let extra = parse_gmail_filter_row(
            "Matches: from:(a.example) subject:(x) Do this: Forward to x@example.org",
        )
        .unwrap();
        assert_eq!(
            extra.sender_description().as_deref(),
            Some("from:(a.example) subject:(x)")
        );
        // No sender criterion.
        let none =
            parse_gmail_filter_row("Matches: has:attachment Do this: Forward to x@example.org")
                .unwrap();
        assert_eq!(none.sender_description(), None);
        // A non-forwarding filter.
        let label =
            parse_gmail_filter_row("Matches: from:(a.example) Do this: Apply label \"x\"").unwrap();
        assert_eq!(label.forward_to, None);
        for broken in [
            "Forward to x@example.org",
            "Do this: Forward to x@example.org Matches: from:a",
            "Matches: Do this: Forward to x@example.org",
            "Matches: from:(a.example Do this: Forward to x@example.org",
            "Matches: from:(a.example) Do this: Forward to",
            "Matches: from:() Do this: Forward to x@example.org",
        ] {
            assert!(parse_gmail_filter_row(broken).is_none(), "{broken}");
        }
        assert_eq!(
            addresses_in("Verify (pending@example.org), Re-send email"),
            ["pending@example.org"]
        );
        assert_eq!(
            option_address("", "x@example.org (in use)").as_deref(),
            Some("x@example.org")
        );
    }

    #[test]
    fn locators_are_production_locators() {
        for locator in [
            GmailUiLocators::forwarding_region(),
            GmailUiLocators::forwarding_rows(),
            GmailUiLocators::add_address(),
            GmailUiLocators::address_input(),
            GmailUiLocators::next(),
            GmailUiLocators::proceed(),
            GmailUiLocators::ok(),
            GmailUiLocators::resend(),
            GmailUiLocators::disable_forwarding(),
            GmailUiLocators::forward_copy(),
            GmailUiLocators::forward_copy_target(),
            GmailUiLocators::save_changes(),
            GmailUiLocators::filters_region(),
            GmailUiLocators::filter_rows(),
            GmailUiLocators::create_new_filter(),
            GmailUiLocators::from_criterion(),
            GmailUiLocators::create_filter(),
            GmailUiLocators::forward_it_to(),
            GmailUiLocators::forward_it_to_address(),
        ] {
            assert!(locator.wire().is_ok(), "{locator}");
        }
    }
}
