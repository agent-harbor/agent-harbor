// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configurable re-login policy for stored Codex accounts (`credentials.codex.reauth-policy`).
//!
//! A policy decides which re-login routes an operator may use for a Codex account. It is
//! a flexible setting, not a hardcoded rule, but it can only express stances that keep a
//! custody account to one live token family:
//!
//! - `custody-preserving` (default): an account in custody on this host must be re-logged in
//!   through `--method codex-device`. The native `codex login` path is refused for it. An
//!   account not in custody may use the native path, and is adopted into custody on its next
//!   refresh.
//! - `device-only`: every Codex re-login goes through `--method codex-device`. The native
//!   path is refused for all Codex accounts.
//!
//! One stance is deliberately not a value: native re-login of an account already in custody.
//! That login would create a second live refresh family beside the custody record, and the
//! refresh-token rotation rules warn that concurrent families can revoke each other. No
//! setting turns it on.

use thiserror::Error;

/// The configured stance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodexReauthPolicy {
    #[default]
    CustodyPreserving,
    DeviceOnly,
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "unknown credentials.codex.reauth-policy {0:?}; expected custody-preserving or device-only"
)]
pub struct UnknownReauthPolicy(pub String);

impl CodexReauthPolicy {
    /// Parses the configured value. An unset value is the default stance.
    pub fn parse(value: Option<&str>) -> Result<Self, UnknownReauthPolicy> {
        match value.map(str::trim) {
            None | Some("") | Some("custody-preserving") => Ok(Self::CustodyPreserving),
            Some("device-only") => Ok(Self::DeviceOnly),
            Some(other) => Err(UnknownReauthPolicy(other.to_string())),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CustodyPreserving => "custody-preserving",
            Self::DeviceOnly => "device-only",
        }
    }
}

/// Whether the native `codex login` path may re-login a Codex account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeReloginDecision {
    Allow,
    /// Refused; the message names the route that is allowed.
    Refuse {
        reason: String,
    },
}

/// Decides the native re-login route for one Codex account under a policy.
///
/// `in_custody` is whether this host's vault holds the account's custody record. The
/// decision is pure, so the policy can be tested without a vault or a provider.
pub fn native_relogin_decision(
    policy: CodexReauthPolicy,
    account: &str,
    in_custody: bool,
) -> NativeReloginDecision {
    let refuse = |why: &str| NativeReloginDecision::Refuse {
        reason: format!(
            "{why}; re-login {account} with `ah credentials reauth {account} --method codex-device`. \
             A native login would create a second token family beside the custody record."
        ),
    };
    match policy {
        CodexReauthPolicy::DeviceOnly => refuse(&format!(
            "credentials.codex.reauth-policy is device-only, so native re-login is refused for {account}"
        )),
        CodexReauthPolicy::CustodyPreserving if in_custody => refuse(&format!(
            "{account} is in custody on this host, so native re-login is refused"
        )),
        CodexReauthPolicy::CustodyPreserving => NativeReloginDecision::Allow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_and_named_stances_parse() {
        assert_eq!(
            CodexReauthPolicy::parse(None).unwrap(),
            CodexReauthPolicy::CustodyPreserving
        );
        assert_eq!(
            CodexReauthPolicy::parse(Some("custody-preserving")).unwrap(),
            CodexReauthPolicy::CustodyPreserving
        );
        assert_eq!(
            CodexReauthPolicy::parse(Some("device-only")).unwrap(),
            CodexReauthPolicy::DeviceOnly
        );
    }

    #[test]
    fn an_unknown_stance_is_refused_not_guessed() {
        assert_eq!(
            CodexReauthPolicy::parse(Some("native-always")).unwrap_err(),
            UnknownReauthPolicy("native-always".into())
        );
    }

    #[test]
    fn the_default_refuses_native_for_an_account_in_custody() {
        let d = native_relogin_decision(CodexReauthPolicy::CustodyPreserving, "codex-work", true);
        match d {
            NativeReloginDecision::Refuse { reason } => {
                assert!(reason.contains("--method codex-device"), "{reason}");
                assert!(reason.contains("second token family"), "{reason}");
            }
            other => panic!("expected refusal, got {other:?}"),
        }
    }

    #[test]
    fn the_default_allows_native_for_an_account_not_yet_in_custody() {
        assert_eq!(
            native_relogin_decision(CodexReauthPolicy::CustodyPreserving, "codex-new", false),
            NativeReloginDecision::Allow
        );
    }

    #[test]
    fn device_only_refuses_native_even_without_custody() {
        for in_custody in [true, false] {
            assert!(matches!(
                native_relogin_decision(CodexReauthPolicy::DeviceOnly, "codex-work", in_custody),
                NativeReloginDecision::Refuse { .. }
            ));
        }
    }
}
