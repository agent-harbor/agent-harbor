// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The automation posture of the browser AH drives to a provider's login
//! (Credential-Automation M2, "anti-detection posture").
//!
//! A provider that defends its sign-in against bots reads signals off the
//! browser: `navigator.webdriver`, the `AutomationControlled` Blink feature
//! that `--enable-automation` turns on, and user-agent tokens such as
//! `HeadlessChrome` or `Electron/`. This module is the single definition of how
//! the login browser is launched so those signals are not raised, and of which
//! origins stay out of AH's own inspecting proxy:
//!
//! * the launch flags and the default flags to drop come from
//!   `data/login-browser-posture.json`, which the Playwright cred-harness reads
//!   too, so the hermetic browser test and a future Rust launcher cannot disagree (no Rust
//!   launcher consumes this yet; see the issue on the missing Rust login transport);
//! * [`LoginBrowserPosture::user_agent_for`] turns a browser's reported user
//!   agent into one with no forbidden token, and refuses to when nothing is left
//!   to present;
//! * [`LoginBrowserPosture::launch_args`] keeps every login origin OUT of the
//!   proxy (`--proxy-bypass-list`): a TLS-inspecting proxy in front of a login
//!   origin changes the TLS fingerprint the vendor sees and puts the sign-in
//!   traffic in a capture, so login pages are fetched directly.
//!
//! # What this is not
//!
//! It suppresses the signals above and nothing else. It does not spoof a
//! fingerprint, replay a human's input, or defeat a challenge; a challenge the
//! vendor still raises goes to the challenge hook or the operator
//! ([`crate::provider_login`]). Whether a real vendor accepts the posture is a
//! live question the hermetic tests cannot answer (see the milestone's
//! NEEDS-LIVE notes).

use serde::Deserialize;

use crate::error::{Error, Result};

/// The embedded posture definition.
const POSTURE_JSON: &str = include_str!("../data/login-browser-posture.json");

/// The posture of the login browser.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct LoginBrowserPosture {
    /// Chromium flags that suppress automation signals.
    pub chromium_args: Vec<String>,
    /// Flags the automation library adds by default and the launcher must drop
    /// (`--enable-automation` raises the signal the flags above suppress).
    pub ignored_default_args: Vec<String>,
    /// User-agent substrings a hardened browser must not present.
    pub forbidden_user_agent_tokens: Vec<String>,
    /// Keep login origins out of the proxy.
    pub proxy_bypass_login_origins: bool,
}

impl LoginBrowserPosture {
    /// The posture AH ships.
    pub fn standard() -> Self {
        serde_json::from_str(POSTURE_JSON).expect("the embedded posture JSON is valid")
    }

    /// The flags to launch Chromium with for a login at `login_hosts`
    /// (bare hosts such as `login.example.test`, no scheme or port).
    ///
    /// Hosts are validated: a bypass list is a `;`-separated rule string, so a
    /// host that could smuggle in another rule is refused.
    pub fn launch_args(&self, login_hosts: &[&str]) -> Result<Vec<String>> {
        let mut args = self.chromium_args.clone();
        if self.proxy_bypass_login_origins && !login_hosts.is_empty() {
            for host in login_hosts {
                validate_host(host)?;
            }
            args.push(format!("--proxy-bypass-list={}", login_hosts.join(";")));
        }
        Ok(args)
    }

    /// `true` when `user_agent` carries none of the forbidden tokens.
    pub fn is_clean_user_agent(&self, user_agent: &str) -> bool {
        !self
            .forbidden_user_agent_tokens
            .iter()
            .any(|token| user_agent.contains(token.as_str()))
    }

    /// `user_agent` with the forbidden tokens removed: `HeadlessChrome/120` is
    /// the same browser build as `Chrome/120`, and an Electron host's
    /// `Electron/x.y` product token is simply dropped. Refuses a user agent that
    /// is empty once cleaned, so a browser reporting nothing real is not given
    /// an invented identity.
    pub fn user_agent_for(&self, user_agent: &str) -> Result<String> {
        let mut cleaned = user_agent.to_string();
        for token in &self.forbidden_user_agent_tokens {
            if let Some(product) = token.strip_suffix('/') {
                // A `Name/version` product token: drop it whole.
                cleaned = drop_product(&cleaned, product);
            } else {
                // A name embedded in another product (`HeadlessChrome/120`).
                cleaned = cleaned.replace(token.as_str(), token.trim_start_matches("Headless"));
            }
        }
        let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.is_empty() || !self.is_clean_user_agent(&cleaned) {
            return Err(Error::LoginFlow(
                "the browser's user agent cannot be cleaned of automation tokens".to_string(),
            ));
        }
        Ok(cleaned)
    }
}

fn drop_product(user_agent: &str, product: &str) -> String {
    user_agent
        .split_whitespace()
        .filter(|part| !part.starts_with(&format!("{product}/")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn validate_host(host: &str) -> Result<()> {
    let ok = !host.is_empty()
        && host.len() <= 253
        && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-']);
    if ok {
        Ok(())
    } else {
        Err(Error::Validation(format!(
            "login host {host:?} is not a plain host name"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_posture_suppresses_the_automation_signals() {
        let posture = LoginBrowserPosture::standard();
        assert!(
            posture
                .chromium_args
                .contains(&"--disable-blink-features=AutomationControlled".to_string())
        );
        assert_eq!(posture.ignored_default_args, ["--enable-automation"]);
        assert!(posture.proxy_bypass_login_origins);
    }

    #[test]
    fn login_hosts_are_kept_out_of_the_proxy() {
        let posture = LoginBrowserPosture::standard();
        let args = posture.launch_args(&["login.example.test", "accounts.example.test"]).unwrap();
        assert!(
            args.contains(&"--proxy-bypass-list=login.example.test;accounts.example.test".into())
        );
        // No login host, no bypass rule.
        assert!(
            !posture
                .launch_args(&[])
                .unwrap()
                .iter()
                .any(|a| a.starts_with("--proxy-bypass-list"))
        );
    }

    #[test]
    fn a_host_that_could_smuggle_a_bypass_rule_is_refused() {
        let posture = LoginBrowserPosture::standard();
        for bad in [
            "a.test;<-loopback>",
            "",
            "-a.test",
            "a b.test",
            "a.test/",
            "*.test",
        ] {
            assert!(posture.launch_args(&[bad]).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn automation_tokens_are_removed_from_the_user_agent() {
        let posture = LoginBrowserPosture::standard();
        let headless = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
                        HeadlessChrome/120.0.0.0 Safari/537.36";
        assert!(!posture.is_clean_user_agent(headless));
        let cleaned = posture.user_agent_for(headless).unwrap();
        assert!(cleaned.contains("Chrome/120.0.0.0"), "{cleaned}");
        assert!(posture.is_clean_user_agent(&cleaned));

        let electron = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/120.0.0.0 \
                        Electron/31.0.0 Safari/537.36";
        let cleaned = posture.user_agent_for(electron).unwrap();
        assert!(!cleaned.contains("Electron"), "{cleaned}");
        assert!(cleaned.contains("Chrome/120.0.0.0"));

        // An ordinary UA is unchanged apart from whitespace normalization.
        let ordinary = "Mozilla/5.0 (X11; Linux x86_64) Chrome/120.0.0.0 Safari/537.36";
        assert_eq!(posture.user_agent_for(ordinary).unwrap(), ordinary);
        // Nothing real left to present.
        assert!(posture.user_agent_for("Electron/31.0.0").is_err());
        assert!(posture.user_agent_for("").is_err());
    }
}
