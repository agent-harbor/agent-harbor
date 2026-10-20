// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Gmail settings-UI playbook, for Consumer Gmail and for Google
//! Workspace without domain-wide delegation
//! (`specs/Email-Login-Link-Forwarding.md` § 4, "Provider playbooks").
//!
//! Steps:
//!
//! 1. `pre-change-step-up-checkpoint` — Google often re-authenticates before
//!    settings changes;
//! 2. `register-forwarding-address` — "Forwarding and POP/IMAP"
//!    (`#settings/fwdandpop`): "Add a forwarding address", the inbound
//!    address, "Next", "Proceed" (or "Re-send email" when the address is
//!    already listed and still pending); Gmail then mails the confirmation;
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
//! The locators ([`GmailUiLocators`]) follow the labels of Gmail's settings
//! pages; the hermetic mock (`ah-cred-test-server::webmail`) renders the same
//! labels. Gmail's settings are a single-page app routed by URL fragment, so
//! the mock, which renders without JavaScript, serves each settings tab at a
//! path instead (`/gmail/settings/fwdandpop`). The M23 interactive live
//! verification confirms the labels against the real pages.
//!
//! [`GmailUiPlaybook::observe`] reads the forwarding state from the mock's
//! `data-forwarding-address`, `data-verification` and `data-filter-*`
//! attributes. Gmail's real markup carries no such attributes: reading the
//! real settings pages is part of the production visible-window backend,
//! which is not implemented yet (spec § 4 status note). Until then this
//! playbook runs only against the hermetic mock.

use super::PlaybookError;
use super::browser::BrowserError;
use super::html::{self, Locator};
use super::provider::MailProvider;
use super::runner::{AppliedChange, Playbook, RunContext, StepKind, StepSpec};
use super::scope::{
    ForwardingAddress, ForwardingFilter, ForwardingState, GlobalForwarding, sender_criterion,
};

/// The production settings URLs.
const FWDANDPOP_URL: &str = "https://mail.google.com/mail/u/0/#settings/fwdandpop";
const FILTERS_URL: &str = "https://mail.google.com/mail/u/0/#settings/filters";

/// The locators of the Gmail settings pages the playbook uses.
pub struct GmailUiLocators;

impl GmailUiLocators {
    /// The "Forwarding" region of the Forwarding and POP/IMAP tab.
    pub fn forwarding_region() -> Locator {
        Locator::aria("Forwarding")
    }
    /// "Add a forwarding address".
    pub fn add_address() -> Locator {
        Locator::aria("Add a forwarding address")
    }
    /// The address input of the add dialog.
    pub fn address_input() -> Locator {
        Locator::aria("Forwarding email address")
    }
    /// "Next" in the add dialog.
    pub fn next() -> Locator {
        Locator::aria("Next")
    }
    /// "Proceed" in the confirmation dialog.
    pub fn proceed() -> Locator {
        Locator::aria("Proceed")
    }
    /// "Re-send email" next to the pending address `email`.
    pub fn resend(email: &str) -> Locator {
        Locator::attr("button", "aria-label", "Re-send email").and("value", email)
    }
    /// The "Disable forwarding" radio button.
    pub fn disable_forwarding() -> Locator {
        Locator::attr("input", "name", "sx_em").and("value", "0")
    }
    /// "Save Changes".
    pub fn save_changes() -> Locator {
        Locator::aria("Save Changes")
    }
    /// The "Filters" region of the Filters and Blocked Addresses tab.
    pub fn filters_region() -> Locator {
        Locator::aria("Filters")
    }
    /// "Create a new filter".
    pub fn create_new_filter() -> Locator {
        Locator::aria("Create a new filter")
    }
    /// The filter's "From" criterion.
    pub fn from_criterion() -> Locator {
        Locator::aria("From")
    }
    /// "Create filter" (both on the criteria and the actions page).
    pub fn create_filter() -> Locator {
        Locator::aria("Create filter")
    }
    /// The "Forward it to" action checkbox.
    pub fn forward_it_to() -> Locator {
        Locator::aria("Forward it to")
    }
    /// The forwarding destination of the "Forward it to" action.
    pub fn forward_it_to_address() -> Locator {
        Locator::aria("Forward it to address")
    }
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

    fn fwdandpop_url(cx: &RunContext<'_>) -> String {
        cx.target().url(FWDANDPOP_URL, "/gmail/settings/fwdandpop")
    }

    fn filters_url(cx: &RunContext<'_>) -> String {
        cx.target().url(FILTERS_URL, "/gmail/settings/filters")
    }

    async fn open_fwdandpop(cx: &RunContext<'_>) -> Result<super::PageSnapshot, PlaybookError> {
        let page = cx.goto(&Self::fwdandpop_url(cx)).await?;
        if !page.has(&GmailUiLocators::forwarding_region()) {
            return Err(PlaybookError::Page(
                "the Forwarding and POP/IMAP settings did not load".to_string(),
            ));
        }
        Ok(page)
    }

    async fn open_filters(cx: &RunContext<'_>) -> Result<super::PageSnapshot, PlaybookError> {
        let page = cx.goto(&Self::filters_url(cx)).await?;
        if !page.has(&GmailUiLocators::filters_region()) {
            return Err(PlaybookError::Page(
                "the Filters and Blocked Addresses settings did not load".to_string(),
            ));
        }
        Ok(page)
    }
}

const REGISTER: &str = "register-forwarding-address";
const KEEP_GLOBAL_OFF: &str = "keep-global-forwarding-disabled";
const CREATE_FILTER: &str = "create-sender-filter";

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
        let page = Self::open_fwdandpop(cx).await?;
        let addresses = html::with_attr(&page.html, "li", "data-forwarding-address")
            .into_iter()
            .filter_map(|e| {
                let email = e.attr("data-forwarding-address")?.trim().to_ascii_lowercase();
                let confirmed = e.attr("data-verification") == Some("accepted");
                Some(ForwardingAddress { email, confirmed })
            })
            .collect();
        let forward_all = page
            .find(&Locator::attr("input", "name", "sx_em"))
            .into_iter()
            .any(|radio| radio.has_attr("checked") && radio.attr("value") == Some("1"));
        let global = if forward_all {
            let to = page
                .find(&Locator::attr("select", "name", "sx_fwd"))
                .first()
                .and_then(|select| html::selected_option(&page.html, select))
                .map(|value| value.to_ascii_lowercase())
                .unwrap_or_default();
            GlobalForwarding::Enabled { to }
        } else {
            GlobalForwarding::Disabled
        };

        let page = Self::open_filters(cx).await?;
        let filters = html::with_attr(&page.html, "li", "data-filter-id")
            .into_iter()
            .map(|e| ForwardingFilter {
                from: e.attr("data-filter-from").filter(|v| !v.is_empty()).map(str::to_string),
                forward_to: e
                    .attr("data-filter-forward")
                    .filter(|v| !v.is_empty())
                    .map(str::to_ascii_lowercase),
            })
            .collect();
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
                    // The locator's CSS names the inbound address, so a
                    // locator error is replaced by one that does not.
                    cx.click(&GmailUiLocators::resend(inbound)).await.map_err(|e| match e {
                        PlaybookError::Browser(
                            BrowserError::NotFound(_) | BrowserError::WrongElement(_),
                        ) => PlaybookError::Page(
                            "Gmail offers no \"Re-send email\" for the pending login address"
                                .to_string(),
                        ),
                        other => other,
                    })?;
                    return Ok(Vec::new());
                }
                cx.click(&GmailUiLocators::add_address()).await?;
                cx.fill(&GmailUiLocators::address_input(), inbound).await?;
                let page = cx.click(&GmailUiLocators::next()).await?;
                if !page.has(&GmailUiLocators::proceed()) {
                    return Err(PlaybookError::Page(
                        "Gmail did not ask to proceed with the forwarding address".to_string(),
                    ));
                }
                cx.click(&GmailUiLocators::proceed()).await?;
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
                cx.fill(
                    &GmailUiLocators::from_criterion(),
                    &sender_criterion(cx.sender_domains()),
                )
                .await?;
                let page = cx.click(&GmailUiLocators::create_filter()).await?;
                if !page.has(&GmailUiLocators::forward_it_to()) {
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
