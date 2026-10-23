// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Yahoo Mail playbook (`specs/Email-Login-Link-Forwarding.md` § 4,
//! "Yahoo Mail playbook (part B)"): mostly the honest refusal.
//!
//! Yahoo's documented forwarding (Settings → More Settings → Mailboxes →
//! Forwarding, <https://help.yahoo.com/kb/SLN22028.html>) forwards **all**
//! mail, and verifying an address there is what turns it on. So this
//! playbook never writes the Mailboxes page: it only reads it, for rule 2 of
//! the gate. Yahoo documents filters that move mail to a folder
//! (<https://help.yahoo.com/kb/SLN28071.html>); a per-sender "Forward to"
//! action is unconfirmed. The playbook therefore opens the filter editor,
//! reads its action controls and cancels ([`EditorProbe`]):
//!
//! * folder moves only → `sender-scoped-forwarding-unavailable`
//!   (`no-per-sender-forward`), nothing changed, the fallbacks listed;
//! * a forward to addresses verified for mailbox-wide forwarding →
//!   `verification-enables-forward-all`, likewise;
//! * a forward that takes and verifies its own destination → for a hermetic
//!   target, a `From` contains `@<domain>` filter per profile domain, whose
//!   verification mail the `ForwardingSetupSession` takes with the
//!   provisional `yahoo-forwarding-confirmation` profile; for a production
//!   target, `forward-path-unconfirmed` until the live verification confirms
//!   the controls and sets [`YahooUiLocators::FORWARD_PATH_CONFIRMED`].
//!
//! Steps (the runner's state read covers `open-settings` and `read-state`):
//! `probe-filter-editor`, `create-forward-filter`, `await-confirmation`,
//! `verify-scope`. Every label here is provisional (Yahoo's help pages and
//! third-party guides) until the live verification confirms it; the reader
//! fails closed as the Gmail reader does.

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

/// The production start page.
const START_URL: &str = "https://mail.yahoo.com/";
/// The hermetic mock's start page.
const MOCK_START_PATH: &str = "/yahoo/mail/";
/// The name the playbook gives its filters.
pub const YAHOO_FILTER_NAME: &str = "Agent Harbor login mail";
/// How long a page may take to show the element a step waits for.
const PAGE_WAIT: Duration = Duration::from_secs(30);

/// The locators of Yahoo Mail's settings pages (module documentation).
pub struct YahooUiLocators;

impl YahooUiLocators {
    /// Whether the live verification has confirmed the per-sender forward
    /// path against a real Yahoo account. While `false`, a production run
    /// that finds such a forward stops with `forward-path-unconfirmed`; only
    /// the hermetic mock exercises the path.
    pub const FORWARD_PATH_CONFIRMED: bool = false;

    /// "Settings".
    pub fn settings() -> Locator {
        Locator::role("link", "Settings")
    }
    /// "More Settings".
    pub fn more_settings() -> Locator {
        Locator::role("link", "More Settings")
    }
    /// "Mailboxes".
    pub fn mailboxes() -> Locator {
        Locator::role("link", "Mailboxes")
    }
    /// "Filters".
    pub fn filters() -> Locator {
        Locator::role("link", "Filters")
    }
    /// The primary mailbox's "Forwarding" region on the Mailboxes page.
    pub fn forwarding_region() -> Locator {
        Locator::role("region", "Forwarding")
    }
    /// Its upgrade offer when forwarding needs Yahoo Mail Plus.
    pub fn upgrade() -> Locator {
        Locator::role_any("link").within(Self::forwarding_region())
    }
    /// Its on/off switch.
    pub fn forwarding_switch() -> Locator {
        Locator::role("switch", "Forward incoming email").within(Self::forwarding_region())
    }
    /// Its address.
    pub fn forwarding_address() -> Locator {
        Locator::role("textbox", "Forwarding address").within(Self::forwarding_region())
    }
    /// The "Filters" region of the Filters page.
    pub fn filters_region() -> Locator {
        Locator::role("region", "Filters")
    }
    /// The rows of the filter list.
    pub fn filter_rows() -> Locator {
        Locator::role_any("row").within(Self::filters_region())
    }
    /// "Add new filters".
    pub fn add_new_filters() -> Locator {
        Locator::role("button", "Add new filters")
    }
    /// The editor's "Filter name".
    pub fn filter_name() -> Locator {
        Locator::role("textbox", "Filter name")
    }
    /// The editor's "From" operator ("contains", …).
    pub fn from_operator() -> Locator {
        Locator::role("combobox", "From")
    }
    /// The editor's "From" value.
    pub fn from_value() -> Locator {
        Locator::role("textbox", "From text")
    }
    /// The editor's action region.
    pub fn action_group() -> Locator {
        Locator::role("group", "Action")
    }
    /// The controls of the action region of `role`.
    pub fn action_controls(role: &str) -> Locator {
        Locator::role_any(role).within(Self::action_group())
    }
    /// The forward action.
    pub fn forward_option() -> Locator {
        Locator::role("radio", "Forward to").within(Self::action_group())
    }
    /// The forward action's destination.
    pub fn forward_address() -> Locator {
        Locator::role("textbox", "Forward to address").within(Self::action_group())
    }
    /// "Save".
    pub fn save() -> Locator {
        Locator::role("button", "Save")
    }
    /// "Cancel".
    pub fn cancel() -> Locator {
        Locator::role("button", "Cancel")
    }
}

/// The comparison the playbook chooses for the "From" criterion.
pub const FROM_CONTAINS: &str = "contains";

/// The Yahoo recipe's warning: only a per-sender filter may forward.
pub const YAHOO_PER_SENDER_ONLY: &str = "Yahoo can forward one sender's mail only through a \
     filter's forward action. Never turn on Mailboxes → Forwarding: it forwards all mail. If \
     the filter editor offers no forward action that takes an address, use another fallback \
     (`--mode imap-read`, or a login address at another provider).";

/// A locator's label for a recipe (every locator used here is named).
fn label(locator: Locator) -> String {
    locator.accessible_name().unwrap_or_default().to_string()
}

/// The manual forwarding recipe (§ 6 of the spec; [`super::manual`]) for
/// Yahoo Mail, in the labels of [`YahooUiLocators`]: one filter per sender
/// domain, "From" "contains" `@domain`, forwarding to the login address;
/// never the mailbox-wide forwarding ([`YAHOO_PER_SENDER_ONLY`]).
pub fn manual_recipe(domains: &[String]) -> super::manual::ManualRecipe {
    let values = super::manual::at_domains(domains);
    let from = label(YahooUiLocators::from_operator());
    let forward = label(YahooUiLocators::forward_option());
    super::manual::ManualRecipe::new(
        MailProvider::YahooMail.id(),
        domains,
        Some(START_URL.to_string()),
        vec![
            YAHOO_PER_SENDER_ONLY.to_string(),
            format!(
                "Open {START_URL}, then \"{}\" → \"{}\" → \"{}\", and choose \"{}\" once for \
                 each sender domain ({}).",
                label(YahooUiLocators::settings()),
                label(YahooUiLocators::more_settings()),
                label(YahooUiLocators::filters()),
                label(YahooUiLocators::add_new_filters()),
                values.join(", ")
            ),
            format!(
                "In \"{}\" enter {YAHOO_FILTER_NAME}; set \"{from}\" to \"{FROM_CONTAINS}\" and \
                 enter the domain with its @ (for example {}). Leave the other criteria empty.",
                label(YahooUiLocators::filter_name()),
                values.first().map_or("", String::as_str)
            ),
            format!(
                "Choose \"{forward}\", enter the forwarding address above in \"{}\", and choose \
                 \"{}\". Yahoo mails a verification to that address first.",
                label(YahooUiLocators::forward_address()),
                label(YahooUiLocators::save())
            ),
            format!(
                "On \"{}\" leave \"{}\" off.",
                label(YahooUiLocators::mailboxes()),
                label(YahooUiLocators::forwarding_switch())
            ),
        ],
        values
            .iter()
            .map(|value| format!("{from} {FROM_CONTAINS} {value}"))
            .collect::<Vec<_>>()
            .join("; "),
        forward,
    )
}

/// What the filter editor offers (module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorProbe {
    /// Folder moves only.
    NoForwardAction,
    /// A forward action limited to addresses verified for mailbox-wide
    /// forwarding (a list to choose from, or a disabled control).
    ForwardNeedsMailboxForwarding,
    /// A forward action that takes an address (an enabled textbox).
    ForwardVerifiesItself,
}

impl EditorProbe {
    /// Classify the action region's controls: a control whose accessible
    /// name starts with "Forward" is a forward action; an enabled textbox
    /// among them takes its own address.
    pub fn classify(controls: &[ElementInfo]) -> Self {
        let forward: Vec<&ElementInfo> =
            controls.iter().filter(|c| c.name.trim_start().starts_with("Forward")).collect();
        if forward.is_empty() {
            Self::NoForwardAction
        } else if forward.iter().any(|c| c.role == "textbox" && !c.disabled) {
            Self::ForwardVerifiesItself
        } else {
            Self::ForwardNeedsMailboxForwarding
        }
    }

    /// The stable identifier used in reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoForwardAction => "no-forward-action",
            Self::ForwardNeedsMailboxForwarding => "forward-needs-mailbox-forwarding",
            Self::ForwardVerifiesItself => "forward-verifies-itself",
        }
    }

    /// Whether the playbook may go on to create filters for `target`:
    /// `Err` with the refusal otherwise.
    pub fn decide(self, target: &PlaybookTarget) -> Result<(), PlaybookError> {
        let reason = match self {
            Self::NoForwardAction => UnavailableReason::NoPerSenderForward,
            Self::ForwardNeedsMailboxForwarding => UnavailableReason::VerificationEnablesForwardAll,
            Self::ForwardVerifiesItself
                if !target.is_hermetic() && !YahooUiLocators::FORWARD_PATH_CONFIRMED =>
            {
                UnavailableReason::ForwardPathUnconfirmed
            }
            Self::ForwardVerifiesItself => return Ok(()),
        };
        Err(PlaybookError::SenderScopedForwardingUnavailable { reason })
    }
}

/// One row of Yahoo's filter list as the gate sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YahooFilterRow {
    /// The filter (one destination, or none for a folder move).
    pub filter: ForwardingFilter,
    /// The destination's verification, when the row shows it.
    pub verified: Option<bool>,
}

/// One row of the filter list, `<name> If <criterion>[ and <criterion>]
/// then <action>`, or `None` when it does not have that shape. A `From`
/// criterion with `contains` is a sender-address substring, with `is` an
/// address; any other `From` operator is an unscoped sender member, and the
/// other fields (To/Cc, Subject, Body) are not sender conditions. The action
/// is `Forward to <address>` with `(verified)` or `(verification pending)`,
/// or anything else (no forward).
pub fn parse_yahoo_filter_row(text: &str) -> Option<YahooFilterRow> {
    let then = text.rfind(" then ")?;
    let head = &text[..then];
    let action = text[then + " then ".len()..].trim();
    let criteria = &head[head.find("If ")? + "If ".len()..];
    if criteria.trim().is_empty() || action.is_empty() {
        return None;
    }
    let mut sender = Vec::new();
    for criterion in criteria.split(" and ") {
        let Some(rest) = criterion.trim().strip_prefix("From ") else {
            continue;
        };
        let rest = rest.trim();
        if let Some(value) = rest.strip_prefix("contains ") {
            sender.push(SenderCondition::Contains(value.trim().to_string()));
        } else if let Some(value) = rest.strip_prefix("is ") {
            sender.push(SenderCondition::Address(value.trim().to_string()));
        } else {
            // "does not contain", "begins with", …: not a scope.
            sender.push(SenderCondition::Contains(format!("({rest})")));
        }
    }
    let (forward_to, verified) = match action.strip_prefix("Forward to ") {
        Some(rest) => {
            let mut words = rest.split_whitespace();
            let address = words.next()?.to_ascii_lowercase();
            if !address.contains('@') {
                return None;
            }
            let status = words.collect::<Vec<_>>().join(" ");
            let verified = match status.as_str() {
                "(verified)" => Some(true),
                "(verification pending)" => Some(false),
                "" => None,
                _ => return None,
            };
            (Some(address), verified)
        }
        None => (None, None),
    };
    Some(YahooFilterRow {
        filter: ForwardingFilter {
            sender,
            forward_to,
            action: ForwardAction::Redirect,
            enabled: true,
        },
        verified,
    })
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

/// The Yahoo Mail playbook (module documentation).
#[derive(Debug, Clone, Copy, Default)]
pub struct YahooUiPlaybook;

const PROBE: &str = "probe-filter-editor";
const CREATE_FILTER: &str = "create-forward-filter";

impl YahooUiPlaybook {
    /// The playbook.
    pub fn new() -> Self {
        Self
    }

    /// The start page under `target` (the window opens here).
    pub fn start_url(target: &PlaybookTarget) -> String {
        target.url(START_URL, MOCK_START_PATH)
    }

    /// Open More Settings from the start page, following the links a person
    /// follows.
    async fn open_more_settings(cx: &RunContext<'_>) -> Result<(), PlaybookError> {
        cx.goto(&Self::start_url(cx.target())).await?;
        for (link, what) in [
            (YahooUiLocators::settings(), "\"Settings\""),
            (YahooUiLocators::more_settings(), "\"More Settings\""),
        ] {
            if !cx.wait_for(&link, PAGE_WAIT).await? {
                return Err(PlaybookError::Page(format!(
                    "Yahoo Mail shows no {what} link"
                )));
            }
            cx.click(&link)
                .await
                .map_err(|e| page_error(e, &format!("Yahoo Mail shows no single {what} link")))?;
        }
        Ok(())
    }

    async fn open_tab(cx: &RunContext<'_>, link: Locator, what: &str) -> Result<(), PlaybookError> {
        Self::open_more_settings(cx).await?;
        if !cx.wait_for(&link, PAGE_WAIT).await? {
            return Err(PlaybookError::Page(format!(
                "More Settings shows no {what} tab"
            )));
        }
        cx.click(&link)
            .await
            .map_err(|e| page_error(e, &format!("More Settings shows no single {what} tab")))?;
        Ok(())
    }

    /// Mailbox-wide forwarding, from the Mailboxes tab (read only).
    async fn read_mailbox_forwarding(
        cx: &RunContext<'_>,
    ) -> Result<GlobalForwarding, PlaybookError> {
        let inbound = cx.inbound();
        Self::open_tab(cx, YahooUiLocators::mailboxes(), "Mailboxes").await?;
        let Some(region) = at_most_one(
            cx.query(&YahooUiLocators::forwarding_region()).await?,
            "Forwarding section",
        )?
        else {
            // Not offered in this locale or plan: nothing forwards.
            return Ok(GlobalForwarding::Disabled);
        };
        let switch = at_most_one(
            cx.query(&YahooUiLocators::forwarding_switch()).await?,
            "forwarding switch",
        )?;
        let Some(switch) = switch else {
            // The upgrade offer (Mail Plus): forwarding is unavailable.
            let upgrade = cx.query(&YahooUiLocators::upgrade()).await?;
            if mentions(&region.text, inbound)
                || !upgrade.iter().any(|l| l.name.starts_with("Upgrade"))
            {
                return Err(PlaybookError::Page(
                    "the Forwarding section shows neither its switch nor the Mail Plus offer"
                        .to_string(),
                ));
            }
            return Ok(GlobalForwarding::Disabled);
        };
        match switch.checked {
            Some(true) => {
                let to = at_most_one(
                    cx.query(&YahooUiLocators::forwarding_address()).await?,
                    "forwarding address",
                )?
                .and_then(|a| a.value)
                .map(|v| v.trim().to_ascii_lowercase())
                .filter(|v| v.contains('@'))
                .ok_or_else(|| {
                    PlaybookError::Page(
                        "forwarding of all mail is on, but its destination could not be read"
                            .to_string(),
                    )
                })?;
                Ok(GlobalForwarding::Enabled { to })
            }
            Some(false) => Ok(GlobalForwarding::Disabled),
            None => Err(PlaybookError::Page(
                "the forwarding switch reports no state".to_string(),
            )),
        }
    }

    /// The filters and their destinations' verification, from the Filters
    /// tab.
    async fn read_filters(
        cx: &RunContext<'_>,
    ) -> Result<(Vec<ForwardingFilter>, Vec<ForwardingAddress>), PlaybookError> {
        let inbound = cx.inbound();
        Self::open_tab(cx, YahooUiLocators::filters(), "Filters").await?;
        if !cx.wait_for(&YahooUiLocators::add_new_filters(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "the Filters settings did not load".to_string(),
            ));
        }
        let mut filters = Vec::new();
        let mut addresses: Vec<ForwardingAddress> = Vec::new();
        for row in cx.query(&YahooUiLocators::filter_rows()).await? {
            if row.text_truncated {
                return Err(PlaybookError::Page(
                    "a filter is too long to read safely".to_string(),
                ));
            }
            let row_mentions = mentions(&row.text, inbound);
            let Some(parsed) = parse_yahoo_filter_row(&row.text) else {
                if row_mentions {
                    return Err(PlaybookError::Page(
                        "a filter mentions the login address but could not be read".to_string(),
                    ));
                }
                continue;
            };
            let to_inbound = parsed
                .filter
                .forward_to
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case(inbound));
            if row_mentions && !to_inbound {
                return Err(PlaybookError::Page(
                    "a filter mentions the login address but not as where it forwards".to_string(),
                ));
            }
            if let Some(to) = &parsed.filter.forward_to {
                let verified = match parsed.verified {
                    Some(verified) => verified,
                    None if to_inbound => {
                        return Err(PlaybookError::Page(
                            "a filter forwards to the login address but its verification \
                             could not be read"
                                .to_string(),
                        ));
                    }
                    None => false,
                };
                match addresses.iter_mut().find(|a| a.email == *to) {
                    // Confirmed only if every filter shows it verified.
                    Some(existing) => existing.confirmed &= verified,
                    None => addresses.push(ForwardingAddress {
                        email: to.clone(),
                        confirmed: verified,
                    }),
                }
            }
            filters.push(parsed.filter);
        }
        Ok((filters, addresses))
    }

    /// The profile domains that have no filter forwarding to the login
    /// address yet.
    fn missing_domains(state: &ForwardingState, cx: &RunContext<'_>) -> Vec<String> {
        let inbound = cx.inbound();
        cx.sender_domains()
            .iter()
            .filter(|domain| {
                !state.filters_to(inbound).any(|f| {
                    f.sender.iter().any(|s| *s == SenderCondition::Contains(format!("@{domain}")))
                        && f.is_sender_scoped(cx.sender_domains())
                })
            })
            .cloned()
            .collect()
    }

    /// Open the filter editor from the Filters tab.
    async fn open_editor(cx: &RunContext<'_>) -> Result<(), PlaybookError> {
        Self::open_tab(cx, YahooUiLocators::filters(), "Filters").await?;
        cx.click(&YahooUiLocators::add_new_filters())
            .await
            .map_err(|e| page_error(e, "Yahoo Mail offers no single \"Add new filters\""))?;
        if !cx.wait_for(&YahooUiLocators::filter_name(), PAGE_WAIT).await? {
            return Err(PlaybookError::Page(
                "Yahoo Mail did not open the filter editor".to_string(),
            ));
        }
        Ok(())
    }

    /// Read the editor's action controls, then cancel without saving.
    async fn probe_editor(cx: &RunContext<'_>) -> Result<EditorProbe, PlaybookError> {
        Self::open_editor(cx).await?;
        if at_most_one(
            cx.query(&YahooUiLocators::action_group()).await?,
            "action section",
        )?
        .is_none()
        {
            return Err(PlaybookError::Page(
                "the filter editor shows no action section".to_string(),
            ));
        }
        let mut controls = Vec::new();
        for role in ["radio", "checkbox", "option", "textbox", "combobox"] {
            controls.extend(cx.query(&YahooUiLocators::action_controls(role)).await?);
        }
        let probe = EditorProbe::classify(&controls);
        cx.click(&YahooUiLocators::cancel())
            .await
            .map_err(|e| page_error(e, "the filter editor has no single \"Cancel\""))?;
        Ok(probe)
    }
}

#[async_trait::async_trait]
impl Playbook for YahooUiPlaybook {
    fn provider(&self) -> MailProvider {
        MailProvider::YahooMail
    }

    fn uses_browser(&self) -> bool {
        true
    }

    fn steps(&self) -> Vec<StepSpec> {
        vec![
            StepSpec::new(
                PROBE,
                StepKind::Browser,
                "check whether Yahoo's filters can forward by sender (read only)",
            ),
            StepSpec::triggering(
                CREATE_FILTER,
                StepKind::Browser,
                "create a filter that forwards only the provider's login mail",
            ),
            StepSpec::new(
                "await-confirmation",
                StepKind::AwaitConfirmation,
                "take Yahoo's forwarding verification from the login mailbox and confirm it",
            ),
            StepSpec::new(
                "verify-scope",
                StepKind::Verify,
                "verify the filter is sender-scoped and mailbox forwarding does not target the \
                 login address",
            ),
        ]
    }

    async fn observe(&self, cx: &RunContext<'_>) -> Result<ForwardingState, PlaybookError> {
        let global = Self::read_mailbox_forwarding(cx).await?;
        let (filters, addresses) = Self::read_filters(cx).await?;
        Ok(ForwardingState {
            addresses,
            global,
            filters,
        })
    }

    fn satisfied(&self, step: &StepSpec, state: &ForwardingState, cx: &RunContext<'_>) -> bool {
        match step.id {
            PROBE | CREATE_FILTER => Self::missing_domains(state, cx).is_empty(),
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
            PROBE => {
                Self::probe_editor(cx).await?.decide(cx.target())?;
                Ok(Vec::new())
            }
            CREATE_FILTER => {
                let mut applied = Vec::new();
                for domain in Self::missing_domains(state, cx) {
                    let missing = |what: &'static str| move |e| page_error(e, what);
                    Self::open_editor(cx).await?;
                    cx.fill(&YahooUiLocators::filter_name(), YAHOO_FILTER_NAME)
                        .await
                        .map_err(missing("the filter editor has no single \"Filter name\""))?;
                    cx.select(&YahooUiLocators::from_operator(), FROM_CONTAINS)
                        .await
                        .map_err(missing("the filter editor offers no \"From contains\""))?;
                    cx.fill(&YahooUiLocators::from_value(), &format!("@{domain}"))
                        .await
                        .map_err(missing("the filter editor has no \"From\" text"))?;
                    cx.check(&YahooUiLocators::forward_option())
                        .await
                        .map_err(missing("the filter editor offers no \"Forward to\""))?;
                    cx.fill(&YahooUiLocators::forward_address(), cx.inbound())
                        .await
                        .map_err(missing("the filter editor has no forward address"))?;
                    cx.click(&YahooUiLocators::save())
                        .await
                        .map_err(missing("the filter editor has no single \"Save\""))?;
                    applied.push(AppliedChange::SenderFilterCreated);
                }
                Ok(applied)
            }
            other => Err(PlaybookError::Invalid(format!("unknown step {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(role: &str, name: &str, disabled: bool) -> ElementInfo {
        ElementInfo {
            role: role.into(),
            name: name.into(),
            disabled,
            ..ElementInfo::default()
        }
    }

    #[test]
    fn filter_rows_parse_and_the_editor_is_classified() {
        let row = parse_yahoo_filter_row(
            "Agent Harbor login mail If From contains @mail.anthropic.com then Forward to \
             A@Example.org (verified)",
        )
        .unwrap();
        assert_eq!(row.filter.forward_to.as_deref(), Some("a@example.org"));
        assert_eq!(row.verified, Some(true));
        assert_eq!(
            row.filter.sender,
            [SenderCondition::Contains("@mail.anthropic.com".into())]
        );
        let folder =
            parse_yahoo_filter_row("News If Subject contains weekly then Move to folder News")
                .unwrap();
        assert!(folder.filter.forward_to.is_none() && folder.filter.sender.is_empty());
        let begins = parse_yahoo_filter_row(
            "x If From begins with info then Forward to a@example.org (verification pending)",
        )
        .unwrap();
        assert_eq!(begins.verified, Some(false));
        assert!(!begins.filter.is_sender_scoped(&["mail.anthropic.com".to_string()]));
        for broken in [
            "no criteria then Forward to a@example.org",
            "x If From contains a then Forward to nobody",
            "x If From contains a then Forward to a@example.org (maybe)",
        ] {
            assert!(parse_yahoo_filter_row(broken).is_none(), "{broken}");
        }

        assert_eq!(
            EditorProbe::classify(&[control("combobox", "Move to folder", false)]),
            EditorProbe::NoForwardAction
        );
        assert_eq!(
            EditorProbe::classify(&[
                control("radio", "Forward to", false),
                control("combobox", "Forward to address", false)
            ]),
            EditorProbe::ForwardNeedsMailboxForwarding
        );
        assert_eq!(
            EditorProbe::classify(&[
                control("radio", "Forward to", false),
                control("textbox", "Forward to address", false)
            ]),
            EditorProbe::ForwardVerifiesItself
        );
        let production = PlaybookTarget::Production;
        let hermetic = PlaybookTarget::hermetic("http://127.0.0.1:1").unwrap();
        assert!(EditorProbe::ForwardVerifiesItself.decide(&hermetic).is_ok());
        assert_eq!(
            EditorProbe::ForwardVerifiesItself.decide(&production),
            Err(PlaybookError::SenderScopedForwardingUnavailable {
                reason: UnavailableReason::ForwardPathUnconfirmed
            })
        );
    }

    #[test]
    fn locators_are_production_locators() {
        for locator in [
            YahooUiLocators::settings(),
            YahooUiLocators::more_settings(),
            YahooUiLocators::mailboxes(),
            YahooUiLocators::filters(),
            YahooUiLocators::forwarding_region(),
            YahooUiLocators::upgrade(),
            YahooUiLocators::forwarding_switch(),
            YahooUiLocators::forwarding_address(),
            YahooUiLocators::filter_rows(),
            YahooUiLocators::add_new_filters(),
            YahooUiLocators::filter_name(),
            YahooUiLocators::from_operator(),
            YahooUiLocators::from_value(),
            YahooUiLocators::action_controls("radio"),
            YahooUiLocators::forward_option(),
            YahooUiLocators::forward_address(),
            YahooUiLocators::save(),
            YahooUiLocators::cancel(),
        ] {
            assert!(locator.wire().is_ok(), "{locator}");
        }
    }
}
