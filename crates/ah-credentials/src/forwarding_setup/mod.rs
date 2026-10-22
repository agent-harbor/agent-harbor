// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tier-1 forwarding playbooks (`specs/Email-Login-Link-Forwarding.md` § 4
//! "Tier-1 Playbook Contract"; Credential-Automation M23, CM5 part A).
//!
//! A playbook configures, in the account's own mail provider, a forwarding
//! rule that sends **only** the LLM provider's login mail to the account's
//! login mailbox (`{slug}.login-<token>@…`), and proves that it did:
//!
//! * [`runner`] — the typed step model ([`StepKind`]) and [`PlaybookRunner`],
//!   which skips steps whose effect is already present, pauses for human
//!   step-up challenges and resumes the interrupted step, and reports exactly
//!   what it changed when a run fails;
//! * [`step_up`] — step-up detection, the operator prompt and cancellation;
//! * [`target`] — [`WindowMode`] and [`PlaybookTarget`], which make a hidden
//!   window impossible outside hermetic tests;
//! * [`browser`] — the [`SetupBrowser`] action vocabulary (and, for tests,
//!   the hermetic [`browser::FormBrowser`]);
//! * [`session`] — [`ForwardingSetupSession`], which takes the provider's
//!   forwarding-confirmation mail from the login mailbox, and the
//!   [`ConfirmationFollower`];
//! * [`scope`] — the provider-neutral [`ForwardingState`] and the scope gate
//!   [`verify_scope`];
//! * [`gmail`] and [`gmail_api`] — the Consumer Gmail and Google Workspace
//!   playbooks (settings UI and Gmail API);
//! * [`outlook`] and [`graph_api`] — the Outlook / Microsoft 365 playbooks
//!   (Outlook on the web and Microsoft Graph; part B);
//! * [`yahoo`] — the Yahoo Mail playbook, mostly the honest refusal (part B);
//! * [`fastmail`] — the Fastmail playbook (a "Send a copy to" rule per sender
//!   domain; part C);
//! * [`proton`] — the Proton Mail playbook (a forwarding rule with sender
//!   conditions, confirmed by the destination; part C).
//!
//! Nothing here logs the inbound address, a confirmation link or code, or a
//! token.

pub mod agent;
pub mod browser;
pub mod dom;
pub mod fastmail;
pub mod gate;
pub mod gmail;
pub mod gmail_api;
pub mod graph_api;
pub mod html;
pub mod manual;
pub mod outline;
pub mod outlook;
pub mod proton;
pub mod provider;
pub mod runner;
pub mod scope;
pub mod session;
pub mod step_up;
pub mod target;
pub mod yahoo;

pub use browser::{
    BrowserError, ElementInfo, ElementOption, MAX_QUERY_ELEMENTS, PageSnapshot, SetupBrowser,
    VisibilityEvidence, WindowBounds, WindowPlacement,
};
pub use fastmail::{FastmailUiLocators, FastmailUiPlaybook, parse_fastmail_rule};
pub use gmail::{GmailUiLocators, GmailUiPlaybook, parse_gmail_filter_row};
pub use gmail_api::{GmailApi, GmailApiPlaybook, ServiceAccountKey};
pub use graph_api::{
    DeviceCodeGrant, DeviceCodeSignIn, GraphApiPlaybook, GraphRules, GraphToken, MicrosoftAccount,
};
pub use html::Locator;
pub use manual::{ManualRecipe, generic_recipe, manual_recipe};
pub use outline::{ElementRef, FoundText, Outline, OutlineElement, RefAction};
pub use outlook::{OutlookUiLocators, OutlookUiPlaybook, parse_outlook_rule};
pub use proton::{ProtonUiLocators, ProtonUiPlaybook, parse_proton_row};
pub use provider::MailProvider;
pub use runner::{
    AppliedChange, DeliveryProbe, Fallback, Playbook, PlaybookRunner, RunContext, RunnerConfig,
    SetupFailure, SetupReport, SetupRequest, StepKind, StepOutcome, StepRecord, StepSpec,
};
pub use scope::{
    ForwardAction, ForwardingAddress, ForwardingFilter, ForwardingModel, ForwardingState,
    GlobalForwarding, ScopeReport, ScopeViolation, SenderCondition, verify_scope,
};
pub use session::{ConfirmationFollower, ForwardingConfirmation, ForwardingSetupSession};
pub use step_up::{
    ApprovalRequest, OperatorPrompter, OperatorQuestion, SetupCancel, SilentPrompter,
    StepUpDetector, StepUpKind, StepUpPrompt,
};
pub use target::{HermeticEndpoint, PlaybookTarget, WindowMode, enforce_window_policy};
pub use yahoo::{EditorProbe, YahooUiLocators, YahooUiPlaybook, parse_yahoo_filter_row};

use crate::login_mail_channel::LoginMailChannelError;

/// Why sender-scoped forwarding cannot be configured at a provider (part B;
/// the reason of [`PlaybookError::SenderScopedForwardingUnavailable`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableReason {
    /// The filter editor offers folder moves only.
    NoPerSenderForward,
    /// A forward action exists, but only to addresses verified on the
    /// mailbox-wide forwarding page, whose verification turns forwarding of
    /// all mail on (Yahoo).
    VerificationEnablesForwardAll,
    /// A forward action that verifies its own destination exists, but the
    /// live verification has not confirmed those controls for a production
    /// run yet (`YahooUiLocators::FORWARD_PATH_CONFIRMED`).
    ForwardPathUnconfirmed,
    /// Part C: the provider forwards only on a paid plan, and this account's
    /// plan has none (Proton Mail's "Add forwarding rule" is replaced by an
    /// upgrade offer).
    ForwardingNeedsPaidPlan,
}

impl UnavailableReason {
    /// The stable code used in reports.
    pub fn code(self) -> &'static str {
        match self {
            Self::NoPerSenderForward => "no-per-sender-forward",
            Self::VerificationEnablesForwardAll => "verification-enables-forward-all",
            Self::ForwardPathUnconfirmed => "forward-path-unconfirmed",
            Self::ForwardingNeedsPaidPlan => "forwarding-needs-paid-plan",
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Self::NoPerSenderForward => {
                "its filters can move mail to a folder but cannot forward it by sender"
            }
            Self::VerificationEnablesForwardAll => {
                "its filters forward only to an address verified for mailbox-wide forwarding, and \
                 verifying one turns on forwarding of all mail"
            }
            Self::ForwardPathUnconfirmed => {
                "its filter editor offers a forward action that has not been confirmed against \
                 the real provider yet; please report the editor's controls to the Agent Harbor \
                 maintainers"
            }
            Self::ForwardingNeedsPaidPlan => {
                "it forwards mail only on a paid plan, and this account's plan offers an upgrade \
                 instead"
            }
        }
    }
}

impl std::fmt::Display for UnavailableReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.describe(), self.code())
    }
}

/// Why a playbook run failed. No variant carries the inbound address, a
/// confirmation link or code, or a token.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlaybookError {
    /// The target is not usable (a hermetic target that is not loopback, …).
    #[error("invalid playbook target: {0}")]
    InvalidTarget(String),
    /// A hidden window was requested for a real provider.
    #[error(
        "refused to run a forwarding playbook in a hidden window against a real provider; setup \
         runs in a window the operator can see"
    )]
    HiddenWindowRefused,
    /// The browser could not prove that its window is visible (minimized,
    /// too small, or the page reports itself hidden), even after one restore
    /// attempt.
    #[error("the setup window is not visible: {0}")]
    WindowNotVisible(String),
    /// There is no display the operator can see: no `WAYLAND_DISPLAY` /
    /// `DISPLAY`, or only Agent Harbor's own nested compositor.
    #[error("no display the operator can see: {0}")]
    NoVisibleDisplay(String),
    /// The operator closed the setup window (or the browser exited).
    #[error("the setup window was closed")]
    WindowClosed,
    /// The playbook drives a settings UI and no browser was supplied.
    #[error("this playbook drives the provider's settings UI and needs a visible browser")]
    BrowserRequired,
    /// A browser action failed.
    #[error("browser: {0}")]
    Browser(BrowserError),
    /// A step-up challenge appeared (the runner pauses on it; it escapes a
    /// run only if a playbook raises it outside the runner).
    #[error("the provider asked for a step-up ({})", .0.as_str())]
    StepUpDetected(StepUpKind),
    /// The operator did not complete a step-up in time.
    #[error("the step-up challenge during step '{0}' was not completed in time")]
    StepUpTimedOut(&'static str),
    /// One step was interrupted by step-up challenges too often.
    #[error("step '{0}' kept hitting step-up challenges")]
    StepUpLoop(&'static str),
    /// The operator cancelled the run.
    #[error("cancelled by the operator")]
    Cancelled,
    /// The provider has no forwarding-confirmation profile (yet).
    #[error("{0} has no forwarding-confirmation sender profile")]
    NoConfirmationProfile(MailProvider),
    /// A `ForwardingSetupSession` was asked to open with a login profile.
    #[error("{0:?} is not a forwarding-confirmation sender profile")]
    NotAConfirmationProfile(String),
    /// The login mailbox refused or failed.
    #[error("login mailbox: {0}")]
    Mailbox(LoginMailChannelError),
    /// No confirmation mail arrived in time.
    #[error("the provider's forwarding-confirmation mail did not arrive in time")]
    ConfirmationTimedOut,
    /// The confirmation was followed but the provider does not show the
    /// address as confirmed.
    #[error("the provider did not accept the forwarding confirmation")]
    ConfirmationNotAccepted,
    /// The confirmation link is not on the provider's confirmation origins.
    #[error("the confirmation link is not on the provider's confirmation origins; not opened")]
    UntrustedConfirmationLink,
    /// Following the confirmation failed.
    #[error("forwarding confirmation: {0}")]
    Confirmation(String),
    /// A confirmation is awaited but none was requested in this run.
    #[error("no forwarding confirmation was requested in this run")]
    ConfirmationNotRequested,
    /// A provider API call failed.
    #[error("provider API: {0}")]
    Api(String),
    /// A page did not have the expected shape (the UI drifted).
    #[error("unexpected page: {0}")]
    Page(String),
    /// The scope gate failed.
    #[error("scope verification failed: {}", violation_list(.0))]
    ScopeViolations(Vec<ScopeViolation>),
    /// The request is invalid (no sender domain, …).
    #[error("invalid setup request: {0}")]
    Invalid(String),
    /// The provider's playbook is not implemented yet.
    #[error("the playbook for {0} is not implemented yet")]
    NotImplemented(MailProvider),
    /// Part B: the provider cannot forward only the login mail from this
    /// account; nothing was changed there, and the report offers the
    /// fallbacks.
    #[error(
        "sender-scoped forwarding is not available for this mailbox: {reason}; nothing was \
         changed at the provider"
    )]
    SenderScopedForwardingUnavailable {
        /// Why.
        reason: UnavailableReason,
    },
    /// Part B: the Microsoft Graph device-code sign-in failed (declined,
    /// expired, or refused by Microsoft's token endpoint).
    #[error("Microsoft Graph sign-in failed: {0}")]
    GraphSignIn(String),
}

fn violation_list(violations: &[ScopeViolation]) -> String {
    violations.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
}

impl PlaybookError {
    /// The stable code used in reports and the CLI's JSON.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidTarget(_) => "invalid-target",
            Self::HiddenWindowRefused => "hidden-window-refused",
            Self::BrowserRequired => "browser-required",
            Self::WindowNotVisible(_) => "window-not-visible",
            Self::NoVisibleDisplay(_) => "no-visible-display",
            Self::WindowClosed => "window-closed",
            Self::Browser(_) => "browser",
            Self::StepUpDetected(_) => "step-up-detected",
            Self::StepUpTimedOut(_) => "step-up-timed-out",
            Self::StepUpLoop(_) => "step-up-loop",
            Self::Cancelled => "cancelled",
            Self::NoConfirmationProfile(_) => "no-confirmation-profile",
            Self::NotAConfirmationProfile(_) => "not-a-confirmation-profile",
            Self::Mailbox(_) => "login-mailbox",
            Self::ConfirmationTimedOut => "confirmation-timed-out",
            Self::ConfirmationNotAccepted => "confirmation-not-accepted",
            Self::UntrustedConfirmationLink => "untrusted-confirmation-link",
            Self::Confirmation(_) => "confirmation",
            Self::ConfirmationNotRequested => "confirmation-not-requested",
            Self::Api(_) => "provider-api",
            Self::Page(_) => "unexpected-page",
            Self::ScopeViolations(_) => "scope-violation",
            Self::Invalid(_) => "invalid-request",
            Self::NotImplemented(_) => "not-implemented",
            Self::SenderScopedForwardingUnavailable { .. } => {
                "sender-scoped-forwarding-unavailable"
            }
            Self::GraphSignIn(_) => "graph-sign-in-failed",
        }
    }
}

impl From<BrowserError> for PlaybookError {
    /// A closed window ends the run like a cancellation, with its own code;
    /// every other browser failure is reported as one.
    fn from(error: BrowserError) -> Self {
        match error {
            BrowserError::WindowClosed => Self::WindowClosed,
            // A list longer than a query may report is not read in part: the
            // reader fails closed.
            BrowserError::TooMany(what) => Self::Page(format!(
                "more than {MAX_QUERY_ELEMENTS} elements match {what}; refusing to read part of \
                 the list"
            )),
            other => Self::Browser(other),
        }
    }
}
