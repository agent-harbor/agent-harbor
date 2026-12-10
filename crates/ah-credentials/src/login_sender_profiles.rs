// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Login sender profiles: what a pending login on a login mailbox accepts
//! (`specs/Email-Login-Link-Forwarding.md` § "Production Login-Mailbox Entry
//! Point", "Sender profiles").
//!
//! A pending login names a **profile**, never raw sender domains, so a client
//! cannot widen what a login mailbox accepts. The built-in profiles come from
//! the spec's "Per-Provider Login Email Survey":
//!
//! | Profile                          | Authenticated sender domains                   |
//! | -------------------------------- | ---------------------------------------------- |
//! | `claude`                         | `mail.anthropic.com`                           |
//! | `openai`                         | `tm.openai.com`, `openai.com`                  |
//! | `cursor`                         | `cursor.sh`, `cursor.com`                      |
//! | `google-forwarding-confirmation` | `google.com`                                   |
//! | `yahoo-forwarding-confirmation`  | `yahoo.com`, `yahoo-inc.com`                   |
//! | `proton-forwarding-confirmation` | `proton.me`, `protonmail.com`, `protonmail.ch` |
//!
//! None carries a subject hint until live samples confirm one. The last three
//! are **forwarding-confirmation** profiles
//! ([`is_forwarding_confirmation_profile`]): the mail a provider sends to a new
//! forwarding destination before anything is forwarded there. Gmail's (the
//! spec's Decision 1) the owner can also relay by hand (`ah credentials
//! email-forwarding receive --profile google-forwarding-confirmation
//! --reveal`). Yahoo's (M23 part B) is **provisional**: Yahoo does not document
//! who sends its forwarding verification or with which DKIM domain, so the
//! list names Yahoo's own domains until the live verification samples the
//! mail and narrows it. It is safe while provisional, because a
//! `ForwardingSetupSession` only accepts it while a Yahoo setup run waits for
//! its confirmation, and the CLI refuses it as a login sender.
//! Proton Mail's (M23 part C) is provisional for the same reason: Proton
//! documents that the destination of a forwarding rule is mailed an invitation
//! to accept (<https://proton.me/support/email-forwarding>), but not who sends
//! it or with which DKIM domain, so the list names Proton's own mail domains
//! until the live verification samples it.
//!
//! A deployment may add profiles (`[[inbound-email.login-sender-profiles]]`).
//! [`LoginSenderProfiles::with_deployment_profiles`] validates them: a name is
//! a lowercase slug, built-in names cannot be redefined, a name is defined
//! once, and every sender domain is a lowercase DNS name.

use std::collections::BTreeSet;

/// One sender profile: the authenticated sender domains (and an optional
/// subject hint) a pending login opened with it accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSenderProfile {
    /// The profile name a client passes.
    pub name: String,
    /// The lowercase DKIM signing domains the login accepts (exact match).
    pub sender_domains: Vec<String>,
    /// A substring the subject must contain, if any.
    pub subject_contains: Option<String>,
    /// The shape of the one-time link this sender mails, when it is known
    /// from a sampled mail ([`LoginLinkShape`]). `None`: the generic
    /// extraction applies (the first link, else a code).
    pub link_shape: Option<LoginLinkShape>,
    /// Whether the product ships it (rather than the deployment defining it).
    pub built_in: bool,
}

/// The one-time link a sender mails, as a sampled real mail shows it
/// (`specs/Email-Login-Link-Forwarding.md` § "Per-Provider Login Email
/// Survey"). A mail of such a sender yields **only** a link of this shape:
/// exactly one distinct URL whose path is [`Self::path`], and no code
/// beside it. Every other URL in the mail (the HTML namespace, fonts, images,
/// click tracking) is ignored, and so are the digits of its footer and
/// styles. The origin is not part of the shape: the consumer that opens the
/// link checks it against the site it signs in to (the Claude driver's
/// `link-off-origin`), which is `https://claude.ai` in production and a
/// loopback mock in tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginLinkShape {
    /// The exact path of the link (`/magic-link`).
    pub path: &'static str,
}

/// Claude's sign-in mail (sampled 2026-10-20, m1-mini): one `text/html`
/// part holding exactly one
/// `https://claude.ai/magic-link#<token>:<base64 address>` among the
/// `www.w3.org` namespace, font, image and SendGrid click-tracking URLs, and
/// no code.
pub const CLAUDE_MAGIC_LINK: LoginLinkShape = LoginLinkShape {
    path: "/magic-link",
};

/// The link shape of the built-in login profile that accepts mail
/// authenticated for `domain`, if that profile has one. Every channel's
/// extraction ([`crate::email_link::accept_for_request`], the login
/// mailboxes) keys it by the DKIM-authenticated domain, so it holds for
/// mail however it arrived.
pub fn link_shape_for_sender_domain(domain: &str) -> Option<LoginLinkShape> {
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    built_in_profiles()
        .into_iter()
        .filter(|profile| !is_forwarding_confirmation_profile(&profile.name))
        .find(|profile| profile.sender_domains.contains(&domain))
        .and_then(|profile| profile.link_shape)
}

/// The built-in profile names, in the order they are listed.
pub const BUILT_IN_PROFILE_NAMES: [&str; 6] = [
    "claude",
    "openai",
    "cursor",
    GOOGLE_FORWARDING_CONFIRMATION_PROFILE,
    YAHOO_FORWARDING_CONFIRMATION_PROFILE,
    PROTON_FORWARDING_CONFIRMATION_PROFILE,
];

/// The built-in profile for Gmail's forwarding confirmation.
pub const GOOGLE_FORWARDING_CONFIRMATION_PROFILE: &str = "google-forwarding-confirmation";

/// The built-in profile for Yahoo Mail's forwarding verification (M23 part B;
/// provisional sender domains, module documentation).
pub const YAHOO_FORWARDING_CONFIRMATION_PROFILE: &str = "yahoo-forwarding-confirmation";

/// The built-in profile for Proton Mail's forwarding invitation (M23 part C;
/// provisional sender domains, module documentation).
pub const PROTON_FORWARDING_CONFIRMATION_PROFILE: &str = "proton-forwarding-confirmation";

/// The forwarding-confirmation profiles: what a `ForwardingSetupSession` may
/// open with, and what is never a login sender.
pub const FORWARDING_CONFIRMATION_PROFILE_NAMES: [&str; 3] = [
    GOOGLE_FORWARDING_CONFIRMATION_PROFILE,
    YAHOO_FORWARDING_CONFIRMATION_PROFILE,
    PROTON_FORWARDING_CONFIRMATION_PROFILE,
];

/// Whether `name` is a forwarding-confirmation profile (never a login
/// sender: it carries a provider's confirmation, not a login link).
pub fn is_forwarding_confirmation_profile(name: &str) -> bool {
    FORWARDING_CONFIRMATION_PROFILE_NAMES.contains(&name)
        || name == CUSTOM_FORWARDING_CONFIRMATION_PROFILE
}

/// The setup-scoped forwarding-confirmation profile of a Tier-2 setup
/// (`specs/Email-Login-Link-Forwarding.md` § 5, "Inputs the harness supplies,
/// never the page"): a web-mail without a playbook mails its confirmation
/// from a domain no built-in profile names, so a pending login opened with
/// this name carries its one sender domain
/// (`--confirmation-sender-domain`), lives only for that login, and is
/// refused when the domain overlaps a login profile
/// ([`validate_custom_confirmation_domain`]). No deployment may define a
/// profile of this name.
pub const CUSTOM_FORWARDING_CONFIRMATION_PROFILE: &str = "custom-forwarding-confirmation";

/// Why a setup-scoped forwarding-confirmation domain is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfirmationDomainError {
    /// Not a DNS name of at least two labels.
    #[error("{0:?} is not a mail domain")]
    Invalid(String),
    /// Equal to, under or above a login sender domain or the deployment's
    /// mail domain: the session could read login mail.
    #[error(
        "{domain} overlaps {overlaps}, which carries login mail; a forwarding confirmation \
         profile may not read it"
    )]
    Overlaps {
        /// The refused domain.
        domain: String,
        /// The login sender (or mail) domain it overlaps.
        overlaps: String,
    },
}

/// Whether `a` equals `b`, is under it, or is above it.
fn domains_overlap(a: &str, b: &str) -> bool {
    a == b || a.ends_with(&format!(".{b}")) || b.ends_with(&format!(".{a}"))
}

/// The lowercase `domain` when it may be a setup-scoped forwarding
/// confirmation sender (module documentation): a DNS name that neither
/// equals, contains nor is contained in a domain of any login sender profile
/// of `profiles` (forwarding-confirmation profiles excluded) or
/// `mail_domain`, the deployment's own inbound mail domain.
pub fn validate_custom_confirmation_domain(
    domain: &str,
    profiles: &LoginSenderProfiles,
    mail_domain: Option<&str>,
) -> Result<String, ConfirmationDomainError> {
    let lowered = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if !is_sender_domain(&lowered) {
        return Err(ConfirmationDomainError::Invalid(domain.to_string()));
    }
    let login_domains = profiles
        .iter()
        .filter(|profile| !is_forwarding_confirmation_profile(&profile.name))
        .flat_map(|profile| profile.sender_domains.iter().cloned());
    for other in login_domains.chain(mail_domain.map(str::to_ascii_lowercase)) {
        if domains_overlap(&lowered, &other) {
            return Err(ConfirmationDomainError::Overlaps {
                domain: lowered,
                overlaps: other,
            });
        }
    }
    Ok(lowered)
}

/// The longest profile name accepted.
const MAX_PROFILE_NAME_LEN: usize = 64;

/// The longest subject hint accepted.
const MAX_SUBJECT_HINT_LEN: usize = 200;

/// The most sender domains one profile may list.
const MAX_SENDER_DOMAINS: usize = 16;

fn built_in(name: &str, domains: &[&str]) -> LoginSenderProfile {
    LoginSenderProfile {
        name: name.to_string(),
        sender_domains: domains.iter().map(|domain| domain.to_string()).collect(),
        subject_contains: None,
        link_shape: None,
        built_in: true,
    }
}

/// The built-in profiles (module documentation).
pub fn built_in_profiles() -> Vec<LoginSenderProfile> {
    vec![
        LoginSenderProfile {
            link_shape: Some(CLAUDE_MAGIC_LINK),
            ..built_in("claude", &["mail.anthropic.com"])
        },
        built_in("openai", &["tm.openai.com", "openai.com"]),
        built_in("cursor", &["cursor.sh", "cursor.com"]),
        built_in(GOOGLE_FORWARDING_CONFIRMATION_PROFILE, &["google.com"]),
        // Provisional (module documentation): narrowed by the live
        // verification of M23 part B.
        built_in(
            YAHOO_FORWARDING_CONFIRMATION_PROFILE,
            &["yahoo.com", "yahoo-inc.com"],
        ),
        // Provisional (module documentation): narrowed by the live
        // verification of M23 part C.
        built_in(
            PROTON_FORWARDING_CONFIRMATION_PROFILE,
            &["proton.me", "protonmail.com", "protonmail.ch"],
        ),
    ]
}

/// A deployment-defined profile, as configured (unvalidated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeploymentProfileDefinition {
    /// `name`.
    pub name: String,
    /// `sender-domains`.
    pub sender_domains: Vec<String>,
    /// `subject-contains`.
    pub subject_contains: Option<String>,
}

/// Why a deployment-defined profile was refused. The message names the
/// profile and the rule, never anything secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SenderProfileError {
    /// The name is not a lowercase slug of 1-64 characters.
    #[error(
        "login sender profile name {0:?} must be 1-{MAX_PROFILE_NAME_LEN} characters of [a-z0-9] \
         joined by single '-'"
    )]
    InvalidName(String),
    /// The name is a built-in profile's.
    #[error("login sender profile {0:?} is built in and cannot be redefined")]
    RedefinesBuiltIn(String),
    /// The name is defined twice.
    #[error("login sender profile {0:?} is defined more than once")]
    Duplicate(String),
    /// The profile lists no sender domain, or too many.
    #[error(
        "login sender profile {0:?} must list between 1 and {MAX_SENDER_DOMAINS} sender domains"
    )]
    DomainCount(String),
    /// A sender domain is not a lowercase DNS name with at least two labels.
    #[error("login sender profile {profile:?} lists an invalid sender domain {domain:?}")]
    InvalidDomain {
        /// The profile.
        profile: String,
        /// The offending domain.
        domain: String,
    },
    /// The subject hint is empty or too long.
    #[error(
        "login sender profile {0:?} has an empty or over-long subject-contains (at most \
         {MAX_SUBJECT_HINT_LEN} characters)"
    )]
    InvalidSubject(String),
}

/// The profiles a deployment offers: the built-ins plus its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSenderProfiles {
    profiles: Vec<LoginSenderProfile>,
}

impl Default for LoginSenderProfiles {
    fn default() -> Self {
        Self::built_in()
    }
}

/// Whether `name` is a lowercase slug: `[a-z0-9]` joined by single `-`.
fn is_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_PROFILE_NAME_LEN
        && name.split('-').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// Whether `domain` is a lowercase DNS name of at least two labels
/// (RFC 1035 §2.3.1 letters, digits and inner hyphens; at most 253 octets).
fn is_sender_domain(domain: &str) -> bool {
    domain.len() <= 253
        && domain.split('.').count() >= 2
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

impl LoginSenderProfiles {
    /// The built-in profiles only (a deployment that defines none).
    pub fn built_in() -> Self {
        Self {
            profiles: built_in_profiles(),
        }
    }

    /// The built-ins plus `defined`, validated (module documentation).
    pub fn with_deployment_profiles(
        defined: impl IntoIterator<Item = DeploymentProfileDefinition>,
    ) -> Result<Self, SenderProfileError> {
        let mut profiles = built_in_profiles();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for definition in defined {
            let name = definition.name;
            if !is_profile_name(&name) {
                return Err(SenderProfileError::InvalidName(name));
            }
            if BUILT_IN_PROFILE_NAMES.contains(&name.as_str())
                || name == CUSTOM_FORWARDING_CONFIRMATION_PROFILE
            {
                return Err(SenderProfileError::RedefinesBuiltIn(name));
            }
            if !seen.insert(name.clone()) {
                return Err(SenderProfileError::Duplicate(name));
            }
            if definition.sender_domains.is_empty()
                || definition.sender_domains.len() > MAX_SENDER_DOMAINS
            {
                return Err(SenderProfileError::DomainCount(name));
            }
            let mut domains: Vec<String> = Vec::new();
            for domain in definition.sender_domains {
                // Configuration may spell a domain in any case; correlation
                // compares lowercase.
                let lowered = domain.trim().to_ascii_lowercase();
                if !is_sender_domain(&lowered) {
                    return Err(SenderProfileError::InvalidDomain {
                        profile: name,
                        domain,
                    });
                }
                if !domains.contains(&lowered) {
                    domains.push(lowered);
                }
            }
            let subject_contains = match definition.subject_contains {
                None => None,
                Some(subject)
                    if subject.trim().is_empty() || subject.len() > MAX_SUBJECT_HINT_LEN =>
                {
                    return Err(SenderProfileError::InvalidSubject(name));
                }
                Some(subject) => Some(subject),
            };
            profiles.push(LoginSenderProfile {
                name,
                sender_domains: domains,
                subject_contains,
                link_shape: None,
                built_in: false,
            });
        }
        Ok(Self { profiles })
    }

    /// The profile named `name`, if this deployment offers it.
    pub fn get(&self, name: &str) -> Option<&LoginSenderProfile> {
        self.profiles.iter().find(|profile| profile.name == name)
    }

    /// Every profile, built-ins first.
    pub fn iter(&self) -> impl Iterator<Item = &LoginSenderProfile> {
        self.profiles.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(name: &str, domains: &[&str]) -> DeploymentProfileDefinition {
        DeploymentProfileDefinition {
            name: name.to_string(),
            sender_domains: domains.iter().map(|d| d.to_string()).collect(),
            subject_contains: None,
        }
    }

    #[test]
    fn built_ins_are_offered_and_cannot_be_redefined() {
        let profiles = LoginSenderProfiles::built_in();
        assert_eq!(
            profiles.get("claude").map(|p| p.sender_domains.clone()),
            Some(vec!["mail.anthropic.com".to_string()])
        );
        assert_eq!(
            profiles
                .get(GOOGLE_FORWARDING_CONFIRMATION_PROFILE)
                .map(|p| p.sender_domains.clone()),
            Some(vec!["google.com".to_string()])
        );
        assert_eq!(
            profiles
                .get(YAHOO_FORWARDING_CONFIRMATION_PROFILE)
                .map(|p| p.sender_domains.clone()),
            Some(vec!["yahoo.com".to_string(), "yahoo-inc.com".to_string()])
        );
        assert_eq!(
            profiles
                .get(PROTON_FORWARDING_CONFIRMATION_PROFILE)
                .map(|p| p.sender_domains.clone()),
            Some(vec![
                "proton.me".to_string(),
                "protonmail.com".to_string(),
                "protonmail.ch".to_string()
            ])
        );
        assert!(profiles.iter().all(|p| p.built_in && p.subject_contains.is_none()));
        assert_eq!(profiles.iter().count(), BUILT_IN_PROFILE_NAMES.len());
        for name in BUILT_IN_PROFILE_NAMES {
            assert!(profiles.get(name).is_some(), "{name}");
            assert_eq!(
                is_forwarding_confirmation_profile(name),
                name.ends_with("-forwarding-confirmation"),
                "{name}"
            );
        }
        for name in BUILT_IN_PROFILE_NAMES {
            assert_eq!(
                LoginSenderProfiles::with_deployment_profiles([definition(name, &["example.org"])]),
                Err(SenderProfileError::RedefinesBuiltIn(name.to_string()))
            );
        }
    }

    #[test]
    fn deployment_profiles_are_validated() {
        let profiles =
            LoginSenderProfiles::with_deployment_profiles([DeploymentProfileDefinition {
                subject_contains: Some("Acceptance".to_string()),
                ..definition(
                    "acceptance",
                    &["Example.ORG", "example.org", "mail.example.net"],
                )
            }])
            .expect("valid");
        let acceptance = profiles.get("acceptance").expect("defined");
        assert_eq!(
            acceptance.sender_domains,
            ["example.org", "mail.example.net"]
        );
        assert!(!acceptance.built_in);
        assert!(profiles.get("claude").is_some(), "built-ins stay");

        assert!(matches!(
            LoginSenderProfiles::with_deployment_profiles([definition("Bad_Name", &["a.example"])]),
            Err(SenderProfileError::InvalidName(_))
        ));
        assert!(matches!(
            LoginSenderProfiles::with_deployment_profiles([
                definition("one", &["a.example"]),
                definition("one", &["b.example"]),
            ]),
            Err(SenderProfileError::Duplicate(_))
        ));
        assert!(matches!(
            LoginSenderProfiles::with_deployment_profiles([definition("none", &[])]),
            Err(SenderProfileError::DomainCount(_))
        ));
        for domain in [
            "localhost",
            "bad domain.example",
            "-x.example",
            "a..example",
            "x.exam_ple",
        ] {
            assert!(
                matches!(
                    LoginSenderProfiles::with_deployment_profiles([definition("d", &[domain])]),
                    Err(SenderProfileError::InvalidDomain { .. })
                ),
                "{domain}"
            );
        }
        assert!(matches!(
            LoginSenderProfiles::with_deployment_profiles([DeploymentProfileDefinition {
                subject_contains: Some("  ".to_string()),
                ..definition("blank", &["a.example"])
            }]),
            Err(SenderProfileError::InvalidSubject(_))
        ));
    }
}
