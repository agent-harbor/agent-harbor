// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Fastmail playbook (`specs/Email-Login-Link-Forwarding.md` § 4,
//! "Fastmail playbook (part C)").
//!
//! Fastmail forwards by rule: Settings → Filters & Rules → "Create rule",
//! with conditions on "From" and the action **"Send a copy to"**
//! (<https://www.fastmail.help/hc/en-us/articles/360058753434-Email-forwarding>).
//! Fastmail documents that action as sending "the exact same message"
//! (<https://fastmail.help/hc/en-us/articles/1500000278182-Send-a-copy>), so
//! it is a redirect ([`ForwardAction::Redirect`]): the original sender and
//! its DKIM signature travel with it. Fastmail documents no confirmation of
//! the destination, so the scope model is
//! [`ForwardingModel::RuleOnly`](super::scope::ForwardingModel::RuleOnly) and
//! there is no `AwaitConfirmation` step.
//!
//! There is no API path: Fastmail's API tokens reach JMAP mail, submission,
//! contacts, vacation responses and masked email, but neither rules nor Sieve
//! scripts (<https://www.fastmail.com/dev/>).
//!
//! Steps (the runner's state read covers `open-rules` and `read-state`):
//!
//! 1. `create-copy-rule` — one rule per profile domain without one: "Create
//!    rule", condition "From", "Continue", "Rule name" = `Agent Harbor login
//!    mail`, "contains" `@<domain>`, action "Send a copy to" the login
//!    address, "Save". One condition per rule, so the rule's "all" / "any" choice
//!    never matters;
//! 2. `verify-scope`.
//!
//! # Reading the state
//!
//! Each row of the "Rules" list reads `<name> If <condition>[ and|or
//! <condition>…] then <action>[; <action>…]` ([`parse_fastmail_rule`]).
//! Fastmail has no mailbox-wide forwarding switch: forwarding all mail is a
//! rule with the condition "All messages", which this reader sees and rule 3
//! of the gate refuses. An address's own forwarding targets (Settings → My
//! email addresses) are not read; the gate reports rule 2 as unchecked
//! ([`GlobalForwarding::Unreadable`]) and the report says why. The reader
//! fails closed (`unexpected-page`) when a row was cut, or mentions the login
//! address and does not parse, or names it other than as a "Send a copy to"
//! recipient.
//!
//! Every label here is provisional (Fastmail's help pages) until the M23
//! interactive live verification confirms it.

use std::time::Duration;

use super::PlaybookError;
use super::browser::{BrowserError, ElementInfo};
use super::html::Locator;
use super::provider::MailProvider;
use super::runner::{AppliedChange, Playbook, RunContext, StepKind, StepSpec};
use super::scope::{
    ForwardAction, ForwardingFilter, ForwardingState, GlobalForwarding, SenderCondition,
};
use super::target::PlaybookTarget;

/// The name the playbook gives its rules.
pub const FASTMAIL_RULE_NAME: &str = "Agent Harbor login mail";
/// The production rules page.
const RULES_URL: &str = "https://app.fastmail.com/settings/filters";
/// The hermetic mock's rules page.
const MOCK_RULES_PATH: &str = "/fastmail/settings/filters";
/// How long a page may take to show the element a step waits for.
const PAGE_WAIT: Duration = Duration::from_secs(30);

/// The condition field the playbook selects.
pub const CONDITION_FROM: &str = "From";
/// The comparison the playbook selects.
pub const COMPARISON_CONTAINS: &str = "contains";
/// The action the playbook selects.
pub const ACTION_SEND_COPY: &str = "Send a copy to";

/// The condition fields a rule summary may name (module documentation).
const FIELDS: [&str; 5] = ["From", "To/Cc/Bcc", "Subject", "Body", "Anywhere"];
/// The comparisons, longest first.
const COMPARISONS: [&str; 4] = ["begins with", "ends with", "contains", "is"];

/// The locators of Fastmail's Filters & Rules page (module documentation).
pub struct FastmailUiLocators;

impl FastmailUiLocators {
    /// The "Rules" section.
    pub fn rules_region() -> Locator {
        Locator::role("region", "Rules")
    }
    /// The rows of the rule list.
    pub fn rule_rows() -> Locator {
        Locator::role_any("row").within(Self::rules_region())
    }
    /// "Create rule".
    pub fn create_rule() -> Locator {
        Locator::role("button", "Create rule")
    }
    /// "Continue", after the condition is chosen (Fastmail's editor asks
    /// for the condition before it shows the rest of the rule).
    pub fn continue_button() -> Locator {
        Locator::role("button", "Continue")
    }
    /// The editor's "Rule name".
    pub fn rule_name() -> Locator {
        Locator::role("textbox", "Rule name")
    }
    /// The editor's condition field ("From", …).
    pub fn condition() -> Locator {
        Locator::role("combobox", "Condition")
    }
    /// The editor's comparison ("contains", …).
    pub fn comparison() -> Locator {
        Locator::role("combobox", "Comparison")
    }
    /// The editor's condition value.
    pub fn condition_value() -> Locator {
        Locator::role("textbox", "Condition value")
    }
    /// The editor's action ("Send a copy to", …).
    pub fn action() -> Locator {
        Locator::role("combobox", "Action")
    }
    /// The editor's action value (the recipient of "Send a copy to").
    pub fn action_value() -> Locator {
        Locator::role("textbox", "Action value")
    }
    /// "Save".
    pub fn save() -> Locator {
        Locator::role("button", "Save")
    }
}

/// A locator's label for a recipe (every locator used here is named).
fn label(locator: Locator) -> String {
    locator.accessible_name().unwrap_or_default().to_string()
}

/// The manual forwarding recipe (§ 6 of the spec; [`super::manual`]) for
/// Fastmail, in the labels of [`FastmailUiLocators`] and the values the
/// playbook chooses: one rule per sender domain, "From contains
/// `@mail.anthropic.com`" with "Send a copy to" the login address.
pub fn manual_recipe(domains: &[String]) -> super::manual::ManualRecipe {
    let values = super::manual::at_domains(domains);
    super::manual::ManualRecipe::new(
        MailProvider::Fastmail.id(),
        domains,
        Some(RULES_URL.to_string()),
        vec![
            format!(
                "Open Settings → Filters & Rules ({RULES_URL}) and choose \"{}\" once for each \
                 sender domain ({}).",
                label(FastmailUiLocators::create_rule()),
                values.join(", ")
            ),
            format!(
                "In \"{}\" choose \"{CONDITION_FROM}\" and \"{}\".",
                label(FastmailUiLocators::condition()),
                label(FastmailUiLocators::continue_button())
            ),
            format!(
                "In \"{}\" enter {FASTMAIL_RULE_NAME}; in \"{}\" choose \"{COMPARISON_CONTAINS}\" \
                 and in \"{}\" enter the domain with its @ (for example {}).",
                label(FastmailUiLocators::rule_name()),
                label(FastmailUiLocators::comparison()),
                label(FastmailUiLocators::condition_value()),
                values.first().map_or("", String::as_str)
            ),
            format!(
                "In \"{}\" choose \"{ACTION_SEND_COPY}\", enter the forwarding address above in \
                 \"{}\" and choose \"{}\".",
                label(FastmailUiLocators::action()),
                label(FastmailUiLocators::action_value()),
                label(FastmailUiLocators::save())
            ),
            "Create no rule with the condition \"All messages\" that sends to this address."
                .to_string(),
        ],
        values
            .iter()
            .map(|value| format!("{CONDITION_FROM} {COMPARISON_CONTAINS} {value}"))
            .collect::<Vec<_>>()
            .join("; "),
        ACTION_SEND_COPY.to_string(),
    )
}

/// One condition of a rule summary, as the gate sees it.
enum Condition {
    /// A sender condition member.
    Sender(SenderCondition),
    /// A condition on something other than the sender ("All messages",
    /// "Subject contains …").
    Other(String),
}

/// One condition: `All messages`, or `<field> <comparison> <value>`.
fn parse_condition(text: &str) -> Option<Condition> {
    let text = text.trim();
    if text == "All messages" {
        return Some(Condition::Other(text.to_string()));
    }
    let field = FIELDS.iter().find(|f| text.starts_with(&format!("{f} ")))?;
    let rest = text[field.len()..].trim_start();
    let comparison = COMPARISONS.iter().find(|c| rest.starts_with(&format!("{c} ")))?;
    let value = rest[comparison.len()..].trim();
    if value.is_empty() {
        return None;
    }
    if *field != "From" {
        return Some(Condition::Other(text.to_string()));
    }
    // A value prefixed with NOT excludes the sender: no scope.
    let negated = value.starts_with("NOT ");
    Some(Condition::Sender(match *comparison {
        "contains" if !negated => SenderCondition::Contains(value.to_string()),
        "is" if !negated => SenderCondition::Address(value.to_string()),
        _ => SenderCondition::Unscoped(text.to_string()),
    }))
}

/// The recipients of a `Send a copy to` action, or `None` when they cannot
/// be read.
fn copy_recipients(rest: &str) -> Option<Vec<String>> {
    let recipients: Vec<String> = rest
        .split(',')
        .map(|r| r.trim().to_ascii_lowercase())
        .filter(|r| !r.is_empty())
        .collect();
    let readable = !recipients.is_empty()
        && recipients.iter().all(|r| {
            r.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty() && !domain.is_empty() && !r.contains(char::is_whitespace)
            })
        });
    readable.then_some(recipients)
}

/// One row of Fastmail's rule list as the gate sees it: one
/// [`ForwardingFilter`] (a redirect) per "Send a copy to" recipient, all
/// sharing the rule's sender condition, or `None` when the row does not read
/// `<name> If <conditions> then <actions>`.
///
/// Conditions joined by `and` (Fastmail's "all") narrow each other, so a
/// condition on something other than the sender is ignored. Joined by `or`
/// ("any"), every condition admits mail on its own, so such a condition
/// becomes an unscoped member ([`SenderCondition::Unscoped`]). A row that
/// mixes `and` and `or` does not parse. `From contains <v>` is a sender
/// substring (scoped only as `@<domain>`), `From is <v>` an address; any
/// other `From` comparison, or a value prefixed with `NOT`, is unscoped.
pub fn parse_fastmail_rule(text: &str) -> Option<Vec<ForwardingFilter>> {
    let then = text.rfind(" then ")?;
    let head = &text[..then];
    let actions = text[then + " then ".len()..].trim();
    let conditions = head[head.find("If ")? + "If ".len()..].trim();
    if conditions.is_empty() || actions.is_empty() {
        return None;
    }
    let any = conditions.contains(" or ");
    if any && conditions.contains(" and ") {
        return None;
    }
    let separator = if any { " or " } else { " and " };
    let mut sender = Vec::new();
    for condition in conditions.split(separator) {
        match parse_condition(condition)? {
            Condition::Sender(member) => sender.push(member),
            Condition::Other(text) if any => sender.push(SenderCondition::Unscoped(text)),
            Condition::Other(_) => {}
        }
    }
    let mut filters = Vec::new();
    for action in actions.split("; ") {
        let Some(rest) = action.trim().strip_prefix("Send a copy to ") else {
            continue;
        };
        for to in copy_recipients(rest)? {
            filters.push(ForwardingFilter {
                sender: sender.clone(),
                forward_to: Some(to),
                action: ForwardAction::Redirect,
                enabled: true,
            });
        }
    }
    Some(filters)
}

fn mentions(text: &str, address: &str) -> bool {
    text.to_ascii_lowercase().contains(&address.to_ascii_lowercase())
}

fn exactly_one(infos: Vec<ElementInfo>, what: &str) -> Result<ElementInfo, PlaybookError> {
    let mut infos = infos;
    match infos.len() {
        1 => Ok(infos.remove(0)),
        0 => Err(PlaybookError::Page(format!(
            "the settings page shows no {what}"
        ))),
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

/// The note every Fastmail run carries (module documentation).
pub const FASTMAIL_FORWARDING_NOTE: &str = "Fastmail has no separate switch that forwards all \
     mail: that is a rule with the condition \"All messages\", which setup read. The forwarding \
     targets of your own addresses (Settings → My email addresses) were not read; setup never \
     sets one.";

/// The Fastmail playbook (module documentation).
#[derive(Debug, Clone, Copy, Default)]
pub struct FastmailUiPlaybook;

const CREATE_RULE: &str = "create-copy-rule";

impl FastmailUiPlaybook {
    /// The playbook.
    pub fn new() -> Self {
        Self
    }

    /// The rules page under `target` (the window opens here).
    pub fn rules_url(target: &PlaybookTarget) -> String {
        target.url(RULES_URL, MOCK_RULES_PATH)
    }

    async fn open_rules(cx: &RunContext<'_>) -> Result<(), PlaybookError> {
        cx.goto(&Self::rules_url(cx.target())).await?;
        if !cx.wait_for(&FastmailUiLocators::create_rule(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "the Filters & Rules settings did not load".to_string(),
            ));
        }
        Ok(())
    }

    /// Every rule of the loaded rules page.
    async fn read_rules(cx: &RunContext<'_>) -> Result<Vec<ForwardingFilter>, PlaybookError> {
        let inbound = cx.inbound();
        exactly_one(
            cx.query(&FastmailUiLocators::rules_region()).await?,
            "Rules section",
        )?;
        let mut filters = Vec::new();
        for row in cx.query(&FastmailUiLocators::rule_rows()).await? {
            // Every row is read whole: the "Send a copy to" recipients come
            // last, so a cut row could hide the login address past the cut
            // and rule 3 of the gate would never see it.
            if row.text_truncated {
                return Err(PlaybookError::Page(
                    "a rule is too long to read safely".to_string(),
                ));
            }
            let row_mentions = mentions(&row.text, inbound);
            let Some(parsed) = parse_fastmail_rule(&row.text) else {
                if row_mentions {
                    return Err(PlaybookError::Page(
                        "a rule mentions the login address but could not be read".to_string(),
                    ));
                }
                continue;
            };
            let to_inbound = parsed
                .iter()
                .any(|f| f.forward_to.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(inbound)));
            // The address may appear once per recipient list only: anywhere
            // else (a condition, another action) the reader cannot vouch for
            // what the rule does with it.
            if row_mentions
                && (!to_inbound
                    || row.text.to_ascii_lowercase().matches(&inbound.to_ascii_lowercase()).count()
                        > 1)
            {
                return Err(PlaybookError::Page(
                    "a rule mentions the login address other than as a \"Send a copy to\" \
                     recipient"
                        .to_string(),
                ));
            }
            filters.extend(parsed);
        }
        Ok(filters)
    }

    /// The profile domains without a rule that sends a copy of their mail to
    /// the login address yet.
    fn missing_domains(state: &ForwardingState, cx: &RunContext<'_>) -> Vec<String> {
        let inbound = cx.inbound();
        cx.sender_domains()
            .iter()
            .filter(|domain| {
                !state.filters_to(inbound).any(|f| {
                    f.enabled
                        && f.action == ForwardAction::Redirect
                        && f.sender.contains(&SenderCondition::Contains(format!("@{domain}")))
                        && f.is_sender_scoped(cx.sender_domains())
                })
            })
            .cloned()
            .collect()
    }

    /// Create one rule for `domain`.
    async fn create_rule(cx: &RunContext<'_>, domain: &str) -> Result<(), PlaybookError> {
        let missing = |what: &'static str| move |e| page_error(e, what);
        Self::open_rules(cx).await?;
        cx.click(&FastmailUiLocators::create_rule())
            .await
            .map_err(missing("Fastmail offers no single \"Create rule\""))?;
        // Fastmail's help documents the editor in two stages: choose the
        // condition, "Continue", then the action and the rest
        // (<https://www.fastmail.help/hc/en-us/articles/360058753434-Email-forwarding>).
        if !cx.wait_for(&FastmailUiLocators::condition(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "Fastmail did not open the rule editor".to_string(),
            ));
        }
        cx.select(&FastmailUiLocators::condition(), CONDITION_FROM)
            .await
            .map_err(missing("the rule editor offers no \"From\" condition"))?;
        cx.click(&FastmailUiLocators::continue_button())
            .await
            .map_err(missing("the rule editor has no single \"Continue\""))?;
        if !cx.wait_for(&FastmailUiLocators::rule_name(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "Fastmail did not continue to the rest of the rule".to_string(),
            ));
        }
        cx.fill(&FastmailUiLocators::rule_name(), FASTMAIL_RULE_NAME)
            .await
            .map_err(missing("the rule editor has no single \"Rule name\""))?;
        cx.select(&FastmailUiLocators::comparison(), COMPARISON_CONTAINS)
            .await
            .map_err(missing("the rule editor offers no \"contains\""))?;
        cx.fill(
            &FastmailUiLocators::condition_value(),
            &format!("@{domain}"),
        )
        .await
        .map_err(missing("the rule editor has no condition value"))?;
        cx.select(&FastmailUiLocators::action(), ACTION_SEND_COPY)
            .await
            .map_err(missing("the rule editor offers no \"Send a copy to\""))?;
        cx.fill(&FastmailUiLocators::action_value(), cx.inbound())
            .await
            .map_err(missing("the rule editor has no action value"))?;
        cx.click(&FastmailUiLocators::save())
            .await
            .map_err(missing("the rule editor has no single \"Save\""))?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl Playbook for FastmailUiPlaybook {
    fn provider(&self) -> MailProvider {
        MailProvider::Fastmail
    }

    fn uses_browser(&self) -> bool {
        true
    }

    fn steps(&self) -> Vec<StepSpec> {
        vec![
            StepSpec::new(
                CREATE_RULE,
                StepKind::Browser,
                "create a rule that sends a copy of only the provider's login mail",
            ),
            StepSpec::new(
                "verify-scope",
                StepKind::Verify,
                "verify every rule sending to the login address is sender-scoped",
            ),
        ]
    }

    async fn observe(&self, cx: &RunContext<'_>) -> Result<ForwardingState, PlaybookError> {
        Self::open_rules(cx).await?;
        let filters = Self::read_rules(cx).await?;
        Ok(ForwardingState {
            addresses: Vec::new(),
            global: GlobalForwarding::Unreadable,
            filters,
        })
    }

    fn satisfied(&self, step: &StepSpec, state: &ForwardingState, cx: &RunContext<'_>) -> bool {
        step.id == CREATE_RULE && Self::missing_domains(state, cx).is_empty()
    }

    async fn run_step(
        &self,
        step: &StepSpec,
        state: &ForwardingState,
        cx: &RunContext<'_>,
    ) -> Result<Vec<AppliedChange>, PlaybookError> {
        if step.id != CREATE_RULE {
            return Err(PlaybookError::Invalid(format!("unknown step {}", step.id)));
        }
        let mut applied = Vec::new();
        for domain in Self::missing_domains(state, cx) {
            Self::create_rule(cx, &domain).await?;
            applied.push(AppliedChange::RedirectRuleCreated);
        }
        Ok(applied)
    }

    fn notes(&self, _state: &ForwardingState, _cx: &RunContext<'_>) -> Vec<String> {
        vec![FASTMAIL_FORWARDING_NOTE.to_string()]
    }

    fn delivery_failure_hint(&self) -> Option<String> {
        Some(
            "Fastmail does not apply rules to mail it files as spam, so check that the test mail \
             is not in your Spam folder (mark it Not spam), and that the rule \"Agent Harbor \
             login mail\" is listed under Settings → Filters & Rules."
                .to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INBOUND: &str = "owner.login-abc@mail.example.test";

    fn domains() -> Vec<String> {
        vec!["mail.anthropic.com".to_string()]
    }

    #[test]
    fn rule_rows_parse_like_fastmail_lists_them() {
        let rule = parse_fastmail_rule(&format!(
            "Agent Harbor login mail If From contains @mail.anthropic.com then Send a copy to \
             {INBOUND}"
        ))
        .unwrap();
        assert_eq!(rule.len(), 1);
        assert_eq!(rule[0].forward_to.as_deref(), Some(INBOUND));
        assert_eq!(rule[0].action, ForwardAction::Redirect);
        assert!(rule[0].is_sender_scoped(&domains()));

        // "all": a subject condition narrows the rule.
        let narrowed = parse_fastmail_rule(&format!(
            "x If From contains @mail.anthropic.com and Subject contains Sign in then Move to \
             Login; Send a copy to {INBOUND}, Backup@Example.org"
        ))
        .unwrap();
        assert_eq!(narrowed.len(), 2);
        assert!(narrowed.iter().all(|f| f.is_sender_scoped(&domains())));
        assert_eq!(
            narrowed[1].forward_to.as_deref(),
            Some("backup@example.org")
        );

        // "any": the subject condition admits any sender.
        for unscoped in [
            "x If From contains @mail.anthropic.com or Subject contains code then Send a copy to ",
            "x If All messages then Send a copy to ",
            "x If From contains NOT @mail.anthropic.com then Send a copy to ",
            "x If From ends with mail.anthropic.com then Send a copy to ",
            "x If From contains mail.anthropic.com then Send a copy to ",
            "x If Subject contains code then Send a copy to ",
        ] {
            let filters = parse_fastmail_rule(&format!("{unscoped}{INBOUND}")).unwrap();
            assert!(!filters[0].is_sender_scoped(&domains()), "{unscoped}");
        }
        // Rows that do not read as a rule.
        for broken in [
            "no conditions then Send a copy to a@example.org",
            "x If From contains a and From contains b or Subject contains c then Pin",
            "x If Header X-Spam is yes then Pin",
            "x If From contains a then Send a copy to nobody",
            "x If From contains then Pin",
        ] {
            assert!(parse_fastmail_rule(broken).is_none(), "{broken}");
        }
        // Rules that do not forward have no filters.
        assert!(
            parse_fastmail_rule("News If Subject contains weekly then Move to News")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn locators_are_production_locators() {
        for locator in [
            FastmailUiLocators::rules_region(),
            FastmailUiLocators::rule_rows(),
            FastmailUiLocators::create_rule(),
            FastmailUiLocators::continue_button(),
            FastmailUiLocators::rule_name(),
            FastmailUiLocators::condition(),
            FastmailUiLocators::comparison(),
            FastmailUiLocators::condition_value(),
            FastmailUiLocators::action(),
            FastmailUiLocators::action_value(),
            FastmailUiLocators::save(),
        ] {
            assert!(locator.wire().is_ok(), "{locator}");
        }
    }
}
