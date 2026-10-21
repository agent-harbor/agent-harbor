// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mail providers of the M23 Tier-1 set and what the framework needs to
//! know about each (`specs/Email-Login-Link-Forwarding.md` § 4, "Provider
//! playbooks").

use crate::login_sender_profiles::{
    GOOGLE_FORWARDING_CONFIRMATION_PROFILE, PROTON_FORWARDING_CONFIRMATION_PROFILE,
    YAHOO_FORWARDING_CONFIRMATION_PROFILE,
};

use super::scope::ForwardingModel;
use super::step_up::{StepUpDetector, StepUpKind};

/// A mail provider with a Tier-1 playbook (implemented or specified).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MailProvider {
    /// A personal `@gmail.com` account.
    ConsumerGmail,
    /// A Google Workspace mailbox.
    GoogleWorkspace,
    /// Outlook.com or a Microsoft 365 mailbox (part B).
    OutlookM365,
    /// Yahoo Mail (part B).
    YahooMail,
    /// Fastmail (part C).
    Fastmail,
    /// Proton Mail (part C).
    ProtonMail,
}

impl MailProvider {
    /// Every provider, in the order the spec lists them.
    pub const ALL: [MailProvider; 6] = [
        Self::ConsumerGmail,
        Self::GoogleWorkspace,
        Self::OutlookM365,
        Self::YahooMail,
        Self::Fastmail,
        Self::ProtonMail,
    ];

    /// The CLI identifier (`--provider`).
    pub fn id(self) -> &'static str {
        match self {
            Self::ConsumerGmail => "gmail",
            Self::GoogleWorkspace => "google-workspace",
            Self::OutlookM365 => "outlook",
            Self::YahooMail => "yahoo",
            Self::Fastmail => "fastmail",
            Self::ProtonMail => "proton",
        }
    }

    /// The provider named `id`.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    /// The human name.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::ConsumerGmail => "Gmail",
            Self::GoogleWorkspace => "Google Workspace",
            Self::OutlookM365 => "Outlook / Microsoft 365",
            Self::YahooMail => "Yahoo Mail",
            Self::Fastmail => "Fastmail",
            Self::ProtonMail => "Proton Mail",
        }
    }

    /// Whether the provider's playbook ships. Every provider of the Tier-1
    /// set has one since part C (Fastmail and Proton Mail).
    pub fn playbook_implemented(self) -> bool {
        matches!(
            self,
            Self::ConsumerGmail
                | Self::GoogleWorkspace
                | Self::OutlookM365
                | Self::YahooMail
                | Self::Fastmail
                | Self::ProtonMail
        )
    }

    /// How the provider sends mail elsewhere (spec § 4, "Scope and delivery
    /// verification step", part B): Outlook rules need no registered
    /// destination, and neither do Fastmail rules (part C: Fastmail documents
    /// no confirmation for "Send a copy to"); every other provider confirms
    /// the destination first.
    pub fn forwarding_model(self) -> ForwardingModel {
        match self {
            Self::OutlookM365 | Self::Fastmail => ForwardingModel::RuleOnly,
            _ => ForwardingModel::RegisteredAddress,
        }
    }

    /// The login sender profile of the provider's forwarding-confirmation
    /// mail, which a `ForwardingSetupSession` opens with. `None` for Outlook
    /// and Fastmail, whose rules need no destination confirmation.
    pub fn confirmation_profile(self) -> Option<&'static str> {
        match self {
            Self::ConsumerGmail | Self::GoogleWorkspace => {
                Some(GOOGLE_FORWARDING_CONFIRMATION_PROFILE)
            }
            Self::YahooMail => Some(YAHOO_FORWARDING_CONFIRMATION_PROFILE),
            Self::ProtonMail => Some(PROTON_FORWARDING_CONFIRMATION_PROFILE),
            Self::OutlookM365 | Self::Fastmail => None,
        }
    }

    /// The `https` origins a forwarding-confirmation link may point at.
    /// Yahoo's are provisional (spec § 4, "Yahoo Mail playbook"): Yahoo's own
    /// mail and sign-in origins, until the live verification samples the
    /// verification mail. Proton's are provisional likewise (part C): its
    /// account and mail origins.
    pub fn confirmation_origins(self) -> &'static [&'static str] {
        match self {
            Self::ConsumerGmail | Self::GoogleWorkspace => &[
                "https://mail-settings.google.com",
                "https://mail.google.com",
            ],
            Self::YahooMail => &["https://mail.yahoo.com", "https://login.yahoo.com"],
            Self::ProtonMail => &["https://account.proton.me", "https://mail.proton.me"],
            Self::OutlookM365 | Self::Fastmail => &[],
        }
    }

    /// The `https` origins of the provider's settings pages: the only
    /// origins the setup browser's `goto` loads for a production target
    /// (spec § 4, "Navigation and the active page"). Outlook on the web
    /// lives on `outlook.live.com` (personal accounts) and
    /// `outlook.office.com`, which with `outlook.office365.com` now
    /// redirects to `outlook.cloud.microsoft` (Microsoft 365 message center
    /// MC1188995). Fastmail's settings live on `app.fastmail.com`; Proton
    /// Mail's on `account.proton.me`, beside the mail on `mail.proton.me`
    /// (both provisional until the live verification, part C).
    pub fn settings_origins(self) -> &'static [&'static str] {
        match self {
            Self::ConsumerGmail | Self::GoogleWorkspace => &["https://mail.google.com"],
            Self::OutlookM365 => &[
                "https://outlook.live.com",
                "https://outlook.office.com",
                "https://outlook.office365.com",
                "https://outlook.cloud.microsoft",
            ],
            Self::YahooMail => &["https://mail.yahoo.com"],
            Self::Fastmail => &["https://app.fastmail.com"],
            Self::ProtonMail => &["https://account.proton.me", "https://mail.proton.me"],
        }
    }

    /// The `https` origins of the popups the settings pages open (Gmail's
    /// forwarding-address confirmation, assumed on
    /// `mail-settings.google.com` until the live verification confirms it).
    pub fn dialog_origins(self) -> &'static [&'static str] {
        match self {
            Self::ConsumerGmail | Self::GoogleWorkspace => &["https://mail-settings.google.com"],
            _ => &[],
        }
    }

    /// How a step-up challenge of this provider is recognized.
    ///
    /// Google serves its re-authentication ("Verify it's you") under
    /// `accounts.google.com/v3/signin/challenge/<kind>` (`pwd`, `pk` for a
    /// passkey, `dp` / `ipp` for a device prompt) and the older
    /// `/signin/v2/challenge`; the heading is the fallback marker. These are
    /// the URLs Google uses today; the M23 live verification confirms them.
    /// Google's sign-in pages (`/v3/signin/identifier`, `/ServiceLogin`,
    /// `/AccountChooser`) are a `sign-in` step-up: a throw-away profile
    /// starts there, and the operator signs in in the window.
    pub fn step_up_detectors(self) -> Vec<StepUpDetector> {
        match self {
            Self::ConsumerGmail | Self::GoogleWorkspace => {
                const GOOGLE: &str = "accounts.google.com";
                vec![
                    StepUpDetector::path(GOOGLE, "/v3/signin/identifier", StepUpKind::SignIn),
                    StepUpDetector::path(GOOGLE, "/ServiceLogin", StepUpKind::SignIn),
                    StepUpDetector::path(GOOGLE, "/AccountChooser", StepUpKind::SignIn),
                    StepUpDetector::path(GOOGLE, "/v3/signin/challenge/pwd", StepUpKind::Password),
                    StepUpDetector::path(GOOGLE, "/v3/signin/challenge/pk", StepUpKind::Passkey),
                    StepUpDetector::path(
                        GOOGLE,
                        "/v3/signin/challenge/dp",
                        StepUpKind::DevicePrompt,
                    ),
                    StepUpDetector::path(
                        GOOGLE,
                        "/v3/signin/challenge/ipp",
                        StepUpKind::DevicePrompt,
                    ),
                    StepUpDetector::path(GOOGLE, "/v3/signin/challenge", StepUpKind::Unknown),
                    StepUpDetector::path(GOOGLE, "/signin/v2/challenge", StepUpKind::Unknown),
                    StepUpDetector::marker("Verify it's you", StepUpKind::Unknown),
                    StepUpDetector::marker("Verify it\u{2019}s you", StepUpKind::Unknown),
                ]
            }
            // Spec § 4, "Step-up detectors (Microsoft)": markers first, then
            // URL paths, then the host-wide sign-in hosts. Provisional until
            // the live verification confirms them.
            Self::OutlookM365 => vec![
                StepUpDetector::marker("Approve sign in request", StepUpKind::DevicePrompt),
                StepUpDetector::marker("Enter code", StepUpKind::EmailedCode),
                StepUpDetector::marker("Enter password", StepUpKind::Password),
                StepUpDetector::marker("Verify your identity", StepUpKind::Unknown),
                StepUpDetector::path("account.live.com", "/proofs/", StepUpKind::Unknown),
                StepUpDetector::path("account.live.com", "/identity/confirm", StepUpKind::Unknown),
                StepUpDetector::path("login.live.com", "/login.srf", StepUpKind::SignIn),
                StepUpDetector::path(
                    "login.live.com",
                    "/oauth20_authorize.srf",
                    StepUpKind::SignIn,
                ),
                StepUpDetector::path("login.live.com", "/ppsecure/", StepUpKind::SignIn),
                StepUpDetector::path("login.microsoftonline.com", "/", StepUpKind::SignIn),
                StepUpDetector::path("login.microsoft.com", "/", StepUpKind::SignIn),
            ],
            // Spec § 4, "Yahoo Mail playbook", "Locators, step-up detectors":
            // the headings, then the challenge paths, then any other page of
            // Yahoo's sign-in host (checked last). Provisional.
            Self::YahooMail => {
                const YAHOO: &str = "login.yahoo.com";
                vec![
                    StepUpDetector::marker("Verify it's you", StepUpKind::Unknown),
                    StepUpDetector::marker("Verify it\u{2019}s you", StepUpKind::Unknown),
                    StepUpDetector::marker("Enter password", StepUpKind::Password),
                    StepUpDetector::path(
                        YAHOO,
                        "/account/challenge/password",
                        StepUpKind::Password,
                    ),
                    StepUpDetector::path(
                        YAHOO,
                        "/account/challenge/push",
                        StepUpKind::DevicePrompt,
                    ),
                    StepUpDetector::path(YAHOO, "/account/challenge/", StepUpKind::Unknown),
                    StepUpDetector::path(YAHOO, "/", StepUpKind::SignIn),
                ]
            }
            // Spec § 4, "Fastmail playbook (part C)": the re-authentication
            // prompt and the two-step verification headings, then the sign-in
            // pages. Provisional until the live verification.
            Self::Fastmail => vec![
                StepUpDetector::marker("Enter your password to continue", StepUpKind::Password),
                StepUpDetector::marker("Two-step verification", StepUpKind::Unknown),
                StepUpDetector::path("app.fastmail.com", "/login", StepUpKind::SignIn),
                StepUpDetector::path("www.fastmail.com", "/login", StepUpKind::SignIn),
            ],
            // Spec § 4, "Proton Mail playbook (part C)": the password prompt
            // Proton shows before sensitive changes, two-factor
            // authentication, the second password of two-password mode, then
            // the sign-in pages. Not the whole of `account.proton.me`: the
            // settings live there too. Provisional until the live
            // verification.
            Self::ProtonMail => vec![
                StepUpDetector::marker("Enter your password", StepUpKind::Password),
                StepUpDetector::marker("Two-factor authentication", StepUpKind::Unknown),
                StepUpDetector::marker("Unlock your mailbox", StepUpKind::Password),
                StepUpDetector::path("account.proton.me", "/login", StepUpKind::SignIn),
                // The account chooser a signed-out browser with remembered
                // sessions is sent to: the operator picks the account.
                StepUpDetector::path("account.proton.me", "/switch", StepUpKind::SignIn),
                StepUpDetector::path("mail.proton.me", "/login", StepUpKind::SignIn),
            ],
        }
    }
}

impl std::fmt::Display for MailProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.display_name())
    }
}
