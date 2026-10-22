// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Proton Mail playbook (`specs/Email-Login-Link-Forwarding.md` § 4,
//! "Proton Mail playbook (part C)").
//!
//! Proton forwards with **forwarding rules** (Settings → All settings →
//! Forward and auto-reply → Forward emails → "Add forwarding rule"), on paid
//! plans only, with optional conditions — on the subject, the **sender** or
//! attachments — and the destination must accept the rule from an
//! invitation Proton mails it before anything is forwarded
//! (<https://proton.me/support/email-forwarding>,
//! <https://proton.me/blog/email-forwarding>). Proton's Sieve filters have no
//! `redirect` (<https://proton.me/support/sieve-advanced-custom-filters>
//! lists the supported actions), so the filter editor is no way to forward.
//! Proton publishes no settings API, so there is no API path.
//!
//! Forwarding to an address outside Proton turns off end-to-end encryption
//! for mail to and from the forwarded address (the support page above): the
//! report always says so, and the CLI asks the operator to accept it before
//! anything is created.
//!
//! Steps (the runner's state read covers `open-forwarding` and
//! `read-state`):
//!
//! 1. `check-forwarding` (read only): the "Forward emails" section offers
//!    "Add forwarding rule"; an upgrade offer instead stops the run with
//!    `sender-scoped-forwarding-unavailable` (`forwarding-needs-paid-plan`),
//!    nothing changed;
//! 2. `create-forwarding-rule`: "Add forwarding rule", "Forward to" = the
//!    login address, one condition per profile domain ("the sender"
//!    "contains" `@<domain>`, "Match" = "any" when there are several),
//!    "Save", "Send confirmation email". A condition editor without "the
//!    sender" is cancelled and the run stops with `no-per-sender-forward`,
//!    nothing saved. Steps 1 and 2 are already satisfied by a rule to the
//!    login address that Proton shows accepted (the gate then decides
//!    whether it is scoped; an accepted rule is never edited, and one that
//!    lacks a profile domain is noted). A rule to it that is still pending
//!    or was declined stops the run (`unexpected-page`) rather than being
//!    duplicated;
//! 3. `await-confirmation`: the invitation, taken by the
//!    `ForwardingSetupSession` with the provisional
//!    `proton-forwarding-confirmation` profile, is accepted by the cookie-less
//!    `ConfirmationFollower`; the runner waits until the rule shows "Active";
//! 4. `verify-scope`.
//!
//! # Reading the state
//!
//! Each row of the "Forward emails" list reads `<from> <to> <status>`
//! ([`parse_proton_row`]); a rule's conditions are read from its "Edit
//! conditions" dialog (the row's actions menu), which is then cancelled.
//! Only rules to the login address are opened; a rule to another address
//! cannot send anything to Agent Harbor. A rule is enabled only when
//! "Active"; its destination counts as confirmed when every rule to it is
//! "Active" or "Paused". Proton has no mailbox-wide forwarding apart from
//! these rules (a rule without conditions forwards everything, and rule 3 of
//! the gate refuses it), so mailbox-wide forwarding reads as off. The reader
//! fails closed (`unexpected-page`) on a row that mentions the login address
//! and does not parse, an unknown status, a condition it cannot read, or two
//! rules to the login address (their actions menus share a name).
//!
//! Every label here is provisional (Proton's help pages) until the M23
//! interactive live verification confirms it.

use std::time::Duration;

use super::PlaybookError;
use super::UnavailableReason;
use super::browser::{BrowserError, ElementInfo};
use super::html::Locator;
use super::provider::MailProvider;
use super::runner::{AppliedChange, Playbook, RunContext, StepKind, StepSpec};
use super::scope::{
    ForwardAction, ForwardingAddress, ForwardingFilter, ForwardingState, GlobalForwarding,
    SenderCondition,
};
use super::target::PlaybookTarget;

/// The production "Forward and auto-reply" page.
const FORWARDING_URL: &str = "https://account.proton.me/u/0/mail/auto-reply";
/// The hermetic mock's page.
const MOCK_FORWARDING_PATH: &str = "/proton/u/0/mail/auto-reply";
/// How long a page may take to show the element a step waits for.
const PAGE_WAIT: Duration = Duration::from_secs(30);

/// The condition type the playbook selects.
pub const CONDITION_SENDER: &str = "the sender";
/// The comparator the playbook selects.
pub const COMPARATOR_CONTAINS: &str = "contains";
/// The "Match" choice for several conditions, any of which forwards.
pub const MATCH_ANY: &str = "any";
/// The prefix of the accessible name of a row's actions menu button.
pub const ROW_ACTIONS_PREFIX: &str = "More actions for ";

/// A forwarding rule's status, as the list shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtonStatus {
    /// The destination accepted; the rule forwards.
    Active,
    /// Waiting for the destination to accept.
    Pending,
    /// Accepted, then paused by the owner.
    Paused,
    /// The destination declined.
    Declined,
}

impl ProtonStatus {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "Active" => Some(Self::Active),
            "Pending" => Some(Self::Pending),
            "Paused" => Some(Self::Paused),
            "Declined" => Some(Self::Declined),
            _ => None,
        }
    }

    /// Whether the destination accepted the rule.
    pub fn accepted(self) -> bool {
        matches!(self, Self::Active | Self::Paused)
    }
}

/// One row of the "Forward emails" list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtonRow {
    /// The Proton address it forwards from (lowercased).
    pub from: String,
    /// The destination (lowercased).
    pub to: String,
    /// The status.
    pub status: ProtonStatus,
}

/// One row of the "Forward emails" list, `<from> <to> <status> …` (what
/// follows the status, such as the actions button, is ignored), or `None`
/// when it does not have that shape (the header row, an unknown status).
pub fn parse_proton_row(text: &str) -> Option<ProtonRow> {
    let mut words = text.split_whitespace();
    let address = |word: Option<&str>| {
        word.map(str::to_ascii_lowercase).filter(|w| {
            w.split_once('@')
                .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty())
        })
    };
    let from = address(words.next())?;
    let to = address(words.next())?;
    let status = ProtonStatus::parse(words.next()?)?;
    Some(ProtonRow { from, to, status })
}

/// One condition of a rule, as its editor shows it: the type ("the
/// sender", "the subject", …), the comparator and the keyword.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtonCondition {
    /// "the sender", "the recipient", "the subject", "the attachments".
    pub kind: String,
    /// "contains", "is exactly", "begins with", "ends with".
    pub comparator: String,
    /// The keyword.
    pub keyword: String,
}

/// The sender condition of a rule from its conditions and "Match" choice
/// (`any` or `all`), as [`parse_fastmail_rule`](super::fastmail::parse_fastmail_rule)
/// reads Fastmail's: with "all", conditions on something other than the
/// sender narrow the rule and are ignored; with "any", each is an unscoped
/// member. "the sender contains" is a substring (scoped only as
/// `@<domain>`), "is exactly" an address, any other comparator unscoped.
/// `Err` (a reason) for a condition the reader does not know.
pub fn proton_sender_condition(
    conditions: &[ProtonCondition],
    match_any: bool,
) -> Result<Vec<SenderCondition>, String> {
    let mut sender = Vec::new();
    for condition in conditions {
        let text = format!(
            "{} {} {}",
            condition.kind, condition.comparator, condition.keyword
        );
        if condition.keyword.trim().is_empty() {
            return Err("a forwarding condition has no keyword".to_string());
        }
        match condition.kind.as_str() {
            CONDITION_SENDER => sender.push(match condition.comparator.as_str() {
                COMPARATOR_CONTAINS => SenderCondition::Contains(condition.keyword.clone()),
                "is exactly" => SenderCondition::Address(condition.keyword.clone()),
                "begins with" | "ends with" => SenderCondition::Unscoped(text),
                other => return Err(format!("unknown comparator {other:?}")),
            }),
            "the recipient" | "the subject" | "the attachments" => {
                if match_any {
                    sender.push(SenderCondition::Unscoped(text));
                }
            }
            other => return Err(format!("unknown condition type {other:?}")),
        }
    }
    Ok(sender)
}

/// The locators of Proton's "Forward and auto-reply" settings (module
/// documentation).
pub struct ProtonUiLocators;

impl ProtonUiLocators {
    /// The "Forward emails" section.
    pub fn forwarding_region() -> Locator {
        Locator::role("region", "Forward emails")
    }
    /// "Add forwarding rule".
    pub fn add_rule() -> Locator {
        Locator::role("button", "Add forwarding rule")
    }
    /// The links of the section (the upgrade offer of a free plan).
    pub fn region_links() -> Locator {
        Locator::role_any("link").within(Self::forwarding_region())
    }
    /// The rows of the rule list.
    pub fn rule_rows() -> Locator {
        Locator::role_any("row").within(Self::forwarding_region())
    }
    /// A row's actions menu button, by name (`More actions for <to>`).
    pub fn row_actions(name: &str) -> Locator {
        Locator::role("button", name).within(Self::forwarding_region())
    }
    /// "Edit conditions" in a row's actions menu.
    pub fn edit_conditions() -> Locator {
        Locator::role("button", "Edit conditions")
    }
    /// The rule editor's "Forward to".
    pub fn forward_to() -> Locator {
        Locator::role("textbox", "Forward to")
    }
    /// "Add condition".
    pub fn add_condition() -> Locator {
        Locator::role("button", "Add condition")
    }
    /// The condition rows of the editor.
    pub fn conditions() -> Locator {
        Locator::role_any("group").within(Locator::role_any("dialog"))
    }
    /// Condition `n` (1-based).
    pub fn condition(n: usize) -> Locator {
        Locator::role("group", &format!("Condition {n}"))
    }
    /// The type of condition `n`.
    pub fn condition_type(n: usize) -> Locator {
        Locator::role("combobox", "Condition type").within(Self::condition(n))
    }
    /// The comparator of condition `n`.
    pub fn comparator(n: usize) -> Locator {
        Locator::role("combobox", "Comparator").within(Self::condition(n))
    }
    /// The keyword of condition `n`.
    pub fn keyword(n: usize) -> Locator {
        Locator::role("textbox", "Keyword").within(Self::condition(n))
    }
    /// "Match" (all or any of the conditions).
    pub fn match_mode() -> Locator {
        Locator::role("combobox", "Match")
    }
    /// "Save".
    pub fn save() -> Locator {
        Locator::role("button", "Save")
    }
    /// "Cancel".
    pub fn cancel() -> Locator {
        Locator::role("button", "Cancel")
    }
    /// "Send confirmation email", shown after "Save".
    pub fn send_confirmation() -> Locator {
        Locator::role("button", "Send confirmation email")
    }
}

/// A locator's label for a recipe (every locator used here is named).
fn label(locator: Locator) -> String {
    locator.accessible_name().unwrap_or_default().to_string()
}

/// The manual forwarding recipe (§ 6 of the spec; [`super::manual`]) for
/// Proton Mail, in the labels of [`ProtonUiLocators`] and the values the
/// playbook chooses: a forwarding rule (paid plans) to the login address
/// whose conditions are "the sender contains `@mail.anthropic.com`", with
/// the encryption consequence ([`PROTON_ENCRYPTION_NOTE`]).
pub fn manual_recipe(domains: &[String]) -> super::manual::ManualRecipe {
    let values = super::manual::at_domains(domains);
    super::manual::ManualRecipe::new(
        MailProvider::ProtonMail.id(),
        domains,
        Some(FORWARDING_URL.to_string()),
        vec![
            format!("Forwarding rules need a paid Proton plan. {PROTON_ENCRYPTION_NOTE}"),
            format!(
                "Open Settings → Proton Mail → Forward emails ({FORWARDING_URL}), choose \"{}\" \
                 and enter the forwarding address above in \"{}\".",
                label(ProtonUiLocators::add_rule()),
                label(ProtonUiLocators::forward_to())
            ),
            format!(
                "For each sender domain choose \"{}\": \"{}\" \"{CONDITION_SENDER}\", \"{}\" \
                 \"{COMPARATOR_CONTAINS}\", \"{}\" the domain with its @ ({}). With several \
                 conditions set \"{}\" to \"{MATCH_ANY}\".",
                label(ProtonUiLocators::add_condition()),
                label(ProtonUiLocators::condition_type(1)),
                label(ProtonUiLocators::comparator(1)),
                label(ProtonUiLocators::keyword(1)),
                values.join(", "),
                label(ProtonUiLocators::match_mode())
            ),
            format!(
                "Choose \"{}\", then \"{}\"; Agent Harbor receives the invitation \
                 (`ah credentials email-forwarding receive <ACCOUNT> --profile \
                 proton-forwarding-confirmation`).",
                label(ProtonUiLocators::save()),
                label(ProtonUiLocators::send_confirmation())
            ),
        ],
        values
            .iter()
            .map(|value| format!("{CONDITION_SENDER} {COMPARATOR_CONTAINS} {value}"))
            .collect::<Vec<_>>()
            .join(" or "),
        label(ProtonUiLocators::forward_to()),
    )
}

fn mentions(text: &str, address: &str) -> bool {
    text.to_ascii_lowercase().contains(&address.to_ascii_lowercase())
}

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

fn page_error(error: PlaybookError, what: &str) -> PlaybookError {
    match error {
        PlaybookError::Browser(
            BrowserError::NotFound(_) | BrowserError::Ambiguous(_) | BrowserError::WrongElement(_),
        ) => PlaybookError::Page(what.to_string()),
        other => other,
    }
}

/// The note every Proton run carries (module documentation).
pub const PROTON_ENCRYPTION_NOTE: &str = "Proton turns off end-to-end encryption for mail to and \
     from the address it forwards from while a rule forwards it to an address outside Proton \
     (https://proton.me/support/email-forwarding). Deleting the forwarding rule turns it back on.";

/// The Proton Mail playbook (module documentation).
#[derive(Debug, Clone, Copy, Default)]
pub struct ProtonUiPlaybook;

const CHECK: &str = "check-forwarding";
const CREATE_RULE: &str = "create-forwarding-rule";

impl ProtonUiPlaybook {
    /// The playbook.
    pub fn new() -> Self {
        Self
    }

    /// The "Forward and auto-reply" page under `target` (the window opens
    /// here).
    pub fn forwarding_url(target: &PlaybookTarget) -> String {
        target.url(FORWARDING_URL, MOCK_FORWARDING_PATH)
    }

    async fn open_forwarding(cx: &RunContext<'_>) -> Result<ElementInfo, PlaybookError> {
        cx.goto(&Self::forwarding_url(cx.target())).await?;
        if !cx.wait_for(&ProtonUiLocators::forwarding_region(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "the Forward and auto-reply settings did not load".to_string(),
            ));
        }
        at_most_one(
            cx.query(&ProtonUiLocators::forwarding_region()).await?,
            "\"Forward emails\" section",
        )?
        .ok_or_else(|| PlaybookError::Page("Proton shows no \"Forward emails\" section".into()))
    }

    /// The conditions of the rule whose actions menu is `actions`, from its
    /// "Edit conditions" dialog, which is cancelled afterwards.
    async fn read_conditions(
        cx: &RunContext<'_>,
        actions: &str,
    ) -> Result<Vec<SenderCondition>, PlaybookError> {
        let missing = |what: &'static str| move |e| page_error(e, what);
        cx.click(&ProtonUiLocators::row_actions(actions))
            .await
            .map_err(missing("a forwarding rule's actions cannot be opened on their own (do two rules forward to the login address?)"))?;
        cx.click(&ProtonUiLocators::edit_conditions()).await.map_err(missing(
            "a forwarding rule's actions offer no \"Edit conditions\"",
        ))?;
        if !cx.wait_for(&ProtonUiLocators::forward_to(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "Proton did not open the rule's conditions".to_string(),
            ));
        }
        let groups = cx.query(&ProtonUiLocators::conditions()).await?;
        let mut conditions = Vec::new();
        for n in 1..=groups.len() {
            let value = |infos: Vec<ElementInfo>, what: &str| -> Result<String, PlaybookError> {
                at_most_one(infos, what)?
                    .and_then(|i| i.value)
                    .map(|v| v.trim().to_string())
                    .ok_or_else(|| PlaybookError::Page(format!("a condition shows no {what}")))
            };
            conditions.push(ProtonCondition {
                kind: value(
                    cx.query(&ProtonUiLocators::condition_type(n)).await?,
                    "type",
                )?,
                comparator: value(
                    cx.query(&ProtonUiLocators::comparator(n)).await?,
                    "comparator",
                )?,
                keyword: value(cx.query(&ProtonUiLocators::keyword(n)).await?, "keyword")?,
            });
        }
        if conditions.len() != groups.len() {
            return Err(PlaybookError::Page(
                "the conditions are not numbered as expected".to_string(),
            ));
        }
        let match_any = match at_most_one(
            cx.query(&ProtonUiLocators::match_mode()).await?,
            "\"Match\" choice",
        )?
        .and_then(|m| m.value)
        {
            Some(mode) if mode == MATCH_ANY => true,
            Some(mode) if mode == "all" => false,
            Some(_) => {
                return Err(PlaybookError::Page(
                    "the \"Match\" choice could not be read".to_string(),
                ));
            }
            // Without the choice (one condition or none) the conditions are
            // read as "any", the reading that never passes a broader rule.
            None => true,
        };
        cx.click(&ProtonUiLocators::cancel())
            .await
            .map_err(missing("the rule's conditions have no single \"Cancel\""))?;
        proton_sender_condition(&conditions, match_any).map_err(PlaybookError::Page)
    }

    /// The rules of the "Forward emails" list (module documentation).
    async fn read_rules(cx: &RunContext<'_>) -> Result<ForwardingState, PlaybookError> {
        let inbound = cx.inbound();
        Self::open_forwarding(cx).await?;
        let rows = cx.query(&ProtonUiLocators::rule_rows()).await?;
        let mut parsed = Vec::new();
        for row in &rows {
            // Every row is read whole, so no rule to the login address can
            // hide past the text cap.
            if row.text_truncated {
                return Err(PlaybookError::Page(
                    "a forwarding rule is too long to read safely".to_string(),
                ));
            }
            let row_mentions = mentions(&row.text, inbound);
            match parse_proton_row(&row.text) {
                Some(rule) => {
                    if row_mentions && !rule.to.eq_ignore_ascii_case(inbound) {
                        return Err(PlaybookError::Page(
                            "a forwarding rule mentions the login address other than as its \
                             destination"
                                .to_string(),
                        ));
                    }
                    parsed.push(rule);
                }
                None if row_mentions => {
                    return Err(PlaybookError::Page(
                        "a forwarding rule mentions the login address but could not be read"
                            .to_string(),
                    ));
                }
                None => {}
            }
        }
        let mut addresses: Vec<ForwardingAddress> = Vec::new();
        for rule in &parsed {
            match addresses.iter_mut().find(|a| a.email == rule.to) {
                // Confirmed only if every rule to it was accepted.
                Some(existing) => existing.confirmed &= rule.status.accepted(),
                None => addresses.push(ForwardingAddress {
                    email: rule.to.clone(),
                    confirmed: rule.status.accepted(),
                }),
            }
        }
        let mut filters = Vec::new();
        for rule in parsed.iter().filter(|r| r.to.eq_ignore_ascii_case(inbound)) {
            let sender =
                Self::read_conditions(cx, &format!("{ROW_ACTIONS_PREFIX}{}", rule.to)).await?;
            filters.push(ForwardingFilter {
                sender,
                forward_to: Some(rule.to.clone()),
                action: ForwardAction::Redirect,
                enabled: rule.status == ProtonStatus::Active,
            });
        }
        Ok(ForwardingState {
            addresses,
            global: GlobalForwarding::Disabled,
            filters,
        })
    }

    /// The profile domains that no accepted rule to the login address names
    /// as "the sender contains @<domain>".
    fn domains_not_forwarded(state: &ForwardingState, cx: &RunContext<'_>) -> Vec<String> {
        cx.sender_domains()
            .iter()
            .filter(|domain| {
                !state
                    .filters_to(cx.inbound())
                    .any(|f| f.sender.contains(&SenderCondition::Contains(format!("@{domain}"))))
            })
            .cloned()
            .collect()
    }

    async fn check_forwarding(cx: &RunContext<'_>) -> Result<(), PlaybookError> {
        let region = Self::open_forwarding(cx).await?;
        if at_most_one(
            cx.query(&ProtonUiLocators::add_rule()).await?,
            "\"Add forwarding rule\"",
        )?
        .is_some()
        {
            return Ok(());
        }
        let upgrade = cx
            .query(&ProtonUiLocators::region_links())
            .await?
            .iter()
            .any(|l| l.name.starts_with("Upgrade"));
        if upgrade && !mentions(&region.text, cx.inbound()) {
            return Err(PlaybookError::SenderScopedForwardingUnavailable {
                reason: UnavailableReason::ForwardingNeedsPaidPlan,
            });
        }
        Err(PlaybookError::Page(
            "the \"Forward emails\" section shows neither \"Add forwarding rule\" nor an \
             upgrade offer"
                .to_string(),
        ))
    }

    async fn create_rule(cx: &RunContext<'_>) -> Result<(), PlaybookError> {
        let missing = |what: &'static str| move |e| page_error(e, what);
        Self::open_forwarding(cx).await?;
        cx.click(&ProtonUiLocators::add_rule())
            .await
            .map_err(missing("Proton offers no single \"Add forwarding rule\""))?;
        if !cx.wait_for(&ProtonUiLocators::forward_to(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "Proton did not open the forwarding rule editor".to_string(),
            ));
        }
        cx.fill(&ProtonUiLocators::forward_to(), cx.inbound())
            .await
            .map_err(missing("the rule editor has no single \"Forward to\""))?;
        let domains = cx.sender_domains();
        for (index, domain) in domains.iter().enumerate() {
            let n = index + 1;
            cx.click(&ProtonUiLocators::add_condition()).await.map_err(missing(
                "the rule editor offers no single \"Add condition\"",
            ))?;
            if !cx.wait_for(&ProtonUiLocators::condition_type(n), PAGE_WAIT).await? {
                return Err(PlaybookError::Page(format!(
                    "the rule editor did not add condition {n}"
                )));
            }
            let kinds = at_most_one(
                cx.query(&ProtonUiLocators::condition_type(n)).await?,
                "condition type",
            )?
            .map(|k| k.options)
            .unwrap_or_default();
            if !kinds.iter().any(|o| o.value == CONDITION_SENDER) {
                // Nothing was saved: leave the editor as a person would.
                cx.click(&ProtonUiLocators::cancel())
                    .await
                    .map_err(missing("the rule editor has no single \"Cancel\""))?;
                return Err(PlaybookError::SenderScopedForwardingUnavailable {
                    reason: UnavailableReason::NoPerSenderForward,
                });
            }
            cx.select(&ProtonUiLocators::condition_type(n), CONDITION_SENDER).await?;
            cx.select(&ProtonUiLocators::comparator(n), COMPARATOR_CONTAINS)
                .await
                .map_err(missing("the condition offers no \"contains\""))?;
            cx.fill(&ProtonUiLocators::keyword(n), &format!("@{domain}"))
                .await
                .map_err(missing("the condition has no single \"Keyword\""))?;
        }
        if domains.len() > 1 {
            cx.select(&ProtonUiLocators::match_mode(), MATCH_ANY)
                .await
                .map_err(missing("the rule editor offers no \"Match\" choice"))?;
        }
        cx.click(&ProtonUiLocators::save())
            .await
            .map_err(missing("the rule editor has no single \"Save\""))?;
        if !cx.wait_for(&ProtonUiLocators::send_confirmation(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "Proton did not offer to send the confirmation email".to_string(),
            ));
        }
        cx.click(&ProtonUiLocators::send_confirmation()).await.map_err(missing(
            "Proton offers no single \"Send confirmation email\"",
        ))?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl Playbook for ProtonUiPlaybook {
    fn provider(&self) -> MailProvider {
        MailProvider::ProtonMail
    }

    fn uses_browser(&self) -> bool {
        true
    }

    fn steps(&self) -> Vec<StepSpec> {
        vec![
            StepSpec::new(
                CHECK,
                StepKind::Browser,
                "check that this Proton plan can forward (read only)",
            ),
            StepSpec::triggering(
                CREATE_RULE,
                StepKind::Browser,
                "create a forwarding rule for only the provider's login mail",
            ),
            StepSpec::new(
                "await-confirmation",
                StepKind::AwaitConfirmation,
                "take Proton's forwarding invitation from the login mailbox and accept it",
            ),
            StepSpec::new(
                "verify-scope",
                StepKind::Verify,
                "verify the forwarding rule is sender-scoped and accepted",
            ),
        ]
    }

    async fn observe(&self, cx: &RunContext<'_>) -> Result<ForwardingState, PlaybookError> {
        Self::read_rules(cx).await
    }

    fn satisfied(&self, step: &StepSpec, state: &ForwardingState, cx: &RunContext<'_>) -> bool {
        match step.id {
            // A rule to the login address that Proton shows accepted needs
            // neither a check nor a second rule: whether it is scoped is the
            // gate's decision, and an operator's rule is never edited.
            CHECK | CREATE_RULE => state.is_confirmed(cx.inbound()),
            _ => false,
        }
    }

    async fn run_step(
        &self,
        step: &StepSpec,
        state: &ForwardingState,
        cx: &RunContext<'_>,
    ) -> Result<Vec<AppliedChange>, PlaybookError> {
        match step.id {
            CHECK => {
                Self::check_forwarding(cx).await?;
                Ok(Vec::new())
            }
            CREATE_RULE => {
                // A rule to the login address that is waiting for (or was
                // refused) acceptance is not replaced or duplicated: the
                // operator decides what happens to it.
                if state.address(cx.inbound()).is_some() {
                    return Err(PlaybookError::Page(
                        "a forwarding rule to the login address exists but was not accepted; \
                         delete it in Proton's Forward emails settings and run setup again"
                            .to_string(),
                    ));
                }
                Self::create_rule(cx).await?;
                Ok(vec![AppliedChange::SenderFilterCreated])
            }
            other => Err(PlaybookError::Invalid(format!("unknown step {other}"))),
        }
    }

    fn notes(&self, state: &ForwardingState, cx: &RunContext<'_>) -> Vec<String> {
        let mut notes = vec![PROTON_ENCRYPTION_NOTE.to_string()];
        if state.is_confirmed(cx.inbound()) {
            let missing = Self::domains_not_forwarded(state, cx);
            if !missing.is_empty() {
                notes.push(format!(
                    "The accepted forwarding rule to the login address does not name {}; mail \
                     from there is not forwarded. Setup does not edit an accepted rule: delete \
                     it in Proton's Forward emails settings and run setup again.",
                    missing.join(", ")
                ));
            }
        }
        notes
    }

    fn delivery_failure_hint(&self) -> Option<String> {
        Some(
            "Proton re-sends forwarded mail from its own servers. Whether the original sender's \
             DKIM signature survives that is not confirmed yet, and the login mailbox drops mail \
             without it. Check also that the forwarding rule shows \"Active\"."
                .to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INBOUND: &str = "owner.login-abc@mail.example.test";

    fn condition(kind: &str, comparator: &str, keyword: &str) -> ProtonCondition {
        ProtonCondition {
            kind: kind.into(),
            comparator: comparator.into(),
            keyword: keyword.into(),
        }
    }

    #[test]
    fn rows_and_conditions_parse_like_proton_shows_them() {
        let row = parse_proton_row(&format!("owner@proton.example {INBOUND} Pending ⋯")).unwrap();
        assert_eq!(row.to, INBOUND);
        assert_eq!(row.status, ProtonStatus::Pending);
        assert!(!row.status.accepted());
        assert!(ProtonStatus::Paused.accepted());
        for broken in [
            "Forward from Forward to Status Actions",
            "owner@proton.example a@example.org Waiting",
            "owner@proton.example nobody Active",
        ] {
            assert!(parse_proton_row(broken).is_none(), "{broken}");
        }

        let domains = ["mail.anthropic.com".to_string()];
        let scoped = |conditions: &[ProtonCondition], any: bool| {
            let sender = proton_sender_condition(conditions, any).unwrap();
            ForwardingFilter {
                sender,
                forward_to: Some(INBOUND.into()),
                action: ForwardAction::Redirect,
                enabled: true,
            }
            .is_sender_scoped(&domains)
        };
        let sender = condition("the sender", "contains", "@mail.anthropic.com");
        let subject = condition("the subject", "contains", "code");
        assert!(scoped(std::slice::from_ref(&sender), true));
        assert!(scoped(&[sender.clone(), subject.clone()], false));
        assert!(!scoped(&[sender.clone(), subject], true));
        assert!(!scoped(&[], true));
        assert!(!scoped(
            &[condition("the sender", "ends with", "@mail.anthropic.com")],
            true
        ));
        assert!(!scoped(
            &[condition("the sender", "contains", "mail.anthropic.com")],
            true
        ));
        assert!(proton_sender_condition(&[condition("the sender", "matches", "x")], true).is_err());
        assert!(
            proton_sender_condition(&[condition("the header", "contains", "x")], true).is_err()
        );
        assert!(
            proton_sender_condition(&[condition("the sender", "contains", " ")], true).is_err()
        );
    }

    #[test]
    fn locators_are_production_locators() {
        for locator in [
            ProtonUiLocators::forwarding_region(),
            ProtonUiLocators::add_rule(),
            ProtonUiLocators::region_links(),
            ProtonUiLocators::rule_rows(),
            ProtonUiLocators::row_actions("More actions for a@example.org"),
            ProtonUiLocators::edit_conditions(),
            ProtonUiLocators::forward_to(),
            ProtonUiLocators::add_condition(),
            ProtonUiLocators::conditions(),
            ProtonUiLocators::condition_type(1),
            ProtonUiLocators::comparator(1),
            ProtonUiLocators::keyword(1),
            ProtonUiLocators::match_mode(),
            ProtonUiLocators::save(),
            ProtonUiLocators::cancel(),
            ProtonUiLocators::send_confirmation(),
        ] {
            assert!(locator.wire().is_ok(), "{locator}");
        }
    }
}
