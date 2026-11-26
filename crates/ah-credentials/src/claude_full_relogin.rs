// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unattended re-login of a held Claude full login (Cloud Sessions CLD-M1,
//! part 2; spec `specs/Credential-Minting-and-Sync.md` § "Full-Login Consent
//! Mint and Custody (CLD-M1)", "Re-login on expiry").
//!
//! A held full login dies when the provider refuses its refresh token
//! ([`HeldFailure::NeedsLogin`]) or reports its reuse
//! ([`HeldFailure::ReuseDetected`]); both are permanent until the login is
//! replaced. [`relogin`] replaces it without the operator:
//!
//! 1. it runs the full-login consent mint in the account's managed browser
//!    profile ([`ReloginDriver::mint`]), with the account check enforced
//!    against the account the stored login records;
//! 2. when the mint reports the profile signed out
//!    ([`FullLoginError::NotSignedIn`]), it signs the profile in to claude.ai
//!    through the email magic-link channel ([`ReloginDriver::sign_in`]; in
//!    production the CM5 email-login driver,
//!    [`crate::claude_email_login::drive_claude_email_login`], over the
//!    sender-scoped forwarding of the operator's dedicated Gmail account) and
//!    mints once more;
//! 3. it stores the result as a re-authentication
//!    ([`crate::claude_full_login::store_full_login`]: a new token family
//!    under the credential-file lock, the refresh journal removed, the
//!    recorded refresh failure cleared).
//!
//! No TOTP seed and no password take part (CLD-AREQ6). [`materialize_or_relogin`]
//! is the launch-side entry point: it materializes, and when the held login
//! is permanently dead and a driver is given, re-logs in and materializes
//! again.
//!
//! The browser work sits behind [`ReloginDriver`] so the ordering, the
//! account check and the custody step are tested without a browser; the CLI
//! (`ah credentials relogin`, `ah credentials materialize --relogin`)
//! implements it with the CDP consent transport and the headed email-login
//! window over the same managed profile, one browser at a time.
//!
//! Nothing here logs or returns a token, a code, the account's address or a
//! uuid; accounts are reported by the short fingerprint of their uuid.

use std::path::Path;
use std::time::Duration;

use crate::claude_full_login::{
    FullLoginError, FullLoginRequest, Materialized, MintedFullLogin, StoreOutcome, materialize,
    recorded_account_fingerprint, short_fingerprint, store_full_login, valid_fingerprint_prefix,
};
use crate::config::CredentialsConfig;
use crate::held::{RefreshEndpoints, this_host_device_id};
use crate::storage::{load_registry, read_account_credentials};
use crate::types::{Account, AgentSoftware};

/// What the email sign-in step found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInOutcome {
    /// The profile was signed in through the email channel.
    SignedIn,
    /// The profile was already signed in; nothing was requested.
    AlreadySignedIn,
}

/// Why the email sign-in step failed: the driver's stable code and its
/// secret-free message ([`crate::claude_email_login::ClaudeLoginError`]
/// carries neither an address, a link nor a code).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInFailure {
    /// The driver's error code (`no-login-mail`, `human-check-timeout`, ...).
    pub code: String,
    /// The driver's message.
    pub message: String,
}

/// The browser work of a re-login, over one account's managed profile.
#[async_trait::async_trait]
pub trait ReloginDriver: Send {
    /// Run one full-login consent mint in the profile (a fresh browser each
    /// time; the profile is released when this returns).
    async fn mint(&mut self, request: &FullLoginRequest)
    -> Result<MintedFullLogin, FullLoginError>;

    /// Sign the profile in to claude.ai through the email magic-link channel
    /// (the profile is released when this returns).
    async fn sign_in(&mut self) -> Result<SignInOutcome, SignInFailure>;
}

/// Why a re-login stopped. No variant carries a secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReloginError {
    /// The mint, the custody step or the materialization failed.
    #[error("{0}")]
    FullLogin(#[from] FullLoginError),
    /// The email sign-in failed.
    #[error("the email sign-in failed: {} ({})", .0.message, .0.code)]
    SignIn(SignInFailure),
    /// The email driver found the profile signed in, yet the consent page
    /// still shows it signed out: the two disagree, and nothing is retried.
    #[error(
        "the browser profile is signed in to claude.ai, but Claude's authorize page still shows \
         it signed out; nothing was stored"
    )]
    StillSignedOut,
}

impl ReloginError {
    /// A stable, secret-free code for reports.
    pub fn code(&self) -> String {
        match self {
            Self::FullLogin(error) => error.code().to_string(),
            Self::SignIn(failure) => format!("sign-in-{}", failure.code),
            Self::StillSignedOut => "still-signed-out".to_string(),
        }
    }
}

/// What a re-login did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloginReport {
    /// The registry account.
    pub account: String,
    /// The 12-character fingerprint of the Claude account.
    pub account_fingerprint: String,
    /// Whether the profile was signed in through the email channel first.
    pub signed_in_by_email: bool,
    /// How the login was stored.
    pub outcome: StoreOutcome,
    /// The granted scopes.
    pub scopes: Vec<String>,
}

/// Whether `error` is a held login that only a new login can repair.
pub fn needs_relogin(error: &FullLoginError) -> bool {
    matches!(error, FullLoginError::Refresh(failure) if failure.is_permanent())
}

/// The account a re-login must mint for: the fingerprint the stored login
/// records, else `asserted` (the operator's `--expect-account-fingerprint`).
async fn expected_account(
    config: &CredentialsConfig,
    entry: &Account,
    asserted: Option<&str>,
) -> Result<(String, bool), FullLoginError> {
    if let Some(asserted) = asserted {
        if !valid_fingerprint_prefix(asserted) {
            return Err(FullLoginError::Config(
                "the expected account fingerprint must be 12 to 64 hex characters".into(),
            ));
        }
    }
    let stored = read_account_credentials(config, entry, None).await.ok();
    let recorded = stored.as_ref().and_then(recorded_account_fingerprint).map(str::to_string);
    match (recorded, asserted) {
        // The recorded account decides; an assertion naming another one is
        // refused here rather than by the mint, which would drive a browser
        // first.
        (Some(recorded), Some(asserted))
            if !crate::claude_full_login::fingerprint_matches(asserted, &recorded) =>
        {
            Err(FullLoginError::WrongAccount {
                expected: short_fingerprint(&recorded),
                found: short_fingerprint(&asserted.trim().to_ascii_lowercase()),
            })
        }
        (Some(recorded), _) => Ok((recorded, false)),
        (None, Some(asserted)) => Ok((asserted.trim().to_ascii_lowercase(), true)),
        (None, None) => Err(FullLoginError::Config(format!(
            "claude:{} records no Claude account; pass --expect-account-fingerprint",
            entry.name
        ))),
    }
}

/// Re-login the held Claude full login `account_name` of this host through
/// `driver` (module documentation). `request` carries the endpoints and the
/// listener timeout; its `expected_account` is the operator's assertion,
/// used only when the stored login records no account.
pub async fn relogin(
    config: &CredentialsConfig,
    account_name: &str,
    driver: &mut dyn ReloginDriver,
    request: &FullLoginRequest,
) -> Result<ReloginReport, ReloginError> {
    let device = this_host_device_id(config).ok_or(FullLoginError::NoVaultDevice)?;
    let registry = load_registry(config).await.map_err(|e| FullLoginError::Store(e.to_string()))?;
    let entry = registry
        .find_account_by_name_and_agent(account_name, &AgentSoftware::Claude)
        .cloned()
        .ok_or_else(|| FullLoginError::NotHeld(format!("no Claude account {account_name}")))?;
    if !crate::held::is_held_by(&entry, Some(device.as_str())) {
        return Err(FullLoginError::NotHeld(format!(
            "claude:{account_name} is not held by this host; re-login runs on its holder"
        ))
        .into());
    }
    let (expected, asserted) =
        expected_account(config, &entry, request.expected_account.as_deref()).await?;
    let mut request = request.clone();
    request.expected_account = Some(expected);

    let mut signed_in_by_email = false;
    let minted = match driver.mint(&request).await {
        Ok(minted) => minted,
        Err(FullLoginError::NotSignedIn(_)) => {
            tracing::info!(
                account = %account_name,
                "the managed profile is signed out of Claude; signing in through the email channel"
            );
            match driver.sign_in().await.map_err(ReloginError::SignIn)? {
                SignInOutcome::SignedIn => signed_in_by_email = true,
                // The consent page and the sign-in page disagree: minting
                // again would only repeat the first answer.
                SignInOutcome::AlreadySignedIn => return Err(ReloginError::StillSignedOut),
            }
            match driver.mint(&request).await {
                Ok(minted) => minted,
                Err(FullLoginError::NotSignedIn(_)) => return Err(ReloginError::StillSignedOut),
                Err(error) => return Err(error.into()),
            }
        }
        Err(error) => return Err(error.into()),
    };
    let (held, outcome) = store_full_login(config, account_name, &minted, asserted).await?;
    tracing::info!(
        account = %held.name,
        claude_account = %short_fingerprint(&minted.account_fingerprint),
        signed_in_by_email,
        "re-logged in a held Claude full login"
    );
    Ok(ReloginReport {
        account: held.name,
        account_fingerprint: short_fingerprint(&minted.account_fingerprint),
        signed_in_by_email,
        outcome,
        scopes: minted.scopes.clone(),
    })
}

/// [`materialize`], and when the held login is permanently dead
/// ([`needs_relogin`]) and `driver` is given, [`relogin`] and materialize
/// again. Without a driver the refresh failure is returned as it is, so a
/// launch never opens a browser it was not asked to.
pub async fn materialize_or_relogin(
    config: &CredentialsConfig,
    account: &Account,
    dir: &Path,
    margin: Duration,
    endpoints: &RefreshEndpoints,
    driver: Option<(&mut dyn ReloginDriver, &FullLoginRequest)>,
) -> Result<(Materialized, Option<ReloginReport>), ReloginError> {
    match materialize(config, account, dir, margin, endpoints).await {
        Ok(materialized) => Ok((materialized, None)),
        Err(error) if needs_relogin(&error) => {
            let Some((driver, request)) = driver else {
                return Err(error.into());
            };
            if let FullLoginError::Refresh(failure) = &error {
                tracing::info!(
                    account = %account.name,
                    code = failure.code(),
                    "the held Claude full login needs a new login; re-logging in"
                );
            }
            let report = relogin(config, &account.name, driver, request).await?;
            let materialized = materialize(config, account, dir, margin, endpoints).await?;
            Ok((materialized, Some(report)))
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
#[path = "claude_full_relogin_tests.rs"]
mod tests;
