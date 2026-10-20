// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mail providers of the M23 Tier-1 set and what the framework needs to
//! know about each (`specs/Email-Login-Link-Forwarding.md` § 4, "Provider
//! playbooks").

use crate::login_sender_profiles::GOOGLE_FORWARDING_CONFIRMATION_PROFILE;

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

    /// Whether this part ships the provider's playbook. The others are
    /// specified and land in parts B and C.
    pub fn playbook_implemented(self) -> bool {
        matches!(self, Self::ConsumerGmail | Self::GoogleWorkspace)
    }

    /// The login sender profile of the provider's forwarding-confirmation
    /// mail, which a `ForwardingSetupSession` opens with. `None` until the
    /// provider's playbook defines one (Microsoft Graph rules need no
    /// confirmation at all).
    pub fn confirmation_profile(self) -> Option<&'static str> {
        match self {
            Self::ConsumerGmail | Self::GoogleWorkspace => {
                Some(GOOGLE_FORWARDING_CONFIRMATION_PROFILE)
            }
            _ => None,
        }
    }

    /// The `https` origins a forwarding-confirmation link may point at.
    pub fn confirmation_origins(self) -> &'static [&'static str] {
        match self {
            Self::ConsumerGmail | Self::GoogleWorkspace => &[
                "https://mail-settings.google.com",
                "https://mail.google.com",
            ],
            _ => &[],
        }
    }

    /// The `https` origins of the provider's settings pages: the only
    /// origins the setup browser's `goto` loads for a production target
    /// (spec § 4, "Navigation and the active page").
    pub fn settings_origins(self) -> &'static [&'static str] {
        match self {
            Self::ConsumerGmail | Self::GoogleWorkspace => &["https://mail.google.com"],
            _ => &[],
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
            Self::OutlookM365 => vec![StepUpDetector::path(
                "login.microsoftonline.com",
                "/",
                StepUpKind::Unknown,
            )],
            Self::YahooMail => {
                vec![StepUpDetector::path(
                    "login.yahoo.com",
                    "/",
                    StepUpKind::Unknown,
                )]
            }
            Self::Fastmail => vec![StepUpDetector::marker(
                "Enter your password to continue",
                StepUpKind::Password,
            )],
            Self::ProtonMail => {
                vec![StepUpDetector::path(
                    "account.proton.me",
                    "/",
                    StepUpKind::Unknown,
                )]
            }
        }
    }
}

impl std::fmt::Display for MailProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.display_name())
    }
}
