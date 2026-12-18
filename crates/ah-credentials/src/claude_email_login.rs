// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live Claude email-login driver (`specs/Email-Login-Link-Forwarding.md`
//! § "Claude Email-Login Driver (CM5)"; Credential-Automation M23 / CM5).
//!
//! When the Claude browser session of an account's Agent Browser Profile has
//! expired, [`drive_claude_email_login`] signs it in again through Claude's
//! passwordless email sign-in, with no human input unless the provider shows
//! a human check:
//!
//! 1. it proves the window policy of § 4 (a visible window for a real site;
//!    the hidden [`crate::forwarding_setup::browser::FormBrowser`] only for a
//!    loopback mock) and stops early when the profile is already signed in;
//! 2. it opens a pending login on the account's email channel
//!    ([`LoginMailChannel`]: the login mailbox, or the IMAP-read inbox)
//!    **before** it asks Claude for the sign-in mail, so the mail correlates;
//! 3. it requests the mail on the sign-in page ([`request_sign_in_mail`]);
//! 4. it takes the mail from the channel until the login's window ends,
//!    retrying a transient channel failure and, when no mail came, asking for
//!    a new one (one resend by default);
//! 5. it completes the sign-in in the **same** browser: it opens the link
//!    (only on the site's own origin), or enters the 6-digit code on the
//!    requesting page — directly when the mail carries a code only, or after
//!    the link answered that it was opened in another browser context;
//! 6. it confirms the signed-in state on the site's signed-in page.
//!
//! The session the provider sets stays in the browser's own cookie store (the
//! profile); nothing here reads a cookie, the page markup or storage
//! ([`SetupBrowser`] cannot). Nothing here logs or returns the account's
//! address, the login address, the link or the code: errors carry a code and
//! the step, the report metadata only, and the link and code are wiped after
//! use.
//!
//! [`DriverProbeTrigger`] lets the Tier-2 gate's positive delivery probe have
//! the driver request the sign-in mail (`--probe-trigger driver`, operator
//! decision 3 of § 5): it answers the gate's "request a sign-in mail"
//! question by running step 3 only.

use std::time::Duration;

use chrono::Utc;
use reqwest::Url;
use serde::Serialize;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::forwarding_setup::step_up::{ChallengeProbe, PauseContext, pause_for_step_up};
use crate::forwarding_setup::{
    ApprovalRequest, BrowserError, Locator, OperatorPrompter, OperatorQuestion, PageSnapshot,
    PlaybookError, PlaybookTarget, SetupBrowser, SetupCancel, StepUpDetector, StepUpKind,
    StepUpPrompt, WindowMode, enforce_window_policy,
};
use crate::login_mail_channel::{LoginMailChannel, LoginMailChannelError};

/// The production sign-in origin.
pub const CLAUDE_PRODUCTION_ORIGIN: &str = "https://claude.ai";
/// The sender profile of Claude's sign-in mail (`mail.anthropic.com`).
pub const CLAUDE_SENDER_PROFILE: &str = "claude";
/// The sign-in page's path.
pub const SIGN_IN_PATH: &str = "/login";
/// The query of the sign-in page that asks a signed-in browser to sign in
/// again: where `claude.ai/oauth/authorize` sends a profile whose session it
/// will not accept for consent (`/login?reauth=1&from=logout&returnTo=…`,
/// sampled 2026-12-09), and which offers "Continue with email".
pub const REAUTH_QUERY: &str = "reauth=1";
/// The signed-in page's path (where the confirmation probe goes).
pub const SIGNED_IN_PATH: &str = "/new";
/// Paths only a signed-in browser reaches (a signed-out visit is redirected
/// to [`SIGN_IN_PATH`]); the URL fallback of the Electron Claude adapter's
/// `verifyLogin` uses the same list.
pub const SIGNED_IN_PATHS: &[&str] = &["/new", "/chat/", "/project/", "/settings"];
/// The most sign-in-mail requests one run makes (the first and the resends).
pub const MAX_ATTEMPTS: u32 = 3;

/// The labels the driver reads Claude's sign-in pages by: roles, accessible
/// names and heading text only, as the Tier-1 playbooks read web-mail
/// (`specs/Email-Login-Link-Forwarding.md` § 4, "Reading the settings
/// pages"). **Provisional** until the live verification samples claude.ai:
/// every reader fails closed (`sign-in-page-unexpected`) rather than guess,
/// so a label that changed is reported, never worked around.
pub struct ClaudeSignInLocators;

impl ClaudeSignInLocators {
    /// The heading of the provider's "use this code on the other page"
    /// answer to a link opened in another browser context.
    pub const CROSS_CONTEXT_MARKER: &'static str = "Use this code to sign in";
    /// The heading of the page claude.ai answers every magic link with
    /// (sampled live 2026-12-10, m1-mini, `flows/claude-full-login.md` § 5):
    /// the code, "Copy code" and "Sign in here instead".
    pub const VERIFICATION_CODE_MARKER: &'static str = "Use verification code to continue";
    /// The control of that page that signs the opening browser in.
    pub const SIGN_IN_HERE: &'static str = "Sign in here instead";
    /// The heading of the page that asks for the code (after the request).
    pub const CHECK_EMAIL_MARKER: &'static str = "Check your email";
    /// The heading of a rejected code.
    pub const CODE_REJECTED_MARKER: &'static str = "That code didn't work";
    /// The heading of an expired or used link.
    pub const LINK_EXPIRED_MARKER: &'static str = "This link has expired";
    /// Headings of the provider's human checks (Cloudflare's interstitial).
    /// The driver never solves one: the operator does, in the window.
    pub const HUMAN_CHECK_MARKERS: &'static [&'static str] = &[
        "Verify you are human",
        "Just a moment",
        "Checking your browser",
    ];

    /// The email field of the sign-in page.
    pub fn email_field() -> Locator {
        Locator::label("Email")
    }

    /// The button that asks for the sign-in mail.
    pub fn continue_button() -> Locator {
        Locator::role("button", "Continue with email")
    }

    /// The verification-code field of the requesting page.
    pub fn code_field() -> Locator {
        Locator::label("Verification code")
    }

    /// The button of the code page that starts over with the address (a
    /// resend).
    pub fn restart_button() -> Locator {
        Locator::role("button", "Use a different email")
    }

    /// "Sign in here instead" on the link's code page: a button, or a link
    /// (the live page was read by its text only).
    pub fn sign_in_here_controls() -> [Locator; 2] {
        [
            Locator::role("button", Self::SIGN_IN_HERE),
            Locator::role("link", Self::SIGN_IN_HERE),
        ]
    }

    /// The button that submits the code.
    pub fn verify_button() -> Locator {
        Locator::role("button", "Verify")
    }

    /// The step-up detectors (human checks).
    pub fn step_up_detectors() -> Vec<StepUpDetector> {
        Self::HUMAN_CHECK_MARKERS
            .iter()
            .map(|marker| StepUpDetector::marker(marker, StepUpKind::Unknown))
            .collect()
    }
}

/// Where the driver signs in: claude.ai (or an operator-configured https
/// origin), or a loopback mock in hermetic tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSignInSite {
    target: PlaybookTarget,
    origin: String,
}

impl ClaudeSignInSite {
    /// The production site, `https://claude.ai`.
    pub fn production() -> Self {
        Self {
            target: PlaybookTarget::Production,
            origin: CLAUDE_PRODUCTION_ORIGIN.to_string(),
        }
    }

    /// An operator-configured production origin (`--sign-in-url`): an
    /// `https` URL whose origin becomes the only one the driver loads and
    /// accepts links on. A loopback URL is refused here: a hermetic mock is
    /// [`Self::hermetic`], which only tests construct.
    pub fn with_origin(url: &str) -> Result<Self, ClaudeLoginError> {
        let parsed = Url::parse(url)
            .map_err(|e| ClaudeLoginError::Invalid(format!("the sign-in URL is invalid: {e}")))?;
        if parsed.scheme() != "https" || parsed.host_str().is_none() {
            return Err(ClaudeLoginError::Invalid(
                "the sign-in URL must be an https URL".to_string(),
            ));
        }
        if crate::forwarding_setup::target::is_loopback_url(&parsed) {
            return Err(ClaudeLoginError::Invalid(
                "a loopback sign-in URL is a test mock, not a production site".to_string(),
            ));
        }
        Ok(Self {
            target: PlaybookTarget::Production,
            origin: parsed.origin().ascii_serialization(),
        })
    }

    /// A hermetic mock at `base` (loopback only).
    pub fn hermetic(base: &str) -> Result<Self, ClaudeLoginError> {
        let target =
            PlaybookTarget::hermetic(base).map_err(|e| ClaudeLoginError::Invalid(e.to_string()))?;
        let origin = match &target {
            PlaybookTarget::Hermetic(endpoint) => endpoint.origin(),
            PlaybookTarget::Production => unreachable!("hermetic() builds a hermetic target"),
        };
        Ok(Self { target, origin })
    }

    /// The target (production or hermetic: the window rule).
    pub fn target(&self) -> &PlaybookTarget {
        &self.target
    }

    /// The one origin the driver loads and accepts links on.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The sign-in page.
    pub fn sign_in_url(&self) -> String {
        format!("{}{SIGN_IN_PATH}", self.origin)
    }

    /// The sign-in page that re-authenticates a signed-in browser
    /// ([`REAUTH_QUERY`]).
    pub fn reauth_url(&self) -> String {
        format!("{}{SIGN_IN_PATH}?{REAUTH_QUERY}", self.origin)
    }

    /// The signed-in page.
    pub fn signed_in_url(&self) -> String {
        format!("{}{SIGNED_IN_PATH}", self.origin)
    }

    /// Whether `url` is on the site's origin (`https` for production) and
    /// carries no userinfo. The comparison is on the parsed, serialized
    /// origin (<https://url.spec.whatwg.org/#origin>): a lookalike host
    /// (`claude.ai.example.test`), a host behind userinfo
    /// (`https://claude.ai@elsewhere/`), an IDN homograph (serialized as
    /// `xn--…`) and another port are all other origins. Userinfo on the
    /// site's own host is refused too: Claude's links carry none.
    pub fn allows(&self, url: &str) -> bool {
        let Ok(parsed) = Url::parse(url) else {
            return false;
        };
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return false;
        }
        let same_origin = parsed.origin().ascii_serialization() == self.origin;
        match self.target {
            PlaybookTarget::Production => same_origin && parsed.scheme() == "https",
            PlaybookTarget::Hermetic(_) => same_origin,
        }
    }

    /// Whether `page` is the site's signed-in state: on the origin, not the
    /// sign-in page, on a signed-in path.
    fn is_signed_in_page(&self, page: &PageSnapshot) -> bool {
        let Ok(url) = Url::parse(&page.url) else {
            return false;
        };
        self.allows(&page.url)
            && !url.path().starts_with(SIGN_IN_PATH)
            && SIGNED_IN_PATHS.iter().any(|p| url.path().starts_with(p))
    }
}

/// What a run is asked to do.
#[derive(Clone)]
pub struct ClaudeLoginOptions {
    /// The credential account (registry name; reported, never secret).
    pub account: String,
    /// The address Claude mails (secret-ish: never logged or reported).
    pub account_email: Zeroizing<String>,
    /// The sender profile the pending login is opened with.
    pub sender_profile: String,
    /// Each pending login's window (the channel's default when `None`).
    pub window: Option<Duration>,
    /// How long to wait between takes.
    pub poll_interval: Duration,
    /// How many sign-in mails one run may request (1 to [`MAX_ATTEMPTS`]).
    pub attempts: u32,
    /// How long to wait for the operator at a human check; `None` is
    /// unattended: a human check ends the run with `step-up-required`.
    pub step_up_timeout: Option<Duration>,
    /// How often a step-up wait re-reads the page.
    pub step_up_poll: Duration,
    /// Request the sign-in mail even when the profile looks signed in, on
    /// the re-authentication page ([`ClaudeSignInSite::reauth_url`]): the
    /// consent page asked this profile to sign in again
    /// (`FullLoginError::ReauthRequired`), so its signed-in home proves
    /// nothing.
    pub force_sign_in: bool,
}

impl std::fmt::Debug for ClaudeLoginOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeLoginOptions")
            .field("account", &self.account)
            .field("sender_profile", &self.sender_profile)
            .field("window", &self.window)
            .field("attempts", &self.attempts)
            .field("step_up_timeout", &self.step_up_timeout)
            .field("force_sign_in", &self.force_sign_in)
            .finish_non_exhaustive()
    }
}

impl ClaudeLoginOptions {
    /// The defaults for `account` mailed at `account_email`: the `claude`
    /// profile, the channel's window, a take every 2 seconds, two requests
    /// (one resend), unattended.
    pub fn new(account: impl Into<String>, account_email: impl Into<String>) -> Self {
        Self {
            account: account.into(),
            account_email: Zeroizing::new(account_email.into()),
            sender_profile: CLAUDE_SENDER_PROFILE.to_string(),
            window: None,
            poll_interval: Duration::from_secs(2),
            attempts: 2,
            step_up_timeout: None,
            step_up_poll: Duration::from_secs(1),
            force_sign_in: false,
        }
    }

    fn validate(&self) -> Result<(), ClaudeLoginError> {
        if !(1..=MAX_ATTEMPTS).contains(&self.attempts) {
            return Err(ClaudeLoginError::Invalid(format!(
                "attempts must be between 1 and {MAX_ATTEMPTS}"
            )));
        }
        let email = self.account_email.trim();
        let valid = email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && domain.contains('.') && !email.contains(char::is_whitespace)
        });
        if !valid {
            // The value itself is not repeated.
            return Err(ClaudeLoginError::Invalid(
                "the account's sign-in address is not an email address".to_string(),
            ));
        }
        Ok(())
    }
}

/// How the sign-in was completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CompletionShape {
    /// The magic link, opened in the requesting browser.
    Link,
    /// The code, entered on the requesting page.
    Code,
    /// The link answered that it was opened in another context; the code was
    /// then entered on the requesting page.
    LinkThenCode,
    /// The link answered with its code page, and its "Sign in here instead"
    /// signed this browser in (claude.ai's live shape).
    LinkThenSignInHere,
}

/// What a run ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoginOutcome {
    /// The profile was signed in by this run.
    SignedIn,
    /// The profile was already signed in; nothing was requested.
    AlreadySignedIn,
}

/// The run's report: metadata only (no address, link, code or cookie).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeLoginReport {
    /// The account.
    pub account: String,
    /// The outcome.
    pub outcome: LoginOutcome,
    /// How it was completed (`None` when already signed in).
    pub shape: Option<CompletionShape>,
    /// The consumed pending login.
    pub nonce: Option<Uuid>,
    /// The authenticated sender domain of the consumed mail.
    pub sender_domain: Option<String>,
    /// Sign-in mails requested.
    pub attempts: u32,
    /// The human checks the operator completed (kinds).
    pub step_ups: Vec<String>,
    /// The signed-in page's path the confirmation read.
    pub signed_in_path: String,
}

/// Why a run failed. The text never carries the account's address, the
/// login address, the link or the code.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClaudeLoginError {
    /// The options or the site are invalid.
    #[error("invalid request: {0}")]
    Invalid(String),
    /// A hidden window was offered for a real site.
    #[error("a hidden window is refused for a real sign-in site")]
    HiddenWindowRefused,
    /// The window is not visible.
    #[error("the sign-in window is not visible: {0}")]
    WindowNotVisible(String),
    /// The operator closed the window.
    #[error("the sign-in window was closed")]
    WindowClosed,
    /// Cancelled.
    #[error("cancelled")]
    Cancelled,
    /// A page did not look as the driver expects (a label changed, or an
    /// unexpected page): it does not guess.
    #[error("unexpected page during {step}: {detail}")]
    SignInPageUnexpected {
        /// The step.
        step: &'static str,
        /// What was missing (labels and paths only).
        detail: String,
    },
    /// A human check appeared and the run is unattended.
    #[error("Claude shows a human check during {0}; an operator must complete it in the window")]
    StepUpRequired(&'static str),
    /// The operator did not complete a human check in time.
    #[error("the human check during {0} was not completed in time")]
    StepUpTimedOut(&'static str),
    /// No login mail arrived in any attempt's window.
    #[error("no sign-in mail arrived after {attempts} request(s)")]
    NoLoginMail {
        /// Requests made.
        attempts: u32,
    },
    /// The pending login was consumed, closed, superseded by a newer login
    /// of the same mailbox, or expired at the server.
    #[error("the pending login is gone ({0}); a newer login of this mailbox may own it")]
    PendingLoginGone(String),
    /// The account has no login mailbox on the server.
    #[error("no login mailbox is set up for this account on the server")]
    NoLoginMailbox,
    /// The channel refused to open a login (a pending-verification channel,
    /// an unknown profile, …).
    #[error("the email channel refused the login: {0}")]
    ChannelRefused(String),
    /// The channel stayed unavailable until the window ended.
    #[error("the email channel is unavailable: {0}")]
    MailboxUnavailable(String),
    /// The mail's link is not on the site's origin; it was not loaded.
    #[error("the sign-in mail's link is not on {0}; it was not opened")]
    LinkOffOrigin(String),
    /// The mail's link was on the site's origin but led (redirected) off it;
    /// nothing was read from or entered on that page.
    #[error("the sign-in mail's link led off {0}; nothing was entered there")]
    LinkLeftOrigin(String),
    /// The link was expired or already used.
    #[error("the sign-in link was rejected by the provider")]
    LinkRejected,
    /// The provider wants a code and none is available (the mail carried a
    /// link only and the page showed none).
    #[error("the provider asks for a verification code and none is available")]
    CodeUnavailable,
    /// The provider rejected the code.
    #[error("the provider rejected the verification code")]
    CodeRejected,
    /// The confirmation found the profile signed out.
    #[error("the sign-in did not produce a signed-in session ({0})")]
    NotSignedIn(String),
    /// A browser action failed.
    #[error("browser, during {step}: {detail}")]
    Browser {
        /// The step.
        step: &'static str,
        /// The browser's message (redacted for the link step).
        detail: String,
    },
}

impl ClaudeLoginError {
    /// The stable failure code (`specs/Email-Login-Link-Forwarding.md`
    /// § "Claude Email-Login Driver (CM5)", "Failure codes").
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid-request",
            Self::HiddenWindowRefused => "hidden-window-refused",
            Self::WindowNotVisible(_) => "window-not-visible",
            Self::WindowClosed => "window-closed",
            Self::Cancelled => "cancelled",
            Self::SignInPageUnexpected { .. } => "sign-in-page-unexpected",
            Self::StepUpRequired(_) => "step-up-required",
            Self::StepUpTimedOut(_) => "step-up-timed-out",
            Self::NoLoginMail { .. } => "no-login-mail",
            Self::PendingLoginGone(_) => "pending-login-gone",
            Self::NoLoginMailbox => "no-login-mailbox",
            Self::ChannelRefused(_) => "channel-refused",
            Self::MailboxUnavailable(_) => "mailbox-unavailable",
            Self::LinkOffOrigin(_) | Self::LinkLeftOrigin(_) => "link-off-origin",
            Self::LinkRejected => "link-rejected",
            Self::CodeUnavailable => "code-unavailable",
            Self::CodeRejected => "code-rejected",
            Self::NotSignedIn(_) => "not-signed-in",
            Self::Browser { .. } => "browser-failed",
        }
    }

    fn from_playbook(error: PlaybookError, step: &'static str) -> Self {
        match error {
            PlaybookError::HiddenWindowRefused => Self::HiddenWindowRefused,
            PlaybookError::WindowNotVisible(why) => Self::WindowNotVisible(why),
            PlaybookError::WindowClosed => Self::WindowClosed,
            PlaybookError::Cancelled => Self::Cancelled,
            PlaybookError::StepUpTimedOut(_) => Self::StepUpTimedOut(step),
            PlaybookError::Browser(error) => Self::browser(step, error),
            other => Self::Browser {
                step,
                detail: other.to_string(),
            },
        }
    }

    fn browser(step: &'static str, error: BrowserError) -> Self {
        match error {
            BrowserError::WindowClosed => Self::WindowClosed,
            other => Self::Browser {
                step,
                detail: other.to_string(),
            },
        }
    }
}

/// Recognizes the human-check page for [`pause_for_step_up`].
struct HumanCheckProbe<'a> {
    browser: &'a dyn SetupBrowser,
    site: &'a ClaudeSignInSite,
    detectors: Vec<StepUpDetector>,
}

impl HumanCheckProbe<'_> {
    fn detect(&self, page: &PageSnapshot) -> Option<StepUpKind> {
        self.detectors.iter().find_map(|d| d.detect(page, &self.site.target))
    }
}

#[async_trait::async_trait]
impl ChallengeProbe for HumanCheckProbe<'_> {
    async fn challenged(&self) -> Result<Option<StepUpKind>, PlaybookError> {
        let page = self.browser.snapshot().await.map_err(PlaybookError::Browser)?;
        Ok(self.detect(&page))
    }
}

/// The browser, the operator and the site of one run.
struct Session<'a> {
    browser: &'a dyn SetupBrowser,
    prompter: &'a dyn OperatorPrompter,
    cancel: &'a SetupCancel,
    site: &'a ClaudeSignInSite,
    step_up_timeout: Option<Duration>,
    step_up_poll: Duration,
    step_ups: Vec<String>,
}

/// How long a reader waits for an element of a page that has loaded.
const ELEMENT_WAIT: Duration = Duration::from_secs(5);
/// How long the confirmation waits for the sign-in field to (not) appear.
const SIGNED_OUT_WAIT: Duration = Duration::from_millis(500);
/// How often one run may meet a human check before giving up on a step.
const MAX_STEP_UPS_PER_STEP: u32 = 3;

impl Session<'_> {
    fn check_cancel(&self) -> Result<(), ClaudeLoginError> {
        if self.cancel.is_cancelled() {
            return Err(ClaudeLoginError::Cancelled);
        }
        Ok(())
    }

    /// The window rule of § 4, before the first page.
    async fn enforce_window(&self) -> Result<(), ClaudeLoginError> {
        let mode = self.browser.window_mode();
        let evidence = if mode == WindowMode::Hidden {
            None
        } else {
            Some(
                self.browser
                    .verify_visible()
                    .await
                    .map_err(|e| ClaudeLoginError::browser("window", e))?,
            )
        };
        enforce_window_policy(mode, evidence.as_ref(), &self.site.target)
            .map_err(|e| ClaudeLoginError::from_playbook(e, "window"))
    }

    /// If `page` is a human check: wait for the operator (or fail when
    /// unattended). `Ok(true)` when a check was cleared (the caller re-runs
    /// its step), `Ok(false)` when the page is no check.
    async fn clear_human_check(
        &mut self,
        page: &PageSnapshot,
        step: &'static str,
    ) -> Result<bool, ClaudeLoginError> {
        let probe = HumanCheckProbe {
            browser: self.browser,
            site: self.site,
            detectors: ClaudeSignInLocators::step_up_detectors(),
        };
        let Some(kind) = probe.detect(page) else {
            return Ok(false);
        };
        let Some(timeout) = self.step_up_timeout else {
            return Err(ClaudeLoginError::StepUpRequired(step));
        };
        let mut prompt = StepUpPrompt::for_site("Claude", kind, step);
        prompt.instructions = "Claude is showing a human check in the sign-in window. Complete \
                               it there yourself (Agent Harbor never solves or clicks a CAPTCHA); \
                               the sign-in continues by itself when it clears."
            .to_string();
        let cx = PauseContext {
            browser: self.browser,
            prompter: self.prompter,
            cancel: self.cancel,
            target: &self.site.target,
            timeout,
            poll: self.step_up_poll,
        };
        pause_for_step_up(&cx, &prompt, &probe)
            .await
            .map_err(|e| ClaudeLoginError::from_playbook(e, step))?;
        self.step_ups.push(kind.as_str().to_string());
        Ok(true)
    }

    /// Load `url` (not secret) and clear any human check on the way.
    async fn goto(
        &mut self,
        url: &str,
        step: &'static str,
    ) -> Result<PageSnapshot, ClaudeLoginError> {
        for _ in 0..=MAX_STEP_UPS_PER_STEP {
            self.check_cancel()?;
            let page =
                self.browser.goto(url).await.map_err(|e| ClaudeLoginError::browser(step, e))?;
            if !self.clear_human_check(&page, step).await? {
                self.require_on_site(&page, step)?;
                return Ok(page);
            }
        }
        Err(ClaudeLoginError::StepUpTimedOut(step))
    }

    /// Require `page` to be on the site's origin before the driver reads it
    /// or types into it: a redirect may have left the site, and the address
    /// and the code are entered on the site only.
    fn require_on_site(
        &self,
        page: &PageSnapshot,
        step: &'static str,
    ) -> Result<(), ClaudeLoginError> {
        if self.site.allows(&page.url) {
            return Ok(());
        }
        Err(ClaudeLoginError::SignInPageUnexpected {
            step,
            detail: format!("the page left {}", self.site.origin()),
        })
    }

    async fn present(
        &self,
        locator: &Locator,
        step: &'static str,
    ) -> Result<bool, ClaudeLoginError> {
        self.browser
            .wait_for(locator, ELEMENT_WAIT)
            .await
            .map_err(|e| ClaudeLoginError::browser(step, e))
    }

    /// Step 3: load the sign-in page `sign_in_url`, type the address, ask
    /// for the mail, and require the page that waits for it.
    async fn request_mail(
        &mut self,
        sign_in_url: &str,
        email: &str,
    ) -> Result<(), ClaudeLoginError> {
        const STEP: &str = "request-sign-in-mail";
        for _ in 0..=MAX_STEP_UPS_PER_STEP {
            let page = self.goto(sign_in_url, STEP).await?;
            if self.site.is_signed_in_page(&page) {
                // The profile signed in meanwhile (another device's login, or
                // the operator): nothing to request.
                return Err(ClaudeLoginError::SignInPageUnexpected {
                    step: STEP,
                    detail: "the sign-in page redirected to a signed-in page".to_string(),
                });
            }
            let mut page = page;
            if page
                .headings
                .iter()
                .any(|h| h.contains(ClaudeSignInLocators::CHECK_EMAIL_MARKER))
            {
                // An earlier request of this browser is still waiting for
                // its code (a resend): start over with the address.
                page = self
                    .browser
                    .click(&ClaudeSignInLocators::restart_button())
                    .await
                    .map_err(|e| ClaudeLoginError::browser(STEP, e))?;
                if self.clear_human_check(&page, STEP).await? {
                    continue;
                }
                self.require_on_site(&page, STEP)?;
            }
            let email_field = ClaudeSignInLocators::email_field();
            if !self.present(&email_field, STEP).await? {
                return Err(ClaudeLoginError::SignInPageUnexpected {
                    step: STEP,
                    detail: format!("no {email_field} on {}", path_of(&page.url)),
                });
            }
            self.browser
                .fill(&email_field, email)
                .await
                .map_err(|e| ClaudeLoginError::browser(STEP, e))?;
            let after = self
                .browser
                .click(&ClaudeSignInLocators::continue_button())
                .await
                .map_err(|e| ClaudeLoginError::browser(STEP, e))?;
            if self.clear_human_check(&after, STEP).await? {
                // The check interrupted the request: ask again.
                continue;
            }
            self.require_on_site(&after, STEP)?;
            let waiting = after
                .headings
                .iter()
                .any(|h| h.contains(ClaudeSignInLocators::CHECK_EMAIL_MARKER))
                || self.present(&ClaudeSignInLocators::code_field(), STEP).await?;
            if !waiting {
                return Err(ClaudeLoginError::SignInPageUnexpected {
                    step: STEP,
                    detail: format!(
                        "the provider did not confirm the sign-in mail on {}",
                        path_of(&after.url)
                    ),
                });
            }
            return Ok(());
        }
        Err(ClaudeLoginError::StepUpTimedOut(STEP))
    }

    /// The "Sign in here instead" control of `page`, when it is the link's
    /// code page ([`ClaudeSignInLocators::VERIFICATION_CODE_MARKER`]) and
    /// shows one.
    async fn sign_in_here_control(
        &mut self,
        page: &PageSnapshot,
        step: &'static str,
    ) -> Result<Option<Locator>, ClaudeLoginError> {
        let code_page = page.headings.iter().any(|h| {
            h.contains(ClaudeSignInLocators::VERIFICATION_CODE_MARKER)
                || h.contains(ClaudeSignInLocators::CROSS_CONTEXT_MARKER)
        });
        if !code_page {
            return Ok(None);
        }
        for control in ClaudeSignInLocators::sign_in_here_controls() {
            if self.present(&control, step).await? {
                return Ok(Some(control));
            }
        }
        Ok(None)
    }

    /// Enter `code` on the requesting page (the active page shows the code
    /// field) and submit it.
    async fn enter_code(&mut self, code: &str) -> Result<PageSnapshot, ClaudeLoginError> {
        const STEP: &str = "enter-code";
        // The code is entered on the requesting page only, which is on the
        // site's origin: both callers reach it through a page they checked
        // with `require_on_site` (the request's answer in `request_mail`, or
        // the sign-in page loaded by `goto`).
        let field = ClaudeSignInLocators::code_field();
        if !self.present(&field, STEP).await? {
            return Err(ClaudeLoginError::SignInPageUnexpected {
                step: STEP,
                detail: format!("no {field} on the requesting page"),
            });
        }
        self.browser
            .fill(&field, code)
            .await
            .map_err(|e| ClaudeLoginError::browser(STEP, e))?;
        let after = self
            .browser
            .click(&ClaudeSignInLocators::verify_button())
            .await
            .map_err(|e| ClaudeLoginError::browser(STEP, e))?;
        if self.clear_human_check(&after, STEP).await? {
            // The code page is the target of the cleared check; whether
            // the code went through is decided by the confirmation.
            return self.browser.snapshot().await.map_err(|e| ClaudeLoginError::browser(STEP, e));
        }
        self.require_on_site(&after, STEP)?;
        if after
            .headings
            .iter()
            .any(|h| h.contains(ClaudeSignInLocators::CODE_REJECTED_MARKER))
        {
            return Err(ClaudeLoginError::CodeRejected);
        }
        Ok(after)
    }

    /// Step 6: the signed-in probe.
    async fn confirm_signed_in(&mut self) -> Result<String, ClaudeLoginError> {
        const STEP: &str = "confirm-signed-in";
        let page = self.goto(&self.site.signed_in_url(), STEP).await?;
        if !self.site.is_signed_in_page(&page) {
            return Err(ClaudeLoginError::NotSignedIn(format!(
                "the signed-in page answered with {}",
                path_of(&page.url)
            )));
        }
        let signed_out = self
            .browser
            .wait_for(&ClaudeSignInLocators::email_field(), SIGNED_OUT_WAIT)
            .await
            .map_err(|e| ClaudeLoginError::browser(STEP, e))?;
        if signed_out {
            return Err(ClaudeLoginError::NotSignedIn(
                "the signed-in page shows the sign-in field".to_string(),
            ));
        }
        Ok(path_of(&page.url))
    }

    /// Whether the profile is signed in already (no mail requested).
    async fn already_signed_in(&mut self) -> Result<Option<String>, ClaudeLoginError> {
        match self.confirm_signed_in().await {
            Ok(path) => Ok(Some(path)),
            Err(ClaudeLoginError::NotSignedIn(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// The path of `url` (never its query or fragment, which may carry a
/// token).
fn path_of(url: &str) -> String {
    Url::parse(url)
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| "<unparsable URL>".into())
}

/// A 6-digit code shown in one of `page`'s headings (the cross-context
/// answer shows it there).
fn code_in_headings(page: &PageSnapshot) -> Option<Zeroizing<String>> {
    page.headings.iter().find_map(|heading| {
        let trimmed = heading.trim();
        (trimmed.len() == 6 && trimmed.bytes().all(|b| b.is_ascii_digit()))
            .then(|| Zeroizing::new(trimmed.to_string()))
    })
}

fn channel_error(error: LoginMailChannelError) -> ClaudeLoginError {
    match error {
        LoginMailChannelError::Gone { reason } => ClaudeLoginError::PendingLoginGone(reason),
        LoginMailChannelError::NoMailbox => ClaudeLoginError::NoLoginMailbox,
        LoginMailChannelError::Rejected(why) => ClaudeLoginError::ChannelRefused(why),
        LoginMailChannelError::Unavailable(why) => ClaudeLoginError::MailboxUnavailable(why),
    }
}

/// Close `nonce` after a failure, best effort (the login then expires with
/// its window).
async fn close_quietly(channel: &dyn LoginMailChannel, nonce: Uuid) {
    if let Err(error) = channel.close(nonce).await {
        tracing::warn!(%nonce, error = %error, "could not close an abandoned pending login");
    }
}

/// What the take loop of one attempt found.
enum Taken {
    Mail(crate::email_link::ResolvedLink),
    Nothing,
}

/// Take until the login's window ends. A transient channel failure is
/// retried until then; a gone login ends the run (a newer login owns the
/// mailbox, nothing to close).
async fn await_mail(
    channel: &dyn LoginMailChannel,
    cancel: &SetupCancel,
    pending: &crate::login_mail_channel::PendingLogin,
    poll: Duration,
) -> Result<Taken, ClaudeLoginError> {
    let mut last_unavailable: Option<String>;
    loop {
        if cancel.is_cancelled() {
            close_quietly(channel, pending.nonce).await;
            return Err(ClaudeLoginError::Cancelled);
        }
        match channel.take(pending.nonce).await {
            Ok(Some(resolved)) => return Ok(Taken::Mail(resolved)),
            Ok(None) => last_unavailable = None,
            Err(LoginMailChannelError::Unavailable(why)) => {
                tracing::debug!(nonce = %pending.nonce, "email channel unavailable; retrying");
                last_unavailable = Some(why);
            }
            // A login the channel let expire with its window is a timeout
            // (the IMAP inbox reports its own expiry as gone); any other gone
            // login was consumed, closed or superseded elsewhere.
            Err(LoginMailChannelError::Gone { .. })
                if Utc::now() + chrono::Duration::seconds(1) >= pending.expires_at =>
            {
                close_quietly(channel, pending.nonce).await;
                return Ok(Taken::Nothing);
            }
            Err(error @ LoginMailChannelError::Gone { .. }) => return Err(channel_error(error)),
            Err(error) => {
                close_quietly(channel, pending.nonce).await;
                return Err(channel_error(error));
            }
        }
        if Utc::now() >= pending.expires_at {
            close_quietly(channel, pending.nonce).await;
            return match last_unavailable {
                Some(why) => Err(ClaudeLoginError::MailboxUnavailable(why)),
                None => Ok(Taken::Nothing),
            };
        }
        tokio::time::sleep(poll).await;
    }
}

/// Ask Claude for the sign-in mail of `account_email` in `browser` (step 3
/// of the module documentation only): load the sign-in page, type the
/// address, press "Continue with email" and require the page that waits
/// for the mail. Nothing is opened, taken or followed. The window rule is
/// enforced first. The Tier-2 probe's driver trigger
/// ([`DriverProbeTrigger`]) runs this.
pub async fn request_sign_in_mail(
    browser: &dyn SetupBrowser,
    prompter: &dyn OperatorPrompter,
    cancel: &SetupCancel,
    site: &ClaudeSignInSite,
    account_email: &str,
    step_up_timeout: Option<Duration>,
) -> Result<(), ClaudeLoginError> {
    let mut session = Session {
        browser,
        prompter,
        cancel,
        site,
        step_up_timeout,
        step_up_poll: Duration::from_secs(1),
        step_ups: Vec::new(),
    };
    session.enforce_window().await?;
    session.request_mail(&site.sign_in_url(), account_email).await
}

/// Sign the profile behind `browser` in to Claude over the email channel
/// `channel` (module documentation).
pub async fn drive_claude_email_login(
    channel: &dyn LoginMailChannel,
    browser: &dyn SetupBrowser,
    prompter: &dyn OperatorPrompter,
    cancel: &SetupCancel,
    site: &ClaudeSignInSite,
    options: &ClaudeLoginOptions,
) -> Result<ClaudeLoginReport, ClaudeLoginError> {
    options.validate()?;
    let mut session = Session {
        browser,
        prompter,
        cancel,
        site,
        step_up_timeout: options.step_up_timeout,
        step_up_poll: options.step_up_poll,
        step_ups: Vec::new(),
    };
    session.enforce_window().await?;

    // 1. Already signed in: request nothing, unless the consent page has
    //    asked this profile to sign in again.
    let already = if options.force_sign_in {
        None
    } else {
        session.already_signed_in().await?
    };
    let sign_in_url = if options.force_sign_in {
        site.reauth_url()
    } else {
        site.sign_in_url()
    };
    if let Some(path) = already {
        tracing::info!(account = %options.account, "Claude profile already signed in");
        return Ok(ClaudeLoginReport {
            account: options.account.clone(),
            outcome: LoginOutcome::AlreadySignedIn,
            shape: None,
            nonce: None,
            sender_domain: None,
            attempts: 0,
            step_ups: session.step_ups,
            signed_in_path: path,
        });
    }

    // 2-4. Open, request, take; a resend per further attempt.
    let mut attempts = 0;
    let (pending, mut resolved) = loop {
        attempts += 1;
        session.check_cancel()?;
        let pending = channel
            .open(&options.sender_profile, options.window)
            .await
            .map_err(channel_error)?;
        tracing::info!(
            account = %options.account,
            nonce = %pending.nonce,
            attempt = attempts,
            "pending login opened; requesting the Claude sign-in mail"
        );
        if let Err(error) = session.request_mail(&sign_in_url, &options.account_email).await {
            close_quietly(channel, pending.nonce).await;
            return Err(error);
        }
        match await_mail(channel, cancel, &pending, options.poll_interval).await? {
            Taken::Mail(resolved) => break (pending, resolved),
            Taken::Nothing if attempts < options.attempts => {
                tracing::info!(
                    account = %options.account,
                    attempt = attempts,
                    "no sign-in mail arrived in the login's window; requesting another"
                );
            }
            Taken::Nothing => return Err(ClaudeLoginError::NoLoginMail { attempts }),
        }
    };
    // The take consumed the login: from here nothing is left to close.
    if resolved.nonce != pending.nonce {
        return Err(ClaudeLoginError::ChannelRefused(
            "the channel returned mail for another pending login".to_string(),
        ));
    }
    let link = resolved.url.take().map(Zeroizing::new);
    let mail_code = resolved.code.take().map(Zeroizing::new);
    let sender_domain = resolved.sender_domain.clone();

    // 5. Complete in the same browser.
    let shape = match link {
        Some(link) => {
            const STEP: &str = "open-link";
            if !site.allows(&link) {
                return Err(ClaudeLoginError::LinkOffOrigin(site.origin().to_string()));
            }
            // The link is a bearer secret: no browser message (which may
            // quote the URL) is passed on.
            let page = session.browser.goto(&link).await.map_err(|error| match error {
                BrowserError::WindowClosed => ClaudeLoginError::WindowClosed,
                _ => ClaudeLoginError::Browser {
                    step: STEP,
                    detail: "the sign-in link could not be opened".to_string(),
                },
            })?;
            drop(link);
            if session.clear_human_check(&page, STEP).await? {
                // Where the check leads is decided by the confirmation.
                CompletionShape::Link
            } else if !site.allows(&page.url) {
                // The link redirected off the site: nothing on that page is
                // read (no code is taken from it) and nothing is entered.
                return Err(ClaudeLoginError::LinkLeftOrigin(site.origin().to_string()));
            } else if page
                .headings
                .iter()
                .any(|h| h.contains(ClaudeSignInLocators::LINK_EXPIRED_MARKER))
            {
                return Err(ClaudeLoginError::LinkRejected);
            } else if let Some(control) = session.sign_in_here_control(&page, STEP).await? {
                // claude.ai answers the link with its code page; "Sign in
                // here instead" signs this (the requesting) browser in.
                let after = session.browser.click(&control).await.map_err(|error| match error {
                    BrowserError::WindowClosed => ClaudeLoginError::WindowClosed,
                    other => ClaudeLoginError::browser(STEP, other),
                })?;
                if !session.clear_human_check(&after, STEP).await? {
                    session.require_on_site(&after, STEP)?;
                }
                CompletionShape::LinkThenSignInHere
            } else if page.headings.iter().any(|h| {
                h.contains(ClaudeSignInLocators::CROSS_CONTEXT_MARKER)
                    || h.contains(ClaudeSignInLocators::VERIFICATION_CODE_MARKER)
            }) {
                // Another context, says the provider: the code goes on the
                // requesting page, which the sign-in page shows again for
                // the pending sign-in.
                let code = mail_code.or_else(|| code_in_headings(&page));
                let Some(code) = code else {
                    return Err(ClaudeLoginError::CodeUnavailable);
                };
                session.goto(&site.sign_in_url(), "return-to-requesting-page").await?;
                session.enter_code(&code).await?;
                CompletionShape::LinkThenCode
            } else {
                CompletionShape::Link
            }
        }
        None => {
            let Some(code) = mail_code else {
                return Err(ClaudeLoginError::CodeUnavailable);
            };
            session.enter_code(&code).await?;
            CompletionShape::Code
        }
    };

    // 6. Confirm.
    let signed_in_path = session.confirm_signed_in().await?;
    tracing::info!(
        account = %options.account,
        nonce = %pending.nonce,
        shape = ?shape,
        "Claude profile signed in through the email channel"
    );
    Ok(ClaudeLoginReport {
        account: options.account.clone(),
        outcome: LoginOutcome::SignedIn,
        shape: Some(shape),
        nonce: Some(pending.nonce),
        sender_domain: Some(sender_domain),
        attempts,
        step_ups: session.step_ups,
        signed_in_path,
    })
}

/// Requests a sign-in mail for the Tier-2 probe ([`DriverProbeTrigger`]).
/// The CLI implements it with a visible window over a throw-away profile
/// and [`request_sign_in_mail`].
#[async_trait::async_trait]
pub trait SignInMailRequester: Send + Sync {
    /// Ask the provider for the sign-in mail of the account.
    async fn request_sign_in_mail(&self) -> Result<(), ClaudeLoginError>;
}

/// An [`OperatorPrompter`] that answers the Tier-2 gate's "request a
/// sign-in mail" question ([`OperatorQuestion::RequestProbeMail`]) by having
/// the driver request it, and passes every other prompt and question to
/// `inner` (`--probe-trigger driver`). The probe login is open by then (the
/// gate opens it first) and its take wipes the mail: the driver never takes,
/// opens or enters it.
pub struct DriverProbeTrigger<'a> {
    inner: &'a dyn OperatorPrompter,
    requester: &'a dyn SignInMailRequester,
}

impl<'a> DriverProbeTrigger<'a> {
    /// The trigger over `inner`, requesting through `requester`.
    pub fn new(inner: &'a dyn OperatorPrompter, requester: &'a dyn SignInMailRequester) -> Self {
        Self { inner, requester }
    }
}

#[async_trait::async_trait]
impl OperatorPrompter for DriverProbeTrigger<'_> {
    async fn step_up_required(&self, prompt: &StepUpPrompt) {
        self.inner.step_up_required(prompt).await;
    }

    async fn step_up_cleared(&self, prompt: &StepUpPrompt) {
        self.inner.step_up_cleared(prompt).await;
    }

    async fn notice(&self, message: &str) {
        self.inner.notice(message).await;
    }

    async fn approve(&self, request: &ApprovalRequest) -> bool {
        self.inner.approve(request).await
    }

    async fn confirm(&self, question: &OperatorQuestion) -> bool {
        if !matches!(question, OperatorQuestion::RequestProbeMail { .. }) {
            return self.inner.confirm(question).await;
        }
        match self.requester.request_sign_in_mail().await {
            Ok(()) => {
                self.inner
                    .notice(
                        "The Claude email-login driver requested the sign-in mail; the delivery \
                         probe now waits for it (its link and code are wiped unread).",
                    )
                    .await;
                true
            }
            Err(error) => {
                self.inner
                    .notice(&format!(
                        "The Claude email-login driver could not request the sign-in mail \
                         ({}): {error}",
                        error.code()
                    ))
                    .await;
                false
            }
        }
    }

    async fn guidance(&self, message: &str) -> Option<String> {
        self.inner.guidance(message).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_accept_only_their_own_origin() {
        let production = ClaudeSignInSite::production();
        assert_eq!(production.sign_in_url(), "https://claude.ai/login");
        assert!(production.allows("https://claude.ai/magic-link#abc"));
        assert!(!production.allows("http://claude.ai/magic-link"));
        assert!(!production.allows("https://claude.ai.example.test/magic-link"));
        assert!(!production.allows("https://evil.example.test/claude.ai"));
        // Userinfo: a host hidden behind it, and userinfo on the site's host.
        assert!(!production.allows("https://claude.ai@evil.example.test/magic-link"));
        assert!(!production.allows("https://claude.ai:x@evil.example.test/magic-link"));
        assert!(!production.allows("https://user@claude.ai/magic-link"));
        assert!(!production.allows("https://user:pw@claude.ai/magic-link"));
        // An IDN homograph (Cyrillic "а", serialized as punycode), its
        // punycode form, another port, a subdomain and non-URLs.
        assert!(!production.allows("https://cl\u{0430}ude.ai/magic-link"));
        assert!(!production.allows("https://xn--clude-6ve.ai/magic-link"));
        assert!(!production.allows("https://claude.ai:8443/magic-link"));
        assert!(!production.allows("https://www.claude.ai/magic-link"));
        assert!(!production.allows("javascript:alert(1)"));
        assert!(!production.allows("claude.ai/magic-link"));
        // The default port and an upper-case host are the same origin.
        assert!(production.allows("https://claude.ai:443/magic-link"));
        assert!(production.allows("https://CLAUDE.AI/magic-link"));

        let custom = ClaudeSignInSite::with_origin("https://claude.example.test/login").unwrap();
        assert_eq!(custom.origin(), "https://claude.example.test");
        for refused in [
            "http://claude.example.test",
            "http://127.0.0.1:9",
            "https://127.0.0.1:9",
        ] {
            assert!(ClaudeSignInSite::with_origin(refused).is_err(), "{refused}");
        }

        let mock = ClaudeSignInSite::hermetic("http://127.0.0.1:4000").unwrap();
        assert!(mock.allows("http://127.0.0.1:4000/magic-link?token=x"));
        assert!(!mock.allows("http://127.0.0.1:4001/magic-link?token=x"));
        assert!(ClaudeSignInSite::hermetic("https://claude.ai").is_err());
    }

    #[test]
    fn signed_in_pages_are_recognized_by_path() {
        let site = ClaudeSignInSite::production();
        let page = |url: &str| PageSnapshot {
            url: url.to_string(),
            headings: Vec::new(),
        };
        assert!(site.is_signed_in_page(&page("https://claude.ai/new")));
        assert!(site.is_signed_in_page(&page("https://claude.ai/chat/1")));
        assert!(!site.is_signed_in_page(&page("https://claude.ai/login?returnTo=/new")));
        assert!(!site.is_signed_in_page(&page("https://claude.ai/")));
        assert!(!site.is_signed_in_page(&page("https://evil.example.test/new")));
    }

    #[test]
    fn options_are_validated_without_echoing_the_address() {
        let mut options = ClaudeLoginOptions::new("work", "not an address");
        let error = options.validate().unwrap_err();
        assert!(!error.to_string().contains("not an address"));
        options.account_email = Zeroizing::new("alice@mail.example.test".to_string());
        assert!(options.validate().is_ok());
        options.attempts = 0;
        assert!(options.validate().is_err());
        options.attempts = MAX_ATTEMPTS + 1;
        assert!(options.validate().is_err());
        assert!(!format!("{options:?}").contains("alice"));
    }

    #[test]
    fn a_code_is_read_only_from_a_six_digit_heading() {
        let page = PageSnapshot {
            url: "http://127.0.0.1:1/magic-link".to_string(),
            headings: vec!["Use this code to sign in".into(), " 482913 ".into()],
        };
        assert_eq!(
            code_in_headings(&page).as_deref().map(String::as_str),
            Some("482913")
        );
        let none = PageSnapshot {
            url: String::new(),
            headings: vec!["Code 48291".into(), "4829134".into()],
        };
        assert!(code_in_headings(&none).is_none());
    }

    #[test]
    fn failure_codes_are_stable() {
        assert_eq!(
            ClaudeLoginError::NoLoginMail { attempts: 2 }.code(),
            "no-login-mail"
        );
        assert_eq!(
            ClaudeLoginError::LinkOffOrigin("x".into()).code(),
            "link-off-origin"
        );
        assert_eq!(
            ClaudeLoginError::StepUpRequired("x").code(),
            "step-up-required"
        );
        assert_eq!(
            ClaudeLoginError::PendingLoginGone("x".into()).code(),
            "pending-login-gone"
        );
    }
}
