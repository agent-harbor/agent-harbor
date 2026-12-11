// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Per-tenant credentials on a multi-tenant server**
//! (`specs/Repository-State-Fetcher.md` § "Credentials", "Per-tenant
//! credentials"; RSF-M2, decision (c) of 2026-11-26).
//!
//! A multi-tenant fetcher ([`crate::RepositoryUrlPolicy::NetworkOnly`]) lends
//! a tenant no credential of the server's. A tenant's repository may name a
//! **credential reference** (never a secret) in its workspace membership;
//! the server keeps the secret behind it in its repository credential store,
//! one directory per organization. The fetcher itself holds no secret and
//! reads no store: it asks a [`RemoteCredentials`] (the server's) to serve
//! one reference of the remote's own organization to one round's Git, for
//! that round's vetted fetch URLs only, and passes the Git configuration the
//! answer names (a credential helper that reaches a broker) to that round's
//! network commands. The secret then crosses only the broker's socket, in
//! answer to Git's request for one of those URLs; it is never in an
//! argument, an environment variable, the mirror's configuration, the store
//! or a log.
//!
//! Everything else of `NetworkOnly` stays: the anonymous environment (the
//! helper is added after the anonymous runner resets `credential.helper`),
//! the transport allow-list, host vetting and address pinning, no redirect,
//! and `workspace-feed.fetch-allow`. One organization's remote is never
//! served another organization's reference: mirrors and their specs are per
//! organization, and the reference is looked up in the remote's own
//! organization.

use std::fmt;

/// The Git configuration a [`RemoteCredentials`] may hand a round: only
/// credential settings (`credential.helper`, `credential.useHttpPath`, …),
/// so no implementation can widen what the round does (an extra header, a
/// proxy, another transport).
const ALLOWED_PREFIX: &str = "credential.";

/// One reference served to one round: the `-c` options that point the
/// round's Git at it, and what keeps it served (a broker), released when
/// this value drops.
pub struct ServedCredential {
    config: Vec<String>,
    _guard: Box<dyn Send + Sync>,
}

impl fmt::Debug for ServedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServedCredential")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl ServedCredential {
    /// `config` (`key=value` options, each a `credential.*` key) kept valid
    /// while `guard` lives. An option outside `credential.*`, or one with a
    /// line break, is refused.
    pub fn new(
        config: Vec<String>,
        guard: impl Send + Sync + 'static,
    ) -> Result<Self, CredentialUnavailable> {
        for option in &config {
            let key = option.split_once('=').map_or(option.as_str(), |(key, _)| key);
            if !key.to_ascii_lowercase().starts_with(ALLOWED_PREFIX)
                || option.contains(['\n', '\r', '\0'])
            {
                return Err(CredentialUnavailable(format!(
                    "the credential source handed the round a setting it may not: {key}"
                )));
            }
        }
        Ok(Self {
            config,
            _guard: Box::new(guard),
        })
    }

    /// The `-c` options for the round's network commands.
    pub fn config(&self) -> &[String] {
        &self.config
    }
}

/// Why a reference could not be served (the store holds nothing for it, or
/// its file is unprotected). Names the reference, never a secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct CredentialUnavailable(pub String);

/// The server's repository credentials, as the fetcher sees them.
pub trait RemoteCredentials: Send + Sync + fmt::Debug {
    /// Serve the secret behind `reference` of organization `org_id` to one
    /// round's Git, for `urls` (the round's vetted fetch URLs) and no other
    /// URL. Called on a blocking thread of the fetcher's runtime.
    fn serve(
        &self,
        org_id: &str,
        reference: &str,
        urls: &[String],
    ) -> Result<ServedCredential, CredentialUnavailable>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_credential_settings_are_handed_to_a_round() {
        assert!(
            ServedCredential::new(
                vec![
                    "credential.helper=cache --socket /tmp/x/socket".into(),
                    "credential.useHttpPath=true".into(),
                ],
                (),
            )
            .is_ok()
        );
        for refused in [
            "http.extraHeader=Authorization: Basic x",
            "url.https://evil/.insteadOf=https://good/",
            "core.sshCommand=sh",
            "credential.helper=x\nhttp.extraHeader=y",
        ] {
            assert!(
                ServedCredential::new(vec![refused.to_string()], ()).is_err(),
                "{refused}"
            );
        }
    }

    /// The `-c` options a served credential hands the round's network
    /// commands are exactly the ones the credential source gave, in order:
    /// the helper the source named, not another one and not none.
    #[test]
    fn a_served_credential_hands_the_round_the_options_it_was_given() {
        let options = vec![
            "credential.helper=cache --socket /tmp/x/socket".to_string(),
            "credential.useHttpPath=true".to_string(),
        ];
        let served = ServedCredential::new(options.clone(), ()).expect("credential settings");
        assert_eq!(served.config(), options.as_slice());
        let empty = ServedCredential::new(Vec::new(), ()).expect("no settings");
        assert!(empty.config().is_empty());
    }
}
