// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Outlook on the web playbook for Outlook.com and Microsoft 365
//! (`specs/Email-Login-Link-Forwarding.md` § 4, "Outlook / Microsoft 365
//! playbook (part B)"), and what it shares with the Graph playbook
//! ([`super::graph_api`]): the rule name, the report notes and the
//! delivery-probe hint.
//!
//! The rule **redirects** (not forwards) mail whose sender address includes
//! `@<domain>` to the login address: a forward re-sends the message as the
//! mailbox owner, so the `mail.anthropic.com` DKIM signature and `From` are
//! gone and the inbound bridge drops it. Outlook rules need no destination
//! confirmation, so the provider's scope model is
//! [`ForwardingModel::RuleOnly`](super::scope::ForwardingModel::RuleOnly) and
//! there is no `AwaitConfirmation` step.
//!
//! Steps (the runner's state read covers the spec's `open-rules` and
//! `read-state`):
//!
//! 1. `create-redirect-rule` — Settings → Mail → Rules: "Add new rule",
//!    "Name your rule" = `Agent Harbor login mail`, "Select a condition" →
//!    "Sender address includes" with `@<domain>` for each profile domain,
//!    "Select an action" → "Redirect to" with the login address, "Stop
//!    processing more rules" left unchecked, "Save";
//! 2. `verify-scope`.
//!
//! # Reading the state
//!
//! [`OutlookUiPlaybook`] reads what Outlook on the web shows a person,
//! through [`OutlookUiLocators`]: each row of the rule list (its switch, and
//! its expand control, which shows the rule's "Conditions", "Actions" and
//! "Exceptions" lists), and the Forwarding page ("Enable forwarding", "Forward
//! my email to"). It never clicks "Save" on an existing rule. It fails closed
//! (`unexpected-page`) when a rule's summary mentions the login address but
//! does not parse, names it other than as a recipient of "Redirect to",
//! "Forward to" or "Forward as attachment", when the list has more rules than
//! a query may read, or when a locator matches several elements (two rules
//! with the same name).
//!
//! The labels follow Microsoft's documentation
//! (<https://support.microsoft.com/office/45aa9664-4911-4f96-9663-ece42816d746>)
//! and are confirmed or corrected by the M23 interactive live verification.
//! Outlook on the web's condition and action pickers add each value with
//! Enter, so the playbook types one value at a time and presses Enter after
//! each ([`SetupBrowser::press_enter`](super::browser::SetupBrowser::press_enter));
//! the hermetic mock models the pickers the same way (Enter adds the value,
//! typed text not added is no part of the rule). The pickers' accessible
//! names ("Condition value", "Action value") are provisional until the live
//! verification settles the real controls.

use std::time::Duration;

use super::PlaybookError;
use super::browser::{BrowserError, ElementInfo};
use super::graph_api::MicrosoftAccount;
use super::html::Locator;
use super::provider::MailProvider;
use super::runner::{AppliedChange, Playbook, RunContext, StepKind, StepSpec};
use super::scope::{
    ForwardAction, ForwardingFilter, ForwardingState, GlobalForwarding, SenderCondition,
    sender_contains_values,
};
use super::target::PlaybookTarget;

/// The name the playbook gives its rule.
pub const OUTLOOK_RULE_NAME: &str = "Agent Harbor login mail";

/// How long a settings page or the rule editor may take to show the element
/// a step waits for.
const PAGE_WAIT: Duration = Duration::from_secs(30);

const PERSONAL_RULES_URL: &str = "https://outlook.live.com/mail/0/options/mail/rules";
const PERSONAL_FORWARDING_URL: &str = "https://outlook.live.com/mail/0/options/mail/forwarding";
const WORK_RULES_URL: &str = "https://outlook.office.com/mail/options/mail/rules";
const WORK_FORWARDING_URL: &str = "https://outlook.office.com/mail/options/mail/forwarding";
const MOCK_RULES_PATH: &str = "/owa/mail/options/mail/rules";
const MOCK_FORWARDING_PATH: &str = "/owa/mail/options/mail/forwarding";

/// The condition label of a sender-address substring (Graph
/// `senderContains`).
pub const CONDITION_SENDER_INCLUDES: &str = "Sender address includes";
/// The condition label of an exact sender (Graph `fromAddresses`).
pub const CONDITION_FROM: &str = "From";
/// The action labels the reader understands, longest first (so "Forward as
/// attachment" is not read as "Forward").
const ACTION_LABELS: [(&str, ForwardAction); 3] = [
    (
        "Forward as attachment to",
        ForwardAction::ForwardAsAttachment,
    ),
    ("Redirect to", ForwardAction::Redirect),
    ("Forward to", ForwardAction::Forward),
];
/// The action label the playbook selects.
pub const ACTION_REDIRECT: &str = "Redirect to";

/// The locators of the Outlook on the web pages the playbook uses (module
/// documentation). One table, so a change in Outlook's pages is fixed in one
/// place.
pub struct OutlookUiLocators;

impl OutlookUiLocators {
    /// The rules section of Settings → Mail → Rules.
    pub fn rules_region() -> Locator {
        Locator::role("region", "Rules")
    }
    /// "Add new rule".
    pub fn add_new_rule() -> Locator {
        Locator::role("button", "Add new rule")
    }
    /// The rows of the rule list.
    pub fn rule_rows() -> Locator {
        Locator::role_any("row").within(Self::rules_region())
    }
    /// The on/off switch of each rule, in list order.
    pub fn rule_switches() -> Locator {
        Locator::role_any("switch").within(Self::rule_rows())
    }
    /// The expand control of each rule, in list order.
    pub fn rule_expanders() -> Locator {
        Locator::role_any("button").within(Self::rule_rows())
    }
    /// The expand control named `name` (as a query reported it).
    pub fn rule_expander(name: &str) -> Locator {
        Locator::role("button", name).within(Self::rules_region())
    }
    /// The expanded rule's "Conditions", "Actions" and "Exceptions" lists.
    pub fn summary_list(which: &str) -> Locator {
        Locator::role("list", which).within(Self::rules_region())
    }
    /// The items of one of those lists.
    pub fn summary_items(which: &str) -> Locator {
        Locator::role_any("listitem").within(Self::summary_list(which))
    }
    /// The rule editor's name.
    pub fn rule_name() -> Locator {
        Locator::role("textbox", "Name your rule")
    }
    /// "Select a condition".
    pub fn condition_picker() -> Locator {
        Locator::role("combobox", "Select a condition")
    }
    /// The value of the chosen condition.
    pub fn condition_value() -> Locator {
        Locator::role("textbox", "Condition value")
    }
    /// "Select an action".
    pub fn action_picker() -> Locator {
        Locator::role("combobox", "Select an action")
    }
    /// The value of the chosen action.
    pub fn action_value() -> Locator {
        Locator::role("textbox", "Action value")
    }
    /// "Stop processing more rules" (left unchecked).
    pub fn stop_processing() -> Locator {
        Locator::role("checkbox", "Stop processing more rules")
    }
    /// "Save".
    pub fn save() -> Locator {
        Locator::role("button", "Save")
    }
    /// The Forwarding page's "Enable forwarding" switch.
    pub fn forwarding_switch() -> Locator {
        Locator::role("switch", "Enable forwarding")
    }
    /// The Forwarding page's "Forward my email to".
    pub fn forwarding_address() -> Locator {
        Locator::role("textbox", "Forward my email to")
    }
}

/// A locator's label for a recipe (every locator used here is named).
fn label(locator: Locator) -> String {
    locator.accessible_name().unwrap_or_default().to_string()
}

/// The manual forwarding recipe (§ 6 of the spec; [`super::manual`]) for
/// Outlook on the web, in the labels of [`OutlookUiLocators`] and the values
/// the playbook adds: a rule "Sender address includes `@mail.anthropic.com`"
/// with "Redirect to" the login address.
pub fn manual_recipe(domains: &[String]) -> super::manual::ManualRecipe {
    let values = sender_contains_values(domains);
    super::manual::ManualRecipe::new(
        MailProvider::OutlookM365.id(),
        domains,
        Some(PERSONAL_RULES_URL.to_string()),
        vec![
            format!(
                "Open Settings → Mail → Rules ({PERSONAL_RULES_URL}; Microsoft 365: \
                 {WORK_RULES_URL}) and choose \"{}\".",
                label(OutlookUiLocators::add_new_rule())
            ),
            format!(
                "In \"{}\" enter {OUTLOOK_RULE_NAME}.",
                label(OutlookUiLocators::rule_name())
            ),
            format!(
                "In \"{}\" choose \"{CONDITION_SENDER_INCLUDES}\" and add {} (press Enter after \
                 each value). Add no other condition.",
                label(OutlookUiLocators::condition_picker()),
                values.join(" and ")
            ),
            format!(
                "In \"{}\" choose \"{ACTION_REDIRECT}\" and add the forwarding address above \
                 (press Enter).",
                label(OutlookUiLocators::action_picker())
            ),
            format!(
                "Leave \"{}\" off and choose \"{}\".",
                label(OutlookUiLocators::stop_processing()),
                label(OutlookUiLocators::save())
            ),
            format!(
                "On Settings → Mail → Forwarding ({PERSONAL_FORWARDING_URL}; Microsoft 365: \
                 {WORK_FORWARDING_URL}) leave \"{}\" off.",
                label(OutlookUiLocators::forwarding_switch())
            ),
        ],
        format!("{CONDITION_SENDER_INCLUDES} {}", values.join(" or ")),
        ACTION_REDIRECT.to_string(),
    )
}

fn mentions(text: &str, address: &str) -> bool {
    text.to_ascii_lowercase().contains(&address.to_ascii_lowercase())
}

/// The values after a condition or action label: the `or`-, `;`- or
/// `,`-separated tokens, without quotes or angle brackets.
fn label_values(rest: &str) -> Vec<String> {
    rest.split(|c: char| c.is_whitespace() || matches!(c, ';' | ','))
        .map(|t| t.trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | '(' | ')')))
        .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("or"))
        .map(str::to_string)
        .collect()
}

/// `text` without `label` and the separator after it, if it starts with it.
fn strip_label<'t>(text: &'t str, label: &str) -> Option<&'t str> {
    let rest = text.strip_prefix(label)?;
    (rest.is_empty() || rest.starts_with([' ', ':'])).then(|| rest.trim_start_matches(':').trim())
}

/// One rule as the gate sees it, from the items of its expanded
/// "Conditions", "Actions" and "Exceptions" lists (module documentation):
/// one [`ForwardingFilter`] per recipient of its redirect and forward
/// actions, all sharing its sender condition. `Err` (a reason, not secret)
/// when the rule mentions `inbound` in a way the reader cannot read.
pub fn parse_outlook_rule(
    conditions: &[String],
    actions: &[String],
    exceptions: &[String],
    enabled: bool,
    inbound: &str,
) -> Result<Vec<ForwardingFilter>, String> {
    let mut sender = Vec::new();
    for item in conditions {
        if let Some(rest) = strip_label(item, CONDITION_SENDER_INCLUDES) {
            let values = label_values(rest);
            if values.is_empty() {
                // A sender condition without a readable value admits no
                // known scope: an empty member fails the gate.
                sender.push(SenderCondition::Contains(String::new()));
            }
            sender.extend(values.into_iter().map(SenderCondition::Contains));
        } else if let Some(rest) = strip_label(item, CONDITION_FROM) {
            let values = label_values(rest);
            if values.is_empty() || values.iter().any(|v| !v.contains('@')) {
                sender.push(SenderCondition::Address(String::new()));
            }
            sender.extend(
                values.into_iter().filter(|v| v.contains('@')).map(SenderCondition::Address),
            );
        }
        if mentions(item, inbound) {
            return Err("a rule's condition names the login address".to_string());
        }
    }
    if exceptions.iter().any(|item| mentions(item, inbound)) {
        return Err("a rule's exception names the login address".to_string());
    }
    let mut filters = Vec::new();
    for item in actions {
        let found = ACTION_LABELS
            .iter()
            .find_map(|(label, action)| strip_label(item, label).map(|rest| (rest, *action)));
        let Some((rest, action)) = found else {
            if mentions(item, inbound) {
                return Err(
                    "a rule names the login address other than as the recipient of a redirect \
                     or forward"
                        .to_string(),
                );
            }
            continue;
        };
        let recipients = label_values(rest);
        let readable = !recipients.is_empty()
            && recipients
                .iter()
                .all(|r| r.contains('@') && !r.starts_with('@') && !r.ends_with('@'));
        if !readable {
            if mentions(item, inbound) {
                return Err(
                    "a rule's action mentions the login address but could not be read".to_string(),
                );
            }
            continue;
        }
        for to in recipients {
            filters.push(ForwardingFilter {
                sender: sender.clone(),
                forward_to: Some(to.to_ascii_lowercase()),
                action,
                enabled,
            });
        }
    }
    Ok(filters)
}

/// The domain part of the login address (not secret: the local part is).
fn inbound_domain(inbound: &str) -> &str {
    inbound.rsplit_once('@').map_or("", |(_, domain)| domain)
}

/// The notes of an Outlook run (spec, "Microsoft 365 tenant policy" and
/// "Idempotency"): the standing tenant-policy note for a work account, a
/// note for any rule that forwards (not redirects) to the login address,
/// and, on the API path, that mailbox forwarding could not be read.
pub(crate) fn outlook_notes(
    account: MicrosoftAccount,
    state: &ForwardingState,
    inbound: &str,
    api_path: bool,
) -> Vec<String> {
    let mut notes = Vec::new();
    if account == MicrosoftAccount::Work {
        notes.push(format!(
            "Microsoft 365 tenants can block automatic forwarding to external addresses (the \
             outbound spam policy setting \"Automatic forwarding rules\", a remote domain that \
             disallows automatic forwarding, or a mail flow rule). If yours does, each \
             redirected message bounces back to you with \"5.7.520 Access denied, Your \
             organization does not allow external forwarding\", and your administrator must \
             allow forwarding to {} for this mailbox.",
            inbound_domain(inbound)
        ));
    }
    if state.filters_to(inbound).any(|f| f.action != ForwardAction::Redirect) {
        notes.push(
            "A rule that forwards (rather than redirects) to the login address already exists; \
             forwarded mail loses its sender's signature and is dropped, so the redirect rule \
             was created beside it and that rule was left unchanged."
                .to_string(),
        );
    }
    if api_path && matches!(state.global, GlobalForwarding::Unreadable) {
        notes.push(
            "Microsoft Graph cannot read mailbox forwarding (Settings → Mail → Forwarding), so it \
             was not checked; this setup never turns it on."
                .to_string(),
        );
    }
    notes
}

/// The hint a failed delivery probe gets (spec, "Microsoft 365 tenant
/// policy"): the tenant policy and its bounce for a work account, the
/// generic causes (including the DKIM uncertainty of redirects) for a
/// personal one.
pub(crate) fn outlook_delivery_hint(account: MicrosoftAccount) -> String {
    match account {
        MicrosoftAccount::Work => "Your Microsoft 365 tenant may block automatic external \
             forwarding: the outbound spam policy (\"Automatic forwarding rules\"), a remote \
             domain or a mail flow rule. Look for a bounce reading \"5.7.520 Access denied, Your \
             organization does not allow external forwarding\" in your inbox, and ask your \
             administrator to allow forwarding for this mailbox. The rule stays in place and is \
             inert while the policy blocks it."
            .to_string(),
        MicrosoftAccount::Personal => "The redirected test mail did not arrive. Outlook.com may \
             delay or hold redirected mail, and a redirect may not keep the sender's DKIM \
             signature valid, which the login mailbox requires."
            .to_string(),
    }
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

fn exactly_one(infos: Vec<ElementInfo>, what: &str) -> Result<ElementInfo, PlaybookError> {
    at_most_one(infos, what)?
        .ok_or_else(|| PlaybookError::Page(format!("the settings page shows no {what}")))
}

fn whole(info: &ElementInfo, what: &str) -> Result<(), PlaybookError> {
    if info.text_truncated {
        return Err(PlaybookError::Page(format!(
            "{what} is too long to read safely"
        )));
    }
    Ok(())
}

/// Locator errors become a page error that says what was missing (an
/// ambiguous locator is two rules with one name).
fn page_error(error: PlaybookError, what: &str) -> PlaybookError {
    match error {
        PlaybookError::Browser(
            BrowserError::NotFound(_) | BrowserError::Ambiguous(_) | BrowserError::WrongElement(_),
        ) => PlaybookError::Page(what.to_string()),
        other => other,
    }
}

/// The Outlook on the web playbook (module documentation).
#[derive(Debug, Clone, Copy)]
pub struct OutlookUiPlaybook {
    account: MicrosoftAccount,
}

const CREATE_RULE: &str = "create-redirect-rule";

impl OutlookUiPlaybook {
    /// The playbook for an `account` mailbox.
    pub fn new(account: MicrosoftAccount) -> Self {
        Self { account }
    }

    /// The rules page under `target` (the window opens here).
    pub fn rules_url(target: &PlaybookTarget, account: MicrosoftAccount) -> String {
        let production = match account {
            MicrosoftAccount::Personal => PERSONAL_RULES_URL,
            MicrosoftAccount::Work => WORK_RULES_URL,
        };
        target.url(production, MOCK_RULES_PATH)
    }

    fn forwarding_url(&self, target: &PlaybookTarget) -> String {
        let production = match self.account {
            MicrosoftAccount::Personal => PERSONAL_FORWARDING_URL,
            MicrosoftAccount::Work => WORK_FORWARDING_URL,
        };
        target.url(production, MOCK_FORWARDING_PATH)
    }

    async fn open_rules(&self, cx: &RunContext<'_>) -> Result<(), PlaybookError> {
        cx.goto(&Self::rules_url(cx.target(), self.account)).await?;
        if !cx.wait_for(&OutlookUiLocators::add_new_rule(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "the Rules settings did not load".to_string(),
            ));
        }
        Ok(())
    }

    /// Type `value` into the picker `locator` addresses and add it with
    /// Enter, as Outlook on the web's condition and action pickers take a
    /// value (one value per Enter; a typed list is not split).
    async fn add_value(
        cx: &RunContext<'_>,
        locator: &Locator,
        value: &str,
    ) -> Result<(), PlaybookError> {
        cx.fill(locator, value).await?;
        cx.press_enter(locator).await?;
        Ok(())
    }

    /// The text of every item of the expanded rule's `which` list (`None`
    /// when the rule shows no such list).
    async fn summary(
        cx: &RunContext<'_>,
        which: &str,
    ) -> Result<Option<Vec<String>>, PlaybookError> {
        if at_most_one(
            cx.query(&OutlookUiLocators::summary_list(which)).await?,
            &format!("\"{which}\" list"),
        )?
        .is_none()
        {
            return Ok(None);
        }
        let mut items = Vec::new();
        for item in cx.query(&OutlookUiLocators::summary_items(which)).await? {
            whole(&item, "a rule's summary")?;
            items.push(item.text);
        }
        Ok(Some(items))
    }

    /// Every rule of the loaded rules page (module documentation).
    async fn read_rules(cx: &RunContext<'_>) -> Result<Vec<ForwardingFilter>, PlaybookError> {
        let inbound = cx.inbound();
        exactly_one(
            cx.query(&OutlookUiLocators::rules_region()).await?,
            "Rules section",
        )?;
        let rows = cx.query(&OutlookUiLocators::rule_rows()).await?;
        let switches = cx.query(&OutlookUiLocators::rule_switches()).await?;
        let expanders = cx.query(&OutlookUiLocators::rule_expanders()).await?;
        if switches.len() != rows.len() || expanders.len() != rows.len() {
            return Err(PlaybookError::Page(
                "the rule list has rules without exactly one switch and one expand control"
                    .to_string(),
            ));
        }
        let mut filters = Vec::new();
        for (switch, expander) in switches.iter().zip(&expanders) {
            let enabled = switch.checked.ok_or_else(|| {
                PlaybookError::Page("a rule's switch reports no state".to_string())
            })?;
            if expander.name.is_empty() {
                return Err(PlaybookError::Page(
                    "a rule's expand control has no name".to_string(),
                ));
            }
            cx.click(&OutlookUiLocators::rule_expander(&expander.name)).await.map_err(|e| {
                page_error(
                    e,
                    "a rule cannot be expanded on its own (do two rules share a name?)",
                )
            })?;
            let actions = Self::summary(cx, "Actions").await?.ok_or_else(|| {
                PlaybookError::Page("an expanded rule shows no actions".to_string())
            })?;
            let conditions = Self::summary(cx, "Conditions").await?.unwrap_or_default();
            let exceptions = Self::summary(cx, "Exceptions").await?.unwrap_or_default();
            filters.extend(
                parse_outlook_rule(&conditions, &actions, &exceptions, enabled, inbound)
                    .map_err(PlaybookError::Page)?,
            );
        }
        // Rows this reader did not take apart must not name the address.
        for row in &rows {
            if row.text_truncated && mentions(&row.text, inbound) {
                return Err(PlaybookError::Page(
                    "a rule row is too long to read safely".to_string(),
                ));
            }
        }
        Ok(filters)
    }

    /// Mailbox forwarding, from the Forwarding page.
    async fn read_forwarding(
        &self,
        cx: &RunContext<'_>,
    ) -> Result<GlobalForwarding, PlaybookError> {
        cx.goto(&self.forwarding_url(cx.target())).await?;
        if !cx.wait_for(&OutlookUiLocators::forwarding_switch(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "the Forwarding settings did not load".to_string(),
            ));
        }
        let switch = exactly_one(
            cx.query(&OutlookUiLocators::forwarding_switch()).await?,
            "\"Enable forwarding\" switch",
        )?;
        let address = at_most_one(
            cx.query(&OutlookUiLocators::forwarding_address()).await?,
            "\"Forward my email to\" box",
        )?;
        match switch.checked {
            Some(true) => {
                let to = address
                    .and_then(|a| a.value)
                    .map(|v| v.trim().to_ascii_lowercase())
                    .filter(|v| v.contains('@'))
                    .ok_or_else(|| {
                        PlaybookError::Page(
                            "forwarding is on, but its destination could not be read".to_string(),
                        )
                    })?;
                Ok(GlobalForwarding::Enabled { to })
            }
            Some(false) => Ok(GlobalForwarding::Disabled),
            None => Err(PlaybookError::Page(
                "the \"Enable forwarding\" switch reports no state".to_string(),
            )),
        }
    }
}

#[async_trait::async_trait]
impl Playbook for OutlookUiPlaybook {
    fn provider(&self) -> MailProvider {
        MailProvider::OutlookM365
    }

    fn uses_browser(&self) -> bool {
        true
    }

    fn steps(&self) -> Vec<StepSpec> {
        vec![
            StepSpec::new(
                CREATE_RULE,
                StepKind::Browser,
                "create a rule that redirects only the provider's login mail",
            ),
            StepSpec::new(
                "verify-scope",
                StepKind::Verify,
                "verify the rule is sender-scoped, redirects, and mailbox forwarding does not \
                 target the login address",
            ),
        ]
    }

    async fn observe(&self, cx: &RunContext<'_>) -> Result<ForwardingState, PlaybookError> {
        self.open_rules(cx).await?;
        let filters = Self::read_rules(cx).await?;
        let global = self.read_forwarding(cx).await?;
        Ok(ForwardingState {
            addresses: Vec::new(),
            global,
            filters,
        })
    }

    fn satisfied(&self, step: &StepSpec, state: &ForwardingState, cx: &RunContext<'_>) -> bool {
        step.id == CREATE_RULE && state.has_scoped_redirect(cx.inbound(), cx.sender_domains())
    }

    async fn run_step(
        &self,
        step: &StepSpec,
        _state: &ForwardingState,
        cx: &RunContext<'_>,
    ) -> Result<Vec<AppliedChange>, PlaybookError> {
        if step.id != CREATE_RULE {
            return Err(PlaybookError::Invalid(format!("unknown step {}", step.id)));
        }
        let missing = |what: &'static str| move |e| page_error(e, what);
        self.open_rules(cx).await?;
        cx.click(&OutlookUiLocators::add_new_rule())
            .await
            .map_err(missing("Outlook offers no single \"Add new rule\""))?;
        if !cx.wait_for(&OutlookUiLocators::rule_name(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "Outlook did not open the rule editor".to_string(),
            ));
        }
        cx.fill(&OutlookUiLocators::rule_name(), OUTLOOK_RULE_NAME)
            .await
            .map_err(missing("the rule editor has no single \"Name your rule\""))?;
        cx.select(
            &OutlookUiLocators::condition_picker(),
            CONDITION_SENDER_INCLUDES,
        )
        .await
        .map_err(missing(
            "the rule editor offers no \"Sender address includes\"",
        ))?;
        // Outlook's pickers add each value with Enter; text left typed and
        // not added is not part of the rule.
        for value in sender_contains_values(cx.sender_domains()) {
            Self::add_value(cx, &OutlookUiLocators::condition_value(), &value)
                .await
                .map_err(missing("the rule editor has no condition value"))?;
        }
        cx.select(&OutlookUiLocators::action_picker(), ACTION_REDIRECT)
            .await
            .map_err(missing("the rule editor offers no \"Redirect to\""))?;
        Self::add_value(cx, &OutlookUiLocators::action_value(), cx.inbound())
            .await
            .map_err(missing("the rule editor has no action value"))?;
        // "Stop processing more rules" stays as Outlook offers it: off.
        let stop = cx.query(&OutlookUiLocators::stop_processing()).await?;
        if stop.iter().any(|s| s.checked == Some(true)) {
            return Err(PlaybookError::Page(
                "the rule editor starts with \"Stop processing more rules\" on".to_string(),
            ));
        }
        cx.click(&OutlookUiLocators::save())
            .await
            .map_err(missing("the rule editor has no single \"Save\""))?;
        Ok(vec![AppliedChange::RedirectRuleCreated])
    }

    fn notes(&self, state: &ForwardingState, cx: &RunContext<'_>) -> Vec<String> {
        outlook_notes(self.account, state, cx.inbound(), false)
    }

    fn delivery_failure_hint(&self) -> Option<String> {
        Some(outlook_delivery_hint(self.account))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INBOUND: &str = "owner.login-abc@mail.example.test";

    fn items(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn rule_summaries_parse_like_outlook_shows_them() {
        let rule = parse_outlook_rule(
            &items(&["Sender address includes @mail.anthropic.com or @openai.com"]),
            &items(&[&format!("Redirect to {INBOUND}"), "Mark as read"]),
            &items(&["Subject includes newsletter"]),
            true,
            INBOUND,
        )
        .unwrap();
        assert_eq!(rule.len(), 1);
        assert_eq!(rule[0].action, ForwardAction::Redirect);
        assert_eq!(
            rule[0].sender,
            [
                SenderCondition::Contains("@mail.anthropic.com".into()),
                SenderCondition::Contains("@openai.com".into())
            ]
        );
        let attachment = parse_outlook_rule(
            &items(&["From a@b.example"]),
            &items(&["Forward as attachment to x@example.org; y@example.org"]),
            &[],
            false,
            INBOUND,
        )
        .unwrap();
        assert_eq!(attachment.len(), 2);
        assert!(attachment.iter().all(|f| f.action == ForwardAction::ForwardAsAttachment));
        assert!(attachment.iter().all(|f| !f.enabled));
        for (conditions, actions) in [
            (
                vec![format!("Subject includes {INBOUND}")],
                vec!["Delete".to_string()],
            ),
            (vec![], vec![format!("Copy to folder {INBOUND}")]),
            (vec![], vec![format!("Redirect to the address {INBOUND}x")]),
        ] {
            assert!(
                parse_outlook_rule(&conditions, &actions, &[], true, INBOUND).is_err(),
                "{conditions:?} {actions:?}"
            );
        }
        // Not about the login address: unreadable actions are skipped.
        assert!(
            parse_outlook_rule(&[], &items(&["Forward to somebody"]), &[], true, INBOUND)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn locators_are_production_locators() {
        for locator in [
            OutlookUiLocators::rules_region(),
            OutlookUiLocators::add_new_rule(),
            OutlookUiLocators::rule_rows(),
            OutlookUiLocators::rule_switches(),
            OutlookUiLocators::rule_expanders(),
            OutlookUiLocators::rule_expander("Expand rule x"),
            OutlookUiLocators::summary_items("Actions"),
            OutlookUiLocators::rule_name(),
            OutlookUiLocators::condition_picker(),
            OutlookUiLocators::condition_value(),
            OutlookUiLocators::action_picker(),
            OutlookUiLocators::action_value(),
            OutlookUiLocators::stop_processing(),
            OutlookUiLocators::save(),
            OutlookUiLocators::forwarding_switch(),
            OutlookUiLocators::forwarding_address(),
        ] {
            assert!(locator.wire().is_ok(), "{locator}");
        }
    }
}
