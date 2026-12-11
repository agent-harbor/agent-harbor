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
//!    ([`FullLoginError::NotSignedIn`]), or asked to sign in again before
//!    consent ([`FullLoginError::ReauthRequired`], which forces the sign-in
//!    even though the profile looks signed in), it signs the profile in to
//!    claude.ai through the email magic-link channel
//!    ([`ReloginDriver::sign_in`]; in
//!    production the CM5 email-login driver,
//!    [`crate::claude_email_login::drive_claude_email_login`], over the
//!    account's sign-in mail read from Apple Mail on the browser host, or the
//!    login mailbox / IMAP read where there is no Mail.app) and mints once
//!    more;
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

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::claude_full_login::{
    FullLoginError, FullLoginRequest, Materialized, MintedFullLogin, StoreOutcome, materialize,
    recorded_account_fingerprint, short_fingerprint, store_full_login, valid_fingerprint_prefix,
};
use crate::config::CredentialsConfig;
use crate::held::{HeldFailure, RefreshEndpoints, this_host_device_id};
use crate::storage::{
    CredentialFileLock, atomic_write_private_file, credential_file_path, load_registry,
    lock_credential_file, read_account_credentials,
};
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
    /// (the profile is released when this returns). `force`: request the
    /// mail even when the profile looks signed in, because the consent page
    /// asked it to sign in again (`FullLoginError::ReauthRequired`).
    async fn sign_in(&mut self, force: bool) -> Result<SignInOutcome, SignInFailure>;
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
    /// An earlier re-login of this account failed recently; the next one
    /// waits ([`relogin_backoff`]) so a failing re-login cannot hammer
    /// claude.ai or the mail channel.
    #[error(
        "a re-login of this account failed {failures} time(s) in a row; the next attempt is \
         allowed after {until} (`ah credentials relogin --reset-backoff` clears it)"
    )]
    Backoff {
        /// Consecutive failed re-logins.
        failures: u32,
        /// When the next attempt is allowed.
        until: DateTime<Utc>,
    },
    /// The account's email sign-ins reached [`MAX_EMAIL_SIGN_INS_PER_DAY`] in
    /// the last 24 hours; no further login mail is requested.
    #[error(
        "{MAX_EMAIL_SIGN_INS_PER_DAY} email sign-ins of this account in the last 24 hours; no \
         further login mail is requested before {until}"
    )]
    MailCap {
        /// When the oldest counted sign-in leaves the window.
        until: DateTime<Utc>,
    },
}

impl ReloginError {
    /// A stable, secret-free code for reports.
    pub fn code(&self) -> String {
        match self {
            Self::FullLogin(error) => error.code().to_string(),
            Self::SignIn(failure) => format!("sign-in-{}", failure.code),
            Self::StillSignedOut => "still-signed-out".to_string(),
            Self::Backoff { .. } => "relogin-backoff".to_string(),
            Self::MailCap { .. } => "relogin-mail-cap".to_string(),
        }
    }
}

/// The wait after the first failed re-login; it doubles with each further
/// consecutive failure up to [`RELOGIN_BACKOFF_MAX`].
pub const RELOGIN_BACKOFF_BASE: Duration = Duration::from_secs(15 * 60);
/// The longest wait between failed re-logins.
pub const RELOGIN_BACKOFF_MAX: Duration = Duration::from_secs(24 * 3600);
/// The most email sign-ins (login mails requested) per account in any 24
/// hours.
pub const MAX_EMAIL_SIGN_INS_PER_DAY: usize = 3;

/// The wait after `failures` consecutive failed re-logins (zero for none).
pub fn relogin_backoff(failures: u32) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    let factor = 1u32.checked_shl(failures - 1).unwrap_or(u32::MAX);
    RELOGIN_BACKOFF_BASE.saturating_mul(factor).min(RELOGIN_BACKOFF_MAX)
}

/// The persisted attempt record of one account's re-logins, beside its
/// credential file (`.claude.relogin.json`, mode `0600`). It holds no
/// secret: counts and times only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReloginAttempts {
    /// Consecutive failed re-logins (reset by a success).
    #[serde(default)]
    pub consecutive_failures: u32,
    /// When the last failed re-login ended.
    #[serde(default)]
    pub last_failure_at: Option<DateTime<Utc>>,
    /// When each email sign-in of the last 24 hours was requested.
    #[serde(default)]
    pub email_sign_ins: Vec<DateTime<Utc>>,
}

fn relogin_state_base(
    config: &CredentialsConfig,
    account: &Account,
) -> Result<PathBuf, FullLoginError> {
    let key_file = credential_file_path(config, &account.name, &account.agent, false)
        .map_err(FullLoginError::store)?;
    let dir = key_file
        .parent()
        .ok_or_else(|| FullLoginError::Store("the credential file has no directory".into()))?;
    Ok(dir.join(format!("{}.relogin", account.agent.cli_arg())))
}

/// The path of `account`'s [`ReloginAttempts`].
pub fn relogin_attempts_path(
    config: &CredentialsConfig,
    account: &Account,
) -> Result<PathBuf, FullLoginError> {
    let base = relogin_state_base(config, account)?;
    let name = base.file_name().and_then(|n| n.to_str()).unwrap_or("claude.relogin");
    Ok(base.with_file_name(format!(".{name}.json")))
}

/// Read `account`'s attempt record; a missing or unreadable one is empty (a
/// torn write must not block re-login forever).
pub async fn read_relogin_attempts(
    config: &CredentialsConfig,
    account: &Account,
) -> ReloginAttempts {
    let Ok(path) = relogin_attempts_path(config, account) else {
        return ReloginAttempts::default();
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(_) => ReloginAttempts::default(),
    }
}

async fn write_relogin_attempts(
    config: &CredentialsConfig,
    account: &Account,
    attempts: &ReloginAttempts,
) -> Result<(), FullLoginError> {
    let path = relogin_attempts_path(config, account)?;
    let bytes = serde_json::to_vec(attempts).map_err(FullLoginError::store)?;
    atomic_write_private_file(&path, &bytes).await.map_err(FullLoginError::store)
}

/// Clear `account`'s backoff (the operator's `--reset-backoff`); the email
/// sign-ins of the last 24 hours still count toward the cap.
pub async fn reset_relogin_backoff(
    config: &CredentialsConfig,
    account: &Account,
) -> Result<(), FullLoginError> {
    let mut attempts = read_relogin_attempts(config, account).await;
    attempts.consecutive_failures = 0;
    attempts.last_failure_at = None;
    write_relogin_attempts(config, account, &attempts).await
}

/// The lock one account's whole re-login holds (mint, email sign-in, mint,
/// store), so two launchers never interleave or mint two token families.
async fn lock_relogin(
    config: &CredentialsConfig,
    account: &Account,
) -> Result<CredentialFileLock, FullLoginError> {
    let base = relogin_state_base(config, account)?;
    lock_credential_file(&base).await.map_err(FullLoginError::store)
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

/// Whether `error` is a held login that only a new login can repair. A
/// trusted-device refusal is permanent but is not one: a new login on the
/// same untrusted host is refused the same way.
pub fn needs_relogin(error: &FullLoginError) -> bool {
    matches!(
        error,
        FullLoginError::Refresh(failure)
            if failure.is_permanent()
                && !matches!(failure, HeldFailure::TrustedDeviceRequired { .. })
    )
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
///
/// One re-login of an account runs at a time (a lock held for the whole
/// sequence). After a failed one the next waits [`relogin_backoff`], and at
/// most [`MAX_EMAIL_SIGN_INS_PER_DAY`] login mails are requested in any 24
/// hours, so a re-login that keeps failing cannot loop against claude.ai or
/// the mail channel.
pub async fn relogin(
    config: &CredentialsConfig,
    account_name: &str,
    driver: &mut dyn ReloginDriver,
    request: &FullLoginRequest,
) -> Result<ReloginReport, ReloginError> {
    let entry = held_entry(config, account_name).await?;
    let _lock = lock_relogin(config, &entry).await?;
    relogin_locked(config, &entry, driver, request).await
}

/// The registry entry of `account_name`, held by this host.
async fn held_entry(
    config: &CredentialsConfig,
    account_name: &str,
) -> Result<Account, ReloginError> {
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
    Ok(entry)
}

/// [`relogin`] with the account's re-login lock held: the backoff gate, the
/// steps, and the attempt record.
async fn relogin_locked(
    config: &CredentialsConfig,
    entry: &Account,
    driver: &mut dyn ReloginDriver,
    request: &FullLoginRequest,
) -> Result<ReloginReport, ReloginError> {
    let mut attempts = read_relogin_attempts(config, entry).await;
    if let Some(last) = attempts.last_failure_at {
        let wait = chrono::Duration::from_std(relogin_backoff(attempts.consecutive_failures))
            .unwrap_or(chrono::Duration::MAX);
        let until = last.checked_add_signed(wait).unwrap_or(DateTime::<Utc>::MAX_UTC);
        if Utc::now() < until {
            return Err(ReloginError::Backoff {
                failures: attempts.consecutive_failures,
                until,
            });
        }
    }
    let mut contacted = false;
    let result = relogin_steps(
        config,
        entry,
        driver,
        request,
        &mut attempts,
        &mut contacted,
    )
    .await;
    match &result {
        Ok(_) => {
            attempts.consecutive_failures = 0;
            attempts.last_failure_at = None;
        }
        // A refusal before the browser opened (custody, the account
        // assertion) contacted nothing, and the mail cap requested nothing:
        // neither is a failed attempt.
        Err(ReloginError::MailCap { .. }) => {}
        Err(_) if !contacted => {}
        Err(_) => {
            attempts.consecutive_failures = attempts.consecutive_failures.saturating_add(1);
            attempts.last_failure_at = Some(Utc::now());
        }
    }
    if let Err(error) = write_relogin_attempts(config, entry, &attempts).await {
        tracing::warn!(account = %entry.name, error = %error, "cannot record the re-login attempt");
    }
    result
}

async fn relogin_steps(
    config: &CredentialsConfig,
    entry: &Account,
    driver: &mut dyn ReloginDriver,
    request: &FullLoginRequest,
    attempts: &mut ReloginAttempts,
    contacted: &mut bool,
) -> Result<ReloginReport, ReloginError> {
    let account_name = entry.name.as_str();
    let (expected, asserted) =
        expected_account(config, entry, request.expected_account.as_deref()).await?;
    let mut request = request.clone();
    request.expected_account = Some(expected);

    let mut signed_in_by_email = false;
    *contacted = true;
    let minted = match driver.mint(&request).await {
        Ok(minted) => minted,
        // Signed out, or signed in but asked to sign in again before the
        // consent page (`/login?reauth=1`): sign in by the email link. A
        // reauth request is forced, because the profile's signed-in home
        // proves nothing to the authorize page.
        Err(first @ (FullLoginError::NotSignedIn(_) | FullLoginError::ReauthRequired(_))) => {
            let force = matches!(first, FullLoginError::ReauthRequired(_));
            tracing::info!(
                account = %account_name,
                force,
                "the managed profile must sign in to Claude; signing in through the email channel"
            );
            let now = Utc::now();
            let day = chrono::Duration::hours(24);
            attempts.email_sign_ins.retain(|at| *at > now - day && *at <= now);
            if attempts.email_sign_ins.len() >= MAX_EMAIL_SIGN_INS_PER_DAY {
                let oldest = attempts.email_sign_ins.iter().min().copied().unwrap_or(now);
                return Err(ReloginError::MailCap {
                    until: oldest + day,
                });
            }
            // Recorded before the request, so a crash during it still counts.
            attempts.email_sign_ins.push(now);
            write_relogin_attempts(config, entry, attempts).await?;
            match driver.sign_in(force).await.map_err(ReloginError::SignIn)? {
                SignInOutcome::SignedIn => signed_in_by_email = true,
                // The consent page and the sign-in page disagree: minting
                // again would only repeat the first answer.
                SignInOutcome::AlreadySignedIn => return Err(ReloginError::StillSignedOut),
            }
            match driver.mint(&request).await {
                Ok(minted) => minted,
                Err(FullLoginError::NotSignedIn(_) | FullLoginError::ReauthRequired(_)) => {
                    return Err(ReloginError::StillSignedOut);
                }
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
            let entry = held_entry(config, &account.name).await?;
            let lock = lock_relogin(config, &entry).await?;
            // Another launcher may have re-logged in while this one waited.
            let report = if crate::held::recorded_failure_on_disk(config, &entry).await.is_some() {
                Some(relogin_locked(config, &entry, driver, request).await?)
            } else {
                None
            };
            drop(lock);
            let materialized = materialize(config, account, dir, margin, endpoints).await?;
            Ok((materialized, report))
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
#[path = "claude_full_relogin_tests.rs"]
mod tests;
