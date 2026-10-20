// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The "pause for human step-up and resume" step
//! (`specs/Email-Login-Link-Forwarding.md` § 4, "Pause for human step-up and
//! resume").
//!
//! A provider re-authenticates the owner before sensitive settings changes. A
//! playbook never answers the challenge: it recognizes the challenge page
//! ([`StepUpDetector`]), tells the operator what to do in the visible window
//! ([`OperatorPrompter`]), waits until the page no longer is a challenge (or
//! the timeout elapses, or the operator cancels), and the runner then re-runs
//! the interrupted step from its start.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::Url;

use super::browser::PageSnapshot;
use super::provider::MailProvider;
use super::target::PlaybookTarget;

/// What kind of factor the provider asks for, as far as the page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepUpKind {
    /// Re-enter the account password.
    Password,
    /// Use a passkey or security key.
    Passkey,
    /// Approve a prompt on a signed-in phone.
    DevicePrompt,
    /// Enter a code the provider emailed or texted.
    EmailedCode,
    /// A challenge whose kind the page does not reveal.
    Unknown,
    /// The provider's sign-in page: the window's profile is not signed in
    /// (a throw-away profile always starts here). The operator signs in in
    /// the window.
    SignIn,
}

impl StepUpKind {
    /// The stable identifier used in reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Passkey => "passkey",
            Self::DevicePrompt => "device-prompt",
            Self::EmailedCode => "emailed-code",
            Self::SignIn => "sign-in",
            Self::Unknown => "unknown",
        }
    }

    fn instruction(self) -> &'static str {
        match self {
            Self::Password => "re-enter your password",
            Self::Passkey => "confirm with your passkey or security key",
            Self::DevicePrompt => "approve the prompt on your phone",
            Self::EmailedCode => "enter the code the provider sent you",
            Self::SignIn => "sign in to the mailbox whose forwarding you are setting up",
            Self::Unknown => "complete the verification",
        }
    }
}

/// One way a provider's challenge page is recognized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepUpDetector {
    /// The page URL is on `host` (for a production target) and its path starts
    /// with `path_prefix`. For a hermetic target the host is the mock's, which
    /// serves `host`'s pages either under `/<host>` + `path_prefix` or, when the
    /// prefix is more than `/`, at `path_prefix` itself (a bare `/` would match
    /// every page of the mock).
    UrlPath {
        /// The production host.
        host: &'static str,
        /// The path prefix.
        path_prefix: &'static str,
        /// The kind it signals.
        kind: StepUpKind,
    },
    /// One of the page's headings contains `marker`. Only headings are
    /// matched: the production backend reports the URL and the headings of
    /// the active page, never its full text.
    Marker {
        /// The marker text.
        marker: &'static str,
        /// The kind it signals.
        kind: StepUpKind,
    },
}

impl StepUpDetector {
    /// A URL-path detector.
    pub const fn path(host: &'static str, path_prefix: &'static str, kind: StepUpKind) -> Self {
        Self::UrlPath {
            host,
            path_prefix,
            kind,
        }
    }

    /// A page-marker detector.
    pub const fn marker(marker: &'static str, kind: StepUpKind) -> Self {
        Self::Marker { marker, kind }
    }

    /// The kind, if `page` (loaded under `target`) is this challenge.
    pub fn detect(&self, page: &PageSnapshot, target: &PlaybookTarget) -> Option<StepUpKind> {
        match self {
            Self::UrlPath {
                host,
                path_prefix,
                kind,
            } => {
                let url = Url::parse(&page.url).ok()?;
                let path = url.path();
                let matched = match target {
                    PlaybookTarget::Production => {
                        url.host_str() == Some(host) && path.starts_with(path_prefix)
                    }
                    PlaybookTarget::Hermetic(_) => {
                        path.starts_with(&format!("/{host}{path_prefix}"))
                            || (path_prefix.len() > 1 && path.starts_with(path_prefix))
                    }
                };
                matched.then_some(*kind)
            }
            Self::Marker { marker, kind } => {
                page.headings.iter().any(|h| h.contains(marker)).then_some(*kind)
            }
        }
    }
}

/// The first detector of `provider` that matches `page`.
pub fn detect_step_up(
    provider: MailProvider,
    page: &PageSnapshot,
    target: &PlaybookTarget,
) -> Option<StepUpKind> {
    provider.step_up_detectors().iter().find_map(|d| d.detect(page, target))
}

/// What the operator is told when a step-up interrupts setup. Carries no
/// secret: Agent Harbor never reads or types the factor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepUpPrompt {
    /// The provider asking.
    pub provider: MailProvider,
    /// The challenge kind.
    pub kind: StepUpKind,
    /// The playbook step that was interrupted.
    pub step: &'static str,
    /// The instruction shown to the operator.
    pub instructions: String,
}

impl StepUpPrompt {
    /// The prompt for `kind` during `step`.
    pub fn new(provider: MailProvider, kind: StepUpKind, step: &'static str) -> Self {
        let instructions = match kind {
            StepUpKind::SignIn => format!(
                "{provider} needs you to sign in in the browser window: {}. Setup continues \
                 by itself once you are signed in.",
                kind.instruction()
            ),
            _ => format!(
                "{provider} is asking you to confirm it's you in the browser window: {}. Complete \
                 the prompt there; setup continues by itself when it clears.",
                kind.instruction()
            ),
        };
        Self {
            provider,
            kind,
            step,
            instructions,
        }
    }
}

/// The operator-facing side of a run: step-up prompts and notices. The CLI
/// prints them; tests script them.
#[async_trait::async_trait]
pub trait OperatorPrompter: Send + Sync {
    /// A step-up challenge needs the operator in the window.
    async fn step_up_required(&self, prompt: &StepUpPrompt);
    /// The challenge cleared; setup resumes.
    async fn step_up_cleared(&self, prompt: &StepUpPrompt);
    /// Something the operator must do or know (for example, adding the
    /// forwarding address by hand on the consumer Gmail API path).
    async fn notice(&self, message: &str);
}

/// A prompter that tells nobody anything (library callers that report
/// through the run's transcript instead).
#[derive(Debug, Default, Clone, Copy)]
pub struct SilentPrompter;

#[async_trait::async_trait]
impl OperatorPrompter for SilentPrompter {
    async fn step_up_required(&self, _prompt: &StepUpPrompt) {}
    async fn step_up_cleared(&self, _prompt: &StepUpPrompt) {}
    async fn notice(&self, _message: &str) {}
}

/// A cancellation flag shared between the run and whatever cancels it
/// (Ctrl-C in the CLI). Every wait of the runner checks it once per poll.
#[derive(Debug, Clone, Default)]
pub struct SetupCancel(Arc<AtomicBool>);

impl SetupCancel {
    /// A flag that is not set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancel the run.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether the run was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(url: &str, heading: &str) -> PageSnapshot {
        PageSnapshot {
            url: url.to_string(),
            headings: if heading.is_empty() {
                Vec::new()
            } else {
                vec![heading.to_string()]
            },
        }
    }

    #[test]
    fn google_challenges_are_detected_by_url_or_heading() {
        let production = PlaybookTarget::Production;
        let gmail = MailProvider::ConsumerGmail;
        assert_eq!(
            detect_step_up(
                gmail,
                &page("https://accounts.google.com/v3/signin/challenge/pk?x=1", ""),
                &production
            ),
            Some(StepUpKind::Passkey)
        );
        assert_eq!(
            detect_step_up(
                gmail,
                &page(
                    "https://mail.google.com/mail/u/0/",
                    "Verify it\u{2019}s you"
                ),
                &production
            ),
            Some(StepUpKind::Unknown)
        );
        assert_eq!(
            detect_step_up(
                gmail,
                &page(
                    "https://mail.google.com/mail/u/0/#settings/fwdandpop",
                    "Settings"
                ),
                &production
            ),
            None
        );
        // A challenge path on another host is not Google's challenge.
        assert_eq!(
            detect_step_up(
                gmail,
                &page("https://evil.example/v3/signin/challenge/pwd", ""),
                &production
            ),
            None
        );
        let hermetic = PlaybookTarget::hermetic("http://127.0.0.1:5").unwrap();
        assert_eq!(
            detect_step_up(
                gmail,
                &page("http://127.0.0.1:5/v3/signin/challenge/pwd?continue=/x", ""),
                &hermetic
            ),
            Some(StepUpKind::Password)
        );
        // Google's sign-in pages are a `sign-in` step-up.
        for url in [
            "https://accounts.google.com/v3/signin/identifier?continue=x",
            "https://accounts.google.com/ServiceLogin?service=mail",
            "https://accounts.google.com/AccountChooser",
        ] {
            assert_eq!(
                detect_step_up(gmail, &page(url, ""), &production),
                Some(StepUpKind::SignIn),
                "{url}"
            );
        }
        // A marker in the body text but not in a heading does not match.
        assert_eq!(
            detect_step_up(
                gmail,
                &page("https://mail.google.com/mail/u/0/", "Inbox"),
                &production
            ),
            None
        );
        let sign_in = StepUpPrompt::new(gmail, StepUpKind::SignIn, "observe");
        assert!(sign_in.instructions.contains("browser window"));
        assert!(sign_in.instructions.contains("sign in"));
    }

    #[test]
    fn microsoft_and_yahoo_challenges_are_detected() {
        let production = PlaybookTarget::Production;
        let outlook = MailProvider::OutlookM365;
        for (url, heading, kind) in [
            (
                "https://login.live.com/login.srf?wa=wsignin1.0",
                "",
                Some(StepUpKind::SignIn),
            ),
            (
                "https://login.microsoftonline.com/organizations/oauth2/v2.0/authorize",
                "",
                Some(StepUpKind::SignIn),
            ),
            (
                "https://account.live.com/proofs/Verify?mkt=en-US",
                "",
                Some(StepUpKind::Unknown),
            ),
            // Markers come first: a password prompt on the sign-in host.
            (
                "https://login.live.com/login.srf",
                "Enter password",
                Some(StepUpKind::Password),
            ),
            (
                "https://outlook.live.com/mail/0/",
                "Approve sign in request",
                Some(StepUpKind::DevicePrompt),
            ),
            (
                "https://outlook.live.com/mail/0/options/mail/rules",
                "Rules",
                None,
            ),
            ("https://login.live.com.example/login.srf", "", None),
        ] {
            assert_eq!(
                detect_step_up(outlook, &page(url, heading), &production),
                kind,
                "{url}"
            );
        }
        let yahoo = MailProvider::YahooMail;
        for (url, kind) in [
            (
                "https://login.yahoo.com/account/challenge/password?x=1",
                Some(StepUpKind::Password),
            ),
            (
                "https://login.yahoo.com/account/challenge/push",
                Some(StepUpKind::DevicePrompt),
            ),
            (
                "https://login.yahoo.com/account/challenge/recaptcha",
                Some(StepUpKind::Unknown),
            ),
            ("https://login.yahoo.com/", Some(StepUpKind::SignIn)),
            ("https://mail.yahoo.com/d/settings/1", None),
        ] {
            assert_eq!(
                detect_step_up(yahoo, &page(url, ""), &production),
                kind,
                "{url}"
            );
        }
        // On a hermetic mock, a host-wide detector matches only the mock's
        // `/<host>/…` pages, never every page.
        let hermetic = PlaybookTarget::hermetic("http://127.0.0.1:5").unwrap();
        for (provider, url, kind) in [
            (
                outlook,
                "http://127.0.0.1:5/login.microsoftonline.com/common/login",
                Some(StepUpKind::SignIn),
            ),
            (
                outlook,
                "http://127.0.0.1:5/login.srf?continue=/x",
                Some(StepUpKind::SignIn),
            ),
            (
                outlook,
                "http://127.0.0.1:5/owa/mail/options/mail/rules",
                None,
            ),
            (
                yahoo,
                "http://127.0.0.1:5/login.yahoo.com/?done=/x",
                Some(StepUpKind::SignIn),
            ),
            (yahoo, "http://127.0.0.1:5/yahoo/mail/settings", None),
        ] {
            assert_eq!(
                detect_step_up(provider, &page(url, ""), &hermetic),
                kind,
                "{url}"
            );
        }
    }

    /// Part C: Fastmail's and Proton's challenges; Proton's settings live on
    /// its sign-in host, so only the sign-in paths of that host are a
    /// step-up, never the settings pages.
    #[test]
    fn fastmail_and_proton_challenges_are_detected() {
        let production = PlaybookTarget::Production;
        for (provider, url, heading, kind) in [
            (
                MailProvider::Fastmail,
                "https://app.fastmail.com/login/?next=x",
                "",
                Some(StepUpKind::SignIn),
            ),
            (
                MailProvider::Fastmail,
                "https://app.fastmail.com/settings/filters",
                "Enter your password to continue",
                Some(StepUpKind::Password),
            ),
            (
                MailProvider::Fastmail,
                "https://app.fastmail.com/settings/filters",
                "Filters & Rules",
                None,
            ),
            (
                MailProvider::ProtonMail,
                "https://account.proton.me/login",
                "",
                Some(StepUpKind::SignIn),
            ),
            (
                MailProvider::ProtonMail,
                "https://account.proton.me/switch?product=mail",
                "",
                Some(StepUpKind::SignIn),
            ),
            (
                MailProvider::ProtonMail,
                "https://mail.proton.me/login",
                "",
                Some(StepUpKind::SignIn),
            ),
            (
                MailProvider::ProtonMail,
                "https://account.proton.me/u/0/mail/auto-reply",
                "Enter your password",
                Some(StepUpKind::Password),
            ),
            (
                MailProvider::ProtonMail,
                "https://account.proton.me/login",
                "Unlock your mailbox",
                Some(StepUpKind::Password),
            ),
            (
                MailProvider::ProtonMail,
                "https://account.proton.me/login",
                "Two-factor authentication",
                Some(StepUpKind::Unknown),
            ),
            (
                MailProvider::ProtonMail,
                "https://account.proton.me/u/0/mail/auto-reply",
                "Unlock your mailbox",
                Some(StepUpKind::Password),
            ),
            // Proton's other settings pages are not prompts either.
            (
                MailProvider::ProtonMail,
                "https://account.proton.me/u/0/mail/account-password",
                "Account and password",
                None,
            ),
            (
                MailProvider::ProtonMail,
                "https://account.proton.me/u/0/mail/auto-reply",
                "Forward and auto-reply",
                None,
            ),
            (
                MailProvider::ProtonMail,
                "https://account.proton.me/u/0/mail/auto-reply",
                "Two-factor authentication",
                Some(StepUpKind::Unknown),
            ),
        ] {
            assert_eq!(
                detect_step_up(provider, &page(url, heading), &production),
                kind,
                "{url} {heading}"
            );
        }
        let hermetic = PlaybookTarget::hermetic("http://127.0.0.1:5").unwrap();
        for (provider, url, kind) in [
            (
                MailProvider::Fastmail,
                "http://127.0.0.1:5/app.fastmail.com/login/?done=/x",
                Some(StepUpKind::SignIn),
            ),
            (
                MailProvider::Fastmail,
                "http://127.0.0.1:5/fastmail/settings/filters",
                None,
            ),
            (
                MailProvider::ProtonMail,
                "http://127.0.0.1:5/account.proton.me/login?done=/x",
                Some(StepUpKind::SignIn),
            ),
            (
                MailProvider::ProtonMail,
                "http://127.0.0.1:5/proton/u/0/mail/auto-reply",
                None,
            ),
        ] {
            assert_eq!(
                detect_step_up(provider, &page(url, ""), &hermetic),
                kind,
                "{url}"
            );
        }
    }

    #[test]
    fn prompts_name_the_window_and_no_secret() {
        let prompt = StepUpPrompt::new(
            MailProvider::ConsumerGmail,
            StepUpKind::Passkey,
            "add-address",
        );
        assert!(prompt.instructions.contains("browser window"));
        assert!(prompt.instructions.contains("passkey"));
    }
}
