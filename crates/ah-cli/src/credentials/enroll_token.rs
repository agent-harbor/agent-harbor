// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production [`SetupTokenMinter`] of `ah credentials enroll`
//! (Credential-Automation **M17**, plugging in the **M20** CDP-attached
//! consent mint; `specs/Hard-Credential-Enrollment-and-Transfer.md` § 1.5.1,
//! `specs/Credential-Minting-and-Sync.md` § "CDP-Attached Consent Mint").
//!
//! When a completed Add-account login asked for `purpose: mint_issued_token`,
//! the enrollment runs this after the passkey / TOTP / email drivers:
//!
//! 1. the enrollment browser (if one was opened) is closed, so the signed-in
//!    Chromium profile is free for the mint's own browser;
//! 2. [`mint_in_profile`] attaches to that profile, drives the provider's
//!    consent page and probes the issued token;
//! 3. the token is stored as the registry account `<account>-token` — a
//!    shared `LongLivedIssuedToken` linked to the login's browser profile,
//!    the same convention `ah credentials import --mint-tokens` follows, so
//!    the signed-in browser-session account keeps its own credential — and
//!    sealed into the `ah-vault` when this device has one.
//!
//! Nothing secret leaves this module: the [`CapturedCredential`] handed back
//! to the driver carries an empty token (the driver reads only the expiry),
//! and the only things printed are the organization fingerprint and the seal
//! outcome.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use ah_credentials::cdp_enrollment::CdpBrowser;
use ah_credentials::config::CredentialsConfig;
use ah_credentials::enrollment::SetupTokenMinter;
use ah_credentials::error::{Error, Result};
use ah_credentials::login_driver::CapturedCredential;
use ah_credentials::types::AgentSoftware;
use async_trait::async_trait;

use super::cdp_consent::{CdpMintSettings, ProfileSource, mint_in_profile};
use super::import_browser::token_account_name;
use super::mint::{MintProvider, claude_token_credential, store_minted_account};
use super::vault_bridge;

/// Mints the Claude setup-token of a completed login through the CDP consent
/// driver, on the profile the login signed in.
pub struct CdpSetupTokenMinter {
    user_data_dir: PathBuf,
    settings: CdpMintSettings,
    enrollment_browser: Option<Arc<CdpBrowser>>,
}

impl CdpSetupTokenMinter {
    /// Mint in the Chromium user-data directory `user_data_dir` using
    /// `settings` (consent page, probe, browser, window). `enrollment_browser`
    /// is the browser the earlier drivers opened over the same directory; it
    /// is closed before the mint attaches.
    pub fn new(
        user_data_dir: PathBuf,
        settings: CdpMintSettings,
        enrollment_browser: Option<Arc<CdpBrowser>>,
    ) -> Self {
        Self {
            user_data_dir,
            settings,
            enrollment_browser,
        }
    }
}

#[async_trait]
impl SetupTokenMinter for CdpSetupTokenMinter {
    async fn mint_and_store(
        &self,
        config: &CredentialsConfig,
        account: &str,
        passphrase: &str,
    ) -> Result<CapturedCredential> {
        if let Some(browser) = self.enrollment_browser.clone() {
            // Chromium owns a user-data directory through one process: the
            // mint's browser cannot start while the enrollment's runs.
            tokio::task::spawn_blocking(move || browser.close())
                .await
                .map_err(|e| Error::LoginFlow(format!("close the enrollment browser: {e}")))??;
        }
        let minted = mint_in_profile(
            &ProfileSource::Dir(self.user_data_dir.clone()),
            &self.settings,
        )
        .await
        .map_err(|e| Error::LoginFlow(format!("{e:#}")))?;
        let credential = claude_token_credential(minted.token.expose().to_string());
        let expires_at = credential.get("expires_at").and_then(|v| v.as_str()).map(str::to_string);

        let token_account = token_account_name(account);
        let (stored, _key_path) = store_minted_account(
            config,
            MintProvider::Claude,
            &token_account,
            &credential,
            Some(account),
        )
        .await
        .map_err(|e| Error::LoginFlow(format!("store the minted token: {e:#}")))?;
        let vault_passphrase = (!passphrase.is_empty()).then(|| passphrase.to_string());
        let seal = vault_bridge::seal_after_store(
            config,
            &stored.name,
            &AgentSoftware::Claude,
            vault_passphrase,
            None,
        )
        .await;
        // UI output, not logging: stderr, as the other mint paths do.
        let mut err = std::io::stderr().lock();
        let _ = writeln!(
            err,
            "Minted a Claude setup-token into account '{token_account}' (organization \
             fingerprint {}). {}",
            minted.organization,
            vault_bridge::seal_after_store_note(&seal)
        );
        Ok(CapturedCredential {
            provider: "claude".to_string(),
            // Deliberately empty: the token is stored; the driver reads only
            // the expiry.
            access_token: String::new(),
            expires_at,
            mint_count: None,
        })
    }
}
