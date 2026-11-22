// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The policy of the passkey importer and of the vault-backed authenticator:
//! default off, enabled per deployment and per provider, and per account
//! (`specs/Passkey-Credential-Importer.md` § Policy: default off, enabled per
//! deployment and per provider; § Hard constraint, "Refusal by default";
//! decision 5; milestone PCI-M1).
//!
//! # Two independent keys, no universal switch
//!
//! - `credentials.passkey-import.enabled` lets the operator import passkeys.
//! - `credentials.passkey-unattended.<provider>` lets the authenticator sign an
//!   unattended login for one provider.
//!
//! Both are off by default and independent: an operator may import passkeys and
//! keep every sign-in human. There is deliberately no key that enables every
//! provider at once (decision 5 superseded the wording that dropped the
//! per-provider gate), so a provider is looked up by its exact name only and a
//! name such as `all` or `*` enables nothing but itself.
//!
//! # Where the trusted-layer rule lives
//!
//! Only a trusted configuration layer may set either key: a repository or
//! un-enrolled workspace file that sets them is ignored. That rule is the
//! existing monotonic policy floor
//! ([`ah_config_types::policy_floor::SecurityCriticalKey::CredentialsPasskeyImportEnabled`]
//! and `CredentialsPasskeyUnattended`, both
//! [`Monotonicity::TrustedScopesOnly`](ah_config_types::policy_floor::Monotonicity::TrustedScopesOnly)),
//! applied by [`crate::config::CredentialsConfig::from_resolved_config`]. This
//! module receives the floored values and decides; it never sees a layer.
//!
//! # Provider support
//!
//! A provider's unattended key applies only where the provider supports
//! passkey sign-in. The operator confirmed `chatgpt` (decision 5); every other
//! provider, `claude` included, is not assumed capable, so its key stays inert
//! until a self-test of AH's flow for that provider has passed (PCI-M6 records
//! the result; this module takes it as an input).

use std::collections::BTreeMap;

/// The configuration table the importer's refusal names
/// (`credentials.passkey-import`, its one key being [`PASSKEY_IMPORT_ENABLED_KEY`]).
pub const PASSKEY_IMPORT_KEY: &str = "credentials.passkey-import";

/// The key that enables the importer.
pub const PASSKEY_IMPORT_ENABLED_KEY: &str = "credentials.passkey-import.enabled";

/// The table whose per-provider keys enable unattended sign-in.
pub const PASSKEY_UNATTENDED_TABLE: &str = "credentials.passkey-unattended";

/// The providers the operator has confirmed accept a passkey sign-in
/// (decision 5). `chatgpt` is the OpenAI account the Codex session mints from
/// (spec § Provider linkage). Adding a provider here is a reviewed statement
/// about that provider, not a configuration choice.
const CONFIRMED_PASSKEY_PROVIDERS: &[&str] = &["chatgpt"];

/// The per-provider key that enables unattended sign-in for `provider`.
pub fn unattended_key(provider: &str) -> String {
    format!("{PASSKEY_UNATTENDED_TABLE}.{provider}")
}

/// The passkey settings of the configuration, after the trusted-layer floor.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PasskeyPolicy {
    /// `credentials.passkey-import.enabled`.
    pub import_enabled: bool,
    /// `credentials.passkey-unattended.<provider>`, by provider name.
    pub unattended: BTreeMap<String, bool>,
}

/// Whether a provider is known to accept a passkey sign-in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderSupport {
    /// The operator confirmed it (decision 5).
    Confirmed,
    /// Not assumed; a passing self-test of AH's flow is required first.
    NotKnown,
}

impl ProviderSupport {
    /// The stable spelling used in `--json` output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::NotKnown => "not-known",
        }
    }
}

/// The providers the operator confirmed accept a passkey sign-in.
pub fn confirmed_providers() -> &'static [&'static str] {
    CONFIRMED_PASSKEY_PROVIDERS
}

/// The support table's answer for `provider`.
pub fn provider_support(provider: &str) -> ProviderSupport {
    if CONFIRMED_PASSKEY_PROVIDERS.contains(&provider) {
        ProviderSupport::Confirmed
    } else {
        ProviderSupport::NotKnown
    }
}

/// The recorded result of `ah credentials passkey self-test` for a provider
/// (PCI-M6 records it).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelfTestState {
    /// Never run for this provider.
    NotRun,
    /// The last run validated AH's automated WebAuthn flow.
    Passed,
    /// The last run failed.
    Failed,
}

/// One unattended sign-in about to be attempted.
#[derive(Clone, Copy, Debug)]
pub struct UnattendedRequest<'a> {
    /// The provider of the account (`chatgpt`).
    pub provider: &'a str,
    /// The account the passkey belongs to, for the refusal's text.
    pub account: &'a str,
    /// The passkey's per-account allow flag, set at import time.
    pub account_allows_unattended: bool,
    /// The provider's recorded self-test.
    pub self_test: SelfTestState,
}

/// Why the policy refused. The text names the configuration key or the rule,
/// and never any key material (spec § Hard constraint, "Refusal by default").
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PasskeyPolicyRefusal {
    /// `credentials.passkey-import.enabled` is not true.
    #[error(
        "the passkey importer is disabled: it is enabled only by \
         `credentials.passkey-import.enabled = true` in your personal configuration \
         ([credentials.passkey-import])"
    )]
    ImportDisabled,
    /// `credentials.passkey-unattended.<provider>` is not true.
    #[error(
        "unattended passkey sign-in is disabled for provider '{provider}': it is enabled only by \
         `credentials.passkey-unattended.{provider} = true` in your personal configuration"
    )]
    UnattendedDisabled {
        /// The provider.
        provider: String,
    },
    /// The provider's key is on, but the provider is not known to accept a
    /// passkey sign-in and no self-test of it has passed.
    #[error(
        "provider '{provider}' is not known to support passkey sign-in, so \
         `credentials.passkey-unattended.{provider}` stays inert until \
         `ah credentials passkey self-test --provider {provider}` passes"
    )]
    ProviderNotKnownToSupport {
        /// The provider.
        provider: String,
    },
    /// The passkey's per-account allow flag is off.
    #[error(
        "account '{account}' does not allow unattended passkey sign-in: its allow flag, set at \
         import, is off"
    )]
    AccountNotAllowed {
        /// The account.
        account: String,
    },
}

impl PasskeyPolicyRefusal {
    /// A stable machine-readable code for `--json` output.
    pub fn code(&self) -> &'static str {
        match self {
            Self::ImportDisabled => "passkey_import_disabled",
            Self::UnattendedDisabled { .. } => "passkey_unattended_disabled",
            Self::ProviderNotKnownToSupport { .. } => "passkey_provider_not_supported",
            Self::AccountNotAllowed { .. } => "passkey_account_not_allowed",
        }
    }

    /// The configuration key the refusal is about, when it is about one.
    pub fn config_key(&self) -> Option<String> {
        match self {
            Self::ImportDisabled => Some(PASSKEY_IMPORT_KEY.to_owned()),
            Self::UnattendedDisabled { provider }
            | Self::ProviderNotKnownToSupport { provider } => Some(unattended_key(provider)),
            Self::AccountNotAllowed { .. } => None,
        }
    }
}

impl PasskeyPolicy {
    /// Whether the importer may run.
    pub fn check_import(&self) -> Result<(), PasskeyPolicyRefusal> {
        if self.import_enabled {
            Ok(())
        } else {
            Err(PasskeyPolicyRefusal::ImportDisabled)
        }
    }

    /// Whether `provider`'s unattended key is set, by its exact name: no other
    /// entry (`all`, `*`) stands in for it.
    pub fn unattended_enabled(&self, provider: &str) -> bool {
        // Exact lookup only: decision 5 forbids a universal switch, so no
        // entry other than the provider's own can enable it.
        self.unattended.get(provider).copied().unwrap_or(false)
    }

    /// Whether an unattended sign-in may run. The checks run in a fixed order
    /// (provider key, provider support, account flag), so the refusal names the
    /// first rule that refused.
    pub fn check_unattended(
        &self,
        request: &UnattendedRequest<'_>,
    ) -> Result<(), PasskeyPolicyRefusal> {
        let provider = request.provider;
        if !self.unattended_enabled(provider) {
            return Err(PasskeyPolicyRefusal::UnattendedDisabled {
                provider: provider.to_owned(),
            });
        }
        if provider_support(provider) == ProviderSupport::NotKnown
            && request.self_test != SelfTestState::Passed
        {
            return Err(PasskeyPolicyRefusal::ProviderNotKnownToSupport {
                provider: provider.to_owned(),
            });
        }
        if !request.account_allows_unattended {
            return Err(PasskeyPolicyRefusal::AccountNotAllowed {
                account: request.account.to_owned(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(import_enabled: bool, unattended: &[(&str, bool)]) -> PasskeyPolicy {
        PasskeyPolicy {
            import_enabled,
            unattended: unattended.iter().map(|(p, on)| ((*p).to_owned(), *on)).collect(),
        }
    }

    fn request<'a>(
        provider: &'a str,
        account_allows: bool,
        self_test: SelfTestState,
    ) -> UnattendedRequest<'a> {
        UnattendedRequest {
            provider,
            account: "chatgpt:work",
            account_allows_unattended: account_allows,
            self_test,
        }
    }

    /// Nothing configured: both features are off, and each refusal names its
    /// configuration key.
    #[test]
    fn pci_default_policy_refuses_everything_naming_the_key() {
        let default = PasskeyPolicy::default();
        let refusal = default.check_import().expect_err("import is off by default");
        assert_eq!(refusal, PasskeyPolicyRefusal::ImportDisabled);
        assert_eq!(refusal.config_key().as_deref(), Some(PASSKEY_IMPORT_KEY));
        assert!(refusal.to_string().contains(PASSKEY_IMPORT_KEY));

        let refusal = default
            .check_unattended(&request("chatgpt", true, SelfTestState::Passed))
            .expect_err("unattended sign-in is off by default");
        assert_eq!(
            refusal,
            PasskeyPolicyRefusal::UnattendedDisabled {
                provider: "chatgpt".into()
            }
        );
        assert!(refusal.to_string().contains("credentials.passkey-unattended.chatgpt"));
    }

    /// PCI-M1: enabling `credentials.passkey-unattended.chatgpt` enables
    /// unattended sign-in for `chatgpt` only; `claude` and every other provider
    /// stay off; no configuration key enables all providers at once.
    #[test]
    fn pci_unattended_is_per_provider_never_universal() {
        let chatgpt_only = policy(false, &[("chatgpt", true)]);
        assert!(chatgpt_only.unattended_enabled("chatgpt"));
        assert!(
            chatgpt_only
                .check_unattended(&request("chatgpt", true, SelfTestState::Passed))
                .is_ok()
        );
        for other in ["claude", "gemini", "openai", "ChatGPT", "chatgpt.com", ""] {
            assert!(
                !chatgpt_only.unattended_enabled(other),
                "{other:?} must stay off"
            );
            assert_eq!(
                chatgpt_only.check_unattended(&request(other, true, SelfTestState::Passed)),
                Err(PasskeyPolicyRefusal::UnattendedDisabled {
                    provider: other.into()
                }),
                "{other:?}"
            );
        }

        // The importer key is independent of the unattended keys, both ways.
        assert_eq!(
            chatgpt_only.check_import(),
            Err(PasskeyPolicyRefusal::ImportDisabled)
        );
        let import_only = policy(true, &[]);
        assert!(import_only.check_import().is_ok());
        assert!(!import_only.unattended_enabled("chatgpt"));

        // No spelling of "every provider" stands in for a provider's own key.
        let universal_attempts = policy(
            true,
            &[("*", true), ("all", true), ("any", true), ("default", true)],
        );
        for provider in ["chatgpt", "claude"] {
            assert!(
                !universal_attempts.unattended_enabled(provider),
                "a wildcard entry enabled {provider}"
            );
        }

        // An explicit `false` for a provider is off, like an absent one.
        let explicit_off = policy(true, &[("chatgpt", false)]);
        assert!(!explicit_off.unattended_enabled("chatgpt"));
    }

    /// PCI-M1: `credentials.passkey-unattended.claude = true` is reported as a
    /// provider not known to support passkey sign-in and stays inert until a
    /// self-test of that provider has passed.
    #[test]
    fn pci_unsupported_provider_key_refused_until_self_test() {
        assert_eq!(provider_support("chatgpt"), ProviderSupport::Confirmed);
        for provider in ["claude", "gemini", "anthropic", "openai", "ChatGPT"] {
            assert_eq!(
                provider_support(provider),
                ProviderSupport::NotKnown,
                "{provider}"
            );
        }

        let claude_on = policy(false, &[("claude", true)]);
        for state in [SelfTestState::NotRun, SelfTestState::Failed] {
            let refusal = claude_on
                .check_unattended(&request("claude", true, state))
                .expect_err("inert until a self-test passes");
            assert_eq!(
                refusal,
                PasskeyPolicyRefusal::ProviderNotKnownToSupport {
                    provider: "claude".into()
                },
                "{state:?}"
            );
            assert_eq!(refusal.code(), "passkey_provider_not_supported");
            assert!(
                refusal
                    .to_string()
                    .contains("ah credentials passkey self-test --provider claude")
            );
        }
        // After a passing self-test the operator's key takes effect.
        assert!(
            claude_on
                .check_unattended(&request("claude", true, SelfTestState::Passed))
                .is_ok()
        );
        // The confirmed provider is not refused as unsupported before its
        // self-test (the first-use self-test is PCI-M6's rule, not this one).
        let chatgpt_on = policy(false, &[("chatgpt", true)]);
        assert!(
            chatgpt_on
                .check_unattended(&request("chatgpt", true, SelfTestState::NotRun))
                .is_ok()
        );
        // The provider key is checked first: an off key is reported as off, not
        // as unsupported.
        assert_eq!(
            PasskeyPolicy::default().check_unattended(&request(
                "claude",
                true,
                SelfTestState::NotRun
            )),
            Err(PasskeyPolicyRefusal::UnattendedDisabled {
                provider: "claude".into()
            })
        );
    }

    /// PCI-M1: with `chatgpt` enabled, an imported passkey whose account allow
    /// flag is false is never used for an unattended sign-in; flipping only that
    /// flag allows it.
    #[test]
    fn pci_per_account_allow_flag_gates_unattended_signin() {
        let chatgpt_on = policy(true, &[("chatgpt", true)]);
        for state in [SelfTestState::NotRun, SelfTestState::Passed] {
            let refusal = chatgpt_on
                .check_unattended(&request("chatgpt", false, state))
                .expect_err("the account flag is off");
            assert_eq!(
                refusal,
                PasskeyPolicyRefusal::AccountNotAllowed {
                    account: "chatgpt:work".into()
                }
            );
            assert_eq!(refusal.config_key(), None);
            assert_eq!(refusal.code(), "passkey_account_not_allowed");
            // Flipping only the flag allows it.
            assert!(chatgpt_on.check_unattended(&request("chatgpt", true, state)).is_ok());
        }
    }
}
