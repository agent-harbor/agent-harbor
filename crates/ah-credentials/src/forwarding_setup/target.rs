// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a playbook runs and in which kind of window
//! (`specs/Email-Login-Link-Forwarding.md` § 4, "Visible-window
//! requirement").
//!
//! Setup must run where the operator can watch it and complete step-up
//! prompts. Hidden windows exist only for hermetic tests, and the types make
//! that the only place they can be used:
//!
//! * a [`PlaybookTarget::Hermetic`] can be built only from a loopback URL
//!   ([`HermeticEndpoint::new`]);
//! * [`enforce_window_policy`] refuses [`WindowMode::Hidden`] with any other
//!   target, and the runner calls it before the first step.

use std::net::IpAddr;

use reqwest::Url;

use super::PlaybookError;

/// The kind of browser window a playbook drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    /// The operator's own browser profile, in a window they see.
    OperatorBrowser,
    /// A browser window Agent Harbor manages and shows the operator.
    VisibleManaged,
    /// No window: hermetic tests against the mock web-mail UIs only.
    Hidden,
}

impl WindowMode {
    /// Whether the operator can see the window.
    pub fn is_visible(self) -> bool {
        !matches!(self, Self::Hidden)
    }
}

/// Whether `url`'s host is a loopback address or `localhost`.
pub fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(url::Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        None => false,
    }
}

/// A hermetic mock's base URL; only a loopback `http(s)` URL is accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HermeticEndpoint {
    base: Url,
}

impl HermeticEndpoint {
    /// Accept `base` only when it is an `http`/`https` loopback URL.
    pub fn new(base: &str) -> Result<Self, PlaybookError> {
        let parsed = Url::parse(base)
            .map_err(|e| PlaybookError::InvalidTarget(format!("{base:?} is not a URL: {e}")))?;
        if !matches!(parsed.scheme(), "http" | "https") || !is_loopback_url(&parsed) {
            return Err(PlaybookError::InvalidTarget(format!(
                "a hermetic target must be a loopback http(s) URL, not {base:?}"
            )));
        }
        Ok(Self { base: parsed })
    }

    /// `path` (absolute, starting with `/`) on the mock.
    pub fn url(&self, path: &str) -> String {
        let mut base = self.base.as_str().trim_end_matches('/').to_string();
        base.push_str(path);
        base
    }

    /// The mock's origin (`scheme://host:port`).
    pub fn origin(&self) -> String {
        self.base.origin().ascii_serialization()
    }
}

/// Where a playbook's provider lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybookTarget {
    /// The real provider at its fixed production origins.
    Production,
    /// A hermetic mock on loopback.
    Hermetic(HermeticEndpoint),
}

impl PlaybookTarget {
    /// A hermetic target at `base` (loopback only).
    pub fn hermetic(base: &str) -> Result<Self, PlaybookError> {
        HermeticEndpoint::new(base).map(Self::Hermetic)
    }

    /// Whether this is a hermetic mock.
    pub fn is_hermetic(&self) -> bool {
        matches!(self, Self::Hermetic(_))
    }

    /// The production URL, or the mock's `hermetic_path`.
    pub fn url(&self, production: &str, hermetic_path: &str) -> String {
        match self {
            Self::Production => production.to_string(),
            Self::Hermetic(endpoint) => endpoint.url(hermetic_path),
        }
    }

    /// Whether `url` is on one of `production_origins` (for a production
    /// target; `https` only) or on the mock's origin (for a hermetic one).
    pub fn origin_allowed(&self, url: &str, production_origins: &[&str]) -> bool {
        let Ok(parsed) = Url::parse(url) else {
            return false;
        };
        let origin = parsed.origin().ascii_serialization();
        match self {
            Self::Production => {
                parsed.scheme() == "https" && production_origins.iter().any(|o| *o == origin)
            }
            Self::Hermetic(endpoint) => origin == endpoint.origin(),
        }
    }
}

/// Refuse a hidden window unless the target is a hermetic mock.
pub fn enforce_window_policy(
    window: WindowMode,
    target: &PlaybookTarget,
) -> Result<(), PlaybookError> {
    if window == WindowMode::Hidden && !target.is_hermetic() {
        return Err(PlaybookError::HiddenWindowRefused);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hermetic_targets_are_loopback_only() {
        for ok in [
            "http://127.0.0.1:4000",
            "http://localhost:1/x",
            "http://[::1]:9",
        ] {
            assert!(PlaybookTarget::hermetic(ok).is_ok(), "{ok}");
        }
        for refused in [
            "https://mail.google.com",
            "http://10.0.0.1:80",
            "http://127.0.0.1.example.org",
            "file:///tmp/x",
            "not a url",
        ] {
            assert!(PlaybookTarget::hermetic(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn hidden_window_only_with_a_hermetic_target() {
        let hermetic = PlaybookTarget::hermetic("http://127.0.0.1:1").unwrap();
        assert!(enforce_window_policy(WindowMode::Hidden, &hermetic).is_ok());
        assert!(matches!(
            enforce_window_policy(WindowMode::Hidden, &PlaybookTarget::Production),
            Err(PlaybookError::HiddenWindowRefused)
        ));
        for visible in [WindowMode::OperatorBrowser, WindowMode::VisibleManaged] {
            assert!(enforce_window_policy(visible, &PlaybookTarget::Production).is_ok());
        }
    }

    #[test]
    fn origins_are_checked_per_target() {
        let origins = &["https://mail-settings.google.com"];
        let production = PlaybookTarget::Production;
        assert!(production.origin_allowed("https://mail-settings.google.com/mail/vf-x", origins));
        assert!(!production.origin_allowed("http://mail-settings.google.com/mail/vf-x", origins));
        assert!(!production.origin_allowed("https://mail-settings.google.com.example/x", origins));
        let hermetic = PlaybookTarget::hermetic("http://127.0.0.1:7").unwrap();
        assert!(hermetic.origin_allowed("http://127.0.0.1:7/mail-settings/vf-x", origins));
        assert!(!hermetic.origin_allowed("http://127.0.0.1:8/mail-settings/vf-x", origins));
    }
}
